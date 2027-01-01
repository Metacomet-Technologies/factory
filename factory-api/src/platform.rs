//! Console platform health (docs/devices.md, "Console platform health"): battery
//! wear and charge limit, CPU package temperature and chassis fans, the discrete GPU
//! temperature, thermal throttling counters, memory pressure, the Apple T2 drivers,
//! OOM kills, failed systemd units, SSD wear and the kiosk's browser and screen.
//!
//! The devices agent reads all of it unprivileged every fast sample and sends it as
//! the optional v1 `platform` block. `conform` is the block's contract: the agent
//! applies it before queueing, and factory-api rejects a block it would change.
//! factory-api keeps 24 h of the block in memory for charts (`History`); the
//! console alerts in alerts.rs read only the live current view.
use crate::devices::{Availability, HostSnapshot, Metric, NamedMetric, metric};
use crate::host::{PressureAverages, PressureResource};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    time::{Duration, Instant},
};
use utoipa::ToSchema;

const MAX_TEXT: usize = 256;
const MAX_INT: i64 = (1 << 53) - 1;
const MAX_FANS: usize = 8;
const MAX_UNITS: usize = 64;
const MAX_COMPONENTS: usize = 16;
const MAX_SSDS: usize = 16;
const HISTORY_MS: i64 = 24 * 3_600_000;
const MAX_POINTS: i64 = 360;
/// The T2 pieces the console needs; each alerts only once it has been seen present.
pub const T2_MODULES: [&str; 3] = ["t2bce_core", "t2bce_vhci", "applesmc"];
const APPLESMC: &str = "sys/bus/acpi/devices/APP0001:00";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Platform {
    /// Device wall clock when the block was read; not newer than the sample.
    pub observed_at_ms: i64,
    /// Running kernel release (`/proc/sys/kernel/osrelease`).
    pub kernel: Option<String>,
    pub battery: BatteryHealth,
    pub charge_limit: ChargeLimit,
    /// coretemp `Package id 0`, read every fast sample (`cpu.temperature` is the slow
    /// sample's).
    pub cpu_package: Metric,
    /// applesmc chassis fans, read every fast sample; never the amdgpu fan. At most 8.
    pub chassis_fans: Vec<NamedMetric>,
    /// Discrete GPU (amdgpu) edge temperature.
    pub gpu_temperature: Metric,
    pub throttling: Throttling,
    /// `/proc/pressure/memory`.
    pub memory_pressure: PressureResource,
    pub t2: T2Drivers,
    pub oom_kills: OomKills,
    pub units: FailedUnits,
    /// NVMe wear from the SMART snapshot, beside the drive's SMART fields. At most 16.
    pub ssd: Vec<SsdWear>,
    pub kiosk: KioskState,
}

/// The first `type=Battery` power supply. `full` and `full_design` are µAh
/// (`charge_*`) or µWh (`energy_*`); `unit` says which.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BatteryHealth {
    pub availability: Availability,
    pub cycle_count: Option<i64>,
    pub full: Option<i64>,
    pub full_design: Option<i64>,
    /// `uAh` or `uWh`.
    pub unit: Option<String>,
    /// `full / full_design × 100`, 0 to 200.
    pub health_percent: Option<f64>,
    pub detail: Option<String>,
}

/// The firmware charge ceiling, read only. `source` names the attribute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ChargeLimit {
    pub availability: Availability,
    pub percent: Option<f64>,
    pub source: Option<String>,
    pub detail: Option<String>,
}

/// Cumulative thermal throttle events since boot, summed per physical core and per
/// package (`/sys/devices/system/cpu/cpu*/thermal_throttle`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Throttling {
    pub availability: Availability,
    pub core_events: Option<i64>,
    pub package_events: Option<i64>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct T2Component {
    /// `t2bce_core`, `t2bce_vhci`, `applesmc`, `fans`, `keyboard` or `sensors`.
    pub name: String,
    pub present: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct T2Drivers {
    pub availability: Availability,
    /// At most 16.
    pub components: Vec<T2Component>,
    pub detail: Option<String>,
}

/// Kernel OOM-killer kills since boot (`oom_kill` in `/proc/vmstat`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct OomKills {
    pub availability: Availability,
    pub count: Option<i64>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FailedUnit {
    pub name: String,
    /// systemd `UnitFileState`, such as `enabled`, `static` or `disabled`.
    pub unit_file_state: Option<String>,
}

/// `systemctl list-units --state=failed`, without transient `systemd-run` units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FailedUnits {
    pub availability: Availability,
    /// At most 64.
    pub failed: Vec<FailedUnit>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SsdWear {
    pub kernel: String,
    /// `unsupported` when the drive's SMART is not passed through.
    pub availability: Availability,
    /// NVMe `percentage_used`, 0 to 255; null when the drive does not report it.
    pub percentage_used: Option<f64>,
    pub unsafe_shutdowns: Option<i64>,
    pub detail: Option<String>,
}

/// The kiosk browser (`--kiosk` Chrome or Chromium) and the internal panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KioskState {
    pub availability: Availability,
    pub browser_running: Option<bool>,
    pub browser_user: Option<String>,
    /// Host of the browser's `--app=` URL.
    pub app_host: Option<String>,
    /// Internal panel connector, such as `eDP-1`.
    pub panel: Option<String>,
    /// DRM `status`, such as `connected`.
    pub panel_status: Option<String>,
    /// DRM `dpms`, such as `On`.
    pub panel_dpms: Option<String>,
    pub backlight: Option<String>,
    pub backlight_percent: Option<f64>,
    /// Panel connected, enabled, DPMS On, backlight above 0 and not blanked.
    pub screen_on: Option<bool>,
    pub detail: Option<String>,
}

