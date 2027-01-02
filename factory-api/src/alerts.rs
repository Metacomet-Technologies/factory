//! Slack alerts for signals factory-api already has (MET-150).
//!
//! Every 10 s the engine turns current signals into per-key verdicts, posts one
//! Slack message when a key opens and a threaded recovery when it clears. State
//! lives in a small JSON file (never SQLite) so restarts do not repost. A source
//! that cannot be read holds its open alerts until readable again. UPS alone
//! alerts on communication loss after 60 s. Never log the Slack token.
use crate::alert_messages::{self as messages, Message, Status};
use crate::network::Layer;
use crate::network_diagnosis::LinkState;
use crate::network_history::{
    NetworkAlertInput, NetworkEvent, NetworkSpeedOutcome, NetworkSpeedTest,
};
use crate::types::{ActiveAlert, AlertSeverity, Alerts, ClearedAlert, Fleet};
use crate::{AppState, fleet, now_ms};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

pub const DEFAULT_CHANNEL: &str = "C0C9N9HCRG8";
pub const DEFAULT_SLACK_URL: &str = "https://slack.com/api";
pub const DEFAULT_BACKUP_STATUS: &str = "/var/lib/factory-backup-status/status.json";
/// Written by deploy/autodeploy.sh on factory-gpu.
pub const DEFAULT_DEPLOY_STATUS: &str = "/var/lib/factory-autodeploy/status.json";
pub const DASHBOARD_URL: &str = messages::DASHBOARD_URL;
/// systemd credential name; the unit loads it with `LoadCredential=`.
pub const TOKEN_CREDENTIAL: &str = "slack-bot-token";
pub const INTERVAL: Duration = Duration::from_secs(30);
pub const DEFAULT_THROUGHPUT_LOW_MBPS: u32 = 250;

const RECENT: usize = 20;
const NODE_OFFLINE_MS: i64 = 5 * 60_000;
/// "Failing > 2 consecutive checks": open on the third.
const SERVICE_FAILURES: u32 = 3;
const GPU_LIMIT_C: f64 = 85.0;
const GPU_HOT_MS: i64 = 2 * 60_000;
const GPU_SAMPLE_MAX_AGE_MS: i64 = 2 * 60_000;
/// nvidia-smi failing for 2 min and at least 4 samples; PCI presence only shapes the summary.
const GPU_UNAVAILABLE_MS: i64 = 2 * 60_000;
const GPU_UNAVAILABLE_SAMPLES: u32 = 4;
/// Hardware clock slowdown active in every sample for 5 min.
const GPU_SLOWDOWN_MS: i64 = 5 * 60_000;
/// Both clear only after 2 min of continuous recovery.
const GPU_RECOVERED_MS: i64 = 2 * 60_000;
/// An Xid alert clears after 30 min without a new Xid line.
const GPU_XID_QUIET_MS: i64 = 30 * 60_000;
/// kernel:oom and kernel:hardware clear after 30 min without a new matching line.
const KERNEL_QUIET_MS: i64 = 30 * 60_000;
/// systemd:failed opens once a unit has stayed failed for 1 min, clears after 2 min not failed.
const UNIT_FAILED_MS: i64 = 60_000;
const UNIT_RECOVERED_MS: i64 = 2 * 60_000;
/// A systemd read older than this neither opens nor clears an alert.
const UNIT_STALE_MS: i64 = 2 * 60_000;
/// Failed units already reported by the backup:status and deploy:* alerts.
const ALERTED_UNITS: [&str; 2] = ["factory-backup.service", "factory-autodeploy.service"];
/// A previously spinning fan that reads 0 rpm or is missing in this many consecutive
/// slow (5 min) samples; it clears after the same number spinning again.
const FAN_SAMPLES: u32 = 2;
/// Disk filling fast: a sustained trend projecting full within 24 h with under 25 %
/// free, in 3 consecutive slow samples. Clears after 3 samples projecting 48 h or
/// more, or without a sustained trend.
const FILL_FIRE_HOURS: f64 = 24.0;
const FILL_CLEAR_HOURS: f64 = 48.0;
const FILL_FREE_PERCENT: f64 = 25.0;
const FILL_SAMPLES: u32 = 3;
/// factory-kvm's two kvmd alerts (kvm.rs has the thresholds). Nothing else about the
/// PiKVM alerts: it is a satellite, and its being off is the fleet's info notice.
const KVM_TEMPERATURE: &str = "devices:factory-kvm:kvmd:temperature";
const KVM_THROTTLING: &str = "devices:factory-kvm:kvmd:throttling";
/// factory-mac's only alert (docs/alerts.md, "factory-mac"; macos.rs has the
/// thresholds). It replaces the generic remote-device alerts for that device: a
/// satellite CI host that charts everything else, and whose being off is the fleet's
/// info notice.
const MAC_LOW_DISK: &str = "devices:factory-mac:disk:low_free";
/// Battery health (full ÷ design) at least 5 points under the baseline for 30 min of
/// live samples opens; 30 min within 3 points clears. The baseline rises with any
/// higher reading and re-anchors after 30 days without an open alert, so slow aging
/// never alerts.
const BATTERY_DROP_POINTS: f64 = 5.0;
const BATTERY_CLEAR_POINTS: f64 = 3.0;
const BATTERY_HOLD_MS: i64 = 30 * 60_000;
const BATTERY_REBASE_MS: i64 = 30 * 24 * 3_600_000;
/// Three consecutive 15 s samples with a T2 piece missing that was seen before.
const T2_HOLD_MS: i64 = 30_000;
/// An applesmc chassis fan at 0 rpm with the CPU package at or above 70 °C in four
/// consecutive samples opens; four samples with every fan spinning clear.
const FAN_HOT_C: f64 = 70.0;
const FAN_HOLD_MS: i64 = 45_000;
/// Kiosk: browser gone, screen off, or no dashboard fetch for 5 min, for 2 min.
const KIOSK_REFRESH_MS: i64 = 5 * 60_000;
const KIOSK_HOLD_MS: i64 = 2 * 60_000;
pub const BOOT_ID_PATH: &str = "/proc/sys/kernel/random/boot_id";
/// Meter sync runs every 30 s; ten missed cycles is a gap.
pub(crate) const METER_GAP_MS: i64 = 5 * 60_000;
const BACKUP_STALE_MS: i64 = 26 * 3_600_000;
/// Request retention may skip transiently while rollups or costs catch up.
const RETENTION_SKIP_MS: i64 = 24 * 3_600_000;
/// factory-backup.service TimeoutStartSec: in-run "pending" markers older than this are stuck.
const BACKUP_RUN_MS: i64 = 2 * 3_600_000;
/// The auto-deploy timer checks main every 2 minutes.
const DEPLOY_STALE_MS: i64 = 15 * 60_000;
/// main must stay red this long before deploy:main_red opens.
const DEPLOY_RED_MS: i64 = 30 * 60_000;
const MAX_BACKOFF_MS: i64 = 15 * 60_000;
const MAX_RECOVERY_ATTEMPTS: u32 = 12;
const SOURCES: [&str; 15] = [
    "node",
    "service",
    "gpu",
    "kernel",
    "systemd",
    "meter",
    "pricing",
    "backup",
    "deploy",
    "clock",
    "ups",
    "devices",
    "network",
    "retention",
    "ci",
];
/// CI alerts. Everything else on /ci (failures, black-mac absent, stale registrations) is
/// display only. Stuck: a job queued over 15 min while a matching self-hosted runner is
/// online and idle.
const CI_STUCK: &str = "ci:stuck_queue";
/// Fewer than every factory-gpu Linux slot online for 15 min.
const CI_LINUX_SLOTS: &str = "ci:linux_slots";
/// No Mac mini online for 15 min.
const CI_MAC_OFFLINE: &str = "ci:mac_offline";
/// factory-ci-fallback moved the managed repositories' Linux jobs to GitHub-hosted runners.
const CI_FALLBACK_ACTIVE: &str = "ci:fallback_active";
/// factory-ci-fallback's last check errored or is over 15 min old.
const CI_FALLBACK_CHECK: &str = "ci:fallback_check";
const NETWORK_DOWN_MS: i64 = 2 * 60_000;
const NETWORK_SPEED_TESTS: usize = crate::network_history::ALERT_SPEED_TESTS as usize;
const DEVICE_STALE_MS: i64 = 120_000;
const DEVICE_CPU_WARN_C: f64 = 80.0;
const DEVICE_CPU_CRIT_C: f64 = 95.0;
const DEVICE_CPU_WARN_CLEAR_C: f64 = 75.0;
const DEVICE_CPU_CRIT_CLEAR_C: f64 = 90.0;
const DEVICE_CPU_WARN_MS: i64 = 5 * 60_000;
const DEVICE_CPU_CRIT_MS: i64 = 2 * 60_000;
const DEVICE_FS_WARN: f64 = 85.0;
const DEVICE_FS_CRIT: f64 = 95.0;
const DEVICE_FS_WARN_CLEAR: f64 = 80.0;
const DEVICE_FS_CRIT_CLEAR: f64 = 90.0;
const DEVICE_FS_MS: i64 = 10 * 60_000;
const DEVICE_SMART_MS: i64 = 60_000;
const DEVICE_SMART_CLEAR_MS: i64 = 2 * 60_000;

struct DeviceBand {
    warn: f64,
    crit: f64,
    warn_clear: f64,
    crit_clear: f64,
    warn_ms: i64,
    crit_ms: i64,
    unit: &'static str,
}
const CPU_BAND: DeviceBand = DeviceBand {
    warn: DEVICE_CPU_WARN_C,
    crit: DEVICE_CPU_CRIT_C,
    warn_clear: DEVICE_CPU_WARN_CLEAR_C,
    crit_clear: DEVICE_CPU_CRIT_CLEAR_C,
    warn_ms: DEVICE_CPU_WARN_MS,
    crit_ms: DEVICE_CPU_CRIT_MS,
    unit: " C",
};
const FS_BAND: DeviceBand = DeviceBand {
    warn: DEVICE_FS_WARN,
    crit: DEVICE_FS_CRIT,
    warn_clear: DEVICE_FS_WARN_CLEAR,
    crit_clear: DEVICE_FS_CRIT_CLEAR,
    warn_ms: DEVICE_FS_MS,
    crit_ms: DEVICE_FS_MS,
    unit: "%",
};

