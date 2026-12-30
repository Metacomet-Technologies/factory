//! factory-console and factory-mac telemetry agent (docs/devices-ingest.md, "Agent
//! upload rules").
//!
//! On Linux, collection is factory-api's phase-1 collector (`devices::sample_timeout`),
//! run against this host, plus the console platform block (`platform::collect`). On
//! macOS it is `macos`: kernel readings plus the `macos` block. The agent adds the v1 contract identity, marks unpublished
//! status files unsupported, keeps every value inside the contract so one bad
//! sensor cannot get a whole sample rejected, and writes every sample to a local
//! SQLite queue before sending it (`queue`). The newest sample goes live; samples
//! that could not be sent are backfilled later in batches. It sends no commands and
//! takes no remediation; offline self-checks act only on this host.
use factory_api::devices::{self, Availability, ClockView, Drive, Filesystem, Metric, NamedMetric};
use factory_api::devices_ingest::{
    self, DeviceSampleV1, SampleAgent, SampleMaintenance, SampleQueue,
};
use factory_api::platform;
use std::{
    collections::{BTreeSet, HashMap},
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

pub mod macos;
pub mod queue;
pub use queue::Queue;

/// This host's device id: factory-mac on macOS, factory-console on Linux.
#[cfg(target_os = "macos")]
pub const DEVICE_ID: &str = macos::DEVICE_ID;
#[cfg(not(target_os = "macos"))]
pub const DEVICE_ID: &str = "factory-console";
pub const AGENT_NAME: &str = "factory-devices-agent";
pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BACKUP_STATUS: &str = "var/lib/factory-backup-status/status.json";
pub const REBOOT_STATUS: &str = "var/lib/factory-reboot-status/status.json";
const MAX_TEXT: usize = 256;
const MAX_INT: f64 = 9_007_199_254_740_991.0;

/// Contract timings. Tests shorten them; production uses `Default`.
#[derive(Debug, Clone)]
pub struct Timing {
    pub fast: Duration,
    pub attempt_timeout: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub auth_retry: Duration,
    pub auth_log: Duration,
    /// Between backlog batches, inside the server's 4 requests per second.
    pub backfill_pause: Duration,
    /// Queue retention and offline self-checks.
    pub maintenance: Duration,
    /// No upload answered for this long: offline (factory-api shows the device
    /// stale), so local self-checks run.
    pub offline: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            fast: Duration::from_millis(devices::FAST_INTERVAL_MS as u64),
            attempt_timeout: Duration::from_secs(5),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            auth_retry: Duration::from_secs(300),
            auth_log: Duration::from_secs(3600),
            backfill_pause: Duration::from_millis(500),
            maintenance: Duration::from_secs(300),
            offline: Duration::from_millis(devices_ingest::REMOTE_STALE_MS as u64),
        }
    }
}

