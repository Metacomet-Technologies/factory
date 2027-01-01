//! factory-gpu host monitoring beyond the device sample (docs/devices.md, Host
//! monitoring). Every 30 s, off every request path, the collector reads pressure stall
//! information, counts error-priority journal entries, times Ollama's `/api/tags` and
//! reads systemd unit and runner state. Results stay in memory for 24 h; each
//! collection is also stored in history.db (crate::series) for longer charts.
//! This module also reads the kernel log for the gpu:xid, kernel:oom and
//! kernel:hardware alerts (docs/alerts.md).
use crate::devices::Availability;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use utoipa::ToSchema;

pub const INTERVAL: Duration = Duration::from_secs(30);
/// Ollama itself, behind meter's :11434 proxy (deploy/install-meter.sh).
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11435";
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(3);
const HISTORY_MS: i64 = 24 * 3_600_000;
/// Ranges past 1 h are bucketed to about this many points.
const MAX_POINTS: i64 = 360;
const JOURNAL_WINDOW_MS: i64 = 3_600_000;
/// One read counts at most this many error entries; more marks the count capped.
const JOURNAL_CAP: usize = 5000;
/// Automatic restarts counted over this window...
pub const RESTART_WINDOW_MS: i64 = 15 * 60_000;
/// ...at least this many is a restart loop.
pub const RESTART_LOOP: u64 = 3;
pub const AMP_RUNNER: &str = "amp-runner.service";
/// Disabled standby runner: reported as standby, never failing, never alerted.
pub const STANDBY_RUNNER: &str = "factory-linux-runner.service";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PressureAverages {
    /// Percent of time stalled over the last 10, 60 and 300 s.
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    /// Total stall time since boot, microseconds.
    pub total_us: u64,
}

/// One `/proc/pressure/<resource>` file. `some`: at least one task stalled;
/// `full`: all non-idle tasks stalled (absent for CPU on older kernels).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PressureResource {
    pub availability: Availability,
    pub some: Option<PressureAverages>,
    pub full: Option<PressureAverages>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Pressure {
    pub cpu: PressureResource,
    pub memory: PressureResource,
    pub io: PressureResource,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JournalSource {
    /// systemd unit, else syslog identifier, else command.
    pub name: String,
    pub count: u64,
}

/// Journal entries at priority err or worse (0 to 3), every unit and the kernel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JournalErrors {
    pub availability: Availability,
    pub last_15m: Option<u64>,
    pub last_hour: Option<u64>,
    /// The last hour had more than 5000 entries; the counts are a lower bound.
    pub capped: bool,
    /// Busiest sources over the last hour, at most five.
    pub top_sources: Vec<JournalSource>,
    pub detail: Option<String>,
}

/// `GET /api/tags` on Ollama itself; lists installed models without loading one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct OllamaLatency {
    pub availability: Availability,
    pub latency_ms: Option<f64>,
    pub http_status: Option<u16>,
    pub observed_at_ms: i64,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerStatus {
    /// Running a tool or other work process.
    Busy,
    Idle,
    /// Failed, waiting to restart, or restarting in a loop.
    Failing,
    /// The disabled standby runner while it is not running.
    Standby,
    Stopped,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunnerState {
    pub unit: String,
    pub status: RunnerStatus,
    pub active_state: Option<String>,
    pub sub_state: Option<String>,
    /// Automatic restarts within the last 15 min.
    pub restarts_15m: Option<u64>,
    /// Processes in the unit's control group besides the runner's idle ones.
    pub work_processes: Option<u32>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RestartingUnit {
    pub unit: String,
    pub restarts_15m: u64,
    pub active_state: String,
    pub sub_state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SystemdUnits {
    pub availability: Availability,
    /// Units in the failed state, every type.
    pub failed: Vec<String>,
    /// Services with at least one automatic restart in the last 15 min.
    pub restarting: Vec<RestartingUnit>,
    pub detail: Option<String>,
}

/// The latest 30 s host collection (factory-gpu only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct HostMonitoring {
    pub observed_at_ms: i64,
    pub pressure: Pressure,
    pub journal_errors: JournalErrors,
    pub ollama: OllamaLatency,
    pub runners: Vec<RunnerState>,
    pub units: SystemdUnits,
}

/// One collection, or a bucket of them for ranges past 1 h. Null: unreadable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MonitoringPoint {
    pub ts_ms: i64,
    pub cpu_some_avg10: Option<f64>,
    pub memory_some_avg10: Option<f64>,
    pub memory_full_avg10: Option<f64>,
    pub io_some_avg10: Option<f64>,
    pub io_full_avg10: Option<f64>,
    /// New error-priority journal entries in this point's span.
    pub journal_errors: Option<u64>,
    pub journal_errors_per_min: Option<f64>,
    /// Mean successful `/api/tags` latency.
    pub ollama_latency_ms: Option<f64>,
    /// False when any probe in the span failed.
    pub ollama_ok: Option<bool>,
    /// A bucket reports failing if any collection was failing, else busy if any was busy.
    pub amp_runner: Option<RunnerStatus>,
}

/// One stored collection: its point and the span its journal error count covers.
/// Stored nested, not `#[serde(flatten)]`: with serde_json's `arbitrary_precision`
/// (enabled through `pricing`), flattened f64 fields fail to read back.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MonitoringSample {
    pub point: MonitoringPoint,
    pub span_ms: i64,
}

/// Reads the nested shape and also the flat one the first S7 build wrote, the point's
/// fields beside `span_ms`, through `serde_json::Value` rather than serde's flatten.
impl<'de> Deserialize<'de> for MonitoringSample {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| D::Error::custom("monitoring sample is not an object"))?;
        let span_ms = object
            .remove("span_ms")
            .ok_or_else(|| D::Error::missing_field("span_ms"))?;
        let point = object.remove("point").unwrap_or(value);
        Ok(Self {
            point: serde_json::from_value(point).map_err(D::Error::custom)?,
            span_ms: serde_json::from_value(span_ms).map_err(D::Error::custom)?,
        })
    }
}

impl crate::series::Series for MonitoringSample {
    const KIND: &'static str = "monitoring";
    type Point = MonitoringPoint;
    fn ts_ms(&self) -> i64 {
        self.point.ts_ms
    }
    fn hour(samples: &[Self], _: Option<&Self>, hour_ms: i64) -> MonitoringPoint {
        let pairs: Vec<(MonitoringPoint, i64)> = samples
            .iter()
            .map(|s| (s.point.clone(), s.span_ms))
            .collect();
        MonitoringPoint {
            ts_ms: hour_ms,
            ..bucket(&pairs.iter().collect::<Vec<_>>())
        }
    }
}