/// Slack bot token. Debug output is redacted; the value only reaches the HTTP header.
#[derive(Clone)]
pub struct Token(String);
impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(redacted)")
    }
}
impl Token {
    pub fn new(value: &str) -> Option<Self> {
        let value = value.trim();
        (!value.is_empty() && value.len() <= 512 && value.bytes().all(|b| b.is_ascii_graphic()))
            .then(|| Self(value.into()))
    }
    /// Reads `$CREDENTIALS_DIRECTORY/slack-bot-token`. Absent or invalid means never post.
    pub fn from_credentials(directory: Option<&Path>) -> Option<Self> {
        let text = std::fs::read_to_string(directory?.join(TOKEN_CREDENTIAL)).ok()?;
        Self::new(&text)
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// None keeps state in memory only (tests and embedded states).
    pub state_path: Option<PathBuf>,
    pub channel: String,
    pub slack_url: String,
    pub token: Option<Token>,
    /// `network:throughput_low` opens below this rate in either direction.
    pub network_throughput_low_bps: i64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            state_path: None,
            channel: DEFAULT_CHANNEL.into(),
            slack_url: DEFAULT_SLACK_URL.into(),
            token: None,
            network_throughput_low_bps: i64::from(DEFAULT_THROUGHPUT_LOW_MBPS) * 1_000_000,
        }
    }
}
pub fn slack_url(value: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(value).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("Slack API URL must be http(s) with a host".into());
    }
    Ok(value.trim_end_matches('/').into())
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackupEntry {
    pub name: String,
    pub last_success_ms: Option<i64>,
    pub last_attempt_ms: Option<i64>,
    pub recovery_point_ms: Option<i64>,
    pub error: Option<String>,
}
/// The auto-deployer's status file (deploy/autodeploy.sh).
#[derive(Clone, Debug, PartialEq)]
pub struct DeployStatus {
    pub checked_at_ms: i64,
    pub main_sha: String,
    pub ci: DeployCi,
    pub failure: Option<DeployFailure>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DeployCi {
    Success,
    Pending,
    Failure,
}
#[derive(Clone, Debug, PartialEq)]
pub struct DeployFailure {
    pub sha: String,
    pub components: Vec<String>,
    pub detail: String,
}
/// Latest collector read and the start of its communication-loss grace period.
#[derive(Clone, Debug)]
pub struct UpsRead {
    pub current: Option<crate::ups::UpsCurrent>,
    /// Startup time until the first successful collector read.
    pub last_success_ms: i64,
}

/// One evaluation's inputs. `None` means the source is unreadable right now.
#[derive(Clone, Debug, Default)]
pub struct Signals {
    pub fleet: Option<Fleet>,
    /// False when `tailscale status` failed, so node online flags are unknown.
    pub fleet_discovered: bool,
    /// Latest GPU 0 sample: (ts_ms, temperature_c).
    pub gpu: Option<(i64, f64)>,
    /// Meter's GPU sampler health and the hardware slowdown run; None when meter's
    /// GPU details cannot be read.
    pub gpu_health: Option<GpuHealth>,
    /// The current boot's "NVRM: Xid" kernel lines after the stored cursor; None when
    /// the journal cannot be read.
    pub xid: Option<crate::host::KernelRead>,
    /// The current boot's OOM and hardware error candidate lines after the stored
    /// cursor; None when the journal cannot be read.
    pub kernel: Option<crate::host::KernelRead>,
    /// Failed units and restart loops from the host collector; None when unreadable.
    pub systemd: Option<crate::host::UnitAlertInput>,
    pub meter_synced_at_ms: Option<i64>,
    /// (family, pending model id) for every family with a pending reference change.
    pub pricing_pending: Option<Vec<(String, String)>>,
    pub backup: Option<Vec<BackupEntry>>,
    pub deploy: Option<DeployStatus>,
    pub clock_synchronized: Option<bool>,
    pub ups: Option<UpsRead>,
    pub ups_events: Vec<crate::ups_history::UpsEvent>,
    /// None means the device collector cannot be evaluated. Open device alerts stay open.
    pub devices: Option<crate::devices::DeviceAlertInput>,
    /// Enrolled remote devices, keyed `devices:{device_id}:…` with the phase-1 thresholds.
    pub remote_devices: Vec<(String, crate::devices::DeviceAlertInput)>,
    /// factory-kvm's newest fresh kvmd reading; None while it is unreachable, failing,
    /// stale or not configured, which holds its open alerts.
    pub kvm: Option<crate::kvm::KvmAlertInput>,
    /// None when network storage cannot be read.
    pub network: Option<NetworkAlertInput>,
    /// The fresh CI snapshot's stuck queued jobs; None (holds) while it is missing,
    /// stale, backing off a rate limit or cannot read any repository's queue.
    pub ci: Option<crate::ci::AlertInput>,
    /// Request retention per side ("api", "meter"); None when unreadable.
    pub retention: Vec<(&'static str, Option<crate::types::RequestRetention>)>,
}

#[derive(Clone, Debug)]
pub struct GpuHealth {
    pub status: shared::GpuSamplerStatus,
    pub slowdown: crate::gpu::Slowdown,
}

enum Verdict {
    Fire(AlertSeverity, String),
    /// Condition present but not yet (or no longer provably) alert-worthy: keep current state.
    Hold,
}
type Findings = BTreeMap<String, Verdict>;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Open {
    key: String,
    severity: AlertSeverity,
    summary: String,
    opened_at_ms: i64,
    /// Slack `ts` of the opening post; recovery threads under it.
    #[serde(default)]
    slack_ts: Option<String>,
    #[serde(default)]
    attempts: u32,
    #[serde(default)]
    next_post_ms: i64,
    #[serde(default)]
    ups: Option<UpsOutage>,
    /// (label, URL) buttons only the opening signal knows, such as the stuck job or
    /// the failed commit's checks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<(String, String)>,
    /// Titles of child alerts this one covered (docs/alerts.md, "Grouped alerts"); they
    /// were not posted on their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    children: Vec<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct UpsOutage {
    started_ms: i64,
    min_charge: Option<f64>,
    min_runtime: Option<i64>,
    restarted: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Recovery {
    key: String,
    thread_ts: Option<String>,
    text: String,
    attempts: u32,
    next_post_ms: i64,
    #[serde(default)]
    update: bool,
    #[serde(default)]
    payload: Option<serde_json::Value>,
}
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    version: u32,
    active: Vec<Open>,
    recent: Vec<ClearedAlert>,
    /// Recovery replies and one-shot device notices not yet accepted by Slack.
    outbox: Vec<Recovery>,
    ups_test_result: Option<String>,
    unsafe_shutdowns: BTreeMap<String, u64>,
    xid: Option<XidMark>,
    kernel: Option<KernelMark>,
    /// Fans that have reported a nonzero speed, keyed `devices:<fan name>`, with the
    /// first speed seen. Headers that always read 0 rpm never get here.
    fans: BTreeMap<String, f64>,
    /// Platform alert memory per remote device id.
    platform: BTreeMap<String, PlatformMarks>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct PlatformMarks {
    battery: Option<BatteryBaseline>,
    /// T2 components the device has reported present; only these can go missing.
    t2_seen: BTreeSet<String>,
    oom: Option<OomMark>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BatteryBaseline {
    health_percent: f64,
    cycle_count: Option<i64>,
    set_at_ms: i64,
}

/// The kernel OOM kill count of the last live sample. Kills already counted when the
/// first sample arrived are history and never alert.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct OomMark {
    boot_id: String,
    count: i64,
    last_kill_ms: Option<i64>,
}

/// How far kernel lines have been read. Lines at or before `after_us` (the first
/// read's time, or the start of a new boot) or before `cursor` never alert, so a
/// restart does not repeat a line and old lines from before deployment stay quiet.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ReadMark {
    boot_id: String,
    cursor: Option<String>,
    after_us: i64,
}
impl ReadMark {
    /// The first read after deployment: everything already logged is the baseline.
    fn baseline(read: &crate::host::KernelRead, now: i64) -> Self {
        Self {
            boot_id: read.boot_id.clone(),
            cursor: None,
            after_us: now.saturating_mul(1000),
        }
    }
    /// Lines newer than the mark, oldest first, and whether the mark moved. A new boot
    /// makes every line of that boot new; earlier boots are never read.
    fn advance<'a>(
        &mut self,
        read: &'a crate::host::KernelRead,
    ) -> (Vec<&'a crate::host::KernelLine>, bool) {
        let mut moved = false;
        if self.boot_id != read.boot_id {
            self.boot_id = read.boot_id.clone();
            self.cursor = None;
            self.after_us = 0;
            moved = true;
        }
        let fresh = read
            .lines
            .iter()
            .filter(|line| line.realtime_us > self.after_us)
            .collect();
        if let Some(last) = read.lines.last()
            && self.cursor.as_deref() != Some(last.cursor.as_str())
        {
            self.cursor = Some(last.cursor.clone());
            self.after_us = self.after_us.max(last.realtime_us);
            moved = true;
        }
        (fresh, moved)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct XidMark {
    #[serde(flatten)]
    read: ReadMark,
    /// When new Xid lines last arrived, and their summary.
    #[serde(default)]
    seen_ms: Option<i64>,
    #[serde(default)]
    summary: Option<String>,
}
/// When new lines of a kind last arrived, and their summary.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Seen {
    at_ms: i64,
    summary: String,
}
/// The kernel:oom and kernel:hardware read position, shared by both keys.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct KernelMark {
    #[serde(flatten)]
    read: ReadMark,
    #[serde(default)]
    oom: Option<Seen>,
    #[serde(default)]
    hardware: Option<Seen>,
}

pub struct Engine {
    config: Config,
    client: reqwest::Client,
    stored: Stored,
    pending_since: HashMap<String, i64>,
    device_sample_ms: HashMap<String, i64>,
    /// (last sample time, consecutive samples) per sample-counted condition.
    streaks: HashMap<String, (i64, u32)>,
    failures: HashMap<String, u32>,
    fleet_seen_ms: i64,
    unavailable: BTreeSet<&'static str>,
    dirty: bool,
}

fn one_line(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= limit {
        text
    } else {
        format!("{}…", text.chars().take(limit).collect::<String>())
    }
}
fn minutes(ms: i64) -> i64 {
    ms.max(0) / 60_000
}
fn duration(ms: i64) -> String {
    let minutes = minutes(ms);
    if minutes < 120 {
        format!("{minutes} min")
    } else {
        format!("{} h", minutes / 60)
    }
}
fn backoff(attempts: u32) -> i64 {
    (30_000_i64 << attempts.saturating_sub(1).min(10)).min(MAX_BACKOFF_MS)
}
fn reading_or_dash<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "—".into(), |v| v.to_string())
}
fn reading<T: std::fmt::Display>(value: Option<T>, unit: &str) -> String {
    value.map_or_else(|| "unknown".into(), |v| format!("{v}{unit}"))
}
fn network_peaks(event: &NetworkEvent) -> String {
    let mut text = format!(
        "peak loss {}",
        reading(event.peak_loss_percent.map(|l| l.round()), "%")
    );
    for (name, us) in [("RTT", event.peak_rtt_us), ("jitter", event.peak_mdev_us)] {
        if let Some(us) = us {
            text.push_str(&format!(", peak {name} {:.1} ms", us as f64 / 1000.0));
        }
    }
    text
}
fn mbps(tests: &[NetworkSpeedTest], rate: fn(&NetworkSpeedTest) -> Option<i64>) -> String {
    tests
        .iter()
        .map(|t| reading(rate(t).map(|bps| (bps as f64 / 1e6).round()), ""))
        .collect::<Vec<_>>()
        .join(", ")
}
fn ups_detail(sample: &crate::ups::UpsCurrent) -> String {
    format!(
        "charge {}, runtime {}, load {}, input {}",
        reading(sample.charge_percent, "%"),
        reading(sample.runtime_s, " s"),
        reading(sample.load_w, " W"),
        reading(sample.input_v, " V")
    )
}
impl UpsOutage {
    fn observe(&mut self, charge: Option<f64>, runtime: Option<i64>) {
        self.min_charge = match (self.min_charge, charge) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.min_runtime = match (self.min_runtime, runtime) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
}
/// The opening post for an open alert: the catalog message, when it began, the child
/// alerts it covers, and the run, job or commit links saved when it opened.
fn opening(config: &Config, open: &Open, children: &[String]) -> serde_json::Value {
    let mut message = messages::describe(&open.key, &open.summary);
    decorate(&mut message, open, children);
    message.opening(
        &config.channel,
        &open.key,
        open.opened_at_ms,
        Status::of(&open.key, open.severity),
    )
}
fn decorate(message: &mut Message, open: &Open, children: &[String]) {
    message.first_date_field(
        "Since",
        open.opened_at_ms - messages::debounce_ms(&open.key),
    );
    if !children.is_empty() {
        message.field("Also affected", children.join(", "));
    }
    message.lead_buttons(&open.links);
}
/// The one-shot unclean shutdown notice; its fallback text is Info plus the exact
/// transition.
fn notice(config: &Config, key: &str, text: &str, at: i64) -> serde_json::Value {
    let mut payload = messages::describe(key, text).opening(&config.channel, key, at, Status::Info);
    payload["text"] = messages::fallback(Status::Info, text, "").into();
    payload
}
/// The threaded recovery reply (none for info alerts, which only update the parent) and
/// the resolved parent update, for an alert that cleared at `cleared_at`.
fn resolution(
    config: &Config,
    open: &Open,
    cleared_at: i64,
    elapsed: &str,
    facts: &[(&str, String)],
    ts: &str,
) -> (Option<serde_json::Value>, serde_json::Value) {
    let info = open.severity == AlertSeverity::Info;
    let confirmed = info && open.key.starts_with("pricing:");
    let mut parent = messages::describe(&open.key, &open.summary);
    decorate(&mut parent, open, &open.children);
    let reply = (!info).then(|| {
        let mut payload = Message::recovery(&config.channel, &open.key, cleared_at, elapsed, facts);
        payload["thread_ts"] = ts.into();
        payload
    });
    let mut update = parent.resolved(
        &config.channel,
        &open.key,
        open.opened_at_ms,
        cleared_at,
        elapsed,
        confirmed,
    );
    update["ts"] = ts.into();
    (reply, update)
}
/// Links that need the signal itself (a job, run or commit), saved when the alert opens
/// because the summary does not carry them.
fn opening_links(key: &str, signals: &Signals) -> Vec<(String, String)> {
    let repo = messages::REPO_URL;
    match key {
        CI_STUCK => signals
            .ci
            .as_ref()
            .and_then(|input| input.stuck.as_ref()?.first())
            .map(|job| {
                vec![
                    (
                        "GitHub run".to_string(),
                        format!(
                            "{}/{}/actions/runs/{}/job/{}",
                            messages::ORG_URL,
                            job.repo,
                            job.run_id,
                            job.id
                        ),
                    ),
                    (
                        "GitHub Actions".to_string(),
                        format!("{}/{}/actions", messages::ORG_URL, job.repo),
                    ),
                ]
            })
            .unwrap_or_default(),
        "deploy:main_red" => signals
            .deploy
            .as_ref()
            .map(|status| {
                vec![
                    (
                        "GitHub run".to_string(),
                        format!("{repo}/commit/{}/checks", status.main_sha),
                    ),
                    (
                        "GitHub commit".to_string(),
                        format!("{repo}/commit/{}", status.main_sha),
                    ),
                ]
            })
            .unwrap_or_default(),
        "deploy:failed" => signals
            .deploy
            .as_ref()
            .and_then(|status| status.failure.as_ref())
            .map(|failure| {
                vec![
                    (
                        "GitHub commit".to_string(),
                        format!("{repo}/commit/{}", failure.sha),
                    ),
                    (
                        "GitHub run".to_string(),
                        format!("{repo}/commit/{}/checks", failure.sha),
                    ),
                ]
            })
            .unwrap_or_default(),
        _ => vec![],
    }
}
async fn send(
    client: &reqwest::Client,
    config: &Config,
    token: &Token,
    update: bool,
    body: &serde_json::Value,
) -> Result<String> {
    let mut authorization = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", token.0))
        .map_err(|_| anyhow!("invalid Slack token characters"))?;
    authorization.set_sensitive(true);
    let method = if update {
        "chat.update"
    } else {
        "chat.postMessage"
    };
    let response = client
        .post(format!("{}/{method}", config.slack_url))
        .header(reqwest::header::AUTHORIZATION, authorization)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )
        .body(serde_json::to_vec(&body)?)
        .send()
        .await
        .map_err(|e| anyhow!("Slack request failed: {}", e.without_url()))?;
    let status = response.status();
    let reply: serde_json::Value = response
        .json()
        .await
        .map_err(|_| anyhow!("Slack HTTP {status}: unreadable reply"))?;
    if reply["ok"] != true {
        bail!(
            "Slack HTTP {status}: {}",
            reply["error"].as_str().unwrap_or("unknown error")
        );
    }
    reply["ts"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("Slack reply missing ts"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let temporary = path.with_extension("json.tmp");
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        if let Some(parent) = path.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

impl Engine {
    pub fn load(config: Config) -> Self {
        let stored = match &config.state_path {
            None => Stored::default(),
            Some(path) => match std::fs::read(path) {
                Ok(bytes) => match serde_json::from_slice::<Stored>(&bytes) {
                    Ok(stored) => stored,
                    Err(error) => {
                        let aside = path.with_extension(format!("json.corrupt-{}", now_ms()));
                        let _ = std::fs::rename(path, &aside);
                        tracing::error!(%error, aside = %aside.display(), "alert state unreadable; starting empty");
                        Stored::default()
                    }
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Stored::default(),
                Err(error) => {
                    tracing::error!(%error, "alert state unreadable; starting empty");
                    Stored::default()
                }
            },
        };
        let mut engine = Self {
            config,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("HTTP client"),
            stored: Stored {
                version: 1,
                ..stored
            },
            pending_since: HashMap::new(),
            device_sample_ms: HashMap::new(),
            streaks: HashMap::new(),
            failures: HashMap::new(),
            fleet_seen_ms: 0,
            unavailable: BTreeSet::new(),
            dirty: false,
        };
        engine.upgrade_outbox();
        engine
    }

    fn upgrade_outbox(&mut self) {
        for index in 0..self.stored.outbox.len() {
            let item = self.stored.outbox[index].clone();
            if item.payload.is_some() {
                continue;
            }
            let payload = if let Some(ts) = &item.thread_ts {
                let text = item
                    .text
                    .strip_prefix(":white_check_mark: Recovered after ")
                    .unwrap_or(&item.text);
                let text = text
                    .strip_suffix(&format!(" · {DASHBOARD_URL}"))
                    .unwrap_or(text);
                let (elapsed, details) =
                    text.split_once(": ").unwrap_or(("unknown duration", text));
                let (summary, minima) = details
                    .split_once("; minimum charge ")
                    .unwrap_or((details, ""));
                let recent = self
                    .stored
                    .recent
                    .iter()
                    .find(|a| a.key == item.key && a.summary == summary);
                let opened_at = recent.map_or(item.next_post_ms, |a| a.opened_at_ms);
                let cleared_at = recent.map_or(item.next_post_ms, |a| a.cleared_at_ms);
                let mut facts = vec![];
                if let Some((charge, rest)) = minima.split_once(", minimum runtime ") {
                    facts.push(("Lowest charge", charge.to_string()));
                    let (runtime, reason) = rest.split_once("; ").unwrap_or((rest, ""));
                    facts.push(("Lowest runtime", runtime.to_string()));
                    if !reason.is_empty() {
                        facts.push(("Outage ended by", reason.to_string()));
                    }
                }
                let open = Open {
                    key: item.key.clone(),
                    severity: recent.map_or(AlertSeverity::Warning, |a| a.severity),
                    summary: summary.into(),
                    opened_at_ms: opened_at,
                    slack_ts: Some(ts.clone()),
                    attempts: 0,
                    next_post_ms: 0,
                    ups: None,
                    links: vec![],
                    children: vec![],
                };
                let (reply, update) =
                    resolution(&self.config, &open, cleared_at, elapsed, &facts, ts);
                self.queue(&item.key, ts, update, true, item.next_post_ms);
                reply.unwrap_or_else(|| {
                    let mut payload = Message::recovery(
                        &self.config.channel,
                        &item.key,
                        cleared_at,
                        elapsed,
                        &facts,
                    );
                    payload["thread_ts"] = ts.clone().into();
                    payload
                })
            } else {
                notice(&self.config, &item.key, &item.text, item.next_post_ms)
            };
            self.stored.outbox[index].payload = Some(payload);
            self.dirty = true;
        }
    }

    pub fn view(&self) -> Alerts {
        let mut active: Vec<_> = self
            .stored
            .active
            .iter()
            .map(|open| ActiveAlert {
                key: open.key.clone(),
                severity: open.severity,
                summary: open.summary.clone(),
                opened_at_ms: open.opened_at_ms,
            })
            .collect();
        active.sort_by(|a, b| (a.opened_at_ms, &a.key).cmp(&(b.opened_at_ms, &b.key)));
        Alerts {
            active,
            recent: self.stored.recent.clone(),
        }
    }
    /// Evaluate, post due messages and persist changes.
    pub async fn tick(&mut self, now: i64, signals: &Signals) {
        self.evaluate(now, signals);
        self.persist();
        if !self.dirty {
            self.deliver(now).await;
        }
        self.persist();
    }
    /// Applies one evaluation; returns sources newly reported unavailable.
    pub fn evaluate(&mut self, now: i64, signals: &Signals) -> Vec<&'static str> {
        if let Some(input) = &signals.devices {
            for (drive, &count) in &input.unsafe_shutdowns {
                if self.stored.unsafe_shutdowns.get(drive) == Some(&count) {
                    continue;
                }
                if let Some(previous) = self.stored.unsafe_shutdowns.insert(drive.clone(), count)
                    && count > previous
                {
                    let key = format!("devices:unsafe_shutdowns:{drive}:{count}");
                    let text = format!(
                        "factory-gpu: unclean shutdown recorded on {} ({previous} → {count})",
                        one_line(drive, 160)
                    );
                    let payload = notice(&self.config, &key, &text, now);
                    self.stored.outbox.push(Recovery {
                        key,
                        thread_ts: None,
                        text,
                        attempts: 0,
                        next_post_ms: now,
                        update: false,
                        payload: Some(payload),
                    });
                }
                self.dirty = true;
            }
        }
        for open in &mut self.stored.active {
            if let Some(outage) = &mut open.ups {
                if let Some(sample) = signals.ups.as_ref().and_then(|u| u.current.as_ref()) {
                    outage.observe(sample.charge_percent, sample.runtime_s);
                }
                if open.key == "ups:on_battery" {
                    for event in &signals.ups_events {
                        outage.observe(event.min_charge_percent, event.min_runtime_s);
                        outage.restarted |= event.end_reason.as_deref() == Some("restart");
                    }
                }
                self.dirty = true;
            }
        }
        let mut newly = vec![];
        for source in SOURCES {
            match self.findings(source, now, signals) {
                None => {
                    if self.unavailable.insert(source) {
                        tracing::warn!(
                            source,
                            "alert source unavailable; it will not alert until readable"
                        );
                        newly.push(source);
                    }
                }
                Some(findings) => {
                    if self.unavailable.remove(source) {
                        tracing::info!(source, "alert source available again");
                    }
                    self.reconcile(source, now, findings, signals);
                }
            }
        }
        // Every key starts with its source; one from a retired source (such as the removed
        // dispatch timer) has no owner left to clear it, so it resolves here.
        let (retired, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.stored.active)
            .into_iter()
            .partition(|open| !SOURCES.contains(&open.key.split(':').next().unwrap_or_default()));
        self.stored.active = keep;
        for open in retired {
            self.clear(open, now);
        }
        self.group();
        newly
    }
    /// A child alert is not posted while an open parent covers it; the parent lists its
    /// title instead (docs/alerts.md, "Grouped alerts"). A child that is already posted
    /// stays as it is, and one still open when its parent clears is posted then.
    fn group(&mut self) {
        let keys: BTreeSet<String> = self.stored.active.iter().map(|o| o.key.clone()).collect();
        let covered: Vec<(String, String)> = self
            .stored
            .active
            .iter()
            .filter(|open| open.slack_ts.is_none())
            .filter_map(|open| {
                let parent = messages::parent_of(&open.key, |key| keys.contains(key))?;
                Some((parent, messages::describe(&open.key, &open.summary).title))
            })
            .collect();
        for (parent, title) in covered {
            if let Some(parent) = self.stored.active.iter_mut().find(|o| o.key == parent)
                && !parent.children.contains(&title)
            {
                parent.children.push(title);
                self.dirty = true;
            }
        }
    }
    /// The (boot, cursor) the next Xid read continues after, once one line was read.
    pub fn xid_cursor(&self) -> Option<(String, String)> {
        let mark = &self.stored.xid.as_ref()?.read;
        Some((mark.boot_id.clone(), mark.cursor.clone()?))
    }
    /// The (boot, cursor) the next OOM and hardware error read continues after.
    pub fn kernel_cursor(&self) -> Option<(String, String)> {
        let mark = &self.stored.kernel.as_ref()?.read;
        Some((mark.boot_id.clone(), mark.cursor.clone()?))
    }
    /// Temperature, nvidia-smi/PCI availability, sustained hardware slowdown and
    /// kernel Xid errors. Each part holds its own open alert while its input is
    /// unreadable; the source is unavailable only when all three inputs are.
    fn gpu_findings(&mut self, now: i64, signals: &Signals) -> Option<Findings> {
        let temperature = signals
            .gpu
            .filter(|(ts, t)| now - ts <= GPU_SAMPLE_MAX_AGE_MS && t.is_finite());
        if temperature.is_none() && signals.gpu_health.is_none() && signals.xid.is_none() {
            return None;
        }
        let mut out = Findings::new();
        let key = "gpu:temperature".to_string();
        match temperature {
            Some((_, temperature)) if temperature <= GPU_LIMIT_C => {
                self.pending_since.remove(&key);
            }
            Some((_, temperature)) if self.held(&key, now, GPU_HOT_MS) => {
                let summary = format!("GPU temperature {temperature:.0} °C, above 85 °C for 2 min");
                out.insert(key, Verdict::Fire(AlertSeverity::Critical, summary));
            }
            // Hot but not yet for 2 min, or no fresh sample: keep the current state.
            _ => {
                out.insert(key, Verdict::Hold);
            }
        }
        match &signals.gpu_health {
            Some(health)
                if now - health.status.checked_at_ms.unwrap_or(i64::MIN / 2)
                    <= GPU_SAMPLE_MAX_AGE_MS =>
            {
                self.gpu_unavailable(now, &health.status, &mut out);
                self.gpu_slowdown(now, &health.slowdown, &mut out);
            }
            _ => {
                out.insert("gpu:unavailable".into(), Verdict::Hold);
                out.insert("gpu:hw_slowdown".into(), Verdict::Hold);
            }
        }
        match &signals.xid {
            Some(read) => self.gpu_xid(now, read, &mut out),
            None => {
                out.insert("gpu:xid".into(), Verdict::Hold);
            }
        }
        Some(out)
    }
    /// Called while `key`'s condition is absent: an open alert clears once that has
    /// held for GPU_RECOVERED_MS and is kept open until then.
    fn gpu_recovery(&mut self, key: &str, now: i64, out: &mut Findings) {
        self.recovery(key, now, GPU_RECOVERED_MS, out);
    }
    /// Called while `key`'s condition is absent: an open alert clears once that has
    /// held for `hold_ms` and is kept open until then.
    fn recovery(&mut self, key: &str, now: i64, hold_ms: i64, out: &mut Findings) {
        let clear = format!("{key}:clear");
        if self.alert_open(key) && !self.held(&clear, now, hold_ms) {
            out.insert(key.into(), Verdict::Hold);
        } else {
            self.pending_since.remove(&clear);
        }
    }
    fn gpu_unavailable(&mut self, now: i64, status: &shared::GpuSamplerStatus, out: &mut Findings) {
        let key = "gpu:unavailable";
        match status.nvidia_smi.as_str() {
            "failed" => {
                self.pending_since.remove(&format!("{key}:clear"));
                let since = status.failing_since_ms.unwrap_or(now);
                if status.consecutive_failures < GPU_UNAVAILABLE_SAMPLES
                    || now - since < GPU_UNAVAILABLE_MS
                {
                    out.insert(key.into(), Verdict::Hold);
                    return;
                }
                let failing = format!(
                    "nvidia-smi failing for {} ({} samples): {}",
                    duration(now - since),
                    status.consecutive_failures,
                    one_line(status.error.as_deref().unwrap_or("unknown error"), 200)
                );
                let summary = match status.pci_present {
                    Some(false) => format!(
                        "GPU not present on PCI (no NVIDIA display device in /sys/bus/pci/devices); {failing}"
                    ),
                    Some(true) => format!(
                        "{failing}; GPU still present on PCI at {}",
                        status.pci_devices.join(", ")
                    ),
                    None => failing,
                };
                out.insert(key.into(), Verdict::Fire(AlertSeverity::Critical, summary));
            }
            "ok" if status.pci_present != Some(false) => self.gpu_recovery(key, now, out),
            _ => {
                out.insert(key.into(), Verdict::Hold);
            }
        }
    }
    fn gpu_slowdown(&mut self, now: i64, slowdown: &crate::gpu::Slowdown, out: &mut Findings) {
        use crate::gpu::Slowdown;
        let key = "gpu:hw_slowdown";
        match slowdown {
            Slowdown::Unknown => {
                out.insert(key.into(), Verdict::Hold);
            }
            Slowdown::Active { since_ms, reasons } => {
                self.pending_since.remove(&format!("{key}:clear"));
                let verdict = if now - since_ms >= GPU_SLOWDOWN_MS {
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        format!(
                            "GPU hardware slowdown ({}) active for {}",
                            reasons.join(", "),
                            duration(now - since_ms)
                        ),
                    )
                } else {
                    Verdict::Hold
                };
                out.insert(key.into(), verdict);
            }
            Slowdown::Clear => self.gpu_recovery(key, now, out),
        }
    }
    fn gpu_xid(&mut self, now: i64, read: &crate::host::KernelRead, out: &mut Findings) {
        let key = "gpu:xid";
        let mark = self.stored.xid.get_or_insert_with(|| XidMark {
            read: ReadMark::baseline(read, now),
            seen_ms: None,
            summary: None,
        });
        let (fresh, moved) = mark.read.advance(read);
        self.dirty |= moved;
        if let Some(newest) = fresh.last() {
            let codes: BTreeSet<_> = fresh
                .iter()
                .map(|line| {
                    crate::gpu::xid_code(&line.message).map_or("?".into(), |c| c.to_string())
                })
                .collect();
            let excerpt = newest
                .message
                .find("NVRM: Xid")
                .map_or(newest.message.as_str(), |at| &newest.message[at..]);
            mark.summary = Some(format!(
                "NVIDIA Xid {} ({} new kernel log line{}): {}",
                codes.into_iter().collect::<Vec<_>>().join(", "),
                fresh.len(),
                if fresh.len() == 1 { "" } else { "s" },
                one_line(excerpt, 200)
            ));
            mark.seen_ms = Some(now);
            self.dirty = true;
        }
        if let (Some(seen), Some(summary)) = (mark.seen_ms, &mark.summary)
            && now - seen < GPU_XID_QUIET_MS
        {
            out.insert(
                key.into(),
                Verdict::Fire(AlertSeverity::Warning, summary.clone()),
            );
        }
    }
    fn held(&mut self, key: &str, now: i64, hold_ms: i64) -> bool {
        let since = *self.pending_since.entry(key.into()).or_insert(now);
        now - since >= hold_ms
    }
    fn alert_open(&self, key: &str) -> bool {
        self.stored.active.iter().any(|open| open.key == key)
    }
    /// Consecutive distinct samples (by sample time) in which `key`'s condition held;
    /// a repeated sample time leaves the count unchanged.
    fn sample_streak(&mut self, key: &str, sample_ms: i64, holds: bool) -> u32 {
        let entry = self.streaks.entry(key.into()).or_insert((i64::MIN, 0));
        if entry.0 != sample_ms {
            *entry = (sample_ms, if holds { entry.1 + 1 } else { 0 });
        }
        entry.1
    }
    /// kernel:oom (warning) and kernel:hardware (critical): new matching kernel lines of
    /// the current boot. Each stays open until 30 min pass without a new line.
    fn kernel_findings(&mut self, now: i64, read: &crate::host::KernelRead) -> Findings {
        use crate::host::{KernelEvent, classify};
        let mark = self.stored.kernel.get_or_insert_with(|| KernelMark {
            read: ReadMark::baseline(read, now),
            oom: None,
            hardware: None,
        });
        let (fresh, moved) = mark.read.advance(read);
        self.dirty |= moved;
        let mut killed = BTreeSet::new();
        let mut kills = 0;
        let mut newest_kill = None;
        let mut kinds = BTreeSet::new();
        let mut errors = 0;
        let mut newest_error = None;
        for line in fresh {
            match classify(&line.message) {
                Some(KernelEvent::Oom(process)) => {
                    killed.insert(process.unwrap_or_else(|| "unknown process".into()));
                    kills += 1;
                    newest_kill = Some(line);
                }
                Some(KernelEvent::Hardware(kind)) => {
                    kinds.insert(match kind {
                        "mce" => "machine check",
                        "edac" => "EDAC memory",
                        "disk_io" => "disk I/O",
                        _ => "PCIe AER",
                    });
                    errors += 1;
                    newest_error = Some(line);
                }
                None => {}
            }
        }
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        if let Some(newest) = newest_kill {
            mark.oom = Some(Seen {
                at_ms: now,
                summary: format!(
                    "OOM killer killed {} ({kills} kill{} in the kernel log): {}",
                    killed.into_iter().collect::<Vec<_>>().join(", "),
                    plural(kills),
                    one_line(&newest.message, 200)
                ),
            });
            self.dirty = true;
        }
        if let Some(newest) = newest_error {
            mark.hardware = Some(Seen {
                at_ms: now,
                summary: format!(
                    "kernel hardware errors ({}): {errors} new kernel log line{}; newest: {}",
                    kinds.into_iter().collect::<Vec<_>>().join(", "),
                    plural(errors),
                    one_line(&newest.message, 200)
                ),
            });
            self.dirty = true;
        }
        let mut out = Findings::new();
        for (key, seen, severity) in [
            ("kernel:oom", &mark.oom, AlertSeverity::Warning),
            ("kernel:hardware", &mark.hardware, AlertSeverity::Critical),
        ] {
            if let Some(seen) = seen.as_ref().filter(|s| now - s.at_ms < KERNEL_QUIET_MS) {
                out.insert(key.into(), Verdict::Fire(severity, seen.summary.clone()));
            }
        }
        out
    }
    /// systemd:failed:<unit> and systemd:restart_loop:<unit>. The standby runner and
    /// units another alert covers never open systemd:failed.
    fn unit_findings(&mut self, now: i64, input: &crate::host::UnitAlertInput) -> Findings {
        let mut out = Findings::new();
        let failed: BTreeSet<String> = input
            .failed
            .iter()
            .filter(|unit| {
                unit.as_str() != crate::host::STANDBY_RUNNER
                    && !input.covered.contains(*unit)
                    && !ALERTED_UNITS.contains(&unit.as_str())
            })
            .map(|unit| format!("systemd:failed:{}", one_line(unit, 160)))
            .collect();
        // A unit that stopped failing before its minute restarts that minute next time.
        self.pending_since.retain(|key, _| {
            !key.starts_with("systemd:failed:") || key.ends_with(":clear") || failed.contains(key)
        });
        for key in &failed {
            self.pending_since.remove(&format!("{key}:clear"));
            let unit = &key["systemd:failed:".len()..];
            if self.held(key, now, UNIT_FAILED_MS) {
                out.insert(
                    key.clone(),
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        format!("systemd unit {unit} failed"),
                    ),
                );
            } else if self.alert_open(key) {
                out.insert(key.clone(), Verdict::Hold);
            }
        }
        let recovered: Vec<_> = self
            .stored
            .active
            .iter()
            .filter(|open| open.key.starts_with("systemd:failed:") && !failed.contains(&open.key))
            .map(|open| open.key.clone())
            .collect();
        for key in recovered {
            self.recovery(&key, now, UNIT_RECOVERED_MS, &mut out);
        }
        for (unit, restarts) in &input.restarting {
            if unit == crate::host::STANDBY_RUNNER {
                continue;
            }
            let key = format!("systemd:restart_loop:{}", one_line(unit, 160));
            if *restarts >= crate::host::RESTART_LOOP {
                out.insert(
                    key,
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        format!("systemd unit {unit} restarted {restarts} times in 15 min"),
                    ),
                );
            } else if self.alert_open(&key) {
                // Clears only once 15 min pass without an automatic restart.
                out.insert(key, Verdict::Hold);
            }
        }
        out
    }
    /// devices:fan:<name>: a fan that has reported a nonzero speed reads 0 rpm or is
    /// gone in consecutive slow samples. Headers that always read 0 rpm never alert.
    fn fan_findings(
        &mut self,
        out: &mut Findings,
        prefix: &str,
        label: &str,
        sample: Option<&crate::devices::FanSample>,
    ) {
        let fan_prefix = format!("{prefix}fan:");
        let Some(sample) = sample else {
            for open in &self.stored.active {
                if open.key.starts_with(&fan_prefix) {
                    out.insert(open.key.clone(), Verdict::Hold);
                }
            }
            return;
        };
        for (name, rpm) in &sample.fans {
            if let Some(rpm) = rpm.filter(|rpm| *rpm > 0.0)
                && let std::collections::btree_map::Entry::Vacant(entry) =
                    self.stored.fans.entry(format!("{prefix}{name}"))
            {
                entry.insert(rpm);
                self.dirty = true;
            }
        }
        let tracked: Vec<(String, f64)> = self
            .stored
            .fans
            .iter()
            .filter_map(|(key, rpm)| {
                let name = key.strip_prefix(prefix)?;
                (!name.contains(':')).then(|| (name.to_string(), *rpm))
            })
            .collect();
        for (name, first_rpm) in tracked {
            let key = format!("{fan_prefix}{}", one_line(&name, 120));
            let reading = match sample.fans.iter().find(|(fan, _)| *fan == name) {
                None => Some((true, "no longer reported".to_string())),
                Some((_, None)) => None,
                Some((_, Some(rpm))) => Some((*rpm <= 0.0, format!("{rpm:.0} rpm"))),
            };
            let Some((stopped, now_reading)) = reading else {
                if self.alert_open(&key) {
                    out.insert(key, Verdict::Hold);
                }
                continue;
            };
            let down = self.sample_streak(&key, sample.sample_ms, stopped);
            let up = self.sample_streak(&format!("{key}:clear"), sample.sample_ms, !stopped);
            if down >= FAN_SAMPLES {
                out.insert(
                    key,
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        format!(
                            "{label}fan {name} stopped: {now_reading} in {down} consecutive samples; it reported {first_rpm:.0} rpm before"
                        ),
                    ),
                );
            } else if self.alert_open(&key) && up < FAN_SAMPLES {
                out.insert(key, Verdict::Hold);
            }
        }
    }
    /// devices:factory-kvm:kvmd:temperature and :throttling, from kvmd's own readings in
    /// consecutive helper samples. Only a fresh reading of a reachable, online PiKVM
    /// opens or clears one; an unreachable or stale one holds them as they are.
    fn kvm_findings(&self, out: &mut Findings, input: Option<&crate::kvm::KvmAlertInput>) {
        use crate::kvm::SUSTAINED_SAMPLES as SAMPLES;
        let Some(input) = input else {
            for key in [KVM_TEMPERATURE, KVM_THROTTLING] {
                if self.alert_open(key) {
                    out.insert(key.into(), Verdict::Hold);
                }
            }
            return;
        };
        if input.hot >= SAMPLES {
            let temp = input.cpu_temp_c.unwrap_or_default();
            out.insert(
                KVM_TEMPERATURE.into(),
                Verdict::Fire(
                    AlertSeverity::Warning,
                    format!(
                        "factory-kvm: kvmd CPU temperature {temp:.1} C, at or above {:.0} C in {} consecutive samples; clears below {:.0} C",
                        crate::kvm::HOT_C,
                        input.hot,
                        crate::kvm::COOL_C
                    ),
                ),
            );
        } else if self.alert_open(KVM_TEMPERATURE) && input.cool < SAMPLES {
            out.insert(KVM_TEMPERATURE.into(), Verdict::Hold);
        }
        if input.throttling >= SAMPLES {
            let flags = if input.active.is_empty() {
                "throttling".to_string()
            } else {
                input.active.join(", ")
            };
            out.insert(
                KVM_THROTTLING.into(),
                Verdict::Fire(
                    AlertSeverity::Warning,
                    format!(
                        "factory-kvm: kvmd reports {flags} now in {} consecutive samples",
                        input.throttling
                    ),
                ),
            );
        } else if self.alert_open(KVM_THROTTLING) && input.unthrottled < SAMPLES {
            out.insert(KVM_THROTTLING.into(), Verdict::Hold);
        }
    }
    /// devices:factory-mac:disk:low_free: the live data volume under 10 % free for
    /// 10 min of samples opens; 10 min at 15 % or more clears; anything between, or no
    /// fresh live reading (offline, stale, unreadable), holds.
    fn mac_low_disk(
        &mut self,
        now: i64,
        input: Option<&crate::macos::AlertInput>,
    ) -> Option<Verdict> {
        use crate::macos::{
            LOW_FREE_CLEAR_MS, LOW_FREE_CLEAR_PERCENT, LOW_FREE_HOLD_MS, LOW_FREE_PERCENT,
        };
        let volume = input.and_then(|i| {
            let d = &i.data_volume;
            let percent = d
                .free_percent
                .filter(|_| d.availability == crate::devices::Availability::Available)?;
            Some((i.sample_ms, percent, d.free_bytes, d.size_bytes))
        });
        let gib = |bytes: Option<i64>| {
            reading(
                bytes.map(|b| format!("{:.1}", b as f64 / 1024f64.powi(3))),
                " GiB",
            )
        };
        let summary = volume.map_or_else(String::new, |(_, percent, free, size)| {
            format!(
                "factory-mac: data volume low on free space: {percent:.1}% free ({} of {}), under {LOW_FREE_PERCENT}% for 10 min",
                gib(free),
                gib(size)
            )
        });
        self.device_timed(
            MAC_LOW_DISK,
            now,
            volume.map(|(at, percent, _, _)| {
                (
                    at,
                    percent < LOW_FREE_PERCENT,
                    percent >= LOW_FREE_CLEAR_PERCENT,
                )
            }),
            (
                LOW_FREE_HOLD_MS,
                LOW_FREE_CLEAR_MS,
                crate::devices_ingest::REMOTE_STALE_MS,
            ),
            AlertSeverity::Warning,
            summary,
        )
    }
    /// devices:fs:<id>:filling from the slow-sample fill trend.
    fn fill_findings(
        &mut self,
        out: &mut Findings,
        key: String,
        label: &str,
        id: &str,
        fill: Option<&crate::devices::FillPressure>,
    ) {
        let Some(fill) = fill else {
            // No trend yet (first hour after a restart): neither fire nor clear.
            if self.alert_open(&key) {
                out.insert(key, Verdict::Hold);
            }
            return;
        };
        let fire = fill.sustained
            && fill.hours_to_full.is_some_and(|h| h < FILL_FIRE_HOURS)
            && fill.free_percent.is_some_and(|p| p < FILL_FREE_PERCENT);
        let clear = !fill.sustained || fill.hours_to_full.is_none_or(|h| h >= FILL_CLEAR_HOURS);
        let up = self.sample_streak(&key, fill.sample_ms, fire);
        let down = self.sample_streak(&format!("{key}:clear"), fill.sample_ms, clear);
        if up >= FILL_SAMPLES {
            let gib = fill.bytes_per_hour / 1024f64.powi(3);
            out.insert(
                key,
                Verdict::Fire(
                    AlertSeverity::Warning,
                    format!(
                        "{label}filesystem {id} filling fast: {gib:.1} GiB/h, full in about {:.0} h ({:.0}% free)",
                        fill.hours_to_full.unwrap_or_default(),
                        fill.free_percent.unwrap_or_default()
                    ),
                ),
            );
        } else if self.alert_open(&key) && down < FILL_SAMPLES {
            out.insert(key, Verdict::Hold);
        }
    }
    fn device_level(
        &mut self,
        out: &mut Findings,
        now: i64,
        key: &str,
        reading: Option<Option<f64>>,
        band: &DeviceBand,
        noun: &str,
    ) {
        let DeviceBand {
            warn,
            crit,
            warn_clear,
            crit_clear,
            warn_ms,
            crit_ms,
            unit,
        } = *band;
        let crit_key = format!("{key}:critical");
        let warn_key = format!("{key}:warning");
        let Some(reading) = reading else {
            for name in [&crit_key, &warn_key] {
                if self.alert_open(name) {
                    out.insert(name.clone(), Verdict::Hold);
                }
            }
            return;
        };
        let Some(value) = reading else {
            self.pending_since.remove(&crit_key);
            self.pending_since.remove(&warn_key);
            return;
        };
        let summary = |value: f64, level: &str, threshold: f64| {
            format!("{noun} {value}{unit} ({level} {threshold}{unit})")
        };
        let crit_open = self.alert_open(&crit_key);
        let warn_open = self.alert_open(&warn_key);
        if value >= crit {
            if self.held(&crit_key, now, crit_ms) {
                self.pending_since.remove(&warn_key);
                out.insert(
                    crit_key,
                    Verdict::Fire(AlertSeverity::Critical, summary(value, "critical", crit)),
                );
            } else {
                if crit_open {
                    out.insert(crit_key, Verdict::Hold);
                }
                if warn_open {
                    out.insert(warn_key, Verdict::Hold);
                }
            }
            return;
        }
        if crit_open && value >= crit_clear {
            self.pending_since.remove(&crit_key);
            out.insert(crit_key, Verdict::Hold);
        } else {
            self.pending_since.remove(&crit_key);
        }
        if value >= warn {
            if self.held(&warn_key, now, warn_ms) {
                out.insert(
                    warn_key,
                    Verdict::Fire(AlertSeverity::Warning, summary(value, "warning", warn)),
                );
            } else if warn_open {
                out.insert(warn_key, Verdict::Hold);
            }
        } else if warn_open && value >= warn_clear {
            self.pending_since.remove(&warn_key);
            out.insert(warn_key, Verdict::Hold);
        } else {
            self.pending_since.remove(&warn_key);
        }
    }
    fn device_timed(
        &mut self,
        key: &str,
        now: i64,
        reading: Option<(i64, bool, bool)>,
        timing: (i64, i64, i64),
        severity: AlertSeverity,
        summary: String,
    ) -> Option<Verdict> {
        let (fire_ms, clear_ms, stale_ms) = timing;
        let open = self.alert_open(key);
        let clear_key = format!("{key}:clear");
        let Some((at, fire, clear)) =
            reading.filter(|(at, _, _)| (0..=stale_ms).contains(&now.saturating_sub(*at)))
        else {
            self.pending_since.remove(key);
            self.pending_since.remove(&clear_key);
            self.device_sample_ms.remove(key);
            return open.then_some(Verdict::Hold);
        };
        if let Some(previous) = self.device_sample_ms.insert(key.into(), at) {
            if at < previous || at - previous > stale_ms {
                self.pending_since.remove(key);
                self.pending_since.remove(&clear_key);
            } else if at == previous {
                return open.then_some(Verdict::Hold);
            }
        }
        if fire {
            self.pending_since.remove(&clear_key);
            if self.held(key, at, fire_ms) {
                return Some(Verdict::Fire(severity, summary));
            }
        } else {
            self.pending_since.remove(key);
            if open && clear {
                if self.held(&clear_key, at, clear_ms) {
                    self.pending_since.remove(&clear_key);
                    return None;
                }
            } else {
                self.pending_since.remove(&clear_key);
            }
        }
        open.then_some(Verdict::Hold)
    }

    /// factory-gpu uses prefix `devices:` and no label, as in phase 1. A remote device
    /// uses `devices:{id}:` and names itself in each summary. `node_offline` defers
    /// its telemetry alert to the fleet node alert, which already covers that case.
    fn device_findings(
        &mut self,
        now: i64,
        prefix: &str,
        label: &str,
        node_offline: bool,
        input: &crate::devices::DeviceAlertInput,
    ) -> Findings {
        let mut out = Findings::new();
        let stale_key = format!("{prefix}telemetry");
        match input.fast_success_ms {
            _ if node_offline => {
                self.pending_since.remove(&stale_key);
                if self.alert_open(&stale_key) {
                    out.insert(stale_key, Verdict::Hold);
                }
            }
            Some(at) if now.saturating_sub(at) >= DEVICE_STALE_MS => {
                self.pending_since.remove(&stale_key);
                out.insert(
                    stale_key,
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        format!(
                            "{label}device telemetry stale: no fast sample for {}",
                            duration(now - at)
                        ),
                    ),
                );
            }
            Some(_) => {
                self.pending_since.remove(&stale_key);
            }
            None => {
                if self.alert_open(&stale_key) {
                    out.insert(stale_key, Verdict::Hold);
                } else if self.held(&stale_key, now, DEVICE_STALE_MS) {
                    out.insert(
                        stale_key,
                        Verdict::Fire(
                            AlertSeverity::Warning,
                            format!("{label}device telemetry stale: no fast sample for 2 min"),
                        ),
                    );
                }
            }
        }
        self.device_level(
            &mut out,
            now,
            &format!("{prefix}cpu:temperature"),
            input.cpu_temp_c,
            &CPU_BAND,
            &format!("{label}CPU temperature"),
        );
        let heat = input
            .fast_success_ms
            .zip(input.cpu_temp_c.flatten())
            .map(|(at, value)| (at, value >= 85.0, value < 80.0));
        let power = input
            .power
            .as_ref()
            .filter(|p| p.availability == crate::devices::Availability::Available);
        let discharging = power.and_then(|p| match p.battery_status.as_deref() {
            Some("Discharging") => Some(true),
            Some("Charging" | "Full" | "Not charging") => Some(false),
            _ => None,
        });
        let mains = power.zip(discharging).and_then(|(p, discharging)| {
            // Adapter loss is not recovery while the battery is still discharging.
            if !discharging {
                Some((p.observed_at_ms, false, true))
            } else {
                p.adapter_online
                    .map(|online| (p.observed_at_ms, online, false))
            }
        });
        let low = power.and_then(|p| {
            if discharging == Some(false)
                || p.battery_percent.is_some_and(|percent| percent >= 35.0)
            {
                Some((p.observed_at_ms, false, true))
            } else if discharging == Some(true) {
                p.battery_percent
                    .map(|percent| (p.observed_at_ms, percent < 30.0, false))
            } else {
                None
            }
        });
        for (suffix, reading, timing, severity, summary) in [
            (
                "cpu:temperature:sustained",
                heat,
                (15 * 60_000, 5 * 60_000, DEVICE_STALE_MS),
                AlertSeverity::Critical,
                format!("{label}CPU temperature at or above 85 C for 15 min"),
            ),
            (
                "power:discharging-on-mains",
                mains,
                (
                    10 * 60_000,
                    5 * 60_000,
                    crate::devices_ingest::REMOTE_STALE_MS,
                ),
                AlertSeverity::Warning,
                format!("{label}battery discharging on mains for 10 min"),
            ),
            (
                "power:battery-low",
                low,
                (0, 0, crate::devices_ingest::REMOTE_STALE_MS),
                AlertSeverity::Critical,
                format!("{label}battery below 30% while discharging"),
            ),
        ] {
            let key = format!("{prefix}{suffix}");
            if let Some(verdict) = self.device_timed(&key, now, reading, timing, severity, summary)
            {
                out.insert(key, verdict);
            }
        }
        let fs_prefix = format!("{prefix}fs:");
        match &input.filesystems {
            None => {
                for open in &self.stored.active {
                    if open.key.starts_with(&fs_prefix) {
                        out.insert(open.key.clone(), Verdict::Hold);
                    }
                }
            }
            Some(filesystems) => {
                for fs in filesystems {
                    let id = one_line(&fs.id, 160);
                    self.device_level(
                        &mut out,
                        now,
                        &format!("{fs_prefix}{id}:space"),
                        fs.space_percent.map(Some),
                        &FS_BAND,
                        &format!("{label}filesystem {id} space"),
                    );
                    self.device_level(
                        &mut out,
                        now,
                        &format!("{fs_prefix}{id}:inodes"),
                        fs.inode_percent.map(Some),
                        &FS_BAND,
                        &format!("{label}filesystem {id} inodes"),
                    );
                    self.fill_findings(
                        &mut out,
                        format!("{fs_prefix}{id}:filling"),
                        label,
                        &id,
                        fs.fill.as_ref(),
                    );
                }
            }
        }
        let smart_prefix = format!("{prefix}smart:");
        match &input.smart {
            None => {
                for open in &self.stored.active {
                    if open.key.starts_with(&smart_prefix) {
                        out.insert(open.key.clone(), Verdict::Hold);
                    }
                }
            }
            Some(drives) => {
                for drive in drives {
                    let key = format!("{smart_prefix}{}", one_line(&drive.id, 160));
                    let open = self.alert_open(&key);
                    let clear = format!("{key}:clear");
                    match drive.unhealthy {
                        Some(true) => {
                            self.pending_since.remove(&clear);
                            if self.held(&key, now, DEVICE_SMART_MS) {
                                out.insert(
                                    key,
                                    Verdict::Fire(
                                        AlertSeverity::Critical,
                                        format!(
                                            "{label}SMART unhealthy for {}",
                                            one_line(&drive.id, 160)
                                        ),
                                    ),
                                );
                            } else if open {
                                out.insert(key, Verdict::Hold);
                            }
                        }
                        Some(false) if open => {
                            if self.held(&clear, now, DEVICE_SMART_CLEAR_MS) {
                                self.pending_since.remove(&key);
                                self.pending_since.remove(&clear);
                            } else {
                                out.insert(key, Verdict::Hold);
                            }
                        }
                        Some(false) => {
                            self.pending_since.remove(&key);
                        }
                        None if open => {
                            out.insert(key, Verdict::Hold);
                        }
                        None => {}
                    }
                }
            }
        }
        self.fan_findings(&mut out, prefix, label, input.fans.as_ref());
        if let Some(id) = prefix
            .strip_prefix("devices:")
            .and_then(|rest| rest.strip_suffix(':'))
            .filter(|id| !id.is_empty())
        {
            let live = input.platform.as_ref().filter(|_| !node_offline);
            self.platform_findings(&mut out, now, id, label, live);
        }
        out
    }

    /// The console platform alerts for one remote device (`messages::platform_alert`). `input` is
    /// None while the device is offline or its live sample is stale or lacks the block;
    /// every alert then holds as it is.
    fn platform_findings(
        &mut self,
        out: &mut Findings,
        now: i64,
        id: &str,
        label: &str,
        input: Option<&crate::platform::AlertInput>,
    ) {
        use crate::devices::Availability::Available;
        let prefix = format!("devices:{id}:");
        let stale = crate::devices_ingest::REMOTE_STALE_MS;
        let at = input.map(|i| i.platform.observed_at_ms);
        let timed = |engine: &mut Self,
                     out: &mut Findings,
                     key: String,
                     reading: Option<(bool, bool)>,
                     timing: (i64, i64),
                     summary: String| {
            let reading = at.zip(reading).map(|(at, (fire, clear))| (at, fire, clear));
            if let Some(verdict) = engine.device_timed(
                &key,
                now,
                reading,
                (timing.0, timing.1, stale),
                AlertSeverity::Warning,
                summary,
            ) {
                out.insert(key, verdict);
            }
        };
        let mut marks = self.stored.platform.get(id).cloned().unwrap_or_default();
        let before = format!("{marks:?}");

        // Sharp battery health drop against the stored baseline.
        let key = format!("{prefix}battery:health_drop");
        let open = self.alert_open(&key);
        let battery = input.and_then(|i| {
            let b = &i.platform.battery;
            (b.availability == Available)
                .then_some(b.health_percent)
                .flatten()
                .map(|h| (i.platform.observed_at_ms, h, b.cycle_count))
        });
        if let Some((at, health, cycles)) = battery {
            let rebase = match &marks.battery {
                None => true,
                Some(base) => {
                    health > base.health_percent
                        || (!open
                            && at - base.set_at_ms >= BATTERY_REBASE_MS
                            && health > base.health_percent - BATTERY_DROP_POINTS)
                }
            };
            if rebase {
                marks.battery = Some(BatteryBaseline {
                    health_percent: health,
                    cycle_count: cycles,
                    set_at_ms: at,
                });
            }
        }
        let (reading, summary) = match (battery, &marks.battery) {
            (Some((_, health, cycles)), Some(base)) => (
                Some((
                    health <= base.health_percent - BATTERY_DROP_POINTS,
                    health >= base.health_percent - BATTERY_CLEAR_POINTS,
                )),
                format!(
                    "{label}battery health {health:.1}% of design, {:.1} points under its {:.1}% baseline (cycles {} then, {} now); alerts at {BATTERY_DROP_POINTS:.0} points for 30 min",
                    base.health_percent - health,
                    base.health_percent,
                    reading_or_dash(base.cycle_count),
                    reading_or_dash(cycles),
                ),
            ),
            _ => (None, String::new()),
        };
        timed(
            self,
            out,
            key,
            reading,
            (BATTERY_HOLD_MS, BATTERY_HOLD_MS),
            summary,
        );

        // T2 drivers: a piece seen present on this device is missing now.
        let t2 = input.filter(|i| i.platform.t2.availability == Available);
        let mut missing = vec![];
        if let Some(i) = t2 {
            for component in &i.platform.t2.components {
                if component.present {
                    marks.t2_seen.insert(component.name.clone());
                }
            }
            let components = &i.platform.t2.components;
            for c in components
                .iter()
                .filter(|c| !c.present && marks.t2_seen.contains(&c.name))
            {
                missing.push(match &c.detail {
                    Some(detail) => format!("{} ({detail})", c.name),
                    None => c.name.clone(),
                });
            }
            for name in &marks.t2_seen {
                if !components.iter().any(|c| c.name == *name) {
                    missing.push(format!("{name} (not reported)"));
                }
            }
        }
        let kernel = t2
            .and_then(|i| i.platform.kernel.clone())
            .unwrap_or_else(|| "unknown".into());
        timed(
            self,
            out,
            format!("{prefix}t2:drivers"),
            t2.map(|_| (!missing.is_empty(), missing.is_empty())),
            (T2_HOLD_MS, T2_HOLD_MS),
            format!(
                "{label}T2 drivers missing on kernel {kernel}: {}",
                missing.join(", ")
            ),
        );

        // An applesmc chassis fan at 0 rpm while the CPU package is hot.
        let fans = input.and_then(|i| {
            let rpm: Vec<(&str, f64)> = i
                .platform
                .chassis_fans
                .iter()
                .filter_map(|f| Some((f.name.as_str(), f.metric.value?)))
                .collect();
            (!rpm.is_empty()).then_some((i.platform.cpu_package.value, rpm))
        });
        let (reading, summary) = match &fans {
            Some((cpu, rpm)) => {
                let stopped: Vec<&str> = rpm
                    .iter()
                    .filter(|(_, rpm)| *rpm <= 0.0)
                    .map(|(name, _)| *name)
                    .collect();
                let hot = cpu.is_some_and(|c| c >= FAN_HOT_C);
                (
                    Some((hot && !stopped.is_empty(), stopped.is_empty())),
                    format!(
                        "{label}{} at 0 rpm with the CPU package at {} C (at or above {FAN_HOT_C:.0} C for 4 samples); clears when every fan spins",
                        stopped.join(", "),
                        cpu.map_or("?".into(), |c| format!("{c:.0}"))
                    ),
                )
            }
            None => (None, String::new()),
        };
        timed(
            self,
            out,
            format!("{prefix}cooling:fan_stopped"),
            reading,
            (FAN_HOLD_MS, FAN_HOLD_MS),
            summary,
        );

        // Kernel OOM kills since the last live sample of the same boot.
        let key = format!("{prefix}kernel:oom");
        let oom = input.and_then(|i| {
            let o = &i.platform.oom_kills;
            let count = (o.availability == Available).then_some(o.count).flatten()?;
            Some((i.boot_id.clone()?, count, i.platform.observed_at_ms))
        });
        match oom {
            Some((boot_id, count, at)) => {
                let last_kill_ms = match &marks.oom {
                    // The first reading is a baseline: earlier kills never alert.
                    None => None,
                    Some(mark) if mark.boot_id == boot_id && count >= mark.count => {
                        if count > mark.count {
                            Some(at)
                        } else {
                            mark.last_kill_ms
                        }
                    }
                    Some(mark) if mark.boot_id == boot_id => mark.last_kill_ms,
                    // A new boot: any count is new kills since that boot.
                    Some(mark) => {
                        if count > 0 {
                            Some(at)
                        } else {
                            mark.last_kill_ms
                        }
                    }
                };
                marks.oom = Some(OomMark {
                    boot_id,
                    count,
                    last_kill_ms,
                });
                if last_kill_ms.is_some_and(|t| now.saturating_sub(t) < KERNEL_QUIET_MS) {
                    out.insert(
                        key,
                        Verdict::Fire(
                            AlertSeverity::Warning,
                            format!("{label}kernel OOM killer killed a process ({count} OOM kills this boot); clears after 30 min without another"),
                        ),
                    );
                }
            }
            None if self.alert_open(&key) => {
                out.insert(key, Verdict::Hold);
            }
            None => {}
        }

        // Failed systemd units; a unit someone disabled or masked is not expected to run.
        let units_prefix = format!("{prefix}systemd:failed:");
        let units = input.filter(|i| i.platform.units.availability == Available);
        let failed: BTreeSet<String> = units
            .map(|i| {
                i.platform
                    .units
                    .failed
                    .iter()
                    .filter(|u| {
                        !matches!(u.unit_file_state.as_deref(), Some("disabled" | "masked"))
                    })
                    .map(|u| format!("{units_prefix}{}", one_line(&u.name, 160)))
                    .collect()
            })
            .unwrap_or_default();
        if units.is_some() {
            // A unit that stopped failing before its minute starts that minute again.
            self.pending_since.retain(|key, _| {
                !key.starts_with(&units_prefix) || key.ends_with(":clear") || failed.contains(key)
            });
        }
        let open: Vec<String> = self
            .stored
            .active
            .iter()
            .filter(|o| o.key.starts_with(&units_prefix))
            .map(|o| o.key.clone())
            .collect();
        for key in failed
            .iter()
            .chain(open.iter().filter(|k| !failed.contains(*k)))
        {
            let unit = key[units_prefix.len()..].to_string();
            let failing = failed.contains(key);
            timed(
                self,
                out,
                key.clone(),
                units.map(|_| (failing, !failing)),
                (UNIT_FAILED_MS, UNIT_RECOVERED_MS),
                format!("{label}systemd unit {unit} failed"),
            );
        }

        // Kiosk liveness: browser, screen and a recent dashboard fetch.
        let kiosk = input.filter(|i| i.platform.kiosk.availability == Available);
        let (reading, summary) = match kiosk {
            Some(i) => {
                let k = &i.platform.kiosk;
                let age = i
                    .dashboard
                    .as_ref()
                    .filter(|d| d.availability == Available)
                    .map(|d| now.saturating_sub(d.last_refresh_ms.unwrap_or(d.tracking_since_ms)));
                let stale_fetch = age.map(|age| age >= KIOSK_REFRESH_MS);
                let mut problems = vec![];
                if k.browser_running == Some(false) {
                    problems.push("kiosk browser not running".to_string());
                }
                if k.screen_on == Some(false) {
                    problems.push(format!(
                        "screen off ({} {}, DPMS {}, backlight {})",
                        k.panel.as_deref().unwrap_or("panel"),
                        k.panel_status.as_deref().unwrap_or("unknown"),
                        k.panel_dpms.as_deref().unwrap_or("unknown"),
                        k.backlight_percent
                            .map_or("unknown".into(), |p| format!("{p:.0}%"))
                    ));
                }
                if let (Some(true), Some(age)) = (stale_fetch, age) {
                    problems.push(format!("no dashboard fetch for {}", duration(age)));
                }
                let clear = k.browser_running == Some(true)
                    && k.screen_on == Some(true)
                    && stale_fetch == Some(false);
                (
                    Some((!problems.is_empty(), clear)),
                    format!("{label}{}", problems.join("; ")),
                )
            }
            None => (None, String::new()),
        };
        timed(
            self,
            out,
            format!("{prefix}kiosk:liveness"),
            reading,
            (KIOSK_HOLD_MS, KIOSK_HOLD_MS),
            summary,
        );

        if format!("{marks:?}") != before {
            self.stored.platform.insert(id.into(), marks);
            self.dirty = true;
        }
    }
    fn network_findings(&self, now: i64, input: &NetworkAlertInput) -> Findings {
        let mut out = Findings::new();
        if let Some(event) = &input.open_event
            && let LinkState::Down { layer } = event.state
            && let Some(cause) = match layer {
                Layer::Lan => Some("gateway unreachable"),
                Layer::Wan => Some("ISP outage, every wan target lost"),
                Layer::Dns => Some("name resolution failing"),
                // v1 has no tailnet alert.
                Layer::Tailnet => None,
            }
        {
            let open_ms = now - event.started_ms;
            let verdict = if open_ms >= NETWORK_DOWN_MS {
                Verdict::Fire(
                    AlertSeverity::Critical,
                    format!(
                        "network {} down for {}: {cause}; {}",
                        layer.as_str(),
                        duration(open_ms),
                        network_peaks(event)
                    ),
                )
            } else {
                Verdict::Hold
            };
            out.insert(format!("network:{}_down", layer.as_str()), verdict);
        }
        self.speed_findings(&mut out, input);
        out
    }
    fn speed_findings(&self, out: &mut Findings, input: &NetworkAlertInput) {
        let floor = self.config.network_throughput_low_bps;
        let low = |t: &NetworkSpeedTest| {
            t.download_bps.is_some_and(|bps| bps < floor)
                || t.upload_bps.is_some_and(|bps| bps < floor)
        };
        let ok = &input.recent_ok_tests;
        if ok.len() >= NETWORK_SPEED_TESTS && ok[..NETWORK_SPEED_TESTS].iter().all(low) {
            let tests = &ok[..NETWORK_SPEED_TESTS];
            out.insert(
                "network:throughput_low".into(),
                Verdict::Fire(
                    AlertSeverity::Warning,
                    format!(
                        "network throughput below {} Mb/s in the last {NETWORK_SPEED_TESTS} ok speed tests: download {} Mb/s; upload {} Mb/s",
                        floor / 1_000_000,
                        mbps(tests, |t| t.download_bps),
                        mbps(tests, |t| t.upload_bps)
                    ),
                ),
            );
        } else if ok.first().is_some_and(low) {
            // Only an ok test at or above the floor both ways proves the link recovered.
            out.insert("network:throughput_low".into(), Verdict::Hold);
        }
        let failing = |t: &NetworkSpeedTest| t.outcome != NetworkSpeedOutcome::Ok;
        let recent = &input.recent_tests;
        if recent.len() >= NETWORK_SPEED_TESTS && recent[..NETWORK_SPEED_TESTS].iter().all(failing)
        {
            let outcomes: Vec<_> = recent[..NETWORK_SPEED_TESTS]
                .iter()
                .map(|t| match &t.error {
                    Some(error) => format!("failed: {}", one_line(error, 100)),
                    None => "timeout".into(),
                })
                .collect();
            out.insert(
                "network:speedtest_failing".into(),
                Verdict::Fire(
                    AlertSeverity::Warning,
                    format!(
                        "network speed test failing: the last {NETWORK_SPEED_TESTS} tests did not finish: {}",
                        outcomes.join("; ")
                    ),
                ),
            );
        } else if recent.first().is_some_and(failing) {
            out.insert("network:speedtest_failing".into(), Verdict::Hold);
        }
    }
    fn findings(&mut self, source: &str, now: i64, signals: &Signals) -> Option<Findings> {
        let mut out = Findings::new();
        match source {
            "ci" => {
                let input = signals.ci.as_ref()?;
                out = ci_findings(now, input);
            }
            "network" => {
                out = self.network_findings(now, signals.network.as_ref()?);
            }
            "devices" => {
                let input = signals.devices.as_ref()?;
                out = self.device_findings(now, "devices:", "", false, input);
                for (id, input) in &signals.remote_devices {
                    let offline = signals.fleet_discovered
                        && signals.fleet.as_ref().is_some_and(|fleet| {
                            fleet
                                .nodes
                                .iter()
                                .any(|node| node.name == *id && !node.online)
                        });
                    if id == crate::macos::DEVICE_ID {
                        let live = input.macos.as_ref().filter(|_| !offline);
                        if let Some(verdict) = self.mac_low_disk(now, live) {
                            out.insert(MAC_LOW_DISK.into(), verdict);
                        }
                        continue;
                    }
                    let findings = self.device_findings(
                        now,
                        &format!("devices:{id}:"),
                        &format!("{id}: "),
                        offline,
                        input,
                    );
                    out.extend(findings);
                }
                let kvm_offline = signals.fleet_discovered
                    && signals.fleet.as_ref().is_some_and(|fleet| {
                        fleet
                            .nodes
                            .iter()
                            .any(|node| node.name == crate::kvm::DEVICE_ID && !node.online)
                    });
                self.kvm_findings(&mut out, signals.kvm.as_ref().filter(|_| !kvm_offline));
            }
            "ups" => {
                let read = signals.ups.as_ref()?;
                // One 60s grace period measured from the last good read, not two holds.
                if now - read.last_success_ms >= 60_000 {
                    out.insert("ups:comms_lost".into(), Verdict::Fire(
                        AlertSeverity::Warning, "UPS comms lost: no successful read for 60 s; charge unknown, runtime unknown, load unknown, input unknown".into()));
                }
                let Some(sample) = read.current.as_ref().filter(|s| now - s.ts_ms <= 20_000) else {
                    self.pending_since.remove("ups:on_battery");
                    // An unreadable source cannot prove a battery condition has cleared.
                    for open in &self.stored.active {
                        if open.key.starts_with("ups:") {
                            out.entry(open.key.clone()).or_insert(Verdict::Hold);
                        }
                    }
                    return Some(out);
                };
                let detail = ups_detail(sample);
                let thresholds = format!(
                    "shutdown thresholds: charge {}, runtime {}",
                    reading(sample.charge_low_percent, "%"),
                    reading(sample.runtime_low_s, " s")
                );
                match sample.on_battery {
                    Some(true) => {
                        self.pending_since
                            .entry("ups:on_battery".into())
                            .or_insert(sample.ts_ms);
                        let verdict = if self.held("ups:on_battery", now, 30_000) {
                            Verdict::Fire(
                                AlertSeverity::Warning,
                                format!("UPS on battery: {detail}; {thresholds}"),
                            )
                        } else {
                            Verdict::Hold
                        };
                        out.insert("ups:on_battery".into(), verdict);
                    }
                    Some(false) if sample.on_line == Some(true) => {
                        self.pending_since.remove("ups:on_battery");
                    }
                    _ => {
                        self.pending_since.remove("ups:on_battery");
                        out.insert("ups:on_battery".into(), Verdict::Hold);
                    }
                }
                let low_charge = sample
                    .charge_percent
                    .map(|c| c <= sample.charge_warning_percent.unwrap_or(20.0));
                for (key, active, severity, text) in [
                    (
                        "ups:low_battery",
                        if sample.low_battery == Some(true) || low_charge == Some(true) {
                            Some(true)
                        } else if sample.low_battery == Some(false) && low_charge == Some(false) {
                            Some(false)
                        } else {
                            None
                        },
                        AlertSeverity::Critical,
                        format!("UPS low battery: {detail}; {thresholds}"),
                    ),
                    (
                        "ups:replace_battery",
                        sample.replace_battery,
                        AlertSeverity::Warning,
                        format!("UPS replace battery: {detail}"),
                    ),
                ] {
                    match active {
                        Some(true) => {
                            out.insert(key.into(), Verdict::Fire(severity, text));
                        }
                        None => {
                            out.insert(key.into(), Verdict::Hold);
                        }
                        Some(false) => (),
                    }
                }
                // CyberPower cps-hid.c uses test_read_info from usbhid-ups.c:
                // https://github.com/networkupstools/nut/blob/v2.8.4/drivers/usbhid-ups.c
                // 1: Done and passed; 2: Done and warning; 3: Done and error;
                // 4: Aborted; 5: In progress; 6: No test initiated; 7: Test scheduled.
                if let Some(result) = sample
                    .test_result
                    .as_ref()
                    .filter(|result| !matches!(result.as_str(), "In progress" | "Test scheduled"))
                {
                    let changed = self
                        .stored
                        .ups_test_result
                        .as_ref()
                        .is_some_and(|old| old != result);
                    if self.stored.ups_test_result.as_ref() != Some(result) {
                        self.stored.ups_test_result = Some(result.clone());
                        self.dirty = true;
                    }
                    let key = format!("ups:self_test:{}", one_line(result, 160));
                    if !matches!(result.as_str(), "No test initiated" | "Done and passed") {
                        if changed {
                            out.insert(key, Verdict::Fire(AlertSeverity::Warning, format!("UPS self-test failed: {}; {detail}; this is the replace-battery signal on NUT 2.8.4 (CyberPower RB reporting requires NUT >= 2.8.5)", one_line(result, 160))));
                        } else {
                            out.insert(key, Verdict::Hold);
                        }
                    }
                } else {
                    for open in &self.stored.active {
                        if open.key.starts_with("ups:self_test:") {
                            out.insert(open.key.clone(), Verdict::Hold);
                        }
                    }
                }
            }
            "node" => {
                let fleet = signals
                    .fleet
                    .as_ref()
                    .filter(|_| signals.fleet_discovered)?;
                for node in &fleet.nodes {
                    let key = format!("node:{}", node.name);
                    if node.online {
                        self.pending_since.remove(&key);
                    } else if self.held(&key, now, NODE_OFFLINE_MS) {
                        let summary = format!("{} offline for more than 5 min", node.name);
                        // A satellite being off is expected: note it once, no recovery post.
                        let severity = if node.satellite {
                            AlertSeverity::Info
                        } else {
                            AlertSeverity::Critical
                        };
                        out.insert(key, Verdict::Fire(severity, summary));
                    } else {
                        out.insert(key, Verdict::Hold);
                    }
                }
            }
            "service" => {
                let fleet = signals.fleet.as_ref()?;
                // Count collector checks, not engine ticks.
                let fresh = fleet.generated_at_ms != self.fleet_seen_ms;
                self.fleet_seen_ms = fleet.generated_at_ms;
                let mut seen = BTreeSet::new();
                for node in &fleet.nodes {
                    // The node alert covers services on a node Tailscale reports offline.
                    let offline = signals.fleet_discovered && !node.online;
                    for service in &node.services {
                        let key = format!("service:{}/{}", node.name, service.name);
                        seen.insert(key.clone());
                        if service.ok {
                            self.failures.remove(&key);
                            continue;
                        }
                        if offline {
                            out.insert(key, Verdict::Hold);
                            continue;
                        }
                        let count = self.failures.entry(key.clone()).or_default();
                        if fresh {
                            *count += 1;
                        }
                        let verdict = if *count >= SERVICE_FAILURES {
                            let detail = service.detail.as_deref().unwrap_or("check failed");
                            Verdict::Fire(
                                AlertSeverity::Warning,
                                format!(
                                    "{}/{} failing for {count} consecutive checks: {}",
                                    node.name,
                                    service.name,
                                    one_line(detail, 160)
                                ),
                            )
                        } else {
                            Verdict::Hold
                        };
                        out.insert(key, verdict);
                    }
                }
                self.failures.retain(|key, _| seen.contains(key));
            }
            "gpu" => out = self.gpu_findings(now, signals)?,
            "kernel" => out = self.kernel_findings(now, signals.kernel.as_ref()?),
            "systemd" => {
                let input = signals
                    .systemd
                    .as_ref()
                    .filter(|input| (0..=UNIT_STALE_MS).contains(&(now - input.observed_at_ms)))?;
                out = self.unit_findings(now, input);
            }
            "meter" => {
                let at = signals.meter_synced_at_ms?;
                if now - at > METER_GAP_MS {
                    let summary = format!(
                        "meter sync gap: no successful sync for {}",
                        duration(now - at)
                    );
                    out.insert(
                        "meter:sync".into(),
                        Verdict::Fire(AlertSeverity::Warning, summary),
                    );
                }
            }
            "retention" => {
                for (side, read) in &signals.retention {
                    let key = format!("retention:{side}");
                    let Some(retention) = read else {
                        if self.alert_open(&key) {
                            out.insert(key, Verdict::Hold);
                        }
                        continue;
                    };
                    if let Some(since) = retention
                        .skipped_since_ms
                        .filter(|since| now - since >= RETENTION_SKIP_MS)
                    {
                        let summary = format!(
                            "{side} request retention not pruning for {} ({}): {}",
                            duration(now - since),
                            retention.status,
                            one_line(retention.detail.as_deref().unwrap_or("no detail"), 200)
                        );
                        out.insert(key, Verdict::Fire(AlertSeverity::Warning, summary));
                    }
                }
            }
            "pricing" => {
                for (family, model) in signals.pricing_pending.as_ref()? {
                    let summary = format!(
                        "pricing.changed: new {family} reference model pending: {model} (confirm on the dashboard)"
                    );
                    out.insert(
                        format!("pricing:{family}:{model}"),
                        Verdict::Fire(AlertSeverity::Info, summary),
                    );
                }
            }
            "backup" => {
                let entries = signals.backup.as_ref().filter(|e| !e.is_empty())?;
                let mut problems = vec![];
                for entry in entries {
                    let running = matches!(
                        entry.error.as_deref(),
                        Some("Peer push pending" | "Retention pending" | "Off-site push pending")
                    ) && entry
                        .last_attempt_ms
                        .is_some_and(|at| now - at < BACKUP_RUN_MS);
                    let (success, description) = if entry.name == "r2" {
                        (entry.recovery_point_ms, "recovery point")
                    } else {
                        (entry.last_success_ms, "last succeeded")
                    };
                    if let Some(error) = entry.error.as_deref().filter(|_| !running) {
                        problems.push(format!("{} failed: {}", entry.name, one_line(error, 120)));
                    } else if let Some(at) = success {
                        if now - at > BACKUP_STALE_MS {
                            // A recovery point is never newer than its push, so a push
                            // older than 26 h always lands here too.
                            let push = entry
                                .last_success_ms
                                .filter(|_| entry.name == "r2")
                                .map(|push| {
                                    format!(" (last successful push {} ago)", duration(now - push))
                                })
                                .unwrap_or_default();
                            problems.push(format!(
                                "{} {} {} ago{push}",
                                entry.name,
                                description,
                                duration(now - at)
                            ));
                        }
                    } else if !running && entry.error.is_none() {
                        problems.push(if entry.name == "r2" {
                            "r2 has no successful recovery point".into()
                        } else {
                            format!("{} has never succeeded", entry.name)
                        });
                    }
                }
                if !problems.is_empty() {
                    out.insert(
                        "backup:status".into(),
                        Verdict::Fire(
                            AlertSeverity::Warning,
                            format!("backup: {}", problems.join("; ")),
                        ),
                    );
                }
            }
            "deploy" => {
                let status = signals.deploy.as_ref()?;
                let short = |sha: &str| sha[..7].to_owned();
                if now - status.checked_at_ms > DEPLOY_STALE_MS {
                    out.insert(
                        "deploy:stale".into(),
                        Verdict::Fire(
                            AlertSeverity::Warning,
                            format!(
                                "auto-deploy has not checked main for {}",
                                duration(now - status.checked_at_ms)
                            ),
                        ),
                    );
                }
                // Whoever pushed usually fixes a red main within minutes; only one that
                // stays red for 30 min is worth Devon's attention.
                if status.ci != DeployCi::Failure {
                    self.pending_since.remove("deploy:main_red");
                } else if self.held("deploy:main_red", now, DEPLOY_RED_MS) {
                    out.insert(
                        "deploy:main_red".into(),
                        Verdict::Fire(
                            AlertSeverity::Warning,
                            format!(
                                "main {} failed CI; auto-deploy is holding the running build",
                                short(&status.main_sha)
                            ),
                        ),
                    );
                } else {
                    out.insert("deploy:main_red".into(), Verdict::Hold);
                }
                if let Some(failure) = &status.failure {
                    let action = if failure.components.is_empty() {
                        "failed".into()
                    } else {
                        format!("rolled back {}", failure.components.join(", "))
                    };
                    out.insert(
                        "deploy:failed".into(),
                        Verdict::Fire(
                            AlertSeverity::Warning,
                            format!(
                                "auto-deploy of {} {action}: {}",
                                short(&failure.sha),
                                one_line(&failure.detail, 200)
                            ),
                        ),
                    );
                }
            }
            "clock" => {
                if !signals.clock_synchronized? {
                    out.insert(
                        "clock:ntp".into(),
                        Verdict::Fire(
                            AlertSeverity::Warning,
                            "factory-gpu clock not NTP-synchronized; pricing refreshes and data writes paused".into(),
                        ),
                    );
                }
            }
            _ => unreachable!("unknown alert source"),
        }
        Some(out)
    }
    fn reconcile(&mut self, source: &str, now: i64, findings: Findings, signals: &Signals) {
        let prefix = format!("{source}:");
        let (clear, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.stored.active)
            .into_iter()
            .partition(|open| open.key.starts_with(&prefix) && !findings.contains_key(&open.key));
        self.stored.active = keep;
        for open in clear {
            self.clear(open, now);
        }
        for (key, verdict) in findings {
            if let Verdict::Fire(severity, summary) = verdict
                && !self.stored.active.iter().any(|open| open.key == key)
            {
                tracing::info!(%key, ?severity, %summary, posting = self.config.token.is_some(), "alert opened");
                let ups = key.starts_with("ups:").then(|| {
                    let mut outage = UpsOutage {
                        started_ms: self.pending_since.get(&key).copied().unwrap_or(now),
                        ..Default::default()
                    };
                    if let Some(sample) = signals.ups.as_ref().and_then(|u| u.current.as_ref()) {
                        outage.observe(sample.charge_percent, sample.runtime_s);
                    }
                    outage
                });
                self.stored.active.push(Open {
                    ups,
                    links: opening_links(&key, signals),
                    children: vec![],
                    key,
                    severity,
                    summary,
                    opened_at_ms: now,
                    slack_ts: None,
                    attempts: 0,
                    next_post_ms: now,
                });
                self.dirty = true;
            }
        }
    }
    fn clear(&mut self, open: Open, now: i64) {
        tracing::info!(key = %open.key, summary = %open.summary, "alert cleared");
        if let Some(ts) = &open.slack_ts {
            let elapsed = messages::elapsed(
                now - open
                    .ups
                    .as_ref()
                    .map_or(open.opened_at_ms, |outage| outage.started_ms),
            );
            let mut facts = vec![];
            if let Some(outage) = &open.ups {
                facts.push(("Lowest charge", reading(outage.min_charge, "%")));
                facts.push((
                    "Lowest runtime",
                    outage
                        .min_runtime
                        .map_or_else(|| "unknown".into(), messages::runtime),
                ));
                if outage.restarted {
                    facts.push((
                        "Outage ended by",
                        "the factory shutting down during the outage (UPS history end_reason=restart)"
                            .into(),
                    ));
                }
            }
            let (reply, update) = resolution(&self.config, &open, now, &elapsed, &facts, ts);
            if let Some(reply) = reply {
                self.queue(&open.key, ts, reply, false, now);
            }
            self.queue(&open.key, ts, update, true, now);
        }
        self.stored.recent.insert(
            0,
            ClearedAlert {
                key: open.key,
                severity: open.severity,
                summary: open.summary,
                opened_at_ms: open.opened_at_ms,
                cleared_at_ms: now,
            },
        );
        self.stored.recent.truncate(RECENT);
        self.dirty = true;
    }

    fn queue(&mut self, key: &str, ts: &str, payload: serde_json::Value, update: bool, now: i64) {
        self.stored.outbox.push(Recovery {
            key: key.into(),
            thread_ts: Some(ts.into()),
            text: payload["text"].as_str().unwrap().into(),
            attempts: 0,
            next_post_ms: now,
            update,
            payload: Some(payload),
        });
    }
    /// Posts due openings and recoveries. Without a token nothing is ever posted.
    ///
    /// Each Slack result is persisted before the next network await, so a
    /// shutdown or abort mid-delivery can never forget an acknowledged `ts`
    /// (which would repost the opening or orphan its recovery).
    async fn deliver(&mut self, now: i64) {
        let Some(token) = self.config.token.clone() else {
            return;
        };
        let keys: BTreeSet<String> = self.stored.active.iter().map(|o| o.key.clone()).collect();
        for index in 0..self.stored.active.len() {
            let open = &self.stored.active[index];
            if open.slack_ts.is_some()
                || open.next_post_ms > now
                || messages::parent_of(&open.key, |key| keys.contains(key)).is_some()
            {
                continue;
            }
            let payload = opening(&self.config, open, &open.children);
            let result = send(&self.client, &self.config, &token, false, &payload).await;
            let open = &mut self.stored.active[index];
            match result {
                Ok(ts) => open.slack_ts = Some(ts),
                Err(error) => {
                    open.attempts += 1;
                    open.next_post_ms = now + backoff(open.attempts);
                    tracing::warn!(key = %open.key, %error, attempts = open.attempts, "Slack alert post failed; will retry");
                }
            }
            self.dirty = true;
            self.persist();
            if self.dirty {
                return;
            }
        }
        // Deliver all replies before parent edits, including when an edit is retrying.
        self.stored.outbox.sort_by_key(|item| item.update);
        let mut index = 0;
        while index < self.stored.outbox.len() {
            let recovery = &self.stored.outbox[index];
            if recovery.next_post_ms > now {
                index += 1;
                continue;
            }
            let result = send(
                &self.client,
                &self.config,
                &token,
                recovery.update,
                recovery.payload.as_ref().expect("outbox upgraded on load"),
            )
            .await;
            let recovery = &mut self.stored.outbox[index];
            match result {
                Ok(_) => {
                    self.stored.outbox.remove(index);
                }
                Err(error) => {
                    recovery.attempts += 1;
                    if recovery.thread_ts.is_some() && recovery.attempts >= MAX_RECOVERY_ATTEMPTS {
                        tracing::error!(key = %recovery.key, %error, "Slack recovery post failed; giving up");
                        self.stored.outbox.remove(index);
                    } else {
                        tracing::warn!(key = %recovery.key, %error, attempts = recovery.attempts, "Slack recovery post failed; will retry");
                        recovery.next_post_ms = now + backoff(recovery.attempts);
                        index += 1;
                    }
                }
            }
            self.dirty = true;
            self.persist();
            if self.dirty {
                return;
            }
        }
    }
    fn persist(&mut self) {
        if !self.dirty {
            return;
        }
        let Some(path) = &self.config.state_path else {
            self.dirty = false;
            return;
        };
        let bytes = serde_json::to_vec_pretty(&self.stored).expect("alert state JSON");
        match write_atomic(path, &bytes) {
            Ok(()) => self.dirty = false,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "alert state write failed; will retry")
            }
        }
    }
}

