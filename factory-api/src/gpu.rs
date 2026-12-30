//! Extended GPU 0 telemetry from meter's database, the flags derived from it,
//! and the kernel-log Xid reader the alert engine uses (docs/alerts.md, GPU alerts).
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use shared::{GpuDetail, GpuProcess, GpuSamplerStatus, HW_SLOWDOWN_MASK, clock_event_reasons};
use std::time::Duration;
use utoipa::ToSchema;

/// Two consecutive readings further apart than this break a continuous run. Meter
/// samples every 15 s by default, so this tolerates three missed samples.
const RUN_GAP_MS: i64 = 60_000;
/// A newest reading older than this tells nothing about the GPU now.
pub const FRESH_MS: i64 = 2 * 60_000;
/// "Idle": utilization at or below this percentage...
pub const IDLE_UTILIZATION: f64 = 5.0;
/// ...continuously for this long, after which the P-state should have reached P8.
pub const IDLE_MS: i64 = 5 * 60_000;
/// The P-state is judged over the newest part of the idle run only.
const IDLE_PSTATE_WINDOW_MS: i64 = 2 * 60_000;
pub const IDLE_PSTATE: u8 = 8;
/// /v1/gpu returns at most about this many detail points per range.
const MAX_POINTS: i64 = 360;

/// One extended GPU 0 reading, or a bucket of readings for ranges past 1 h.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct GpuDetailPoint {
    pub ts_ms: i64,
    pub utilization_percent: f64,
    pub power_w: f64,
    pub power_limit_w: Option<f64>,
    pub fan_percent: Option<f64>,
    /// Performance state number (P0 fastest; P8 is the normal idle state).
    pub pstate: Option<u8>,
    pub clock_graphics_mhz: Option<f64>,
    pub clock_graphics_max_mhz: Option<f64>,
    pub clock_sm_mhz: Option<f64>,
    pub clock_sm_max_mhz: Option<f64>,
    pub clock_memory_mhz: Option<f64>,
    pub clock_memory_max_mhz: Option<f64>,
    /// Current PCIe link. The driver drops it to gen 1 when the bus is idle, so
    /// current versus max is only meaningful under PCIe load.
    pub pcie_gen: Option<u8>,
    pub pcie_gen_max: Option<u8>,
    pub pcie_width: Option<u8>,
    pub pcie_width_max: Option<u8>,
    pub encoder_percent: Option<f64>,
    pub decoder_percent: Option<f64>,
    /// Named `clocks_event_reasons.active` bits (gpu_idle, sw_power_cap,
    /// hw_slowdown, hw_thermal_slowdown, hw_power_brake_slowdown, ...). A bucket
    /// lists every reason active in any of its readings. Null when unreported.
    pub clock_event_reasons: Option<Vec<String>>,
}

/// Advisory verdict text; flags never page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct GpuFlag {
    /// `pstate_not_idle` or `hw_slowdown`.
    pub key: String,
    pub since_ms: i64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GpuDetails {
    pub current: Option<GpuDetailPoint>,
    /// Compute processes and their GPU memory; null when nvidia-smi could not list them.
    pub processes: Option<Vec<GpuProcess>>,
    /// The meter sampler's health and GPU PCI presence.
    pub status: GpuSamplerStatus,
    pub flags: Vec<GpuFlag>,
    /// Read from meter's database, so it survives restarts. 1h and 24h use raw
    /// readings (meter keeps them 7 days); 24h is bucketed to about 360 points.
    /// 7d uses meter's hourly summaries (kept indefinitely), one point per hour
    /// with `ts_ms` at the hour start.
    pub history: Vec<GpuDetailPoint>,
    /// Oldest raw extended reading meter still stores.
    pub history_since_ms: Option<i64>,
}

fn mean(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let (sum, count) = values
        .flatten()
        .fold((0.0, 0u32), |(sum, count), v| (sum + v, count + 1));
    (count > 0).then(|| sum / f64::from(count))
}

