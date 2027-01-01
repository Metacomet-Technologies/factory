//! factory-mac (Mac mini, macOS) health (docs/devices.md, "factory-mac"): data volume
//! free space, memory and thermal pressure, fans, SSD SMART status, failed launchd
//! jobs, crash reports, pending macOS updates, Time Machine, and the CI host's GitHub
//! runner, Xcode DerivedData and simulators.
//!
//! The macOS devices agent sends it as the optional v1 `macos` block. `conform` is
//! the block's contract: the agent applies it before queueing, and factory-api
//! rejects a block it would change. factory-api keeps 24 h of the block in memory for
//! charts (`History`). Only the data volume's free space alerts (alerts.rs reads the
//! live current view through `AlertInput`); everything else is charted.
use crate::devices::{Availability, HostSnapshot, NamedMetric};
use crate::platform::{available, clip, clip_opt, first_difference, in_range, int_ok};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use utoipa::ToSchema;

pub const DEVICE_ID: &str = "factory-mac";
/// `devices:factory-mac:disk:low_free` opens when the data volume has under 10 % of
/// its APFS container free for 10 min of live samples, and clears after 10 min at
/// 15 % or more. The agent's offline cache cleanup uses the same 10 %.
pub const LOW_FREE_PERCENT: f64 = 10.0;
pub const LOW_FREE_CLEAR_PERCENT: f64 = 15.0;
pub const LOW_FREE_HOLD_MS: i64 = 10 * 60_000;
pub const LOW_FREE_CLEAR_MS: i64 = 10 * 60_000;
pub const THERMAL_LEVELS: [&str; 5] = ["nominal", "moderate", "heavy", "trapping", "sleeping"];
pub const MEMORY_LEVELS: [&str; 3] = ["normal", "warning", "critical"];
const MAX_FANS: usize = 8;
const MAX_SSDS: usize = 8;
const MAX_JOBS: usize = 32;
const MAX_CRASHES: usize = 8;
const MAX_UPDATES: usize = 8;
const HISTORY_MS: i64 = 24 * 3_600_000;
const MAX_POINTS: i64 = 360;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MacOs {
    /// Device wall clock when the block was assembled; not newer than the sample.
    pub observed_at_ms: i64,
    /// `kern.osproductversion`, such as `27.3.1`.
    pub os_version: Option<String>,
    /// `kern.osversion`, such as `26C91`.
    pub os_build: Option<String>,
    /// `hw.model`, such as `Mac16,10`.
    pub model: Option<String>,
    pub data_volume: DataVolume,
    pub memory_pressure: MemoryPressure,
    pub thermal: ThermalPressure,
    pub fans: Fans,
    /// At most 8 internal disks.
    pub ssd: Vec<SsdHealth>,
    pub launchd: LaunchdJobs,
    pub crashes: CrashReports,
    pub updates: SoftwareUpdates,
    pub time_machine: TimeMachine,
    pub runner: GithubRunner,
    pub derived_data: DerivedData,
    pub simulators: Simulators,
}

/// The writable data volume (`/System/Volumes/Data`). APFS volumes share their
/// container, so `size_bytes` is the container and `free_bytes` what any volume in it
/// can still use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DataVolume {
    pub availability: Availability,
    pub observed_at_ms: i64,
    pub mountpoint: Option<String>,
    pub size_bytes: Option<i64>,
    pub free_bytes: Option<i64>,
    /// `free_bytes / size_bytes`, 0 to 100.
    pub free_percent: Option<f64>,
    pub detail: Option<String>,
}

/// `kern.memorystatus_vm_pressure_level` and `kern.memorystatus_level`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryPressure {
    pub availability: Availability,
    pub observed_at_ms: i64,
    /// `normal`, `warning` or `critical`.
    pub level: Option<String>,
    /// Memory the kernel considers free, 0 to 100.
    pub free_percent: Option<f64>,
    pub detail: Option<String>,
}

/// `powermetrics --samplers thermal` (root): `Current pressure level`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ThermalPressure {
    pub availability: Availability,
    pub observed_at_ms: i64,
    /// `nominal`, `moderate`, `heavy`, `trapping` or `sleeping`.
    pub level: Option<String>,
    pub detail: Option<String>,
}

/// Fan speeds in `rpm`. `unsupported` when macOS offers no reader without a new tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Fans {
    pub availability: Availability,
    pub observed_at_ms: i64,
    /// At most 8.
    pub fans: Vec<NamedMetric>,
    pub detail: Option<String>,
}