/// The bearer credential. Debug and Display never show it.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// `fdv1_` plus 43 base64url characters; surrounding whitespace is ignored.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let body = text.strip_prefix("fdv1_")?;
        (body.len() == 43
            && body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .then(|| Self(text.to_string()))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(redacted)")
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Random v4 UUID from the kernel CSPRNG.
pub fn new_session_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    #[cfg(target_os = "macos")]
    let filled = unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) == 0 };
    #[cfg(not(target_os = "macos"))]
    let filled = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) }
        == bytes.len() as isize;
    if !filled {
        return Err(io::Error::last_os_error());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

/// Kernel NTP state, as `timedatectl`'s NTPSynchronized: a read-only adjtimex.
/// `None` when the call fails, for example under a seccomp `@clock` filter.
#[cfg(not(target_os = "macos"))]
pub fn clock_synchronized() -> Option<bool> {
    let mut tx: libc::timex = unsafe { std::mem::zeroed() };
    if unsafe { libc::adjtimex(&mut tx) } < 0 {
        return None;
    }
    Some(tx.status & libc::STA_UNSYNC == 0)
}

/// Kernel NTP state as timed keeps it: a read-only `ntp_adjtime`.
#[cfg(target_os = "macos")]
pub fn clock_synchronized() -> Option<bool> {
    macos::sys::clock_synchronized()
}

/// Where readings come from. Tests use a fixture root and a fake clock.
pub struct Sources {
    pub root: PathBuf,
    pub clock: fn() -> Option<bool>,
    pub probe_timeout: Duration,
    /// Failed systemd units: `systemctl` over D-Bus on the host, a fake in tests.
    pub units: fn(Duration) -> Result<Vec<platform::FailedUnit>, String>,
    /// macOS: the factory-mac collector, used instead of `root`, `clock` and `units`.
    pub mac: Option<macos::Mac>,
}

impl Sources {
    pub fn host(root: PathBuf) -> Self {
        Self {
            root,
            clock: clock_synchronized,
            probe_timeout: Duration::from_secs(1),
            units: platform::systemctl_failed_units,
            mac: None,
        }
    }
}

/// One agent process: a session and its sequence counter.
pub struct Collector {
    sampler: devices::Sampler,
    sources: Sources,
    session_id: String,
    seq: i64,
}

impl Collector {
    pub fn new(sources: Sources, session_id: String) -> Self {
        Self {
            sampler: devices::Sampler::default(),
            sources,
            session_id,
            seq: 0,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Take one fast sample (and slow inventory when due). Never fails: every
    /// broken source is encoded on its own metric.
    pub fn sample(&mut self, now: i64) -> DeviceSampleV1 {
        if let Some(mac) = &mut self.sources.mac {
            self.seq += 1;
            return mac.sample(now, &self.session_id, self.seq);
        }
        let root = self.sources.root.clone();
        let clock = (self.sources.clock)();
        let backup_path = root.join(BACKUP_STATUS);
        let reboot_path = root.join(REBOOT_STATUS);
        let inputs = devices::Inputs {
            now_ms: now,
            gpu: None,
            ups: None,
            services: vec![],
            backup_path: backup_path.clone(),
            reboot_path: reboot_path.clone(),
            clock_synchronized: clock == Some(true),
        };
        let host = devices::sample_timeout(
            &root,
            &mut self.sampler,
            &inputs,
            self.sources.probe_timeout,
        )
        .device;
        self.seq += 1;
        let mut maintenance = SampleMaintenance {
            backup: host.maintenance.backup,
            clock: host.maintenance.clock,
            reboot: host.maintenance.reboot,
        };
        if clock.is_none() {
            maintenance.clock = ClockView {
                synchronized: None,
                availability: Availability::Error,
                observed_at_ms: now,
            };
        }
        // No published file on this node is "unsupported", not a fault.
        if absent(&backup_path) {
            maintenance.backup.availability = Availability::Unsupported;
        }
        if absent(&reboot_path) {
            maintenance.reboot.availability = Availability::Unsupported;
            maintenance.reboot.detail = Some("no published reboot status".into());
        }
        let mut sample = DeviceSampleV1 {
            schema_version: 1,
            device_id: DEVICE_ID.into(),
            agent: SampleAgent {
                name: AGENT_NAME.into(),
                version: AGENT_VERSION.into(),
            },
            session_id: self.session_id.clone(),
            seq: self.seq,
            observed_at_ms: now,
            sent_at_ms: now,
            identity: host.identity,
            cpu: host.cpu,
            memory: host.memory,
            filesystems: visible(&root, host.filesystems),
            drives: host.drives,
            disk_io: host.disk_io,
            network: host.network,
            cooling: host.cooling,
            power: host.power,
            macos: None,
            platform: Some(platform::collect(
                &root,
                now,
                self.sources.probe_timeout,
                &self.sources.units,
            )),
            maintenance,
            collector: host.collector,
            // Measured at send time, never stored with the sample.
            queue: None,
        };
        conform(&mut sample);
        sample
    }
}

/// Only a missing path is absent. An unreadable parent is permission_denied,
/// which phase 1 already reports.
fn absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn unescape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && let Ok(code) = u8::from_str_radix(&value[index + 1..index + 4], 8)
        {
            out.push(code);
            index += 4;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Drop filesystems this process cannot really see: the unit's own PrivateTmp
/// binds (`/tmp`, `/var/tmp` from `systemd-private-*`) and mountpoints covered
/// by a later mount (ProtectHome's inaccessible /home), whose statvfs would
/// describe the covering mount. Without mountinfo the list is unchanged.
fn visible(root: &Path, filesystems: Vec<Filesystem>) -> Vec<Filesystem> {
    let Ok(text) = fs::read_to_string(root.join("proc/self/mountinfo")) else {
        return filesystems;
    };
    let mut top: HashMap<String, (String, String, String)> = HashMap::new();
    for line in text.lines() {
        let Some((pre, post)) = line.split_once(" - ") else {
            continue;
        };
        let pre: Vec<_> = pre.split_whitespace().collect();
        let post: Vec<_> = post.split_whitespace().collect();
        if pre.len() < 5 || post.len() < 2 {
            continue;
        }
        top.insert(
            unescape(pre[4]),
            (unescape(pre[3]), post[0].to_string(), unescape(post[1])),
        );
    }
    filesystems
        .into_iter()
        .filter(|fs| {
            top.get(&fs.mountpoint)
                .is_some_and(|(root, fstype, source)| {
                    !root.contains("/systemd-private-")
                        && *fstype == fs.fstype
                        && *source == fs.source
                })
        })
        .collect()
}

fn clip(text: &mut String) {
    clip_to(text, MAX_TEXT);
}

/// Truncate to at most `max` bytes on a char boundary.
fn clip_to(text: &mut String, max: usize) {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

fn clip_opt(text: &mut Option<String>) {
    if let Some(text) = text {
        clip(text);
    }
}

/// Inclusive range and integer requirement per unit, as the server checks.
fn bounds(unit: &str) -> (f64, f64, bool) {
    match unit {
        "%" => (0.0, 100.0, false),
        "C" => (-40.0, 150.0, false),
        "bytes" | "count" => (0.0, MAX_INT, true),
        "B/s" => (0.0, 1e12, false),
        "rpm" => (0.0, 30_000.0, false),
        _ => (0.0, f64::MAX, false),
    }
}

fn conform_metric(metric: &mut Metric, sample_at: i64) {
    metric.observed_at_ms = metric.observed_at_ms.min(sample_at);
    clip_opt(&mut metric.detail);
    if metric.availability != Availability::Available {
        metric.value = None;
        return;
    }
    let (low, high, whole) = bounds(&metric.unit);
    let problem = match metric.value {
        None => Some("value missing".to_string()),
        Some(v) if !v.is_finite() => Some("value is not finite".to_string()),
        Some(v) if v < low || v > high => Some(format!("value {v} outside the contract range")),
        Some(v) if whole && v.fract() != 0.0 => Some(format!("value {v} is not an integer")),
        Some(_) => None,
    };
    if let Some(problem) = problem {
        metric.availability = Availability::Error;
        metric.value = None;
        metric.detail = Some(problem);
        clip_opt(&mut metric.detail);
    }
}

/// Unique names: a repeated sensor name gets ` #2`, ` #3`, ... The base is cut
/// to leave room for the suffix, so a name at the 256-byte limit still gets a
/// distinct candidate and the loop ends (at most one try per name already seen).
fn unique_names(items: &mut [NamedMetric]) {
    let mut seen = BTreeSet::new();
    for item in items.iter_mut() {
        clip(&mut item.name);
        let mut n = 2;
        while !seen.insert(item.name.clone()) {
            let suffix = format!(" #{n}");
            let mut candidate = item.name.clone();
            clip_to(&mut candidate, MAX_TEXT - suffix.len());
            candidate.push_str(&suffix);
            if !seen.contains(&candidate) {
                item.name = candidate;
            }
            n += 1;
        }
    }
}

/// Every `Metric` in a sample with its contract path.
pub fn metrics_mut(sample: &mut DeviceSampleV1) -> Vec<(String, &mut Metric)> {
    let mut out: Vec<(String, &mut Metric)> =
        vec![("identity.uptime".into(), &mut sample.identity.uptime)];
    let cpu = &mut sample.cpu;
    out.push(("cpu.utilization".into(), &mut cpu.utilization));
    out.push(("cpu.iowait".into(), &mut cpu.iowait));
    out.push(("cpu.load1".into(), &mut cpu.load1));
    out.push(("cpu.load5".into(), &mut cpu.load5));
    out.push(("cpu.load15".into(), &mut cpu.load15));
    out.push(("cpu.temperature".into(), &mut cpu.temperature));
    let ram = &mut sample.memory;
    out.push(("memory.total".into(), &mut ram.total));
    out.push(("memory.available".into(), &mut ram.available));
    out.push(("memory.used".into(), &mut ram.used));
    out.push(("memory.swap_total".into(), &mut ram.swap_total));
    out.push(("memory.swap_free".into(), &mut ram.swap_free));
    for fs in &mut sample.filesystems {
        let at = format!("filesystems[{}]", fs.mountpoint);
        out.push((format!("{at}.size"), &mut fs.size));
        out.push((format!("{at}.used"), &mut fs.used));
        out.push((format!("{at}.used_percent"), &mut fs.used_percent));
        out.push((
            format!("{at}.inodes_used_percent"),
            &mut fs.inodes_used_percent,
        ));
    }
    for drive in &mut sample.drives {
        let at = format!("drives[{}]", drive.kernel);
        out.push((format!("{at}.size"), &mut drive.size));
        out.push((format!("{at}.available_spare"), &mut drive.available_spare));
        out.push((format!("{at}.media_errors"), &mut drive.media_errors));
        out.push((format!("{at}.temperature"), &mut drive.temperature));
    }
    out.push(("disk_io.read".into(), &mut sample.disk_io.read));
    out.push(("disk_io.write".into(), &mut sample.disk_io.write));
    out.push(("network.rx".into(), &mut sample.network.rx));
    out.push(("network.tx".into(), &mut sample.network.tx));
    for item in &mut sample.cooling.temperatures {
        out.push((
            format!("cooling.temperatures[{}]", item.name),
            &mut item.metric,
        ));
    }
    for item in &mut sample.cooling.fans {
        out.push((format!("cooling.fans[{}]", item.name), &mut item.metric));
    }
    out
}

/// Keep a sample inside the v1 contract without discarding good readings: a
/// value the server would reject becomes `error` on that metric only.
pub fn conform(sample: &mut DeviceSampleV1) {
    let at = sample.observed_at_ms;
    clip_opt(&mut sample.identity.hostname);
    clip_opt(&mut sample.identity.boot_id);
    let mut ids = BTreeSet::new();
    sample.filesystems.retain_mut(|fs| {
        for text in [
            &mut fs.id,
            &mut fs.source,
            &mut fs.mountpoint,
            &mut fs.fstype,
        ] {
            clip(text);
        }
        ids.insert(fs.id.clone())
    });
    sample.filesystems.truncate(32);
    let mut ids = BTreeSet::new();
    sample.drives.retain_mut(|drive: &mut Drive| {
        clip(&mut drive.id);
        clip(&mut drive.kernel);
        clip_opt(&mut drive.model);
        ids.insert(drive.id.clone())
    });
    sample.drives.truncate(16);
    for drive in &mut sample.drives {
        drive.smart.observed_at_ms = drive.smart.observed_at_ms.min(at);
        clip_opt(&mut drive.smart.detail);
        if drive.smart.availability != Availability::Available {
            drive.smart.passed = None;
        }
        drive.spare_threshold_percent = drive
            .spare_threshold_percent
            .filter(|v| (0.0..=100.0).contains(v));
        // Not in schema version 1.
        drive.unsafe_shutdowns = None;
    }
    sample.cooling.temperatures.truncate(64);
    sample.cooling.fans.truncate(16);
    unique_names(&mut sample.cooling.temperatures);
    unique_names(&mut sample.cooling.fans);
    for (_, metric) in metrics_mut(sample) {
        conform_metric(metric, at);
    }
    if let Some(power) = &mut sample.power {
        power.observed_at_ms = power.observed_at_ms.min(at);
        clip_opt(&mut power.detail);
        if let Some(status) = &mut power.battery_status {
            clip_to(status, 64);
        }
        power.battery_percent = power
            .battery_percent
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        power.battery_power_w = power
            .battery_power_w
            .filter(|v| v.is_finite() && (0.0..=1000.0).contains(v));
        if power.availability != Availability::Available {
            power.adapter_online = None;
            power.battery_status = None;
            power.battery_percent = None;
            power.battery_power_w = None;
        }
    }
    let m = &mut sample.maintenance;
    // The server accepts integers 0 to 2^53-1 only; anything else fails that
    // source, not the whole sample.
    let in_range = |values: &[Option<i64>]| {
        values
            .iter()
            .flatten()
            .all(|v| (0..=MAX_INT as i64).contains(v))
    };
    if m.backup.availability == Availability::Available
        && !in_range(&[m.backup.last_success_ms, m.backup.last_attempt_ms])
    {
        m.backup.availability = Availability::Error;
    }
    let r = &m.reboot;
    if r.availability == Availability::Available
        && !in_range(&[
            r.pending_since_ms,
            r.days_pending,
            r.consecutive_skips,
            r.last_check_ms,
        ])
    {
        m.reboot.availability = Availability::Error;
        m.reboot.detail = Some("integer outside 0 to 2^53-1".into());
    }
    m.backup.observed_at_ms = m.backup.observed_at_ms.min(at);
    clip_opt(&mut m.backup.error);
    if m.backup.availability != Availability::Available {
        m.backup.last_success_ms = None;
        m.backup.last_attempt_ms = None;
        m.backup.error = None;
    }
    m.clock.observed_at_ms = m.clock.observed_at_ms.min(at);
    if m.clock.availability != Availability::Available {
        m.clock.synchronized = None;
    }
    clip_opt(&mut m.reboot.detail);
    clip_opt(&mut m.reboot.last_decision);
    if m.reboot.availability != Availability::Available {
        let r = &mut m.reboot;
        r.reboot_required = None;
        r.pending_since_ms = None;
        r.days_pending = None;
        r.consecutive_skips = None;
        r.alert_due = None;
        r.last_check_ms = None;
        r.last_decision = None;
    }
    clip_opt(&mut sample.collector.detail);
    if let Some(platform) = &mut sample.platform {
        platform::conform(platform, at);
    }
    if let Some(block) = &mut sample.macos {
        factory_api::macos::conform(block, at);
    }
}

/// What this host exposes: one row per source, `(path, availability, detail)`.
pub fn capabilities(sample: &mut DeviceSampleV1) -> Vec<(String, Availability, Option<String>)> {
    let mut rows = vec![
        (
            "collector.filesystems".to_string(),
            sample.collector.filesystems,
            None,
        ),
        ("collector.drives".into(), sample.collector.drives, None),
        ("collector.smart".into(), sample.collector.smart, None),
        (
            "cooling.temperatures".into(),
            sample.cooling.temperatures_availability,
            None,
        ),
        (
            "cooling.fans".into(),
            sample.cooling.fans_availability,
            None,
        ),
        (
            "maintenance.backup".into(),
            sample.maintenance.backup.availability,
            None,
        ),
        (
            "maintenance.clock".into(),
            sample.maintenance.clock.availability,
            None,
        ),
        (
            "maintenance.reboot".into(),
            sample.maintenance.reboot.availability,
            sample.maintenance.reboot.detail.clone(),
        ),
    ];
    if let Some(power) = &sample.power {
        rows.push(("power".into(), power.availability, None));
    }
    if let Some(p) = &sample.platform {
        for (path, availability, detail) in [
            (
                "platform.battery",
                p.battery.availability,
                &p.battery.detail,
            ),
            (
                "platform.charge_limit",
                p.charge_limit.availability,
                &p.charge_limit.detail,
            ),
            (
                "platform.cpu_package",
                p.cpu_package.availability,
                &p.cpu_package.detail,
            ),
            (
                "platform.gpu_temperature",
                p.gpu_temperature.availability,
                &p.gpu_temperature.detail,
            ),
            (
                "platform.throttling",
                p.throttling.availability,
                &p.throttling.detail,
            ),
            (
                "platform.memory_pressure",
                p.memory_pressure.availability,
                &p.memory_pressure.detail,
            ),
            ("platform.t2", p.t2.availability, &p.t2.detail),
            (
                "platform.oom_kills",
                p.oom_kills.availability,
                &p.oom_kills.detail,
            ),
            ("platform.units", p.units.availability, &p.units.detail),
            ("platform.kiosk", p.kiosk.availability, &p.kiosk.detail),
        ] {
            rows.push((path.into(), availability, detail.clone()));
        }
        for fan in &p.chassis_fans {
            rows.push((
                format!("platform.chassis_fans[{}]", fan.name),
                fan.metric.availability,
                fan.metric.detail.clone(),
            ));
        }
        for c in &p.t2.components {
            let availability = if c.present {
                Availability::Available
            } else {
                Availability::Unsupported
            };
            rows.push((
                format!("platform.t2.{}", c.name),
                availability,
                c.detail.clone(),
            ));
        }
        for ssd in &p.ssd {
            rows.push((
                format!("platform.ssd[{}]", ssd.kernel),
                ssd.availability,
                ssd.detail.clone(),
            ));
        }
    }
    if let Some(m) = &sample.macos {
        for (path, availability, detail) in [
            (
                "macos.data_volume",
                m.data_volume.availability,
                &m.data_volume.detail,
            ),
            (
                "macos.memory_pressure",
                m.memory_pressure.availability,
                &m.memory_pressure.detail,
            ),
            ("macos.thermal", m.thermal.availability, &m.thermal.detail),
            ("macos.fans", m.fans.availability, &m.fans.detail),
            ("macos.launchd", m.launchd.availability, &m.launchd.detail),
            ("macos.crashes", m.crashes.availability, &m.crashes.detail),
            ("macos.updates", m.updates.availability, &m.updates.detail),
            (
                "macos.time_machine",
                m.time_machine.availability,
                &m.time_machine.detail,
            ),
            ("macos.runner", m.runner.availability, &m.runner.detail),
            (
                "macos.derived_data",
                m.derived_data.availability,
                &m.derived_data.detail,
            ),
            (
                "macos.simulators",
                m.simulators.availability,
                &m.simulators.detail,
            ),
        ] {
            rows.push((path.into(), availability, detail.clone()));
        }
        for ssd in &m.ssd {
            rows.push((
                format!("macos.ssd[{}]", ssd.device),
                ssd.availability,
                ssd.detail.clone(),
            ));
        }
    }
    for drive in &sample.drives {
        rows.push((
            format!("drives[{}].smart", drive.kernel),
            drive.smart.availability,
            drive.smart.detail.clone(),
        ));
    }
    for (path, metric) in metrics_mut(sample) {
        rows.push((path, metric.availability, metric.detail.clone()));
    }
    rows
}

/// What to do with the sample after one attempt.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// 2xx, `stored` or `ignored`: drop from the buffer.
    Accepted {
        result: String,
        reason: Option<String>,
    },
    /// Not retryable (400, 405, 413, 415, other 4xx and 3xx): log and drop.
    Rejected {
        status: u16,
        code: String,
        field: Option<String>,
    },
    /// Network failure, timeout, 429 or 5xx: retry with backoff.
    Retry {
        why: String,
        after: Option<Duration>,
    },
    /// 401, 403 or 404: keep sampling, retry slowly; the operator fixes it.
    Hold { status: u16, code: String },
}

fn error_body(body: &[u8]) -> (String, Option<String>) {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let code = value["error"]["code"].as_str().unwrap_or("unknown");
    let field = value["error"]["field"].as_str();
    let short = |text: &str| text.chars().take(64).collect::<String>();
    (short(code), field.map(short))
}

pub fn classify(status: u16, retry_after: Option<&str>, body: &[u8]) -> Verdict {
    let after = retry_after
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    match status {
        200..=299 => {
            let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
            Verdict::Accepted {
                result: value["result"].as_str().unwrap_or("accepted").into(),
                reason: value["reason"].as_str().map(str::to_owned),
            }
        }
        401 | 403 | 404 => Verdict::Hold {
            status,
            code: error_body(body).0,
        },
        408 | 429 | 500..=599 => Verdict::Retry {
            why: format!("HTTP {status}"),
            after,
        },
        _ => {
            let (code, field) = error_body(body);
            Verdict::Rejected {
                status,
                code,
                field,
            }
        }
    }
}

/// Full-jitter exponential backoff between `min` and a ceiling that doubles
/// per consecutive failure up to `max`. `Retry-After` is a floor, capped at `max`.
pub struct Backoff {
    failures: u32,
    state: u64,
}

impl Backoff {
    pub fn new(seed: u64) -> Self {
        Self {
            failures: 0,
            state: seed | 1,
        }
    }

    fn unit(&mut self) -> f64 {
        // xorshift64*: jitter only, not security.
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        (self.state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn next(&mut self, timing: &Timing, after: Option<Duration>) -> Duration {
        let ceiling = timing
            .backoff_min
            .saturating_mul(1u32 << self.failures.min(16))
            .min(timing.backoff_max);
        self.failures = self.failures.saturating_add(1);
        let span = ceiling.saturating_sub(timing.backoff_min);
        let delay = timing.backoff_min + span.mul_f64(self.unit());
        match after {
            Some(after) => delay.max(after.min(timing.backoff_max)),
            None => delay,
        }
    }

    pub fn reset(&mut self) {
        self.failures = 0;
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }
}

/// What a batch attempt means for the backlog.
#[derive(Debug, Clone, PartialEq)]
pub enum BatchVerdict {
    /// 200: one `(index, result, reason or error code)` per sample the server answered.
    Answered(Vec<(usize, String, Option<String>)>),
    /// 404 or 405: this factory-api has no batch endpoint yet. Keep the backlog.
    Unavailable {
        status: u16,
    },
    /// The envelope was refused (400, 413, other 4xx): split the batch.
    Rejected {
        status: u16,
        code: String,
        field: Option<String>,
    },
    Retry {
        why: String,
        after: Option<Duration>,
    },
    Hold {
        status: u16,
        code: String,
    },
}

pub fn classify_batch(status: u16, retry_after: Option<&str>, body: &[u8]) -> BatchVerdict {
    match classify(status, retry_after, body) {
        Verdict::Accepted { .. } => {
            let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
            let results = value["results"].as_array().cloned().unwrap_or_default();
            BatchVerdict::Answered(
                results
                    .iter()
                    .filter_map(|r| {
                        let reason = r["reason"].as_str().or(r["error"]["code"].as_str());
                        Some((
                            usize::try_from(r["index"].as_u64()?).ok()?,
                            r["result"].as_str()?.to_string(),
                            reason.map(str::to_owned),
                        ))
                    })
                    .collect(),
            )
        }
        Verdict::Hold { status: 404, .. } | Verdict::Rejected { status: 405, .. } => {
            BatchVerdict::Unavailable { status }
        }
        Verdict::Hold { status, code } => BatchVerdict::Hold { status, code },
        Verdict::Retry { why, after } => BatchVerdict::Retry { why, after },
        Verdict::Rejected {
            status,
            code,
            field,
        } => BatchVerdict::Rejected {
            status,
            code,
            field,
        },
    }
}

/// A finished request: status, Retry-After and at most 64 KiB of body. Err is the
/// failure kind.
type Reply = Result<(u16, Option<String>, Vec<u8>), String>;

pub struct Uploader {
    pub client: reqwest::Client,
    pub url: reqwest::Url,
    pub batch_url: reqwest::Url,
    pub token: Token,
    pub timing: Timing,
}

impl Uploader {
    /// `{api}/v1/devices/factory-console/samples` and `.../samples/batch`. Plain http
    /// only to loopback, so the token never crosses a network unencrypted.
    pub fn new(api: &str, token: Token, timing: Timing) -> anyhow::Result<Self> {
        let base = reqwest::Url::parse(api)?;
        let loopback = matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        anyhow::ensure!(
            base.scheme() == "https" || (base.scheme() == "http" && loopback),
            "--api must be https (http only for loopback)"
        );
        anyhow::ensure!(
            base.username().is_empty() && base.password().is_none() && base.query().is_none(),
            "--api must not carry credentials or a query"
        );
        let url = base.join(&format!("v1/devices/{DEVICE_ID}/samples"))?;
        let batch_url = base.join(&format!("v1/devices/{DEVICE_ID}/samples/batch"))?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!("{AGENT_NAME}/{AGENT_VERSION}"))
            .build()?;
        Ok(Self {
            client,
            url,
            batch_url,
            token,
            timing,
        })
    }

    /// One live sample.
    pub async fn send(&self, body: Vec<u8>) -> Verdict {
        match self.post(&self.url, body).await {
            Ok((status, retry_after, body)) => classify(status, retry_after.as_deref(), &body),
            Err(why) => Verdict::Retry { why, after: None },
        }
    }

    /// One backlog batch, `{"samples": [...]}`.
    pub async fn send_batch(&self, body: Vec<u8>) -> BatchVerdict {
        match self.post(&self.batch_url, body).await {
            Ok((status, retry_after, body)) => {
                classify_batch(status, retry_after.as_deref(), &body)
            }
            Err(why) => BatchVerdict::Retry { why, after: None },
        }
    }

    /// One attempt, bounded by the per-attempt timeout. Errors are reduced to a
    /// kind so no URL, header or body reaches the log.
    async fn post(&self, url: &reqwest::Url, body: Vec<u8>) -> Reply {
        let request = self
            .client
            .post(url.clone())
            .bearer_auth(&self.token.0)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .timeout(self.timing.attempt_timeout);
        let mut response = request.send().await.map_err(|error| kind(&error))?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        // Read at most 64 KiB. A truncated or timed-out body still has a status,
        // and the status alone decides drop, hold or retry.
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    body.extend_from_slice(&chunk[..chunk.len().min(65_536 - body.len())]);
                    if body.len() >= 65_536 {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    debug!(status, why = kind(&error), "response body incomplete");
                    break;
                }
            }
        }
        Ok((status, retry_after, body))
    }
}

fn kind(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect failed"
    } else if error.is_body() || error.is_decode() {
        "response body failed"
    } else {
        "request failed"
    }
    .into()
}

/// Validate with the server's own v1 parser before queueing. A failure here is
/// an agent bug; the sample is dropped like a 400 instead of being sent.
pub fn locally_valid(sample: &DeviceSampleV1) -> Result<(), (String, Option<String>)> {
    let body = serde_json::to_vec(sample).map_err(|e| (e.to_string(), None))?;
    devices_ingest::parse(&body, &sample.device_id, sample.observed_at_ms)
        .map(|_| ())
        .map_err(|r| (r.code.to_string(), r.field))
}

/// A local self-check (docs/devices-ingest.md, "Local self-checks"). It runs only
/// while the agent is offline, may act only on this host and reports what it did
/// to the journal. It has no way to notify anyone.
pub trait LocalCheck: Send {
    fn name(&self) -> &'static str;
    /// What it did, if anything; logged locally.
    fn run(&mut self, local: &Local<'_>) -> anyhow::Result<Option<String>>;
}

/// What a self-check sees: the clock, the last time factory-api answered, and the
/// queue, which holds the last 24 h of samples whether or not they were sent.
pub struct Local<'a> {
    pub now_ms: i64,
    pub last_upload_ms: i64,
    pub queue: &'a Queue,
}

/// Records the backlog in the journal while offline. It changes nothing.
pub struct Backlog;

impl LocalCheck for Backlog {
    fn name(&self) -> &'static str {
        "backlog"
    }

    fn run(&mut self, local: &Local<'_>) -> anyhow::Result<Option<String>> {
        let (count, oldest) = local.queue.status()?;
        Ok(oldest.map(|oldest| {
            format!(
                "{count} samples queued; oldest {} min old",
                (local.now_ms - oldest).max(0) / 60_000
            )
        }))
    }
}

/// The checks the agent runs everywhere. macOS adds `macos::CacheCleanup`; Linux has
/// no destructive cleanup.
pub fn local_checks() -> Vec<Box<dyn LocalCheck>> {
    vec![Box::new(Backlog)]
}

/// The newest queued sample is sent live while it is at most this old (the
/// server's fresh window); anything older goes through the batch endpoint.
pub const LIVE_MS: i64 = devices_ingest::REMOTE_STALE_MS;
/// Batch limits, under the server's 100 samples and 2 MiB.
pub const BATCH_SAMPLES: usize = devices_ingest::MAX_BATCH;
const BATCH_BYTES: usize = 1024 * 1024;

/// What a run left behind, for the exit log and tests.
#[derive(Debug, Default)]
pub struct Summary {
    pub sampled: u64,
    /// Live samples factory-api answered with stored or ignored.
    pub accepted: u64,
    /// Backlog samples factory-api answered through the batch endpoint.
    pub backfilled: u64,
    pub rejected: u64,
    /// Samples that could not be written to the queue.
    pub store_failed: u64,
    /// Unsynced samples the size cap removed.
    pub evicted: u64,
    /// Unsynced samples left on disk for the next start.
    pub pending: u64,
    /// The collector panicked; the process should exit non-zero so systemd restarts it.
    pub collector_failed: bool,
}

async fn pause(duration: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = shutdown.cancelled() => false,
        _ = tokio::time::sleep(duration) => true,
    }
}