/// factory-api's own record of the dashboard a device shows: when its browser last
/// fetched dashboard data (any successful `GET /v1/…` or `/version.json` from one of
/// the device's tailnet addresses, as Tailscale Serve reports them). Server-owned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DashboardRefresh {
    /// `unsupported` until the device's address is known.
    pub availability: Availability,
    pub last_refresh_ms: Option<i64>,
    /// factory-api start: no refresh before it is known.
    pub tracking_since_ms: i64,
    pub detail: Option<String>,
}

pub(crate) fn clip(text: &mut String) {
    if text.len() > MAX_TEXT {
        let mut end = MAX_TEXT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

pub(crate) fn clip_opt(text: &mut Option<String>) {
    if let Some(text) = text {
        clip(text);
    }
}

pub(crate) fn in_range(value: Option<f64>, low: f64, high: f64) -> bool {
    value.is_none_or(|v| v.is_finite() && (low..=high).contains(&v))
}

pub(crate) fn int_ok(value: Option<i64>) -> bool {
    value.is_none_or(|v| (0..=MAX_INT).contains(&v))
}

/// A sub-block outside the contract becomes `error` with its readings cleared.
fn fail(availability: &mut Availability, detail: &mut Option<String>, why: &str) {
    *availability = Availability::Error;
    *detail = Some(why.into());
}

fn conform_metric(metric: &mut Metric, unit: &str, at: i64) {
    metric.unit = unit.into();
    metric.observed_at_ms = metric.observed_at_ms.min(at);
    clip_opt(&mut metric.detail);
    if metric.availability != Availability::Available {
        metric.value = None;
        return;
    }
    let (low, high) = match unit {
        "C" => (-40.0, 150.0),
        _ => (0.0, 30_000.0),
    };
    if !metric
        .value
        .is_some_and(|v| v.is_finite() && (low..=high).contains(&v))
    {
        metric.availability = Availability::Error;
        metric.value = None;
        metric.detail = Some("value outside the contract range".into());
    }
}

fn conform_pressure(pressure: &mut PressureResource) {
    clip_opt(&mut pressure.detail);
    let ok = |a: &Option<PressureAverages>| {
        a.as_ref().is_none_or(|a| {
            [a.avg10, a.avg60, a.avg300]
                .iter()
                .all(|v| v.is_finite() && (0.0..=100.0).contains(v))
                && a.total_us <= MAX_INT as u64
        })
    };
    if pressure.availability == Availability::Available
        && !(ok(&pressure.some) && ok(&pressure.full))
    {
        fail(
            &mut pressure.availability,
            &mut pressure.detail,
            "pressure outside the contract range",
        );
    }
    if pressure.availability != Availability::Available {
        pressure.some = None;
        pressure.full = None;
    }
}

/// Keep a block inside the v1 contract without discarding good readings: a value the
/// server would reject turns its own sub-block into `error`. The agent runs it before
/// queueing; `validate` rejects any block it would change.
pub fn conform(p: &mut Platform, sample_at: i64) {
    p.observed_at_ms = p.observed_at_ms.min(sample_at);
    let at = p.observed_at_ms;
    clip_opt(&mut p.kernel);

    let b = &mut p.battery;
    clip_opt(&mut b.unit);
    clip_opt(&mut b.detail);
    if b.availability == Availability::Available
        && !(int_ok(b.cycle_count)
            && b.cycle_count.is_none_or(|c| c <= 1_000_000)
            && int_ok(b.full)
            && int_ok(b.full_design)
            && in_range(b.health_percent, 0.0, 200.0))
    {
        fail(
            &mut b.availability,
            &mut b.detail,
            "battery reading outside the contract range",
        );
    }
    if b.availability != Availability::Available {
        (
            b.cycle_count,
            b.full,
            b.full_design,
            b.unit,
            b.health_percent,
        ) = (None, None, None, None, None);
    }

    let c = &mut p.charge_limit;
    clip_opt(&mut c.source);
    clip_opt(&mut c.detail);
    if c.availability == Availability::Available && !in_range(c.percent, 0.0, 100.0) {
        fail(
            &mut c.availability,
            &mut c.detail,
            "charge limit outside 0-100",
        );
    }
    if c.availability != Availability::Available {
        c.percent = None;
    }

    conform_metric(&mut p.cpu_package, "C", at);
    conform_metric(&mut p.gpu_temperature, "C", at);
    p.chassis_fans.truncate(MAX_FANS);
    let mut names = BTreeSet::new();
    p.chassis_fans.retain_mut(|fan| {
        clip(&mut fan.name);
        conform_metric(&mut fan.metric, "rpm", at);
        names.insert(fan.name.clone())
    });

    let t = &mut p.throttling;
    clip_opt(&mut t.detail);
    if t.availability == Availability::Available
        && !(int_ok(t.core_events) && int_ok(t.package_events))
    {
        fail(
            &mut t.availability,
            &mut t.detail,
            "throttle count outside the contract range",
        );
    }
    if t.availability != Availability::Available {
        (t.core_events, t.package_events) = (None, None);
    }

    conform_pressure(&mut p.memory_pressure);

    let t2 = &mut p.t2;
    clip_opt(&mut t2.detail);
    t2.components.truncate(MAX_COMPONENTS);
    let mut names = BTreeSet::new();
    t2.components.retain_mut(|c| {
        clip(&mut c.name);
        clip_opt(&mut c.detail);
        names.insert(c.name.clone())
    });
    if t2.availability != Availability::Available {
        t2.components.clear();
    }

    let o = &mut p.oom_kills;
    clip_opt(&mut o.detail);
    if o.availability == Availability::Available && !int_ok(o.count) {
        fail(
            &mut o.availability,
            &mut o.detail,
            "OOM count outside the contract range",
        );
    }
    if o.availability != Availability::Available {
        o.count = None;
    }

    let u = &mut p.units;
    clip_opt(&mut u.detail);
    u.failed.truncate(MAX_UNITS);
    for unit in &mut u.failed {
        clip(&mut unit.name);
        clip_opt(&mut unit.unit_file_state);
    }
    if u.availability != Availability::Available {
        u.failed.clear();
    }

    p.ssd.truncate(MAX_SSDS);
    for ssd in &mut p.ssd {
        clip(&mut ssd.kernel);
        clip_opt(&mut ssd.detail);
        if ssd.availability == Availability::Available
            && !(in_range(ssd.percentage_used, 0.0, 255.0) && int_ok(ssd.unsafe_shutdowns))
        {
            fail(
                &mut ssd.availability,
                &mut ssd.detail,
                "SSD wear outside the contract range",
            );
        }
        if ssd.availability != Availability::Available {
            (ssd.percentage_used, ssd.unsafe_shutdowns) = (None, None);
        }
    }

    let k = &mut p.kiosk;
    for text in [
        &mut k.browser_user,
        &mut k.app_host,
        &mut k.panel,
        &mut k.panel_status,
        &mut k.panel_dpms,
        &mut k.backlight,
        &mut k.detail,
    ] {
        clip_opt(text);
    }
    if k.availability == Availability::Available && !in_range(k.backlight_percent, 0.0, 100.0) {
        fail(
            &mut k.availability,
            &mut k.detail,
            "backlight outside 0-100",
        );
    }
    if k.availability != Availability::Available {
        k.browser_running = None;
        k.browser_user = None;
        k.app_host = None;
        k.panel = None;
        k.panel_status = None;
        k.panel_dpms = None;
        k.backlight = None;
        k.backlight_percent = None;
        k.screen_on = None;
    }
}

/// The first path where two JSON values differ.
pub(crate) fn first_difference(a: &Value, b: &Value, path: String) -> Option<String> {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => a.keys().chain(b.keys()).find_map(|key| {
            first_difference(
                a.get(key).unwrap_or(&Value::Null),
                b.get(key).unwrap_or(&Value::Null),
                format!("{path}.{key}"),
            )
        }),
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => a
            .iter()
            .zip(b)
            .enumerate()
            .find_map(|(i, (a, b))| first_difference(a, b, format!("{path}[{i}]"))),
        _ => (a != b).then_some(path),
    }
}

/// Server-side check of a sample's `platform` block: the shape must parse, and
/// `conform` must leave it unchanged. Err is (code, field, message).
pub fn validate(value: &Value, sample_at: i64) -> Result<Platform, (&'static str, String, String)> {
    let platform: Platform = serde_json::from_value(value.clone()).map_err(|error| {
        (
            "invalid_field",
            "platform".to_string(),
            format!("platform: {error}"),
        )
    })?;
    let mut conformed = platform.clone();
    conform(&mut conformed, sample_at);
    if conformed != platform {
        let given = serde_json::to_value(&platform).unwrap_or_default();
        let fixed = serde_json::to_value(&conformed).unwrap_or_default();
        let mut field = first_difference(&given, &fixed, "platform".into())
            .unwrap_or_else(|| "platform".into());
        // A failed range check turns its sub-block to `error`: name the sub-block.
        for suffix in [".availability", ".detail"] {
            if let Some(parent) = field.strip_suffix(suffix) {
                field = parent.to_string();
            }
        }
        let message = format!("{field} is outside the contract (docs/devices-ingest.md)");
        return Err(("invalid_metric", field, message));
    }
    Ok(platform)
}

/// Reads below `root` with the devices probe's timeout, so a stuck sysfs attribute
/// (an SMC read that never returns) costs one probe, not the sample.
struct Reader<'a> {
    root: &'a Path,
    timeout: Duration,
}