/// `diskutil info -plist`: `SMARTStatus`. `healthy` is set only from a reported
/// status (`Verified` true, `Failing` false); without one the drive is `unsupported`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SsdHealth {
    /// `disk0`.
    pub device: String,
    pub model: Option<String>,
    pub availability: Availability,
    pub observed_at_ms: i64,
    pub smart_status: Option<String>,
    pub healthy: Option<bool>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LaunchdJob {
    pub label: String,
    /// `system`, or `user` for the CI user's GUI domain.
    pub domain: String,
    /// `launchctl list` status: the last exit code, or the negated signal.
    pub last_exit: i64,
}

/// Loaded launchd jobs that are not running and last exited non-zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LaunchdJobs {
    pub availability: Availability,
    pub observed_at_ms: i64,
    /// All of them, even past the 32 listed.
    pub failed_count: Option<i64>,
    /// At most 32.
    pub failed: Vec<LaunchdJob>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CrashReport {
    /// Process name from the report file name.
    pub process: String,
    pub at_ms: i64,
}

/// `.ips` and `.crash` reports in the system and CI user's DiagnosticReports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CrashReports {
    pub availability: Availability,
    pub observed_at_ms: i64,
    /// Reports written in the last 24 h.
    pub last_24h: Option<i64>,
    /// The newest, at most 8.
    pub recent: Vec<CrashReport>,
    pub detail: Option<String>,
}

/// `softwareupdate -l --no-scan`: the cached result of macOS's own scan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SoftwareUpdates {
    pub availability: Availability,
    pub observed_at_ms: i64,
    pub pending: Option<i64>,
    /// Any pending update needs a restart.
    pub restart_required: Option<bool>,
    /// At most 8.
    pub titles: Vec<String>,
    pub detail: Option<String>,
}

/// `tmutil`: `unsupported` when no destination is configured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TimeMachine {
    pub availability: Availability,
    pub observed_at_ms: i64,
    pub running: Option<bool>,
    pub last_backup_ms: Option<i64>,
    pub detail: Option<String>,
}

/// The CI runner's launchd job: factory-mac's `tech.metacomet.factory-mac-runner`
/// supervisor daemon, or a GitHub `actions.runner.*` daemon or CI-user agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct GithubRunner {
    /// `unsupported` when no runner is installed.
    pub availability: Availability,
    pub observed_at_ms: i64,
    /// The job launchd runs, else the first loaded, else the first installed.
    pub label: Option<String>,
    /// `Runner.Listener` is running: connected to GitHub as far as this host knows.
    pub online: Option<bool>,
    /// `Runner.Worker` is running: a job is executing.
    pub busy: Option<bool>,
    /// When available: the other installed runner jobs and their launchd state.
    pub detail: Option<String>,
}

/// Size of the CI user's `~/Library/Developer/Xcode/DerivedData`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DerivedData {
    pub availability: Availability,
    pub observed_at_ms: i64,
    pub bytes: Option<i64>,
    pub detail: Option<String>,
}

/// The CI user's simulator devices (CoreSimulator device sets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Simulators {
    pub availability: Availability,
    pub observed_at_ms: i64,
    pub count: Option<i64>,
    pub detail: Option<String>,
}

/// Clamp a sub-block's time and detail; an unavailable sub-block keeps no readings.
fn head(availability: Availability, at: &mut i64, detail: &mut Option<String>, now: i64) -> bool {
    *at = (*at).min(now);
    clip_opt(detail);
    availability == Availability::Available
}

fn fail(availability: &mut Availability, detail: &mut Option<String>, why: &str) {
    *availability = Availability::Error;
    *detail = Some(why.into());
}

fn level_ok(level: &Option<String>, allowed: &[&str]) -> bool {
    level.as_deref().is_some_and(|l| allowed.contains(&l))
}

