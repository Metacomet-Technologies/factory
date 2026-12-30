//! factory-mac: the macOS collector (docs/devices-ingest.md, "macOS agent").
//!
//! The agent runs as a root launchd daemon on the Mac mini. Each fast sample reads
//! CPU, memory, mounts, network counters, uptime and clock sync from the kernel
//! (`sys`, macOS only) and adds the newest slow readings, which one background thread
//! refreshes on their own schedules: thermal pressure (powermetrics, root), SSD SMART
//! status (diskutil), failed launchd jobs, crash reports, pending macOS updates, Time
//! Machine, the GitHub runner, Xcode DerivedData and simulators. Commands run with a
//! deadline and their failures are encoded on their own sub-block.
//!
//! Everything but `sys` is portable, so the parsers, the sample and the offline cache
//! cleanup are tested on Linux.
use crate::{AGENT_NAME, AGENT_VERSION, Local, LocalCheck, conform};
use factory_api::devices::{
    self, Availability, BackupView, ClockView, CollectorHealth, Cooling, Cpu, DiskIo, Filesystem,
    HostIdentity, Metric, Network, Ram, RebootView,
};
use factory_api::devices_ingest::{DeviceSampleV1, SampleAgent, SampleMaintenance};
use factory_api::macos::{
    CrashReport, CrashReports, DataVolume, DerivedData, Fans, GithubRunner, LOW_FREE_PERCENT,
    LaunchdJob, LaunchdJobs, MacOs, MemoryPressure, Simulators, SoftwareUpdates, SsdHealth,
    ThermalPressure, TimeMachine,
};
use std::{
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tracing::{info, warn};

pub use factory_api::macos::DEVICE_ID;
const DATA: &str = "/System/Volumes/Data";
const DAY_MS: i64 = 86_400_000;
const FANS: &str = "macOS 27 powermetrics has no fan or SMC sampler; reading fans needs a new tool";
/// One offline cleanup per hour at most.
const CLEANUP_EVERY: Duration = Duration::from_secs(3600);

// ---------- commands ----------

/// A finished command: exit code (None when killed by a signal) and up to 1 MiB of
/// each stream. Some tools report results on stderr (`softwareupdate`: "No new
/// software available.").
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    fn both(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }
}

/// Run `program` to completion within `timeout`, killing it after. Err is the failure
/// kind: not found, spawn error or timeout.
pub fn run(program: &str, args: &[&str], timeout: Duration) -> Result<Output, String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    fn drain(mut stream: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stream.by_ref().take(1 << 20).read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    }
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out after {} s", timeout.as_secs()));
            }
            Err(error) => return Err(format!("{program}: {error}")),
        }
    };
    let read = |reader: std::thread::JoinHandle<String>| {
        reader
            .join()
            .map_err(|_| format!("{program}: output reader failed"))
    };
    Ok(Output {
        code: status.code(),
        stdout: read(stdout)?,
        stderr: read(stderr)?,
    })
}

/// Stdout of a command that must exit 0.
fn ok(result: Result<Output, String>, program: &str) -> Result<String, String> {
    let output = result?;
    match output.code {
        Some(0) => Ok(output.stdout),
        Some(code) => Err(format!("{program} exited with {code}")),
        None => Err(format!("{program} was killed")),
    }
}

// ---------- parsers ----------

/// `powermetrics --samplers thermal`: `Current pressure level: Nominal`.
pub fn thermal_level(text: &str) -> Option<&'static str> {
    let level = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Current pressure level:"))?
        .trim()
        .to_ascii_lowercase();
    factory_api::macos::THERMAL_LEVELS
        .iter()
        .find(|known| **known == level)
        .copied()
}

/// `diskutil list internal physical`: the whole-disk identifiers, such as `disk0`.
pub fn internal_disks(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains("(internal, physical)"))
        .filter_map(|line| line.split_whitespace().next()?.strip_prefix("/dev/"))
        .map(str::to_owned)
        .collect()
}

/// `diskutil info diskN`: (media name, SMART status).
pub fn smart_status(text: &str) -> (Option<String>, Option<String>) {
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == name)
                .then(|| value.trim().to_string())
                .filter(|v| !v.is_empty())
        })
    };
    (field("Device / Media Name"), field("SMART Status"))
}

/// An SSD sub-block from its `diskutil info`. Only `Verified` (healthy) and `Failing`
/// are readings; anything else, `Not Supported` included, is `unsupported`.
pub fn ssd_block(device: &str, info: Result<String, String>, at: i64) -> SsdHealth {
    let mut ssd = SsdHealth {
        device: device.into(),
        model: None,
        availability: Availability::Error,
        observed_at_ms: at,
        smart_status: None,
        healthy: None,
        detail: None,
    };
    match info {
        Err(error) => ssd.detail = Some(error),
        Ok(text) => {
            let (model, status) = smart_status(&text);
            ssd.model = model;
            match status.as_deref() {
                Some("Verified") => {
                    (ssd.availability, ssd.healthy) = (Availability::Available, Some(true))
                }
                Some("Failing") => {
                    (ssd.availability, ssd.healthy) = (Availability::Available, Some(false))
                }
                Some(other) => {
                    ssd.availability = Availability::Unsupported;
                    ssd.detail = Some(format!("diskutil SMART Status: {other}"));
                }
                None => {
                    ssd.availability = Availability::Unsupported;
                    ssd.detail = Some("diskutil reports no SMART status".into());
                }
            }
            if ssd.availability == Availability::Available {
                ssd.smart_status = status;
            }
        }
    }
    ssd
}

/// `launchctl list`: loaded jobs that are not running (`-` PID) with a non-zero status.
pub fn failed_jobs(text: &str, domain: &str) -> Vec<LaunchdJob> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let (pid, status, label) = (fields.next()?, fields.next()?, fields.next()?);
            let status: i64 = status.trim().parse().ok()?;
            (pid.trim() == "-" && status != 0).then(|| LaunchdJob {
                label: label.trim().into(),
                domain: domain.into(),
                last_exit: status,
            })
        })
        .collect()
}

/// `softwareupdate -l --no-scan`: (pending, restart required, titles). None when the
/// output is neither a list nor "No new software available".
pub fn updates(text: &str) -> Option<(i64, bool, Vec<String>)> {
    if text.contains("No new software available") {
        return Some((0, false, vec![]));
    }
    let labels = text
        .lines()
        .filter(|line| line.trim_start().starts_with("* Label:"))
        .count() as i64;
    if labels == 0 {
        return None;
    }
    let restart = text
        .lines()
        .any(|line| line.contains("Action: restart") || line.contains("[restart]"));
    let titles = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Title:"))
        .map(|rest| rest.split(',').next().unwrap_or(rest).trim().to_string())
        .collect();
    Some((labels, restart, titles))
}

/// `tmutil status`: `Running = 1;`.
pub fn tm_running(text: &str) -> Option<bool> {
    text.lines().find_map(|line| {
        let value = line
            .trim()
            .strip_prefix("Running = ")?
            .trim_end_matches(';');
        Some(value.trim() == "1")
    })
}