/// What the alert engine reads for the systemd alerts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UnitAlertInput {
    pub observed_at_ms: i64,
    pub failed: Vec<String>,
    /// (unit, automatic restarts in the last 15 min), only units with at least one.
    pub restarting: Vec<(String, u64)>,
    /// Units another alert already reports when they fail (fleet service checks, backup
    /// and auto-deploy); set by the alert collector.
    pub covered: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct UnitShow {
    id: String,
    description: String,
    load_state: String,
    active_state: String,
    sub_state: String,
    restarts: Option<u64>,
    main_pid: Option<u32>,
    control_group: Option<String>,
}

#[derive(Default)]
pub struct Store {
    latest: Option<HostMonitoring>,
    points: VecDeque<(MonitoringPoint, i64)>,
    restarts: HashMap<String, VecDeque<(i64, u64)>>,
    journal_newest_us: Option<i64>,
    last_collect_ms: Option<i64>,
}

fn mean(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let (sum, count) = values
        .flatten()
        .fold((0.0, 0u32), |(sum, count), v| (sum + v, count + 1));
    (count > 0).then(|| sum / f64::from(count))
}

fn per_min(count: u64, span_ms: i64) -> Option<f64> {
    (span_ms > 0).then(|| count as f64 * 60_000.0 / span_ms as f64)
}

fn bucket(points: &[&(MonitoringPoint, i64)]) -> MonitoringPoint {
    let last = &points[points.len() - 1].0;
    let avg = |f: fn(&MonitoringPoint) -> Option<f64>| mean(points.iter().map(|(p, _)| f(p)));
    let counted: Vec<_> = points
        .iter()
        .filter_map(|(p, span)| p.journal_errors.map(|c| (c, *span)))
        .collect();
    let errors = (!counted.is_empty()).then(|| counted.iter().map(|(c, _)| c).sum::<u64>());
    let span = counted.iter().map(|(_, s)| s).sum::<i64>();
    let oks: Vec<_> = points.iter().filter_map(|(p, _)| p.ollama_ok).collect();
    let runner: Vec<_> = points.iter().filter_map(|(p, _)| p.amp_runner).collect();
    MonitoringPoint {
        ts_ms: last.ts_ms,
        cpu_some_avg10: avg(|p| p.cpu_some_avg10),
        memory_some_avg10: avg(|p| p.memory_some_avg10),
        memory_full_avg10: avg(|p| p.memory_full_avg10),
        io_some_avg10: avg(|p| p.io_some_avg10),
        io_full_avg10: avg(|p| p.io_full_avg10),
        journal_errors: errors,
        journal_errors_per_min: errors.and_then(|c| per_min(c, span)),
        ollama_latency_ms: avg(|p| p.ollama_latency_ms),
        ollama_ok: (!oks.is_empty()).then(|| oks.iter().all(|ok| *ok)),
        amp_runner: [RunnerStatus::Failing, RunnerStatus::Busy]
            .into_iter()
            .find(|s| runner.contains(s))
            .or(runner.last().copied()),
    }
}