type Shared = Arc<Mutex<Queue>>;

/// Samples lost since the agent started, for the queue report.
#[derive(Default)]
struct Losses {
    /// Unsent samples the size cap evicted.
    evicted: AtomicU64,
    /// Unsent samples deleted after 7 days.
    expired: AtomicU64,
    /// Failed the local check or could not be stored; the upload loop adds the ones
    /// factory-api rejected (`Summary::rejected`).
    discarded: AtomicU64,
}

impl Losses {
    fn discard(&self) {
        self.discarded.fetch_add(1, Ordering::Relaxed);
    }
}

/// The `queue` block for the live upload of row `sending`, measured now. None if
/// the queue cannot be read; the sample still goes, without a report.
async fn queue_report(
    queue: &Shared,
    losses: &Losses,
    rejected: u64,
    sending: i64,
    since_ms: i64,
    now: i64,
) -> Option<SampleQueue> {
    let report = match db(queue, move |q| q.report(sending)).await {
        Ok(report) => report,
        Err(error) => {
            debug!(error = %error, "cannot measure the queue; sending without a report");
            return None;
        }
    };
    // The contract's integer range; a cap set above it reports as the maximum.
    let count = |n: u64| n.min(MAX_INT as u64) as i64;
    Some(SampleQueue {
        observed_at_ms: now,
        backlog_samples: count(report.backlog),
        oldest_backlog_age_ms: report.oldest_observed_ms.map(|at| (now - at).max(0)),
        stored_samples: count(report.stored),
        used_bytes: count(report.used_bytes),
        max_bytes: count(report.max_bytes),
        evicted_samples: count(losses.evicted.load(Ordering::Relaxed)),
        expired_samples: count(losses.expired.load(Ordering::Relaxed)),
        discarded_samples: count(losses.discarded.load(Ordering::Relaxed) + rejected),
        since_ms,
    })
}