impl Reader<'_> {
    fn text(&self, rel: &str) -> Result<String, Availability> {
        crate::devices::read_text_within(&self.root.join(rel), self.timeout).map_err(|denied| {
            if denied {
                Availability::PermissionDenied
            } else {
                Availability::Error
            }
        })
    }
    fn exists(&self, rel: &str) -> bool {
        self.root.join(rel).exists()
    }
    fn trimmed(&self, rel: &str) -> Option<String> {
        self.text(rel).ok().map(|text| text.trim().to_string())
    }
    fn int(&self, rel: &str) -> Option<i64> {
        self.trimmed(rel)?.parse().ok()
    }
    fn names(&self, rel: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join(rel))
            .map(|dir| {
                dir.flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

fn battery(r: &Reader) -> BatteryHealth {
    let mut out = BatteryHealth {
        availability: Availability::Unsupported,
        cycle_count: None,
        full: None,
        full_design: None,
        unit: None,
        health_percent: None,
        detail: Some("no battery power supply".into()),
    };
    let Some(name) = r.names("sys/class/power_supply").into_iter().find(|name| {
        r.trimmed(&format!("sys/class/power_supply/{name}/type"))
            .as_deref()
            == Some("Battery")
    }) else {
        return out;
    };
    let dir = format!("sys/class/power_supply/{name}");
    out.availability = Availability::Available;
    out.cycle_count = r.int(&format!("{dir}/cycle_count")).filter(|c| *c >= 0);
    for (kind, unit) in [("charge", "uAh"), ("energy", "uWh")] {
        let full = r.int(&format!("{dir}/{kind}_full"));
        let design = r.int(&format!("{dir}/{kind}_full_design"));
        if full.is_some() || design.is_some() {
            out.full = full.filter(|v| *v >= 0);
            out.full_design = design.filter(|v| *v >= 0);
            out.unit = Some(unit.into());
            break;
        }
    }
    out.health_percent = match (out.full, out.full_design) {
        (Some(full), Some(design)) if design > 0 => {
            Some(((full as f64 / design as f64) * 1000.0).round() / 10.0)
        }
        _ => None,
    };
    out.detail = match (out.health_percent, out.cycle_count) {
        (Some(_), Some(_)) => Some(name),
        (None, _) => Some(format!("{name}: no full and design capacity")),
        (_, None) => Some(format!("{name}: no cycle count")),
    };
    out
}

fn charge_limit(r: &Reader) -> ChargeLimit {
    let mut candidates = vec![format!("{APPLESMC}/battery_charge_limit")];
    candidates.extend(
        r.names("sys/class/power_supply")
            .into_iter()
            .map(|name| format!("sys/class/power_supply/{name}/charge_control_end_threshold")),
    );
    let Some(path) = candidates.into_iter().find(|path| r.exists(path)) else {
        return ChargeLimit {
            availability: Availability::Unsupported,
            percent: None,
            source: None,
            detail: Some("no battery_charge_limit or charge_control_end_threshold".into()),
        };
    };
    let source = Some(format!("/{path}"));
    match r.text(&path) {
        Ok(text) => match text.trim().parse::<f64>() {
            Ok(value) if (0.0..=100.0).contains(&value) => ChargeLimit {
                availability: Availability::Available,
                percent: Some(value),
                source,
                detail: None,
            },
            _ => ChargeLimit {
                availability: Availability::Error,
                percent: None,
                source,
                detail: Some("malformed".into()),
            },
        },
        Err(availability) => ChargeLimit {
            availability,
            percent: None,
            source,
            detail: Some("unreadable".into()),
        },
    }
}

/// (name, hwmon directory) for every hwmon chip.
fn hwmons(r: &Reader) -> Vec<(String, String)> {
    r.names("sys/class/hwmon")
        .into_iter()
        .map(|chip| {
            let dir = format!("sys/class/hwmon/{chip}");
            (r.trimmed(&format!("{dir}/name")).unwrap_or(chip), dir)
        })
        .collect()
}

fn celsius(r: &Reader, rel: &str, at: i64) -> Metric {
    match r.text(rel) {
        Ok(text) => match text.trim().parse::<f64>() {
            Ok(milli) => metric("C", at, Availability::Available, Some(milli / 1000.0), None),
            Err(_) => metric("C", at, Availability::Error, None, Some("malformed".into())),
        },
        Err(availability) => metric(
            "C",
            at,
            availability,
            None,
            Some(format!("/{rel} unreadable")),
        ),
    }
}

/// coretemp's package sensor, else its hottest input.
fn cpu_package(r: &Reader, chips: &[(String, String)], at: i64) -> Metric {
    let Some((_, dir)) = chips.iter().find(|(name, _)| name == "coretemp") else {
        return metric(
            "C",
            at,
            Availability::Unsupported,
            None,
            Some("no coretemp hwmon".into()),
        );
    };
    let inputs: Vec<u32> = (1..=64)
        .filter(|i| r.exists(&format!("{dir}/temp{i}_input")))
        .collect();
    if let Some(i) = inputs.iter().find(|i| {
        r.trimmed(&format!("{dir}/temp{i}_label"))
            .is_some_and(|label| label.starts_with("Package"))
    }) {
        return celsius(r, &format!("{dir}/temp{i}_input"), at);
    }
    inputs
        .iter()
        .map(|i| celsius(r, &format!("{dir}/temp{i}_input"), at))
        .filter(|m| m.value.is_some())
        .max_by(|a, b| {
            a.value
                .partial_cmp(&b.value)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or_else(|| {
            metric(
                "C",
                at,
                Availability::Error,
                None,
                Some("coretemp has no readable input".into()),
            )
        })
}

fn gpu_temperature(r: &Reader, chips: &[(String, String)], at: i64) -> Metric {
    match chips.iter().find(|(name, _)| name == "amdgpu") {
        Some((_, dir)) if r.exists(&format!("{dir}/temp1_input")) => {
            celsius(r, &format!("{dir}/temp1_input"), at)
        }
        Some(_) => metric(
            "C",
            at,
            Availability::Unsupported,
            None,
            Some("amdgpu has no temp1_input".into()),
        ),
        None => metric(
            "C",
            at,
            Availability::Unsupported,
            None,
            Some("no amdgpu hwmon".into()),
        ),
    }
}

/// Directories that may hold applesmc's attributes: the ACPI device the driver binds,
/// its physical node, their hwmon children and any hwmon named applesmc.
fn applesmc_dirs(r: &Reader, chips: &[(String, String)]) -> Vec<String> {
    let mut dirs = vec![APPLESMC.to_string(), format!("{APPLESMC}/physical_node")];
    for node in [APPLESMC.to_string(), format!("{APPLESMC}/physical_node")] {
        dirs.extend(
            r.names(&format!("{node}/hwmon"))
                .into_iter()
                .map(|chip| format!("{node}/hwmon/{chip}")),
        );
    }
    dirs.extend(
        chips
            .iter()
            .filter(|(name, _)| name == "applesmc")
            .map(|(_, dir)| dir.clone()),
    );
    dirs
}

fn chassis_fans(r: &Reader, dirs: &[String], at: i64) -> Vec<NamedMetric> {
    let mut fans = BTreeMap::new();
    for dir in dirs {
        for index in 1..=MAX_FANS {
            let rel = format!("{dir}/fan{index}_input");
            if fans.contains_key(&index) || !r.exists(&rel) {
                continue;
            }
            let metric = match r.text(&rel) {
                Ok(text) => match text.trim().parse::<f64>() {
                    Ok(rpm) => metric("rpm", at, Availability::Available, Some(rpm), None),
                    Err(_) => metric(
                        "rpm",
                        at,
                        Availability::Error,
                        None,
                        Some("malformed".into()),
                    ),
                },
                Err(availability) => {
                    metric("rpm", at, availability, None, Some("unreadable".into()))
                }
            };
            fans.insert(
                index,
                NamedMetric {
                    name: format!("applesmc fan{index}"),
                    metric,
                },
            );
        }
    }
    fans.into_values().collect()
}

fn throttling(r: &Reader) -> Throttling {
    let mut cores = BTreeMap::new();
    let mut packages = BTreeMap::new();
    for cpu in r.names("sys/devices/system/cpu") {
        if !cpu
            .strip_prefix("cpu")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let dir = format!("sys/devices/system/cpu/{cpu}");
        let Some(core) = r.int(&format!("{dir}/thermal_throttle/core_throttle_count")) else {
            continue;
        };
        let package = r
            .int(&format!("{dir}/topology/physical_package_id"))
            .unwrap_or(0);
        let core_id = r
            .int(&format!("{dir}/topology/core_id"))
            .unwrap_or(cores.len() as i64);
        // Hyperthread siblings report their core's count; packages repeat per CPU.
        cores.insert((package, core_id), core);
        if let Some(count) = r.int(&format!("{dir}/thermal_throttle/package_throttle_count")) {
            packages.insert(package, count);
        }
    }
    if cores.is_empty() {
        return Throttling {
            availability: Availability::Unsupported,
            core_events: None,
            package_events: None,
            detail: Some("no thermal_throttle counters".into()),
        };
    }
    Throttling {
        availability: Availability::Available,
        core_events: Some(cores.values().sum()),
        package_events: (!packages.is_empty()).then(|| packages.values().sum()),
        detail: None,
    }
}

fn memory_pressure(r: &Reader) -> PressureResource {
    let unreadable = |availability, detail: &str| PressureResource {
        availability,
        some: None,
        full: None,
        detail: Some(detail.into()),
    };
    if !r.exists("proc/pressure/memory") {
        return unreadable(Availability::Unsupported, "no /proc/pressure/memory");
    }
    match r.text("proc/pressure/memory") {
        Ok(text) => match crate::host::parse_pressure(&text) {
            Some((some, full)) => PressureResource {
                availability: Availability::Available,
                some,
                full,
                detail: None,
            },
            None => unreadable(Availability::Error, "malformed"),
        },
        Err(availability) => unreadable(availability, "unreadable"),
    }
}

/// `Apple … Keyboard` input devices with a keyboard handler, not the Touch Bar.
fn keyboard(r: &Reader) -> (bool, Option<String>) {
    let Ok(text) = r.text("proc/bus/input/devices") else {
        return (false, Some("/proc/bus/input/devices unreadable".into()));
    };
    for block in text.split("\n\n") {
        let name = block
            .lines()
            .find_map(|line| line.strip_prefix("N: Name="))
            .map(|name| name.trim_matches('"').to_string())
            .unwrap_or_default();
        let lower = name.to_ascii_lowercase();
        let kbd = block
            .lines()
            .find_map(|line| line.strip_prefix("H: Handlers="))
            .is_some_and(|handlers| handlers.split_whitespace().any(|h| h == "kbd"));
        if kbd
            && lower.contains("apple")
            && lower.contains("keyboard")
            && !lower.contains("touch bar")
        {
            return (true, Some(name));
        }
    }
    (false, Some("no Apple keyboard input device".into()))
}

fn t2(r: &Reader, fans: &[NamedMetric], cpu: &Metric) -> T2Drivers {
    if !r.exists("sys/module") {
        return T2Drivers {
            availability: Availability::Unsupported,
            components: vec![],
            detail: Some("no /sys/module".into()),
        };
    }
    let mut components: Vec<T2Component> = T2_MODULES
        .iter()
        .map(|module| {
            let dir = format!("sys/module/{module}");
            // Loadable modules report initstate; a built-in one has only its directory.
            let state = r.trimmed(&format!("{dir}/initstate"));
            let present = r.exists(&dir) && state.as_deref().is_none_or(|s| s == "live");
            T2Component {
                name: (*module).into(),
                present,
                detail: (!present).then(|| match state {
                    Some(state) => format!("module {state}"),
                    None => "module not loaded".into(),
                }),
            }
        })
        .collect();
    let readable = fans.iter().filter(|f| f.metric.value.is_some()).count();
    components.push(T2Component {
        name: "fans".into(),
        present: readable > 0,
        detail: Some(format!("{readable} applesmc fan inputs readable")),
    });
    let (present, detail) = keyboard(r);
    components.push(T2Component {
        name: "keyboard".into(),
        present,
        detail,
    });
    components.push(T2Component {
        name: "sensors".into(),
        present: cpu.value.is_some(),
        detail: Some(if cpu.value.is_some() {
            "coretemp readable".into()
        } else {
            cpu.detail
                .clone()
                .unwrap_or_else(|| "coretemp unreadable".into())
        }),
    });
    T2Drivers {
        availability: Availability::Available,
        components,
        detail: None,
    }
}

fn oom_kills(r: &Reader) -> OomKills {
    match r.text("proc/vmstat") {
        Ok(text) => match text
            .lines()
            .find_map(|line| line.strip_prefix("oom_kill "))
            .map(|n| n.trim().parse::<i64>())
        {
            Some(Ok(count)) => OomKills {
                availability: Availability::Available,
                count: Some(count),
                detail: None,
            },
            Some(Err(_)) => OomKills {
                availability: Availability::Error,
                count: None,
                detail: Some("malformed oom_kill".into()),
            },
            None => OomKills {
                availability: Availability::Unsupported,
                count: None,
                detail: Some("no oom_kill counter (kernel before 4.13)".into()),
            },
        },
        Err(availability) => OomKills {
            availability,
            count: None,
            detail: Some("/proc/vmstat unreadable".into()),
        },
    }
}

#[derive(Deserialize)]
struct SmartFile {
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    drives: Vec<SmartDrive>,
}

#[derive(Deserialize)]
struct SmartDrive {
    kernel: Option<String>,
    #[serde(default)]
    unsupported: Option<bool>,
    #[serde(default)]
    percentage_used: Option<f64>,
    #[serde(default)]
    unsafe_shutdowns: Option<i64>,
}

/// NVMe wear from the root SMART helper's snapshot (deploy/devices/smart-snapshot.py).
fn ssd(r: &Reader) -> Vec<SsdWear> {
    let rel = "var/lib/factory-devices/smart.json";
    let file = match r.text(rel) {
        Ok(text) => serde_json::from_str::<SmartFile>(&text).ok(),
        Err(_) => None,
    };
    let Some(file) = file else {
        return vec![];
    };
    let absent = file.tool.as_deref() == Some("absent");
    file.drives
        .into_iter()
        .filter_map(|drive| {
            let kernel = drive.kernel?;
            if absent || drive.unsupported == Some(true) {
                return Some(SsdWear {
                    kernel,
                    availability: Availability::Unsupported,
                    percentage_used: None,
                    unsafe_shutdowns: None,
                    detail: Some("SMART not passed through".into()),
                });
            }
            let missing: Vec<&str> = [
                ("percentage_used", drive.percentage_used.is_none()),
                ("unsafe_shutdowns", drive.unsafe_shutdowns.is_none()),
            ]
            .into_iter()
            .filter_map(|(name, missing)| missing.then_some(name))
            .collect();
            Some(SsdWear {
                kernel,
                availability: Availability::Available,
                percentage_used: drive.percentage_used,
                unsafe_shutdowns: drive.unsafe_shutdowns,
                detail: (!missing.is_empty())
                    .then(|| format!("not reported: {}", missing.join(", "))),
            })
        })
        .collect()
}

fn passwd_user(r: &Reader, uid: &str) -> Option<String> {
    r.text("etc/passwd").ok()?.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1)? == uid).then(|| name.to_string())
    })
}