impl Store {
    pub fn latest(&self) -> Option<HostMonitoring> {
        self.latest.clone()
    }
    /// The oldest collection still held.
    pub fn since_ms(&self) -> Option<i64> {
        self.points.front().map(|(p, _)| p.ts_ms)
    }
    /// Stored collections, oldest first, into a store that has collected nothing yet.
    pub fn seed(&mut self, samples: impl IntoIterator<Item = MonitoringSample>) {
        for sample in samples {
            if self
                .points
                .back()
                .is_none_or(|(last, _)| sample.point.ts_ms > last.ts_ms)
            {
                self.points.push_back((sample.point, sample.span_ms));
            }
        }
        let newest = self.points.back().map_or(0, |(p, _)| p.ts_ms);
        while self
            .points
            .front()
            .is_some_and(|(p, _)| newest - p.ts_ms > HISTORY_MS)
        {
            self.points.pop_front();
        }
    }
    /// Points at or after `since`: every collection up to 1 h, else fixed buckets of
    /// `range_ms / 360`.
    pub fn history(&self, since: i64, range_ms: i64) -> Vec<MonitoringPoint> {
        let held = self.points.iter().filter(|(p, _)| p.ts_ms >= since);
        if range_ms <= 3_600_000 {
            return held.map(|pair| bucket(&[pair])).collect();
        }
        let width = (range_ms / MAX_POINTS).max(1);
        let mut out = vec![];
        let mut current: Vec<&(MonitoringPoint, i64)> = vec![];
        for pair in held {
            if current
                .first()
                .is_some_and(|f| f.0.ts_ms.div_euclid(width) != pair.0.ts_ms.div_euclid(width))
            {
                out.push(bucket(&current));
                current.clear();
            }
            current.push(pair);
        }
        if !current.is_empty() {
            out.push(bucket(&current));
        }
        out
    }
    /// Systemd failures and restart loops for the alert engine; None before the first
    /// readable collection or while systemctl is unreadable.
    pub fn unit_alert_input(&self) -> Option<UnitAlertInput> {
        let latest = self.latest.as_ref()?;
        (latest.units.availability == Availability::Available).then(|| UnitAlertInput {
            observed_at_ms: latest.observed_at_ms,
            failed: latest.units.failed.clone(),
            restarting: latest
                .units
                .restarting
                .iter()
                .map(|u| (u.unit.clone(), u.restarts_15m))
                .collect(),
            covered: Default::default(),
        })
    }
    /// Automatic restarts within the window; a lower counter (manual restart, new
    /// boot) starts a new baseline.
    fn restarts_since(&mut self, unit: &str, now: i64, count: u64) -> u64 {
        let seen = self.restarts.entry(unit.into()).or_default();
        if seen.back().is_some_and(|(_, last)| count < *last) {
            seen.clear();
        }
        seen.push_back((now, count));
        while seen
            .front()
            .is_some_and(|(at, _)| now - at > RESTART_WINDOW_MS)
            && seen.len() > 1
        {
            seen.pop_front();
        }
        count - seen.front().map_or(count, |(_, first)| *first)
    }
    /// Returns the collection to store.
    fn record(&mut self, now: i64, read: Collected) -> MonitoringSample {
        let span = self
            .last_collect_ms
            .map_or(INTERVAL.as_millis() as i64, |at| now - at);
        self.last_collect_ms = Some(now);
        let Collected {
            pressure,
            journal,
            ollama,
            units,
        } = read;
        let (journal_errors, new_errors) = match journal {
            Ok(entries) => {
                let after_us = self
                    .journal_newest_us
                    .unwrap_or((now - span).saturating_mul(1000));
                let new = entries.iter().filter(|(us, _)| *us > after_us).count() as u64;
                if let Some(newest) = entries.iter().map(|(us, _)| *us).max() {
                    self.journal_newest_us = Some(newest.max(after_us));
                }
                (journal_summary(&entries, now), Some(new))
            }
            Err(error) => (
                JournalErrors {
                    availability: if error.permission {
                        Availability::PermissionDenied
                    } else {
                        Availability::Error
                    },
                    last_15m: None,
                    last_hour: None,
                    capped: false,
                    top_sources: vec![],
                    detail: Some(error.detail),
                },
                None,
            ),
        };
        let (units, runners) = match units {
            Ok((failed, shows, work)) => {
                let mut restarting = vec![];
                let mut windows = HashMap::new();
                for show in &shows {
                    if systemd_run_unit(&show.id, &show.description) {
                        continue;
                    }
                    if let Some(count) = show.restarts {
                        let recent = self.restarts_since(&show.id, now, count);
                        windows.insert(show.id.clone(), recent);
                        if recent > 0 {
                            restarting.push(RestartingUnit {
                                unit: show.id.clone(),
                                restarts_15m: recent,
                                active_state: show.active_state.clone(),
                                sub_state: show.sub_state.clone(),
                            });
                        }
                    }
                }
                let present: std::collections::HashSet<_> =
                    shows.iter().map(|s| s.id.as_str()).collect();
                self.restarts
                    .retain(|unit, _| present.contains(unit.as_str()));
                let runners = [AMP_RUNNER, STANDBY_RUNNER]
                    .into_iter()
                    .map(|unit| {
                        runner_state(
                            unit,
                            shows.iter().find(|s| s.id == unit),
                            windows.get(unit).copied(),
                            work.get(unit).cloned(),
                        )
                    })
                    .collect::<Vec<_>>();
                (
                    SystemdUnits {
                        availability: Availability::Available,
                        failed,
                        restarting,
                        detail: None,
                    },
                    runners,
                )
            }
            Err(error) => (
                SystemdUnits {
                    availability: Availability::Error,
                    failed: vec![],
                    restarting: vec![],
                    detail: Some(error),
                },
                [AMP_RUNNER, STANDBY_RUNNER]
                    .into_iter()
                    .map(|unit| RunnerState {
                        unit: unit.into(),
                        status: RunnerStatus::Unknown,
                        active_state: None,
                        sub_state: None,
                        restarts_15m: None,
                        work_processes: None,
                        detail: Some("systemctl unreadable".into()),
                    })
                    .collect(),
            ),
        };
        let some = |r: &PressureResource| r.some.as_ref().map(|a| a.avg10);
        let full = |r: &PressureResource| r.full.as_ref().map(|a| a.avg10);
        let ok = ollama.availability == Availability::Available;
        let point = MonitoringPoint {
            ts_ms: now,
            cpu_some_avg10: some(&pressure.cpu),
            memory_some_avg10: some(&pressure.memory),
            memory_full_avg10: full(&pressure.memory),
            io_some_avg10: some(&pressure.io),
            io_full_avg10: full(&pressure.io),
            journal_errors: new_errors,
            journal_errors_per_min: new_errors.and_then(|c| per_min(c, span)),
            ollama_latency_ms: ollama.latency_ms.filter(|_| ok),
            ollama_ok: Some(ok),
            amp_runner: runners
                .iter()
                .find(|r| r.unit == AMP_RUNNER)
                .map(|r| r.status),
        };
        self.points.push_back((point.clone(), span));
        while self
            .points
            .front()
            .is_some_and(|(p, _)| now - p.ts_ms > HISTORY_MS)
        {
            self.points.pop_front();
        }
        self.latest = Some(HostMonitoring {
            observed_at_ms: now,
            pressure,
            journal_errors,
            ollama,
            runners,
            units,
        });
        MonitoringSample {
            point,
            span_ms: span,
        }
    }
}

struct JournalFailure {
    permission: bool,
    detail: String,
}

struct Collected {
    pressure: Pressure,
    /// (realtime µs, source) per error entry in the last hour.
    journal: Result<Vec<(i64, String)>, JournalFailure>,
    ollama: OllamaLatency,
    units: Result<UnitRead, String>,
}

fn journal_summary(entries: &[(i64, String)], now: i64) -> JournalErrors {
    let cutoff_us = (now - 15 * 60_000).saturating_mul(1000);
    let mut sources = BTreeMap::<&str, u64>::new();
    for (_, source) in entries {
        *sources.entry(source).or_default() += 1;
    }
    let mut top: Vec<_> = sources
        .into_iter()
        .map(|(name, count)| JournalSource {
            name: name.into(),
            count,
        })
        .collect();
    top.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    top.truncate(5);
    JournalErrors {
        availability: Availability::Available,
        last_15m: Some(entries.iter().filter(|(us, _)| *us >= cutoff_us).count() as u64),
        last_hour: Some(entries.len() as u64),
        capped: entries.len() >= JOURNAL_CAP,
        top_sources: top,
        detail: None,
    }
}

/// `some avg10=0.12 avg60=0.05 avg300=0.01 total=12345` lines.
pub fn parse_pressure(text: &str) -> Option<(Option<PressureAverages>, Option<PressureAverages>)> {
    let mut some = None;
    let mut full = None;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let kind = fields.next()?;
        let mut values = BTreeMap::new();
        for field in fields {
            let (name, value) = field.split_once('=')?;
            values.insert(name, value);
        }
        let float = |name| -> Option<f64> {
            values
                .get(name)?
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
        };
        let averages = PressureAverages {
            avg10: float("avg10")?,
            avg60: float("avg60")?,
            avg300: float("avg300")?,
            total_us: values.get("total")?.parse().ok()?,
        };
        match kind {
            "some" => some = Some(averages),
            "full" => full = Some(averages),
            _ => return None,
        }
    }
    some.is_some().then_some((some, full))
}