/// Shared handle: the collector task owns the engine; `/v1/alerts` reads the view.
pub struct Alerting {
    view: tokio::sync::RwLock<Alerts>,
    engine: std::sync::Mutex<Option<Engine>>,
}
impl Alerting {
    pub fn new(config: Config) -> Self {
        let engine = Engine::load(config);
        Self {
            view: tokio::sync::RwLock::new(engine.view()),
            engine: std::sync::Mutex::new(Some(engine)),
        }
    }
    pub async fn view(&self) -> Alerts {
        self.view.read().await.clone()
    }
}

fn parse_backup(bytes: &[u8]) -> Option<Vec<BackupEntry>> {
    let map: BTreeMap<String, serde_json::Value> = serde_json::from_slice(bytes).ok()?;
    map.into_iter()
        .map(|(name, entry)| {
            entry.is_object().then(|| BackupEntry {
                name,
                last_success_ms: entry["last_success_ms"].as_i64(),
                last_attempt_ms: entry["last_attempt_ms"].as_i64(),
                recovery_point_ms: entry["recovery_point_ms"].as_i64(),
                error: entry["error"].as_str().map(str::to_owned),
            })
        })
        .collect()
}

/// Strict: any other shape (missing field, short SHA, unknown CI value or component) is None.
fn parse_deploy(bytes: &[u8]) -> Option<DeployStatus> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let sha = |v: &serde_json::Value| {
        v.as_str()
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
    };
    let failure = match value.get("deploy_failure")? {
        serde_json::Value::Null => None,
        failure => Some(DeployFailure {
            sha: sha(failure.get("sha")?)?,
            components: failure
                .get("components")?
                .as_array()?
                .iter()
                .map(|c| {
                    c.as_str()
                        .filter(|c| ["meter", "factory-api", "kiosk"].contains(c))
                        .map(str::to_owned)
                })
                .collect::<Option<_>>()?,
            detail: failure.get("detail")?.as_str()?.to_owned(),
        }),
    };
    Some(DeployStatus {
        checked_at_ms: value.get("checked_at_ms")?.as_i64()?,
        main_sha: sha(value.get("main_sha")?)?,
        ci: match value.get("ci")?.as_str()? {
            "success" => DeployCi::Success,
            "pending" => DeployCi::Pending,
            "failure" => DeployCi::Failure,
            _ => return None,
        },
        failure,
    })
}

async fn read_capped(path: &Path) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await.ok()?;
    let mut bytes = vec![];
    file.take(1_000_001).read_to_end(&mut bytes).await.ok()?;
    (bytes.len() <= 1_000_000).then_some(bytes)
}

impl AppState {
    pub async fn alert_signals(&self) -> Signals {
        let fleet = self.fleet.read().await.clone();
        let backup = async { parse_backup(&read_capped(&self.backup_status).await?) };
        let deploy = async { parse_deploy(&read_capped(&self.deploy_status).await?) };
        let clock = async {
            match fleet::command("timedatectl", &["show", "-p", "NTPSynchronized", "--value"])
                .await
                .ok()?
                .trim()
            {
                "yes" => Some(true),
                "no" => Some(false),
                _ => None,
            }
        };
        let pricing = async {
            let pricing = self.pricing().await.ok()?;
            Some(
                pricing
                    .families
                    .into_iter()
                    .filter_map(|f| f.pending.map(|p| (f.family, p.model_id)))
                    .collect(),
            )
        };
        let network = async {
            self.db
                .requests
                .read(&self.query_scope, |db| {
                    crate::network_history::alert_input(db, crate::network::DEVICE_ID)
                })
                .await
                .ok()
        };
        let meter_retention = async {
            let health: serde_json::Value = self.get("/meter/health").await.ok()?;
            serde_json::from_value(health["maintenance"]["retention"].clone()).ok()
        };
        let gpu_health = async {
            let (details, history) = tokio::join!(
                self.get::<shared::GpuDetailsResponse>("/meter/gpu/details"),
                self.get::<Vec<shared::GpuDetail>>("/meter/gpu/details/history?range=1h"),
            );
            Some(GpuHealth {
                status: details.ok()?.status,
                slowdown: crate::gpu::slowdown(&history.ok()?, now_ms()),
            })
        };
        let (
            backup,
            deploy,
            clock_synchronized,
            pricing_pending,
            network,
            meter_retention,
            gpu_health,
        ) = tokio::join!(
            backup,
            deploy,
            clock,
            pricing,
            network,
            meter_retention,
            gpu_health
        );
        let ups = Some(self.ups_latest.read().await.clone());
        let gpu = *self.gpu_latest.lock().expect("GPU sample lock");
        let systemd = self.host_unit_alert_input().map(|mut input| {
            input.covered = self
                .config
                .nodes
                .iter()
                .filter(|node| node.name == crate::devices::DEVICE_ID)
                .flat_map(|node| &node.services)
                .filter_map(|service| match service.kind {
                    crate::types::ServiceKind::Systemd => Some(service.target.clone()),
                    _ => service.unit.clone(),
                })
                .map(|unit| {
                    if unit.contains('.') {
                        unit
                    } else {
                        format!("{unit}.service")
                    }
                })
                .collect();
            input
        });
        Signals {
            fleet: (fleet.generated_at_ms != 0).then_some(fleet),
            fleet_discovered: self.fleet_discovered.load(Ordering::Acquire),
            gpu,
            gpu_health,
            meter_synced_at_ms: Some(self.meter_synced_at_ms.load(Ordering::Acquire)),
            pricing_pending,
            backup: Some(
                backup
                    .filter(|entries| !entries.is_empty())
                    .unwrap_or_else(|| {
                        vec![BackupEntry {
                            name: "status".into(),
                            last_success_ms: None,
                            last_attempt_ms: None,
                            recovery_point_ms: None,
                            error: Some("Backup status unavailable or unreadable".into()),
                        }]
                    }),
            ),
            deploy,
            clock_synchronized,
            ups,
            ups_events: vec![],
            network,
            retention: vec![("api", Some(self.retention())), ("meter", meter_retention)],
            systemd,
            ..Signals::default()
        }
    }
    pub(crate) fn start_alerts(&self) -> Option<tokio::task::JoinHandle<()>> {
        let mut engine = self
            .alerts
            .engine
            .lock()
            .expect("alert engine lock")
            .take()?;
        let mut state = self.clone();
        Some(tokio::spawn(async move {
            // UPS and device snapshots refresh each tick; other sources keep their 30s cadence.
            let ups_interval = Duration::from_secs(10);
            let mut timer =
                tokio::time::interval_at(tokio::time::Instant::now() + ups_interval, ups_interval);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut signals = Signals::default();
            let mut next_collection = 0;
            let mut xid_error = None::<String>;
            let mut kernel_error = None::<String>;
            loop {
                tokio::select! { biased;
                    _ = state.shutdown.cancelled() => break,
                    _ = state.ups_changed.notified() => (),
                    _ = timer.tick() => (),
                }
                state.query_scope = factory_db::Scope::default();
                let work = async {
                    if now_ms() >= next_collection {
                        signals = state.alert_signals().await;
                        let after = engine.xid_cursor();
                        let read = crate::gpu::read_xid(BOOT_ID_PATH, after.as_ref()).await;
                        let error = read.as_ref().err().map(|e| format!("{e:#}"));
                        if error != xid_error {
                            match &error {
                                Some(error) => {
                                    tracing::warn!(%error, "kernel Xid lines unreadable; gpu:xid holds")
                                }
                                None => tracing::info!("kernel Xid lines readable"),
                            }
                            xid_error = error;
                        }
                        signals.xid = read.ok();
                        let after = engine.kernel_cursor();
                        let read =
                            crate::host::read_kernel_events(BOOT_ID_PATH, after.as_ref()).await;
                        let error = read.as_ref().err().map(|e| format!("{e:#}"));
                        if error != kernel_error {
                            match &error {
                                Some(error) => {
                                    tracing::warn!(%error, "kernel OOM/hardware lines unreadable; kernel alerts hold")
                                }
                                None => tracing::info!("kernel OOM/hardware lines readable"),
                            }
                            kernel_error = error;
                        }
                        signals.kernel = read.ok();
                        next_collection = now_ms() + INTERVAL.as_millis() as i64;
                    }
                    signals.ups = Some(state.ups_latest.read().await.clone());
                    signals.ups_events.clear();
                    if let Some(since) = engine
                        .stored
                        .active
                        .iter()
                        .filter(|a| a.key == "ups:on_battery")
                        .map(|a| {
                            a.ups
                                .as_ref()
                                .map_or(a.opened_at_ms - 30_000, |u| u.started_ms)
                        })
                        .min()
                    {
                        match state
                            .db
                            .requests
                            .read(&state.query_scope, move |db| {
                                crate::ups_history::alert_events(db, since)
                            })
                            .await
                        {
                            Ok(events) => signals.ups_events = events,
                            Err(error) => {
                                tracing::warn!(%error, "UPS recovery history unavailable; holding battery alert");
                                if let Some(read) = &mut signals.ups {
                                    read.current = None;
                                }
                            }
                        }
                    }
                    let now = now_ms();
                    signals.devices = Some(
                        state
                            .devices_latest
                            .read()
                            .await
                            .clone()
                            .unwrap_or_else(|| crate::devices::unavailable(now))
                            .alert_input(now),
                    );
                    signals.remote_devices = state.remote_alert_inputs(now).await;
                    signals.kvm = state.kvm_alert_input(now);
                    signals.ci = state.ci_alert_input(now);
                    engine.tick(now, &signals).await;
                    *state.alerts.view.write().await = engine.view();
                };
                // Shutdown (and main's abort) may drop `work` mid-post: every acknowledged
                // Slack result is already on disk, so a restart neither reposts nor orphans it.
                tokio::select! { biased;
                    _ = state.shutdown.cancelled() => break,
                    _ = work => (),
                }
            }
        }))
    }
}

/// One-time live check: a neutral opening, resolved reply and parent update.
pub async fn send_test(config: &Config) -> Result<String> {
    let token = config
        .token
        .as_ref()
        .context("no Slack token in $CREDENTIALS_DIRECTORY/slack-bot-token")?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let now = now_ms();
    let mut message = Message::new(
        "factory-api alert test",
        "A test from factory-gpu; nothing is wrong.",
    );
    message.field("Sent from", "factory-gpu");
    let payload = message.opening(&config.channel, "test", now, Status::Info);
    let ts = send(&client, config, token, false, &payload).await?;
    let elapsed = messages::elapsed(0);
    let mut reply = Message::recovery(&config.channel, "test", now, &elapsed, &[]);
    reply["thread_ts"] = ts.clone().into();
    send(&client, config, token, false, &reply).await?;
    let mut update = message.resolved(&config.channel, "test", now, now, &elapsed, false);
    update["ts"] = ts.clone().into();
    send(&client, config, token, true, &update).await?;
    Ok(ts)
}