/// Keep a block inside the v1 contract without discarding good readings: a value the
/// server would reject turns its own sub-block into `error`. The agent runs it before
/// queueing; `validate` rejects any block it would change.
pub fn conform(m: &mut MacOs, sample_at: i64) {
    m.observed_at_ms = m.observed_at_ms.min(sample_at);
    let at = m.observed_at_ms;
    clip_opt(&mut m.os_version);
    clip_opt(&mut m.os_build);
    clip_opt(&mut m.model);

    let d = &mut m.data_volume;
    clip_opt(&mut d.mountpoint);
    if head(d.availability, &mut d.observed_at_ms, &mut d.detail, at)
        && !(d.size_bytes.is_some_and(|v| v > 0)
            && int_ok(d.size_bytes)
            && d.free_bytes.is_some()
            && int_ok(d.free_bytes)
            && d.free_bytes <= d.size_bytes
            && d.free_percent.is_some()
            && in_range(d.free_percent, 0.0, 100.0))
    {
        fail(
            &mut d.availability,
            &mut d.detail,
            "data volume reading outside the contract",
        );
    }
    if d.availability != Availability::Available {
        (d.size_bytes, d.free_bytes, d.free_percent) = (None, None, None);
    }

    let p = &mut m.memory_pressure;
    if head(p.availability, &mut p.observed_at_ms, &mut p.detail, at)
        && !(level_ok(&p.level, &MEMORY_LEVELS) && in_range(p.free_percent, 0.0, 100.0))
    {
        fail(
            &mut p.availability,
            &mut p.detail,
            "memory pressure outside the contract",
        );
    }
    if p.availability != Availability::Available {
        (p.level, p.free_percent) = (None, None);
    }

    let t = &mut m.thermal;
    if head(t.availability, &mut t.observed_at_ms, &mut t.detail, at)
        && !level_ok(&t.level, &THERMAL_LEVELS)
    {
        fail(
            &mut t.availability,
            &mut t.detail,
            "thermal pressure level unknown",
        );
    }
    if t.availability != Availability::Available {
        t.level = None;
    }

    let f = &mut m.fans;
    head(f.availability, &mut f.observed_at_ms, &mut f.detail, at);
    f.fans.truncate(MAX_FANS);
    for fan in &mut f.fans {
        clip(&mut fan.name);
        fan.metric.unit = "rpm".into();
        fan.metric.observed_at_ms = fan.metric.observed_at_ms.min(at);
        clip_opt(&mut fan.metric.detail);
        if fan.metric.availability == Availability::Available
            && !fan
                .metric
                .value
                .is_some_and(|v| v.is_finite() && (0.0..=30_000.0).contains(&v))
        {
            fan.metric.availability = Availability::Error;
            fan.metric.detail = Some("value outside the contract range".into());
        }
        if fan.metric.availability != Availability::Available {
            fan.metric.value = None;
        }
    }
    let mut names = std::collections::BTreeSet::new();
    f.fans.retain(|fan| names.insert(fan.name.clone()));
    if f.availability != Availability::Available {
        f.fans.clear();
    }

    m.ssd.truncate(MAX_SSDS);
    for s in &mut m.ssd {
        clip(&mut s.device);
        clip_opt(&mut s.model);
        clip_opt(&mut s.smart_status);
        if head(s.availability, &mut s.observed_at_ms, &mut s.detail, at)
            && (s.smart_status.is_none() || s.healthy.is_none())
        {
            fail(&mut s.availability, &mut s.detail, "SMART status missing");
        }
        if s.availability != Availability::Available {
            s.healthy = None;
        }
    }

    let l = &mut m.launchd;
    l.failed.truncate(MAX_JOBS);
    for job in &mut l.failed {
        clip(&mut job.label);
        clip(&mut job.domain);
    }
    if head(l.availability, &mut l.observed_at_ms, &mut l.detail, at)
        && !(l.failed_count.is_some_and(|n| n >= l.failed.len() as i64)
            && int_ok(l.failed_count)
            && l.failed.iter().all(|j| j.last_exit.abs() <= 1 << 31))
    {
        fail(
            &mut l.availability,
            &mut l.detail,
            "launchd jobs outside the contract",
        );
    }
    if l.availability != Availability::Available {
        l.failed_count = None;
        l.failed.clear();
    }

    let c = &mut m.crashes;
    c.recent.truncate(MAX_CRASHES);
    for crash in &mut c.recent {
        clip(&mut crash.process);
    }
    if head(c.availability, &mut c.observed_at_ms, &mut c.detail, at)
        && !(c.last_24h.is_some()
            && int_ok(c.last_24h)
            && c.recent.iter().all(|r| int_ok(Some(r.at_ms))))
    {
        fail(
            &mut c.availability,
            &mut c.detail,
            "crash reports outside the contract",
        );
    }
    if c.availability != Availability::Available {
        c.last_24h = None;
        c.recent.clear();
    }

    let u = &mut m.updates;
    u.titles.truncate(MAX_UPDATES);
    for title in &mut u.titles {
        clip(title);
    }
    if head(u.availability, &mut u.observed_at_ms, &mut u.detail, at)
        && !(u.pending.is_some() && int_ok(u.pending) && u.restart_required.is_some())
    {
        fail(
            &mut u.availability,
            &mut u.detail,
            "software updates outside the contract",
        );
    }
    if u.availability != Availability::Available {
        (u.pending, u.restart_required) = (None, None);
        u.titles.clear();
    }

    let tm = &mut m.time_machine;
    if head(tm.availability, &mut tm.observed_at_ms, &mut tm.detail, at)
        && !(tm.running.is_some() && int_ok(tm.last_backup_ms))
    {
        fail(
            &mut tm.availability,
            &mut tm.detail,
            "Time Machine outside the contract",
        );
    }
    if tm.availability != Availability::Available {
        (tm.running, tm.last_backup_ms) = (None, None);
    }

    let r = &mut m.runner;
    clip_opt(&mut r.label);
    if head(r.availability, &mut r.observed_at_ms, &mut r.detail, at)
        && !(r.online.is_some() && r.busy.is_some())
    {
        fail(&mut r.availability, &mut r.detail, "runner state missing");
    }
    if r.availability != Availability::Available {
        (r.online, r.busy) = (None, None);
    }

    let dd = &mut m.derived_data;
    if head(dd.availability, &mut dd.observed_at_ms, &mut dd.detail, at)
        && !(dd.bytes.is_some() && int_ok(dd.bytes))
    {
        fail(
            &mut dd.availability,
            &mut dd.detail,
            "DerivedData size outside the contract",
        );
    }
    if dd.availability != Availability::Available {
        dd.bytes = None;
    }

    let s = &mut m.simulators;
    if head(s.availability, &mut s.observed_at_ms, &mut s.detail, at)
        && !(s.count.is_some() && int_ok(s.count))
    {
        fail(
            &mut s.availability,
            &mut s.detail,
            "simulator count outside the contract",
        );
    }
    if s.availability != Availability::Available {
        s.count = None;
    }
}