fn read_pressure(root: &Path) -> Pressure {
    let read = |name: &str| {
        let path = root.join("proc/pressure").join(name);
        match std::fs::read_to_string(&path) {
            Ok(text) => match parse_pressure(&text) {
                // The CPU "full" line reads all zeros on kernels before 5.13 enabled it.
                Some((some, full)) => PressureResource {
                    availability: Availability::Available,
                    some,
                    full,
                    detail: None,
                },
                None => PressureResource {
                    availability: Availability::Error,
                    some: None,
                    full: None,
                    detail: Some(format!("{} malformed", path.display())),
                },
            },
            Err(error) => PressureResource {
                availability: match error.kind() {
                    std::io::ErrorKind::NotFound => Availability::Unsupported,
                    std::io::ErrorKind::PermissionDenied => Availability::PermissionDenied,
                    _ => Availability::Error,
                },
                some: None,
                full: None,
                detail: Some(format!("{}: {error}", path.display())),
            },
        }
    };
    Pressure {
        cpu: read("cpu"),
        memory: read("memory"),
        io: read("io"),
    }
}

async fn run(program: &str, args: &[&str]) -> Result<std::process::Output> {
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(program)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .with_context(|| format!("{program} timed out after 5 s"))?
    .with_context(|| program.to_string())
}

async fn journalctl(args: &[&str]) -> Result<(std::process::ExitStatus, String, String)> {
    let output = run("journalctl", args).await?;
    Ok((
        output.status,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

/// journalctl says nothing when the caller cannot see the system journal (it then
/// shows only its own unit's entries), so every read first requires one visible
/// kernel message of this boot. factory-api reads the journal through the
/// systemd-journal group (deploy/factory-api.service).
async fn require_system_journal() -> Result<()> {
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
    Ok(())
}

fn entries(stdout: &str) -> impl Iterator<Item = serde_json::Value> + '_ {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
}

/// (realtime µs, source) for each journalctl JSON entry.
pub fn parse_error_entries(stdout: &str) -> Vec<(i64, String)> {
    entries(stdout)
        .filter_map(|entry| {
            let us = entry["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
            let source = ["_SYSTEMD_UNIT", "SYSLOG_IDENTIFIER", "_COMM"]
                .iter()
                .find_map(|field| entry[*field].as_str().filter(|s| !s.is_empty()))
                .unwrap_or("unknown");
            Some((us, source.to_string()))
        })
        .collect()
}

async fn read_journal_errors(now: i64) -> Result<Vec<(i64, String)>, JournalFailure> {
    let failure = |permission, error: anyhow::Error| JournalFailure {
        permission,
        detail: format!("{error:#}"),
    };
    require_system_journal()
        .await
        .map_err(|e| failure(true, e))?;
    let since = format!("--since=@{}", (now - JOURNAL_WINDOW_MS) / 1000);
    let cap = JOURNAL_CAP.to_string();
    let (status, stdout, stderr) = journalctl(&[
        "--priority=err",
        &since,
        "--output=json",
        "--output-fields=_SYSTEMD_UNIT,SYSLOG_IDENTIFIER,_COMM",
        "--no-pager",
        "--lines",
        &cap,
    ])
    .await
    .map_err(|e| failure(false, e))?;
    if !status.success() {
        return Err(failure(
            false,
            anyhow::anyhow!("journalctl exited with {status}: {stderr}"),
        ));
    }
    Ok(parse_error_entries(&stdout))
}

async fn probe_ollama(client: &reqwest::Client, url: &str, now: i64) -> OllamaLatency {
    let started = Instant::now();
    let result = async {
        let response = client
            .get(format!("{url}/api/tags"))
            .timeout(OLLAMA_TIMEOUT)
            .send()
            .await?;
        let status = response.status();
        response.bytes().await?;
        Ok::<_, reqwest::Error>(status)
    }
    .await;
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    match result {
        Ok(status) if status.is_success() => OllamaLatency {
            availability: Availability::Available,
            latency_ms: Some(latency_ms),
            http_status: Some(status.as_u16()),
            observed_at_ms: now,
            detail: None,
        },
        Ok(status) => OllamaLatency {
            availability: Availability::Error,
            latency_ms: Some(latency_ms),
            http_status: Some(status.as_u16()),
            observed_at_ms: now,
            detail: Some(format!("HTTP {status}")),
        },
        Err(error) => OllamaLatency {
            availability: Availability::Error,
            latency_ms: None,
            http_status: None,
            observed_at_ms: now,
            detail: Some(if error.is_timeout() {
                format!("no answer within {} s", OLLAMA_TIMEOUT.as_secs())
            } else {
                error.without_url().to_string()
            }),
        },
    }
}

/// A transient unit `systemd-run` created, such as the CI runner's podman probes:
/// named `run-*` with systemd's `[systemd-run]` description prefix. It is not a host
/// service, so it is never a failed host unit or a restart loop.
fn systemd_run_unit(id: &str, description: &str) -> bool {
    id.starts_with("run-") && description.starts_with("[systemd-run]")
}

/// Units listed by `systemctl list-units --state=failed --plain --no-legend`
/// (unit, load, active, sub, description), without transient `systemd-run` units.
pub fn parse_failed(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let unit = *fields.first()?;
            let description = fields.get(4).copied().unwrap_or_default();
            (unit.contains('.') && !systemd_run_unit(unit, description)).then(|| unit.to_owned())
        })
        .collect()
}

/// `systemctl show` blocks, one per unit, separated by blank lines.
fn parse_show(stdout: &str) -> Vec<UnitShow> {
    let mut units = vec![];
    for block in stdout.split("\n\n") {
        let mut unit = UnitShow::default();
        for line in block.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "Id" => unit.id = value.into(),
                "Description" => unit.description = value.into(),
                "LoadState" => unit.load_state = value.into(),
                "ActiveState" => unit.active_state = value.into(),
                "SubState" => unit.sub_state = value.into(),
                "NRestarts" => unit.restarts = value.parse().ok(),
                "MainPID" => unit.main_pid = value.parse().ok().filter(|pid| *pid > 0),
                "ControlGroup" => {
                    unit.control_group = Some(value.to_string()).filter(|v| v.starts_with('/'))
                }
                _ => {}
            }
        }
        if !unit.id.is_empty() && !units.iter().any(|u: &UnitShow| u.id == unit.id) {
            units.push(unit);
        }
    }
    units
}

fn cgroup_pids(dir: &Path, depth: u8, pids: &mut Vec<u32>) -> std::io::Result<()> {
    for line in std::fs::read_to_string(dir.join("cgroup.procs"))?.lines() {
        if let Ok(pid) = line.trim().parse() {
            pids.push(pid);
        }
    }
    if depth > 0 {
        for entry in std::fs::read_dir(dir)?.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                cgroup_pids(&entry.path(), depth - 1, pids)?;
            }
        }
    }
    Ok(())
}