fn kiosk(r: &Reader) -> KioskState {
    let mut out = KioskState {
        availability: Availability::Available,
        browser_running: Some(false),
        browser_user: None,
        app_host: None,
        panel: None,
        panel_status: None,
        panel_dpms: None,
        backlight: None,
        backlight_percent: None,
        screen_on: None,
        detail: None,
    };
    let pids: Vec<String> = r
        .names("proc")
        .into_iter()
        .filter(|name| name.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    if pids.is_empty() {
        out.availability = Availability::Error;
        out.browser_running = None;
        out.detail = Some("no processes visible in /proc".into());
        return out;
    }
    for pid in pids {
        // comm needs no lock on the process's memory, so it is read directly; cmdline
        // only for browsers, under the probe timeout.
        let Ok(comm) = std::fs::read_to_string(r.root.join(format!("proc/{pid}/comm"))) else {
            continue;
        };
        if !(comm.contains("chrome") || comm.contains("chromium")) {
            continue;
        }
        let Ok(cmdline) = r.text(&format!("proc/{pid}/cmdline")) else {
            continue;
        };
        // Chrome rewrites its argv into one space-joined string (spaces between
        // arguments, one trailing NUL), so split on both. No flag checked here, nor
        // the --app URL, contains a space.
        let args: Vec<&str> = cmdline.split(['\0', ' ']).collect();
        if !args.contains(&"--kiosk") || args.iter().any(|a| a.starts_with("--type=")) {
            continue;
        }
        out.browser_running = Some(true);
        out.app_host = args
            .iter()
            .find_map(|a| a.strip_prefix("--app="))
            .and_then(|url| reqwest::Url::parse(url).ok())
            .and_then(|url| url.host_str().map(str::to_string));
        out.browser_user = r
            .text(&format!("proc/{pid}/status"))
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|l| l.strip_prefix("Uid:"))
                    .and_then(|uids| uids.split_whitespace().next().map(str::to_string))
            })
            .and_then(|uid| passwd_user(r, &uid).or(Some(uid)));
        break;
    }
    let panel = r.names("sys/class/drm").into_iter().find(|name| {
        name.split_once('-').is_some_and(|(card, connector)| {
            card.starts_with("card") && connector.starts_with("eDP-")
        })
    });
    if let Some(panel) = &panel {
        let dir = format!("sys/class/drm/{panel}");
        out.panel = panel
            .split_once('-')
            .map(|(_, connector)| connector.to_string());
        out.panel_status = r.trimmed(&format!("{dir}/status"));
        out.panel_dpms = r.trimmed(&format!("{dir}/dpms"));
        let enabled = r.trimmed(&format!("{dir}/enabled"));
        let lights = r.names("sys/class/backlight");
        let backlight = lights
            .iter()
            .find(|name| *name == "gmux_backlight")
            .or_else(|| lights.iter().find(|name| !name.starts_with("appletb")))
            .cloned();
        let mut lit = None;
        if let Some(name) = &backlight {
            let dir = format!("sys/class/backlight/{name}");
            let level = r.int(&format!("{dir}/brightness"));
            let max = r.int(&format!("{dir}/max_brightness")).filter(|m| *m > 0);
            out.backlight_percent = level.zip(max).map(|(level, max)| {
                ((level as f64 / max as f64 * 1000.0).round() / 10.0).clamp(0.0, 100.0)
            });
            let blanked = r.int(&format!("{dir}/bl_power")).is_some_and(|p| p != 0);
            lit = level.map(|level| level > 0 && !blanked);
            out.backlight = Some(name.clone());
        }
        out.screen_on = Some(
            out.panel_status.as_deref() == Some("connected")
                && enabled.as_deref() != Some("disabled")
                && out.panel_dpms.as_deref() == Some("On")
                && lit != Some(false),
        );
    } else {
        out.detail = Some("no internal eDP panel".into());
    }
    out
}