/// The `YYYY-MM-DD-HHMMSS` a Time Machine backup path ends with, as Unix ms in the
/// Mac's local time zone.
pub fn backup_ms(path: &str) -> Option<i64> {
    let name = path.trim().trim_end_matches('/').rsplit('/').next()?;
    let stamp = name.split('.').next()?;
    let parts: Vec<&str> = stamp.split('-').collect();
    let [y, mo, d, hms] = parts.as_slice() else {
        return None;
    };
    if hms.len() != 6 {
        return None;
    }
    let number = |s: &str| s.parse::<i32>().ok();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = number(y)? - 1900;
    tm.tm_mon = number(mo)? - 1;
    tm.tm_mday = number(d)?;
    tm.tm_hour = number(&hms[0..2])?;
    tm.tm_min = number(&hms[2..4])?;
    tm.tm_sec = number(&hms[4..6])?;
    tm.tm_isdst = -1;
    let seconds = unsafe { libc::mktime(&mut tm) };
    (seconds > 0).then_some(seconds as i64 * 1000)
}

/// The process name in a diagnostic report file name (`xcodebuild-2026-12-22-165820.ips`,
/// `Simulator_2026-12-22-224339_host.crash`). None for anything that is not a crash
/// report: other extensions and memory (Jetsam) reports.
pub fn crash_process(name: &str) -> Option<String> {
    let stem = name
        .strip_suffix(".ips")
        .or_else(|| name.strip_suffix(".crash"))?;
    if stem.starts_with("JetsamEvent") {
        return None;
    }
    let cut = stem
        .char_indices()
        .find(|(i, c)| {
            let rest = &stem.as_bytes()[i + 1..];
            matches!(c, '-' | '_')
                && rest.len() >= 4
                && rest[..4].iter().all(u8::is_ascii_digit)
                && rest.starts_with(b"20")
        })
        .map_or(stem.len(), |(i, _)| i);
    let process = stem[..cut].trim();
    (!process.is_empty()).then(|| process.to_string())
}

/// Which CI processes are running, from `ps -axo comm=` (full executable paths).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Processes {
    pub listener: bool,
    pub worker: bool,
    /// xcodebuild, Xcode's build service or a runner job: a build may be writing
    /// DerivedData.
    pub building: bool,
}

pub fn processes(text: &str) -> Processes {
    let mut found = Processes::default();
    for line in text.lines() {
        let name = line.trim().rsplit('/').next().unwrap_or_default();
        match name {
            "Runner.Listener" => found.listener = true,
            "Runner.Worker" => found.worker = true,
            "xcodebuild" | "XCBBuildService" | "SWBBuildService" => found.building = true,
            _ => {}
        }
    }
    found.building |= found.worker;
    found
}

// ---------- slow readings ----------

/// Where slow readings come from. `root` is `/` on the Mac and a fixture in tests;
/// `ci_user` owns DerivedData, simulators, the runner and user crash reports.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
    pub ci_user: Option<String>,
}

impl Paths {
    fn under(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    pub fn home(&self) -> Option<PathBuf> {
        let user = self.ci_user.as_deref()?;
        valid_user(user).then(|| self.under(&format!("Users/{user}")))
    }

    pub fn derived_data(&self) -> Option<PathBuf> {
        Some(self.home()?.join("Library/Developer/Xcode/DerivedData"))
    }

    pub fn data_volume(&self) -> PathBuf {
        self.under(DATA)
    }
}

/// A short POSIX user name, so it can never name a path outside /Users.
pub fn valid_user(user: &str) -> bool {
    (1..=32).contains(&user.len())
        && user
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && user.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
        && !user.contains("..")
}

fn not_root() -> bool {
    unsafe { libc::geteuid() != 0 }
}

pub fn thermal(at: i64, read: impl FnOnce() -> Result<Output, String>) -> ThermalPressure {
    let mut block = ThermalPressure {
        availability: Availability::Error,
        observed_at_ms: at,
        level: None,
        detail: None,
    };
    match ok(read(), "powermetrics").map(|text| thermal_level(&text)) {
        Ok(Some(level)) => {
            block.availability = Availability::Available;
            block.level = Some(level.into());
        }
        Ok(None) => block.detail = Some("powermetrics printed no known pressure level".into()),
        Err(error) => block.detail = Some(error),
    }
    block
}

pub fn launchd(at: i64, lists: Vec<(&str, Result<Output, String>)>) -> LaunchdJobs {
    let mut failed = Vec::new();
    let mut errors = Vec::new();
    let mut readable = false;
    for (domain, result) in lists {
        match ok(result, "launchctl") {
            Ok(text) => {
                readable = true;
                failed.extend(failed_jobs(&text, domain));
            }
            Err(error) => errors.push(format!("{domain}: {error}")),
        }
    }
    let count = failed.len() as i64;
    failed.sort_by(|a, b| {
        (a.label.starts_with("com.apple."), &a.label)
            .cmp(&(b.label.starts_with("com.apple."), &b.label))
    });
    LaunchdJobs {
        availability: if readable {
            Availability::Available
        } else {
            Availability::Error
        },
        observed_at_ms: at,
        failed_count: Some(count),
        failed,
        detail: (!errors.is_empty()).then(|| errors.join("; ")),
    }
}

/// Crash reports in `dirs` modified in the 24 h before `at`; the newest 8 listed.
pub fn crashes(at: i64, dirs: &[PathBuf]) -> CrashReports {
    let mut found = Vec::new();
    let mut errors = Vec::new();
    let mut readable = 0;
    for dir in dirs {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                errors.push(format!("{}: {error}", dir.display()));
                continue;
            }
        };
        readable += 1;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(process) = crash_process(&name) else {
                continue;
            };
            let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            let ms = modified
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            if (0..DAY_MS).contains(&(at - ms)) {
                found.push(CrashReport { process, at_ms: ms });
            }
        }
    }
    found.sort_by_key(|c| std::cmp::Reverse(c.at_ms));
    let total = found.len() as i64;
    found.truncate(8);
    CrashReports {
        availability: if readable > 0 || errors.is_empty() {
            Availability::Available
        } else {
            Availability::Error
        },
        observed_at_ms: at,
        last_24h: Some(total),
        recent: found,
        detail: (!errors.is_empty()).then(|| errors.join("; ")),
    }
}

pub fn software_updates(at: i64, read: Result<Output, String>) -> SoftwareUpdates {
    let mut block = SoftwareUpdates {
        availability: Availability::Error,
        observed_at_ms: at,
        pending: None,
        restart_required: None,
        titles: vec![],
        detail: None,
    };
    match read.map(|o| updates(&o.both())) {
        Ok(Some((pending, restart, titles))) => {
            block.availability = Availability::Available;
            block.pending = Some(pending);
            block.restart_required = Some(restart);
            block.titles = titles;
        }
        Ok(None) => block.detail = Some("softwareupdate output not recognized".into()),
        Err(error) => block.detail = Some(error),
    }
    block
}

