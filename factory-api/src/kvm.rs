//! factory-kvm (PiKVM V4 Mini) hardware health from kvmd.
//!
//! factory-api never runs SSH. The root timer `factory-devices-kvm.timer` on
//! factory-gpu runs `deploy/devices/kvm-snapshot.py` once a minute: it reads
//! `/info?fields=hw` from kvmd's unix socket over SSH (no web credentials) and
//! publishes `var/lib/factory-devices/kvm.json`. A background task reads that file,
//! so a slow or unreachable PiKVM never touches a request path (docs/devices.md).
//! Every reading is chart only; the two alerts in `alerts.rs` read `alert_input`.
use crate::devices::{
    self, Availability, DeviceView, HealthReason, HealthReport, HealthStatus, Metric,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::VecDeque, io, path::Path};
use utoipa::ToSchema;

pub const DEVICE_ID: &str = "factory-kvm";
/// Relative to `FACTORY_DEVICES_ROOT`.
pub const SNAPSHOT: &str = "var/lib/factory-devices/kvm.json";
/// The helper's timer interval.
pub const INTERVAL_MS: i64 = 60_000;
/// Three missed helper runs.
pub const STALE_MS: i64 = 3 * INTERVAL_MS;
/// kvmd-alert thresholds: over-temperature opens at `HOT_C` and clears below `COOL_C`.
pub const HOT_C: f64 = 80.0;
pub const COOL_C: f64 = 75.0;
/// Consecutive helper samples a condition, or its recovery, must hold.
pub const SUSTAINED_SAMPLES: u32 = 3;
const HISTORY_MS: i64 = 24 * 3_600_000;
const MAX_POINTS: i64 = 360;
const NOT_REPORTED: &str = "not reported by kvmd";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KvmAvailability {
    /// The latest snapshot holds a kvmd reading.
    Available,
    /// SSH to factory-kvm failed or timed out: off, rebooting, or not allowed.
    Unreachable,
    /// SSH worked, but kvmd's answer was missing, not ok, or malformed.
    Error,
    /// No snapshot yet: the helper timer is not installed or has not run.
    NotPublished,
    PermissionDenied,
    /// The newest snapshot is older than three helper intervals.
    Stale,
}

/// One kvmd throttling flag: active now, or at some point since boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct KvmFlag {
    pub now: bool,
    pub past: bool,
}

/// `hw.health.throttling`: the Raspberry Pi firmware flags kvmd parses. A flag kvmd
/// leaves out is null.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KvmThrottling {
    pub undervoltage: Option<KvmFlag>,
    pub freq_capped: Option<KvmFlag>,
    pub throttled: Option<KvmFlag>,
    pub raw_flags: Option<i64>,
    /// kvmd's own setting: true when it ignores past flags in its health verdict.
    pub ignore_past: Option<bool>,
}

impl KvmThrottling {
    /// Flags active right now, by name.
    pub fn active(&self) -> Vec<&'static str> {
        [
            ("undervoltage", self.undervoltage),
            ("freq_capped", self.freq_capped),
            ("throttled", self.throttled),
        ]
        .into_iter()
        .filter(|(_, flag)| flag.is_some_and(|f| f.now))
        .map(|(name, _)| name)
        .collect()
    }
}

/// `hw.platform`, without the board serial.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KvmPlatform {
    /// kvmd model, such as `v4mini`.
    pub model: Option<String>,
    /// Compute module, such as `Raspberry Pi Compute Module 4 Rev 1.1`.
    pub base: Option<String>,
    pub board: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub video: Option<String>,
}

/// `hw.health` from one successful read. A value kvmd leaves out, or sends out of
/// range, is null.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KvmHealth {
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
    pub memory_available_bytes: Option<i64>,
    pub memory_total_bytes: Option<i64>,
    pub cpu_temp_c: Option<f64>,
    pub throttling: Option<KvmThrottling>,
}

/// `DeviceView.kvm`: factory-kvm's kvmd reading and how it was read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KvmView {
    pub availability: KvmAvailability,
    /// Always `ssh`: root@factory-kvm runs curl against `/run/kvmd/kvmd.sock`.
    pub transport: String,
    pub interval_ms: i64,
    /// When the helper last tried to read kvmd; null before the first snapshot.
    pub observed_at_ms: Option<i64>,
    /// The newest successful read since factory-api started.
    pub last_available_ms: Option<i64>,
    /// Why the reading is not available.
    pub detail: Option<String>,
    /// Present only while `availability` is `available`.
    pub health: Option<KvmHealth>,
    /// Last platform kvmd reported; kept while factory-kvm is unreachable.
    pub platform: Option<KvmPlatform>,
}