/// Failed units through `systemctl`, unprivileged over D-Bus. The agent passes this
/// to `collect`; tests pass a fake.
pub fn systemctl_failed_units(timeout: Duration) -> Result<Vec<FailedUnit>, String> {
    let listed = run(
        "systemctl",
        &[
            "list-units",
            "--state=failed",
            "--plain",
            "--no-legend",
            "--no-pager",
        ],
        timeout,
    )?;
    let names = crate::host::parse_failed(&listed);
    if names.is_empty() {
        return Ok(vec![]);
    }
    let mut args = vec![
        "show",
        "--no-pager",
        "-p",
        "Id",
        "-p",
        "UnitFileState",
        "--",
    ];
    args.extend(names.iter().map(String::as_str));
    let shown = run("systemctl", &args, timeout).unwrap_or_default();
    let mut states = BTreeMap::new();
    for block in shown.split("\n\n") {
        let field = |key: &str| {
            block
                .lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        if let Some(id) = field("Id") {
            states.insert(id, field("UnitFileState"));
        }
    }
    Ok(names
        .into_iter()
        .map(|name| FailedUnit {
            unit_file_state: states.get(&name).cloned().flatten(),
            name,
        })
        .collect())
}

/// Run a command to completion within `timeout`, killing it after.
fn run(program: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    use std::io::Read;
    let mut child = std::process::Command::new(program)
        .args(args)
        .env("SYSTEMD_COLORS", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stdout
            .by_ref()
            .take(1 << 20)
            .read_to_string(&mut text)
            .map(|_| text)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out"));
            }
            Err(error) => return Err(format!("{program}: {error}")),
        }
    };
    let text = reader
        .join()
        .map_err(|_| format!("{program}: output reader failed"))?
        .map_err(|error| format!("{program}: {error}"))?;
    if !status.success() {
        return Err(format!("{program} exited with {status}"));
    }
    Ok(text)
}