/// Server-side check of a sample's `macos` block: the shape must parse, and `conform`
/// must leave it unchanged. Err is (code, field, message).
pub fn validate(value: &Value, sample_at: i64) -> Result<MacOs, (&'static str, String, String)> {
    let block: MacOs = serde_json::from_value(value.clone()).map_err(|error| {
        (
            "invalid_field",
            "macos".to_string(),
            format!("macos: {error}"),
        )
    })?;
    let mut conformed = block.clone();
    conform(&mut conformed, sample_at);
    if conformed != block {
        let given = serde_json::to_value(&block).unwrap_or_default();
        let fixed = serde_json::to_value(&conformed).unwrap_or_default();
        let mut field =
            first_difference(&given, &fixed, "macos".into()).unwrap_or_else(|| "macos".into());
        for suffix in [".availability", ".detail"] {
            if let Some(parent) = field.strip_suffix(suffix) {
                field = parent.to_string();
            }
        }
        let message = format!("{field} is outside the contract (docs/devices-ingest.md)");
        return Err(("invalid_metric", field, message));
    }
    Ok(block)
}

/// One sample, or a bucket of them for ranges past 1 h. Levels are ranks: memory
/// 0 normal, 1 warning, 2 critical; thermal 0 nominal to 4 sleeping. A bucket keeps the
/// mean of measurements, the most of levels and counts, `runner_online` false if any
/// sample was, and `runner_busy` and `restart_required` true if any sample was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MacPoint {
    pub ts_ms: i64,
    pub data_free_percent: Option<f64>,
    pub data_free_bytes: Option<f64>,
    pub memory_free_percent: Option<f64>,
    pub memory_pressure_level: Option<i64>,
    pub thermal_level: Option<i64>,
    pub failed_jobs: Option<i64>,
    pub crashes_24h: Option<i64>,
    pub updates_pending: Option<i64>,
    pub restart_required: Option<bool>,
    pub time_machine_running: Option<bool>,
    pub runner_online: Option<bool>,
    pub runner_busy: Option<bool>,
    pub derived_data_bytes: Option<f64>,
    pub simulators: Option<i64>,
}

fn rank(level: &Option<String>, levels: &[&str]) -> Option<i64> {
    let level = level.as_deref()?;
    levels.iter().position(|l| *l == level).map(|i| i as i64)
}