pub fn time_machine(
    at: i64,
    destinations: Result<Output, String>,
    status: impl FnOnce() -> Result<Output, String>,
    latest: impl FnOnce() -> Result<Output, String>,
) -> TimeMachine {
    let mut block = TimeMachine {
        availability: Availability::Error,
        observed_at_ms: at,
        running: None,
        last_backup_ms: None,
        detail: None,
    };
    let destinations = match destinations {
        Ok(output) => output.both(),
        Err(error) => {
            block.detail = Some(error);
            return block;
        }
    };
    if destinations.contains("No destinations configured") {
        block.availability = Availability::Unsupported;
        block.detail = Some("No Time Machine destination is configured".into());
        return block;
    }
    match ok(status(), "tmutil status").map(|text| tm_running(&text)) {
        Ok(Some(running)) => {
            block.availability = Availability::Available;
            block.running = Some(running);
            match ok(latest(), "tmutil latestbackup") {
                Ok(path) => block.last_backup_ms = backup_ms(&path),
                Err(error) => {
                    block.detail = Some(format!(
                        "last backup unknown: {error} (needs Full Disk Access)"
                    ))
                }
            }
        }
        Ok(None) => block.detail = Some("tmutil status has no Running field".into()),
        Err(error) => block.detail = Some(error),
    }
    block
}

/// factory-mac's own runner supervisor, a system LaunchDaemon.
pub const SUPERVISOR: &str = "tech.metacomet.factory-mac-runner";

/// A runner launchd job as launchd reports it (`launchctl print`, read only).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JobState {
    Running,
    Loaded,
    NotLoaded,
}

/// Installed runner launchd jobs from their plists, as (label, domain), in order of
/// preference: the factory-mac supervisor daemon, GitHub's `actions.runner.*` daemons,
/// then the CI user's `actions.runner.*` agents. `domain` is `system` or `user`.
pub fn runner_jobs(paths: &Paths) -> Vec<(String, &'static str)> {
    let plists = |dir: PathBuf, matches: &dyn Fn(&str) -> bool| -> Vec<String> {
        let mut labels: Vec<String> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|n| n.strip_suffix(".plist").map(str::to_string))
            .filter(|l| matches(l))
            .collect();
        labels.sort();
        labels
    };
    let github = |l: &str| l.starts_with("actions.runner.");
    let daemons = paths.under("Library/LaunchDaemons");
    let mut jobs: Vec<(String, &'static str)> = plists(daemons.clone(), &|l| l == SUPERVISOR)
        .into_iter()
        .chain(plists(daemons, &github))
        .map(|l| (l, "system"))
        .collect();
    if let Some(home) = paths.home() {
        jobs.extend(
            plists(home.join("Library/LaunchAgents"), &github)
                .into_iter()
                .map(|l| (l, "user")),
        );
    }
    jobs
}

/// The runner: `label` is the job launchd runs (else the first loaded, else the first
/// installed); `detail` names the other installed runner jobs and their state. Online
/// and busy come from the `Runner.Listener` and `Runner.Worker` processes. Nothing
/// here loads, unloads or signals a runner.
pub fn runner(
    at: i64,
    paths: &Paths,
    state: impl Fn(&str, &str) -> JobState,
    ps: Result<Output, String>,
) -> GithubRunner {
    let jobs: Vec<_> = runner_jobs(paths)
        .into_iter()
        .map(|(label, domain)| {
            let s = state(&label, domain);
            (label, domain, s)
        })
        .collect();
    let active = [JobState::Running, JobState::Loaded, JobState::NotLoaded]
        .iter()
        .find_map(|want| jobs.iter().position(|j| j.2 == *want));
    let mut block = GithubRunner {
        availability: Availability::Unsupported,
        observed_at_ms: at,
        label: active.map(|i| jobs[i].0.clone()),
        online: None,
        busy: None,
        detail: None,
    };
    let Some(active) = active else {
        block.detail = Some(format!(
            "no {SUPERVISOR} or actions.runner.* launchd job is installed"
        ));
        return block;
    };
    let others: Vec<String> = jobs
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != active)
        .map(|(_, (label, domain, s))| {
            let s = match s {
                JobState::Running => "running",
                JobState::Loaded => "loaded, not running",
                JobState::NotLoaded => "not loaded",
            };
            format!("{label} ({domain}, {s})")
        })
        .collect();
    if !others.is_empty() {
        block.detail = Some(format!("also installed: {}", others.join("; ")));
    }
    match ok(ps, "ps") {
        Ok(text) => {
            let found = processes(&text);
            block.availability = Availability::Available;
            block.online = Some(found.listener);
            block.busy = Some(found.worker);
        }
        Err(error) => {
            block.availability = Availability::Error;
            block.detail = Some(error);
        }
    }
    block
}

/// `launchctl print system/<label>` or `gui/<uid>/<label>`: read only.
fn job_state(label: &str, domain: &str, ci_uid: Option<u32>) -> JobState {
    let target = match (domain, ci_uid) {
        ("system", _) => format!("system/{label}"),
        (_, Some(uid)) => format!("gui/{uid}/{label}"),
        _ => return JobState::NotLoaded,
    };
    match ok(
        run(LAUNCHCTL, &["print", &target], Duration::from_secs(10)),
        "launchctl print",
    ) {
        Ok(text) if text.lines().any(|l| l.trim() == "state = running") => JobState::Running,
        Ok(_) => JobState::Loaded,
        Err(_) => JobState::NotLoaded,
    }
}

/// Allocated bytes under `dir` (like `du`), without following symlinks. Err when the
/// walk passes `budget`.
pub fn tree_bytes(dir: &Path, budget: Duration) -> Result<u64, String> {
    let started = Instant::now();
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        if started.elapsed() > budget {
            return Err(format!("size walk passed {} s", budget.as_secs()));
        }
        let Ok(entries) = fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            total = total.saturating_add(meta.blocks().saturating_mul(512));
            if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    Ok(total)
}

pub fn derived_data(at: i64, paths: &Paths) -> DerivedData {
    let mut block = DerivedData {
        availability: Availability::Unsupported,
        observed_at_ms: at,
        bytes: None,
        detail: None,
    };
    let Some(dir) = paths.derived_data() else {
        block.detail = Some("no CI user configured (--ci-user)".into());
        return block;
    };
    match dir.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            block.availability = Availability::Available;
            block.bytes = Some(0);
        }
        Err(error) => {
            block.availability = Availability::Error;
            block.detail = Some(error.to_string());
        }
        Ok(_) => match tree_bytes(&dir, Duration::from_secs(120)) {
            Ok(bytes) => {
                block.availability = Availability::Available;
                block.bytes = Some(bytes.min((1u64 << 53) - 1) as i64);
            }
            Err(error) => {
                block.availability = Availability::Error;
                block.detail = Some(error);
            }
        },
    }
    block
}

/// Simulator devices: directories with a `device.plist` in the CI user's device set.
pub fn simulators(at: i64, paths: &Paths) -> Simulators {
    let mut block = Simulators {
        availability: Availability::Unsupported,
        observed_at_ms: at,
        count: None,
        detail: None,
    };
    let Some(home) = paths.home() else {
        block.detail = Some("no CI user configured (--ci-user)".into());
        return block;
    };
    match fs::read_dir(home.join("Library/Developer/CoreSimulator/Devices")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            block.availability = Availability::Available;
            block.count = Some(0);
        }
        Err(error) => {
            block.availability = Availability::Error;
            block.detail = Some(error.to_string());
        }
        Ok(entries) => {
            block.availability = Availability::Available;
            block.count = Some(
                entries
                    .flatten()
                    .filter(|e| e.path().join("device.plist").is_file())
                    .count() as i64,
            );
        }
    }
    block
}