/// Read the whole block below `root` (a fixture in tests). `units` lists failed units.
pub fn collect(
    root: &Path,
    at: i64,
    timeout: Duration,
    units: &dyn Fn(Duration) -> Result<Vec<FailedUnit>, String>,
) -> Platform {
    let r = Reader { root, timeout };
    let chips = hwmons(&r);
    let cpu = cpu_package(&r, &chips, at);
    let fans = chassis_fans(&r, &applesmc_dirs(&r, &chips), at);
    let t2 = t2(&r, &fans, &cpu);
    let units = match units(timeout.max(Duration::from_secs(3))) {
        Ok(failed) => FailedUnits {
            availability: Availability::Available,
            failed,
            detail: None,
        },
        Err(error) => FailedUnits {
            availability: Availability::Error,
            failed: vec![],
            detail: Some(error),
        },
    };
    let mut platform = Platform {
        observed_at_ms: at,
        kernel: r.trimmed("proc/sys/kernel/osrelease"),
        battery: battery(&r),
        charge_limit: charge_limit(&r),
        gpu_temperature: gpu_temperature(&r, &chips, at),
        cpu_package: cpu,
        chassis_fans: fans,
        throttling: throttling(&r),
        memory_pressure: memory_pressure(&r),
        t2,
        oom_kills: oom_kills(&r),
        units,
        ssd: ssd(&r),
        kiosk: kiosk(&r),
    };
    conform(&mut platform, at);
    platform
}