impl MacPoint {
    fn of(ts_ms: i64, m: &MacOs) -> Self {
        let d = &m.data_volume;
        Self {
            ts_ms,
            data_free_percent: available(d.availability, d.free_percent),
            data_free_bytes: available(d.availability, d.free_bytes).map(|v| v as f64),
            memory_free_percent: available(
                m.memory_pressure.availability,
                m.memory_pressure.free_percent,
            ),
            memory_pressure_level: rank(&m.memory_pressure.level, &MEMORY_LEVELS),
            thermal_level: rank(&m.thermal.level, &THERMAL_LEVELS),
            failed_jobs: available(m.launchd.availability, m.launchd.failed_count),
            crashes_24h: available(m.crashes.availability, m.crashes.last_24h),
            updates_pending: available(m.updates.availability, m.updates.pending),
            restart_required: available(m.updates.availability, m.updates.restart_required),
            time_machine_running: available(m.time_machine.availability, m.time_machine.running),
            runner_online: available(m.runner.availability, m.runner.online),
            runner_busy: available(m.runner.availability, m.runner.busy),
            derived_data_bytes: available(m.derived_data.availability, m.derived_data.bytes)
                .map(|v| v as f64),
            simulators: available(m.simulators.availability, m.simulators.count),
        }
    }
}