fn pending<T>(at: i64, make: impl FnOnce(Availability, i64, Option<String>) -> T) -> T {
    make(Availability::Stale, at, Some("not read yet".into()))
}

/// The newest slow readings, shared by the background thread and the sampler.
#[derive(Debug, Clone)]
pub struct Slow {
    pub thermal: ThermalPressure,
    pub ssd: Vec<SsdHealth>,
    pub launchd: LaunchdJobs,
    pub crashes: CrashReports,
    pub updates: SoftwareUpdates,
    pub time_machine: TimeMachine,
    pub runner: GithubRunner,
    pub derived_data: DerivedData,
    pub simulators: Simulators,
}

impl Slow {
    pub fn new(at: i64) -> Self {
        Self {
            thermal: pending(at, |availability, observed_at_ms, detail| ThermalPressure {
                availability,
                observed_at_ms,
                level: None,
                detail,
            }),
            ssd: vec![],
            launchd: pending(at, |availability, observed_at_ms, detail| LaunchdJobs {
                availability,
                observed_at_ms,
                failed_count: None,
                failed: vec![],
                detail,
            }),
            crashes: pending(at, |availability, observed_at_ms, detail| CrashReports {
                availability,
                observed_at_ms,
                last_24h: None,
                recent: vec![],
                detail,
            }),
            updates: pending(at, |availability, observed_at_ms, detail| SoftwareUpdates {
                availability,
                observed_at_ms,
                pending: None,
                restart_required: None,
                titles: vec![],
                detail,
            }),
            time_machine: pending(at, |availability, observed_at_ms, detail| TimeMachine {
                availability,
                observed_at_ms,
                running: None,
                last_backup_ms: None,
                detail,
            }),
            runner: pending(at, |availability, observed_at_ms, detail| GithubRunner {
                availability,
                observed_at_ms,
                label: None,
                online: None,
                busy: None,
                detail,
            }),
            derived_data: pending(at, |availability, observed_at_ms, detail| DerivedData {
                availability,
                observed_at_ms,
                bytes: None,
                detail,
            }),
            simulators: pending(at, |availability, observed_at_ms, detail| Simulators {
                availability,
                observed_at_ms,
                count: None,
                detail,
            }),
        }
    }
}