/// One helper sample, or a bucket of them for ranges past 1 h. Null: no reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KvmPoint {
    pub ts_ms: i64,
    /// False when no sample in the span read kvmd.
    pub available: bool,
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
    pub cpu_temp_c: Option<f64>,
    /// A bucket is true if any sample had the flag active.
    pub undervoltage: Option<bool>,
    pub freq_capped: Option<bool>,
    pub throttled: Option<bool>,
}

/// What the alert engine reads. Counts are consecutive samples ending at the newest.
#[derive(Debug, Clone, PartialEq)]
pub struct KvmAlertInput {
    pub observed_at_ms: i64,
    pub cpu_temp_c: Option<f64>,
    /// At or above `HOT_C`.
    pub hot: u32,
    /// Below `COOL_C`.
    pub cool: u32,
    /// Flags active in the newest sample.
    pub active: Vec<&'static str>,
    /// Some flag active.
    pub throttling: u32,
    /// Every reported flag inactive.
    pub unthrottled: u32,
}

#[derive(Deserialize)]
struct Kvmd {
    ok: bool,
    result: Option<KvmdResult>,
}
#[derive(Deserialize)]
struct KvmdResult {
    hw: Option<Hw>,
}
#[derive(Deserialize)]
struct Hw {
    health: Option<HwHealth>,
    #[serde(default)]
    platform: Option<KvmPlatform>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct HwHealth {
    cpu: Option<Percent>,
    mem: Option<Mem>,
    temp: Option<Temp>,
    throttling: Option<Throttling>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Percent {
    percent: Option<f64>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Mem {
    available: Option<f64>,
    percent: Option<f64>,
    total: Option<f64>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Temp {
    cpu: Option<f64>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Throttling {
    ignore_past: Option<bool>,
    raw_flags: Option<i64>,
    parsed_flags: Option<Flags>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Flags {
    freq_capped: Option<KvmFlag>,
    throttled: Option<KvmFlag>,
    undervoltage: Option<KvmFlag>,
}

fn within(value: Option<f64>, low: f64, high: f64) -> Option<f64> {
    value.filter(|v| v.is_finite() && (low..=high).contains(v))
}
fn bytes(value: Option<f64>) -> Option<i64> {
    within(value, 0.0, 9.0e15).map(|v| v as i64)
}

/// Parses kvmd's `GET /info?fields=hw` answer, `{"ok": true, "result": {"hw": …}}`.
pub fn parse_kvmd(value: &Value) -> Result<(KvmHealth, Option<KvmPlatform>), String> {
    let kvmd: Kvmd = serde_json::from_value(value.clone()).map_err(|_| "malformed kvmd answer")?;
    if !kvmd.ok {
        return Err("kvmd answered ok=false".into());
    }
    let hw = kvmd
        .result
        .and_then(|r| r.hw)
        .ok_or("kvmd answer has no hw")?;
    let health = hw.health.ok_or("kvmd answer has no hw.health")?;
    let mem = health.mem.unwrap_or_default();
    let throttling = health.throttling.map(|t| {
        let flags = t.parsed_flags.unwrap_or_default();
        KvmThrottling {
            undervoltage: flags.undervoltage,
            freq_capped: flags.freq_capped,
            throttled: flags.throttled,
            raw_flags: t.raw_flags,
            ignore_past: t.ignore_past,
        }
    });
    Ok((
        KvmHealth {
            cpu_percent: within(health.cpu.and_then(|c| c.percent), 0.0, 100.0),
            memory_percent: within(mem.percent, 0.0, 100.0),
            memory_available_bytes: bytes(mem.available),
            memory_total_bytes: bytes(mem.total),
            cpu_temp_c: within(health.temp.and_then(|t| t.cpu), -40.0, 150.0),
            throttling,
        },
        hw.platform,
    ))
}

#[derive(Deserialize)]
struct SnapshotFile {
    schema: i64,
    observed_at_ms: i64,
    availability: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    kvmd: Option<Value>,
}

/// One read of the published snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    pub availability: KvmAvailability,
    pub observed_at_ms: Option<i64>,
    pub detail: Option<String>,
    pub health: Option<KvmHealth>,
    pub platform: Option<KvmPlatform>,
}

impl Read {
    fn failed(availability: KvmAvailability, observed_at_ms: Option<i64>, detail: &str) -> Self {
        Self {
            availability,
            observed_at_ms,
            detail: Some(detail.chars().take(160).collect()),
            health: None,
            platform: None,
        }
    }
}

/// Parses the helper's `kvm.json` (schema 1).
pub fn parse_snapshot(bytes: &[u8]) -> Read {
    let Ok(file) = serde_json::from_slice::<SnapshotFile>(bytes) else {
        return Read::failed(KvmAvailability::Error, None, "malformed kvm snapshot");
    };
    let at = Some(file.observed_at_ms);
    if file.schema != 1 {
        return Read::failed(
            KvmAvailability::Error,
            at,
            "unsupported kvm snapshot schema",
        );
    }
    let error = file.error.as_deref().unwrap_or("no detail");
    match file.availability.as_str() {
        "available" => match file.kvmd.as_ref().map(parse_kvmd) {
            Some(Ok((health, platform))) => Read {
                availability: KvmAvailability::Available,
                observed_at_ms: at,
                detail: None,
                health: Some(health),
                platform,
            },
            Some(Err(error)) => Read::failed(KvmAvailability::Error, at, &error),
            None => Read::failed(
                KvmAvailability::Error,
                at,
                "kvm snapshot has no kvmd answer",
            ),
        },
        "unreachable" => Read::failed(KvmAvailability::Unreachable, at, error),
        _ => Read::failed(KvmAvailability::Error, at, error),
    }
}

/// Reads `{root}/var/lib/factory-devices/kvm.json`. Blocking; call off the runtime.
pub fn read_snapshot(root: &Path) -> Read {
    match std::fs::read(root.join(SNAPSHOT)) {
        Ok(bytes) if bytes.len() > devices::READ_CAP => {
            Read::failed(KvmAvailability::Error, None, "kvm snapshot is too large")
        }
        Ok(bytes) => parse_snapshot(&bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Read::failed(
            KvmAvailability::NotPublished,
            None,
            "kvm snapshot not published; install deploy/devices",
        ),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Read::failed(
            KvmAvailability::PermissionDenied,
            None,
            "kvm snapshot is not readable",
        ),
        Err(_) => Read::failed(KvmAvailability::Error, None, "kvm snapshot read failed"),
    }
}

fn point(read: &Read, at: i64) -> KvmPoint {
    let health = read.health.as_ref();
    let flag = |pick: fn(&KvmThrottling) -> Option<KvmFlag>| {
        health
            .and_then(|h| h.throttling.as_ref())
            .and_then(pick)
            .map(|f| f.now)
    };
    KvmPoint {
        ts_ms: at,
        available: health.is_some(),
        cpu_percent: health.and_then(|h| h.cpu_percent),
        memory_percent: health.and_then(|h| h.memory_percent),
        cpu_temp_c: health.and_then(|h| h.cpu_temp_c),
        undervoltage: flag(|t| t.undervoltage),
        freq_capped: flag(|t| t.freq_capped),
        throttled: flag(|t| t.throttled),
    }
}

fn bucket(points: &[&KvmPoint]) -> KvmPoint {
    let mean = |pick: fn(&KvmPoint) -> Option<f64>| {
        let values: Vec<f64> = points.iter().filter_map(|p| pick(p)).collect();
        (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
    };
    let any = |pick: fn(&KvmPoint) -> Option<bool>| {
        points.iter().filter_map(|p| pick(p)).reduce(|a, b| a || b)
    };
    KvmPoint {
        ts_ms: points[0].ts_ms,
        available: points.iter().any(|p| p.available),
        cpu_percent: mean(|p| p.cpu_percent),
        memory_percent: mean(|p| p.memory_percent),
        cpu_temp_c: mean(|p| p.cpu_temp_c),
        undervoltage: any(|p| p.undervoltage),
        freq_capped: any(|p| p.freq_capped),
        throttled: any(|p| p.throttled),
    }
}

impl crate::series::Series for KvmPoint {
    const KIND: &'static str = "kvm";
    type Point = KvmPoint;
    fn ts_ms(&self) -> i64 {
        self.ts_ms
    }
    fn hour(samples: &[Self], _: Option<&Self>, hour_ms: i64) -> KvmPoint {
        KvmPoint {
            ts_ms: hour_ms,
            ..bucket(&samples.iter().collect::<Vec<_>>())
        }
    }
}

/// The latest snapshot and the last 24 h of samples, held in memory for the charts
/// and stored in `history.db` (crate::series), which reloads them after a restart.
#[derive(Default)]
pub struct Store {
    latest: Option<Read>,
    platform: Option<KvmPlatform>,
    last_available_ms: Option<i64>,
    /// One per distinct snapshot, oldest first.
    points: VecDeque<KvmPoint>,
}

impl Store {
    /// Applies one file read. True when it is a new snapshot: a history sample and a
    /// stream frame.
    pub fn apply(&mut self, read: Read) -> bool {
        let fresh = read
            .observed_at_ms
            .is_some_and(|at| self.points.back().is_none_or(|last| at > last.ts_ms));
        if let Some(at) = read.observed_at_ms.filter(|_| fresh) {
            self.points.push_back(point(&read, at));
            while self
                .points
                .front()
                .is_some_and(|p| p.ts_ms < at - HISTORY_MS)
            {
                self.points.pop_front();
            }
            if read.availability == KvmAvailability::Available {
                self.last_available_ms = Some(at);
            }
        }
        if read.platform.is_some() {
            self.platform = read.platform.clone();
        }
        self.latest = Some(read);
        fresh
    }

    pub fn view(&self, now: i64) -> KvmView {
        let mut view = KvmView {
            availability: KvmAvailability::NotPublished,
            transport: "ssh".into(),
            interval_ms: INTERVAL_MS,
            observed_at_ms: None,
            last_available_ms: self.last_available_ms,
            detail: Some("waiting for the first kvm snapshot read".into()),
            health: None,
            platform: self.platform.clone(),
        };
        if let Some(read) = &self.latest {
            view.availability = read.availability;
            view.observed_at_ms = read.observed_at_ms;
            view.detail = read.detail.clone();
            view.health = read.health.clone();
            if let Some(at) = read.observed_at_ms
                && now.saturating_sub(at) > STALE_MS
            {
                view.availability = KvmAvailability::Stale;
                view.detail = Some(format!(
                    "newest kvm snapshot is older than {} s; check factory-devices-kvm.timer",
                    STALE_MS / 1000
                ));
                view.health = None;
            }
        }
        view
    }

    /// factory-kvm as a device view: kvmd's CPU, memory and temperature fill the
    /// shared fields, everything kvmd does not report is unsupported, and `kvm`
    /// carries the rest.
    pub fn device_view(&self, now: i64) -> DeviceView {
        device_view(self.view(now), now)
    }

    /// Samples at or after `since`: each one up to 1 h, else buckets of `range_ms / 360`.
    pub fn history(&self, since: i64, range_ms: i64) -> Vec<KvmPoint> {
        let held: Vec<&KvmPoint> = self.points.iter().filter(|p| p.ts_ms >= since).collect();
        if range_ms <= 3_600_000 {
            return held.into_iter().cloned().collect();
        }
        let width = (range_ms / MAX_POINTS).max(1);
        held.chunk_by(|a, b| a.ts_ms.div_euclid(width) == b.ts_ms.div_euclid(width))
            .map(bucket)
            .collect()
    }

    pub fn since_ms(&self) -> Option<i64> {
        self.points.front().map(|p| p.ts_ms)
    }

    /// The newest sample, which `apply` just added when it returned true.
    pub fn newest(&self) -> Option<&KvmPoint> {
        self.points.back()
    }

    /// Stored samples, oldest first, into a store that has read no snapshot yet.
    pub fn seed(&mut self, points: impl IntoIterator<Item = KvmPoint>) {
        for point in points {
            if self
                .points
                .back()
                .is_none_or(|last| point.ts_ms > last.ts_ms)
            {
                if point.available {
                    self.last_available_ms = Some(point.ts_ms);
                }
                self.points.push_back(point);
            }
        }
        let newest = self.points.back().map_or(0, |p| p.ts_ms);
        while self
            .points
            .front()
            .is_some_and(|p| p.ts_ms < newest - HISTORY_MS)
        {
            self.points.pop_front();
        }
    }

    /// None unless the newest snapshot is a fresh kvmd reading: an unreachable,
    /// failing or stale PiKVM neither opens nor clears a kvmd alert.
    pub fn alert_input(&self, now: i64) -> Option<KvmAlertInput> {
        let read = self.latest.as_ref()?;
        let health = read.health.as_ref()?;
        let at = read.observed_at_ms?;
        if now.saturating_sub(at) > STALE_MS || self.points.back()?.ts_ms != at {
            return None;
        }
        // A run ends at an unreadable sample, or at a gap where the helper stopped.
        let streak = |test: &dyn Fn(&KvmPoint) -> bool| {
            let mut next = at;
            self.points
                .iter()
                .rev()
                .take_while(|p| {
                    let joined = next - p.ts_ms <= STALE_MS;
                    next = p.ts_ms;
                    joined && p.available && test(p)
                })
                .count() as u32
        };
        let any_now =
            |p: &KvmPoint| [p.undervoltage, p.freq_capped, p.throttled].contains(&Some(true));
        let reported = |p: &KvmPoint| {
            [p.undervoltage, p.freq_capped, p.throttled]
                .iter()
                .any(Option::is_some)
        };
        Some(KvmAlertInput {
            observed_at_ms: at,
            cpu_temp_c: health.cpu_temp_c,
            hot: streak(&|p| p.cpu_temp_c.is_some_and(|t| t >= HOT_C)),
            cool: streak(&|p| p.cpu_temp_c.is_some_and(|t| t < COOL_C)),
            active: health
                .throttling
                .as_ref()
                .map(KvmThrottling::active)
                .unwrap_or_default(),
            throttling: streak(&any_now),
            unthrottled: streak(&|p| reported(p) && !any_now(p)),
        })
    }
}

fn reported(unit: &str, at: i64, value: Option<f64>) -> Metric {
    match value {
        Some(value) => devices::metric(unit, at, Availability::Available, Some(value), None),
        None => devices::metric(
            unit,
            at,
            Availability::Unsupported,
            None,
            Some(NOT_REPORTED.into()),
        ),
    }
}

fn reason(
    status: HealthStatus,
    metric: &str,
    threshold: &str,
    value: Option<f64>,
    detail: String,
) -> HealthReason {
    HealthReason {
        status,
        metric: metric.into(),
        threshold: threshold.into(),
        value,
        detail,
    }
}

fn device_view(kvm: KvmView, now: i64) -> DeviceView {
    let mut view = devices::unavailable(now);
    let at = kvm.observed_at_ms.unwrap_or(now);
    let host = &mut view.device;
    host.device_id = DEVICE_ID.into();
    host.identity.hostname = Some(DEVICE_ID.into());
    host.observed_at_ms = at;
    // kvmd reports none of these; never present them as waiting or zero.
    for metric in [
        &mut host.identity.uptime,
        &mut host.cpu.iowait,
        &mut host.cpu.load1,
        &mut host.cpu.load5,
        &mut host.cpu.load15,
        &mut host.memory.swap_total,
        &mut host.memory.swap_free,
        &mut host.disk_io.read,
        &mut host.disk_io.write,
        &mut host.network.rx,
        &mut host.network.tx,
    ] {
        metric.observed_at_ms = at;
        metric.detail = Some(NOT_REPORTED.into());
    }
    let maintenance = &mut host.maintenance;
    maintenance.reboot.detail = Some(NOT_REPORTED.into());
    maintenance.ups.detail = Some("UPS is reported only for factory-gpu".into());
    host.collector.fast_interval_ms = INTERVAL_MS;
    host.collector.slow_interval_ms = INTERVAL_MS;
    host.collector.last_fast_ms = kvm.last_available_ms;
    host.collector.last_slow_ms = kvm.last_available_ms;
    host.collector.fast_ok = kvm.availability == KvmAvailability::Available;
    host.collector.detail = kvm.detail.clone();
    let mut reasons = vec![];
    match &kvm.health {
        Some(health) => {
            host.cpu.utilization = reported("%", at, health.cpu_percent);
            host.cpu.temperature = reported("C", at, health.cpu_temp_c);
            host.memory.total = reported("bytes", at, health.memory_total_bytes.map(|v| v as f64));
            host.memory.available =
                reported("bytes", at, health.memory_available_bytes.map(|v| v as f64));
            host.memory.used = reported(
                "bytes",
                at,
                health
                    .memory_total_bytes
                    .zip(health.memory_available_bytes)
                    .map(|(total, available)| total.saturating_sub(available).max(0) as f64),
            );
            if let Some(temp) = health.cpu_temp_c.filter(|t| *t >= HOT_C) {
                reasons.push(reason(
                    HealthStatus::Warning,
                    "kvmd.temp.cpu",
                    "80 C",
                    Some(temp),
                    format!("kvmd CPU temperature {temp:.1} C"),
                ));
            }
            let active = health
                .throttling
                .as_ref()
                .map(KvmThrottling::active)
                .unwrap_or_default();
            if !active.is_empty() {
                reasons.push(reason(
                    HealthStatus::Warning,
                    "kvmd.throttling",
                    "no flag now",
                    None,
                    format!("kvmd reports {} now", active.join(", ")),
                ));
            }
        }
        None => {
            let detail = kvm.detail.clone().unwrap_or_else(|| NOT_REPORTED.into());
            let availability = match kvm.availability {
                KvmAvailability::Stale => Availability::Stale,
                KvmAvailability::PermissionDenied => Availability::PermissionDenied,
                KvmAvailability::NotPublished | KvmAvailability::Unreachable => {
                    Availability::Unsupported
                }
                _ => Availability::Error,
            };
            for (metric, unit) in [
                (&mut host.cpu.utilization, "%"),
                (&mut host.cpu.temperature, "C"),
                (&mut host.memory.total, "bytes"),
                (&mut host.memory.available, "bytes"),
                (&mut host.memory.used, "bytes"),
            ] {
                *metric = devices::metric(unit, at, availability, None, Some(detail.clone()));
            }
            // An off or unreachable satellite is unknown, not unhealthy: the fleet
            // tile already says it is off. A stopped helper is stale.
            let status = if kvm.availability == KvmAvailability::Stale {
                HealthStatus::Stale
            } else {
                HealthStatus::Unknown
            };
            // Only a stale snapshot's age is a reading against a threshold.
            let (threshold, age) = if status == HealthStatus::Stale {
                let age = kvm
                    .observed_at_ms
                    .map(|at| now.saturating_sub(at) as f64 / 1000.0);
                (format!("{} s", STALE_MS / 1000), age)
            } else {
                ("available".to_string(), None)
            };
            reasons.push(reason(
                status,
                "kvm.snapshot",
                &threshold,
                age,
                detail.clone(),
            ));
            view.warnings = vec![format!("kvm: {detail}")];
        }
    }
    if kvm.health.is_some() {
        view.warnings = vec![];
    }
    let status = reasons
        .iter()
        .map(|r| r.status)
        .find(|s| *s != HealthStatus::Healthy)
        .unwrap_or(HealthStatus::Healthy);
    view.device.health = HealthReport { status, reasons };
    view.kvm = Some(kvm);
    view.satellite = true;
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000_000;

    fn live() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/kvm/kvmd-info-hw.json")).unwrap()
    }

    /// A helper snapshot at `at` from kvmd's live answer with `edit` applied.
    fn snapshot(at: i64, edit: impl FnOnce(&mut Value)) -> Read {
        let mut kvmd = live();
        edit(&mut kvmd);
        parse_snapshot(
            serde_json::json!({"schema": 1, "observed_at_ms": at, "availability": "available", "kvmd": kvmd})
                .to_string()
                .as_bytes(),
        )
    }
    fn hot(at: i64, temp: f64) -> Read {
        snapshot(at, |v| {
            v["result"]["hw"]["health"]["temp"]["cpu"] = temp.into()
        })
    }
    fn unreachable(at: i64) -> Read {
        parse_snapshot(
            serde_json::json!({"schema": 1, "observed_at_ms": at, "availability": "unreachable", "error": "ssh could not connect (exit 255)"})
                .to_string()
                .as_bytes(),
        )
    }

    #[test]
    fn parses_the_live_kvmd_answer() {
        let (health, platform) = parse_kvmd(&live()).unwrap();
        assert_eq!(health.cpu_percent, Some(36.0));
        assert_eq!(health.memory_percent, Some(26.9));
        assert_eq!(health.memory_available_bytes, Some(1_374_384_128));
        assert_eq!(health.memory_total_bytes, Some(1_880_272_896));
        assert_eq!(health.cpu_temp_c, Some(41.868));
        let throttling = health.throttling.unwrap();
        let off = Some(KvmFlag {
            now: false,
            past: false,
        });
        assert_eq!(
            (
                throttling.undervoltage,
                throttling.freq_capped,
                throttling.throttled
            ),
            (off, off, off)
        );
        assert_eq!(
            (throttling.raw_flags, throttling.ignore_past),
            (Some(0), Some(true))
        );
        assert!(throttling.active().is_empty());
        let platform = platform.unwrap();
        assert_eq!(platform.model.as_deref(), Some("v4mini"));
        assert_eq!(
            platform.base.as_deref(),
            Some("Raspberry Pi Compute Module 4 Rev 1.1")
        );
        assert_eq!(platform.board.as_deref(), Some("rpi4"));
        assert_eq!(platform.kind.as_deref(), Some("rpi"));
        // The serial is not part of the view.
        assert!(
            !serde_json::to_string(&platform)
                .unwrap()
                .contains("100000007945C068")
        );
    }

    #[test]
    fn kvmd_answers_that_are_not_readings() {
        let mut flags = live();
        flags["result"]["hw"]["health"]["throttling"]["parsed_flags"]["undervoltage"]["now"] =
            true.into();
        flags["result"]["hw"]["health"]["throttling"]["parsed_flags"]["throttled"]["now"] =
            true.into();
        let (health, _) = parse_kvmd(&flags).unwrap();
        assert_eq!(
            health.throttling.unwrap().active(),
            ["undervoltage", "throttled"]
        );
        // Out of range or wrongly typed values are null, never zero.
        let mut odd = live();
        odd["result"]["hw"]["health"]["cpu"]["percent"] = 250.into();
        odd["result"]["hw"]["health"]["temp"] = serde_json::json!({});
        odd["result"]["hw"]["health"]["mem"]["total"] = (-1).into();
        let (health, _) = parse_kvmd(&odd).unwrap();
        assert_eq!(
            (
                health.cpu_percent,
                health.cpu_temp_c,
                health.memory_total_bytes
            ),
            (None, None, None)
        );
        assert_eq!(health.memory_available_bytes, Some(1_374_384_128));
        for bad in [
            serde_json::json!({"ok": false, "result": {"hw": {"health": {}}}}),
            serde_json::json!({"ok": true, "result": {}}),
            serde_json::json!({"ok": true, "result": {"hw": {"platform": {}}}}),
            serde_json::json!({"ok": true, "result": {"hw": {"health": {"cpu": {"percent": "36"}}}}}),
            serde_json::json!([]),
        ] {
            assert!(parse_kvmd(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn snapshot_availability() {
        let read = snapshot(T0, |_| {});
        assert_eq!(read.availability, KvmAvailability::Available);
        assert_eq!(read.observed_at_ms, Some(T0));
        let down = unreachable(T0);
        assert_eq!(down.availability, KvmAvailability::Unreachable);
        assert_eq!(
            down.detail.as_deref(),
            Some("ssh could not connect (exit 255)")
        );
        assert!(down.health.is_none());
        assert_eq!(
            parse_snapshot(b"not json").availability,
            KvmAvailability::Error
        );
        let future = br#"{"schema": 2, "observed_at_ms": 1, "availability": "available"}"#;
        assert_eq!(
            parse_snapshot(future).detail.as_deref(),
            Some("unsupported kvm snapshot schema")
        );
        let broken = br#"{"schema": 1, "observed_at_ms": 1, "availability": "available", "kvmd": {"ok": false}}"#;
        assert_eq!(parse_snapshot(broken).availability, KvmAvailability::Error);
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_snapshot(dir.path()).availability,
            KvmAvailability::NotPublished
        );
    }

    #[test]
    fn device_view_fills_shared_fields_and_marks_the_satellite() {
        let mut store = Store::default();
        assert!(store.apply(snapshot(T0, |_| {})));
        assert!(
            !store.apply(snapshot(T0, |_| {})),
            "the same snapshot is not a new sample"
        );
        let view = store.device_view(T0 + 1000);
        assert!(view.satellite);
        assert_eq!(view.device.device_id, DEVICE_ID);
        assert_eq!(view.device.health.status, HealthStatus::Healthy);
        assert_eq!(view.device.cpu.utilization.value, Some(36.0));
        assert_eq!(view.device.cpu.temperature.value, Some(41.868));
        assert_eq!(view.device.memory.total.value, Some(1_880_272_896.0));
        assert_eq!(view.device.memory.used.value, Some(505_888_768.0));
        assert_eq!(
            view.device.cpu.load1.availability,
            Availability::Unsupported
        );
        assert_eq!(view.device.cpu.load1.detail.as_deref(), Some(NOT_REPORTED));
        let kvm = view.kvm.as_ref().unwrap();
        assert_eq!(kvm.availability, KvmAvailability::Available);
        assert_eq!(
            kvm.platform.as_ref().unwrap().model.as_deref(),
            Some("v4mini")
        );
        assert!(view.warnings.is_empty());
        // Instantaneous conditions only warn; the alerts need them sustained.
        store.apply(snapshot(T0 + INTERVAL_MS, |v| {
            v["result"]["hw"]["health"]["temp"]["cpu"] = 81.5.into();
            v["result"]["hw"]["health"]["throttling"]["parsed_flags"]["freq_capped"]["now"] =
                true.into();
        }));
        let health = store.device_view(T0 + INTERVAL_MS).device.health;
        assert_eq!(health.status, HealthStatus::Warning);
        assert_eq!(health.reasons.len(), 2);
    }

    #[test]
    fn unreachable_and_stale_are_never_current_readings() {
        let mut store = Store::default();
        let waiting = store.device_view(T0);
        assert_eq!(
            waiting.kvm.as_ref().unwrap().availability,
            KvmAvailability::NotPublished
        );
        assert_eq!(waiting.device.health.status, HealthStatus::Unknown);
        store.apply(snapshot(T0, |_| {}));
        store.apply(unreachable(T0 + INTERVAL_MS));
        let off = store.device_view(T0 + INTERVAL_MS + 1000);
        assert_eq!(off.device.health.status, HealthStatus::Unknown);
        assert_eq!(off.device.health.reasons[0].value, None);
        assert_eq!(off.device.cpu.utilization.value, None);
        assert_eq!(off.device.cpu.temperature.value, None);
        let kvm = off.kvm.unwrap();
        assert_eq!(kvm.availability, KvmAvailability::Unreachable);
        assert_eq!(kvm.last_available_ms, Some(T0));
        // The platform stays known while factory-kvm is off.
        assert_eq!(kvm.platform.unwrap().board.as_deref(), Some("rpi4"));
        assert!(store.alert_input(T0 + INTERVAL_MS).is_none());
        // A helper that stopped publishing is stale, and its old reading is not used.
        store.apply(snapshot(T0 + 2 * INTERVAL_MS, |_| {}));
        let late = T0 + 2 * INTERVAL_MS + STALE_MS + 1;
        let stale = store.device_view(late);
        assert_eq!(stale.device.health.status, HealthStatus::Stale);
        assert_eq!(stale.device.health.reasons[0].threshold, "180 s");
        assert_eq!(stale.device.cpu.utilization.value, None);
        assert!(store.alert_input(late).is_none());
    }

    #[test]
    fn alert_streaks_count_consecutive_fresh_samples() {
        let mut store = Store::default();
        let mut at = T0;
        for temp in [85.0, 82.0, 79.0, 81.0, 80.0] {
            store.apply(hot(at, temp));
            at += INTERVAL_MS;
        }
        let input = store.alert_input(at - INTERVAL_MS).unwrap();
        // 79 °C broke the first run; 81 and exactly 80 count.
        assert_eq!((input.hot, input.cool), (2, 0));
        store.apply(unreachable(at));
        assert!(store.alert_input(at).is_none());
        at += INTERVAL_MS;
        store.apply(hot(at, 74.9));
        // The unreachable sample breaks the run.
        let input = store.alert_input(at).unwrap();
        assert_eq!((input.hot, input.cool), (0, 1));
        at += INTERVAL_MS;
        store.apply(snapshot(at, |v| {
            v["result"]["hw"]["health"]["throttling"]["parsed_flags"]["undervoltage"]["now"] =
                true.into()
        }));
        let input = store.alert_input(at).unwrap();
        assert_eq!((input.throttling, input.unthrottled), (1, 0));
        assert_eq!(input.active, ["undervoltage"]);
    }

    #[test]
    fn history_buckets_flags_as_any() {
        let mut store = Store::default();
        for i in 0..10 {
            store.apply(snapshot(T0 + i * INTERVAL_MS, |v| {
                v["result"]["hw"]["health"]["temp"]["cpu"] = (40.0 + i as f64).into();
                v["result"]["hw"]["health"]["throttling"]["parsed_flags"]["throttled"]["now"] =
                    (i == 3).into();
            }));
        }
        store.apply(unreachable(T0 + 10 * INTERVAL_MS));
        let raw = store.history(T0, 3_600_000);
        assert_eq!(raw.len(), 11);
        assert!(!raw[10].available && raw[10].cpu_temp_c.is_none());
        let day = store.history(T0 - 3_600_000, 24 * 3_600_000);
        // 4 min buckets: the throttled sample marks its bucket only.
        let flagged: Vec<_> = day.iter().map(|p| p.throttled).collect();
        assert!(flagged.iter().filter(|f| **f == Some(true)).count() == 1);
        assert!(day.iter().all(|p| p.available));
        assert_eq!(store.since_ms(), Some(T0));
    }
}