fn bucket(points: &[MacPoint]) -> MacPoint {
    let mean = |pick: fn(&MacPoint) -> Option<f64>| {
        let values: Vec<f64> = points.iter().filter_map(pick).collect();
        (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
    };
    let most = |pick: fn(&MacPoint) -> Option<i64>| points.iter().filter_map(pick).max();
    let any =
        |pick: fn(&MacPoint) -> Option<bool>| points.iter().filter_map(pick).reduce(|a, b| a || b);
    let all =
        |pick: fn(&MacPoint) -> Option<bool>| points.iter().filter_map(pick).reduce(|a, b| a && b);
    MacPoint {
        ts_ms: points[0].ts_ms,
        data_free_percent: mean(|p| p.data_free_percent),
        data_free_bytes: mean(|p| p.data_free_bytes),
        memory_free_percent: mean(|p| p.memory_free_percent),
        memory_pressure_level: most(|p| p.memory_pressure_level),
        thermal_level: most(|p| p.thermal_level),
        failed_jobs: most(|p| p.failed_jobs),
        crashes_24h: most(|p| p.crashes_24h),
        updates_pending: most(|p| p.updates_pending),
        restart_required: any(|p| p.restart_required),
        time_machine_running: any(|p| p.time_machine_running),
        runner_online: all(|p| p.runner_online),
        runner_busy: any(|p| p.runner_busy),
        derived_data_bytes: mean(|p| p.derived_data_bytes),
        simulators: most(|p| p.simulators),
    }
}

impl crate::series::Series for MacPoint {
    const KIND: &'static str = "macos";
    type Point = MacPoint;
    fn ts_ms(&self) -> i64 {
        self.ts_ms
    }
    fn hour(samples: &[Self], _: Option<&Self>, hour_ms: i64) -> MacPoint {
        MacPoint {
            ts_ms: hour_ms,
            ..bucket(samples)
        }
    }
}

/// One device's macOS readings for the last 24 h, held in memory for the charts and
/// stored in `history.db` (crate::series), which reloads them after a restart. Live and
/// backfilled samples both land here in time order; only charts read it.
#[derive(Debug, Default)]
pub struct History {
    points: VecDeque<MacPoint>,
}

impl History {
    /// Returns the sample to store, unless it is a duplicate or older than 24 h.
    pub fn record(&mut self, host: &HostSnapshot) -> Option<MacPoint> {
        let block = host.macos.as_ref()?;
        let point = MacPoint::of(host.observed_at_ms, block);
        self.insert(point.clone()).then_some(point)
    }

    /// A stored sample, reloaded after a restart.
    pub fn seed(&mut self, point: MacPoint) {
        self.insert(point);
    }

    fn insert(&mut self, point: MacPoint) -> bool {
        let newest = self
            .points
            .back()
            .map_or(point.ts_ms, |p| p.ts_ms.max(point.ts_ms));
        if point.ts_ms < newest - HISTORY_MS {
            return false;
        }
        let Err(index) = self.points.binary_search_by_key(&point.ts_ms, |p| p.ts_ms) else {
            return false;
        };
        self.points.insert(index, point);
        while self
            .points
            .front()
            .is_some_and(|p| p.ts_ms < newest - HISTORY_MS)
        {
            self.points.pop_front();
        }
        true
    }

    pub fn since_ms(&self) -> Option<i64> {
        self.points.front().map(|p| p.ts_ms)
    }

    pub fn points(&self, since: i64, range_ms: i64) -> Vec<MacPoint> {
        let points: Vec<MacPoint> = self
            .points
            .iter()
            .filter(|p| p.ts_ms >= since)
            .cloned()
            .collect();
        if range_ms <= 3_600_000 {
            return points;
        }
        let width = (range_ms / MAX_POINTS).max(1);
        points
            .chunk_by(|a, b| a.ts_ms.div_euclid(width) == b.ts_ms.div_euclid(width))
            .map(bucket)
            .collect()
    }
}

/// What the alert engine reads for factory-mac: the live sample's data volume.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertInput {
    pub sample_ms: i64,
    pub data_volume: DataVolume,
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../tests/fixtures/devices-ingest/macos.json");
    const AT: i64 = 1_798_620_000_000;

    #[test]
    fn example_block_is_inside_the_contract() {
        let value: Value = serde_json::from_str(EXAMPLE).unwrap();
        let block = validate(&value, AT).unwrap();
        assert_eq!(block.data_volume.free_percent, Some(41.2));
        assert_eq!(block.ssd[0].healthy, Some(true));
    }

    #[test]
    fn out_of_contract_readings_fail_only_their_sub_block() {
        let value: Value = serde_json::from_str(EXAMPLE).unwrap();
        for (edit, field) in [
            (
                &(|v: &mut Value| v["data_volume"]["free_percent"] = 100.5.into())
                    as &dyn Fn(&mut Value),
                "macos.data_volume",
            ),
            (
                &|v: &mut Value| v["data_volume"]["free_bytes"] = (1i64 << 50).into(),
                "macos.data_volume",
            ),
            (
                &|v: &mut Value| v["thermal"]["level"] = "hot".into(),
                "macos.thermal",
            ),
            (
                &|v: &mut Value| v["memory_pressure"]["level"] = "Normal".into(),
                "macos.memory_pressure",
            ),
            // A drive without a reported status is never healthy.
            (
                &|v: &mut Value| v["ssd"][0]["smart_status"] = Value::Null,
                "macos.ssd[0]",
            ),
            (
                &|v: &mut Value| v["ssd"][0]["availability"] = "unsupported".into(),
                "macos.ssd[0].healthy",
            ),
            (
                &|v: &mut Value| v["launchd"]["failed_count"] = 0.into(),
                "macos.launchd",
            ),
            (
                &|v: &mut Value| v["runner"]["busy"] = Value::Null,
                "macos.runner",
            ),
            (
                &|v: &mut Value| v["observed_at_ms"] = (AT + 1).into(),
                "macos.observed_at_ms",
            ),
        ] {
            let mut changed = value.clone();
            edit(&mut changed);
            let (code, got, _) = validate(&changed, AT).unwrap_err();
            assert_eq!(code, "invalid_metric");
            assert_eq!(got, field);
        }
        let mut conformed: MacOs = serde_json::from_value(value).unwrap();
        conformed.thermal.level = Some("hot".into());
        conform(&mut conformed, AT);
        assert_eq!(conformed.thermal.availability, Availability::Error);
        assert_eq!(conformed.thermal.level, None);
        assert_eq!(conformed.data_volume.free_percent, Some(41.2));
    }

    #[test]
    fn history_buckets_levels_and_states_conservatively() {
        let value: Value = serde_json::from_str(EXAMPLE).unwrap();
        let block: MacOs = serde_json::from_value(value).unwrap();
        let mut history = History::default();
        let mut host = crate::devices::unavailable(AT).device;
        for (i, (thermal, busy, online)) in [
            ("nominal", false, true),
            ("heavy", true, true),
            ("moderate", false, false),
        ]
        .into_iter()
        .enumerate()
        {
            let mut block = block.clone();
            block.thermal.level = Some(thermal.into());
            block.runner.busy = Some(busy);
            block.runner.online = Some(online);
            host.observed_at_ms = AT + i as i64 * 15_000;
            host.macos = Some(block);
            history.record(&host);
        }
        let raw = history.points(AT, 3_600_000);
        assert_eq!(raw.len(), 3);
        assert_eq!(raw[1].thermal_level, Some(2));
        let day = history.points(AT - 23 * 3_600_000, 24 * 3_600_000);
        assert_eq!(day.len(), 1);
        assert_eq!(day[0].thermal_level, Some(2));
        assert_eq!(day[0].runner_busy, Some(true));
        assert_eq!(day[0].runner_online, Some(false));
        assert_eq!(history.since_ms(), Some(AT));
    }
}