/// Means for rates, the last value for states and limits, and every clock event
/// reason seen in the bucket, so a short slowdown is never averaged away.
fn point(bucket: &[&GpuDetail]) -> GpuDetailPoint {
    let last = bucket[bucket.len() - 1];
    let avg = |f: fn(&GpuDetail) -> Option<f64>| mean(bucket.iter().map(|d| f(d)));
    let reasons = bucket
        .iter()
        .filter_map(|d| d.clock_event_reasons)
        .reduce(|a, b| a | b);
    GpuDetailPoint {
        ts_ms: last.ts,
        utilization_percent: avg(|d| Some(d.utilization_percent)).unwrap_or_default(),
        power_w: avg(|d| Some(d.power_w)).unwrap_or_default(),
        power_limit_w: last.power_limit_w,
        fan_percent: avg(|d| d.fan_percent),
        pstate: last.pstate,
        clock_graphics_mhz: avg(|d| d.clock_graphics_mhz),
        clock_graphics_max_mhz: last.clock_graphics_max_mhz,
        clock_sm_mhz: avg(|d| d.clock_sm_mhz),
        clock_sm_max_mhz: last.clock_sm_max_mhz,
        clock_memory_mhz: avg(|d| d.clock_memory_mhz),
        clock_memory_max_mhz: last.clock_memory_max_mhz,
        pcie_gen: last.pcie_gen,
        pcie_gen_max: last.pcie_gen_max,
        pcie_width: last.pcie_width,
        pcie_width_max: last.pcie_width_max,
        encoder_percent: avg(|d| d.encoder_percent),
        decoder_percent: avg(|d| d.decoder_percent),
        clock_event_reasons: reasons.map(clock_event_reasons),
    }
}

pub fn current(detail: &GpuDetail) -> GpuDetailPoint {
    point(&[detail])
}

/// GPU 0 readings at or after `since`, one point each up to 1 h, otherwise in
/// fixed time buckets of `range_ms / 360`.
pub fn history(details: &[GpuDetail], since: i64, range_ms: i64) -> Vec<GpuDetailPoint> {
    let width = (range_ms / MAX_POINTS).max(1);
    let mut points = vec![];
    let mut bucket: Vec<&GpuDetail> = vec![];
    for detail in details.iter().filter(|d| d.index == 0 && d.ts >= since) {
        if range_ms > 3_600_000
            && bucket
                .first()
                .is_some_and(|first| first.ts.div_euclid(width) != detail.ts.div_euclid(width))
        {
            points.push(point(&bucket));
            bucket.clear();
        }
        bucket.push(detail);
        if range_ms <= 3_600_000 {
            points.push(point(&bucket));
            bucket.clear();
        }
    }
    if !bucket.is_empty() {
        points.push(point(&bucket));
    }
    points
}

/// The newest continuous run of GPU 0 readings matching `test`: `None` when the
/// newest reading is missing or older than `FRESH_MS` (unknown), `Some(None)` when
/// it does not match, otherwise the run's first reading time.
fn run_since(
    details: &[GpuDetail],
    now: i64,
    test: impl Fn(&GpuDetail) -> bool,
) -> Option<Option<i64>> {
    let mut readings = details.iter().rev().filter(|d| d.index == 0);
    let newest = readings.next().filter(|d| now - d.ts <= FRESH_MS)?;
    if !test(newest) {
        return Some(None);
    }
    let mut since = newest.ts;
    for reading in readings {
        if since - reading.ts > RUN_GAP_MS || !test(reading) {
            break;
        }
        since = reading.ts;
    }
    Some(Some(since))
}

#[derive(Debug, Clone, PartialEq)]
pub enum Slowdown {
    /// No fresh reading or no reported bitmask: neither fire nor clear.
    Unknown,
    Clear,
    /// A hardware slowdown bit set in every reading since `since_ms`.
    Active {
        since_ms: i64,
        reasons: Vec<String>,
    },
}

pub fn slowdown(details: &[GpuDetail], now: i64) -> Slowdown {
    let newest = details.iter().rev().find(|d| d.index == 0);
    let Some(mask) = newest.and_then(|d| d.clock_event_reasons) else {
        return Slowdown::Unknown;
    };
    match run_since(details, now, |d| {
        d.clock_event_reasons
            .is_some_and(|m| m & HW_SLOWDOWN_MASK != 0)
    }) {
        None => Slowdown::Unknown,
        Some(None) => Slowdown::Clear,
        Some(Some(since_ms)) => Slowdown::Active {
            since_ms,
            reasons: clock_event_reasons(mask & HW_SLOWDOWN_MASK),
        },
    }
}

fn minutes(ms: i64) -> i64 {
    ms.max(0) / 60_000
}