/// The CI alerts from one fresh snapshot: each holds while its part was not read freshly.
fn ci_findings(now: i64, input: &crate::ci::AlertInput) -> Findings {
    let mut out = Findings::new();
    let hold = |out: &mut Findings, key: &str| {
        out.insert(key.into(), Verdict::Hold);
    };
    match &input.stuck {
        None => hold(&mut out, CI_STUCK),
        Some(stuck) if !stuck.is_empty() => {
            let jobs = stuck
                .iter()
                .take(3)
                .map(|job| {
                    format!(
                        "{} · {} / {} ({} min; idle: {})",
                        job.repo,
                        job.workflow.as_deref().unwrap_or("?"),
                        job.name.as_deref().unwrap_or("?"),
                        minutes(job.wait_ms),
                        job.idle_candidates.join(", ")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            let more = stuck.len().saturating_sub(3);
            out.insert(
                CI_STUCK.into(),
                Verdict::Fire(
                    AlertSeverity::Warning,
                    format!(
                        "{} CI job{} queued over {} min while a matching self-hosted runner is online and idle: {jobs}{}",
                        stuck.len(),
                        if stuck.len() == 1 { "" } else { "s" },
                        crate::ci::STUCK_MS / 60_000,
                        if more > 0 { format!("; {more} more") } else { String::new() }
                    ),
                ),
            );
        }
        Some(_) => {}
    }
    let long = |since: Option<i64>| since.filter(|at| now - at >= crate::ci::SHORT_MS);
    match &input.fleet {
        None => {
            hold(&mut out, CI_LINUX_SLOTS);
            hold(&mut out, CI_MAC_OFFLINE);
        }
        Some(fleet) => {
            if let Some(since) = long(fleet.linux_short_since_ms) {
                let offline = fleet
                    .linux
                    .iter()
                    .filter(|slot| slot.state == "offline")
                    .map(|slot| format!("slot {}", slot.slot))
                    .collect::<Vec<_>>();
                out.insert(
                    CI_LINUX_SLOTS.into(),
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        format!(
                            "{} of {} Linux runner slots online on factory-gpu for {} min{}",
                            fleet.linux_online,
                            fleet.linux.len(),
                            minutes(now - since),
                            if offline.is_empty() {
                                String::new()
                            } else {
                                format!(" (offline: {})", offline.join(", "))
                            }
                        ),
                    ),
                );
            }
            if let Some(since) = long(fleet.mac_none_since_ms) {
                out.insert(
                    CI_MAC_OFFLINE.into(),
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        format!(
                            "No Mac mini CI runner online for {} min ({}); iPhone jobs wait for black-mac or queue",
                            minutes(now - since),
                            if fleet.mac.is_empty() {
                                "none registered".to_string()
                            } else {
                                fleet.mac.iter().map(|slot| slot.slot.as_str()).collect::<Vec<_>>().join(", ")
                                    + " offline"
                            }
                        ),
                    ),
                );
            }
        }
    }
    match &input.fallback {
        None => {
            hold(&mut out, CI_FALLBACK_ACTIVE);
            hold(&mut out, CI_FALLBACK_CHECK);
        }
        Some(fallback) => {
            if fallback.state == "active" {
                out.insert(
                    CI_FALLBACK_ACTIVE.into(),
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        format!(
                            "CI fallback active: no factory-linux runner was online, so {} managed repositor{} run Linux jobs on GitHub-hosted runners until factory-gpu's runners return",
                            fallback.switched_to_hosted.unwrap_or(0),
                            if fallback.switched_to_hosted == Some(1) { "y" } else { "ies" }
                        ),
                    ),
                );
            }
            if fallback.check_failing {
                out.insert(
                    CI_FALLBACK_CHECK.into(),
                    Verdict::Fire(
                        AlertSeverity::Warning,
                        match (&fallback.last_check_error, fallback.last_check_at_ms) {
                            (Some(error), _) => {
                                format!("CI fallback check failing: {}", one_line(error, 200))
                            }
                            (None, Some(at)) => format!(
                                "CI fallback last checked {} min ago (it checks every 5 min)",
                                minutes(now - at)
                            ),
                            (None, None) => "CI fallback has not checked yet".into(),
                        },
                    ),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Node, Service, ServiceKind};
    use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct FakeSlack {
        posts: Arc<Mutex<Vec<Value>>>,
        fail: Arc<Mutex<u32>>,
        fail_updates: Arc<Mutex<u32>>,
        make_unwritable: Arc<Mutex<Option<PathBuf>>>,
        /// Requests numbered at or after this (1-based) hang and are never acknowledged.
        block_from: Arc<Mutex<Option<usize>>>,
        received: Arc<std::sync::atomic::AtomicUsize>,
        blocked: Arc<tokio::sync::Notify>,
    }
    async fn chat(
        State(slack): State<FakeSlack>,
        uri: axum::extract::OriginalUri,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        assert_eq!(headers["authorization"], "Bearer xoxb-test-token");
        let number = slack.received.fetch_add(1, Ordering::SeqCst) + 1;
        let block = slack
            .block_from
            .lock()
            .unwrap()
            .is_some_and(|from| number >= from);
        if block {
            slack.blocked.notify_one();
            std::future::pending::<()>().await;
        }
        let update = uri.path() == "/api/chat.update";
        assert_eq!(body.get("ts").is_some(), update);
        if update {
            assert!(body.get("thread_ts").is_none());
        }
        let mut fail = if update {
            slack.fail_updates.lock().unwrap()
        } else {
            slack.fail.lock().unwrap()
        };
        if *fail > 0 {
            *fail -= 1;
            return Json(json!({"ok": false, "error": "ratelimited"}));
        }
        if let Some(path) = slack.make_unwritable.lock().unwrap().take() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        let mut posts = slack.posts.lock().unwrap();
        posts.push(body);
        Json(json!({"ok": true, "ts": format!("1791900000.{:06}", posts.len())}))
    }
    async fn fake_slack() -> (FakeSlack, String) {
        let slack = FakeSlack::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/api/chat.postMessage", post(chat))
            .route("/api/chat.update", post(chat))
            .with_state(slack.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (slack, url)
    }
    fn config(url: &str, state: Option<PathBuf>, token: bool) -> Config {
        Config {
            state_path: state,
            channel: "C-test".into(),
            slack_url: url.into(),
            token: token.then(|| Token::new("xoxb-test-token\n").unwrap()),
            ..Config::default()
        }
    }
    fn service(name: &str, ok: bool) -> Service {
        Service {
            name: name.into(),
            kind: ServiceKind::Http,
            target: "http://127.0.0.1:1/".into(),
            ok,
            latency_ms: None,
            detail: (!ok).then(|| "HTTP 503\nService Unavailable".into()),
            checked_at_ms: 0,
            version: None,
            git_sha: None,
            git_dirty: None,
            built_at_ms: None,
            inputs_fingerprint: None,
        }
    }
    fn fleet(at: i64, console_online: bool, ollama_ok: bool) -> Signals {
        let node = |name: &str, online, services| Node {
            name: name.into(),
            satellite: false,
            tailscale_ip: None,
            tailscale_ips: vec![],
            online,
            last_seen_ms: None,
            os: None,
            services,
        };
        Signals {
            fleet: Some(Fleet {
                generated_at_ms: at,
                nodes: vec![
                    node(
                        "factory-gpu",
                        true,
                        vec![
                            service("ollama-http", ollama_ok),
                            service("meter-http", true),
                        ],
                    ),
                    node(
                        "factory-console",
                        console_online,
                        vec![service("rdp", console_online)],
                    ),
                ],
            }),
            fleet_discovered: true,
            meter_synced_at_ms: Some(at),
            ..Default::default()
        }
    }
    /// (name, last_success_ms, last_attempt_ms, error)
    type BackupRow<'a> = (&'a str, Option<i64>, Option<i64>, Option<&'a str>);
    const T0: i64 = 1_791_900_000_000;
    const MIN: i64 = 60_000;

    /// The parts of a posted payload a lifecycle test checks: color, fallback text, title,
    /// body sections, fields as "Label: value", buttons as "Label url" and the context line.
    /// The golden file (`slack_payloads_match_the_golden_file`) checks the full layout.
    fn shape(post: &Value) -> Value {
        let blocks = post["attachments"][0]["blocks"].as_array().unwrap();
        let find = |kind: &str| blocks.iter().find(|b| b["type"] == kind);
        let fields: Vec<String> = blocks
            .iter()
            .find(|b| b["fields"].is_array())
            .map(|b| {
                b["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| {
                        let text = f["text"].as_str().unwrap();
                        let (label, value) = text.split_once('\n').unwrap();
                        format!("{}: {value}", label.trim_matches('*'))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let buttons: Vec<String> = find("actions")
            .map(|b| {
                b["elements"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|e| {
                        format!(
                            "{} {}",
                            e["text"]["text"].as_str().unwrap(),
                            e["url"].as_str().unwrap()
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        // The sections between the title and the fields: impact and next step, or the
        // outcome, as one string per block.
        let body: Vec<&Value> = blocks[1..]
            .iter()
            .take_while(|b| b["type"] == "section" && b.get("fields").is_none())
            .map(|b| &b["text"]["text"])
            .collect();
        json!({
            "color": post["attachments"][0]["color"],
            "text": post["text"],
            "title": blocks[0]["text"]["text"],
            "body": body,
            "fields": fields,
            "buttons": buttons,
            "context": find("context").unwrap()["elements"][0]["text"],
        })
    }
    const UPS_PAGE: &str = "Open dashboard https://factory-gpu.bearded-pompano.ts.net/ups";
    fn unclean_notice(seconds: &str, utc: &str) -> Value {
        json!({
            "color": "#728894",
            "text": ":information_source: Info: factory-gpu: unclean shutdown recorded on wwn-a (129 → 130).",
            "title": ":information_source: *Info · GPU server shut down uncleanly*",
            "body": [
                "Power was cut or it crashed; disks and databases are checked on the next boot.",
                "*Next:* Look for a UPS or power event around this time; repeated ones point at the PSU."
            ],
            "fields": ["Drive: wwn-a", "Unclean shutdowns: 129 → 130"],
            "buttons": [UPS_PAGE],
            "context": format!("`devices:unsafe_shutdowns:wwn-a:130` · factory-gpu · Opened <!date^{seconds}^{{date_short_pretty}} {{time}}|{utc} UTC>"),
        })
    }

    fn ups(at: i64, status: &str, charge: f64, runtime: i64, result: &str) -> Signals {
        let sample = serde_json::from_value(json!({
            "ts_ms": at, "status": status, "flags": status.split_whitespace().collect::<Vec<_>>(),
            "on_line": status.contains("OL"), "on_battery": status.contains("OB"),
            "low_battery": status.contains("LB"), "replace_battery": status.contains("RB"),
            "charge_percent": charge, "charge_low_percent": 10, "charge_warning_percent": 20,
            "runtime_s": runtime, "runtime_low_s": 120, "load_w": 144, "input_v": 121,
            "test_result": result
        }))
        .unwrap();
        Signals {
            ups: Some(UpsRead {
                current: Some(sample),
                last_success_ms: at,
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn ups_debounce_restart_minima_and_message_snapshots() {
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("alerts.json");
        let mut engine = Engine::load(config(&url, Some(path.clone()), true));
        engine
            .tick(T0, &ups(T0, "OB DISCHRG", 80.0, 900, "Done and passed"))
            .await;
        engine
            .tick(
                T0 + 10_000,
                &ups(T0 + 10_000, "OL", 80.0, 900, "Done and passed"),
            )
            .await;
        assert!(slack.posts.lock().unwrap().is_empty());
        for seconds in [20, 49] {
            let at = T0 + seconds * 1000;
            engine
                .tick(at, &ups(at, "OB DISCHRG", 48.0, 600, "Done and passed"))
                .await;
        }
        assert!(slack.posts.lock().unwrap().is_empty());
        let at = T0 + 51_000;
        engine
            .tick(at, &ups(at, "OB DISCHRG", 48.0, 600, "Done and passed"))
            .await;
        assert_eq!(engine.view().active[0].key, "ups:on_battery");
        let opening_fields = json!([
            "Since: <!date^1791900021^{date_short_pretty} {time}|2026-10-13 14:00:21 UTC>",
            "Charge: 48%",
            "Runtime: About 10 min",
            "Load: 144 W",
            "Input: 121 V",
            "Shuts down at: 10% or 120 s"
        ]);
        assert_eq!(
            shape(&slack.posts.lock().unwrap()[0]),
            json!({
                "color": "#9D7812",
                "text": ":warning: Degraded: Power is out: UPS is on battery. The factory runs on battery and shuts down cleanly when the charge or runtime reaches its limit.",
                "title": ":warning: *Degraded · Power is out: UPS is on battery*",
                "body": [
                    "The factory runs on battery and shuts down cleanly when the charge or runtime reaches its limit.",
                    "*Next:* Nothing to do if power returns soon. If only the factory lost power, check the breaker."
                ],
                "fields": opening_fields,
                "buttons": [UPS_PAGE],
                "context": "`ups:on_battery` · factory-gpu · Opened <!date^1791900051^{date_short_pretty} {time}|2026-10-13 14:00:51 UTC>"
            })
        );
        engine
            .tick(
                T0 + 60_000,
                &ups(T0 + 60_000, "OB", 35.0, 450, "Done and passed"),
            )
            .await;
        drop(engine);
        let mut restarted = Engine::load(config(&url, Some(path.clone()), true));
        // Holds survive restart even though the in-memory pending timer does not.
        restarted
            .tick(
                T0 + 70_000,
                &ups(T0 + 70_000, "OB", 40.0, 500, "Done and passed"),
            )
            .await;
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        let mut recovered = ups(T0 + 111_000, "OL", 60.0, 700, "Done and passed");
        recovered.ups_events.push(crate::ups_history::UpsEvent {
            id: 1,
            kind: "on_battery".into(),
            started_ms: T0 + 20_000,
            ended_ms: Some(T0 + 70_000),
            min_charge_percent: Some(32.0),
            min_runtime_s: Some(390),
            detail: None,
            end_reason: Some("restart".into()),
        });
        restarted.tick(T0 + 111_000, &recovered).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 3);
        assert_eq!(posts[1]["thread_ts"], posts_ts(1));
        assert_eq!(
            shape(&posts[1]),
            json!({
                "color": "#418D3B",
                "text": ":white_check_mark: Healthy: Back to normal after 1 min. The UPS is back on utility power and charging.",
                "title": ":white_check_mark: *Healthy · Back to normal after 1 min*",
                "body": ["The UPS is back on utility power and charging."],
                "fields": [
                    "Lowest charge: 32%",
                    "Lowest runtime: About 7 min",
                    "Outage ended by: the factory shutting down during the outage (UPS history end_reason=restart)"
                ],
                "buttons": [],
                "context": "`ups:on_battery` · factory-gpu · Resolved <!date^1791900111^{date_short_pretty} {time}|2026-10-13 14:01:51 UTC>"
            })
        );
        assert_eq!(posts[2]["ts"], posts_ts(1));
        assert_eq!(
            shape(&posts[2]),
            json!({
                "color": "#418D3B",
                "text": ":white_check_mark: Healthy: Back to normal after 1 min. The UPS is back on utility power and charging.",
                "title": ":white_check_mark: *Healthy · Resolved: Power is out: UPS is on battery*",
                "body": ["Back to normal after 1 min. The UPS is back on utility power and charging.\n*Next:* Nothing to do."],
                "fields": opening_fields,
                "buttons": [UPS_PAGE],
                "context": "`ups:on_battery` · factory-gpu · Opened <!date^1791900051^{date_short_pretty} {time}|2026-10-13 14:00:51 UTC> · Resolved <!date^1791900111^{date_short_pretty} {time}|2026-10-13 14:01:51 UTC>"
            })
        );
        let reloaded = Engine::load(config(&url, Some(path), true));
        assert!(reloaded.view().active.is_empty());
        assert_eq!(reloaded.view().recent[0].key, "ups:on_battery");
    }

    #[tokio::test]
    async fn ups_low_replace_and_comms_boundaries() {
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("alerts.json");
        let mut engine = Engine::load(config(&url, Some(path.clone()), true));
        engine
            .tick(T0, &ups(T0, "OL", 20.1, 900, "No test initiated"))
            .await;
        assert!(slack.posts.lock().unwrap().is_empty());
        engine
            .tick(
                T0 + 1000,
                &ups(T0 + 1000, "OL", 20.0, 800, "No test initiated"),
            )
            .await;
        assert_eq!(engine.view().active[0].severity, AlertSeverity::Critical);
        engine
            .tick(
                T0 + 2000,
                &ups(T0 + 2000, "OB LB RB", 80.0, 900, "No test initiated"),
            )
            .await;
        assert_eq!(engine.view().active.len(), 2);
        let lost = Signals {
            ups: Some(UpsRead {
                current: None,
                last_success_ms: T0 + 2000,
            }),
            ..Default::default()
        };
        engine.tick(T0 + 61_999, &lost).await;
        assert_eq!(slack.posts.lock().unwrap().len(), 2);
        engine.tick(T0 + 62_000, &lost).await;
        assert_eq!(
            engine.view().active.len(),
            3,
            "unreadable UPS must not clear battery alerts"
        );
        drop(engine);
        let mut engine = Engine::load(config(&url, Some(path), true));
        let startup = Signals {
            ups: Some(UpsRead {
                current: None,
                last_success_ms: T0 + 63_000,
            }),
            ..Default::default()
        };
        engine.tick(T0 + 63_000, &startup).await;
        assert_eq!(engine.view().active.len(), 3);
        assert_eq!(slack.posts.lock().unwrap().len(), 3);
        engine
            .tick(
                T0 + 72_000,
                &ups(T0 + 72_000, "OL", 90.0, 1200, "No test initiated"),
            )
            .await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 9);
        assert_eq!(posts[3]["thread_ts"], posts_ts(1));
        assert_eq!(posts[4]["thread_ts"], posts_ts(2));
        assert_eq!(posts[5]["thread_ts"], posts_ts(3));
        assert_eq!(posts[6]["ts"], posts_ts(1));
        assert_eq!(posts[7]["ts"], posts_ts(2));
        assert_eq!(posts[8]["ts"], posts_ts(3));
        assert!(engine.view().active.is_empty());
    }

    #[tokio::test]
    async fn ups_self_test_posts_once_per_result_change_across_restart() {
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("alerts.json");
        let mut engine = Engine::load(config(&url, Some(path.clone()), true));
        let mut at = T0;
        // Transients do not establish a baseline; the first terminal result does.
        for result in [
            "In progress",
            "Test scheduled",
            "Done and warning",
            "In progress",
            "Done and warning",
            "Done and passed",
            "In progress",
            "Done and passed",
        ] {
            engine.tick(at, &ups(at, "OL", 80.0, 900, result)).await;
            at += 1000;
            assert!(slack.posts.lock().unwrap().is_empty());
            assert!(engine.view().active.is_empty());
        }
        // A running/scheduled test neither clears nor reposts an existing failure.
        for result in [
            "Done and warning",
            "In progress",
            "Done and warning",
            "Test scheduled",
            "Done and warning",
        ] {
            engine.tick(at, &ups(at, "OL", 80.0, 900, result)).await;
            at += 1000;
            assert_eq!(slack.posts.lock().unwrap().len(), 1);
            assert_eq!(
                engine.view().active[0].key,
                "ups:self_test:Done and warning"
            );
        }
        engine
            .tick(at, &ups(at, "OL", 80.0, 900, "In progress"))
            .await;
        at += 1000;
        drop(engine);
        let mut engine = Engine::load(config(&url, Some(path), true));
        for result in ["Done and warning", "In progress"] {
            engine.tick(at, &ups(at, "OL", 80.0, 900, result)).await;
            at += 1000;
            assert_eq!(slack.posts.lock().unwrap().len(), 1);
            assert_eq!(
                engine.view().active[0].key,
                "ups:self_test:Done and warning"
            );
        }
        engine
            .tick(at, &ups(at, "OL", 80.0, 900, "Done and passed"))
            .await;
        at += 1000;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 3);
        assert_eq!(posts[1]["thread_ts"], posts_ts(1));
        assert!(
            posts[1]["text"]
                .as_str()
                .unwrap()
                .starts_with(":white_check_mark: Healthy: Back to normal after")
        );
        assert!(engine.view().active.is_empty());
        for result in [
            "Done and passed",
            "Done and error",
            "Done and passed",
            "Done and warning",
            "Done and warning",
            "Aborted",
            "Aborted",
        ] {
            engine.tick(at, &ups(at, "OL", 80.0, 900, result)).await;
            at += 1000;
        }
        assert_eq!(
            texts_containing(&slack, ":warning: Degraded: UPS self-test failed"),
            4
        );
        assert_eq!(engine.view().active.len(), 1);
        assert_eq!(engine.view().active[0].key, "ups:self_test:Aborted");
        engine
            .tick(at, &ups(at, "OL", 80.0, 900, "No test initiated"))
            .await;
        assert!(engine.view().active.is_empty());
        let posts = slack.posts.lock().unwrap();
        assert_eq!(posts.len(), 12);
        assert_eq!(posts[10]["thread_ts"], posts_ts(8));
        assert_eq!(posts[11]["ts"], posts_ts(8));
    }

    #[tokio::test]
    async fn opens_once_debounces_and_threads_recovery() {
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        // Offline under five minutes: held, not posted.
        for minute in 0..5 {
            let now = T0 + minute * MIN;
            engine.tick(now, &fleet(now, false, true)).await;
        }
        assert!(slack.posts.lock().unwrap().is_empty());
        assert!(engine.view().active.is_empty());
        let open_at = T0 + 5 * MIN;
        engine.tick(open_at, &fleet(open_at, false, true)).await;
        // Still offline for 20 more minutes: no reposts.
        for minute in 6..26 {
            let now = T0 + minute * MIN;
            engine.tick(now, &fleet(now, false, true)).await;
        }
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 1, "{posts:?}");
        let buttons = json!([
            "Open dashboard https://factory-gpu.bearded-pompano.ts.net/devices/factory-console",
            "Tailscale machines https://login.tailscale.com/admin/machines"
        ]);
        assert_eq!(
            shape(&posts[0]),
            json!({
                "color": "#D94E35",
                "text": ":red_circle: Down: Console is offline. The wall dashboard is dark and nothing watches the GPU server from outside, so a GPU server outage would go...",
                "title": ":red_circle: *Down · Console is offline*",
                "body": [
                    "The wall dashboard is dark and nothing watches the GPU server from outside, so a GPU server outage would go unreported.",
                    "*Next:* Check it's plugged in and awake; the rest of the factory keeps running."
                ],
                "fields": [
                    "Since: <!date^1791900000^{date_short_pretty} {time}|2026-10-13 14:00:00 UTC>",
                    "Offline for: more than 5 min"
                ],
                "buttons": buttons,
                "context": "`node:factory-console` · factory-console · Opened <!date^1791900300^{date_short_pretty} {time}|2026-10-13 14:05:00 UTC>"
            })
        );
        let view = engine.view();
        assert_eq!(view.active.len(), 1);
        assert_eq!(view.active[0].key, "node:factory-console");
        assert_eq!(view.active[0].severity, AlertSeverity::Critical);
        assert_eq!(view.active[0].opened_at_ms, open_at);
        // Online again: one threaded recovery under the original ts.
        let back = T0 + 27 * MIN;
        engine.tick(back, &fleet(back, true, true)).await;
        engine
            .tick(back + MIN, &fleet(back + MIN, true, true))
            .await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 3);
        assert_eq!(posts[1]["thread_ts"], "1791900000.000001");
        assert_eq!(posts[1]["channel"], "C-test");
        assert_eq!(
            shape(&posts[1]),
            json!({
                "color": "#418D3B",
                "text": ":white_check_mark: Healthy: Back to normal after 22 min. The console is online and watching the GPU server again.",
                "title": ":white_check_mark: *Healthy · Back to normal after 22 min*",
                "body": ["The console is online and watching the GPU server again."],
                "fields": [],
                "buttons": [],
                "context": "`node:factory-console` · factory-console · Resolved <!date^1791901620^{date_short_pretty} {time}|2026-10-13 14:27:00 UTC>"
            })
        );
        assert_eq!(posts[2]["ts"], posts_ts(1));
        assert_eq!(
            shape(&posts[2])["title"],
            ":white_check_mark: *Healthy · Resolved: Console is offline*"
        );
        let view = engine.view();
        assert!(view.active.is_empty());
        assert_eq!(view.recent.len(), 1);
        assert_eq!(view.recent[0].cleared_at_ms, back);
        assert_eq!(view.recent[0].opened_at_ms, open_at);
    }

    #[test]
    fn an_alert_from_a_retired_source_clears() {
        let mut engine = Engine::load(config("http://127.0.0.1:9", None, false));
        let open = |key: &str| Open {
            ups: None,
            key: key.into(),
            severity: AlertSeverity::Warning,
            summary: key.into(),
            opened_at_ms: T0,
            slack_ts: None,
            attempts: 0,
            next_post_ms: T0,
            links: vec![],
            children: vec![],
        };
        engine.stored.active = vec![open("dispatch:timer"), open("clock:ntp")];
        engine.evaluate(T0 + MIN, &Signals::default());
        // clock:ntp stays open: its source is unreadable here, not retired.
        let keys: Vec<_> = engine
            .stored
            .active
            .iter()
            .map(|o| o.key.as_str())
            .collect();
        assert_eq!(keys, ["clock:ntp"]);
        assert_eq!(engine.stored.recent[0].key, "dispatch:timer");
    }

    #[tokio::test]
    async fn satellite_offline_is_info_without_a_recovery_reply() {
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let signals = |now, online| {
            let mut signals = fleet(now, online, true);
            signals.fleet.as_mut().unwrap().nodes[1].satellite = true;
            signals
        };
        for minute in 0..=6 {
            let now = T0 + minute * MIN;
            engine.tick(now, &signals(now, false)).await;
        }
        let view = engine.view();
        assert_eq!(view.active.len(), 1, "{:?}", view.active);
        assert_eq!(view.active[0].key, "node:factory-console");
        assert_eq!(view.active[0].severity, AlertSeverity::Info);
        let back = T0 + 7 * MIN;
        engine.tick(back, &signals(back, true)).await;
        engine.tick(back + MIN, &signals(back + MIN, true)).await;
        assert!(engine.view().active.is_empty());
        let posts = slack.posts.lock().unwrap().clone();
        assert!(
            posts.iter().all(|post| post.get("thread_ts").is_none()),
            "{posts:?}"
        );
    }

    #[tokio::test]
    async fn unwritable_state_defers_delivery_until_state_is_durable() {
        use std::os::unix::fs::PermissionsExt;
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("alerts.json");
        let cfg = config(&url, Some(path), true);
        let signals = |at, ok, count| Signals {
            devices: Some(crate::devices::DeviceAlertInput {
                fast_success_ms: Some(at),
                unsafe_shutdowns: BTreeMap::from([("wwn-a".into(), count)]),
                ..Default::default()
            }),
            ..fleet(at, true, ok)
        };
        let mut engine = Engine::load(cfg.clone());
        engine.tick(T0, &signals(T0, true, 129)).await;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        for check in 1..=3 {
            let at = T0 + check * MIN;
            engine.tick(at, &signals(at, false, 130)).await;
        }
        let blocked_posts = slack.posts.lock().unwrap().clone();
        engine
            .tick(T0 + 4 * MIN, &signals(T0 + 4 * MIN, true, 130))
            .await;
        let recovered_posts = slack.posts.lock().unwrap().clone();
        // Only the baseline was saved, so restart must detect the increase again.
        drop(engine);
        let mut engine = Engine::load(cfg.clone());
        engine
            .tick(T0 + 5 * MIN, &signals(T0 + 5 * MIN, true, 130))
            .await;
        let restarted_posts = slack.posts.lock().unwrap().clone();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(blocked_posts.is_empty());
        assert!(recovered_posts.is_empty());
        assert!(restarted_posts.is_empty());
        engine
            .tick(T0 + 6 * MIN, &signals(T0 + 6 * MIN, true, 130))
            .await;
        drop(engine);
        let mut engine = Engine::load(cfg);
        engine
            .tick(T0 + 7 * MIN, &signals(T0 + 7 * MIN, true, 130))
            .await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 1);
        assert_eq!(
            shape(&posts[0]),
            unclean_notice("1791900300", "2026-10-13 14:05:00")
        );
    }

    #[tokio::test]
    async fn unsafe_shutdown_increases_survive_restarts_per_drive() {
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("alerts.json");
        let signals = |a, b| Signals {
            devices: Some(crate::devices::DeviceAlertInput {
                fast_success_ms: Some(T0),
                unsafe_shutdowns: BTreeMap::from([("wwn-a".into(), a), ("wwn-b".into(), b)]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let cfg = config(&url, Some(path), true);
        let mut engine = Engine::load(cfg.clone());
        engine.tick(T0, &signals(129, 4)).await;
        assert!(slack.posts.lock().unwrap().is_empty());
        drop(engine);
        let mut engine = Engine::load(cfg.clone());
        engine.tick(T0 + 1, &signals(129, 4)).await;
        assert!(slack.posts.lock().unwrap().is_empty());
        engine.tick(T0 + 2, &signals(130, 4)).await;
        engine.tick(T0 + 3, &signals(130, 4)).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(
            shape(&posts[0]),
            unclean_notice("1791900000", "2026-10-13 14:00:00")
        );
        assert_eq!(posts.len(), 1);
        drop(engine);
        let mut engine = Engine::load(cfg.clone());
        engine.tick(T0 + 4, &signals(130, 4)).await;
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        // Persist a failed delivery, then retry it after restart without losing the increase.
        *slack.fail.lock().unwrap() = 1;
        engine.tick(T0 + 5, &signals(130, 7)).await;
        drop(engine);
        let mut engine = Engine::load(cfg);
        engine.tick(T0 + 30_005, &signals(130, 7)).await;
        engine.tick(T0 + 30_006, &signals(130, 7)).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 2);
        assert_eq!(
            posts[1]["text"],
            ":information_source: Info: factory-gpu: unclean shutdown recorded on wwn-b (4 → 7)."
        );
        assert!(engine.view().active.is_empty());
    }

    #[tokio::test]
    async fn restart_keeps_state_without_reposting() {
        use std::os::unix::fs::PermissionsExt;
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("alerts.json");
        let mut first = Engine::load(config(&url, Some(path.clone()), true));
        for check in 0..3 {
            let now = T0 + check * 30_000;
            first.tick(now, &fleet(now, true, false)).await;
        }
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(first);
        // A restarted engine has no failure counts, yet the open alert stays open.
        let mut second = Engine::load(config(&url, Some(path.clone()), true));
        assert_eq!(
            second.view().active[0].key,
            "service:factory-gpu/ollama-http"
        );
        for check in 3..10 {
            let now = T0 + check * 30_000;
            second.tick(now, &fleet(now, true, false)).await;
        }
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        let now = T0 + 10 * 30_000;
        second.tick(now, &fleet(now, true, true)).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 3);
        assert_eq!(posts[1]["thread_ts"], "1791900000.000001");
        assert_eq!(posts[2]["ts"], "1791900000.000001");
        let third = Engine::load(config(&url, Some(path), true));
        assert!(third.view().active.is_empty());
        assert_eq!(third.view().recent.len(), 1);
    }

    /// Runs one tick until the fake Slack is blocked on a request, then aborts it like shutdown does.
    async fn interrupted_tick(slack: &FakeSlack, mut engine: Engine, now: i64, signals: Signals) {
        let task = tokio::spawn(async move { engine.tick(now, &signals).await });
        slack.blocked.notified().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        *slack.block_from.lock().unwrap() = None;
    }
    /// Two independent alerts: clock:ntp, and retention:api unless `pruned` is set.
    fn clock_and_retention(synchronized: bool, pruned: bool) -> Signals {
        let retention = crate::types::RequestRetention {
            status: if pruned { "ok" } else { "skipped" }.into(),
            detail: Some("rollup unverified".into()),
            skipped_since_ms: (!pruned).then_some(T0 - 30 * 3_600_000),
            ..Default::default()
        };
        Signals {
            clock_synchronized: Some(synchronized),
            retention: vec![("api", Some(retention))],
            ..Default::default()
        }
    }
    fn texts_containing(slack: &FakeSlack, needle: &str) -> usize {
        let posts = slack.posts.lock().unwrap();
        posts
            .iter()
            .filter(|p| p["text"].as_str().unwrap().contains(needle))
            .count()
    }

    #[tokio::test]
    async fn interrupted_open_delivery_keeps_the_acknowledged_ts() {
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("alerts.json");
        // Two alerts open together: Slack acknowledges the first, the second hangs.
        *slack.block_from.lock().unwrap() = Some(2);
        let firing = clock_and_retention(false, false);
        let engine = Engine::load(config(&url, Some(path.clone()), true));
        interrupted_tick(&slack, engine, T0, firing.clone()).await;
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        assert!(texts_containing(&slack, "GPU server clock isn't synced") == 1);

        let mut restarted = Engine::load(config(&url, Some(path.clone()), true));
        let stored: Vec<_> = restarted
            .stored
            .active
            .iter()
            .map(|open| (open.key.as_str(), open.slack_ts.as_deref()))
            .collect();
        assert_eq!(
            stored,
            [
                ("clock:ntp", Some(posts_ts(1).as_str())),
                ("retention:api", None)
            ]
        );
        restarted.tick(T0 + MIN, &firing).await;
        restarted.tick(T0 + 2 * MIN, &firing).await;
        assert_eq!(texts_containing(&slack, "GPU server clock isn't synced"), 1);
        assert_eq!(texts_containing(&slack, "Old API request data"), 1);
        restarted
            .tick(T0 + 3 * MIN, &clock_and_retention(true, true))
            .await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 6, "{posts:?}");
        assert_eq!(posts[2]["thread_ts"], posts_ts(1));
        assert!(
            posts[2]["text"]
                .as_str()
                .unwrap()
                .contains("clock is synced again")
        );
        assert_eq!(posts[3]["thread_ts"], posts_ts(2));
        assert!(
            posts[3]["text"]
                .as_str()
                .unwrap()
                .contains("Old request data is being pruned again")
        );
    }

    #[tokio::test]
    async fn interrupted_recovery_delivery_keeps_the_acknowledged_recovery() {
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("alerts.json");
        let mut engine = Engine::load(config(&url, Some(path.clone()), true));
        engine.tick(T0, &clock_and_retention(false, false)).await;
        assert_eq!(slack.posts.lock().unwrap().len(), 2);
        // Both clear: the first recovery is acknowledged, the second hangs.
        *slack.block_from.lock().unwrap() = Some(4);
        let cleared = clock_and_retention(true, true);
        interrupted_tick(&slack, engine, T0 + MIN, cleared.clone()).await;
        assert_eq!(slack.posts.lock().unwrap().len(), 3);

        let mut restarted = Engine::load(config(&url, Some(path), true));
        assert!(restarted.stored.active.is_empty());
        assert_eq!(restarted.stored.outbox.len(), 3);
        assert_eq!(restarted.stored.outbox[0].thread_ts, Some(posts_ts(2)));
        restarted.tick(T0 + 2 * MIN, &cleared).await;
        restarted.tick(T0 + 3 * MIN, &cleared).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 6, "{posts:?}");
        assert_eq!(posts[2]["thread_ts"], posts_ts(1));
        assert_eq!(posts[3]["thread_ts"], posts_ts(2));
        assert_eq!(posts[4]["ts"], posts_ts(1));
        assert_eq!(posts[5]["ts"], posts_ts(2));
        assert_eq!(
            texts_containing(&slack, ":white_check_mark: Healthy: Back to normal after"),
            4
        );
        assert_eq!(restarted.view().recent.len(), 2);
    }

    #[tokio::test]
    async fn service_needs_three_consecutive_failed_checks() {
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let mut now = T0;
        // Two failures, a success, two failures: never three in a row.
        for ok in [false, false, true, false, false] {
            engine.tick(now, &fleet(now, true, ok)).await;
            // An engine tick without a new fleet collection must not count.
            engine.tick(now + 1, &fleet(now, true, ok)).await;
            now += 30_000;
        }
        assert!(slack.posts.lock().unwrap().is_empty());
        engine.tick(now, &fleet(now, true, false)).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 1);
        assert_eq!(
            shape(&posts[0]),
            json!({
                "color": "#9D7812",
                "text": ":warning: Degraded: Ollama is down on the GPU server. Local LLM requests fail until it's back.",
                "title": ":warning: *Degraded · Ollama is down on the GPU server*",
                "body": [
                    "Local LLM requests fail until it's back.",
                    "*Next:* It usually recovers by itself. If not in 10 min, run `factory-ctl status` and check its logs."
                ],
                "fields": [
                    "Since: <!date^1791900150^{date_short_pretty} {time}|2026-10-13 14:02:30 UTC>",
                    "Failed checks: 3",
                    "Error: HTTP 503 Service Unavailable"
                ],
                "buttons": ["Open dashboard https://factory-gpu.bearded-pompano.ts.net/llm"],
                "context": "`service:factory-gpu/ollama-http` · factory-gpu · Opened <!date^1791900150^{date_short_pretty} {time}|2026-10-13 14:02:30 UTC>"
            })
        );
        // Services on an offline node defer to the node alert.
        let mut engine = Engine::load(config(&url, None, false));
        for check in 0..6 {
            let now = T0 + check * 30_000;
            engine.tick(now, &fleet(now, false, true)).await;
        }
        assert!(engine.view().active.is_empty());
    }

    #[tokio::test]
    async fn missing_token_evaluates_but_posts_nothing() {
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, false));
        for minute in 0..=6 {
            let now = T0 + minute * MIN;
            engine.tick(now, &fleet(now, false, true)).await;
        }
        assert_eq!(engine.view().active.len(), 1);
        let now = T0 + 7 * MIN;
        engine.tick(now, &fleet(now, true, true)).await;
        assert_eq!(engine.view().recent.len(), 1);
        assert!(slack.posts.lock().unwrap().is_empty());
        assert!(engine.stored.outbox.is_empty());
    }

    #[tokio::test]
    async fn unavailable_source_logs_once_and_holds_open_alerts() {
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let clock = |synchronized| Signals {
            clock_synchronized: synchronized,
            ..Default::default()
        };
        let first = engine.evaluate(T0, &clock(None));
        assert!(first.contains(&"clock") && first.contains(&"backup"));
        for minute in 1..5 {
            assert!(engine.evaluate(T0 + minute * MIN, &clock(None)).is_empty());
        }
        assert!(engine.view().active.is_empty());
        engine.tick(T0 + 5 * MIN, &clock(Some(false))).await;
        assert_eq!(engine.view().active[0].key, "clock:ntp");
        // Unreadable again: neither cleared nor reposted; logged once more.
        assert_eq!(engine.evaluate(T0 + 6 * MIN, &clock(None)), vec!["clock"]);
        engine.tick(T0 + 7 * MIN, &clock(None)).await;
        assert_eq!(engine.view().active.len(), 1);
        engine.tick(T0 + 8 * MIN, &clock(Some(true))).await;
        assert!(engine.view().active.is_empty());
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 3);
        assert_eq!(posts[1]["thread_ts"], posts_ts(1));
    }
    fn posts_ts(n: usize) -> String {
        format!("1791900000.{n:06}")
    }

    #[tokio::test]
    async fn legacy_alerts_have_full_open_reply_and_update_payloads() {
        // Literal old-format state: no new fields, and the API summaries remain unchanged.
        // The golden file checks each layout; this checks the lifecycle renders them.
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "node:factory-console",
                "critical",
                "factory-console offline for more than 5 min",
                "Console is offline",
            ),
            (
                "service:factory-gpu/ollama-http",
                "warning",
                "factory-gpu/ollama-http failing for 3 consecutive checks: <!channel> & <http://x|y> http://x @here",
                "Ollama is down on the GPU server",
            ),
            (
                "gpu:temperature",
                "critical",
                "GPU temperature 89 °C, above 85 °C for 2 min",
                "GPU is overheating",
            ),
            (
                "meter:sync",
                "warning",
                "meter sync gap: no successful sync for 6 min",
                "LLM usage isn't syncing",
            ),
            (
                "backup:status",
                "warning",
                "backup: meter failed: disk full",
                "Backups need attention",
            ),
            (
                "clock:ntp",
                "warning",
                "factory-gpu clock not NTP-synchronized; pricing refreshes and data writes paused",
                "GPU server clock isn't synced",
            ),
            (
                "network:lan_down",
                "critical",
                "network lan down for 2 min: gateway unreachable; peak loss 100%, peak RTT 10.2 ms, peak jitter 3.4 ms",
                "Local network is down",
            ),
            (
                "network:wan_down",
                "critical",
                "network wan down for 2 min: ISP outage, every wan target lost; peak loss 100%",
                "Internet is down",
            ),
            (
                "network:dns_down",
                "critical",
                "network dns down for 2 min: name resolution failing; peak loss unknown",
                "DNS isn't resolving",
            ),
            (
                "network:throughput_low",
                "warning",
                "network throughput below 250 Mb/s in the last 3 ok speed tests: download 80, 90, 100 Mb/s; upload 10, 20, 30 Mb/s",
                "Internet is slower than usual",
            ),
            (
                "network:speedtest_failing",
                "warning",
                "network speed test failing: the last 3 tests did not finish: failed: HTTP 503; timeout; failed: no route",
                "Internet speed tests keep failing",
            ),
            (
                "ups:on_battery",
                "warning",
                "UPS on battery: charge 48%, runtime 600 s, load 144 W, input 121 V; shutdown thresholds: charge 10%, runtime 120 s",
                "Power is out: UPS is on battery",
            ),
            (
                "ups:low_battery",
                "critical",
                "UPS low battery: charge 20%, runtime 800 s, load 144 W, input 121 V; shutdown thresholds: charge 10%, runtime 120 s",
                "UPS battery is low",
            ),
            (
                "ups:replace_battery",
                "warning",
                "UPS replace battery: charge 80%, runtime 900 s, load 144 W, input 121 V",
                "UPS battery needs replacing",
            ),
            (
                "ups:comms_lost",
                "warning",
                "UPS comms lost: no successful read for 60 s; charge unknown, runtime unknown, load unknown, input unknown",
                "Can't read the UPS",
            ),
            (
                "ups:self_test:Done and warning",
                "warning",
                "UPS self-test failed: Done and warning; charge 80%, runtime 900 s, load 144 W, input 121 V; this is the replace-battery signal on NUT 2.8.4 (CyberPower RB reporting requires NUT >= 2.8.5)",
                "UPS self-test failed",
            ),
        ];
        for &(key, severity, summary, title) in cases {
            let (slack, url) = fake_slack().await;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("alerts.json");
            let old = json!({"version":1,"active":[{"key":key,"severity":severity,"summary":summary,"opened_at_ms":T0,"slack_ts":null,"attempts":0,"next_post_ms":T0}],"recent":[],"outbox":[]});
            std::fs::write(&path, old.to_string()).unwrap();
            let cfg = config(&url, Some(path), true);
            let mut engine = Engine::load(cfg.clone());
            engine.tick(T0, &Signals::default()).await;
            assert_eq!(engine.view().active[0].summary, summary);
            let now = T0 + MIN;
            let healthy = Signals {
                gpu: Some((now, 60.0)),
                pricing_pending: Some(vec![]),
                backup: Some(vec![BackupEntry {
                    name: "meter".into(),
                    last_success_ms: Some(now),
                    last_attempt_ms: Some(now),
                    recovery_point_ms: None,
                    error: None,
                }]),
                clock_synchronized: Some(true),
                ups: ups(now, "OL", 99.0, 1200, "Done and passed").ups,
                network: Some(NetworkAlertInput::default()),
                ..fleet(now, true, true)
            };
            engine.tick(now, &healthy).await;
            drop(engine);
            let mut engine = Engine::load(cfg);
            engine.tick(now + MIN, &Signals::default()).await;
            assert!(engine.view().active.is_empty(), "{key}");
            let posts = slack.posts.lock().unwrap().clone();
            assert_eq!(posts.len(), 3, "{key}");
            // Missing or old readings say so; everything else follows its severity.
            let status = match key {
                "network:speedtest_failing" | "meter:sync" | "deploy:stale" => ":clock3: Stale",
                "ups:comms_lost" => ":grey_question: Unknown",
                _ if severity == "critical" => ":red_circle: Down",
                _ => ":warning: Degraded",
            };
            let text = |post: &Value| post["text"].as_str().unwrap().to_string();
            assert!(
                text(&posts[0]).starts_with(&format!("{status}: {title}. ")),
                "{key}: {}",
                text(&posts[0])
            );
            assert_eq!(posts[1]["thread_ts"], posts_ts(1), "{key}");
            assert!(
                text(&posts[1])
                    .starts_with(":white_check_mark: Healthy: Back to normal after 1 min. "),
                "{key}: {}",
                text(&posts[1])
            );
            assert_eq!(posts[2]["ts"], posts_ts(1), "{key}");
            assert_eq!(text(&posts[2]), text(&posts[1]), "{key}");
            assert_eq!(
                shape(&posts[2])["title"],
                format!(":white_check_mark: *Healthy · Resolved: {title}*"),
                "{key}"
            );
            // The resolved parent keeps the opening facts.
            assert_eq!(
                shape(&posts[2])["fields"],
                shape(&posts[0])["fields"],
                "{key}"
            );
        }
    }

    #[tokio::test]
    async fn acknowledged_parent_update_is_not_resent_after_interruption() {
        let (slack, url) = fake_slack().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&url, Some(dir.path().join("alerts.json")), true);
        let mut engine = Engine::load(cfg.clone());
        engine.tick(T0, &clock_and_retention(false, false)).await;
        // Two openings, two replies, then the first update succeeds and the next hangs.
        *slack.block_from.lock().unwrap() = Some(6);
        let healthy = clock_and_retention(true, true);
        interrupted_tick(&slack, engine, T0 + MIN, healthy.clone()).await;
        let mut engine = Engine::load(cfg);
        engine.tick(T0 + 2 * MIN, &healthy).await;
        engine.tick(T0 + 3 * MIN, &healthy).await;
        let posts = slack.posts.lock().unwrap();
        assert_eq!(posts.len(), 6);
        assert_eq!(posts[2]["thread_ts"], posts_ts(1));
        assert_eq!(posts[3]["thread_ts"], posts_ts(2));
        assert_eq!(posts[4]["ts"], posts_ts(1));
        assert_eq!(posts[5]["ts"], posts_ts(2));
    }

    #[tokio::test]
    async fn old_queued_recovery_upgrades_once_and_retries_under_original_parent() {
        let (slack, url) = fake_slack().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alerts.json");
        let old = json!({"version":1,"active":[],"recent":[{"key":"node:factory-console","severity":"critical","summary":"factory-console offline for more than 5 min","opened_at_ms":T0,"cleared_at_ms":T0+MIN}],"outbox":[{"key":"node:factory-console","thread_ts":"original-ts","text":":white_check_mark: Recovered after 1 min: factory-console offline for more than 5 min · https://factory-gpu.bearded-pompano.ts.net","attempts":2,"next_post_ms":T0+MIN}]});
        std::fs::write(&path, old.to_string()).unwrap();
        let cfg = config(&url, Some(path), true);
        let mut engine = Engine::load(cfg.clone());
        *slack.fail.lock().unwrap() = 1;
        engine.tick(T0 + MIN, &Signals::default()).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 1);
        let update = posts[0].clone();
        assert_eq!(update["ts"], "original-ts");
        assert_eq!(
            shape(&update)["body"],
            json!([
                "Back to normal after 1 min. The console is online and watching the GPU server again.\n*Next:* Nothing to do."
            ])
        );
        assert_eq!(
            shape(&update)["context"],
            "`node:factory-console` · factory-console · Opened <!date^1791900000^{date_short_pretty} {time}|2026-10-13 14:00:00 UTC> · Resolved <!date^1791900060^{date_short_pretty} {time}|2026-10-13 14:01:00 UTC>"
        );
        drop(engine);
        let mut engine = Engine::load(cfg);
        engine.tick(T0 + 3 * MIN - 1, &Signals::default()).await;
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        engine.tick(T0 + 3 * MIN, &Signals::default()).await;
        engine.tick(T0 + 4 * MIN, &Signals::default()).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0], update);
        assert_eq!(posts[1]["thread_ts"], "original-ts");
        assert_eq!(
            shape(&posts[1])["title"],
            ":white_check_mark: *Healthy · Back to normal after 1 min*"
        );
        assert_eq!(
            shape(&posts[1])["context"],
            "`node:factory-console` · factory-console · Resolved <!date^1791900060^{date_short_pretty} {time}|2026-10-13 14:01:00 UTC>"
        );
        assert_eq!(engine.view().recent.len(), 1);
    }

    #[tokio::test]
    async fn test_alert_posts_neutral_then_resolves_reply_and_parent() {
        let (slack, url) = fake_slack().await;
        let ts = send_test(&config(&url, None, true)).await.unwrap();
        let posts = slack.posts.lock().unwrap();
        assert_eq!(posts.len(), 3);
        assert_eq!(posts[0]["attachments"][0]["color"], "#728894");
        assert_eq!(posts[1]["thread_ts"], ts);
        assert_eq!(posts[2]["ts"], ts);
        assert_eq!(posts[1]["attachments"][0]["color"], "#418D3B");
        assert_eq!(posts[2]["attachments"][0]["color"], "#418D3B");
        assert_eq!(
            posts[0]["text"],
            ":information_source: Info: factory-api alert test. A test from factory-gpu; nothing is wrong."
        );
        // Never "0 min".
        assert_eq!(
            shape(&posts[1])["title"],
            ":white_check_mark: *Healthy · Back to normal after under 1 min*"
        );
        assert_eq!(
            shape(&posts[2])["title"],
            ":white_check_mark: *Healthy · Resolved: factory-api alert test*"
        );
        for post in posts.iter() {
            assert_eq!(post["unfurl_links"], false);
            assert_eq!(post["unfurl_media"], false);
            assert_eq!(post["attachments"].as_array().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn state_write_failure_after_ack_stops_further_slack_calls() {
        use std::os::unix::fs::PermissionsExt;
        let (slack, url) = fake_slack().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&url, Some(dir.path().join("alerts.json")), true);
        let mut engine = Engine::load(cfg.clone());
        *slack.make_unwritable.lock().unwrap() = Some(dir.path().to_owned());
        let firing = clock_and_retention(false, false);
        engine.tick(T0, &firing).await;
        engine.tick(T0 + MIN, &firing).await;
        assert_eq!(slack.received.load(Ordering::SeqCst), 1);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        engine.tick(T0 + 2 * MIN, &firing).await;
        drop(engine);
        let mut engine = Engine::load(cfg);
        engine.tick(T0 + 3 * MIN, &firing).await;
        assert_eq!(slack.posts.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn parent_retries_are_independent_persisted_and_capped() {
        let (slack, url) = fake_slack().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&url, Some(dir.path().join("alerts.json")), true);
        let mut engine = Engine::load(cfg.clone());
        engine.tick(T0, &clock_and_retention(false, false)).await;
        *slack.fail_updates.lock().unwrap() = 100;
        let healthy = clock_and_retention(true, true);
        engine.tick(T0 + MIN, &healthy).await;
        assert_eq!(slack.posts.lock().unwrap().len(), 4); // both replies succeeded
        assert_eq!(slack.received.load(Ordering::SeqCst), 6);
        let mut now = T0 + MIN;
        for delay in [
            30_000, 60_000, 120_000, 240_000, 480_000, 900_000, 900_000, 900_000, 900_000, 900_000,
            900_000,
        ] {
            drop(engine);
            engine = Engine::load(cfg.clone());
            let count = slack.received.load(Ordering::SeqCst);
            engine.tick(now + delay - 1, &Signals::default()).await;
            assert_eq!(slack.received.load(Ordering::SeqCst), count);
            now += delay;
            engine.tick(now, &Signals::default()).await;
            assert_eq!(slack.received.load(Ordering::SeqCst), count + 2);
        }
        drop(engine);
        let mut engine = Engine::load(cfg);
        engine.tick(now + 900_000, &Signals::default()).await;
        assert_eq!(slack.received.load(Ordering::SeqCst), 28);
        assert_eq!(slack.posts.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn failed_posts_retry_with_backoff_and_info_has_no_recovery() {
        let (slack, url) = fake_slack().await;
        *slack.fail.lock().unwrap() = 1;
        let mut engine = Engine::load(config(&url, None, true));
        let pending = |pending: Vec<(&str, &str)>| Signals {
            pricing_pending: Some(
                pending
                    .into_iter()
                    .map(|(f, m)| (f.into(), m.into()))
                    .collect(),
            ),
            ..Default::default()
        };
        let signals = pending(vec![("Claude Sonnet", "anthropic/claude-sonnet-5")]);
        engine.tick(T0, &signals).await;
        assert!(slack.posts.lock().unwrap().is_empty());
        engine.tick(T0 + 10_000, &signals).await; // backoff not elapsed
        assert!(slack.posts.lock().unwrap().is_empty());
        engine.tick(T0 + 30_000, &signals).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 1);
        let llm = "Open dashboard https://factory-gpu.bearded-pompano.ts.net/llm";
        assert_eq!(
            shape(&posts[0]),
            json!({
                "color": "#728894",
                "text": ":information_source: Info: New Claude Sonnet pricing model needs confirming. Claude Sonnet costs use the old reference model until you confirm the...",
                "title": ":information_source: *Info · New Claude Sonnet pricing model needs confirming*",
                "body": [
                    "Claude Sonnet costs use the old reference model until you confirm the new one.",
                    "*Next:* Confirm it on the LLM page."
                ],
                "fields": [
                    "Since: <!date^1791900000^{date_short_pretty} {time}|2026-10-13 14:00:00 UTC>",
                    "Family: Claude Sonnet",
                    "Pending model: anthropic/claude-sonnet-5"
                ],
                "buttons": [llm],
                "context": "`pricing:Claude Sonnet:anthropic/claude-sonnet-5` · factory-gpu · Opened <!date^1791900000^{date_short_pretty} {time}|2026-10-13 14:00:00 UTC>"
            })
        );
        engine.tick(T0 + 60_000, &pending(vec![])).await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[1]["ts"], posts_ts(1));
        assert_eq!(posts[1]["attachments"][0]["color"], "#728894");
        assert_eq!(
            posts[1]["text"],
            ":information_source: Info: Confirmed: New Claude Sonnet pricing model."
        );
        assert_eq!(engine.view().recent[0].severity, AlertSeverity::Info);
    }

    #[test]
    fn signal_rules() {
        let mut engine = Engine::load(Config::default());
        let keys = |engine: &Engine| {
            engine
                .view()
                .active
                .into_iter()
                .map(|a| (a.key, a.summary))
                .collect::<Vec<_>>()
        };
        // GPU: hot for under two minutes is held; a stale sample is unavailable.
        let gpu = |ts, t| Signals {
            gpu: Some((ts, t)),
            ..Default::default()
        };
        engine.evaluate(T0, &gpu(T0, 86.0));
        engine.evaluate(T0 + MIN, &gpu(T0 + MIN, 90.0));
        assert!(keys(&engine).is_empty());
        engine.evaluate(T0 + 2 * MIN, &gpu(T0 + 2 * MIN, 87.4));
        assert_eq!(
            keys(&engine),
            [(
                "gpu:temperature".into(),
                "GPU temperature 87 °C, above 85 °C for 2 min".into()
            )]
        );
        assert_eq!(
            engine.evaluate(T0 + 10 * MIN, &gpu(T0 + 7 * MIN, 20.0)),
            vec!["gpu"]
        );
        assert_eq!(keys(&engine).len(), 1);
        engine.evaluate(T0 + 11 * MIN, &gpu(T0 + 11 * MIN, 85.0));
        assert!(keys(&engine).is_empty());

        // Backup: stale > 26 h, failed, stuck pending; an in-progress run is fine.
        let backup = |entries: Vec<BackupRow>| Signals {
            backup: Some(
                entries
                    .into_iter()
                    .map(|(name, success, attempt, error)| BackupEntry {
                        name: name.into(),
                        last_success_ms: success,
                        last_attempt_ms: attempt,
                        recovery_point_ms: (name == "r2").then_some(success).flatten(),
                        error: error.map(str::to_owned),
                    })
                    .collect(),
            ),
            ..Default::default()
        };
        let h = 3_600_000;
        engine.evaluate(
            T0,
            &backup(vec![
                (
                    "meter",
                    Some(T0 - 26 * h),
                    Some(T0 - 10 * MIN),
                    Some("Peer push pending"),
                ),
                ("pricing", Some(T0 - 24 * h), Some(T0 - 24 * h), None),
            ]),
        );
        assert!(keys(&engine).is_empty());
        engine.evaluate(
            T0,
            &backup(vec![
                ("meter", Some(T0 - 26 * h - 1), Some(T0 - 26 * h - 1), None),
                (
                    "requests",
                    Some(T0 - 3 * h),
                    Some(T0 - 3 * h),
                    Some("Peer push pending"),
                ),
                (
                    "pricing",
                    Some(T0 - h),
                    Some(T0 - h),
                    Some("rsync: connection refused\n"),
                ),
            ]),
        );
        assert_eq!(
            keys(&engine),
            [("backup:status".into(), "backup: meter last succeeded 26 h ago; requests failed: Peer push pending; pricing failed: rsync: connection refused".into())]
        );

        for (error, age, fires) in [
            (Some("Off-site push pending"), h, false),
            (Some("Off-site push pending"), 2 * h, true),
            (Some("Off-site push failed"), 0, true),
            (None, 26 * h + 1, true),
            (None, 26 * h, false),
            (None, 0, false),
        ] {
            engine.evaluate(
                T0,
                &backup(vec![
                    ("meter", Some(T0), Some(T0), None),
                    ("r2", Some(T0 - age), Some(T0 - age), error),
                ]),
            );
            assert_eq!(
                keys(&engine).iter().any(|(key, _)| key == "backup:status"),
                fires
            );
        }

        engine.evaluate(
            T0,
            &Signals {
                meter_synced_at_ms: Some(T0 - 6 * MIN),
                ..Default::default()
            },
        );
        let found = keys(&engine);
        assert!(found.contains(&(
            "meter:sync".into(),
            "meter sync gap: no successful sync for 6 min".into()
        )));
    }

    #[test]
    fn retention_alerts_only_after_a_day_of_not_pruning() {
        let mut engine = Engine::load(Config::default());
        let h = 3_600_000;
        let retention = |status: &str, since: Option<i64>| crate::types::RequestRetention {
            status: status.into(),
            detail: since.map(|_| "rollup unverified: the request rollup has not passed".into()),
            skipped_since_ms: since,
            ..Default::default()
        };
        let signals = |api, meter| Signals {
            retention: vec![("api", Some(api)), ("meter", meter)],
            ..Default::default()
        };
        let active = |engine: &Engine| {
            engine
                .view()
                .active
                .into_iter()
                .map(|a| (a.key, a.summary))
                .collect::<Vec<_>>()
        };
        engine.evaluate(
            T0,
            &signals(
                retention("skipped", Some(T0 - 24 * h + 1)),
                Some(retention("ok", None)),
            ),
        );
        assert!(active(&engine).is_empty());
        engine.evaluate(
            T0,
            &signals(
                retention("ok", None),
                Some(retention("failed", Some(T0 - 26 * h))),
            ),
        );
        assert_eq!(
            active(&engine),
            [(
                "retention:meter".into(),
                "meter request retention not pruning for 26 h (failed): rollup unverified: the request rollup has not passed".into()
            )]
        );
        // An unreadable meter keeps the alert open; a pruning run clears it.
        engine.evaluate(T0 + h, &signals(retention("ok", None), None));
        assert_eq!(active(&engine).len(), 1);
        engine.evaluate(
            T0 + 2 * h,
            &signals(retention("ok", None), Some(retention("ok", None))),
        );
        assert!(active(&engine).is_empty());
    }

    #[test]
    fn source_parsers() {
        let status = br#"{"meter": {"last_success_ms": 5, "last_attempt_ms": 6, "size_bytes": 1,
            "integrity": "ok", "pushed_to_peer": true, "error": null}}"#;
        assert_eq!(
            parse_backup(status),
            Some(vec![BackupEntry {
                name: "meter".into(),
                last_success_ms: Some(5),
                last_attempt_ms: Some(6),
                recovery_point_ms: None,
                error: None,
            }])
        );
        assert_eq!(parse_backup(br#"{"meter": 3}"#), None);
        assert_eq!(parse_backup(b"not json"), None);
        assert!(Token::new(" \n").is_none());
        assert!(Token::new("xoxb bad").is_none());
        assert_eq!(
            format!("{:?}", Token::new("xoxb-secret")),
            "Some(Token(redacted))"
        );
        assert!(slack_url("ftp://x").is_err());
        assert_eq!(
            slack_url("http://127.0.0.1:9/api/").unwrap(),
            "http://127.0.0.1:9/api"
        );
    }

    fn console_power_signals(at: i64, temperature: f64, status: &str, percent: f64) -> Signals {
        use crate::devices::{Availability, DeviceAlertInput, Power};
        Signals {
            devices: Some(DeviceAlertInput::default()),
            remote_devices: vec![(
                "factory-console".into(),
                DeviceAlertInput {
                    fast_success_ms: Some(at),
                    cpu_temp_c: Some(Some(temperature)),
                    power: Some(Power {
                        availability: Availability::Available,
                        observed_at_ms: at,
                        adapter_online: Some(true),
                        battery_status: Some(status.into()),
                        battery_percent: Some(percent),
                        battery_power_w: Some(26.6),
                        detail: None,
                    }),
                    ..Default::default()
                },
            )],
            ..Default::default()
        }
    }

    fn console_alert(engine: &Engine, suffix: &str) -> bool {
        let view = engine.view();
        let alert = view
            .active
            .iter()
            .find(|alert| alert.key == format!("devices:factory-console:{suffix}"));
        if let Some(alert) = alert {
            assert_eq!(
                alert.severity,
                if suffix == "power:discharging-on-mains" {
                    AlertSeverity::Warning
                } else {
                    AlertSeverity::Critical
                }
            );
        }
        alert.is_some()
    }

    fn console_samples(
        engine: &mut Engine,
        steps: std::ops::RangeInclusive<i64>,
        temperature: f64,
        status: &str,
        percent: f64,
    ) {
        for step in steps {
            let at = T0 + step * 30_000;
            engine.evaluate(at, &console_power_signals(at, temperature, status, percent));
        }
    }

    #[test]
    fn sustained_heat_fires_at_fifteen_not_fourteen_minutes() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=28, 85.0, "Charging", 80.0);
        assert!(!console_alert(&engine, "cpu:temperature:sustained"));
        console_samples(&mut engine, 29..=30, 85.0, "Charging", 80.0);
        assert!(console_alert(&engine, "cpu:temperature:sustained"));
    }

    #[test]
    fn sustained_heat_eighty_four_restarts_count_at_minute_ten() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=19, 90.0, "Charging", 80.0);
        console_samples(&mut engine, 20..=20, 84.0, "Charging", 80.0);
        console_samples(&mut engine, 21..=50, 90.0, "Charging", 80.0);
        assert!(!console_alert(&engine, "cpu:temperature:sustained"));
        console_samples(&mut engine, 51..=51, 90.0, "Charging", 80.0);
        assert!(console_alert(&engine, "cpu:temperature:sustained"));
    }

    #[test]
    fn sustained_heat_clears_after_five_minutes_below_eighty() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=30, 85.0, "Charging", 80.0);
        console_samples(&mut engine, 31..=42, 82.0, "Charging", 80.0);
        assert!(console_alert(&engine, "cpu:temperature:sustained"));
        console_samples(&mut engine, 43..=51, 79.9, "Charging", 80.0);
        assert!(console_alert(&engine, "cpu:temperature:sustained"));
        console_samples(&mut engine, 52..=53, 79.9, "Charging", 80.0);
        assert!(!console_alert(&engine, "cpu:temperature:sustained"));
    }

    #[test]
    fn sustained_heat_stale_gap_restarts_fire_and_clear() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=20, 90.0, "Charging", 80.0);
        console_samples(&mut engine, 25..=54, 90.0, "Charging", 80.0);
        assert!(!console_alert(&engine, "cpu:temperature:sustained"));
        console_samples(&mut engine, 55..=55, 90.0, "Charging", 80.0);
        assert!(console_alert(&engine, "cpu:temperature:sustained"));
        console_samples(&mut engine, 56..=64, 70.0, "Charging", 80.0);
        console_samples(&mut engine, 69..=78, 70.0, "Charging", 80.0);
        assert!(console_alert(&engine, "cpu:temperature:sustained"));
        console_samples(&mut engine, 79..=79, 70.0, "Charging", 80.0);
        assert!(!console_alert(&engine, "cpu:temperature:sustained"));
    }

    #[test]
    fn discharging_on_mains_fires_at_ten_not_nine_minutes() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=18, 70.0, "Discharging", 80.0);
        assert!(!console_alert(&engine, "power:discharging-on-mains"));
        console_samples(&mut engine, 19..=20, 70.0, "Discharging", 80.0);
        assert!(console_alert(&engine, "power:discharging-on-mains"));
    }

    #[test]
    fn discharging_on_mains_clears_after_five_minutes_not_discharging() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=20, 70.0, "Discharging", 80.0);
        console_samples(&mut engine, 21..=29, 70.0, "Charging", 80.0);
        assert!(console_alert(&engine, "power:discharging-on-mains"));
        console_samples(&mut engine, 30..=31, 70.0, "Charging", 80.0);
        assert!(!console_alert(&engine, "power:discharging-on-mains"));
    }

    #[test]
    fn discharging_on_mains_stale_gap_restarts_fire_and_clear() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=18, 70.0, "Discharging", 80.0);
        console_samples(&mut engine, 21..=40, 70.0, "Discharging", 80.0);
        assert!(!console_alert(&engine, "power:discharging-on-mains"));
        console_samples(&mut engine, 41..=41, 70.0, "Discharging", 80.0);
        assert!(console_alert(&engine, "power:discharging-on-mains"));
        console_samples(&mut engine, 42..=50, 70.0, "Charging", 80.0);
        console_samples(&mut engine, 53..=62, 70.0, "Charging", 80.0);
        assert!(console_alert(&engine, "power:discharging-on-mains"));
        console_samples(&mut engine, 63..=63, 70.0, "Charging", 80.0);
        assert!(!console_alert(&engine, "power:discharging-on-mains"));
    }

    #[test]
    fn battery_low_fires_below_thirty_and_clears_at_thirty_five() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=0, 70.0, "Discharging", 30.0);
        assert!(!console_alert(&engine, "power:battery-low"));
        console_samples(&mut engine, 1..=1, 70.0, "Discharging", 29.9);
        assert!(console_alert(&engine, "power:battery-low"));
        console_samples(&mut engine, 2..=2, 70.0, "Discharging", 34.9);
        assert!(console_alert(&engine, "power:battery-low"));
        console_samples(&mut engine, 3..=3, 70.0, "Discharging", 35.0);
        assert!(!console_alert(&engine, "power:battery-low"));
    }

    #[test]
    fn battery_low_requires_discharging_and_clears_when_charging() {
        let mut engine = Engine::load(Config::default());
        console_samples(&mut engine, 0..=0, 70.0, "Charging", 25.0);
        assert!(!console_alert(&engine, "power:battery-low"));
        console_samples(&mut engine, 1..=1, 70.0, "Discharging", 25.0);
        assert!(console_alert(&engine, "power:battery-low"));
        console_samples(&mut engine, 2..=2, 70.0, "Charging", 25.0);
        assert!(!console_alert(&engine, "power:battery-low"));
    }

    #[test]
    fn battery_low_stale_gap_neither_fires_nor_clears() {
        let mut engine = Engine::load(Config::default());
        let stale = console_power_signals(T0, 70.0, "Discharging", 25.0);
        engine.evaluate(T0 + 60_000, &stale);
        assert!(!console_alert(&engine, "power:battery-low"));
        console_samples(&mut engine, 3..=3, 70.0, "Discharging", 25.0);
        assert!(console_alert(&engine, "power:battery-low"));
        let stale = console_power_signals(T0 + 3 * 30_000, 70.0, "Charging", 40.0);
        engine.evaluate(T0 + 5 * 30_000, &stale);
        assert!(console_alert(&engine, "power:battery-low"));
        console_samples(&mut engine, 6..=6, 70.0, "Charging", 40.0);
        assert!(!console_alert(&engine, "power:battery-low"));
    }

    #[test]
    fn console_heat_and_power_thresholds_and_recovery() {
        let mut engine = Engine::load(Config::default());
        let heat = "cpu:temperature:sustained";
        let mains = "power:discharging-on-mains";
        let low = "power:battery-low";
        for step in -31..0 {
            let at = T0 + step * 30_000;
            let mut signals = console_power_signals(at, 84.9, "Discharging", 50.0);
            signals.remote_devices[0]
                .1
                .power
                .as_mut()
                .unwrap()
                .adapter_online = Some(false);
            engine.evaluate(at, &signals);
            assert!(!console_alert(&engine, heat));
            assert!(!console_alert(&engine, mains));
        }
        engine.evaluate(T0, &console_power_signals(T0, 85.0, "Discharging", 30.0));
        assert!(!console_alert(&engine, low));
        for step in 1..=30 {
            let at = T0 + step * 30_000;
            engine.evaluate(at, &console_power_signals(at, 85.0, "Discharging", 29.9));
            assert_eq!(console_alert(&engine, heat), step >= 30, "heat step {step}");
            assert_eq!(
                console_alert(&engine, mains),
                step >= 20,
                "mains step {step}"
            );
            assert!(console_alert(&engine, low));
        }
        // Neither the heat dead band nor losing mains while discharging is recovery.
        for step in 31..=41 {
            let at = T0 + step * 30_000;
            let mut signals = console_power_signals(at, 80.0, "Discharging", 34.9);
            signals.remote_devices[0]
                .1
                .power
                .as_mut()
                .unwrap()
                .adapter_online = Some(false);
            engine.evaluate(at, &signals);
            assert!(console_alert(&engine, heat));
            assert!(console_alert(&engine, mains));
            assert!(console_alert(&engine, low));
        }
        let at = T0 + 42 * 30_000;
        engine.evaluate(at, &console_power_signals(at, 79.9, "Discharging", 35.0));
        assert!(!console_alert(&engine, low));
        for step in 43..=53 {
            let at = T0 + step * 30_000;
            engine.evaluate(at, &console_power_signals(at, 79.9, "Charging", 25.0));
            assert_eq!(console_alert(&engine, heat), step < 52);
            assert_eq!(console_alert(&engine, mains), step < 53);
            assert!(!console_alert(&engine, low));
        }
    }

    #[test]
    fn console_stale_and_unsupported_samples_reset_fire_and_clear_timers() {
        for unavailable in [
            crate::devices::Availability::Stale,
            crate::devices::Availability::Unsupported,
        ] {
            let mut engine = Engine::load(Config::default());
            for step in 0..=18 {
                let at = T0 + step * 30_000;
                engine.evaluate(at, &console_power_signals(at, 90.0, "Discharging", 25.0));
            }
            let at = T0 + 19 * 30_000;
            let mut gap = console_power_signals(at, 90.0, "Charging", 90.0);
            gap.remote_devices[0].1.cpu_temp_c = Some(None);
            gap.remote_devices[0].1.power.as_mut().unwrap().availability = unavailable;
            engine.evaluate(at, &gap);
            assert!(console_alert(&engine, "power:battery-low"));
            for step in 20..=50 {
                let at = T0 + step * 30_000;
                engine.evaluate(at, &console_power_signals(at, 90.0, "Discharging", 25.0));
                assert_eq!(
                    console_alert(&engine, "power:discharging-on-mains"),
                    step >= 40
                );
                assert_eq!(
                    console_alert(&engine, "cpu:temperature:sustained"),
                    step >= 50
                );
            }
            for step in 51..=59 {
                let at = T0 + step * 30_000;
                engine.evaluate(at, &console_power_signals(at, 79.0, "Charging", 25.0));
            }
            // No evaluation during a long sample gap must also restart recovery.
            for step in 64..=74 {
                let at = T0 + step * 30_000;
                engine.evaluate(at, &console_power_signals(at, 79.0, "Charging", 25.0));
                assert_eq!(
                    console_alert(&engine, "cpu:temperature:sustained"),
                    step < 74
                );
                assert_eq!(
                    console_alert(&engine, "power:discharging-on-mains"),
                    step < 74
                );
            }
        }
        let mut engine = Engine::load(Config::default());
        let frozen = console_power_signals(T0, 90.0, "Discharging", 50.0);
        for step in 0..=30 {
            engine.evaluate(T0 + step * 30_000, &frozen);
        }
        assert!(!console_alert(&engine, "cpu:temperature:sustained"));
        assert!(!console_alert(&engine, "power:discharging-on-mains"));
    }

    #[tokio::test]
    async fn backup_status_failures_and_freshness_reach_slack() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        pricing::migrate(dir.path().join("pricing.db")).unwrap();
        let mut state = AppState::new(
            "http://127.0.0.1:1".into(),
            dir.path().join("requests.db"),
            dir.path().join("pricing.db"),
            fleet::Config { nodes: vec![] },
        )
        .await
        .unwrap();
        state.backup_status = dir.path().join("backup.json");
        let healthy = json!({
            "meter": {"last_success_ms": T0},
            "r2": {"last_success_ms": T0, "recovery_point_ms": T0}
        })
        .to_string();
        for (case, contents, expected) in [
            ("missing", None, "unavailable"),
            ("unreadable", Some(healthy.clone()), "unavailable"),
            ("malformed", Some("not json".into()), "unavailable"),
            ("empty", Some("{}".into()), "unavailable"),
            ("oversize", Some(" ".repeat(1_000_001)), "unavailable"),
            ("stale local", Some(json!({"meter": {"last_success_ms": T0 - 26 * 3_600_000 - 1}}).to_string()), "meter last succeeded"),
            ("offsite failure", Some(json!({"r2": {"last_success_ms": T0, "recovery_point_ms": T0, "error": "Off-site push failed"}}).to_string()), "Off-site push failed"),
            ("stale offsite", Some(json!({"r2": {"last_success_ms": T0, "recovery_point_ms": T0 - 26 * 3_600_000 - 1}}).to_string()), "r2 recovery point"),
            ("peer failure", Some(json!({"meter": {"last_success_ms": T0}, "peer": {"last_success_ms": T0, "state": "failed", "error": "Peer push to factory-console failed: timeout"}}).to_string()), "peer failed: Peer push to factory-console failed"),
        ] {
            if let Some(contents) = contents {
                std::fs::write(&state.backup_status, contents).unwrap();
            } else {
                let _ = std::fs::remove_file(&state.backup_status);
            }
            if case == "unreadable" {
                std::fs::set_permissions(&state.backup_status, std::fs::Permissions::from_mode(0o0)).unwrap();
                assert_eq!(std::fs::read(&state.backup_status).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            }
            let (slack, url) = fake_slack().await;
            let mut engine = Engine::load(config(&url, None, true));
            let signals = Signals { backup: state.alert_signals().await.backup, ..Default::default() };
            engine.tick(T0, &signals).await;
            let active = engine.view().active;
            assert_eq!(active.len(), 1, "{case}");
            assert_eq!(active[0].key, "backup:status", "{case}");
            assert!(active[0].summary.contains(expected), "{case}: {}", active[0].summary);
            assert!(slack.posts.lock().unwrap()[0].to_string().contains(expected), "{case}");
            engine.tick(T0 + 1, &signals).await;
            assert_eq!(slack.posts.lock().unwrap().len(), 1, "{case}: duplicate notification");
            if case == "unreadable" {
                std::fs::set_permissions(&state.backup_status, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            std::fs::write(&state.backup_status, &healthy).unwrap();
            engine.tick(T0 + MIN, &Signals { backup: state.alert_signals().await.backup, ..Default::default() }).await;
            assert!(engine.view().active.is_empty(), "{case}: recovery");
            assert!(slack.posts.lock().unwrap().len() > 1, "{case}: recovery notification");
        }
        state.db.close().await.unwrap();
    }

    #[tokio::test]
    async fn deploy_status_failures_and_freshness_reach_slack() {
        let dir = tempfile::tempdir().unwrap();
        pricing::migrate(dir.path().join("pricing.db")).unwrap();
        let mut state = AppState::new(
            "http://127.0.0.1:1".into(),
            dir.path().join("requests.db"),
            dir.path().join("pricing.db"),
            fleet::Config { nodes: vec![] },
        )
        .await
        .unwrap();
        state.deploy_status = dir.path().join("deploy.json");
        let main = "abc1234".to_owned() + &"0".repeat(33);
        let bad = "def5678".to_owned() + &"f".repeat(33);
        let status = |checked: i64, ci: &str, failure: Value| {
            json!({"checked_at_ms": checked, "main_sha": main, "ci": ci, "deploy_failure": failure})
                .to_string()
        };
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let mut step = async |now: i64, contents: Option<String>| {
            match contents {
                Some(contents) => std::fs::write(&state.deploy_status, contents).unwrap(),
                None => std::fs::remove_file(&state.deploy_status).unwrap(),
            }
            let signals = Signals {
                deploy: state.alert_signals().await.deploy,
                ..Default::default()
            };
            engine.tick(now, &signals).await;
            engine
                .view()
                .active
                .into_iter()
                .map(|a| (a.key, a.summary))
                .collect::<Vec<_>>()
        };
        let failure = json!({"sha": bad, "components": ["factory-api", "kiosk"], "detail": "health check\n  failed"});
        let keys =
            |active: &[(String, String)]| active.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();

        // Pending CI and a 14-minute-old check are healthy.
        assert!(
            step(T0, Some(status(T0, "pending", Value::Null)))
                .await
                .is_empty()
        );
        assert!(
            step(T0 + 14 * MIN, Some(status(T0, "success", Value::Null)))
                .await
                .is_empty()
        );
        // A red main alerts only once it has stayed red for 30 min.
        assert!(
            step(
                T0 + 15 * MIN,
                Some(status(T0 + 15 * MIN, "failure", Value::Null))
            )
            .await
            .is_empty()
        );
        assert!(
            step(
                T0 + 44 * MIN,
                Some(status(T0 + 44 * MIN, "failure", Value::Null))
            )
            .await
            .is_empty()
        );
        let active = step(
            T0 + 45 * MIN,
            Some(status(T0 + 45 * MIN, "failure", Value::Null)),
        )
        .await;
        assert_eq!(
            active,
            [(
                "deploy:main_red".into(),
                "main abc1234 failed CI; auto-deploy is holding the running build".into()
            )]
        );
        assert!(
            step(
                T0 + 46 * MIN,
                Some(status(T0 + 46 * MIN, "success", Value::Null))
            )
            .await
            .is_empty()
        );
        let active = step(
            T0 + 47 * MIN,
            Some(status(T0 + 47 * MIN, "success", failure.clone())),
        )
        .await;
        assert_eq!(
            active,
            [(
                "deploy:failed".into(),
                "auto-deploy of def5678 rolled back factory-api, kiosk: health check failed".into()
            )]
        );
        // A green check resets the 30 min: red again from 48 min.
        assert!(
            step(
                T0 + 48 * MIN,
                Some(status(T0 + 48 * MIN, "failure", Value::Null))
            )
            .await
            .is_empty()
        );
        let active = step(
            T0 + 80 * MIN,
            Some(status(T0 + 48 * MIN, "failure", failure.clone())),
        )
        .await;
        assert_eq!(
            keys(&active),
            ["deploy:failed", "deploy:main_red", "deploy:stale"]
        );
        assert_eq!(active[2].1, "auto-deploy has not checked main for 32 min");
        // Each deploy alert links the exact commit and its checks.
        let opened = slack.posts.lock().unwrap().clone();
        let failed = opened
            .iter()
            .rev()
            .find(|p| {
                p["text"]
                    .as_str()
                    .unwrap()
                    .contains("Deploy failed and was rolled back")
            })
            .unwrap();
        assert_eq!(
            shape(failed)["buttons"],
            json!([
                "Open dashboard https://factory-gpu.bearded-pompano.ts.net/devices/factory-gpu",
                format!("GitHub run {}/commit/{bad}/checks", messages::REPO_URL),
                format!("GitHub commit {}/commit/{bad}", messages::REPO_URL),
            ])
        );
        let posts = slack.posts.lock().unwrap().len();

        // Unreadable or malformed files hold every open deploy alert without reposting.
        let short_sha = status(T0, "success", Value::Null).replace(&main, "abc1234");
        let unknown_component =
            json!({"checked_at_ms": T0 + 81 * MIN, "main_sha": main, "ci": "success",
            "deploy_failure": {"sha": bad, "components": ["database"], "detail": "x"}})
            .to_string();
        let missing_field =
            json!({"checked_at_ms": T0 + 81 * MIN, "main_sha": main, "ci": "success"}).to_string();
        for contents in [
            None,
            Some("not json".into()),
            Some(status(T0 + 81 * MIN, "red", Value::Null)),
            Some(status(T0 + 81 * MIN, "SUCCESS", Value::Null)),
            Some(short_sha),
            Some(unknown_component),
            Some(missing_field),
            Some(" ".repeat(1_000_001)),
        ] {
            let held = step(T0 + 81 * MIN, contents.clone()).await;
            assert_eq!(keys(&held), keys(&active), "{contents:?}");
        }
        assert_eq!(slack.posts.lock().unwrap().len(), posts);
        assert!(
            step(
                T0 + 82 * MIN,
                Some(status(T0 + 82 * MIN, "success", Value::Null))
            )
            .await
            .is_empty()
        );
        assert_eq!(
            slack.posts.lock().unwrap().len(),
            posts + 6,
            "three recoveries, each a thread reply and a parent update"
        );
        state.db.close().await.unwrap();
    }

    #[tokio::test]
    async fn battery_low_background_loop_uses_latest_snapshot_between_collections() {
        let dir = tempfile::tempdir().unwrap();
        pricing::migrate(dir.path().join("pricing.db")).unwrap();
        let mut state = AppState::new(
            "http://127.0.0.1:1".into(),
            dir.path().join("requests.db"),
            dir.path().join("pricing.db"),
            fleet::Config { nodes: vec![] },
        )
        .await
        .unwrap();
        state.backup_status = dir.path().join("backup.json");
        state.remote = Arc::new(crate::devices_ingest::Registry::new(
            crate::device_auth::Tokens::new(dir.path().join("device-tokens")),
        ));
        let task = state.start_alerts().unwrap();
        for (status, percent, expected) in [("Discharging", 25.0, true), ("Charging", 40.0, false)]
        {
            let now = now_ms();
            let mut view = crate::devices::unavailable(now);
            view.device.collector.fast_ok = true;
            view.device.collector.last_fast_ms = Some(now);
            view.device.power = console_power_signals(now, 70.0, status, percent)
                .remote_devices
                .remove(0)
                .1
                .power;
            *state.devices_latest.write().await = Some(view);
            state.ups_changed.notify_one();
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let alerts = state.alerts.view.read().await;
                    let low = alerts
                        .active
                        .iter()
                        .find(|alert| alert.key == "devices:power:battery-low");
                    if let Some(alert) = low {
                        assert_eq!(alert.severity, AlertSeverity::Critical);
                    }
                    if low.is_some() == expected {
                        break;
                    }
                    drop(alerts);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            if result.is_err() {
                task.abort();
            }
            assert!(
                result.is_ok(),
                "battery-low did not update before the next 30s collection"
            );
        }
        state.shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn console_alerts_deliver_once_and_survive_restart() {
        let (slack, url) = fake_slack().await;
        let directory = tempfile::tempdir().unwrap();
        let cfg = config(&url, Some(directory.path().join("alerts.json")), true);
        let mut engine = Engine::load(cfg.clone());
        for step in 0..=30 {
            let at = T0 + step * 30_000;
            engine
                .tick(at, &console_power_signals(at, 90.0, "Discharging", 25.0))
                .await;
        }
        for summary in [
            "CPU temperature at or above 85 C",
            "battery discharging on mains",
            "battery below 30%",
        ] {
            assert_eq!(
                slack
                    .posts
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|post| post.to_string().contains(summary))
                    .count(),
                1
            );
        }
        let posts = slack.posts.lock().unwrap().len();
        let mut engine = Engine::load(cfg);
        engine
            .tick(
                T0 + 31 * 30_000,
                &console_power_signals(T0 + 31 * 30_000, 90.0, "Discharging", 25.0),
            )
            .await;
        assert_eq!(slack.posts.lock().unwrap().len(), posts);
        for step in 32..=42 {
            let at = T0 + step * 30_000;
            engine
                .tick(at, &console_power_signals(at, 70.0, "Full", 100.0))
                .await;
        }
        for suffix in [
            "cpu:temperature:sustained",
            "power:discharging-on-mains",
            "power:battery-low",
        ] {
            assert!(!console_alert(&engine, suffix));
            assert!(
                engine
                    .view()
                    .recent
                    .iter()
                    .any(|a| a.key == format!("devices:factory-console:{suffix}"))
            );
        }
        assert!(
            slack
                .posts
                .lock()
                .unwrap()
                .iter()
                .any(|post| post.get("thread_ts").is_some())
        );
    }

    #[test]
    fn remote_device_alerts_are_per_device_and_defer_to_the_node_alert() {
        use crate::devices::{DeviceAlertInput, FsPressure};
        let mut engine = Engine::load(Config {
            state_path: None,
            channel: "C-test".into(),
            slack_url: "http://127.0.0.1:1/api".into(),
            token: None,
            ..Config::default()
        });
        let input = |at: i64, cpu: f64, space: f64| DeviceAlertInput {
            fast_success_ms: Some(at),
            cpu_temp_c: Some(Some(cpu)),
            filesystems: Some(vec![FsPressure {
                id: "root".into(),
                space_percent: Some(space),
                inode_percent: Some(10.0),
                fill: None,
            }]),
            smart: Some(vec![]),
            unsafe_shutdowns: BTreeMap::new(),
            ..Default::default()
        };
        let signals = |gpu: DeviceAlertInput,
                       console: DeviceAlertInput,
                       console_online: bool,
                       at: i64| Signals {
            devices: Some(gpu),
            remote_devices: vec![("factory-console".into(), console)],
            ..fleet(at, console_online, true)
        };
        let keys = |engine: &Engine| {
            let mut keys: Vec<_> = engine
                .view()
                .active
                .iter()
                .map(|open| (open.key.clone(), open.summary.clone()))
                .collect();
            keys.sort();
            keys
        };
        // A hot console does not touch factory-gpu keys, and the reverse.
        for at in [T0, T0 + 120_000] {
            engine.evaluate(
                at,
                &signals(input(at, 50.0, 10.0), input(at, 96.0, 96.0), true, at),
            );
        }
        assert_eq!(
            keys(&engine),
            vec![(
                "devices:factory-console:cpu:temperature:critical".to_string(),
                "factory-console: CPU temperature 96 C (critical 95 C)".to_string()
            )]
        );
        let at = T0 + 600_000;
        engine.evaluate(
            at,
            &signals(input(at, 50.0, 10.0), input(at, 50.0, 96.0), true, at),
        );
        let open: Vec<_> = keys(&engine).into_iter().map(|(key, _)| key).collect();
        assert_eq!(open, ["devices:factory-console:fs:root:space:critical",]);
        // The console stops sending: telemetry fires after 2 minutes for that device only.
        let last = at;
        let at = last + 120_000;
        engine.evaluate(
            at,
            &signals(input(at, 50.0, 10.0), input(last, 50.0, 10.0), true, at),
        );
        let open: Vec<_> = keys(&engine).into_iter().map(|(key, _)| key).collect();
        assert!(open.contains(&"devices:factory-console:telemetry".to_string()));
        assert!(!open.contains(&"devices:telemetry".to_string()));
        // Fleet reports the node offline: the node alert owns it, the open one holds.
        engine.evaluate(
            at + 30_000,
            &signals(
                input(at, 50.0, 10.0),
                input(last, 50.0, 10.0),
                false,
                at + 30_000,
            ),
        );
        let open: Vec<_> = keys(&engine).into_iter().map(|(key, _)| key).collect();
        assert!(open.contains(&"devices:factory-console:telemetry".to_string()));
        // Recovery clears it.
        let back = at + 60_000;
        engine.evaluate(
            back,
            &signals(input(back, 50.0, 10.0), input(back, 50.0, 10.0), true, back),
        );
        assert!(
            !keys(&engine)
                .iter()
                .any(|(key, _)| key.ends_with("telemetry"))
        );

        // A never-seen remote device that stays offline does not open telemetry beside node:… .
        let mut quiet = Engine::load(Config {
            state_path: None,
            channel: "C-test".into(),
            slack_url: "http://127.0.0.1:1/api".into(),
            token: None,
            ..Config::default()
        });
        for at in [T0, T0 + 130_000] {
            quiet.evaluate(
                at,
                &signals(
                    input(at, 50.0, 10.0),
                    DeviceAlertInput::default(),
                    false,
                    at,
                ),
            );
        }
        assert!(
            !keys(&quiet)
                .iter()
                .any(|(key, _)| key.starts_with("devices:"))
        );
        for at in [T0 + 140_000, T0 + 270_000] {
            quiet.evaluate(
                at,
                &signals(input(at, 50.0, 10.0), DeviceAlertInput::default(), true, at),
            );
        }
        assert!(
            keys(&quiet)
                .iter()
                .any(|(key, _)| key == "devices:factory-console:telemetry")
        );
    }

    #[test]
    fn factory_mac_alerts_only_on_low_free_disk_with_hysteresis() {
        use crate::devices::{Availability, DeviceAlertInput, FsPressure};
        use crate::macos::{AlertInput, DataVolume};
        let mut engine = Engine::load(Config {
            state_path: None,
            channel: "C-test".into(),
            slack_url: "http://127.0.0.1:1/api".into(),
            token: None,
            ..Config::default()
        });
        const GIB: i64 = 1 << 30;
        // Every generic remote condition is bad: hot CPU, a full filesystem, failing SMART.
        let mac = |sample_ms: i64, free: Option<f64>| DeviceAlertInput {
            fast_success_ms: Some(sample_ms),
            cpu_temp_c: Some(Some(99.0)),
            filesystems: Some(vec![FsPressure {
                id: "/dev/disk3s5\t/System/Volumes/Data".into(),
                space_percent: Some(99.0),
                inode_percent: Some(99.0),
                fill: None,
            }]),
            smart: Some(vec![crate::devices::SmartPressure {
                id: "disk0".into(),
                unhealthy: Some(true),
            }]),
            macos: free.map(|percent| AlertInput {
                sample_ms,
                data_volume: DataVolume {
                    availability: Availability::Available,
                    observed_at_ms: sample_ms,
                    mountpoint: Some("/System/Volumes/Data".into()),
                    size_bytes: Some(228 * GIB),
                    free_bytes: Some((228.0 * percent / 100.0) as i64 * GIB),
                    free_percent: Some(percent),
                    detail: None,
                },
            }),
            ..Default::default()
        };
        let signals = |at: i64, input: DeviceAlertInput, online: bool| {
            let mut signals = Signals {
                devices: Some(DeviceAlertInput {
                    fast_success_ms: Some(at),
                    ..Default::default()
                }),
                remote_devices: vec![(crate::macos::DEVICE_ID.into(), input)],
                ..fleet(at, true, true)
            };
            let nodes = &mut signals.fleet.as_mut().unwrap().nodes;
            let mut node = nodes[1].clone();
            node.name = crate::macos::DEVICE_ID.into();
            node.satellite = true;
            node.online = online;
            node.services = vec![];
            nodes.push(node);
            signals
        };
        let mac_keys = |engine: &Engine| {
            engine
                .view()
                .active
                .iter()
                .filter(|open| open.key.starts_with("devices:factory-mac:"))
                .map(|open| (open.key.clone(), open.summary.clone()))
                .collect::<Vec<_>>()
        };
        // Live samples every 15 s from minute `from` through minute `to`.
        let run = |engine: &mut Engine, from: i64, to: i64, free: Option<f64>, online: bool| {
            for at in (T0 + from * MIN..=T0 + to * MIN).step_by(15_000) {
                engine.evaluate(at, &signals(at, mac(at, free), online));
            }
        };
        // Exactly 10 % and an unsent sample are not low; no generic alert ever opens.
        run(&mut engine, 0, 12, Some(10.0), true);
        run(&mut engine, 13, 20, None, true);
        assert!(mac_keys(&engine).is_empty(), "{:?}", mac_keys(&engine));
        // Under 10 % opens after 10 min of samples, not before.
        run(&mut engine, 21, 30, Some(9.5), true);
        let almost = T0 + 31 * MIN - 15_000;
        engine.evaluate(almost, &signals(almost, mac(almost, Some(9.5)), true));
        assert!(mac_keys(&engine).is_empty());
        run(&mut engine, 31, 31, Some(9.5), true);
        assert_eq!(
            mac_keys(&engine),
            [(
                "devices:factory-mac:disk:low_free".to_string(),
                "factory-mac: data volume low on free space: 9.5% free (21.0 GiB of 228.0 GiB), under 10% for 10 min".to_string()
            )]
        );
        // Offline, stale and between the thresholds all hold; none clears it.
        run(&mut engine, 40, 50, Some(20.0), false);
        for at in (T0 + 51 * MIN..T0 + 60 * MIN).step_by(15_000) {
            engine.evaluate(
                at,
                &signals(at, mac(T0 + 51 * MIN - 60_000, Some(20.0)), true),
            );
        }
        run(&mut engine, 60, 90, Some(12.0), true);
        assert_eq!(mac_keys(&engine).len(), 1);
        // 15 % for 10 min clears; less does not.
        run(&mut engine, 91, 100, Some(15.0), true);
        let almost = T0 + 101 * MIN - 15_000;
        engine.evaluate(almost, &signals(almost, mac(almost, Some(15.0)), true));
        assert_eq!(mac_keys(&engine).len(), 1);
        run(&mut engine, 101, 101, Some(15.0), true);
        assert!(mac_keys(&engine).is_empty());
        // While offline, low free space never opens it.
        run(&mut engine, 110, 140, Some(5.0), false);
        assert!(mac_keys(&engine).is_empty());
        // Being off is only the satellite's info notice, as for every satellite.
        let view = engine.view();
        let node: Vec<_> = view
            .active
            .iter()
            .filter(|open| open.key == "node:factory-mac")
            .collect();
        assert_eq!(node.len(), 1);
        assert_eq!(node[0].severity, AlertSeverity::Info);
    }

    #[test]
    fn device_alerts_debounce_hold_and_hysteresis() {
        use crate::devices::{DeviceAlertInput, FsPressure, SmartPressure};
        let mut engine = Engine::load(Config {
            state_path: None,
            channel: "C-test".into(),
            slack_url: "http://127.0.0.1:1/api".into(),
            token: None,
            ..Config::default()
        });
        let signals = |input: DeviceAlertInput| Signals {
            devices: Some(input),
            ..Default::default()
        };
        let fresh = |at: i64, cpu: Option<Option<f64>>, filesystems, smart| DeviceAlertInput {
            fast_success_ms: Some(at),
            cpu_temp_c: cpu,
            filesystems,
            smart,
            unsafe_shutdowns: BTreeMap::new(),
            ..Default::default()
        };
        let quiet_fs = Some(vec![FsPressure {
            id: "root".into(),
            space_percent: Some(10.0),
            inode_percent: Some(10.0),
            fill: None,
        }]);
        let quiet_smart = Some(vec![SmartPressure {
            id: "wwn-a".into(),
            unhealthy: Some(false),
        }]);
        let keys = |engine: &Engine| {
            engine
                .view()
                .active
                .iter()
                .map(|open| open.key.clone())
                .collect::<Vec<_>>()
        };
        engine.evaluate(
            T0,
            &signals(fresh(
                T0,
                Some(Some(70.0)),
                quiet_fs.clone(),
                quiet_smart.clone(),
            )),
        );
        assert!(keys(&engine).is_empty());
        engine.evaluate(T0, &signals(DeviceAlertInput::default()));
        assert!(keys(&engine).is_empty());
        engine.evaluate(T0 + 120_000, &signals(DeviceAlertInput::default()));
        assert_eq!(keys(&engine), vec!["devices:telemetry".to_string()]);
        engine.evaluate(T0 + 130_000, &Signals::default());
        assert_eq!(keys(&engine), vec!["devices:telemetry".to_string()]);
        engine.evaluate(
            T0 + 140_000,
            &signals(fresh(
                T0 + 140_000,
                Some(Some(70.0)),
                quiet_fs.clone(),
                quiet_smart.clone(),
            )),
        );
        assert!(keys(&engine).is_empty());

        let hot = fresh(
            T0 + 140_000,
            Some(Some(96.0)),
            quiet_fs.clone(),
            quiet_smart.clone(),
        );
        engine.evaluate(T0 + 140_000, &signals(hot));
        assert!(keys(&engine).iter().all(|key| !key.contains("temperature")));
        engine.evaluate(
            T0 + 260_000,
            &signals(fresh(
                T0 + 260_000,
                Some(Some(96.0)),
                quiet_fs.clone(),
                quiet_smart.clone(),
            )),
        );
        assert!(keys(&engine).contains(&"devices:cpu:temperature:critical".into()));
        engine.evaluate(
            T0 + 270_000,
            &signals(fresh(T0, None, None, quiet_smart.clone())),
        );
        let aged = keys(&engine);
        assert!(aged.contains(&"devices:telemetry".into()));
        assert!(aged.contains(&"devices:cpu:temperature:critical".into()));
        engine.evaluate(
            T0 + 280_000,
            &signals(fresh(
                T0 + 280_000,
                Some(Some(92.0)),
                quiet_fs.clone(),
                quiet_smart.clone(),
            )),
        );
        assert!(keys(&engine).contains(&"devices:cpu:temperature:critical".into()));
        assert!(!keys(&engine).contains(&"devices:telemetry".into()));
        engine.evaluate(
            T0 + 290_000,
            &signals(fresh(
                T0 + 290_000,
                Some(Some(82.0)),
                quiet_fs.clone(),
                quiet_smart.clone(),
            )),
        );
        assert!(!keys(&engine).iter().any(|key| key.contains("critical")));
        engine.evaluate(
            T0 + 290_000 + 5 * MIN,
            &signals(fresh(
                T0 + 290_000 + 5 * MIN,
                Some(Some(82.0)),
                quiet_fs.clone(),
                quiet_smart.clone(),
            )),
        );
        assert!(keys(&engine).contains(&"devices:cpu:temperature:warning".into()));
        engine.evaluate(
            T0 + 700_000,
            &signals(fresh(
                T0 + 700_000,
                Some(None),
                quiet_fs.clone(),
                quiet_smart.clone(),
            )),
        );
        assert!(keys(&engine).iter().all(|key| !key.contains("temperature")));

        let full = fresh(
            T0 + 700_000,
            Some(Some(70.0)),
            Some(vec![FsPressure {
                id: "root".into(),
                space_percent: Some(96.0),
                inode_percent: Some(96.0),
                fill: None,
            }]),
            quiet_smart.clone(),
        );
        engine.evaluate(T0 + 700_000, &signals(full.clone()));
        assert!(keys(&engine).iter().all(|key| !key.contains("devices:fs:")));
        engine.evaluate(
            T0 + 700_000 + 10 * MIN,
            &signals(fresh(
                T0 + 700_000 + 10 * MIN,
                Some(Some(70.0)),
                full.filesystems.clone(),
                quiet_smart.clone(),
            )),
        );
        let pressure = keys(&engine);
        assert!(pressure.contains(&"devices:fs:root:space:critical".into()));
        assert!(pressure.contains(&"devices:fs:root:inodes:critical".into()));
        engine.evaluate(
            T0 + 700_000 + 11 * MIN,
            &signals(fresh(
                T0 + 700_000 + 11 * MIN,
                Some(Some(70.0)),
                None,
                quiet_smart.clone(),
            )),
        );
        assert!(keys(&engine).contains(&"devices:fs:root:space:critical".into()));

        let bad = fresh(
            T0 + 1_500_000,
            Some(Some(70.0)),
            quiet_fs.clone(),
            Some(vec![SmartPressure {
                id: "wwn-a".into(),
                unhealthy: Some(true),
            }]),
        );
        engine.evaluate(T0 + 1_500_000, &signals(bad.clone()));
        assert!(keys(&engine).iter().all(|key| !key.contains("smart")));
        engine.evaluate(
            T0 + 1_560_000,
            &signals(fresh(
                T0 + 1_560_000,
                Some(Some(70.0)),
                quiet_fs.clone(),
                bad.smart.clone(),
            )),
        );
        assert!(keys(&engine).contains(&"devices:smart:wwn-a".into()));
        engine.evaluate(
            T0 + 1_570_000,
            &signals(fresh(
                T0 + 1_570_000,
                Some(Some(70.0)),
                quiet_fs.clone(),
                quiet_smart.clone(),
            )),
        );
        assert!(keys(&engine).contains(&"devices:smart:wwn-a".into()));
        engine.evaluate(
            T0 + 1_690_000,
            &signals(fresh(
                T0 + 1_690_000,
                Some(Some(70.0)),
                quiet_fs,
                quiet_smart,
            )),
        );
        assert!(keys(&engine).iter().all(|key| !key.contains("smart")));
    }

    fn network_event(state: LinkState, started_ms: i64) -> NetworkEvent {
        NetworkEvent {
            id: 1,
            state,
            started_ms,
            ended_ms: None,
            end_reason: None,
            peak_loss_percent: Some(100.0),
            peak_rtt_us: None,
            peak_mdev_us: None,
        }
    }
    fn network(input: NetworkAlertInput) -> Signals {
        Signals {
            network: Some(input),
            ..Default::default()
        }
    }
    fn open_network(state: LinkState, started_ms: i64) -> Signals {
        network(NetworkAlertInput {
            open_event: Some(network_event(state, started_ms)),
            ..Default::default()
        })
    }
    fn active(engine: &Engine) -> Vec<(String, AlertSeverity, String, i64)> {
        engine
            .view()
            .active
            .into_iter()
            .map(|a| (a.key, a.severity, a.summary, a.opened_at_ms))
            .collect()
    }

    #[test]
    fn network_down_alerts_open_after_two_minutes_and_clear_when_the_event_ends() {
        let mut engine = Engine::load(Config::default());
        let wan = LinkState::Down { layer: Layer::Wan };
        engine.evaluate(T0 + 119_000, &open_network(wan, T0));
        assert!(active(&engine).is_empty(), "119 s is not yet 2 min");
        engine.evaluate(T0 + 120_000, &open_network(wan, T0));
        let opened = vec![(
            "network:wan_down".to_string(),
            AlertSeverity::Critical,
            "network wan down for 2 min: ISP outage, every wan target lost; peak loss 100%"
                .to_string(),
            T0 + 120_000,
        )];
        assert_eq!(active(&engine), opened);
        engine.evaluate(T0 + 10 * MIN, &open_network(wan, T0));
        assert_eq!(active(&engine), opened);
        // A newer down episode (the last one ended between reads) is younger
        // than 2 min: it holds the alert instead of clearing or reposting it.
        engine.evaluate(T0 + 11 * MIN, &open_network(wan, T0 + 11 * MIN));
        assert_eq!(active(&engine), opened);
        // Down changing to degraded ends the condition.
        let degraded = LinkState::Degraded {
            layer: Layer::Wan,
            reason: crate::network_diagnosis::Reason::Loss,
        };
        engine.evaluate(T0 + 12 * MIN, &open_network(degraded, T0 + 12 * MIN));
        assert!(active(&engine).is_empty());
        assert_eq!(engine.view().recent[0].key, "network:wan_down");
        for (layer, key, summary) in [
            (
                Layer::Lan,
                "network:lan_down",
                "network lan down for 5 min: gateway unreachable; peak loss 100%",
            ),
            (
                Layer::Dns,
                "network:dns_down",
                "network dns down for 5 min: name resolution failing; peak loss 100%",
            ),
        ] {
            let down = LinkState::Down { layer };
            let at = T0 + 20 * MIN;
            engine.evaluate(at + 119_000, &open_network(down, at));
            assert!(active(&engine).is_empty(), "{key}");
            engine.evaluate(at + 5 * MIN, &open_network(down, at));
            assert_eq!(
                active(&engine),
                [(
                    key.into(),
                    AlertSeverity::Critical,
                    summary.into(),
                    at + 5 * MIN
                )]
            );
            // The event closed: no open event, nothing held.
            engine.evaluate(at + 6 * MIN, &network(NetworkAlertInput::default()));
            assert!(active(&engine).is_empty(), "{key}");
        }
        // A change of layer clears the old key and starts the new one's 2 minutes.
        let lan = LinkState::Down { layer: Layer::Lan };
        engine.evaluate(T0 + 40 * MIN, &open_network(wan, T0 + 30 * MIN));
        engine.evaluate(T0 + 41 * MIN, &open_network(lan, T0 + 41 * MIN));
        assert!(active(&engine).is_empty());
        // tailnet has no alert in v1, however long it is down.
        let tailnet = LinkState::Down {
            layer: Layer::Tailnet,
        };
        engine.evaluate(T0 + 120 * MIN, &open_network(tailnet, T0 + 50 * MIN));
        assert!(active(&engine).is_empty());
        // Peaks with replies appear in the summary.
        let mut event = network_event(degraded, T0);
        event.state = LinkState::Down { layer: Layer::Dns };
        event.peak_loss_percent = Some(100.0);
        event.peak_rtt_us = Some(12_345);
        event.peak_mdev_us = Some(1_500);
        engine.evaluate(
            T0 + 3 * MIN,
            &network(NetworkAlertInput {
                open_event: Some(event),
                ..Default::default()
            }),
        );
        assert_eq!(
            active(&engine)[0].2,
            "network dns down for 3 min: name resolution failing; peak loss 100%, peak RTT 12.3 ms, peak jitter 1.5 ms"
        );
    }

    #[test]
    fn unreadable_network_storage_holds_open_alerts() {
        let mut engine = Engine::load(Config::default());
        let wan = LinkState::Down { layer: Layer::Wan };
        engine.evaluate(T0 + 120_000, &open_network(wan, T0));
        assert_eq!(active(&engine).len(), 1);
        let unreadable = Signals::default();
        assert!(
            engine
                .evaluate(T0 + 150_000, &unreadable)
                .contains(&"network")
        );
        assert!(
            !engine
                .evaluate(T0 + 180_000, &unreadable)
                .contains(&"network")
        );
        assert_eq!(active(&engine).len(), 1);
        engine.evaluate(T0 + 210_000, &network(NetworkAlertInput::default()));
        assert!(active(&engine).is_empty());
    }

    fn speed(id: i64, rates: Option<(i64, i64)>, error: Option<&str>) -> NetworkSpeedTest {
        NetworkSpeedTest {
            id,
            started_ms: id,
            ended_ms: id,
            outcome: match (rates, error) {
                (Some(_), _) => NetworkSpeedOutcome::Ok,
                (None, Some(_)) => NetworkSpeedOutcome::Failed,
                (None, None) => NetworkSpeedOutcome::Timeout,
            },
            error: error.map(str::to_owned),
            download_bps: rates.map(|r| r.0),
            upload_bps: rates.map(|r| r.1),
            download_bytes: 0,
            upload_bytes: 0,
            idle_latency_ms: None,
            download_loaded_latency_ms: None,
            upload_loaded_latency_ms: None,
            colo: None,
        }
    }

    #[test]
    fn throughput_low_needs_three_slow_ok_tests_and_one_fast_test_to_clear() {
        let mut engine = Engine::load(Config::default());
        const M: i64 = 1_000_000;
        let ok = |rates: &[(i64, i64)]| {
            network(NetworkAlertInput {
                recent_ok_tests: rates
                    .iter()
                    .map(|&(down, up)| speed(1, Some((down, up)), None))
                    .collect(),
                ..Default::default()
            })
        };
        let key = "network:throughput_low";
        let open = |engine: &Engine| active(engine).iter().any(|a| a.0 == key);
        for rates in [
            vec![(204 * M, 940 * M), (938 * M, 204 * M)],
            vec![(204 * M, 940 * M), (938 * M, 204 * M), (250 * M, 250 * M)],
            vec![(250 * M, 940 * M), (938 * M, 204 * M), (200 * M, 200 * M)],
        ] {
            engine.evaluate(T0, &ok(&rates));
            assert!(!open(&engine), "{rates:?}");
        }
        engine.evaluate(
            T0,
            &ok(&[
                (204 * M, 940 * M),
                (938 * M, 204 * M),
                (250 * M - 1, 600 * M),
            ]),
        );
        assert_eq!(
            active(&engine),
            [(
                key.into(),
                AlertSeverity::Warning,
                "network throughput below 250 Mb/s in the last 3 ok speed tests: download 204, 938, 250 Mb/s; upload 940, 204, 600 Mb/s".into(),
                T0
            )]
        );
        // A newer slow test, even after a fast one, cannot prove recovery.
        engine.evaluate(T0 + MIN, &ok(&[(225 * M, 940 * M), (940 * M, 940 * M)]));
        assert!(open(&engine));
        // Exactly at the floor both ways is not low.
        engine.evaluate(T0 + 2 * MIN, &ok(&[(250 * M, 250 * M), (225 * M, 225 * M)]));
        assert!(!open(&engine));
        // The floor is configuration.
        let mut strict = Engine::load(Config {
            network_throughput_low_bps: 950 * M,
            ..Config::default()
        });
        strict.evaluate(T0, &ok(&[(940 * M, 940 * M); 3]));
        assert_eq!(active(&strict)[0].0, key);
        assert!(
            active(&strict)[0]
                .2
                .starts_with("network throughput below 950 Mb/s")
        );
    }

    #[test]
    fn speedtest_failing_needs_three_unfinished_tests_and_clears_on_an_ok_test() {
        let mut engine = Engine::load(Config::default());
        let recent = |tests: Vec<NetworkSpeedTest>| {
            network(NetworkAlertInput {
                recent_tests: tests,
                ..Default::default()
            })
        };
        let failed = |id| speed(id, None, Some("download of 10000000 bytes: HTTP 500"));
        let timeout = |id| speed(id, None, None);
        let fine = |id| speed(id, Some((900_000_000, 900_000_000)), None);
        let key = "network:speedtest_failing";
        let open = |engine: &Engine| active(engine).iter().any(|a| a.0 == key);
        for tests in [
            vec![failed(3), timeout(2)],
            vec![failed(3), timeout(2), fine(1)],
        ] {
            engine.evaluate(T0, &recent(tests));
            assert!(!open(&engine));
        }
        engine.evaluate(T0, &recent(vec![failed(3), timeout(2), failed(1)]));
        assert_eq!(
            active(&engine),
            [(
                key.into(),
                AlertSeverity::Warning,
                "network speed test failing: the last 3 tests did not finish: failed: download of 10000000 bytes: HTTP 500; timeout; failed: download of 10000000 bytes: HTTP 500".into(),
                T0
            )]
        );
        // Still failing, with an older ok test in the window: held, not cleared.
        engine.evaluate(T0 + MIN, &recent(vec![timeout(5), fine(4), failed(3)]));
        assert!(open(&engine));
        engine.evaluate(T0 + 2 * MIN, &recent(vec![fine(6), timeout(5), failed(3)]));
        assert!(!open(&engine));
    }

    fn sampler(
        at: i64,
        failing_since: Option<i64>,
        failures: u32,
        pci: Option<bool>,
    ) -> shared::GpuSamplerStatus {
        shared::GpuSamplerStatus {
            nvidia_smi: if failing_since.is_some() {
                "failed"
            } else {
                "ok"
            }
            .into(),
            checked_at_ms: Some(at),
            last_success_ms: Some(T0 - MIN),
            failing_since_ms: failing_since,
            consecutive_failures: failures,
            error: failing_since.map(|_| {
                "NVIDIA-SMI has failed because it couldn't communicate with the NVIDIA driver."
                    .into()
            }),
            pci_present: pci,
            pci_devices: if pci == Some(true) {
                vec!["0000:2b:00.0".into()]
            } else {
                vec![]
            },
        }
    }

    fn gpu_health(status: shared::GpuSamplerStatus, slowdown: crate::gpu::Slowdown) -> Signals {
        Signals {
            gpu_health: Some(GpuHealth { status, slowdown }),
            ..Default::default()
        }
    }

    #[test]
    fn gpu_unavailable_needs_two_failing_minutes_and_two_recovered_minutes() {
        use crate::gpu::Slowdown::Clear;
        let mut engine = Engine::load(Config::default());
        let failing =
            |at: i64, failures, pci| gpu_health(sampler(at, Some(T0), failures, pci), Clear);
        let ok = |at: i64| gpu_health(sampler(at, None, 0, Some(true)), Clear);
        // 1 min 45 s and 8 samples failing: not yet; 2 min but only 3 samples: not yet.
        engine.evaluate(T0 + 105_000, &failing(T0 + 105_000, 8, Some(true)));
        engine.evaluate(T0 + 2 * MIN, &failing(T0 + 2 * MIN, 3, Some(true)));
        assert!(active(&engine).is_empty());
        engine.evaluate(T0 + 2 * MIN, &failing(T0 + 2 * MIN, 9, Some(true)));
        let opened = active(&engine);
        assert_eq!(
            opened,
            [(
                "gpu:unavailable".into(),
                AlertSeverity::Critical,
                "nvidia-smi failing for 2 min (9 samples): NVIDIA-SMI has failed because it couldn't communicate with the NVIDIA driver.; GPU still present on PCI at 0000:2b:00.0".into(),
                T0 + 2 * MIN
            )]
        );
        // Still failing, and now gone from PCI: one alert, its summary unchanged.
        engine.evaluate(T0 + 4 * MIN, &failing(T0 + 4 * MIN, 17, Some(false)));
        assert_eq!(active(&engine), opened);
        // A stale or unreadable sampler status holds it open.
        engine.evaluate(T0 + 9 * MIN, &failing(T0 + 4 * MIN, 17, Some(false)));
        engine.evaluate(
            T0 + 9 * MIN,
            &Signals {
                xid: Some(xid("boot-a", vec![])),
                ..Default::default()
            },
        );
        assert_eq!(active(&engine), opened);
        // Recovered for 1 min 50 s, then one failure: the recovery timer restarts.
        engine.evaluate(T0 + 10 * MIN, &ok(T0 + 10 * MIN));
        engine.evaluate(T0 + 11 * MIN + 50_000, &ok(T0 + 11 * MIN + 50_000));
        engine.evaluate(
            T0 + 12 * MIN,
            &gpu_health(
                sampler(T0 + 12 * MIN, Some(T0 + 12 * MIN), 1, Some(true)),
                Clear,
            ),
        );
        engine.evaluate(T0 + 13 * MIN, &ok(T0 + 13 * MIN));
        engine.evaluate(T0 + 14 * MIN + 50_000, &ok(T0 + 14 * MIN + 50_000));
        assert_eq!(active(&engine), opened);
        engine.evaluate(T0 + 15 * MIN, &ok(T0 + 15 * MIN));
        assert!(active(&engine).is_empty());
        assert_eq!(engine.view().recent[0].key, "gpu:unavailable");

        // Fallen off the bus says so first.
        let mut engine = Engine::load(Config::default());
        engine.evaluate(T0 + 3 * MIN, &failing(T0 + 3 * MIN, 12, Some(false)));
        assert!(active(&engine)[0].2.starts_with(
            "GPU not present on PCI (no NVIDIA display device in /sys/bus/pci/devices); nvidia-smi failing for 3 min (12 samples): NVIDIA-SMI has failed"
        ));
    }

    #[test]
    fn gpu_hw_slowdown_alerts_only_when_sustained_five_minutes() {
        use crate::gpu::Slowdown::{self, Active, Clear, Unknown};
        let mut engine = Engine::load(Config::default());
        let at =
            |now: i64, slowdown: Slowdown| gpu_health(sampler(now, None, 0, Some(true)), slowdown);
        let active_since = |since_ms| Active {
            since_ms,
            reasons: vec!["hw_thermal_slowdown".into()],
        };
        // Short runs of any length under 5 min never alert, however often they repeat.
        for start in [T0, T0 + 10 * MIN, T0 + 20 * MIN] {
            engine.evaluate(
                start + 4 * MIN + 50_000,
                &at(start + 4 * MIN + 50_000, active_since(start)),
            );
            engine.evaluate(start + 5 * MIN, &at(start + 5 * MIN, Clear));
        }
        assert!(active(&engine).is_empty());
        let start = T0 + 30 * MIN;
        engine.evaluate(start + 5 * MIN, &at(start + 5 * MIN, active_since(start)));
        assert_eq!(
            active(&engine),
            [(
                "gpu:hw_slowdown".into(),
                AlertSeverity::Warning,
                "GPU hardware slowdown (hw_thermal_slowdown) active for 5 min".into(),
                start + 5 * MIN
            )]
        );
        // Unknown (stale or unreported reasons) holds; a short clear spell and a new
        // short run keep it open; 2 min clear resolves it.
        engine.evaluate(start + 6 * MIN, &at(start + 6 * MIN, Unknown));
        engine.evaluate(start + 7 * MIN, &at(start + 7 * MIN, Clear));
        engine.evaluate(
            start + 8 * MIN,
            &at(start + 8 * MIN, active_since(start + 8 * MIN)),
        );
        engine.evaluate(start + 9 * MIN, &at(start + 9 * MIN, Clear));
        engine.evaluate(
            start + 10 * MIN + 50_000,
            &at(start + 10 * MIN + 50_000, Clear),
        );
        assert_eq!(active(&engine).len(), 1);
        engine.evaluate(start + 11 * MIN, &at(start + 11 * MIN, Clear));
        assert!(active(&engine).is_empty());
    }

    fn xid(boot: &str, lines: Vec<(u32, i64)>) -> crate::host::KernelRead {
        crate::host::KernelRead {
            boot_id: boot.into(),
            lines: lines
                .into_iter()
                .map(|(n, us)| crate::host::KernelLine {
                    cursor: format!("{boot};i={n}"),
                    realtime_us: us,
                    message: format!(
                        "NVRM: Xid (PCI:0000:2b:00): {}, pid=1234, name=ollama, line {n}",
                        if n % 2 == 0 { 13 } else { 79 }
                    ),
                })
                .collect(),
        }
    }

    #[test]
    fn gpu_xid_alerts_once_per_new_lines_and_never_on_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            state_path: Some(dir.path().join("alerts.json")),
            ..Config::default()
        };
        let mut engine = Engine::load(cfg.clone());
        let read = |read: crate::host::KernelRead| Signals {
            xid: Some(read),
            ..Default::default()
        };
        let us = |ms: i64| ms * 1000;
        // First read after deployment: lines already in this boot are the baseline.
        engine.evaluate(
            T0,
            &read(xid(
                "boot-a",
                vec![(1, us(T0 - 3_600_000)), (2, us(T0 - MIN))],
            )),
        );
        assert!(active(&engine).is_empty());
        assert_eq!(
            engine.xid_cursor(),
            Some(("boot-a".into(), "boot-a;i=2".into()))
        );
        // A new line opens one warning with its code and an excerpt.
        let new = read(xid("boot-a", vec![(3, us(T0 + MIN))]));
        engine.evaluate(T0 + MIN + 5_000, &new);
        let opened = active(&engine);
        assert_eq!(
            opened,
            [(
                "gpu:xid".into(),
                AlertSeverity::Warning,
                "NVIDIA Xid 79 (1 new kernel log line): NVRM: Xid (PCI:0000:2b:00): 79, pid=1234, name=ollama, line 3".into(),
                T0 + MIN + 5_000
            )]
        );
        // The same read evaluated again, and after a restart, opens nothing new.
        engine.evaluate(T0 + MIN + 15_000, &new);
        engine.persist();
        drop(engine);
        let mut engine = Engine::load(cfg.clone());
        engine.evaluate(T0 + 2 * MIN, &new);
        assert_eq!(active(&engine), opened);
        // More lines while open keep it open without another post.
        engine.evaluate(
            T0 + 20 * MIN,
            &read(xid(
                "boot-a",
                vec![(4, us(T0 + 19 * MIN)), (5, us(T0 + 19 * MIN + 1))],
            )),
        );
        assert_eq!(active(&engine), opened);
        // Unreadable journal holds it; 30 quiet minutes after the last new line clear it.
        engine.evaluate(
            T0 + 45 * MIN,
            &Signals {
                gpu: Some((T0 + 45 * MIN, 50.0)),
                ..Default::default()
            },
        );
        engine.evaluate(T0 + 49 * MIN + 59_000, &read(xid("boot-a", vec![])));
        assert_eq!(active(&engine).len(), 1);
        engine.evaluate(T0 + 50 * MIN, &read(xid("boot-a", vec![])));
        assert!(active(&engine).is_empty());
        // After a reboot every Xid line of the new boot is new, even before startup.
        engine.evaluate(
            T0 + 60 * MIN,
            &read(xid(
                "boot-b",
                vec![(2, us(T0 + 55 * MIN)), (4, us(T0 + 56 * MIN))],
            )),
        );
        assert_eq!(
            active(&engine)[0].2,
            "NVIDIA Xid 13 (2 new kernel log lines): NVRM: Xid (PCI:0000:2b:00): 13, pid=1234, name=ollama, line 4"
        );
        assert_eq!(
            engine.xid_cursor(),
            Some(("boot-b".into(), "boot-b;i=4".into()))
        );
    }

    fn kernel(boot: &str, lines: &[(u32, i64, &str)]) -> Signals {
        Signals {
            kernel: Some(crate::host::KernelRead {
                boot_id: boot.into(),
                lines: lines
                    .iter()
                    .map(|(n, us, message)| crate::host::KernelLine {
                        cursor: format!("{boot};i={n}"),
                        realtime_us: *us,
                        message: (*message).into(),
                    })
                    .collect(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn kernel_oom_and_hardware_alert_once_per_new_lines() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            state_path: Some(dir.path().join("alerts.json")),
            ..Config::default()
        };
        let mut engine = Engine::load(cfg.clone());
        let us = |ms: i64| ms * 1000;
        let oom = "Out of memory: Killed process 4321 (ollama_llama_se) total-vm:9kB";
        // Lines logged before deployment are the baseline, never an alert.
        engine.evaluate(T0, &kernel("boot-a", &[(1, us(T0 - MIN), oom)]));
        assert!(active(&engine).is_empty());
        // Corrected AER and boot banners advance the cursor without alerting.
        let quiet = kernel(
            "boot-a",
            &[
                (
                    2,
                    us(T0 + 10_000),
                    "pcieport 0000:00:01.1: AER: Corrected error received: 0000:01:00.0",
                ),
                (3, us(T0 + 11_000), "EDAC MC: Ver: 3.0.0"),
            ],
        );
        engine.evaluate(T0 + 30_000, &quiet);
        assert!(active(&engine).is_empty());
        assert_eq!(
            engine.kernel_cursor(),
            Some(("boot-a".into(), "boot-a;i=3".into()))
        );
        let new = kernel(
            "boot-a",
            &[
                (4, us(T0 + MIN), oom),
                (
                    5,
                    us(T0 + MIN + 1),
                    "Memory cgroup out of memory: Killed process 77 (cargo) total-vm:1kB",
                ),
                (
                    6,
                    us(T0 + MIN + 2),
                    "blk_update_request: I/O error, dev nvme0n1, sector 2048 op 0x0:(READ)",
                ),
            ],
        );
        engine.evaluate(T0 + 90_000, &new);
        let opened = active(&engine);
        assert_eq!(
            opened,
            [
                (
                    "kernel:hardware".into(),
                    AlertSeverity::Critical,
                    "kernel hardware errors (disk I/O): 1 new kernel log line; newest: blk_update_request: I/O error, dev nvme0n1, sector 2048 op 0x0:(READ)".into(),
                    T0 + 90_000
                ),
                (
                    "kernel:oom".into(),
                    AlertSeverity::Warning,
                    "OOM killer killed cargo, ollama_llama_se (2 kills in the kernel log): Memory cgroup out of memory: Killed process 77 (cargo) total-vm:1kB".into(),
                    T0 + 90_000
                ),
            ]
        );
        // Re-evaluating the same read, and a restart, repost nothing.
        engine.evaluate(T0 + 100_000, &new);
        engine.persist();
        drop(engine);
        let mut engine = Engine::load(cfg.clone());
        engine.evaluate(T0 + 2 * MIN, &new);
        assert_eq!(active(&engine), opened);
        // A new OOM line 20 min later keeps kernel:oom open 30 min past it; the
        // hardware alert clears 30 min after its own last line. An unreadable journal holds.
        engine.evaluate(
            T0 + 20 * MIN,
            &kernel("boot-a", &[(7, us(T0 + 20 * MIN), oom)]),
        );
        engine.evaluate(T0 + 25 * MIN, &Signals::default());
        assert_eq!(active(&engine).len(), 2);
        engine.evaluate(T0 + 32 * MIN, &kernel("boot-a", &[]));
        assert_eq!(
            active(&engine)
                .iter()
                .map(|a| a.0.as_str())
                .collect::<Vec<_>>(),
            ["kernel:oom"]
        );
        engine.evaluate(T0 + 50 * MIN, &kernel("boot-a", &[]));
        assert!(active(&engine).is_empty());
        // After a reboot every line of the new boot counts, including the MCE logged at boot.
        engine.evaluate(
            T0 + 60 * MIN,
            &kernel(
                "boot-b",
                &[(
                    1,
                    us(T0 + 55 * MIN),
                    "mce: [Hardware Error]: Machine check events logged",
                )],
            ),
        );
        assert_eq!(active(&engine)[0].0, "kernel:hardware");
        assert!(active(&engine)[0].2.contains("(machine check)"));
    }

    fn units(at: i64, failed: &[&str], restarting: &[(&str, u64)]) -> Signals {
        Signals {
            systemd: Some(crate::host::UnitAlertInput {
                observed_at_ms: at,
                failed: failed.iter().map(|u| u.to_string()).collect(),
                restarting: restarting
                    .iter()
                    .map(|(u, n)| (u.to_string(), *n))
                    .collect(),
                covered: ["meter.service".to_string()].into(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn systemd_failed_units_and_restart_loops() {
        let mut engine = Engine::load(Config::default());
        let keys = |engine: &Engine| {
            active(engine)
                .into_iter()
                .map(|a| (a.0, a.2))
                .collect::<Vec<_>>()
        };
        // Covered, standby and backup/deploy units never open systemd:failed.
        let failed = [
            "apt-daily.service",
            "meter.service",
            "factory-linux-runner.service",
            "factory-backup.service",
        ];
        engine.evaluate(T0, &units(T0, &failed, &[]));
        engine.evaluate(T0 + 59_000, &units(T0 + 59_000, &failed, &[]));
        assert!(keys(&engine).is_empty());
        // A failure that clears before its minute restarts the minute.
        engine.evaluate(T0 + 61_000, &units(T0 + 61_000, &["meter.service"], &[]));
        engine.evaluate(T0 + 70_000, &units(T0 + 70_000, &failed, &[]));
        engine.evaluate(T0 + 129_000, &units(T0 + 129_000, &failed, &[]));
        assert!(keys(&engine).is_empty());
        engine.evaluate(T0 + 130_000, &units(T0 + 130_000, &failed, &[]));
        assert_eq!(
            keys(&engine),
            [(
                "systemd:failed:apt-daily.service".into(),
                "systemd unit apt-daily.service failed".into()
            )]
        );
        // Stale reads hold it; it clears after 2 min not failed, and a relapse resets that.
        engine.evaluate(T0 + 10 * MIN, &units(T0 + 7 * MIN, &[], &[]));
        engine.evaluate(T0 + 11 * MIN, &units(T0 + 11 * MIN, &[], &[]));
        engine.evaluate(T0 + 12 * MIN, &units(T0 + 12 * MIN, &failed, &[]));
        engine.evaluate(T0 + 13 * MIN, &units(T0 + 13 * MIN, &[], &[]));
        engine.evaluate(
            T0 + 14 * MIN + 59_000,
            &units(T0 + 14 * MIN + 59_000, &[], &[]),
        );
        assert_eq!(keys(&engine).len(), 1);
        engine.evaluate(T0 + 15 * MIN, &units(T0 + 15 * MIN, &[], &[]));
        assert!(keys(&engine).is_empty());
        // Restart loops: 3 automatic restarts in 15 min open it, even for covered units;
        // fewer hold it; none clears it. The standby runner never alerts.
        let at = T0 + 20 * MIN;
        engine.evaluate(
            at,
            &units(
                at,
                &[],
                &[("meter.service", 2), ("factory-linux-runner.service", 9)],
            ),
        );
        assert!(keys(&engine).is_empty());
        engine.evaluate(at + MIN, &units(at + MIN, &[], &[("meter.service", 3)]));
        assert_eq!(
            keys(&engine),
            [(
                "systemd:restart_loop:meter.service".into(),
                "systemd unit meter.service restarted 3 times in 15 min".into()
            )]
        );
        engine.evaluate(
            at + 10 * MIN,
            &units(at + 10 * MIN, &[], &[("meter.service", 1)]),
        );
        assert_eq!(keys(&engine).len(), 1);
        engine.evaluate(at + 20 * MIN, &units(at + 20 * MIN, &[], &[]));
        assert!(keys(&engine).is_empty());
    }

    fn fans(sample_ms: i64, fans: &[(&str, Option<f64>)]) -> Signals {
        Signals {
            devices: Some(crate::devices::DeviceAlertInput {
                fast_success_ms: Some(sample_ms),
                fans: Some(crate::devices::FanSample {
                    sample_ms,
                    fans: fans.iter().map(|(n, r)| (n.to_string(), *r)).collect(),
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn fans_alert_only_when_a_previously_spinning_fan_stops() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            state_path: Some(dir.path().join("alerts.json")),
            ..Config::default()
        };
        let mut engine = Engine::load(cfg.clone());
        let slow = 5 * MIN;
        let fan_keys = |engine: &Engine| {
            active(engine)
                .into_iter()
                .filter(|a| a.0.starts_with("devices:fan:"))
                .map(|a| (a.0, a.2))
                .collect::<Vec<_>>()
        };
        let spinning = [
            ("nct6687 fan1", Some(0.0)),
            ("nct6687 fan2", Some(2316.0)),
            ("nct6687 fan3", Some(0.0)),
        ];
        engine.evaluate(T0, &fans(T0, &spinning));
        // Unused headers stay at 0 rpm forever without alerting; repeated evaluations
        // of one slow sample count once.
        for i in 1..=4 {
            engine.evaluate(T0 + i * slow, &fans(T0 + i * slow, &spinning));
        }
        let stopped = [
            ("nct6687 fan1", Some(0.0)),
            ("nct6687 fan2", Some(0.0)),
            ("nct6687 fan3", Some(0.0)),
        ];
        let t = T0 + 5 * slow;
        engine.evaluate(t, &fans(t, &stopped));
        engine.evaluate(t + 15_000, &fans(t, &stopped));
        assert!(fan_keys(&engine).is_empty());
        // A malformed reading neither fires nor clears; then a second 0 rpm sample fires.
        engine.evaluate(t + slow, &fans(t + slow, &[("nct6687 fan2", None)]));
        assert!(fan_keys(&engine).is_empty());
        engine.persist();
        drop(engine);
        // The spinning fan is remembered across a restart.
        let mut engine = Engine::load(cfg.clone());
        engine.evaluate(t + 2 * slow, &fans(t + 2 * slow, &stopped));
        engine.evaluate(t + 3 * slow, &fans(t + 3 * slow, &stopped));
        assert_eq!(
            fan_keys(&engine),
            [(
                "devices:fan:nct6687 fan2".into(),
                "fan nct6687 fan2 stopped: 0 rpm in 2 consecutive samples; it reported 2316 rpm before".into()
            )]
        );
        // One spinning sample holds it open; two clear it. Unreadable fans hold it.
        let t = t + 4 * slow;
        engine.evaluate(t, &fans(t, &spinning));
        engine.evaluate(
            t + MIN,
            &Signals {
                devices: Some(Default::default()),
                ..Default::default()
            },
        );
        assert_eq!(fan_keys(&engine).len(), 1);
        engine.evaluate(t + slow, &fans(t + slow, &spinning));
        assert!(fan_keys(&engine).is_empty());
        // A fan that disappears (driver gone) counts as stopped.
        let gone = [("nct6687 fan1", Some(0.0))];
        engine.evaluate(t + 2 * slow, &fans(t + 2 * slow, &gone));
        engine.evaluate(t + 3 * slow, &fans(t + 3 * slow, &[]));
        assert!(fan_keys(&engine)[0].1.contains("no longer reported"));
    }

    #[test]
    fn disk_filling_needs_three_sustained_samples_under_the_free_guard() {
        let mut engine = Engine::load(Config::default());
        let fs = |sample_ms: i64, hours: Option<f64>, sustained: bool, free: f64| Signals {
            devices: Some(crate::devices::DeviceAlertInput {
                fast_success_ms: Some(sample_ms),
                filesystems: Some(vec![crate::devices::FsPressure {
                    id: "data".into(),
                    space_percent: Some(100.0 - free),
                    inode_percent: Some(1.0),
                    fill: Some(crate::devices::FillPressure {
                        sample_ms,
                        bytes_per_hour: 40.0 * 1024f64.powi(3),
                        hours_to_full: hours,
                        sustained,
                        free_percent: Some(free),
                    }),
                }]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let key = "devices:fs:data:filling";
        let open = |engine: &Engine| active(engine).iter().any(|a| a.0 == key);
        let slow = 5 * MIN;
        // Plenty free, or a one-off write (not sustained): never.
        for i in 0..4 {
            engine.evaluate(T0 + i * slow, &fs(T0 + i * slow, Some(10.0), true, 40.0));
            engine.evaluate(
                T0 + i * slow + 1,
                &fs(T0 + i * slow + 1, Some(10.0), false, 20.0),
            );
        }
        assert!(!open(&engine));
        let t = T0 + 10 * slow;
        engine.evaluate(t, &fs(t, Some(20.0), true, 20.0));
        engine.evaluate(t + slow, &fs(t + slow, Some(18.0), true, 19.0));
        assert!(!open(&engine));
        engine.evaluate(t + 2 * slow, &fs(t + 2 * slow, Some(16.0), true, 18.0));
        assert!(open(&engine));
        assert!(
            active(&engine).iter().any(|a| a.2
                == "filesystem data filling fast: 40.0 GiB/h, full in about 16 h (18% free)")
        );
        // Between 24 and 48 h holds; three samples at 48 h or more, or no trend, clear.
        engine.evaluate(t + 3 * slow, &fs(t + 3 * slow, Some(30.0), true, 18.0));
        engine.evaluate(t + 4 * slow, &fs(t + 4 * slow, Some(50.0), true, 18.0));
        engine.evaluate(t + 5 * slow, &fs(t + 5 * slow, None, false, 18.0));
        assert!(open(&engine));
        engine.evaluate(t + 6 * slow, &fs(t + 6 * slow, Some(60.0), true, 18.0));
        assert!(!open(&engine));
    }

    /// One factory-kvm helper sample through the real kvm store. `reading` is
    /// (kvmd CPU °C, throttled.now); None is an unreachable PiKVM.
    fn kvm_sample(
        store: &mut crate::kvm::Store,
        at: i64,
        reading: Option<(f64, bool)>,
        kvm_online: bool,
    ) -> Signals {
        let off = serde_json::json!({"now": false, "past": false});
        let snapshot = match reading {
            Some((temp, throttled)) => serde_json::json!({
                "schema": 1, "observed_at_ms": at, "availability": "available",
                "kvmd": {"ok": true, "result": {"hw": {"health": {
                    "temp": {"cpu": temp},
                    "throttling": {"parsed_flags": {
                        "throttled": {"now": throttled, "past": throttled},
                        "freq_capped": off, "undervoltage": off}}}}}}}),
            None => serde_json::json!({
                "schema": 1, "observed_at_ms": at, "availability": "unreachable",
                "error": "ssh could not connect (exit 255)"}),
        };
        store.apply(crate::kvm::parse_snapshot(snapshot.to_string().as_bytes()));
        let mut signals = fleet(at, true, true);
        signals.fleet.as_mut().unwrap().nodes.push(Node {
            name: "factory-kvm".into(),
            satellite: true,
            tailscale_ip: None,
            tailscale_ips: vec![],
            online: kvm_online,
            last_seen_ms: None,
            os: None,
            services: vec![],
        });
        signals.devices = Some(crate::devices::DeviceAlertInput {
            fast_success_ms: Some(at),
            ..Default::default()
        });
        signals.kvm = store.alert_input(at);
        signals
    }

    fn kvm_posts(slack: &FakeSlack) -> (usize, usize) {
        let posts = slack.posts.lock().unwrap().clone();
        let kvm: Vec<_> = posts
            .iter()
            .filter(|p| p.to_string().contains("factory-kvm"))
            .collect();
        let replies = kvm.iter().filter(|p| p.get("thread_ts").is_some()).count();
        let openings = kvm
            .iter()
            .filter(|p| p.get("thread_ts").is_none() && p.get("ts").is_none())
            .count();
        (openings, replies)
    }

    #[tokio::test]
    async fn kvm_temperature_fires_once_when_sustained_and_clears_with_hysteresis() {
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let mut store = crate::kvm::Store::default();
        let mut at = T0;
        let mut sample = |_: &mut Engine, temp: f64| {
            let signals = kvm_sample(&mut store, at, Some((temp, false)), true);
            let now = at;
            at += MIN;
            (signals, now)
        };
        let keys = |engine: &Engine| {
            active(engine)
                .into_iter()
                .filter(|a| a.0.starts_with("devices:factory-kvm:"))
                .map(|a| (a.0, a.1))
                .collect::<Vec<_>>()
        };
        for temp in [85.0, 85.0] {
            let (signals, now) = sample(&mut engine, temp);
            // The engine runs every 30 s; a sample seen twice counts once.
            engine.tick(now, &signals).await;
            engine.tick(now + 30_000, &signals).await;
        }
        assert!(keys(&engine).is_empty());
        let (signals, now) = sample(&mut engine, 80.0);
        engine.tick(now, &signals).await;
        assert_eq!(
            keys(&engine),
            [(KVM_TEMPERATURE.into(), AlertSeverity::Warning)]
        );
        assert!(
            active(&engine)[0]
                .2
                .contains("80.0 C, at or above 80 C in 3 consecutive samples")
        );
        // Still hot, then inside the 75–80 °C band, then one dip and back: stays open,
        // posted once.
        for temp in [90.0, 79.0, 77.0, 75.0, 74.0, 74.0, 76.0, 74.0, 74.0] {
            let (signals, now) = sample(&mut engine, temp);
            engine.tick(now, &signals).await;
            assert_eq!(keys(&engine).len(), 1, "cleared early at {temp} C");
        }
        assert_eq!(kvm_posts(&slack), (1, 0));
        let (signals, now) = sample(&mut engine, 70.0);
        engine.tick(now, &signals).await;
        assert!(keys(&engine).is_empty());
        assert_eq!(kvm_posts(&slack), (1, 1));
        let opening = slack.posts.lock().unwrap()[0].to_string();
        assert!(opening.contains("PiKVM is overheating"), "{opening}");
        assert!(opening.contains("/devices/factory-kvm"), "{opening}");
    }

    #[tokio::test]
    async fn kvm_alerts_hold_and_never_fire_while_unreachable_offline_or_stale() {
        type Sample = (Option<(f64, bool)>, bool);
        async fn run(
            engine: &mut Engine,
            store: &mut crate::kvm::Store,
            at: &mut i64,
            samples: &[Sample],
        ) {
            for (reading, online) in samples {
                let signals = kvm_sample(store, *at, *reading, *online);
                engine.tick(*at, &signals).await;
                *at += MIN;
            }
        }
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let mut store = crate::kvm::Store::default();
        let open = |engine: &Engine| {
            active(engine)
                .into_iter()
                .filter(|a| a.0.starts_with("devices:factory-kvm:"))
                .map(|a| a.0)
                .collect::<Vec<_>>()
        };
        let mut at = T0;
        let hot = Some((90.0, true));
        let cool = Some((50.0, false));
        // An unreachable sample breaks the run; an offline PiKVM never fires.
        let broken = [
            (hot, true),
            (hot, true),
            (None, true),
            (hot, true),
            (hot, true),
        ];
        run(&mut engine, &mut store, &mut at, &broken).await;
        run(
            &mut engine,
            &mut store,
            &mut at,
            &[(hot, false), (hot, false), (hot, false)],
        )
        .await;
        assert!(open(&engine).is_empty());
        // Hot and throttled for 3 samples: both open.
        run(&mut engine, &mut store, &mut at, &[(hot, true)]).await;
        assert_eq!(open(&engine), [KVM_TEMPERATURE, KVM_THROTTLING]);
        // Unreachable, then offline: missing readings are no recovery.
        let gone = [
            (None, true),
            (None, true),
            (None, false),
            (None, false),
            (None, false),
        ];
        run(&mut engine, &mut store, &mut at, &gone).await;
        assert_eq!(open(&engine).len(), 2);
        // Two fresh cool samples, then the helper stops: a stale snapshot is no reading.
        run(
            &mut engine,
            &mut store,
            &mut at,
            &[(cool, true), (cool, true)],
        )
        .await;
        at += crate::kvm::STALE_MS;
        let mut stale = fleet(at, true, true);
        stale.devices = Some(crate::devices::DeviceAlertInput {
            fast_success_ms: Some(at),
            ..Default::default()
        });
        stale.kvm = store.alert_input(at);
        assert!(stale.kvm.is_none());
        engine.tick(at, &stale).await;
        assert_eq!(open(&engine).len(), 2);
        // After the gap a run starts over: the third fresh cool sample clears both.
        run(
            &mut engine,
            &mut store,
            &mut at,
            &[(cool, true), (cool, true)],
        )
        .await;
        assert_eq!(open(&engine).len(), 2);
        run(&mut engine, &mut store, &mut at, &[(cool, true)]).await;
        assert!(open(&engine).is_empty());
        assert_eq!(kvm_posts(&slack), (2, 2));
    }

    /// A healthy factory-console platform block, as the agent sends it.
    fn console_platform(at: i64) -> crate::platform::Platform {
        let metric = |value: f64, unit: &str| json!({"value": value, "unit": unit, "observed_at_ms": at, "availability": "available", "detail": null});
        let components: Vec<Value> = [
            "t2bce_core",
            "t2bce_vhci",
            "applesmc",
            "fans",
            "keyboard",
            "sensors",
        ]
        .iter()
        .map(|n| json!({"name": n, "present": true, "detail": null}))
        .collect();
        serde_json::from_value(json!({
            "observed_at_ms": at,
            "kernel": "7.2.9-2-t2-resolute",
            "battery": {"availability": "available", "cycle_count": 193, "full": 7603000, "full_design": 8790000, "unit": "uAh", "health_percent": 86.5, "detail": null},
            "charge_limit": {"availability": "available", "percent": 100.0, "source": "/sys/bus/acpi/devices/APP0001:00/battery_charge_limit", "detail": null},
            "cpu_package": metric(51.0, "C"),
            "chassis_fans": [
                {"name": "applesmc fan1", "metric": metric(1834.0, "rpm")},
                {"name": "applesmc fan2", "metric": metric(1693.0, "rpm")}
            ],
            "gpu_temperature": metric(52.0, "C"),
            "throttling": {"availability": "available", "core_events": 8, "package_events": 7, "detail": null},
            "memory_pressure": {"availability": "available", "some": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total_us": 1}, "full": null, "detail": null},
            "t2": {"availability": "available", "components": components, "detail": null},
            "oom_kills": {"availability": "available", "count": 2, "detail": null},
            "units": {"availability": "available", "failed": [], "detail": null},
            "ssd": [],
            "kiosk": {"availability": "available", "browser_running": true, "browser_user": "console", "app_host": "factory-gpu.bearded-pompano.ts.net", "panel": "eDP-1", "panel_status": "connected", "panel_dpms": "On", "backlight": "gmux_backlight", "backlight_percent": 8.2, "screen_on": true, "detail": null}
        }))
        .unwrap()
    }

    /// factory-console's live sample at `at` with `edit` applied, online or not, and
    /// a dashboard last fetched at `fetched` (None: address unknown).
    fn console_signals(
        at: i64,
        online: bool,
        fetched: Option<i64>,
        edit: &dyn Fn(&mut crate::platform::Platform),
    ) -> Signals {
        let mut platform = console_platform(at);
        edit(&mut platform);
        let dashboard = crate::platform::DashboardRefresh {
            availability: if fetched.is_some() {
                crate::devices::Availability::Available
            } else {
                crate::devices::Availability::Unsupported
            },
            last_refresh_ms: fetched,
            tracking_since_ms: T0 - 3_600_000,
            detail: None,
        };
        let input = crate::devices::DeviceAlertInput {
            fast_success_ms: Some(at),
            platform: Some(crate::platform::AlertInput {
                boot_id: Some("boot-a".into()),
                dashboard: Some(dashboard),
                platform,
            }),
            ..Default::default()
        };
        Signals {
            devices: Some(Default::default()),
            remote_devices: vec![("factory-console".into(), input)],
            ..fleet(at, online, true)
        }
    }

    fn platform_open(engine: &Engine) -> Vec<(String, String)> {
        engine
            .view()
            .active
            .iter()
            .filter(|a| messages::platform_alert(&a.key).is_some())
            .map(|a| (a.key.clone(), a.summary.clone()))
            .collect()
    }

    /// Live 15 s samples from `from` (inclusive) to `to` (exclusive); returns `to`.
    fn console_run(
        engine: &mut Engine,
        from: i64,
        to: i64,
        edit: &dyn Fn(&mut crate::platform::Platform),
    ) -> i64 {
        let mut at = from;
        while at < to {
            engine.evaluate(at, &console_signals(at, true, Some(at), edit));
            at += 15_000;
        }
        to
    }

    fn quiet_engine() -> Engine {
        Engine::load(Config {
            state_path: None,
            channel: "C-test".into(),
            slack_url: "http://127.0.0.1:1/api".into(),
            token: None,
            ..Config::default()
        })
    }

    #[test]
    fn battery_health_drop_needs_five_points_for_thirty_minutes_and_clears_within_three() {
        let mut engine = quiet_engine();
        let key = "devices:factory-console:battery:health_drop";
        let health =
            |h: f64| move |p: &mut crate::platform::Platform| p.battery.health_percent = Some(h);
        // Baseline 86.5. 4.9 points down for an hour is not sharp enough.
        let at = console_run(&mut engine, T0, T0 + MIN, &health(86.5));
        let at = console_run(&mut engine, at, at + 60 * MIN, &health(81.6));
        assert!(platform_open(&engine).is_empty());
        // 5.0 points: not at 29 min 45 s, open at 30 min.
        let start = at;
        let at = console_run(&mut engine, at, start + 30 * MIN, &health(81.5));
        assert!(platform_open(&engine).is_empty());
        let at = console_run(&mut engine, at, at + 15_000, &health(81.5));
        let open = platform_open(&engine);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].0, key);
        assert!(
            open[0]
                .1
                .contains("81.5% of design, 5.0 points under its 86.5% baseline"),
            "{}",
            open[0].1
        );
        // 3.1 points under holds it open however long; 3.0 for 30 min clears it.
        let at = console_run(&mut engine, at, at + 60 * MIN, &health(83.4));
        assert_eq!(platform_open(&engine).len(), 1);
        let start = at;
        let at = console_run(&mut engine, at, start + 30 * MIN, &health(83.5));
        assert_eq!(platform_open(&engine).len(), 1);
        console_run(&mut engine, at, at + 15_000, &health(83.5));
        assert!(platform_open(&engine).is_empty());
        assert_eq!(engine.view().recent[0].key, key);
    }

    #[test]
    fn battery_baseline_rises_with_better_readings_and_slow_aging_never_alerts() {
        let mut engine = quiet_engine();
        let health =
            |h: f64| move |p: &mut crate::platform::Platform| p.battery.health_percent = Some(h);
        // A higher reading raises the baseline: 87.0, then 82.0 is 5 points under it.
        let at = console_run(&mut engine, T0, T0 + MIN, &health(86.5));
        let at = console_run(&mut engine, at, at + MIN, &health(87.0));
        console_run(&mut engine, at, at + 31 * MIN, &health(82.0));
        assert_eq!(platform_open(&engine).len(), 1);
        let mut engine = quiet_engine();
        // 4 points a month for three months: each month re-anchors, nothing opens.
        let mut at = T0;
        for month in 0..3 {
            let h = 86.5 - 4.0 * month as f64;
            engine.evaluate(at, &console_signals(at, true, Some(at), &health(h)));
            at = console_run(
                &mut engine,
                at + 30 * 24 * 60 * MIN,
                at + 30 * 24 * 60 * MIN + 31 * MIN,
                &health(h - 4.0),
            );
        }
        assert!(platform_open(&engine).is_empty());
    }

    #[test]
    fn t2_drivers_alert_only_for_pieces_seen_before_on_the_third_sample() {
        let mut engine = quiet_engine();
        let missing = |names: &'static [&'static str]| {
            move |p: &mut crate::platform::Platform| {
                for c in &mut p.t2.components {
                    if names.contains(&c.name.as_str()) {
                        c.present = false;
                        c.detail = Some("module not loaded".into());
                    }
                }
            }
        };
        // The keyboard was never detected here: it can never alert.
        let at = console_run(&mut engine, T0, T0 + 10 * MIN, &missing(&["keyboard"]));
        assert!(platform_open(&engine).is_empty());
        // After a kernel update t2bce_vhci and applesmc are gone: two samples hold,
        // the third opens.
        let at = console_run(
            &mut engine,
            at,
            at + 30_000,
            &missing(&["keyboard", "t2bce_vhci", "applesmc"]),
        );
        assert!(platform_open(&engine).is_empty());
        let at = console_run(
            &mut engine,
            at,
            at + 15_000,
            &missing(&["keyboard", "t2bce_vhci", "applesmc"]),
        );
        assert_eq!(
            platform_open(&engine),
            [(
                "devices:factory-console:t2:drivers".to_string(),
                "factory-console: T2 drivers missing on kernel 7.2.9-2-t2-resolute: t2bce_vhci (module not loaded), applesmc (module not loaded)".to_string()
            )]
        );
        // Back: two good samples hold, the third clears.
        let at = console_run(&mut engine, at, at + 30_000, &missing(&["keyboard"]));
        assert_eq!(platform_open(&engine).len(), 1);
        console_run(&mut engine, at, at + 15_000, &missing(&["keyboard"]));
        assert!(platform_open(&engine).is_empty());
    }

    #[test]
    fn chassis_fan_at_zero_alerts_only_while_hot_and_clears_only_when_it_spins() {
        let mut engine = quiet_engine();
        let fan = |rpm: f64, cpu: f64| {
            move |p: &mut crate::platform::Platform| {
                p.chassis_fans[1].metric.value = Some(rpm);
                p.cpu_package.value = Some(cpu);
            }
        };
        // 0 rpm at 69.9 C is not hot; the amdgpu fan is never in this list.
        let at = console_run(&mut engine, T0, T0 + 10 * MIN, &fan(0.0, 69.9));
        assert!(platform_open(&engine).is_empty());
        let at = console_run(&mut engine, at, at + 45_000, &fan(0.0, 70.0));
        assert!(
            platform_open(&engine).is_empty(),
            "three hot samples are not enough"
        );
        let at = console_run(&mut engine, at, at + 15_000, &fan(0.0, 70.0));
        let open = platform_open(&engine);
        assert_eq!(open[0].0, "devices:factory-console:cooling:fan_stopped");
        assert!(
            open[0].1.starts_with(
                "factory-console: applesmc fan2 at 0 rpm with the CPU package at 70 C"
            ),
            "{}",
            open[0].1
        );
        // Cooling down with the fan still stopped is no recovery.
        let at = console_run(&mut engine, at, at + 10 * MIN, &fan(0.0, 45.0));
        assert_eq!(platform_open(&engine).len(), 1);
        let at = console_run(&mut engine, at, at + 45_000, &fan(1200.0, 45.0));
        assert_eq!(platform_open(&engine).len(), 1);
        console_run(&mut engine, at, at + 15_000, &fan(1200.0, 45.0));
        assert!(platform_open(&engine).is_empty());
    }

    #[test]
    fn oom_kills_alert_on_new_kills_only_and_clear_after_thirty_quiet_minutes() {
        let mut engine = quiet_engine();
        let kills = |n: i64| move |p: &mut crate::platform::Platform| p.oom_kills.count = Some(n);
        // Kills before the first reading are history.
        let at = console_run(&mut engine, T0, T0 + 10 * MIN, &kills(2));
        assert!(platform_open(&engine).is_empty());
        let kill_at = at;
        let at = console_run(&mut engine, at, at + 15_000, &kills(3));
        let open = platform_open(&engine);
        assert_eq!(open[0].0, "devices:factory-console:kernel:oom");
        assert!(open[0].1.contains("3 OOM kills this boot"), "{}", open[0].1);
        let at = console_run(&mut engine, at, kill_at + 30 * MIN, &kills(3));
        assert_eq!(platform_open(&engine).len(), 1);
        let at = console_run(&mut engine, at, at + 15_000, &kills(3));
        assert!(platform_open(&engine).is_empty());
        // A new boot with a kill already counted is a new kill.
        let mut signals = console_signals(at, true, Some(at), &kills(1));
        if let Some(input) = &mut signals.remote_devices[0].1.platform {
            input.boot_id = Some("boot-b".into());
        }
        engine.evaluate(at, &signals);
        assert_eq!(platform_open(&engine).len(), 1);
    }

    #[test]
    fn failed_units_alert_after_a_minute_except_disabled_ones() {
        let mut engine = quiet_engine();
        let failed = |units: &'static [(&'static str, &'static str)]| {
            move |p: &mut crate::platform::Platform| {
                p.units.failed = units
                    .iter()
                    .map(|(name, state)| crate::platform::FailedUnit {
                        name: (*name).into(),
                        unit_file_state: Some((*state).into()),
                    })
                    .collect();
            }
        };
        let both: &[(&str, &str)] = &[
            ("amp-runner.service", "disabled"),
            ("foo.service", "enabled"),
        ];
        let at = console_run(&mut engine, T0, T0 + MIN, &failed(both));
        assert!(platform_open(&engine).is_empty());
        let at = console_run(&mut engine, at, at + 15_000, &failed(both));
        assert_eq!(
            platform_open(&engine),
            [(
                "devices:factory-console:systemd:failed:foo.service".to_string(),
                "factory-console: systemd unit foo.service failed".to_string()
            )]
        );
        let disabled: &[(&str, &str)] = &[("amp-runner.service", "disabled")];
        let at = console_run(&mut engine, at, at + 2 * MIN, &failed(disabled));
        assert_eq!(platform_open(&engine).len(), 1);
        console_run(&mut engine, at, at + 15_000, &failed(disabled));
        assert!(platform_open(&engine).is_empty());
    }

    #[test]
    fn kiosk_liveness_checks_browser_screen_and_dashboard_fetches() {
        let mut engine = quiet_engine();
        let browser_gone =
            |p: &mut crate::platform::Platform| p.kiosk.browser_running = Some(false);
        let at = console_run(&mut engine, T0, T0 + 2 * MIN, &browser_gone);
        assert!(platform_open(&engine).is_empty());
        let at = console_run(&mut engine, at, at + 15_000, &browser_gone);
        assert_eq!(
            platform_open(&engine),
            [(
                "devices:factory-console:kiosk:liveness".to_string(),
                "factory-console: kiosk browser not running".to_string()
            )]
        );
        let at = console_run(&mut engine, at, at + 2 * MIN + 15_000, &|_| {});
        assert!(platform_open(&engine).is_empty());
        // Browser and screen fine, but the dashboard stopped fetching 5 min ago.
        let fetched = at - 5 * MIN;
        let mut t = at;
        while t <= at + 2 * MIN {
            engine.evaluate(t, &console_signals(t, true, Some(fetched), &|_| {}));
            t += 15_000;
        }
        let open = platform_open(&engine);
        assert!(
            open[0].1.contains("no dashboard fetch for 7 min"),
            "{open:?}"
        );
        // An unknown address proves nothing: the alert holds instead of clearing.
        for _ in 0..20 {
            engine.evaluate(t, &console_signals(t, true, None, &|_| {}));
            t += 15_000;
        }
        assert_eq!(platform_open(&engine).len(), 1);
        // A blank screen with a 4 min 59 s old fetch is still a failure, for the screen.
        let screen_off = |p: &mut crate::platform::Platform| {
            p.kiosk.screen_on = Some(false);
            p.kiosk.panel_dpms = Some("Off".into());
        };
        let mut engine = quiet_engine();
        let mut t = T0;
        while t <= T0 + 2 * MIN {
            engine.evaluate(
                t,
                &console_signals(t, true, Some(t - 5 * MIN + 1_000), &screen_off),
            );
            t += 15_000;
        }
        assert_eq!(
            platform_open(&engine)[0].1,
            "factory-console: screen off (eDP-1 connected, DPMS Off, backlight 8%)"
        );
    }

    #[test]
    fn offline_or_stale_console_never_fires_and_holds_what_is_open() {
        let mut engine = quiet_engine();
        let everything_bad = |p: &mut crate::platform::Platform| {
            p.battery.health_percent = Some(10.0);
            p.oom_kills.count = Some(99);
            p.cpu_package.value = Some(95.0);
            p.chassis_fans[0].metric.value = Some(0.0);
            for c in &mut p.t2.components {
                c.present = false;
            }
            p.units.failed = vec![crate::platform::FailedUnit {
                name: "foo.service".into(),
                unit_file_state: Some("enabled".into()),
            }];
            p.kiosk.browser_running = Some(false);
        };
        // Healthy and online first, so every baseline exists.
        let at = console_run(&mut engine, T0, T0 + MIN, &|_| {});
        // Offline for two hours with every reading bad: nothing opens.
        let mut t = at;
        while t < at + 120 * MIN {
            engine.evaluate(t, &console_signals(t, false, Some(t), &everything_bad));
            t += 15_000;
        }
        assert!(platform_open(&engine).is_empty());
        // Online but its sample is stale (no live platform input): nothing opens.
        let stale = Signals {
            devices: Some(Default::default()),
            remote_devices: vec![("factory-console".into(), Default::default())],
            ..fleet(t, true, true)
        };
        engine.evaluate(t + 10 * MIN, &stale);
        assert!(platform_open(&engine).is_empty());
        // Live again with a fan stopped while hot: it opens, then going offline holds
        // it, and only live samples with every fan spinning clear it.
        let hot = |p: &mut crate::platform::Platform| {
            p.cpu_package.value = Some(95.0);
            p.chassis_fans[0].metric.value = Some(0.0);
        };
        let t = console_run(&mut engine, t + 11 * MIN, t + 12 * MIN, &hot);
        assert_eq!(platform_open(&engine).len(), 1);
        engine.evaluate(
            t + 30 * MIN,
            &console_signals(t + 30 * MIN, false, Some(t), &|_| {}),
        );
        engine.evaluate(t + 31 * MIN, &stale);
        assert_eq!(platform_open(&engine).len(), 1);
    }

    /// A CI snapshot with an offline runner, a failed run and a job no runner can take:
    /// all display only. `stuck` adds a job queued 20 min beside an idle matching runner.
    fn ci_snapshot(at: i64, stuck: bool) -> crate::ci::Snapshot {
        use crate::ci::*;
        let queued = |id: i64, stuck: bool, no_runner: bool| CiQueuedJob {
            id,
            run_id: id,
            repo: "factory".into(),
            workflow: Some("CI".into()),
            name: Some(format!("job {id}")),
            status: "queued".into(),
            labels: vec!["self-hosted".into(), "factory-linux".into()],
            wait_ms: 20 * MIN,
            idle_candidates: if stuck {
                vec!["factory-linux-20261231170000-ab12cd".into()]
            } else {
                vec![]
            },
            stuck,
            no_runner,
            ..Default::default()
        };
        let mut items = vec![queued(1, false, true)];
        if stuck {
            items.push(queued(2, true, false));
        }
        Snapshot {
            schema: 1,
            observed_at_ms: at,
            github_observed_at_ms: Some(at),
            runners: CiRunners {
                section: CiSection {
                    availability: CiAvailability::Available,
                    ..Default::default()
                },
                items: vec![CiRunner {
                    name: "factory-mac".into(),
                    status: Some("offline".into()),
                    ..Default::default()
                }],
            },
            queue: CiQueue {
                section: CiSection {
                    availability: CiAvailability::Partial,
                    ..Default::default()
                },
                items,
            },
            runs: vec![CiRun {
                id: 9,
                repo: "factory".into(),
                status: Some("completed".into()),
                conclusion: Some("failure".into()),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// factory-gpu's four slot units with the registrations GitHub lists: `online` of the
    /// four slots online (slot 4 busy, the rest idle), two stale offline registrations of
    /// old names, the Mac minis online or not, and no black-mac (its normal standby).
    fn fleet_snapshot(
        at: i64,
        online: usize,
        macs: bool,
        fallback: crate::ci::CiFallback,
    ) -> crate::ci::Snapshot {
        use crate::ci::*;
        let runner = |name: String, up: bool, busy: bool| CiRunner {
            name,
            status: Some(if up { "online" } else { "offline" }.into()),
            busy,
            ..Default::default()
        };
        let mut items: Vec<CiRunner> = (1..=online)
            .map(|n| {
                runner(
                    format!("factory-linux-s{n}-20270101185719-0a07e{n}"),
                    true,
                    n == 4,
                )
            })
            .collect();
        items.push(runner(
            "factory-linux-s3-20270101120000-deadbe".into(),
            false,
            false,
        ));
        items.push(runner(
            "factory-linux-20270101150205-cb4fb3".into(),
            false,
            false,
        ));
        items.push(runner("mac-mini".into(), macs, false));
        items.push(runner("mac-mini-2".into(), macs, false));
        Snapshot {
            schema: 1,
            observed_at_ms: at,
            github_observed_at_ms: Some(at),
            runners: CiRunners {
                section: CiSection {
                    availability: CiAvailability::Available,
                    ..Default::default()
                },
                items,
            },
            local: CiLocal {
                units: (1..=4)
                    .map(|n| CiUnit {
                        unit: format!("factory-linux-runner@{n}.service"),
                        availability: CiAvailability::Available,
                        active_state: Some("active".into()),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            fallback,
            ..Default::default()
        }
    }

    fn fallback_read(at: i64, active: bool, error: Option<&str>) -> crate::ci::CiFallback {
        crate::ci::CiFallback {
            availability: crate::ci::CiAvailability::Available,
            observed_at_ms: Some(at),
            dry_run: Some(false),
            mode: Some(if active { "hosted" } else { "self-hosted" }.into()),
            fallback_active: Some(active),
            last_check_at_ms: Some(at - 2 * MIN),
            last_check_error: error.map(Into::into),
            switched_to_hosted: Some(if active { 9 } else { 0 }),
            managed: Some(9),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn ci_runner_alerts_wait_15_min_and_ignore_stale_registrations_and_black_mac() {
        let (_slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let mut store = crate::ci::Store::default();
        let keys = |engine: &Engine| active(engine).into_iter().map(|a| a.0).collect::<Vec<_>>();
        let mut run = async |engine: &mut Engine, at: i64, snapshot: crate::ci::Snapshot| {
            store.apply(crate::ci::Read::Snapshot(Box::new(snapshot)));
            let signals = Signals {
                ci: store.alert_input(at),
                ..Default::default()
            };
            engine.tick(at, &signals).await;
        };
        // All four slots online beside two stale offline registrations and no black-mac:
        // nothing opens, however long it lasts.
        for minute in 0..20 {
            let at = T0 + minute * MIN;
            run(
                &mut engine,
                at,
                fleet_snapshot(at, 4, true, fallback_read(at, false, None)),
            )
            .await;
        }
        assert!(keys(&engine).is_empty());
        // Slot 4 drops (three online) and the Mac minis go offline: nothing for 14 min...
        let start = T0 + 20 * MIN;
        for minute in 0..15 {
            let at = start + minute * MIN;
            run(
                &mut engine,
                at,
                fleet_snapshot(at, 3, false, fallback_read(at, false, None)),
            )
            .await;
        }
        assert!(keys(&engine).is_empty(), "{:?}", keys(&engine));
        // ...then at 15 min both open.
        let at = start + 15 * MIN;
        run(
            &mut engine,
            at,
            fleet_snapshot(at, 3, false, fallback_read(at, false, None)),
        )
        .await;
        let open = active(&engine);
        let summary = |key: &str| {
            open.iter()
                .find(|a| a.0 == key)
                .map(|a| a.2.clone())
                .unwrap()
        };
        assert_eq!(keys(&engine), [CI_LINUX_SLOTS, CI_MAC_OFFLINE]);
        assert_eq!(
            summary(CI_LINUX_SLOTS),
            "3 of 4 Linux runner slots online on factory-gpu for 15 min (offline: slot 4)"
        );
        assert!(
            summary(CI_MAC_OFFLINE).starts_with(
                "No Mac mini CI runner online for 15 min (mac-mini, mac-mini-2 offline)"
            )
        );
        // Back to full strength: both clear.
        let at = start + 16 * MIN;
        run(
            &mut engine,
            at,
            fleet_snapshot(at, 4, true, fallback_read(at, false, None)),
        )
        .await;
        assert!(keys(&engine).is_empty());
    }

    #[tokio::test]
    async fn ci_fallback_alerts_open_while_active_or_failing_and_hold_while_unreadable() {
        let (_slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let mut store = crate::ci::Store::default();
        let keys = |engine: &Engine| active(engine).into_iter().map(|a| a.0).collect::<Vec<_>>();
        let mut run = async |engine: &mut Engine, at: i64, fallback: crate::ci::CiFallback| {
            store.apply(crate::ci::Read::Snapshot(Box::new(fleet_snapshot(
                at, 4, true, fallback,
            ))));
            let signals = Signals {
                ci: store.alert_input(at),
                ..Default::default()
            };
            engine.tick(at, &signals).await;
        };
        run(&mut engine, T0, fallback_read(T0, false, None)).await;
        assert!(keys(&engine).is_empty());
        // Active opens at once.
        let at = T0 + MIN;
        run(&mut engine, at, fallback_read(at, true, None)).await;
        assert_eq!(keys(&engine), [CI_FALLBACK_ACTIVE]);
        assert!(
            active(&engine)[0]
                .2
                .contains("9 managed repositories run Linux jobs on GitHub-hosted runners")
        );
        // Unreadable /status holds it open.
        let at = T0 + 2 * MIN;
        let unreadable = crate::ci::CiFallback {
            availability: crate::ci::CiAvailability::Error,
            detail: Some("timed out".into()),
            ..Default::default()
        };
        run(&mut engine, at, unreadable).await;
        assert_eq!(keys(&engine), [CI_FALLBACK_ACTIVE]);
        // Flipped back, but the Worker's last check errored: active clears, check opens.
        let at = T0 + 3 * MIN;
        run(
            &mut engine,
            at,
            fallback_read(at, false, Some("GitHub 502: Bad Gateway")),
        )
        .await;
        assert_eq!(keys(&engine), [CI_FALLBACK_CHECK]);
        assert_eq!(
            active(&engine)[0].2,
            "CI fallback check failing: GitHub 502: Bad Gateway"
        );
        // A fresh check clears it; one 20 min old fails again.
        let at = T0 + 4 * MIN;
        run(&mut engine, at, fallback_read(at, false, None)).await;
        assert!(keys(&engine).is_empty());
        let at = T0 + 5 * MIN;
        let mut old = fallback_read(at, false, None);
        old.last_check_at_ms = Some(at - 20 * MIN);
        run(&mut engine, at, old).await;
        assert_eq!(keys(&engine), [CI_FALLBACK_CHECK]);
        assert!(
            active(&engine)[0]
                .2
                .starts_with("CI fallback last checked 20 min ago")
        );
    }

    #[tokio::test]
    async fn ci_stuck_queue_opens_on_a_stuck_job_and_holds_without_a_fresh_queue() {
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        let mut store = crate::ci::Store::default();
        let mut tick = |at: i64, snapshot: Option<crate::ci::Snapshot>| {
            if let Some(snapshot) = snapshot {
                store.apply(crate::ci::Read::Snapshot(Box::new(snapshot)));
            }
            Signals {
                ci: store.alert_input(at),
                ..Default::default()
            }
        };
        let keys = |engine: &Engine| active(engine).into_iter().map(|a| a.0).collect::<Vec<_>>();
        // Failures, an offline runner and a job with no runner online open nothing.
        for minute in 0..3 {
            let at = T0 + minute * MIN;
            let signals = tick(at, Some(ci_snapshot(at, false)));
            engine.tick(at, &signals).await;
        }
        assert!(keys(&engine).is_empty());
        assert!(slack.posts.lock().unwrap().is_empty());
        // A stuck job opens ci:stuck_queue once.
        for minute in 3..5 {
            let at = T0 + minute * MIN;
            let signals = tick(at, Some(ci_snapshot(at, true)));
            engine.tick(at, &signals).await;
        }
        assert_eq!(keys(&engine), [CI_STUCK]);
        let (_, severity, summary, _) = active(&engine).remove(0);
        assert_eq!(severity, AlertSeverity::Warning);
        assert!(
            summary.starts_with("1 CI job queued over 15 min while a matching self-hosted runner is online and idle: factory · CI / job 2 (20 min; idle: factory-linux-20261231170000-ab12cd)"),
            "{summary}"
        );
        let opening = slack.posts.lock().unwrap()[0].to_string();
        assert!(
            opening.contains("CI job is stuck in the queue"),
            "{opening}"
        );
        assert!(
            opening
                .contains("https://github.com/Metacomet-Technologies/factory/actions/runs/2/job/2"),
            "{opening}"
        );
        assert!(
            opening.contains("https://factory-gpu.bearded-pompano.ts.net/ci\""),
            "{opening}"
        );
        // No fresh snapshot (collector stopped): the alert holds, nothing is posted.
        let at = T0 + 9 * MIN;
        let signals = tick(at, None);
        assert!(signals.ci.is_none());
        engine.tick(at, &signals).await;
        assert_eq!(keys(&engine), [CI_STUCK]);
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        // A fresh queue without stuck jobs clears it with a recovery reply.
        let at = T0 + 10 * MIN;
        let signals = tick(at, Some(ci_snapshot(at, false)));
        engine.tick(at, &signals).await;
        assert!(keys(&engine).is_empty());
        let posts = slack.posts.lock().unwrap();
        assert!(posts.iter().any(|p| p.get("thread_ts").is_some()));
        assert!(posts.iter().all(|p| !p.to_string().contains("factory-mac")));
    }

    type GoldenCase = (
        &'static str,
        AlertSeverity,
        &'static str,
        Vec<(String, String)>,
    );
    /// Every alert key the engine posts, with a summary in the engine's own format and,
    /// where the opening signal has them, its saved links: (key, severity, summary, links).
    fn golden_cases() -> Vec<GoldenCase> {
        use AlertSeverity::{Critical, Info, Warning};
        let repo = messages::REPO_URL;
        let sha = "def5678ffffffffffffffffffffffffffffffffff";
        let links = |pairs: &[(&str, String)]| {
            pairs
                .iter()
                .map(|(label, url)| (label.to_string(), url.clone()))
                .collect::<Vec<_>>()
        };
        vec![
            (
                "node:factory-gpu",
                Critical,
                "factory-gpu offline for more than 5 min",
                vec![],
            ),
            (
                "node:factory-console",
                Info,
                "factory-console offline for more than 5 min",
                vec![],
            ),
            (
                "node:factory-mac",
                Info,
                "factory-mac offline for more than 5 min",
                vec![],
            ),
            (
                "node:factory-kvm",
                Info,
                "factory-kvm offline for more than 5 min",
                vec![],
            ),
            (
                "node:factory-nas",
                Critical,
                "factory-nas offline for more than 5 min",
                vec![],
            ),
            (
                "service:factory-gpu/meter-http",
                Warning,
                "factory-gpu/meter-http failing for 3 consecutive checks: connection refused",
                vec![],
            ),
            (
                "service:factory-gpu/ollama-http",
                Warning,
                "factory-gpu/ollama-http failing for 3 consecutive checks: <!channel> & <http://x|y> http://x @here",
                vec![],
            ),
            (
                "service:factory-gpu/tailscaled",
                Warning,
                "factory-gpu/tailscaled failing for 3 consecutive checks: inactive",
                vec![],
            ),
            (
                "service:factory-gpu/amp-runner",
                Warning,
                "factory-gpu/amp-runner failing for 3 consecutive checks: failed",
                vec![],
            ),
            (
                "service:factory-gpu/factory-api",
                Warning,
                "factory-gpu/factory-api failing for 3 consecutive checks: HTTP 500",
                vec![],
            ),
            (
                "service:factory-gpu/kiosk-static",
                Warning,
                "factory-gpu/kiosk-static failing for 3 consecutive checks: HTTP 404",
                vec![],
            ),
            (
                "service:factory-gpu/backup-timer",
                Warning,
                "factory-gpu/backup-timer failing for 3 consecutive checks: inactive",
                vec![],
            ),
            (
                "service:factory-gpu/rdp",
                Warning,
                "factory-gpu/rdp failing for 3 consecutive checks: connection timed out",
                vec![],
            ),
            (
                "gpu:temperature",
                Critical,
                "GPU temperature 89 °C, above 85 °C for 2 min",
                vec![],
            ),
            (
                "gpu:unavailable",
                Critical,
                "GPU not present on PCI (no NVIDIA display device in /sys/bus/pci/devices); nvidia-smi failing for 3 min (12 samples): No devices were found",
                vec![],
            ),
            (
                "gpu:unavailable",
                Critical,
                "nvidia-smi failing for 2 min (8 samples): Unable to determine the device handle; GPU still present on PCI at 0000:01:00.0",
                vec![],
            ),
            (
                "gpu:hw_slowdown",
                Warning,
                "GPU hardware slowdown (hw_thermal_slowdown) active for 6 min",
                vec![],
            ),
            (
                "gpu:xid",
                Warning,
                "NVIDIA Xid 79 (2 new kernel log lines): NVRM: Xid (PCI:0000:01:00): 79, pid=1234, GPU has fallen off the bus.",
                vec![],
            ),
            (
                "kernel:oom",
                Warning,
                "OOM killer killed ollama (1 kill in the kernel log): Out of memory: Killed process 4242 (ollama) total-vm:1234kB",
                vec![],
            ),
            (
                "kernel:hardware",
                Critical,
                "kernel hardware errors (disk I/O): 3 new kernel log lines; newest: I/O error, dev nvme0n1, sector 1234",
                vec![],
            ),
            (
                "systemd:failed:apt-daily.service",
                Warning,
                "systemd unit apt-daily.service failed",
                vec![],
            ),
            (
                "systemd:restart_loop:meter.service",
                Warning,
                "systemd unit meter.service restarted 4 times in 15 min",
                vec![],
            ),
            (
                "devices:telemetry",
                Warning,
                "device telemetry stale: no fast sample for 3 min",
                vec![],
            ),
            (
                "devices:cpu:temperature:warning",
                Warning,
                "CPU temperature 82.5 C (warning 80 C)",
                vec![],
            ),
            (
                "devices:cpu:temperature:critical",
                Critical,
                "CPU temperature 96 C (critical 95 C)",
                vec![],
            ),
            (
                "devices:cpu:temperature:sustained",
                Critical,
                "CPU temperature at or above 85 C for 15 min",
                vec![],
            ),
            (
                "devices:fs:/:space:warning",
                Warning,
                "filesystem / space 87.2% (warning 85%)",
                vec![],
            ),
            (
                "devices:fs:/:space:critical",
                Critical,
                "filesystem / space 96% (critical 95%)",
                vec![],
            ),
            (
                "devices:fs:/:inodes:warning",
                Warning,
                "filesystem / inodes 88% (warning 85%)",
                vec![],
            ),
            (
                "devices:fs:/:filling",
                Warning,
                "filesystem / filling fast: 4.2 GiB/h, full in about 9 h (18% free)",
                vec![],
            ),
            (
                "devices:smart:nvme-Samsung_990_PRO_S7xxx",
                Critical,
                "SMART unhealthy for nvme-Samsung_990_PRO_S7xxx",
                vec![],
            ),
            (
                "devices:fan:nct6687 fan2",
                Warning,
                "fan nct6687 fan2 stopped: 0 rpm in 2 consecutive samples; it reported 1180 rpm before",
                vec![],
            ),
            (
                "devices:factory-console:telemetry",
                Warning,
                "factory-console: device telemetry stale: no fast sample for 4 min",
                vec![],
            ),
            (
                "devices:factory-console:cpu:temperature:sustained",
                Critical,
                "factory-console: CPU temperature at or above 85 C for 15 min",
                vec![],
            ),
            (
                "devices:factory-console:power:discharging-on-mains",
                Warning,
                "factory-console: battery discharging on mains for 10 min",
                vec![],
            ),
            (
                "devices:factory-console:power:battery-low",
                Critical,
                "factory-console: battery below 30% while discharging",
                vec![],
            ),
            (
                "devices:factory-console:battery:health_drop",
                Warning,
                "factory-console: battery health 78.0% of design, 6.0 points under its 84.0% baseline (cycles 310 then, 322 now); alerts at 5 points for 30 min",
                vec![],
            ),
            (
                "devices:factory-console:t2:drivers",
                Warning,
                "factory-console: T2 drivers missing on kernel 7.3.0: applesmc (module not loaded)",
                vec![],
            ),
            (
                "devices:factory-console:cooling:fan_stopped",
                Warning,
                "factory-console: applesmc fan1 at 0 rpm with the CPU package at 74 C (at or above 70 C for 4 samples); clears when every fan spins",
                vec![],
            ),
            (
                "devices:factory-console:kernel:oom",
                Warning,
                "factory-console: kernel OOM killer killed a process (2 OOM kills this boot); clears after 30 min without another",
                vec![],
            ),
            (
                "devices:factory-console:systemd:failed:cage.service",
                Warning,
                "factory-console: systemd unit cage.service failed",
                vec![],
            ),
            (
                "devices:factory-console:kiosk:liveness",
                Warning,
                "factory-console: kiosk not live for 2 min: internal panel off (DPMS Off)",
                vec![],
            ),
            (
                "devices:factory-kvm:kvmd:temperature",
                Warning,
                "factory-kvm: kvmd CPU temperature 81.5 C, at or above 80 C in 3 consecutive samples; clears below 75 C",
                vec![],
            ),
            (
                "devices:factory-kvm:kvmd:throttling",
                Warning,
                "factory-kvm: kvmd reports undervoltage, freq_capped now in 3 consecutive samples",
                vec![],
            ),
            (
                "devices:factory-mac:disk:low_free",
                Warning,
                "factory-mac: data volume low on free space: 7.5% free (12.0 GiB of 160.0 GiB), under 10% for 10 min",
                vec![],
            ),
            (
                "ci:stuck_queue",
                Warning,
                "1 CI job queued over 15 min while a matching self-hosted runner is online and idle: factory · CI / rust (22 min; idle: factory-linux-s2-20261231170000-ab12cd)",
                links(&[
                    (
                        "Open stuck job",
                        format!("{}/factory/actions/runs/9001/job/77001", messages::ORG_URL),
                    ),
                    (
                        "Repository Actions",
                        format!("{}/factory/actions", messages::ORG_URL),
                    ),
                ]),
            ),
            (
                "ci:linux_slots",
                Warning,
                "2 of 4 Linux runner slots online on factory-gpu for 15 min (offline: slot 3, slot 4)",
                vec![],
            ),
            (
                "ci:mac_offline",
                Warning,
                "No Mac mini CI runner online for 15 min (mac-mini, mac-mini-2 offline); iPhone jobs wait for black-mac or queue",
                vec![],
            ),
            (
                "ci:fallback_active",
                Warning,
                "CI fallback active: no factory-linux runner was online, so 3 managed repositories run Linux jobs on GitHub-hosted runners until factory-gpu's runners return",
                vec![],
            ),
            (
                "ci:fallback_check",
                Warning,
                "CI fallback check failing: GitHub API 502 Bad Gateway",
                vec![],
            ),
            (
                "deploy:stale",
                Warning,
                "auto-deploy has not checked main for 22 min",
                vec![],
            ),
            (
                "deploy:main_red",
                Warning,
                "main abc1234 failed CI; auto-deploy is holding the running build",
                links(&[
                    (
                        "Open CI run",
                        format!("{repo}/commit/abc1234000000000000000000000000000000000/checks"),
                    ),
                    (
                        "Open commit",
                        format!("{repo}/commit/abc1234000000000000000000000000000000000"),
                    ),
                ]),
            ),
            (
                "deploy:failed",
                Warning,
                "auto-deploy of def5678 rolled back factory-api, kiosk: health check failed",
                links(&[
                    ("Open commit", format!("{repo}/commit/{sha}")),
                    ("Open CI run", format!("{repo}/commit/{sha}/checks")),
                ]),
            ),
            (
                "meter:sync",
                Warning,
                "meter sync gap: no successful sync for 6 min",
                vec![],
            ),
            (
                "pricing:Claude Sonnet:anthropic/claude-sonnet-5",
                Info,
                "pricing.changed: new Claude Sonnet reference model pending: anthropic/claude-sonnet-5 (confirm on the dashboard)",
                vec![],
            ),
            (
                "backup:status",
                Warning,
                "backup: meter failed: disk full; r2 recovery point 30 h ago (last successful push 29 h ago)",
                vec![],
            ),
            (
                "clock:ntp",
                Warning,
                "factory-gpu clock not NTP-synchronized; pricing refreshes and data writes paused",
                vec![],
            ),
            (
                "network:lan_down",
                Critical,
                "network lan down for 2 min: gateway unreachable; peak loss 100%, peak RTT 10.2 ms, peak jitter 3.4 ms",
                vec![],
            ),
            (
                "network:wan_down",
                Critical,
                "network wan down for 2 min: ISP outage, every wan target lost; peak loss 100%",
                vec![],
            ),
            (
                "network:dns_down",
                Critical,
                "network dns down for 2 min: name resolution failing; peak loss unknown",
                vec![],
            ),
            (
                "network:throughput_low",
                Warning,
                "network throughput below 250 Mb/s in the last 3 ok speed tests: download 80, 90, 100 Mb/s; upload 10, 20, 30 Mb/s",
                vec![],
            ),
            (
                "network:speedtest_failing",
                Warning,
                "network speed test failing: the last 3 tests did not finish: failed: HTTP 503; timeout; failed: no route",
                vec![],
            ),
            (
                "retention:api",
                Warning,
                "api request retention not pruning for 25 h (skipped): rollups behind by 3 days",
                vec![],
            ),
            (
                "retention:meter",
                Warning,
                "meter request retention not pruning for 2 days (failed): database is locked",
                vec![],
            ),
            (
                "ups:on_battery",
                Warning,
                "UPS on battery: charge 48%, runtime 600 s, load 144 W, input 121 V; shutdown thresholds: charge 10%, runtime 120 s",
                vec![],
            ),
            (
                "ups:low_battery",
                Critical,
                "UPS low battery: charge 20%, runtime 800 s, load 144 W, input 0 V; shutdown thresholds: charge 10%, runtime 120 s",
                vec![],
            ),
            (
                "ups:replace_battery",
                Warning,
                "UPS replace battery: charge 80%, runtime 900 s, load 144 W, input 121 V",
                vec![],
            ),
            (
                "ups:comms_lost",
                Warning,
                "UPS comms lost: no successful read for 60 s; charge unknown, runtime unknown, load unknown, input unknown",
                vec![],
            ),
            (
                "ups:self_test:Done and warning",
                Warning,
                "UPS self-test failed: Done and warning; charge 80%, runtime 900 s, load 144 W, input 121 V; this is the replace-battery signal on NUT 2.8.4 (CyberPower RB reporting requires NUT >= 2.8.5)",
                vec![],
            ),
        ]
    }

    /// The opening post, threaded reply and resolved parent update for every case, plus
    /// a grouped parent and the unclean shutdown notice, one JSON object per line.
    fn golden_payloads() -> Vec<(String, Value)> {
        let config = config("http://127.0.0.1:9", None, false);
        let cleared = T0 + 12 * MIN;
        let mut out = vec![];
        for (key, severity, summary, links) in golden_cases() {
            let mut open = Open {
                key: key.into(),
                severity,
                summary: summary.into(),
                opened_at_ms: T0,
                slack_ts: Some("1791900000.000001".into()),
                attempts: 0,
                next_post_ms: T0,
                ups: None,
                links,
                children: vec![],
            };
            let facts: Vec<(&str, String)> = if key == "ups:on_battery" {
                vec![
                    ("Lowest charge", "32%".into()),
                    ("Lowest runtime", messages::runtime(390)),
                ]
            } else {
                vec![]
            };
            let case = format!("{key} | {}", one_line(summary, 40));
            out.push((format!("{case} | open"), opening(&config, &open, &[])));
            let (reply, update) = resolution(
                &config,
                &open,
                cleared,
                "12 min",
                &facts,
                "1791900000.000001",
            );
            if let Some(reply) = reply {
                out.push((format!("{case} | reply"), reply));
            }
            out.push((format!("{case} | update"), update));
            if key == "service:factory-gpu/meter-http" {
                open.children = vec!["LLM usage isn't syncing".into()];
                out.push((
                    format!("{case} | open with a grouped child"),
                    opening(&config, &open, &open.children),
                ));
            }
        }
        out.push((
            "devices:unsafe_shutdowns | notice".into(),
            notice(
                &config,
                "devices:unsafe_shutdowns:wwn-a:130",
                "factory-gpu: unclean shutdown recorded on wwn-a (129 → 130)",
                T0,
            ),
        ));
        out
    }

    #[test]
    fn slack_payloads_match_the_golden_file() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/alerts/slack-payloads.jsonl");
        let rendered: String = golden_payloads()
            .into_iter()
            .map(|(case, payload)| format!("{}\n", json!({"case": case, "payload": payload})))
            .collect();
        if std::env::var("UPDATE_SLACK_SNAPSHOTS").as_deref() == Ok("1") {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &rendered).unwrap();
        }
        let expected = std::fs::read_to_string(&path).unwrap_or_default();
        for (line, (want, got)) in expected.lines().zip(rendered.lines()).enumerate() {
            assert_eq!(
                want,
                got,
                "slack-payloads.jsonl line {}; rerun with UPDATE_SLACK_SNAPSHOTS=1 after checking the change",
                line + 1
            );
        }
        assert_eq!(expected.lines().count(), rendered.lines().count());
    }

    /// Contract checks every payload must meet, whatever its copy says.
    #[test]
    fn every_payload_keeps_the_block_kit_contract() {
        let payloads = golden_payloads();
        assert!(payloads.len() > 150, "{}", payloads.len());
        for (case, post) in &payloads {
            assert_eq!(post["unfurl_links"], false, "{case}");
            assert_eq!(post["unfurl_media"], false, "{case}");
            let text = post["text"].as_str().unwrap();
            assert!(
                !text.contains("http"),
                "{case}: fallback text has a URL: {text}"
            );
            let attachments = post["attachments"].as_array().unwrap();
            assert_eq!(attachments.len(), 1, "{case}");
            // Each status pairs one color, emoji and word (docs/alerts.md).
            let color = attachments[0]["color"].as_str().unwrap();
            let statuses: &[(&str, &str)] = match color {
                "#D94E35" => &[(":red_circle:", "Down")],
                "#9D7812" => &[(":warning:", "Degraded")],
                "#418D3B" => &[(":white_check_mark:", "Healthy")],
                "#728894" => &[
                    (":clock3:", "Stale"),
                    (":grey_question:", "Unknown"),
                    (":information_source:", "Info"),
                ],
                _ => panic!("{case}: unknown color {color}"),
            };
            let blocks = attachments[0]["blocks"].as_array().unwrap();
            let kinds: Vec<_> = blocks.iter().map(|b| b["type"].as_str().unwrap()).collect();
            let first = blocks[0]["text"]["text"].as_str().unwrap();
            let (emoji, word) = statuses
                .iter()
                .find(|(emoji, word)| {
                    first.starts_with(&format!("{emoji} *{word} · "))
                        || first.starts_with(&format!("{emoji} {word} · "))
                })
                .unwrap_or_else(|| panic!("{case}: title {first} does not match {color}"));
            // The fallback is one plain line led by the same status.
            assert!(
                text.starts_with(&format!("{emoji} {word}: ")),
                "{case}: {text}"
            );
            assert!(
                text.chars().count() <= messages::FALLBACK_MAX,
                "{case}: {text}"
            );
            assert!(!text.contains(['\n', '*', '`']), "{case}: {text}");
            let all = post.to_string();
            assert!(!all.contains(" 0 min"), "{case}: says 0 min");
            assert_eq!(kinds.last(), Some(&"context"), "{case}");
            if kinds[0] == "header" {
                assert!(
                    case.starts_with("network:") && case.ends_with("open"),
                    "{case}"
                );
                assert!(first.chars().count() <= 150, "{case}");
            } else {
                assert_eq!(kinds[0], "section", "{case}");
            }
            // Openings: title, impact, next step; resolved parents: title, outcome.
            let next = blocks
                .iter()
                .filter_map(|b| b["text"]["text"].as_str())
                .any(|t| t.starts_with("*Next:* ") || t.contains("\n*Next:* Nothing to do."));
            let reply = post.get("thread_ts").is_some();
            assert_eq!(next, !reply, "{case}");
            if reply {
                assert!(!kinds.contains(&"actions"), "{case}: reply has buttons");
            } else {
                assert!(kinds.contains(&"actions"), "{case}: no link button");
            }
            for block in blocks {
                for object in block["fields"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(block["elements"].as_array().into_iter().flatten())
                    .chain(block.get("text"))
                {
                    if object["type"] == "mrkdwn" {
                        assert_eq!(object["verbatim"], true, "{case}");
                        let text = object["text"].as_str().unwrap();
                        // Only our own dates may use Slack's <…> syntax.
                        for token in text.split('<').skip(1) {
                            assert!(token.starts_with("!date^"), "{case}: unescaped <{token}");
                        }
                    }
                }
                if let Some(fields) = block["fields"].as_array() {
                    assert!((1..=messages::MAX_FIELDS).contains(&fields.len()), "{case}");
                }
                if block["type"] == "actions" {
                    let buttons = block["elements"].as_array().unwrap();
                    assert!(
                        (1..=messages::MAX_BUTTONS).contains(&buttons.len()),
                        "{case}"
                    );
                    for button in buttons {
                        assert_eq!(button["type"], "button", "{case}");
                        assert!(
                            button["url"].as_str().unwrap().starts_with("https://"),
                            "{case}"
                        );
                        assert!(button.get("value").is_none(), "{case}");
                    }
                    let mut ids: Vec<_> = buttons
                        .iter()
                        .map(|b| b["action_id"].as_str().unwrap())
                        .collect();
                    ids.sort();
                    ids.dedup();
                    assert_eq!(ids.len(), buttons.len(), "{case}: duplicate action_id");
                }
                for object in block["fields"].as_array().into_iter().flatten() {
                    assert!(object["text"].as_str().unwrap().contains("*\n"), "{case}");
                }
            }
        }
    }

    #[test]
    fn buttons_cap_at_three_with_the_most_specific_first() {
        let payloads = golden_payloads();
        let buttons = |case: &str| {
            let (_, post) = payloads.iter().find(|(c, _)| c.starts_with(case)).unwrap();
            shape(post)["buttons"].clone()
        };
        // The dashboard runs on factory-gpu, so its outage links only what still works.
        assert_eq!(
            buttons("node:factory-gpu |"),
            json!([
                "Open PiKVM https://factory-kvm.bearded-pompano.ts.net",
                "Fallback status https://factory-ci-fallback.metacomet.workers.dev/status",
                "Tailscale machines https://login.tailscale.com/admin/machines"
            ])
        );
        // The dashboard first, then the saved job link; the CI page wins over the later
        // runner page and the cap drops the fourth candidate.
        assert_eq!(
            buttons("ci:stuck_queue |"),
            json!([
                "Open dashboard https://factory-gpu.bearded-pompano.ts.net/ci",
                "GitHub run https://github.com/Metacomet-Technologies/factory/actions/runs/9001/job/77001",
                "GitHub Actions https://github.com/Metacomet-Technologies/factory/actions"
            ])
        );
        assert_eq!(
            buttons("ci:fallback_active |"),
            json!([
                "Open dashboard https://factory-gpu.bearded-pompano.ts.net/ci",
                "Fallback status https://factory-ci-fallback.metacomet.workers.dev/status",
                "GitHub runners https://github.com/organizations/Metacomet-Technologies/settings/actions/runners"
            ])
        );
        // Fixed ids, so a Slack client never sees two buttons with one id.
        let (_, post) = payloads
            .iter()
            .find(|(c, _)| c.starts_with("deploy:failed |") && c.ends_with("open"))
            .unwrap();
        let ids: Vec<_> = post["attachments"][0]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["type"] == "actions")
            .unwrap()["elements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["action_id"].clone())
            .collect();
        assert_eq!(
            ids,
            [
                json!("open_dashboard"),
                json!("open_github_run"),
                json!("open_github_commit")
            ]
        );
    }

    #[test]
    fn dynamic_text_is_escaped_and_the_fallback_is_plain() {
        let payloads = golden_payloads();
        let (_, post) = payloads
            .iter()
            .find(|(c, _)| {
                c.starts_with("service:factory-gpu/ollama-http |") && c.ends_with("open")
            })
            .unwrap();
        assert_eq!(
            shape(post)["fields"][2],
            "Error: &lt;!channel&gt; &amp; &lt;http://x|y&gt; http://x @here"
        );
        assert_eq!(
            post["text"],
            ":warning: Degraded: Ollama is down on the GPU server. Local LLM requests fail until it's back."
        );
    }

    #[tokio::test]
    async fn a_parent_alert_covers_its_children_instead_of_posting_them() {
        let (slack, url) = fake_slack().await;
        let mut engine = Engine::load(config(&url, None, true));
        // meter-http fails every check from T0; meter last synced at T0.
        let meter_down = |now: i64, meter_ok: bool, synced: i64| {
            let mut signals = fleet(now, true, true);
            let gpu = &mut signals.fleet.as_mut().unwrap().nodes[0];
            gpu.services[1].ok = meter_ok;
            signals.meter_synced_at_ms = Some(synced);
            signals
        };
        for check in 0..3 {
            let now = T0 + check * 30_000;
            engine.tick(now, &meter_down(now, false, T0)).await;
        }
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        // The sync gap opens at 5 min but is not posted while the meter alert is open.
        for minute in 2..=8 {
            let now = T0 + minute * MIN;
            engine.tick(now, &meter_down(now, false, T0)).await;
        }
        let keys: Vec<_> = engine.view().active.into_iter().map(|a| a.key).collect();
        assert_eq!(keys, ["service:factory-gpu/meter-http", "meter:sync"]);
        assert_eq!(slack.posts.lock().unwrap().len(), 1);
        // The meter comes back but the sync gap outlives it: the gap posts then.
        let back = T0 + 9 * MIN;
        engine.tick(back, &meter_down(back, true, T0)).await;
        engine
            .tick(back + MIN, &meter_down(back + MIN, true, T0))
            .await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 4, "{posts:?}");
        // The gap posts on its own (openings go before recoveries), then the recovery
        // reply and resolved parent name the child they covered.
        assert!(
            posts[1]["text"]
                .as_str()
                .unwrap()
                .starts_with(":clock3: Stale: LLM usage isn't syncing. "),
            "{}",
            posts[1]
        );
        assert!(posts[1].get("thread_ts").is_none() && posts[1].get("ts").is_none());
        assert_eq!(posts[2]["thread_ts"], posts_ts(1));
        assert_eq!(posts[3]["ts"], posts_ts(1));
        // The resolved parent keeps the child it covered in its opening details.
        for post in &posts[3..] {
            assert!(
                shape(post)["fields"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("Also affected: LLM usage isn't syncing")),
                "{post}"
            );
        }
        // A child that clears while covered never posts.
        let mut engine = Engine::load(config(&url, None, true));
        let before = slack.posts.lock().unwrap().len();
        for check in 0..=16 {
            let now = T0 + check * 30_000;
            engine.tick(now, &meter_down(now, false, T0)).await;
        }
        let now = T0 + 9 * MIN;
        engine.tick(now, &meter_down(now, false, now)).await;
        engine
            .tick(now + MIN, &meter_down(now + MIN, true, now))
            .await;
        engine
            .tick(
                now + 2 * MIN,
                &meter_down(now + 2 * MIN, true, now + 2 * MIN),
            )
            .await;
        let posts = slack.posts.lock().unwrap().clone();
        assert_eq!(
            posts.len() - before,
            3,
            "opening, reply and parent update only"
        );
        assert!(posts[before..].iter().all(|p| {
            !p["text"]
                .as_str()
                .unwrap()
                .starts_with(":warning: LLM usage")
        }));
    }

    #[test]
    fn children_name_the_parent_that_covers_them() {
        let open = |keys: &'static [&'static str]| move |key: &str| keys.contains(&key);
        use messages::parent_of;
        assert_eq!(
            parent_of("meter:sync", open(&["service:factory-gpu/meter-http"])),
            Some("service:factory-gpu/meter-http".into())
        );
        assert_eq!(parent_of("meter:sync", open(&[])), None);
        assert_eq!(
            parent_of(
                "service:factory-console/rdp",
                open(&["node:factory-console"])
            ),
            Some("node:factory-console".into())
        );
        assert_eq!(
            parent_of(
                "devices:factory-mac:disk:low_free",
                open(&["node:factory-mac"])
            ),
            Some("node:factory-mac".into())
        );
        assert_eq!(
            parent_of("ci:mac_offline", open(&["node:factory-mac"])),
            Some("node:factory-mac".into())
        );
        assert_eq!(
            parent_of("ci:linux_slots", open(&["ci:fallback_active"])),
            Some("ci:fallback_active".into())
        );
        assert_eq!(
            parent_of("network:speedtest_failing", open(&["network:dns_down"])),
            Some("network:dns_down".into())
        );
        assert_eq!(
            parent_of("ci:fallback_check", open(&["network:wan_down"])),
            Some("network:wan_down".into())
        );
        // factory-gpu's own device keys and unrelated alerts have no parent.
        assert_eq!(
            parent_of("devices:fs:/:space:warning", open(&["node:fs"])),
            None
        );
        assert_eq!(parent_of("gpu:unavailable", open(&["gpu:xid"])), None);
    }
}