/// One block's chart readings, as held in memory and stored in `history.db`.
/// Counters stay cumulative until `History::points`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Raw {
    ts_ms: i64,
    boot_id: Option<String>,
    battery_health_percent: Option<f64>,
    battery_cycle_count: Option<i64>,
    charge_limit_percent: Option<f64>,
    cpu_package_c: Option<f64>,
    gpu_temp_c: Option<f64>,
    memory_some_avg10: Option<f64>,
    memory_full_avg10: Option<f64>,
    core_throttle: Option<i64>,
    package_throttle: Option<i64>,
    oom_kills: Option<i64>,
    failed_units: Option<i64>,
    browser_running: Option<bool>,
    screen_on: Option<bool>,
    ssd_percentage_used: Option<f64>,
}

/// One sample, or a bucket of them for ranges past 1 h. Event counts are the
/// increase since the previous sample of the same boot; null across a reboot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PlatformPoint {
    pub ts_ms: i64,
    pub battery_health_percent: Option<f64>,
    pub battery_cycle_count: Option<i64>,
    pub charge_limit_percent: Option<f64>,
    pub cpu_package_c: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub memory_some_avg10: Option<f64>,
    pub memory_full_avg10: Option<f64>,
    pub core_throttle_events: Option<i64>,
    pub package_throttle_events: Option<i64>,
    pub oom_kills: Option<i64>,
    /// Failed units in the sample; a bucket reports its most.
    pub failed_units: Option<i64>,
    /// A bucket is false if any sample in it was false.
    pub browser_running: Option<bool>,
    pub screen_on: Option<bool>,
    pub ssd_percentage_used: Option<f64>,
}

pub(crate) fn available<T>(availability: Availability, value: Option<T>) -> Option<T> {
    (availability == Availability::Available)
        .then_some(value)
        .flatten()
}

impl Raw {
    fn of(host: &HostSnapshot, p: &Platform) -> Self {
        let pressure = &p.memory_pressure;
        Self {
            ts_ms: host.observed_at_ms,
            boot_id: host.identity.boot_id.clone(),
            battery_health_percent: available(p.battery.availability, p.battery.health_percent),
            battery_cycle_count: available(p.battery.availability, p.battery.cycle_count),
            charge_limit_percent: available(p.charge_limit.availability, p.charge_limit.percent),
            cpu_package_c: p.cpu_package.value,
            gpu_temp_c: p.gpu_temperature.value,
            memory_some_avg10: pressure.some.as_ref().map(|a| a.avg10),
            memory_full_avg10: pressure.full.as_ref().map(|a| a.avg10),
            core_throttle: available(p.throttling.availability, p.throttling.core_events),
            package_throttle: available(p.throttling.availability, p.throttling.package_events),
            oom_kills: available(p.oom_kills.availability, p.oom_kills.count),
            failed_units: (p.units.availability == Availability::Available)
                .then_some(p.units.failed.len() as i64),
            browser_running: p.kiosk.browser_running,
            screen_on: p.kiosk.screen_on,
            ssd_percentage_used: p
                .ssd
                .iter()
                .find_map(|s| available(s.availability, s.percentage_used)),
        }
    }
}