impl Slow {
    /// Every item has been read at least once.
    pub fn ready(&self) -> bool {
        [
            self.thermal.availability,
            self.launchd.availability,
            self.crashes.availability,
            self.updates.availability,
            self.time_machine.availability,
            self.runner.availability,
            self.derived_data.availability,
            self.simulators.availability,
        ]
        .iter()
        .all(|a| *a != Availability::Stale)
            && !self.ssd.is_empty()
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

const LAUNCHCTL: &str = "/bin/launchctl";

/// The CI user's uid, for `launchctl asuser`.
fn uid_of(user: &str) -> Option<u32> {
    let name = std::ffi::CString::new(user).ok()?;
    let entry = unsafe { libc::getpwnam(name.as_ptr()) };
    (!entry.is_null()).then(|| unsafe { (*entry).pw_uid })
}

/// One slow item: how often it runs and how it updates `Slow`.
struct Item {
    every: Duration,
    next: Instant,
    read: fn(&Paths, i64, &mut Slow),
}

fn read_thermal(_: &Paths, at: i64, slow: &mut Slow) {
    slow.thermal = if not_root() {
        ThermalPressure {
            availability: Availability::PermissionDenied,
            observed_at_ms: at,
            level: None,
            detail: Some("powermetrics needs root".into()),
        }
    } else {
        thermal(at, || {
            run(
                "/usr/bin/powermetrics",
                &["-n", "1", "-i", "100", "--samplers", "thermal"],
                Duration::from_secs(10),
            )
        })
    };
}

fn read_ssd(_: &Paths, at: i64, slow: &mut Slow) {
    const DISKUTIL: &str = "/usr/sbin/diskutil";
    let timeout = Duration::from_secs(20);
    slow.ssd = match ok(
        run(DISKUTIL, &["list", "internal", "physical"], timeout),
        "diskutil",
    ) {
        Ok(text) => internal_disks(&text)
            .into_iter()
            .take(8)
            .map(|disk| {
                ssd_block(
                    &disk,
                    ok(run(DISKUTIL, &["info", &disk], timeout), "diskutil"),
                    at,
                )
            })
            .collect(),
        Err(error) => vec![ssd_block("disk0", Err(error), at)],
    };
}

fn read_launchd(paths: &Paths, at: i64, slow: &mut Slow) {
    let timeout = Duration::from_secs(10);
    let mut lists = vec![("system", run(LAUNCHCTL, &["list"], timeout))];
    if let Some(uid) = paths
        .ci_user
        .as_deref()
        .filter(|u| valid_user(u))
        .and_then(uid_of)
    {
        let uid = uid.to_string();
        lists.push((
            "user",
            run(LAUNCHCTL, &["asuser", &uid, LAUNCHCTL, "list"], timeout),
        ));
    }
    slow.launchd = launchd(at, lists);
}

fn read_crashes(paths: &Paths, at: i64, slow: &mut Slow) {
    let mut dirs = vec![paths.under("Library/Logs/DiagnosticReports")];
    if let Some(home) = paths.home() {
        dirs.push(home.join("Library/Logs/DiagnosticReports"));
    }
    slow.crashes = crashes(at, &dirs);
}

fn read_updates(_: &Paths, at: i64, slow: &mut Slow) {
    slow.updates = software_updates(
        at,
        run(
            "/usr/sbin/softwareupdate",
            &["-l", "--no-scan"],
            Duration::from_secs(90),
        ),
    );
}

fn read_time_machine(_: &Paths, at: i64, slow: &mut Slow) {
    const TMUTIL: &str = "/usr/bin/tmutil";
    let timeout = Duration::from_secs(20);
    slow.time_machine = time_machine(
        at,
        run(TMUTIL, &["destinationinfo"], timeout),
        || run(TMUTIL, &["status"], timeout),
        || run(TMUTIL, &["latestbackup"], timeout),
    );
}

fn read_runner(paths: &Paths, at: i64, slow: &mut Slow) {
    let uid = paths.ci_user.as_deref().and_then(uid_of);
    slow.runner = runner(
        at,
        paths,
        |label, domain| job_state(label, domain, uid),
        run("/bin/ps", &["-axo", "comm="], Duration::from_secs(10)),
    );
}

fn read_derived_data(paths: &Paths, at: i64, slow: &mut Slow) {
    slow.derived_data = derived_data(at, paths);
}

fn read_simulators(paths: &Paths, at: i64, slow: &mut Slow) {
    slow.simulators = simulators(at, paths);
}

/// Refresh every slow item on its own schedule, forever, on one background thread.
/// Each reading replaces its sub-block whole; a sample takes a copy.
pub fn start_slow(paths: Paths) -> Arc<Mutex<Slow>> {
    let shared = Arc::new(Mutex::new(Slow::new(now_ms())));
    let out = shared.clone();
    let start = Instant::now();
    let item = |seconds: u64, read: fn(&Paths, i64, &mut Slow)| Item {
        every: Duration::from_secs(seconds),
        next: start,
        read,
    };
    let mut items = vec![
        item(60, read_thermal),
        item(30, read_runner),
        item(60, read_launchd),
        item(300, read_crashes),
        item(300, read_simulators),
        item(300, read_time_machine),
        item(1800, read_ssd),
        item(1800, read_updates),
        item(900, read_derived_data),
    ];
    std::thread::Builder::new()
        .name("macos-slow".into())
        .spawn(move || {
            loop {
                for item in &mut items {
                    if item.next > Instant::now() {
                        continue;
                    }
                    let mut copy = shared.lock().expect("slow lock").clone();
                    (item.read)(&paths, now_ms(), &mut copy);
                    *shared.lock().expect("slow lock") = copy;
                    item.next = Instant::now() + item.every;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .expect("spawn slow reader");
    out
}

// ---------- fast readings ----------

/// One mounted filesystem (`getmntinfo`).
#[derive(Debug, Clone, PartialEq)]
pub struct Mount {
    pub source: String,
    pub mountpoint: String,
    pub fstype: String,
    pub local: bool,
    pub read_only: bool,
    /// `nobrowse`: a system volume Finder hides (Preboot, VM, Update, ...).
    pub hidden: bool,
    pub block_size: u64,
    pub blocks: u64,
    pub available: u64,
    pub files: u64,
    pub files_free: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    pub total: u64,
    /// App memory, wired and compressed: what Activity Monitor calls Memory Used.
    pub used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    /// `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning, 4 critical.
    pub pressure_level: Option<i32>,
    /// `kern.memorystatus_level`.
    pub free_percent: Option<i32>,
}

/// Everything read from the kernel for one fast sample.
#[derive(Debug, Clone)]
pub struct Fast {
    pub hostname: Option<String>,
    pub boot_id: Option<String>,
    pub boot_ms: Option<i64>,
    /// user, system, idle, nice ticks summed over every CPU.
    pub cpu_ticks: Option<[u64; 4]>,
    pub load: Option<[f64; 3]>,
    pub memory: Option<Memory>,
    pub mounts: Result<Vec<Mount>, String>,
    /// Bytes in and out over every non-loopback interface.
    pub net: Option<(u64, u64)>,
    pub clock_synchronized: Option<bool>,
    pub os_version: Option<String>,
    pub os_build: Option<String>,
    pub model: Option<String>,
}

impl Default for Mount {
    fn default() -> Self {
        Self {
            source: String::new(),
            mountpoint: String::new(),
            fstype: "apfs".into(),
            local: true,
            read_only: false,
            hidden: false,
            block_size: 4096,
            blocks: 0,
            available: 0,
            files: 0,
            files_free: 0,
        }
    }
}

/// Counters from the previous sample, for rates.
#[derive(Debug, Default)]
pub struct Rates {
    cpu: Option<[u64; 4]>,
    net: Option<(i64, u64, u64)>,
}

fn metric(unit: &str, at: i64, value: Option<f64>, missing: &str) -> Metric {
    match value {
        Some(v) => devices::metric(unit, at, Availability::Available, Some(v), None),
        None => devices::metric(unit, at, Availability::Error, None, Some(missing.into())),
    }
}

fn unsupported(unit: &str, at: i64, why: &str) -> Metric {
    devices::metric(unit, at, Availability::Unsupported, None, Some(why.into()))
}

fn waiting(unit: &str, at: i64) -> Metric {
    devices::metric(
        unit,
        at,
        Availability::Stale,
        None,
        Some("waiting for a second sample".into()),
    )
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// The writable data volume, else `/`.
fn data_mount(mounts: &[Mount]) -> Option<&Mount> {
    mounts
        .iter()
        .find(|m| m.mountpoint == DATA)
        .or_else(|| mounts.iter().find(|m| m.mountpoint == "/"))
}

pub fn data_volume(at: i64, mounts: &Result<Vec<Mount>, String>) -> DataVolume {
    let mut block = DataVolume {
        availability: Availability::Error,
        observed_at_ms: at,
        mountpoint: None,
        size_bytes: None,
        free_bytes: None,
        free_percent: None,
        detail: None,
    };
    match mounts {
        Err(error) => block.detail = Some(error.clone()),
        Ok(mounts) => match data_mount(mounts).filter(|m| m.blocks > 0) {
            None => block.detail = Some(format!("{DATA} is not mounted")),
            Some(m) => {
                let size = m.blocks.saturating_mul(m.block_size);
                let free = m.available.min(m.blocks).saturating_mul(m.block_size);
                block.availability = Availability::Available;
                block.mountpoint = Some(m.mountpoint.clone());
                block.size_bytes = Some(size as i64);
                block.free_bytes = Some(free as i64);
                block.free_percent = Some(free as f64 * 100.0 / size as f64);
            }
        },
    }
    block
}

/// The data volume and any other local, writable volume Finder shows (external disks).
/// APFS system volumes share the data volume's container and are left out.
fn filesystems(at: i64, mounts: &[Mount]) -> Vec<Filesystem> {
    mounts
        .iter()
        .filter(|m| {
            m.local
                && m.blocks > 0
                && (m.mountpoint == DATA || (!m.hidden && !m.read_only && m.mountpoint != "/"))
                && matches!(m.fstype.as_str(), "apfs" | "hfs" | "exfat" | "msdos")
        })
        .map(|m| {
            let size = m.blocks.saturating_mul(m.block_size) as f64;
            let used = m
                .blocks
                .saturating_sub(m.available.min(m.blocks))
                .saturating_mul(m.block_size) as f64;
            let inodes = if m.files == 0 {
                unsupported("%", at, "filesystem has no inode count")
            } else {
                metric(
                    "%",
                    at,
                    Some(m.files.saturating_sub(m.files_free) as f64 * 100.0 / m.files as f64),
                    "",
                )
            };
            Filesystem {
                id: format!("{}\t{}", m.source, m.mountpoint),
                source: m.source.clone(),
                mountpoint: m.mountpoint.clone(),
                fstype: m.fstype.clone(),
                size: metric("bytes", at, Some(size), ""),
                used: metric("bytes", at, Some(used), ""),
                used_percent: metric("%", at, Some(used * 100.0 / size), ""),
                inodes_used_percent: inodes,
                fill: None,
            }
        })
        .collect()
}

fn memory_pressure(at: i64, memory: Option<&Memory>) -> MemoryPressure {
    let level = memory
        .and_then(|m| m.pressure_level)
        .and_then(|level| match level {
            1 => Some("normal"),
            2 => Some("warning"),
            4 => Some("critical"),
            _ => None,
        });
    let free = memory
        .and_then(|m| m.free_percent)
        .filter(|p| (0..=100).contains(p));
    MemoryPressure {
        availability: if level.is_some() {
            Availability::Available
        } else {
            Availability::Error
        },
        observed_at_ms: at,
        level: level.map(str::to_owned),
        free_percent: level.and(free).map(f64::from),
        detail: level
            .is_none()
            .then(|| "kern.memorystatus_vm_pressure_level unreadable".into()),
    }
}

/// Assemble one v1 sample from kernel readings and the newest slow readings.
pub fn build(
    fast: &Fast,
    slow: &Slow,
    rates: &mut Rates,
    now: i64,
    session_id: &str,
    seq: i64,
) -> DeviceSampleV1 {
    let utilization = match (rates.cpu, fast.cpu_ticks) {
        (Some(before), Some(after)) if after.iter().zip(before).all(|(a, b)| *a >= b) => {
            let d: Vec<u64> = after.iter().zip(before).map(|(a, b)| a - b).collect();
            let total: u64 = d.iter().sum();
            if total == 0 {
                waiting("%", now)
            } else {
                metric(
                    "%",
                    now,
                    Some(round1((d[0] + d[1] + d[3]) as f64 * 100.0 / total as f64)),
                    "",
                )
            }
        }
        (_, None) => metric("%", now, None, "host_statistics failed"),
        _ => waiting("%", now),
    };
    rates.cpu = fast.cpu_ticks;
    let (rx, tx) = match (rates.net, fast.net) {
        (Some((then, rx0, tx0)), Some((rx1, tx1))) if now > then && rx1 >= rx0 && tx1 >= tx0 => {
            let seconds = (now - then) as f64 / 1000.0;
            (
                metric("B/s", now, Some(((rx1 - rx0) as f64 / seconds).round()), ""),
                metric("B/s", now, Some(((tx1 - tx0) as f64 / seconds).round()), ""),
            )
        }
        (_, None) => (
            metric("B/s", now, None, "interface counters unreadable"),
            metric("B/s", now, None, "interface counters unreadable"),
        ),
        _ => (waiting("B/s", now), waiting("B/s", now)),
    };
    rates.net = fast.net.map(|(r, t)| (now, r, t));
    let load = |i: usize| metric("load", now, fast.load.map(|l| l[i]), "getloadavg failed");
    let memory = fast.memory.as_ref();
    let bytes = |pick: fn(&Memory) -> u64, missing| {
        metric("bytes", now, memory.map(|m| pick(m) as f64), missing)
    };
    let filesystems_ok = fast.mounts.is_ok();
    let mut sample = DeviceSampleV1 {
        schema_version: 1,
        device_id: DEVICE_ID.into(),
        agent: SampleAgent {
            name: AGENT_NAME.into(),
            version: AGENT_VERSION.into(),
        },
        session_id: session_id.into(),
        seq,
        observed_at_ms: now,
        sent_at_ms: now,
        identity: HostIdentity {
            hostname: fast.hostname.clone(),
            boot_id: fast.boot_id.clone(),
            uptime: metric(
                "s",
                now,
                fast.boot_ms.map(|boot| ((now - boot).max(0) / 1000) as f64),
                "kern.boottime unreadable",
            ),
        },
        cpu: Cpu {
            utilization,
            iowait: unsupported("%", now, "macOS has no iowait"),
            load1: load(0),
            load5: load(1),
            load15: load(2),
            temperature: unsupported(
                "C",
                now,
                "macOS has no CPU temperature reader without a new tool",
            ),
        },
        memory: Ram {
            total: bytes(|m| m.total, "host memory unreadable"),
            available: bytes(|m| m.total.saturating_sub(m.used), "host memory unreadable"),
            used: bytes(|m| m.used, "host memory unreadable"),
            swap_total: bytes(|m| m.swap_total, "vm.swapusage unreadable"),
            swap_free: bytes(
                |m| m.swap_total.saturating_sub(m.swap_used),
                "vm.swapusage unreadable",
            ),
        },
        filesystems: fast
            .mounts
            .as_ref()
            .map(|m| filesystems(now, m))
            .unwrap_or_default(),
        drives: vec![],
        disk_io: DiskIo {
            read: unsupported(
                "B/s",
                now,
                "macOS disk I/O counters need IOKit; not collected",
            ),
            write: unsupported(
                "B/s",
                now,
                "macOS disk I/O counters need IOKit; not collected",
            ),
        },
        network: Network { rx, tx },
        cooling: Cooling {
            temperatures: vec![],
            fans: vec![],
            temperatures_availability: Availability::Unsupported,
            fans_availability: Availability::Unsupported,
        },
        power: None,
        platform: None,
        macos: Some(MacOs {
            observed_at_ms: now,
            os_version: fast.os_version.clone(),
            os_build: fast.os_build.clone(),
            model: fast.model.clone(),
            data_volume: data_volume(now, &fast.mounts),
            memory_pressure: memory_pressure(now, memory),
            thermal: slow.thermal.clone(),
            fans: Fans {
                availability: Availability::Unsupported,
                observed_at_ms: now,
                fans: vec![],
                detail: Some(FANS.into()),
            },
            ssd: slow.ssd.clone(),
            launchd: slow.launchd.clone(),
            crashes: slow.crashes.clone(),
            updates: slow.updates.clone(),
            time_machine: slow.time_machine.clone(),
            runner: slow.runner.clone(),
            derived_data: slow.derived_data.clone(),
            simulators: slow.simulators.clone(),
        }),
        maintenance: SampleMaintenance {
            backup: BackupView {
                availability: Availability::Unsupported,
                last_success_ms: None,
                last_attempt_ms: None,
                error: None,
                observed_at_ms: now,
            },
            clock: ClockView {
                synchronized: fast.clock_synchronized,
                availability: if fast.clock_synchronized.is_some() {
                    Availability::Available
                } else {
                    Availability::Error
                },
                observed_at_ms: now,
            },
            reboot: RebootView {
                availability: Availability::Unsupported,
                reboot_required: None,
                pending_since_ms: None,
                days_pending: None,
                consecutive_skips: None,
                alert_due: None,
                last_check_ms: None,
                last_decision: None,
                detail: Some("macOS restarts are reported in macos.updates".into()),
            },
        },
        collector: CollectorHealth {
            fast_interval_ms: devices::FAST_INTERVAL_MS,
            slow_interval_ms: devices::SLOW_INTERVAL_MS,
            last_fast_ms: Some(now),
            last_slow_ms: Some(now),
            fast_ok: true,
            filesystems: if filesystems_ok {
                Availability::Available
            } else {
                Availability::Error
            },
            drives: Availability::Unsupported,
            smart: Availability::Unsupported,
            detail: fast.mounts.as_ref().err().cloned(),
        },
        // Measured at send time, never stored with the sample.
        queue: None,
    };
    conform(&mut sample);
    sample
}

/// The macOS half of a `Collector`: the slow readings and rate state.
pub struct Mac {
    pub paths: Paths,
    pub slow: Arc<Mutex<Slow>>,
    pub rates: Rates,
    /// Kernel readings; `sys::read` on the Mac, a fixture in tests.
    pub read: fn() -> Fast,
}

impl Mac {
    /// Start the background slow reader for this host.
    #[cfg(target_os = "macos")]
    pub fn host(ci_user: Option<String>) -> Self {
        let paths = Paths {
            root: PathBuf::from("/"),
            ci_user,
        };
        Self {
            slow: start_slow(paths.clone()),
            paths,
            rates: Rates::default(),
            read: sys::read,
        }
    }

    pub fn sample(&mut self, now: i64, session_id: &str, seq: i64) -> DeviceSampleV1 {
        let fast = (self.read)();
        let slow = self.slow.lock().expect("slow lock").clone();
        build(&fast, &slow, &mut self.rates, now, session_id, seq)
    }
}

// ---------- offline cache cleanup ----------

pub type FreePercent = Box<dyn Fn(&Path) -> Option<f64> + Send>;
pub type DeleteUnavailable = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Offline self-check (docs/devices-ingest.md, "Local self-checks"): when the data
/// volume is under 10 % free, remove regenerable caches: every entry in the CI user's
/// Xcode DerivedData and the simulators Xcode marks unavailable. Never while a build or
/// runner job runs: it checks before starting and again before each deletion, and stops
/// as soon as one starts. At most once an hour, on its own thread so the queue is not
/// held. Nothing else is ever deleted, the runner's launchd job is never touched, and
/// nobody is notified; the journal gets one line.
pub struct CacheCleanup {
    pub paths: Paths,
    /// Data volume free %, None when unreadable.
    pub free_percent: FreePercent,
    /// `ps -axo comm=` output.
    pub processes: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    /// `xcrun simctl delete unavailable` as the CI user.
    pub delete_unavailable: DeleteUnavailable,
    pub last_run: Option<Instant>,
    pub running: Arc<AtomicBool>,
}

impl CacheCleanup {
    #[cfg(target_os = "macos")]
    pub fn host(ci_user: Option<String>) -> Self {
        Self {
            paths: Paths {
                root: PathBuf::from("/"),
                ci_user,
            },
            free_percent: Box::new(sys::free_percent),
            processes: Arc::new(|| {
                ok(
                    run("/bin/ps", &["-axo", "comm="], Duration::from_secs(10)),
                    "ps",
                )
            }),
            delete_unavailable: Arc::new(delete_unavailable_simulators),
            last_run: None,
            running: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// `launchctl asuser <uid> sudo -u <user> xcrun simctl delete unavailable`: in the CI
/// user's session, as the CI user, so it touches only that user's device set.
pub fn delete_unavailable_simulators(user: &str) -> Result<(), String> {
    let uid = uid_of(user)
        .ok_or_else(|| format!("no user {user}"))?
        .to_string();
    ok(
        run(
            LAUNCHCTL,
            &[
                "asuser",
                &uid,
                "/usr/bin/sudo",
                "-n",
                "-u",
                user,
                "-H",
                "/usr/bin/xcrun",
                "simctl",
                "delete",
                "unavailable",
            ],
            Duration::from_secs(300),
        ),
        "simctl delete unavailable",
    )
    .map(|_| ())
}

/// Remove every entry of `dir`, which must be a real directory, not a symlink. Entries
/// that are symlinks are removed as links. `stop` is asked before each entry; when it
/// says yes nothing more is removed. Returns (entries removed, bytes freed, stopped).
pub fn empty_dir(dir: &Path, stop: &dyn Fn() -> bool) -> Result<(u64, u64, bool), String> {
    let meta = dir
        .symlink_metadata()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    let (mut removed, mut freed) = (0, 0);
    let mut errors = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        if stop() {
            return Ok((removed, freed, true));
        }
        let path = entry.path();
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        let bytes = if meta.is_dir() {
            tree_bytes(&path, Duration::from_secs(120)).unwrap_or(0) + meta.blocks() * 512
        } else {
            meta.blocks() * 512
        };
        let result = if meta.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match result {
            Ok(()) => {
                removed += 1;
                freed += bytes;
            }
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    if removed == 0 && !errors.is_empty() {
        return Err(errors.join("; "));
    }
    Ok((removed, freed, false))
}

impl LocalCheck for CacheCleanup {
    fn name(&self) -> &'static str {
        "macos-cache-cleanup"
    }

    fn run(&mut self, _: &Local<'_>) -> anyhow::Result<Option<String>> {
        let Some(free) = (self.free_percent)(&self.paths.data_volume()) else {
            anyhow::bail!("data volume free space unreadable");
        };
        if free >= LOW_FREE_PERCENT {
            return Ok(None);
        }
        if self.running.load(Ordering::Acquire)
            || self.last_run.is_some_and(|at| at.elapsed() < CLEANUP_EVERY)
        {
            return Ok(None);
        }
        let (Some(user), Some(derived)) = (self.paths.ci_user.clone(), self.paths.derived_data())
        else {
            return Ok(Some(format!(
                "data volume {free:.1}% free; no CI user configured, nothing to clean"
            )));
        };
        let building = processes(&(self.processes)().map_err(anyhow::Error::msg)?).building;
        if building {
            return Ok(Some(format!(
                "data volume {free:.1}% free; a build or runner job is running, cleanup skipped"
            )));
        }
        let message = format!(
            "data volume {free:.1}% free, under {LOW_FREE_PERCENT}%: clearing {} and unavailable simulators",
            derived.display()
        );
        self.last_run = Some(Instant::now());
        self.running.store(true, Ordering::Release);
        let running = self.running.clone();
        let delete = self.delete_unavailable.clone();
        let ps = self.processes.clone();
        // A job or build that starts meanwhile stops the cleanup; unreadable `ps` too.
        let busy = move || ps().map_or(true, |text| processes(&text).building);
        std::thread::Builder::new()
            .name("macos-cleanup".into())
            .spawn(move || {
                let derived_result = match empty_dir(&derived, &busy) {
                    Ok((_, _, true)) => "stopped: a build or runner job started".to_string(),
                    Ok((0, _, _)) => "DerivedData already empty".to_string(),
                    Ok((n, bytes, _)) => format!(
                        "removed {n} DerivedData entries ({:.1} GiB)",
                        bytes as f64 / 1024f64.powi(3)
                    ),
                    Err(error) if error.contains("No such file") => "no DerivedData".into(),
                    Err(error) => format!("DerivedData not cleaned: {error}"),
                };
                let simulators = if busy() {
                    Err("skipped: a build or runner job is running".to_string())
                } else {
                    delete(&user)
                };
                match simulators {
                    Ok(()) => info!(
                        check = "macos-cache-cleanup",
                        free_percent = free,
                        derived_data = derived_result,
                        simulators = "deleted unavailable",
                        "local self-check (offline) finished"
                    ),
                    Err(error) => warn!(
                        check = "macos-cache-cleanup",
                        free_percent = free,
                        derived_data = derived_result,
                        simulators = error,
                        "local self-check (offline) finished"
                    ),
                }
                running.store(false, Ordering::Release);
            })?;
        Ok(Some(message))
    }
}

// ---------- kernel readings (macOS only) ----------

#[cfg(target_os = "macos")]
pub mod sys {
    use super::{Fast, Memory, Mount};
    use std::ffi::{CStr, CString, c_char};
    use std::path::Path;

    fn sysctl_string(name: &str) -> Option<String> {
        let name = CString::new(name).ok()?;
        let mut size = 0usize;
        unsafe {
            if libc::sysctlbyname(
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            ) != 0
                || size == 0
            {
                return None;
            }
            let mut buffer = vec![0u8; size];
            if libc::sysctlbyname(
                name.as_ptr(),
                buffer.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            ) != 0
            {
                return None;
            }
            buffer.truncate(size);
            let text = CStr::from_bytes_until_nul(&buffer)
                .ok()?
                .to_string_lossy()
                .trim()
                .to_string();
            (!text.is_empty()).then_some(text)
        }
    }

    fn sysctl_value<T: Copy>(name: &str) -> Option<T> {
        let name = CString::new(name).ok()?;
        let mut value: T = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<T>();
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&mut value as *mut T).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0 && size == std::mem::size_of::<T>()).then_some(value)
    }

    fn text(field: &[c_char]) -> String {
        let bytes: Vec<u8> = field
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn hostname() -> Option<String> {
        let mut buffer = [0 as c_char; 256];
        if unsafe { libc::gethostname(buffer.as_mut_ptr(), buffer.len()) } != 0 {
            return None;
        }
        let name = text(&buffer);
        let short = name.trim_end_matches(".local").to_string();
        (!short.is_empty()).then_some(short)
    }

    fn cpu_ticks() -> Option<[u64; 4]> {
        let mut info: libc::host_cpu_load_info = unsafe { std::mem::zeroed() };
        let mut count = (std::mem::size_of::<libc::host_cpu_load_info>()
            / std::mem::size_of::<libc::integer_t>())
            as libc::mach_msg_type_number_t;
        #[allow(deprecated)]
        let rc = unsafe {
            libc::host_statistics64(
                libc::mach_host_self(),
                libc::HOST_CPU_LOAD_INFO,
                (&mut info as *mut libc::host_cpu_load_info).cast(),
                &mut count,
            )
        };
        if rc != 0 {
            return None;
        }
        let t = info.cpu_ticks;
        Some([
            u64::from(t[libc::CPU_STATE_USER as usize]),
            u64::from(t[libc::CPU_STATE_SYSTEM as usize]),
            u64::from(t[libc::CPU_STATE_IDLE as usize]),
            u64::from(t[libc::CPU_STATE_NICE as usize]),
        ])
    }

    fn memory() -> Option<Memory> {
        let total: u64 = sysctl_value("hw.memsize")?;
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
        let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        let mut count = (std::mem::size_of::<libc::vm_statistics64>()
            / std::mem::size_of::<libc::integer_t>())
            as libc::mach_msg_type_number_t;
        #[allow(deprecated)]
        let rc = unsafe {
            libc::host_statistics64(
                libc::mach_host_self(),
                libc::HOST_VM_INFO64,
                (&mut vm as *mut libc::vm_statistics64).cast(),
                &mut count,
            )
        };
        if rc != 0 {
            return None;
        }
        let app = u64::from(vm.internal_page_count).saturating_sub(u64::from(vm.purgeable_count));
        let used = (app + u64::from(vm.wire_count) + u64::from(vm.compressor_page_count)) * page;
        let swap: Option<libc::xsw_usage> = sysctl_value("vm.swapusage");
        Some(Memory {
            total,
            used: used.min(total),
            swap_total: swap.map_or(0, |s| s.xsu_total),
            swap_used: swap.map_or(0, |s| s.xsu_used),
            pressure_level: sysctl_value::<i32>("kern.memorystatus_vm_pressure_level"),
            free_percent: sysctl_value::<i32>("kern.memorystatus_level"),
        })
    }

    fn mounts() -> Result<Vec<Mount>, String> {
        let mut list: *mut libc::statfs = std::ptr::null_mut();
        let count = unsafe { libc::getmntinfo(&mut list, libc::MNT_NOWAIT) };
        if count <= 0 || list.is_null() {
            return Err(format!(
                "getmntinfo failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let all = unsafe { std::slice::from_raw_parts(list, count as usize) };
        Ok(all
            .iter()
            .map(|fs| Mount {
                source: text(&fs.f_mntfromname),
                mountpoint: text(&fs.f_mntonname),
                fstype: text(&fs.f_fstypename),
                local: fs.f_flags & libc::MNT_LOCAL as u32 != 0,
                read_only: fs.f_flags & libc::MNT_RDONLY as u32 != 0,
                hidden: fs.f_flags & libc::MNT_DONTBROWSE as u32 != 0,
                block_size: u64::from(fs.f_bsize),
                blocks: fs.f_blocks,
                available: fs.f_bavail,
                files: fs.f_files,
                files_free: fs.f_ffree,
            })
            .collect())
    }

    /// Free % of the filesystem holding `path`, for the cleanup check.
    pub fn free_percent(path: &Path) -> Option<f64> {
        let path = CString::new(path.to_str()?).ok()?;
        let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(path.as_ptr(), &mut fs) } != 0 || fs.f_blocks == 0 {
            return None;
        }
        Some(fs.f_bavail.min(fs.f_blocks) as f64 * 100.0 / fs.f_blocks as f64)
    }

    fn net() -> Option<(u64, u64)> {
        let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, libc::NET_RT_IFLIST2, 0];
        let mut size = 0usize;
        unsafe {
            if libc::sysctl(
                mib.as_mut_ptr(),
                6,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            ) != 0
            {
                return None;
            }
            let mut buffer = vec![0u8; size];
            if libc::sysctl(
                mib.as_mut_ptr(),
                6,
                buffer.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            ) != 0
            {
                return None;
            }
            let (mut rx, mut tx, mut offset) = (0u64, 0u64, 0usize);
            while offset + std::mem::size_of::<libc::if_msghdr>() <= size {
                let header = buffer
                    .as_ptr()
                    .add(offset)
                    .cast::<libc::if_msghdr>()
                    .read_unaligned();
                if header.ifm_msglen == 0 {
                    break;
                }
                if i32::from(header.ifm_type) == libc::RTM_IFINFO2
                    && offset + std::mem::size_of::<libc::if_msghdr2>() <= size
                {
                    let info = buffer
                        .as_ptr()
                        .add(offset)
                        .cast::<libc::if_msghdr2>()
                        .read_unaligned();
                    if info.ifm_flags & libc::IFF_LOOPBACK == 0 {
                        rx = rx.saturating_add(info.ifm_data.ifi_ibytes);
                        tx = tx.saturating_add(info.ifm_data.ifi_obytes);
                    }
                }
                offset += usize::from(header.ifm_msglen);
            }
            Some((rx, tx))
        }
    }

    fn boot_ms() -> Option<i64> {
        let boot: libc::timeval = sysctl_value("kern.boottime")?;
        Some(boot.tv_sec * 1000 + i64::from(boot.tv_usec) / 1000)
    }

    /// Kernel NTP state: what timed maintains. None when the call fails.
    pub fn clock_synchronized() -> Option<bool> {
        let mut tx: libc::timex = unsafe { std::mem::zeroed() };
        if unsafe { libc::ntp_adjtime(&mut tx) } < 0 {
            return None;
        }
        Some(tx.status & libc::STA_UNSYNC == 0)
    }

    pub fn read() -> Fast {
        let mut load = [0f64; 3];
        let load_ok = unsafe { libc::getloadavg(load.as_mut_ptr(), 3) } == 3;
        Fast {
            hostname: hostname(),
            boot_id: sysctl_string("kern.bootsessionuuid").map(|id| id.to_ascii_lowercase()),
            boot_ms: boot_ms(),
            cpu_ticks: cpu_ticks(),
            load: load_ok.then_some(load),
            memory: memory(),
            mounts: mounts(),
            net: net(),
            clock_synchronized: clock_synchronized(),
            os_version: sysctl_string("kern.osproductversion"),
            os_build: sysctl_string("kern.osversion"),
            model: sysctl_string("hw.model"),
        }
    }
}

#[cfg(test)]
mod tests;