/// Queue work runs on a blocking thread, never on a runtime worker.
async fn db<T: Send + 'static>(
    queue: &Shared,
    work: impl FnOnce(&mut Queue) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let queue = queue.clone();
    tokio::task::spawn_blocking(move || work(&mut queue.lock().expect("queue lock"))).await?
}

/// Sample every `timing.fast` into the queue; send the newest sample live, then the
/// backlog oldest first in batches; run retention and offline self-checks every
/// `timing.maintenance`; until `shutdown`.
pub async fn run(
    mut collector: Collector,
    uploader: Uploader,
    queue: Queue,
    checks: Vec<Box<dyn LocalCheck>>,
    shutdown: CancellationToken,
) -> Summary {
    let queue: Shared = Arc::new(Mutex::new(queue));
    let ready = Arc::new(Notify::new());
    let since_ms = now_ms();
    let last_upload = Arc::new(AtomicI64::new(since_ms));
    let losses = Arc::new(Losses::default());
    // The row of this process's latest sample; 0 until the first one is queued.
    let latest = Arc::new(AtomicI64::new(0));
    let mut seed = 0u64;
    for b in collector.session_id().bytes() {
        seed = seed.rotate_left(5) ^ u64::from(b);
    }
    info!(
        session_id = collector.session_id(),
        version = AGENT_VERSION,
        "agent started"
    );
    let sampling = {
        let (queue, ready, shutdown) = (queue.clone(), ready.clone(), shutdown.clone());
        let (latest, losses) = (latest.clone(), losses.clone());
        let fast = uploader.timing.fast;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(fast);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let (mut sampled, mut rejected, mut store_failed, mut failed) =
                (0u64, 0u64, 0u64, false);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let now = now_ms();
                let Ok((mut sample, back)) = tokio::task::spawn_blocking(move || {
                    let sample = collector.sample(now);
                    (sample, collector)
                })
                .await
                else {
                    warn!("collector panicked; stopping");
                    failed = true;
                    shutdown.cancel();
                    break;
                };
                collector = back;
                sampled += 1;
                if sample.seq == 2 {
                    // Second sample: rates exist, so this is the host's real capability set.
                    let rows: Vec<String> = capabilities(&mut sample)
                        .into_iter()
                        .map(|(path, availability, _)| format!("{path}={availability:?}"))
                        .collect();
                    info!(capabilities = rows.join(" "), "discovered sources");
                }
                if let Err((code, field)) = locally_valid(&sample) {
                    rejected += 1;
                    losses.discard();
                    warn!(
                        seq = sample.seq,
                        code, field, "sample failed local contract check; dropped"
                    );
                    continue;
                }
                let seq = sample.seq;
                match db(&queue, move |q| q.push(&sample)).await {
                    Ok(id) => latest.store(id, Ordering::Release),
                    Err(error) => {
                        store_failed += 1;
                        losses.discard();
                        if store_failed == 1 || store_failed % 60 == 0 {
                            warn!(seq, failures = store_failed, error = %error, "cannot write sample to the queue; dropped");
                        }
                        continue;
                    }
                }
                ready.notify_one();
            }
            (sampled, rejected, store_failed, failed)
        })
    };
    let maintenance = {
        let (queue, last_upload, shutdown) = (queue.clone(), last_upload.clone(), shutdown.clone());
        let losses = losses.clone();
        let every = uploader.timing.maintenance;
        let offline = uploader.timing.offline.as_millis() as i64;
        let mut checks = checks;
        tokio::spawn(async move {
            let mut evicted = 0u64;
            let mut ticker = tokio::time::interval(every);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let now = now_ms();
                match db(&queue, move |q| q.retain(now)).await {
                    Ok(done) => {
                        evicted += done.evicted;
                        losses
                            .evicted
                            .fetch_add(done.evicted_unsynced, Ordering::Relaxed);
                        losses
                            .expired
                            .fetch_add(done.expired_unsynced, Ordering::Relaxed);
                        if done.evicted > 0 {
                            warn!(
                                evicted = done.evicted,
                                used_bytes = done.used_bytes,
                                "queue over its size cap; dropped the oldest unsent samples"
                            );
                        }
                        debug!(
                            expired = done.expired,
                            used_bytes = done.used_bytes,
                            file_bytes = done.file_bytes,
                            "queue retention"
                        );
                    }
                    Err(error) => warn!(error = %error, "queue retention failed"),
                }
                let last = last_upload.load(Ordering::Acquire);
                if now - last <= offline {
                    continue;
                }
                let queue = queue.clone();
                let Ok(back) = tokio::task::spawn_blocking(move || {
                    let queue = queue.lock().expect("queue lock");
                    let local = Local {
                        now_ms: now,
                        last_upload_ms: last,
                        queue: &queue,
                    };
                    for check in &mut checks {
                        match check.run(&local) {
                            Ok(Some(action)) => info!(check = check.name(), action, "local self-check (offline)"),
                            Ok(None) => {}
                            Err(error) => warn!(check = check.name(), error = %error, "local self-check failed"),
                        }
                    }
                    checks
                })
                .await
                else {
                    warn!("local self-check panicked; self-checks stopped");
                    break;
                };
                checks = back;
            }
            evicted
        })
    };
    let mut summary = Summary::default();
    let mut backoff = Backoff::new(seed);
    let mut auth_logged: Option<Instant> = None;
    let mut batch_limit = BATCH_SAMPLES;
    let mut batch_blocked: Option<Instant> = None;
    let mut batch_logged: Option<Instant> = None;
    // Backlog samples answered since the backlog was last empty.
    let mut drained = 0u64;
    while !shutdown.is_cancelled() {
        // Live is only this process's latest sample. An older unsent sample, even a
        // recent one or the previous run's newest, is backlog: sent live after a newer
        // one, factory-api would refuse it as out of order.
        let current = latest.load(Ordering::Acquire);
        if current == 0 {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ready.notified() => {}
            }
            continue;
        }
        let newest = match db(&queue, move |q| q.unsynced(current)).await {
            Ok(newest) => newest,
            Err(error) => {
                warn!(error = %error, "cannot read the queue");
                if !pause(uploader.timing.backoff_max, &shutdown).await {
                    break;
                }
                continue;
            }
        };
        let now = now_ms();
        if let Some(live) = newest.filter(|s| now - s.observed_at_ms <= LIVE_MS) {
            let Some(mut body) = live.body_at(now) else {
                damaged(&queue, &mut summary, &live).await;
                continue;
            };
            // Fresh on every attempt, so the backlog shown never lags a reconnect.
            let report =
                queue_report(&queue, &losses, summary.rejected, live.id, since_ms, now).await;
            if let (Some(report), Some(object)) = (report, body.as_object_mut()) {
                object.insert(
                    "queue".into(),
                    serde_json::to_value(report).expect("JSON serializes"),
                );
            }
            let body = serde_json::to_vec(&body).expect("JSON serializes");
            let verdict = tokio::select! {
                _ = shutdown.cancelled() => break,
                verdict = uploader.send(body) => verdict,
            };
            let seq = live.seq;
            let done = match verdict {
                Verdict::Accepted { result, reason } => {
                    summary.accepted += 1;
                    match reason {
                        Some(reason) => info!(seq, result, reason, "sample accepted"),
                        None => debug!(seq, result, "sample accepted"),
                    }
                    true
                }
                Verdict::Rejected {
                    status,
                    code,
                    field,
                } => {
                    summary.rejected += 1;
                    warn!(seq, status, code, field, "sample rejected; dropped");
                    true
                }
                Verdict::Retry { why, after } => {
                    if !retry(&mut backoff, &uploader, &queue, seq, why, after, &shutdown).await {
                        break;
                    }
                    false
                }
                Verdict::Hold { status, code } => {
                    if !hold(&mut auth_logged, &uploader, status, code, &shutdown).await {
                        break;
                    }
                    false
                }
            };
            if done {
                answered(&mut backoff, &mut auth_logged, &last_upload, seq);
                if let Err(error) = db(&queue, move |q| q.synced(&[live.id], now_ms())).await {
                    warn!(seq, error = %error, "cannot mark the sample sent");
                }
            }
            continue;
        }
        // No current sample to send: drain the backlog, unless this factory-api has
        // no batch endpoint yet.
        if let Some(until) = batch_blocked.filter(|until| *until > Instant::now()) {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ready.notified() => {}
                _ = tokio::time::sleep_until(until.into()) => {}
            }
            continue;
        }
        let backlog = match db(&queue, move |q| q.backlog(batch_limit)).await {
            Ok(backlog) => backlog,
            Err(error) => {
                warn!(error = %error, "cannot read the queue");
                if !pause(uploader.timing.backoff_max, &shutdown).await {
                    break;
                }
                continue;
            }
        };
        if backlog.is_empty() {
            if drained > 0 {
                info!(samples = drained, "backlog sent");
                drained = 0;
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ready.notified() => {}
            }
            continue;
        }
        let sent_at = now_ms();
        let (mut items, mut bytes) = (Vec::new(), 0);
        for queued in &backlog {
            let Some(item) = queued.body_at(sent_at) else {
                break;
            };
            bytes += item.to_string().len() + 1;
            if !items.is_empty() && bytes > BATCH_BYTES {
                break;
            }
            items.push(item);
        }
        if items.is_empty() {
            damaged(&queue, &mut summary, &backlog[0]).await;
            continue;
        }
        let batch = &backlog[..items.len()];
        let (first, last) = (batch[0].seq, batch[batch.len() - 1].seq);
        let body =
            serde_json::to_vec(&serde_json::json!({ "samples": items })).expect("batch serializes");
        let verdict = tokio::select! {
            _ = shutdown.cancelled() => break,
            verdict = uploader.send_batch(body) => verdict,
        };
        match verdict {
            BatchVerdict::Answered(results) => {
                let mut ids = Vec::new();
                for (index, result, reason) in results {
                    let Some(queued) = batch.get(index) else {
                        continue;
                    };
                    ids.push(queued.id);
                    if result == "rejected" {
                        summary.rejected += 1;
                        warn!(
                            seq = queued.seq,
                            code = reason,
                            "backlog sample rejected; dropped"
                        );
                    } else {
                        summary.backfilled += 1;
                    }
                }
                if ids.is_empty() {
                    // A 200 without usable results: try again later, never in a tight loop.
                    let why = "batch answer without results".to_string();
                    if !retry(&mut backoff, &uploader, &queue, first, why, None, &shutdown).await {
                        break;
                    }
                    continue;
                }
                if drained == 0 {
                    info!(first, "sending backlog");
                }
                drained += ids.len() as u64;
                debug!(first, last, answered = ids.len(), "backlog batch sent");
                answered(&mut backoff, &mut auth_logged, &last_upload, last);
                if let Err(error) = db(&queue, move |q| q.synced(&ids, now_ms())).await {
                    warn!(error = %error, "cannot mark the batch sent");
                }
                batch_blocked = None;
                if !pause(uploader.timing.backfill_pause, &shutdown).await {
                    break;
                }
            }
            BatchVerdict::Unavailable { status } => {
                if batch_logged.is_none_or(|at| at.elapsed() >= uploader.timing.auth_log) {
                    warn!(
                        status,
                        "factory-api has no batch endpoint; keeping the backlog and retrying every 5 minutes"
                    );
                    batch_logged = Some(Instant::now());
                }
                batch_blocked = Some(Instant::now() + uploader.timing.auth_retry);
            }
            BatchVerdict::Rejected {
                status,
                code,
                field,
            } => {
                // An envelope fault: halve the batch until the one bad sample is alone, then drop it.
                if batch.len() == 1 {
                    batch_limit = BATCH_SAMPLES;
                    summary.rejected += 1;
                    warn!(
                        seq = first,
                        status, code, field, "backlog sample rejected; dropped"
                    );
                    let id = batch[0].id;
                    if let Err(error) = db(&queue, move |q| q.synced(&[id], now_ms())).await {
                        warn!(error = %error, "cannot mark the sample sent");
                    }
                } else {
                    batch_limit = (batch.len() / 2).max(1);
                    warn!(
                        first,
                        last,
                        status,
                        code,
                        field,
                        next = batch_limit,
                        "backlog batch rejected; splitting"
                    );
                }
            }
            BatchVerdict::Retry { why, after } => {
                if !retry(
                    &mut backoff,
                    &uploader,
                    &queue,
                    first,
                    why,
                    after,
                    &shutdown,
                )
                .await
                {
                    break;
                }
            }
            BatchVerdict::Hold { status, code } => {
                if !hold(&mut auth_logged, &uploader, status, code, &shutdown).await {
                    break;
                }
            }
        }
    }
    shutdown.cancel();
    // A probe stuck in the kernel must not hold shutdown past systemd's stop timeout.
    if let Ok(Ok((sampled, rejected, store_failed, failed))) =
        tokio::time::timeout(Duration::from_secs(2), sampling).await
    {
        summary.sampled = sampled;
        summary.rejected += rejected;
        summary.store_failed = store_failed;
        summary.collector_failed = failed;
    }
    if let Ok(Ok(evicted)) = tokio::time::timeout(Duration::from_secs(2), maintenance).await {
        summary.evicted = evicted;
    }
    if let Ok(Ok((pending, _))) =
        tokio::time::timeout(Duration::from_secs(2), db(&queue, |q| q.status())).await
    {
        summary.pending = pending;
    }
    summary
}