fn increase(before: Option<&Raw>, after: &Raw, pick: fn(&Raw) -> Option<i64>) -> Option<i64> {
    let before = before.filter(|b| b.boot_id.is_some() && b.boot_id == after.boot_id)?;
    let (a, b) = (pick(before)?, pick(after)?);
    (b >= a).then_some(b - a)
}

fn bucket(points: &[PlatformPoint]) -> PlatformPoint {
    let mean = |pick: fn(&PlatformPoint) -> Option<f64>| {
        let values: Vec<f64> = points.iter().filter_map(pick).collect();
        (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
    };
    let sum = |pick: fn(&PlatformPoint) -> Option<i64>| {
        points.iter().filter_map(pick).reduce(|a, b| a + b)
    };
    let all = |pick: fn(&PlatformPoint) -> Option<bool>| {
        points.iter().filter_map(pick).reduce(|a, b| a && b)
    };
    PlatformPoint {
        ts_ms: points[0].ts_ms,
        battery_health_percent: mean(|p| p.battery_health_percent),
        battery_cycle_count: points.iter().filter_map(|p| p.battery_cycle_count).max(),
        charge_limit_percent: mean(|p| p.charge_limit_percent),
        cpu_package_c: mean(|p| p.cpu_package_c),
        gpu_temp_c: mean(|p| p.gpu_temp_c),
        memory_some_avg10: mean(|p| p.memory_some_avg10),
        memory_full_avg10: mean(|p| p.memory_full_avg10),
        core_throttle_events: sum(|p| p.core_throttle_events),
        package_throttle_events: sum(|p| p.package_throttle_events),
        oom_kills: sum(|p| p.oom_kills),
        failed_units: points.iter().filter_map(|p| p.failed_units).max(),
        browser_running: all(|p| p.browser_running),
        screen_on: all(|p| p.screen_on),
        ssd_percentage_used: mean(|p| p.ssd_percentage_used),
    }
}

/// Chart points for `raws` (oldest first) at or after `since`; `previous` is the
/// sample before the first, which a counter's first increase starts from.
fn chart<'a>(
    raws: impl IntoIterator<Item = &'a Raw>,
    mut previous: Option<&'a Raw>,
    since: i64,
) -> Vec<PlatformPoint> {
    let mut points = Vec::new();
    for raw in raws {
        if raw.ts_ms >= since {
            points.push(PlatformPoint {
                ts_ms: raw.ts_ms,
                battery_health_percent: raw.battery_health_percent,
                battery_cycle_count: raw.battery_cycle_count,
                charge_limit_percent: raw.charge_limit_percent,
                cpu_package_c: raw.cpu_package_c,
                gpu_temp_c: raw.gpu_temp_c,
                memory_some_avg10: raw.memory_some_avg10,
                memory_full_avg10: raw.memory_full_avg10,
                core_throttle_events: increase(previous, raw, |r| r.core_throttle),
                package_throttle_events: increase(previous, raw, |r| r.package_throttle),
                oom_kills: increase(previous, raw, |r| r.oom_kills),
                failed_units: raw.failed_units,
                browser_running: raw.browser_running,
                screen_on: raw.screen_on,
                ssd_percentage_used: raw.ssd_percentage_used,
            });
        }
        previous = Some(raw);
    }
    points
}

impl crate::series::Series for Raw {
    const KIND: &'static str = "platform";
    type Point = PlatformPoint;
    fn ts_ms(&self) -> i64 {
        self.ts_ms
    }
    fn hour(samples: &[Self], before: Option<&Self>, hour_ms: i64) -> PlatformPoint {
        PlatformPoint {
            ts_ms: hour_ms,
            ..bucket(&chart(samples, before, i64::MIN))
        }
    }
}

/// One device's platform readings for the last 24 h, held in memory for the charts and
/// stored in `history.db` (crate::series), which reloads them after a restart. Live and
/// backfilled samples both land here in time order; only charts read it.
#[derive(Debug, Default)]
pub struct History {
    raw: VecDeque<Raw>,
}

impl History {
    /// Returns the sample to store, unless it is a duplicate or older than 24 h.
    pub fn record(&mut self, host: &HostSnapshot) -> Option<Raw> {
        let platform = host.platform.as_ref()?;
        let raw = Raw::of(host, platform);
        self.insert(raw.clone()).then_some(raw)
    }

    /// A stored sample, reloaded after a restart.
    pub fn seed(&mut self, raw: Raw) {
        self.insert(raw);
    }

    fn insert(&mut self, raw: Raw) -> bool {
        let newest = self
            .raw
            .back()
            .map_or(raw.ts_ms, |r| r.ts_ms.max(raw.ts_ms));
        if raw.ts_ms < newest - HISTORY_MS {
            return false;
        }
        let Err(index) = self.raw.binary_search_by_key(&raw.ts_ms, |r| r.ts_ms) else {
            return false;
        };
        self.raw.insert(index, raw);
        while self
            .raw
            .front()
            .is_some_and(|r| r.ts_ms < newest - HISTORY_MS)
        {
            self.raw.pop_front();
        }
        true
    }

    pub fn since_ms(&self) -> Option<i64> {
        self.raw.front().map(|r| r.ts_ms)
    }

    pub fn points(&self, since: i64, range_ms: i64) -> Vec<PlatformPoint> {
        let points = chart(&self.raw, None, since);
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

/// What the alert engine reads for one remote device's platform alerts.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertInput {
    pub boot_id: Option<String>,
    pub dashboard: Option<DashboardRefresh>,
    pub platform: Platform,
}