/// Work processes in a runner's control group. As in the reboot policy's busy rule
/// (docs/reboot-policy.md), the runner's main process and its direct
/// `plugin-runtime.ts` / `official-modes@` children are idle; anything else is work.
/// A process that exits mid-read is skipped.
fn work_processes(root: &Path, control_group: &str, main_pid: Option<u32>) -> Option<u32> {
    let dir: PathBuf = root
        .join("sys/fs/cgroup")
        .join(control_group.trim_start_matches('/'));
    let mut pids = vec![];
    cgroup_pids(&dir, 3, &mut pids).ok()?;
    let mut work = 0;
    for pid in pids {
        if Some(pid) == main_pid {
            continue;
        }
        let proc = root.join("proc").join(pid.to_string());
        let (Ok(stat), Ok(cmdline)) = (
            std::fs::read_to_string(proc.join("stat")),
            std::fs::read(proc.join("cmdline")),
        ) else {
            continue;
        };
        // The parent PID follows the parenthesized command name, which may hold spaces.
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|ppid| ppid.parse::<u32>().ok());
        let args = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        let idle_helper = parent.is_some()
            && parent == main_pid
            && args.contains("plugin-runtime.ts")
            && args.contains("official-modes@");
        if !idle_helper {
            work += 1;
        }
    }
    Some(work)
}

fn runner_state(
    unit: &str,
    show: Option<&UnitShow>,
    restarts_15m: Option<u64>,
    work: Option<Option<u32>>,
) -> RunnerState {
    let work_processes = work.flatten();
    let (status, detail) = match show {
        // Not running, whatever its state: the standby runner is never failing.
        _ if unit == STANDBY_RUNNER && work.is_none() => (RunnerStatus::Standby, None),
        None => (
            RunnerStatus::Unknown,
            Some("not listed by systemctl".to_string()),
        ),
        Some(show) if show.load_state != "loaded" && unit != STANDBY_RUNNER => (
            RunnerStatus::Unknown,
            Some(format!("unit {}", show.load_state)),
        ),
        Some(show) if show.active_state == "failed" || show.sub_state == "auto-restart" => {
            (RunnerStatus::Failing, None)
        }
        Some(_) if restarts_15m.is_some_and(|n| n >= RESTART_LOOP) => (
            RunnerStatus::Failing,
            Some(format!(
                "{} automatic restarts in 15 min",
                restarts_15m.unwrap_or_default()
            )),
        ),
        Some(show) if show.active_state == "active" => match work_processes {
            Some(0) => (RunnerStatus::Idle, None),
            Some(_) => (RunnerStatus::Busy, None),
            None => (
                RunnerStatus::Unknown,
                Some("control group unreadable".into()),
            ),
        },
        Some(show) if show.active_state == "inactive" => (RunnerStatus::Stopped, None),
        Some(show) => (
            RunnerStatus::Unknown,
            Some(format!("{} ({})", show.active_state, show.sub_state)),
        ),
    };
    RunnerState {
        unit: unit.into(),
        status,
        active_state: show.map(|s| s.active_state.clone()),
        sub_state: show.map(|s| s.sub_state.clone()),
        restarts_15m,
        work_processes,
        detail,
    }
}

/// Failed units, service states and each running runner's work process count.
type UnitRead = (Vec<String>, Vec<UnitShow>, HashMap<String, Option<u32>>);

