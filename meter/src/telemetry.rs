use crate::{AppState, db::Event, now_ms};
use serde_json::Value;
use shared::{
    GPU_DETAIL_HISTORY_MS, GpuDetail, GpuDetailsResponse, GpuProcess, GpuSample, GpuSamplerStatus,
};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
};
use tokio::process::Command;

/// The original six fields first (parsed strictly, as before), then the extended
/// fields, each optional. Every name is verified on the factory-gpu driver.
const QUERY_GPU: &str = "--query-gpu=index,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw,\
power.limit,fan.speed,pstate,clocks.current.graphics,clocks.max.graphics,clocks.current.sm,clocks.max.sm,\
clocks.current.memory,clocks.max.memory,pcie.link.gen.current,pcie.link.gen.max,pcie.link.width.current,\
pcie.link.width.max,utilization.encoder,utilization.decoder,clocks_event_reasons.active";
const QUERY_APPS: &str = "--query-compute-apps=pid,process_name,used_gpu_memory";
const PCI_DEVICES: &str = "/sys/bus/pci/devices";

async fn nvidia_smi(query: &str) -> Result<String, String> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Command::new("nvidia-smi")
            .args([query, "--format=csv,noheader,nounits"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "nvidia-smi timed out after 5 s".to_string())?
    .map_err(|e| format!("nvidia-smi: {e}"))?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(if output.stderr.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        })
        .trim()
        .to_owned();
        return Err(format!("nvidia-smi exited with {}: {text}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub async fn gpu() -> Result<Vec<GpuSample>, String> {
    Ok(read()
        .await?
        .into_iter()
        .map(|(sample, _)| sample)
        .collect())
}

pub async fn read() -> Result<Vec<(GpuSample, GpuDetail)>, String> {
    let rows = parse(&nvidia_smi(QUERY_GPU).await?, now_ms())?;
    if rows.is_empty() {
        return Err("nvidia-smi reported no GPUs".into());
    }
    Ok(rows)
}

/// A value the driver reports as a number, or `None` for `[N/A]`, `[Not Supported]`,
/// an empty or missing field.
fn optional(field: Option<&str>) -> Option<f64> {
    field?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn small(field: Option<&str>) -> Option<u8> {
    optional(field)
        .filter(|v| (0.0..=255.0).contains(v))
        .map(|v| v as u8)
}

pub fn parse(stdout: &str, ts: i64) -> Result<Vec<(GpuSample, GpuDetail)>, String> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            if fields.len() < 6 {
                return Err("unexpected nvidia-smi output".into());
            }
            let numbers = fields[..6]
                .iter()
                .map(|s| s.parse::<f64>().map_err(|e| format!("{s:?}: {e}")))
                .collect::<Result<Vec<_>, _>>()?;
            let sample = GpuSample {
                ts,
                index: numbers[0] as u32,
                memory_used_mib: numbers[1],
                memory_total_mib: numbers[2],
                utilization_percent: numbers[3],
                temperature_c: numbers[4],
                power_w: numbers[5],
            };
            let field = |i: usize| fields.get(i).copied();
            let detail = GpuDetail {
                ts,
                index: sample.index,
                utilization_percent: sample.utilization_percent,
                temperature_c: sample.temperature_c,
                power_w: sample.power_w,
                power_limit_w: optional(field(6)),
                fan_percent: optional(field(7)),
                pstate: field(8)
                    .and_then(|p| p.strip_prefix('P'))
                    .and_then(|p| p.parse().ok()),
                clock_graphics_mhz: optional(field(9)),
                clock_graphics_max_mhz: optional(field(10)),
                clock_sm_mhz: optional(field(11)),
                clock_sm_max_mhz: optional(field(12)),
                clock_memory_mhz: optional(field(13)),
                clock_memory_max_mhz: optional(field(14)),
                pcie_gen: small(field(15)),
                pcie_gen_max: small(field(16)),
                pcie_width: small(field(17)),
                pcie_width_max: small(field(18)),
                encoder_percent: optional(field(19)),
                decoder_percent: optional(field(20)),
                clock_event_reasons: field(21).and_then(|m| {
                    u64::from_str_radix(m.strip_prefix("0x").or(m.strip_prefix("0X"))?, 16).ok()
                }),
            };
            Ok((sample, detail))
        })
        .collect()
}