pub fn flags(details: &[GpuDetail], now: i64) -> Vec<GpuFlag> {
    let mut flags = vec![];
    if let Some(Some(since)) =
        run_since(details, now, |d| d.utilization_percent <= IDLE_UTILIZATION)
    {
        let newest = details.iter().rev().find(|d| d.index == 0).unwrap();
        let recent: Vec<_> = details
            .iter()
            .filter(|d| d.index == 0 && d.ts >= newest.ts - IDLE_PSTATE_WINDOW_MS && d.ts >= since)
            .collect();
        if newest.ts - since >= IDLE_MS
            && recent
                .iter()
                .all(|d| d.pstate.is_some_and(|p| p < IDLE_PSTATE))
            && let Some(pstate) = newest.pstate
        {
            flags.push(GpuFlag {
                key: "pstate_not_idle".into(),
                since_ms: since,
                detail: format!(
                    "idle for {} min but still in P{pstate}; expected P{IDLE_PSTATE}",
                    minutes(newest.ts - since)
                ),
            });
        }
    }
    if let Slowdown::Active { since_ms, reasons } = slowdown(details, now) {
        flags.push(GpuFlag {
            key: "hw_slowdown".into(),
            since_ms,
            detail: format!(
                "{} active for {} min",
                reasons.join(", "),
                minutes(now - since_ms)
            ),
        });
    }
    flags
}

/// One kernel log line containing "NVRM: Xid".
#[derive(Debug, Clone, PartialEq)]
pub struct XidLine {
    pub cursor: String,
    pub realtime_us: i64,
    pub message: String,
}

/// The current boot's Xid lines after the given cursor, oldest first.
#[derive(Debug, Clone, PartialEq)]
pub struct XidRead {
    pub boot_id: String,
    pub lines: Vec<XidLine>,
}

/// At most this many lines per read; the next read continues after the last one.
const XID_BATCH: &str = "200";

/// The Xid number from a line such as
/// `NVRM: Xid (PCI:0000:2b:00): 79, pid='<unknown>', name=<unknown>, GPU has fallen off the bus.`
pub fn xid_code(message: &str) -> Option<u32> {
    let rest = message.split_once("NVRM: Xid")?.1.trim_start();
    let rest = match rest.strip_prefix('(') {
        Some(inner) => inner.split_once(')')?.1,
        None => rest,
    };
    let rest = rest
        .trim_start()
        .strip_prefix(':')
        .unwrap_or(rest)
        .trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// journalctl JSON lines that read "NVRM: Xid"; other entries, the "-- No entries --"
/// marker and other text are skipped. A driver line logged with the kernel facility
/// keeps "NVRM: " in MESSAGE; when journald split it off as `SYSLOG_IDENTIFIER=NVRM`
/// (a non-kernel facility), it is put back.
pub fn parse_journal(stdout: &str) -> Vec<XidLine> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|entry| {
            let message = match &entry["MESSAGE"] {
                serde_json::Value::String(text) => text.clone(),
                // journald stores non-UTF-8 messages as a byte array.
                serde_json::Value::Array(bytes) => String::from_utf8_lossy(
                    &bytes
                        .iter()
                        .filter_map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
                        .collect::<Vec<_>>(),
                )
                .into_owned(),
                _ => return None,
            };
            let message = match entry["SYSLOG_IDENTIFIER"].as_str() {
                Some("NVRM") if !message.contains("NVRM:") => format!("NVRM: {message}"),
                _ => message,
            };
            Some(XidLine {
                cursor: entry["__CURSOR"].as_str()?.into(),
                realtime_us: entry["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?,
                message,
            })
        })
        .filter(|line| line.message.contains("NVRM: Xid"))
        .collect()
}