async fn read_units(root: &Path) -> Result<UnitRead, String> {
    let text = |output: std::process::Output| -> Result<String, String> {
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(format!(
                "systemctl exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    };
    let (failed, show) = tokio::join!(
        run(
            "systemctl",
            &[
                "list-units",
                "--state=failed",
                "--all",
                "--plain",
                "--no-legend",
                "--no-pager",
            ],
        ),
        run(
            "systemctl",
            &[
                "show",
                "--no-pager",
                "--property=Id,Description,LoadState,ActiveState,SubState,NRestarts,MainPID,ControlGroup",
                "*.service",
                AMP_RUNNER,
                STANDBY_RUNNER,
            ],
        ),
    );
    let failed = parse_failed(&text(failed.map_err(|e| format!("{e:#}"))?)?);
    let shows = parse_show(&text(show.map_err(|e| format!("{e:#}"))?)?);
    let root = root.to_path_buf();
    let running: Vec<_> = shows
        .iter()
        .filter(|s| [AMP_RUNNER, STANDBY_RUNNER].contains(&s.id.as_str()))
        .filter(|s| s.active_state == "active")
        .map(|s| (s.id.clone(), s.control_group.clone(), s.main_pid))
        .collect();
    let work = tokio::task::spawn_blocking(move || {
        running
            .into_iter()
            .map(|(id, group, main)| {
                let work = group.and_then(|group| work_processes(&root, &group, main));
                (id, work)
            })
            .collect::<HashMap<_, _>>()
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok((failed, shows, work))
}

/// One collection. Each part fails on its own; none blocks a request. Returns the
/// collection to store.
pub async fn collect(
    root: &Path,
    ollama_url: &str,
    client: &reqwest::Client,
    store: &std::sync::Mutex<Store>,
    now: i64,
) -> MonitoringSample {
    let pressure_root = root.to_path_buf();
    let (pressure, journal, ollama, units) = tokio::join!(
        tokio::task::spawn_blocking(move || read_pressure(&pressure_root)),
        read_journal_errors(now),
        probe_ollama(client, ollama_url, now),
        read_units(root),
    );
    let failed = |detail: String| PressureResource {
        availability: Availability::Error,
        some: None,
        full: None,
        detail: Some(detail),
    };
    let pressure = pressure.unwrap_or_else(|e| Pressure {
        cpu: failed(e.to_string()),
        memory: failed(e.to_string()),
        io: failed(e.to_string()),
    });
    store.lock().expect("host monitoring store").record(
        now,
        Collected {
            pressure,
            journal,
            ollama,
            units,
        },
    )
}

/// One kernel log line.
#[derive(Debug, Clone, PartialEq)]
pub struct KernelLine {
    pub cursor: String,
    pub realtime_us: i64,
    pub message: String,
}

/// The current boot's matching kernel lines after the given cursor, oldest first.
#[derive(Debug, Clone, PartialEq)]
pub struct KernelRead {
    pub boot_id: String,
    pub lines: Vec<KernelLine>,
}

/// At most this many lines per read; the next read continues after the last one.
const KERNEL_BATCH: &str = "200";

/// journalctl JSON entries as kernel lines. journald stores non-UTF-8 messages as a
/// byte array. When it split an NVIDIA driver prefix into `SYSLOG_IDENTIFIER=NVRM`, the
/// prefix is put back so every line reads as the kernel printed it.
pub fn parse_kernel_lines(stdout: &str) -> Vec<KernelLine> {
    entries(stdout)
        .filter_map(|entry| {
            let message = match &entry["MESSAGE"] {
                serde_json::Value::String(text) => text.clone(),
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
            Some(KernelLine {
                cursor: entry["__CURSOR"].as_str()?.into(),
                realtime_us: entry["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?,
                message,
            })
        })
        .collect()
}

/// Reads the current boot's kernel lines matching `grep` (PCRE2; case-sensitive when
/// it has a capital) and kept by `keep`. A read the system journal cannot back is an
/// error, never an empty, falsely healthy result. `after` is the stored (boot ID,
/// cursor); its cursor is used only within that boot.
pub async fn read_kernel(
    boot_id_path: &str,
    after: Option<&(String, String)>,
    grep: &str,
    keep: fn(&str) -> bool,
) -> Result<KernelRead> {
    let boot_id = tokio::fs::read_to_string(boot_id_path)
        .await
        .with_context(|| format!("read {boot_id_path}"))?
        .trim()
        .to_owned();
    require_system_journal().await?;
    let grep = format!("--grep={grep}");
    let mut args = vec![
        "--dmesg",
        "--boot",
        "--output=json",
        "--output-fields=MESSAGE,SYSLOG_IDENTIFIER",
        "--no-pager",
        &grep,
        "--lines",
        KERNEL_BATCH,
    ];
    if let Some((_, cursor)) = after.filter(|(boot, _)| *boot == boot_id) {
        args.push("--after-cursor");
        args.push(cursor);
    }
    let (status, stdout, stderr) = journalctl(&args).await?;
    let mut lines = parse_kernel_lines(&stdout);
    // journalctl exits 1 when --grep matches nothing (systemd 257 prints nothing then).
    if !status.success() && !(lines.is_empty() && stderr.is_empty()) {
        bail!("journalctl exited with {status}: {stderr}");
    }
    lines.retain(|line| keep(&line.message));
    Ok(KernelRead { boot_id, lines })
}

/// Kernel lines worth an alert: kernel:oom and kernel:hardware.
#[derive(Debug, Clone, PartialEq)]
pub enum KernelEvent {
    /// The OOM killer (global or memory cgroup) killed this process.
    Oom(Option<String>),
    /// mce, edac, disk_io or pcie_aer.
    Hardware(&'static str),
}

/// Candidate lines for `classify`; it decides.
pub const KERNEL_GREP: &str = "out of memory: Kill|Out of memory: Kill|Hardware Error|Machine check|EDAC|I/O error|medium error|AER:|PCIe Bus Error|nvme";

/// Corrected PCIe AER errors are recovered by the link and are chart-free noise on
/// consumer boards, so only uncorrected (non-fatal or fatal) AER errors count. Boot
/// banners such as `EDAC MC: Ver: 3.0.0` or `AER: enabled with IRQ` never match.
/// Loop, optical, floppy and zram devices are not disks.
pub fn classify(message: &str) -> Option<KernelEvent> {
    let lower = message.to_ascii_lowercase();
    if lower.contains("out of memory: kill") {
        let process = message
            .split_once("process ")
            .and_then(|(_, rest)| rest.split_once('(')?.1.split_once(')'))
            .map(|(name, _)| name.to_string());
        return Some(KernelEvent::Oom(process));
    }
    if message.contains("[Hardware Error]") || message.contains("Machine check events logged") {
        return Some(KernelEvent::Hardware("mce"));
    }
    if message.contains("EDAC") && (message.contains(" CE ") || message.contains(" UE ")) {
        return Some(KernelEvent::Hardware("edac"));
    }
    let virtual_dev = ["dev loop", "dev sr", "dev fd", "dev zram"]
        .iter()
        .any(|dev| message.contains(dev));
    if (message.contains("I/O error") && !virtual_dev)
        || message.contains("critical medium error")
        || (message.contains("nvme")
            && (lower.contains("timeout") || lower.contains("controller is down")))
    {
        return Some(KernelEvent::Hardware("disk_io"));
    }
    let aer =
        message.contains("PCIe Bus Error") || (message.contains("AER:") && lower.contains("error"));
    let corrected = message.contains("Corrected") && !message.contains("Uncorrected");
    if aer && !corrected {
        return Some(KernelEvent::Hardware("pcie_aer"));
    }
    None
}

pub async fn read_kernel_events(
    boot_id_path: &str,
    after: Option<&(String, String)>,
) -> Result<KernelRead> {
    // Every matching line advances the cursor; the engine classifies them.
    read_kernel(boot_id_path, after, KERNEL_GREP, |_| true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_parses_some_and_full_and_rejects_garbage() {
        let text = "some avg10=1.50 avg60=0.75 avg300=0.10 total=123456\nfull avg10=0.25 avg60=0.00 avg300=0.00 total=99\n";
        let (some, full) = parse_pressure(text).unwrap();
        assert_eq!(some.unwrap().avg60, 0.75);
        let full = full.unwrap();
        assert_eq!((full.avg10, full.total_us), (0.25, 99));
        // CPU on kernels without a full line.
        let (some, full) =
            parse_pressure("some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n").unwrap();
        assert!(some.is_some() && full.is_none());
        assert_eq!(
            parse_pressure("some avg10=x avg60=0 avg300=0 total=0"),
            None
        );
        assert_eq!(parse_pressure(""), None);
    }

    #[test]
    fn kernel_lines_classify_only_real_errors() {
        let oom = classify("Out of memory: Killed process 4321 (ollama_llama_se) total-vm:1kB");
        assert_eq!(oom, Some(KernelEvent::Oom(Some("ollama_llama_se".into()))));
        assert!(matches!(
            classify("Memory cgroup out of memory: Killed process 77 (cargo) total-vm:1kB"),
            Some(KernelEvent::Oom(Some(name))) if name == "cargo"
        ));
        for (line, kind) in [
            ("mce: [Hardware Error]: Machine check events logged", "mce"),
            ("EDAC MC0: 1 CE memory read error on CPU_SrcID#0", "edac"),
            (
                "I/O error, dev nvme0n1, sector 2048 op 0x0:(READ)",
                "disk_io",
            ),
            ("Buffer I/O error on dev sda1, logical block 0", "disk_io"),
            ("nvme nvme0: I/O 12 QID 3 timeout, aborting", "disk_io"),
            (
                "pcieport 0000:00:01.1: AER: Uncorrected (Non-Fatal) error received: 0000:01:00.0",
                "pcie_aer",
            ),
            (
                "pcieport 0000:00:01.1: PCIe Bus Error: severity=Uncorrected (Fatal), type=Transaction Layer",
                "pcie_aer",
            ),
        ] {
            assert_eq!(classify(line), Some(KernelEvent::Hardware(kind)), "{line}");
        }
        for line in [
            "EDAC MC: Ver: 3.0.0",
            "EDAC amd64: Node 0: DRAM ECC disabled.",
            "pcieport 0000:00:01.1: AER: enabled with IRQ 28",
            "pcieport 0000:00:01.1: AER: Corrected error received: 0000:01:00.0",
            "pcieport 0000:00:01.1: PCIe Bus Error: severity=Corrected, type=Physical Layer",
            "I/O error, dev loop3, sector 0 op 0x0:(READ)",
            "nvme nvme0: 16/0/0 default/read/poll queues",
            "oom_reaper: reaped process 4321 (x), now anon-rss:0kB",
            "MCE: In-kernel MCE decoding enabled.",
        ] {
            assert_eq!(classify(line), None, "{line}");
        }
    }

    fn show(id: &str, active: &str, sub: &str, restarts: u64) -> UnitShow {
        UnitShow {
            id: id.into(),
            description: String::new(),
            load_state: "loaded".into(),
            active_state: active.into(),
            sub_state: sub.into(),
            restarts: Some(restarts),
            main_pid: Some(100),
            control_group: Some(format!("/system.slice/{id}")),
        }
    }

    fn collected(at: i64, shows: Vec<UnitShow>, work: Option<u32>) -> Collected {
        let work = shows
            .iter()
            .filter(|s| s.active_state == "active")
            .map(|s| (s.id.clone(), work))
            .collect();
        let pressure = PressureResource {
            availability: Availability::Available,
            some: Some(PressureAverages {
                avg10: 2.0,
                avg60: 1.0,
                avg300: 0.5,
                total_us: 1,
            }),
            full: None,
            detail: None,
        };
        Collected {
            pressure: Pressure {
                cpu: pressure.clone(),
                memory: pressure.clone(),
                io: pressure,
            },
            journal: Ok(vec![(at * 1000 - 1, "kernel".into())]),
            ollama: OllamaLatency {
                availability: Availability::Available,
                latency_ms: Some(150.0),
                http_status: Some(200),
                observed_at_ms: at,
                detail: None,
            },
            units: Ok((vec![], shows, work)),
        }
    }

    #[test]
    fn restart_loops_runner_states_and_standby() {
        const MIN: i64 = 60_000;
        let mut store = Store::default();
        let runner = |store: &Store, unit: &str| {
            store
                .latest()
                .unwrap()
                .runners
                .into_iter()
                .find(|r| r.unit == unit)
                .unwrap()
        };
        // The standby runner is not loaded at all: standby, never failing.
        store.record(
            0,
            collected(0, vec![show(AMP_RUNNER, "active", "running", 5)], Some(0)),
        );
        assert_eq!(runner(&store, AMP_RUNNER).status, RunnerStatus::Idle);
        assert_eq!(runner(&store, STANDBY_RUNNER).status, RunnerStatus::Standby);
        let standby = UnitShow {
            load_state: "not-found".into(),
            ..show(STANDBY_RUNNER, "inactive", "dead", 0)
        };
        let failed_standby = show(STANDBY_RUNNER, "failed", "failed", 0);
        store.record(
            MIN,
            collected(
                MIN,
                vec![show(AMP_RUNNER, "active", "running", 5), standby],
                Some(2),
            ),
        );
        assert_eq!(runner(&store, AMP_RUNNER).status, RunnerStatus::Busy);
        assert_eq!(runner(&store, STANDBY_RUNNER).status, RunnerStatus::Standby);
        // The counter started at 5: old restarts are a baseline, not a loop.
        assert!(store.latest().unwrap().units.restarting.is_empty());
        for (minute, count) in [(2, 6), (3, 7)] {
            store.record(
                minute * MIN,
                collected(
                    minute * MIN,
                    vec![
                        show(AMP_RUNNER, "active", "running", count),
                        failed_standby.clone(),
                    ],
                    Some(0),
                ),
            );
        }
        assert_eq!(runner(&store, AMP_RUNNER).status, RunnerStatus::Idle);
        assert_eq!(runner(&store, STANDBY_RUNNER).status, RunnerStatus::Standby);
        store.record(
            4 * MIN,
            collected(
                4 * MIN,
                vec![show(AMP_RUNNER, "active", "running", 8)],
                Some(0),
            ),
        );
        assert_eq!(runner(&store, AMP_RUNNER).status, RunnerStatus::Failing);
        assert_eq!(
            store.unit_alert_input().unwrap().restarting,
            vec![(AMP_RUNNER.to_string(), 3)]
        );
        // 15 min after the last restart the window is clean again.
        store.record(
            20 * MIN,
            collected(
                20 * MIN,
                vec![show(AMP_RUNNER, "active", "running", 8)],
                Some(0),
            ),
        );
        assert!(store.unit_alert_input().unwrap().restarting.is_empty());
        // A manual restart resets NRestarts to 0: a new baseline, not a negative count.
        store.record(
            21 * MIN,
            collected(
                21 * MIN,
                vec![show(AMP_RUNNER, "active", "running", 0)],
                Some(0),
            ),
        );
        assert!(store.unit_alert_input().unwrap().restarting.is_empty());
        let auto = show(AMP_RUNNER, "activating", "auto-restart", 1);
        store.record(22 * MIN, collected(22 * MIN, vec![auto], None));
        assert_eq!(runner(&store, AMP_RUNNER).status, RunnerStatus::Failing);
    }

    #[test]
    fn history_buckets_rates_and_runner_states() {
        let mut store = Store::default();
        for i in 0..120 {
            let at = 1_000_000_000 + i * 30_000;
            let mut read = collected(at, vec![show(AMP_RUNNER, "active", "running", 0)], Some(0));
            if i == 7 {
                read.units = Ok((
                    vec![],
                    vec![show(AMP_RUNNER, "active", "running", 0)],
                    [(AMP_RUNNER.to_string(), Some(3))].into(),
                ));
            }
            if i == 9 {
                read.ollama.availability = Availability::Error;
            }
            store.record(at, read);
        }
        let start = 1_000_000_000;
        let raw = store.history(start, 3_600_000);
        assert_eq!(raw.len(), 120);
        // One new error entry per 30 s collection is 2 per minute.
        assert_eq!(raw[5].journal_errors, Some(1));
        assert_eq!(raw[5].journal_errors_per_min, Some(2.0));
        assert_eq!(raw[9].ollama_latency_ms, None);
        let day = store.history(start, 24 * 3_600_000);
        // 4 min buckets over one hour.
        assert!(day.len() >= 15 && day.len() <= 16, "{}", day.len());
        let busy = day
            .iter()
            .find(|p| p.amp_runner == Some(RunnerStatus::Busy))
            .unwrap();
        assert!(busy.ts_ms >= start + 7 * 30_000);
        assert_eq!(day.iter().filter(|p| p.ollama_ok == Some(false)).count(), 1);
        let total: u64 = day.iter().filter_map(|p| p.journal_errors).sum();
        assert_eq!(total, 120);
        assert!(day.iter().all(|p| {
            p.journal_errors_per_min
                .is_some_and(|r| (r - 2.0).abs() < 1e-9)
        }));
    }

    #[test]
    fn journal_counts_window_and_sources() {
        let now = 10 * 3_600_000;
        let us = |ms: i64| ms * 1000;
        let mut entries = vec![
            (us(now - 50 * 60_000), "smartd.service".to_string()),
            (us(now - 10 * 60_000), "kernel".to_string()),
            (us(now - 60_000), "kernel".to_string()),
        ];
        let summary = journal_summary(&entries, now);
        assert_eq!((summary.last_15m, summary.last_hour), (Some(2), Some(3)));
        assert_eq!(summary.top_sources[0].name, "kernel");
        entries.clear();
        assert_eq!(journal_summary(&entries, now).last_hour, Some(0));
        let parsed = parse_error_entries(concat!(
            "{\"__REALTIME_TIMESTAMP\":\"5\",\"_SYSTEMD_UNIT\":\"x.service\",\"SYSLOG_IDENTIFIER\":\"x\"}\n",
            "{\"__REALTIME_TIMESTAMP\":\"6\",\"SYSLOG_IDENTIFIER\":\"kernel\"}\n",
            "-- No entries --\n"
        ));
        assert_eq!(parsed, vec![(5, "x.service".into()), (6, "kernel".into())]);
    }

    #[test]
    fn systemctl_output_parses() {
        assert_eq!(
            parse_failed(
                "apt-daily.service loaded failed failed Daily apt\nfoo.mount loaded failed failed Foo\n"
            ),
            vec!["apt-daily.service", "foo.mount"]
        );
        let shows = parse_show(
            "Id=a.service\nLoadState=loaded\nActiveState=active\nSubState=running\nNRestarts=2\nMainPID=0\nControlGroup=\n\nId=b.service\nNRestarts=\nMainPID=42\nControlGroup=/system.slice/b.service\n",
        );
        assert_eq!(shows.len(), 2);
        assert_eq!(
            (
                shows[0].restarts,
                shows[0].main_pid,
                shows[0].control_group.clone()
            ),
            (Some(2), None, None)
        );
        assert_eq!((shows[1].restarts, shows[1].main_pid), (None, Some(42)));
    }

    #[test]
    fn systemd_run_units_are_not_host_units() {
        // factory-gpu, 2026-12-30: the CI runner's podman probes leave these failed.
        let failed = parse_failed(concat!(
            "run-p88512-i111133.service loaded failed failed [systemd-run] /usr/bin/podman info\n",
            "run-u7.service loaded failed failed [systemd-run] /bin/true\n",
            "run-backup.service loaded failed failed Nightly run backup\n",
            "apt-daily.service loaded failed failed [systemd-run] lookalike\n",
        ));
        assert_eq!(failed, vec!["run-backup.service", "apt-daily.service"]);
        let shows = parse_show(
            "Id=run-p88758-i85363.service\nDescription=[systemd-run] /usr/bin/podman ps\nNRestarts=0\n",
        );
        assert_eq!(shows[0].description, "[systemd-run] /usr/bin/podman ps");
        let mut store = Store::default();
        for (minute, count) in [(0, 0), (1, 3)] {
            let transient = UnitShow {
                description: "[systemd-run] /usr/bin/podman ps".into(),
                ..show(
                    "run-p88758-i85363.service",
                    "activating",
                    "auto-restart",
                    count,
                )
            };
            let named = show("run-backup.service", "activating", "auto-restart", count);
            store.record(
                minute * 60_000,
                collected(minute * 60_000, vec![transient, named], None),
            );
        }
        assert_eq!(
            store.unit_alert_input().unwrap().restarting,
            vec![("run-backup.service".to_string(), 3)]
        );
    }

    #[test]
    fn runner_work_follows_the_reboot_policy_rule() {
        let root = tempfile::tempdir().unwrap();
        let group = root
            .path()
            .join("sys/fs/cgroup/system.slice/amp-runner.service");
        std::fs::create_dir_all(group.join("nested")).unwrap();
        std::fs::write(group.join("cgroup.procs"), "100\n101\n").unwrap();
        std::fs::write(group.join("nested/cgroup.procs"), "").unwrap();
        let process = |pid: u32, ppid: u32, args: &str| {
            let dir = root.path().join(format!("proc/{pid}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("stat"), format!("{pid} (node (x)) S {ppid} 1 1")).unwrap();
            std::fs::write(dir.join("cmdline"), args.replace(' ', "\0")).unwrap();
        };
        process(100, 1, "amp runner");
        process(101, 100, "bun plugin-runtime.ts official-modes@1.2.3");
        let cgroup = "/system.slice/amp-runner.service";
        assert_eq!(work_processes(root.path(), cgroup, Some(100)), Some(0));
        std::fs::write(group.join("nested/cgroup.procs"), "102\n103\n").unwrap();
        process(102, 100, "cargo test");
        // 103 exited mid-read: skipped.
        assert_eq!(work_processes(root.path(), cgroup, Some(100)), Some(1));
        // A plugin runtime that is not the runner's direct child is work.
        process(102, 101, "bun plugin-runtime.ts official-modes@1.2.3");
        assert_eq!(work_processes(root.path(), cgroup, Some(100)), Some(1));
        assert_eq!(work_processes(root.path(), "/missing", Some(100)), None);
    }
}