/// Network failure, timeout, 429 or 5xx: back off, warning on the first failure.
async fn retry(
    backoff: &mut Backoff,
    uploader: &Uploader,
    queue: &Shared,
    seq: i64,
    why: String,
    after: Option<Duration>,
    shutdown: &CancellationToken,
) -> bool {
    let delay = backoff.next(&uploader.timing, after);
    let pending = db(queue, |q| q.status()).await.map_or(0, |s| s.0);
    let retry_in_ms = delay.as_millis() as u64;
    if backoff.failures() == 1 {
        warn!(seq, why, retry_in_ms, pending, "upload failed; retrying");
    } else {
        debug!(seq, why, retry_in_ms, pending, "upload failed; retrying");
    }
    pause(delay, shutdown).await
}

/// 401, 403 or 404: keep sampling to disk, retry slowly, warn once an hour.
async fn hold(
    logged: &mut Option<Instant>,
    uploader: &Uploader,
    status: u16,
    code: String,
    shutdown: &CancellationToken,
) -> bool {
    if logged.is_none_or(|at| at.elapsed() >= uploader.timing.auth_log) {
        warn!(
            status,
            code, "credential or endpoint refused; queueing and retrying every 5 minutes"
        );
        *logged = Some(Instant::now());
    }
    pause(uploader.timing.auth_retry, shutdown).await
}

/// factory-api answered: the link works again.
fn answered(
    backoff: &mut Backoff,
    auth_logged: &mut Option<Instant>,
    last_upload: &AtomicI64,
    seq: i64,
) {
    if backoff.failures() > 0 || auth_logged.is_some() {
        info!(seq, "upload recovered");
    }
    backoff.reset();
    *auth_logged = None;
    last_upload.store(now_ms(), Ordering::Release);
}

/// A queued row whose body is not a JSON object cannot be sent: count it, log it
/// and take it off the send path, so it never stops the queue.
async fn damaged(queue: &Shared, summary: &mut Summary, row: &queue::Queued) {
    summary.rejected += 1;
    warn!(seq = row.seq, "queued sample is damaged; dropped");
    let id = row.id;
    if let Err(error) = db(queue, move |q| q.synced(&[id], now_ms())).await {
        warn!(error = %error, "cannot mark the sample sent");
    }
}