async fn journalctl(args: &[&str]) -> Result<(std::process::ExitStatus, String, String)> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("journalctl")
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("journalctl timed out after 5 s")?
    .context("journalctl")?;
    Ok((
        output.status,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

/// Reads the current boot's "NVRM: Xid" kernel lines with journalctl. factory-api
/// needs the systemd-journal group for this (deploy/factory-api.service). Without
/// it journalctl shows only the service's own journal, and with `--grep` it says
/// nothing about that, so a probe first requires one visible kernel entry of this
/// boot; otherwise the read is an error, never an empty, falsely healthy result.
/// `after` is the stored (boot ID, cursor); its cursor is used only within that boot.
pub async fn read_xid(boot_id_path: &str, after: Option<&(String, String)>) -> Result<XidRead> {
    let boot_id = tokio::fs::read_to_string(boot_id_path)
        .await
        .with_context(|| format!("read {boot_id_path}"))?
        .trim()
        .to_owned();
    let (_, probe, hint) = journalctl(&[
        "--dmesg",
        "--boot",
        "--lines=1",
        "--output=json",
        "--output-fields=MESSAGE",
        "--no-pager",
    ])
    .await?;
    if !probe.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line).is_ok_and(|e| e["__CURSOR"].is_string())
    }) {
        bail!("kernel journal not readable: no kernel message of this boot visible. {hint}");
    }
    let mut args = vec![
        "--dmesg",
        "--boot",
        "--output=json",
        "--output-fields=MESSAGE,SYSLOG_IDENTIFIER",
        "--no-pager",
        // Case-sensitive (it has a capital); parse_journal keeps only NVRM lines.
        "--grep=Xid",
        "--lines",
        XID_BATCH,
    ];
    if let Some((_, cursor)) = after.filter(|(boot, _)| *boot == boot_id) {
        args.push("--after-cursor");
        args.push(cursor);
    }
    let (status, stdout, stderr) = journalctl(&args).await?;
    let lines = parse_journal(&stdout);
    // journalctl exits 1 when --grep matches nothing (systemd 257 prints nothing then).
    if !status.success() && !(lines.is_empty() && stderr.is_empty()) {
        bail!("journalctl exited with {status}: {stderr}");
    }
    Ok(XidRead { boot_id, lines })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn at(ts: i64, utilization: f64, pstate: u8, reasons: Option<u64>) -> GpuDetail {
        GpuDetail {
            ts,
            utilization_percent: utilization,
            pstate: Some(pstate),
            clock_event_reasons: reasons,
            ..Default::default()
        }
    }

    /// One reading every 15 s from `from` up to and including `to`.
    fn series(from: i64, to: i64, f: impl Fn(i64) -> GpuDetail) -> Vec<GpuDetail> {
        (0..)
            .map(|i| from + i * 15_000)
            .take_while(|ts| *ts <= to)
            .map(f)
            .collect()
    }

    #[test]
    fn hardware_slowdown_counts_only_continuous_fresh_runs() {
        let now = 20 * MIN;
        // sw_power_cap and gpu_idle are not hardware slowdown.
        let soft = series(0, now, |ts| at(ts, 90.0, 0, Some(0x4 | 0x1)));
        assert_eq!(slowdown(&soft, now), Slowdown::Clear);
        // hw_thermal_slowdown for the last 6 min after a clear stretch.
        let mut run = series(0, now, |ts| {
            at(
                ts,
                90.0,
                0,
                Some(if ts >= 14 * MIN { 0x40 | 0x4 } else { 0x4 }),
            )
        });
        assert_eq!(
            slowdown(&run, now),
            Slowdown::Active {
                since_ms: 14 * MIN,
                reasons: vec!["hw_thermal_slowdown".into()]
            }
        );
        // A single clear reading inside the run restarts it after that reading.
        run.iter_mut()
            .find(|d| d.ts == 17 * MIN)
            .unwrap()
            .clock_event_reasons = Some(0x4);
        assert!(
            matches!(slowdown(&run, now), Slowdown::Active { since_ms, .. } if since_ms == 17 * MIN + 15_000)
        );
        // A gap of more than a minute breaks the run as well.
        let gapped: Vec<_> = series(0, now, |ts| at(ts, 90.0, 0, Some(0x8)))
            .into_iter()
            .filter(|d| !(10 * MIN < d.ts && d.ts < 12 * MIN))
            .collect();
        assert!(
            matches!(slowdown(&gapped, now), Slowdown::Active { since_ms, .. } if since_ms == 12 * MIN)
        );
        // Stale or unreported readings are unknown, never clear.
        assert_eq!(slowdown(&run, now + 3 * MIN), Slowdown::Unknown);
        assert_eq!(
            slowdown(&series(0, now, |ts| at(ts, 1.0, 8, None)), now),
            Slowdown::Unknown
        );
        assert_eq!(slowdown(&[], now), Slowdown::Unknown);
    }

    #[test]
    fn pstate_flag_needs_five_idle_minutes_without_p8() {
        let now = 30 * MIN;
        let flag = |details: &[GpuDetail]| {
            flags(details, now)
                .into_iter()
                .find(|f| f.key == "pstate_not_idle")
        };
        // Busy until minute 24, then idle in P2: 6 idle minutes.
        let stuck = series(0, now, |ts| {
            at(ts, if ts < 24 * MIN { 80.0 } else { 2.0 }, 2, Some(1))
        });
        let found = flag(&stuck).unwrap();
        assert_eq!(found.since_ms, 24 * MIN);
        assert_eq!(found.detail, "idle for 6 min but still in P2; expected P8");
        // Idle only 4 minutes: not yet.
        let short = series(0, now, |ts| {
            at(ts, if ts < 26 * MIN { 80.0 } else { 2.0 }, 2, Some(1))
        });
        assert_eq!(flag(&short), None);
        // Dropped to P8 (or deeper, P12) in the last two minutes: fine.
        for idle in [8, 12] {
            let fine = series(0, now, |ts| {
                at(ts, 2.0, if ts > 29 * MIN { idle } else { 2 }, Some(1))
            });
            assert_eq!(flag(&fine), None);
        }
        // Utilization above 5 % is not idle, whatever the P-state.
        assert_eq!(flag(&series(0, now, |ts| at(ts, 6.0, 0, None))), None);
        // A P-state the driver does not report is no evidence either way.
        let mut unknown = stuck.clone();
        unknown.last_mut().unwrap().pstate = None;
        assert_eq!(flag(&unknown), None);
    }

    #[test]
    fn history_keeps_raw_points_to_one_hour_and_buckets_longer_ranges() {
        let details = series(0, 24 * 60 * MIN, |ts| {
            at(
                ts,
                (ts / 15_000 % 2) as f64 * 10.0,
                8,
                Some(if ts == 60 * MIN { 0x80 } else { 1 }),
            )
        });
        let hour = history(&details, 23 * 60 * MIN, 60 * MIN);
        assert_eq!(hour.len(), 241);
        let day = history(&details, 0, 24 * 60 * MIN);
        assert!((360..=362).contains(&day.len()), "{}", day.len());
        // Bucket means alternate 0/10 readings to 5; a one-reading power brake survives.
        assert_eq!(day[1].utilization_percent, 5.0);
        let brake = day
            .iter()
            .find(|p| {
                p.clock_event_reasons
                    .as_ref()
                    .is_some_and(|r| r.contains(&"hw_power_brake_slowdown".to_string()))
            })
            .unwrap();
        assert_eq!(
            brake.clock_event_reasons.as_ref().unwrap(),
            &["gpu_idle", "hw_power_brake_slowdown"]
        );
        let other_gpu = GpuDetail {
            index: 1,
            ..details[0].clone()
        };
        assert!(history(&[other_gpu], 0, 60 * MIN).is_empty());
    }

    #[test]
    fn parses_xid_codes_and_journal_json() {
        assert_eq!(
            xid_code(
                "NVRM: Xid (PCI:0000:2b:00): 79, pid='<unknown>', name=<unknown>, GPU has fallen off the bus."
            ),
            Some(79)
        );
        assert_eq!(
            xid_code("NVRM: Xid (PCI:0000:01:00): 13, Graphics Exception"),
            Some(13)
        );
        assert_eq!(xid_code("NVRM: Xid: 31, pid=1"), Some(31));
        assert_eq!(xid_code("NVRM: Xid (PCI:0000:01:00): oops"), None);
        assert_eq!(xid_code("NVRM: GPU at PCI:0000:2b:00: GPU-123"), None);
        let stdout = concat!(
            r#"{"__CURSOR":"s=a;i=1","__REALTIME_TIMESTAMP":"1791900000000000","_BOOT_ID":"b","MESSAGE":"NVRM: Xid (PCI:0000:2b:00): 79, GPU has fallen off the bus."}"#,
            "\n",
            r#"{"__CURSOR":"s=a;i=2","__REALTIME_TIMESTAMP":"1791900000000001","MESSAGE":[78,86,82,77,58,32,88,105,100,32,58,32,52,56,255]}"#,
            "\n",
            r#"{"__CURSOR":"s=a;i=3","__REALTIME_TIMESTAMP":"1791900000000002","MESSAGE":"unrelated Xid mention"}"#,
            "\n",
            r#"{"__CURSOR":"s=a;i=4","__REALTIME_TIMESTAMP":"1791900000000003","SYSLOG_IDENTIFIER":"NVRM","MESSAGE":"Xid (PCI:0000:2b:00): 31, pid=7"}"#,
            "\n-- No entries --\n"
        );
        let lines = parse_journal(stdout);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2].message, "NVRM: Xid (PCI:0000:2b:00): 31, pid=7");
        assert_eq!(xid_code(&lines[2].message), Some(31));
        assert_eq!(lines[0].cursor, "s=a;i=1");
        assert_eq!(lines[0].realtime_us, 1_791_900_000_000_000);
        assert_eq!(lines[1].message, "NVRM: Xid : 48\u{fffd}");
        assert_eq!(xid_code(&lines[1].message), Some(48));
    }
}