/// Rows are `pid, process_name, used_gpu_memory`. A name may contain commas, so the
/// first and last fields are fixed and the middle is the name. Lines without a
/// numeric PID (such as "No running processes found") are skipped.
pub fn parse_apps(stdout: &str) -> Vec<GpuProcess> {
    stdout
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.split_once(',')?;
            let (name, memory) = rest.rsplit_once(',')?;
            Some(GpuProcess {
                pid: pid.trim().parse().ok()?,
                process_name: name.trim().into(),
                used_memory_mib: optional(Some(memory)),
            })
        })
        .collect()
}

/// NVIDIA display controllers (vendor 0x10de, PCI class 0x03xxxx) under `root`;
/// None when the directory cannot be listed. Needs no privilege.
pub fn pci_gpus(root: &Path) -> Option<Vec<String>> {
    let read = |dir: &Path, name: &str| {
        std::fs::read_to_string(dir.join(name)).map(|s| s.trim().to_ascii_lowercase())
    };
    let mut found: Vec<String> = std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| {
            let dir = entry.path();
            read(&dir, "vendor").is_ok_and(|v| v == "0x10de")
                && read(&dir, "class").is_ok_and(|c| c.starts_with("0x03"))
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    Some(found)
}

/// Latest extended readings, sampler health and up to 24 h of in-memory history.
#[derive(Default)]
pub struct GpuStore {
    status: GpuSamplerStatus,
    latest: Vec<GpuDetail>,
    processes: Option<Vec<GpuProcess>>,
    history: VecDeque<GpuDetail>,
}

impl GpuStore {
    pub fn record(
        &mut self,
        now: i64,
        result: &Result<Vec<(GpuSample, GpuDetail)>, String>,
        processes: Option<Vec<GpuProcess>>,
        pci: Option<Vec<String>>,
    ) {
        let status = &mut self.status;
        status.checked_at_ms = Some(now);
        status.pci_present = pci.as_ref().map(|found| !found.is_empty());
        status.pci_devices = pci.unwrap_or_default();
        match result {
            Ok(rows) => {
                status.nvidia_smi = "ok".into();
                status.last_success_ms = Some(now);
                status.failing_since_ms = None;
                status.consecutive_failures = 0;
                status.error = None;
                self.latest = rows.iter().map(|(_, detail)| detail.clone()).collect();
                self.history.extend(self.latest.iter().cloned());
                self.processes = processes;
            }
            Err(error) => {
                status.nvidia_smi = "failed".into();
                status.failing_since_ms.get_or_insert(now);
                status.consecutive_failures = status.consecutive_failures.saturating_add(1);
                status.error = Some(error.chars().take(500).collect());
                self.latest.clear();
                self.processes = None;
            }
        }
        while self
            .history
            .front()
            .is_some_and(|d| d.ts < now - GPU_DETAIL_HISTORY_MS)
        {
            self.history.pop_front();
        }
    }

    pub fn details(&self) -> GpuDetailsResponse {
        let mut status = self.status.clone();
        if status.checked_at_ms.is_none() {
            status.nvidia_smi = "pending".into();
        }
        GpuDetailsResponse {
            status,
            gpus: self.latest.clone(),
            processes: self.processes.clone(),
            history_since_ms: self.history.front().map(|d| d.ts),
        }
    }

    pub fn history(&self, since: i64) -> Vec<GpuDetail> {
        let start = self.history.partition_point(|d| d.ts < since);
        self.history.range(start..).cloned().collect()
    }
}

pub async fn refresh_hosts(state: &AppState) -> Result<(), String> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Command::new("tailscale")
            .args(["status", "--json"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    let mut hosts = HashMap::new();
    for peer in value["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|p| p.values())
        .chain(std::iter::once(&value["Self"]))
    {
        if let (Some(name), Some(ips)) =
            (peer["HostName"].as_str(), peer["TailscaleIPs"].as_array())
        {
            for ip in ips.iter().filter_map(Value::as_str) {
                hosts.insert(ip.to_owned(), name.to_owned());
            }
        }
    }
    *state.hosts.write().unwrap() = hosts;
    Ok(())
}

pub fn start(state: AppState, seconds: u64) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut samples = tokio::time::interval(std::time::Duration::from_secs(seconds));
        let mut hosts = tokio::time::interval(std::time::Duration::from_secs(300));
        let mut maintenance = tokio::time::interval(std::time::Duration::from_secs(300));
        let mut optimized = std::time::Instant::now();
        loop {
            tokio::select! {
                _ = samples.tick() => {
                    let result = read().await;
                    // One more call only when the GPU answered; a failure there loses
                    // only the process list, never the sample.
                    let processes = match &result {
                        Ok(_) => match nvidia_smi(QUERY_APPS).await {
                            Ok(stdout) => Some(parse_apps(&stdout)),
                            Err(error) => {
                                tracing::warn!(%error, "GPU process query failed");
                                None
                            }
                        },
                        Err(_) => None,
                    };
                    let pci = pci_gpus(Path::new(PCI_DEVICES));
                    match &result {
                        Ok(rows) => state.db.send(Event::Gpu(rows.iter().map(|(sample, _)| sample.clone()).collect())),
                        Err(error) => {
                            tracing::warn!(%error, "GPU sampling failed");
                            state.db.send(Event::Gpu(Vec::new()));
                        },
                    }
                    state.gpu.write().unwrap().record(now_ms(), &result, processes, pci);
                },
                _ = hosts.tick() => if let Err(error) = refresh_hosts(&state).await { tracing::warn!(%error, "Tailscale refresh failed"); },
                _ = maintenance.tick() => {
                    // Startup catch-up (first tick is immediate), then every five minutes.
                    let _ = state.db.rollups().await;
                    // Prunes only rows the run above has verifiably rolled up.
                    let _ = state.db.retain(crate::now_ms()).await;
                    let optimize = optimized.elapsed().as_secs() >= 86_400;
                    match state.db.maintain(optimize).await {
                        Ok(()) if optimize => optimized = std::time::Instant::now(),
                        Ok(()) => (),
                        Err(error) => tracing::warn!(%error, "SQLite maintenance failed"),
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: &str = "0, 1234, 12288, 0, 41, 14.52, 170.00, 0, P8, 210, 2145, 210, 2145, 405, 7501, 1, 4, 16, 16, 0, 0, 0x0000000000000001\n";

    #[test]
    fn parses_all_fields_from_the_real_driver_line() {
        let rows = parse(IDLE, 7).unwrap();
        assert_eq!(rows.len(), 1);
        let (sample, detail) = &rows[0];
        assert_eq!(
            (
                sample.ts,
                sample.index,
                sample.memory_used_mib,
                sample.memory_total_mib
            ),
            (7, 0, 1234.0, 12288.0)
        );
        assert_eq!(
            (
                sample.utilization_percent,
                sample.temperature_c,
                sample.power_w
            ),
            (0.0, 41.0, 14.52)
        );
        assert_eq!(
            *detail,
            GpuDetail {
                ts: 7,
                index: 0,
                utilization_percent: 0.0,
                temperature_c: 41.0,
                power_w: 14.52,
                power_limit_w: Some(170.0),
                fan_percent: Some(0.0),
                pstate: Some(8),
                clock_graphics_mhz: Some(210.0),
                clock_graphics_max_mhz: Some(2145.0),
                clock_sm_mhz: Some(210.0),
                clock_sm_max_mhz: Some(2145.0),
                clock_memory_mhz: Some(405.0),
                clock_memory_max_mhz: Some(7501.0),
                pcie_gen: Some(1),
                pcie_gen_max: Some(4),
                pcie_width: Some(16),
                pcie_width_max: Some(16),
                encoder_percent: Some(0.0),
                decoder_percent: Some(0.0),
                clock_event_reasons: Some(1),
            }
        );
    }

    #[test]
    fn unavailable_extended_fields_never_break_the_original_six() {
        // [N/A] and [Not Supported] in every extended column, as on a driver without them.
        let line = format!(
            "1, 10, 20, 30, 40, 50{}\n",
            ", [N/A], [Not Supported], [N/A]".repeat(5) + ", [N/A]"
        );
        let rows = parse(&line, 1).unwrap();
        let (sample, detail) = &rows[0];
        assert_eq!((sample.index, sample.power_w), (1, 50.0));
        assert_eq!(
            *detail,
            GpuDetail {
                ts: 1,
                index: 1,
                utilization_percent: 30.0,
                temperature_c: 40.0,
                power_w: 50.0,
                ..Default::default()
            }
        );
        // An older output with only the original six fields still parses.
        let rows = parse("0, 1, 2, 3, 4, 5\n", 1).unwrap();
        assert_eq!(rows[0].1.pstate, None);
        // A malformed bitmask and a P-state without a number are unknown, not zero.
        let rows = parse(
            "0, 1, 2, 3, 4, 5, 6, 7, P?, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 1x\n",
            1,
        )
        .unwrap();
        assert_eq!(
            (rows[0].1.pstate, rows[0].1.clock_event_reasons),
            (None, None)
        );
        // The original fields stay strict: [N/A] power is an error, as before.
        assert!(parse("0, 1, 2, 3, 4, [N/A], 170.00\n", 1).is_err());
        assert!(parse("0, 1, 2\n", 1).is_err());
    }

    #[test]
    fn parses_compute_apps_including_empty_and_odd_rows() {
        assert_eq!(parse_apps(""), vec![]);
        assert_eq!(parse_apps("No running processes found\n"), vec![]);
        assert_eq!(
            parse_apps("4242, /usr/local/bin/ollama, 9120\n77, /opt/a,b/run, [N/A]\n"),
            vec![
                GpuProcess {
                    pid: 4242,
                    process_name: "/usr/local/bin/ollama".into(),
                    used_memory_mib: Some(9120.0)
                },
                GpuProcess {
                    pid: 77,
                    process_name: "/opt/a,b/run".into(),
                    used_memory_mib: None
                },
            ]
        );
    }

    #[test]
    fn finds_nvidia_display_controllers_on_pci() {
        let root = tempfile::tempdir().unwrap();
        for (address, vendor, class) in [
            ("0000:2b:00.0", "0x10de", "0x030000"),
            ("0000:2b:00.1", "0x10de", "0x040300"), // the card's HDMI audio function
            ("0000:00:02.0", "0x8086", "0x030000"),
        ] {
            let dir = root.path().join(address);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
            std::fs::write(dir.join("class"), format!("{class}\n")).unwrap();
        }
        assert_eq!(
            pci_gpus(root.path()),
            Some(vec!["0000:2b:00.0".to_string()])
        );
        std::fs::remove_dir_all(root.path().join("0000:2b:00.0")).unwrap();
        assert_eq!(pci_gpus(root.path()), Some(vec![]));
        assert_eq!(pci_gpus(&root.path().join("missing")), None);
    }

    #[test]
    fn store_tracks_failure_streaks_and_keeps_24h_of_history() {
        let mut store = GpuStore::default();
        assert_eq!(store.details().status.nvidia_smi, "pending");
        let ok = |ts| parse(IDLE, ts);
        store.record(
            1_000,
            &ok(1_000),
            Some(vec![]),
            Some(vec!["0000:2b:00.0".into()]),
        );
        let details = store.details();
        assert_eq!(
            (details.status.nvidia_smi.as_str(), details.gpus.len()),
            ("ok", 1)
        );
        assert_eq!(details.processes, Some(vec![]));
        assert_eq!(details.status.pci_present, Some(true));
        for at in [16_000, 31_000] {
            store.record(at, &Err("NVIDIA-SMI has failed".into()), None, Some(vec![]));
        }
        let details = store.details();
        assert_eq!(details.status.nvidia_smi, "failed");
        assert_eq!(details.status.consecutive_failures, 2);
        assert_eq!(details.status.failing_since_ms, Some(16_000));
        assert_eq!(details.status.last_success_ms, Some(1_000));
        assert_eq!(
            (details.status.pci_present, details.gpus.len()),
            (Some(false), 0)
        );
        assert_eq!(details.processes, None);
        let later = 1_000 + GPU_DETAIL_HISTORY_MS + 1;
        store.record(later, &ok(later), None, None);
        let details = store.details();
        assert_eq!(
            (
                details.status.consecutive_failures,
                details.status.failing_since_ms
            ),
            (0, None)
        );
        assert_eq!(details.status.pci_present, None);
        assert_eq!(details.history_since_ms, Some(later));
        assert_eq!(store.history(0).len(), 1);
        assert_eq!(store.history(later + 1).len(), 0);
    }
}
