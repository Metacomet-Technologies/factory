//! Agent tests with fixture roots and a fake factory-api. No host probes, no
//! privileged actions, no network beyond loopback. These drive the Linux collector
//! (fixture `/proc` and `/sys`) as factory-console; the macOS collector's tests are in
//! `src/macos/tests.rs`.
#![cfg(not(target_os = "macos"))]
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use factory_api::devices::Availability;
use factory_api::devices_ingest::{self, DeviceSampleV1, Last, Outcome};
use factory_api::platform;
use factory_devices_agent::*;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "fdv1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// A console-like host: one NVMe disk, coretemp, a PrivateTmp bind, and no
/// published backup or reboot status.
fn console(root: &Path) {
    write(root, "proc/stat", "cpu  100 0 100 800 0 0 0 0 0 0\n");
    write(
        root,
        "proc/meminfo",
        "MemTotal: 1000000 kB\nMemAvailable: 250000 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n",
    );
    write(root, "proc/uptime", "1000.0 800.0\n");
    write(root, "proc/loadavg", "0.1 0.2 0.3 1/10 1\n");
    write(
        root,
        "proc/diskstats",
        " 259 0 nvme0n1 1 0 100 0 1 0 50 0 0 0 0 0\n",
    );
    write(
        root,
        "proc/net/dev",
        "  wlan0: 1000 0 0 0 0 0 0 0 2000 0 0 0 0 0 0 0\n",
    );
    write(root, "proc/sys/kernel/hostname", "factory-console\n");
    write(
        root,
        "proc/sys/kernel/random/boot_id",
        "0b7d6c1e-8f2a-4c3b-9d4e-5f6a7b8c9d0e\n",
    );
    write(
        root,
        "proc/self/mountinfo",
        "36 35 259:2 / / ro - ext4 /dev/nvme0n1p2 rw\n\
         40 36 259:2 /tmp/systemd-private-abc-factory-devices-agent.service-x/tmp /tmp rw - ext4 /dev/nvme0n1p2 rw\n",
    );
    write(
        root,
        "sys/fs/factory-mountstat",
        "/\t1000\t400\t100\t20\n/tmp\t1000\t400\t100\t20\n",
    );
    write(root, "sys/block/nvme0n1/size", "2048\n");
    write(
        root,
        "sys/block/nvme0n1/device/wwid",
        "eui.0025388b91b2c3d4\n",
    );
    write(root, "sys/class/hwmon/hwmon0/name", "coretemp\n");
    write(root, "sys/class/hwmon/hwmon0/temp1_input", "51000\n");
    write(root, "sys/class/hwmon/hwmon0/temp1_label", "Package id 0\n");
    write(
        root,
        "var/lib/factory-devices/smart.json",
        r#"{"observed_at_ms":1,"drives":[{"kernel":"nvme0n1","passed":true,"available_spare_percent":100,"spare_threshold_percent":2,"media_errors":0,"media_critical":false,"temperature_c":38}]}"#,
    );
}

fn no_failed_units(_: Duration) -> Result<Vec<platform::FailedUnit>, String> {
    Ok(vec![])
}

fn synced() -> Option<bool> {
    Some(true)
}

fn collector(root: &Path, session: &str) -> Collector {
    Collector::new(
        Sources {
            root: root.to_path_buf(),
            clock: synced,
            probe_timeout: Duration::from_millis(500),
            units: no_failed_units,
            mac: None,
        },
        session.into(),
    )
}

fn json_of(sample: &DeviceSampleV1) -> Value {
    serde_json::to_value(sample).unwrap()
}

fn availability(value: &Value) -> &str {
    value["availability"].as_str().unwrap()
}

fn accepted(sample: &DeviceSampleV1) -> devices_ingest::Sample {
    assert_eq!(locally_valid(sample), Ok(()));
    devices_ingest::parse(
        &serde_json::to_vec(sample).unwrap(),
        DEVICE_ID,
        sample.observed_at_ms,
    )
    .expect("server accepts")
}

fn applesmc(root: &Path) {
    let node = root.join("sys/devices/platform/applesmc.768");
    let acpi = root.join("sys/bus/acpi/devices/APP0001:00");
    fs::create_dir_all(&node).unwrap();
    fs::create_dir_all(&acpi).unwrap();
    std::os::unix::fs::symlink(&node, acpi.join("physical_node")).unwrap();
}

#[test]
fn applesmc_acpi_fans_preserve_hwmon_and_refresh_on_slow_cadence() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    console(root);
    applesmc(root);
    let node = "sys/bus/acpi/devices/APP0001:00";
    write(root, &format!("{node}/fan1_input"), "2200\n");
    write(root, &format!("{node}/fan2_input"), "2300\n");
    write(root, &format!("{node}/fan1_label"), "Left\n");
    write(root, &format!("{node}/fan1_min"), "1200\n");
    write(root, &format!("{node}/fan1_max"), "6000\n");
    write(root, "sys/class/hwmon/hwmon0/fan1_input", "1500\n");
    let mut agent = collector(root, &new_session_id().unwrap());
    let first = agent.sample(1_000_000);
    let fans = &first.cooling.fans;
    assert_eq!(first.cooling.fans_availability, Availability::Available);
    assert_eq!(fans.len(), 3);
    for (name, rpm) in [
        ("coretemp fan1", 1500.0),
        ("applesmc fan1 (Left)", 2200.0),
        ("applesmc fan2", 2300.0),
    ] {
        let metric = &fans.iter().find(|fan| fan.name == name).unwrap().metric;
        assert_eq!(metric.value, Some(rpm));
        assert_eq!(metric.unit, "rpm");
        assert_eq!(metric.availability, Availability::Available);
    }
    assert!(fans.iter().all(|fan| fan.metric.detail.is_none()));
    assert_eq!(accepted(&first).host.cooling.fans, *fans);
    write(root, &format!("{node}/fan1_input"), "2400\n");
    write(root, "sys/class/hwmon/hwmon0/fan1_input", "1600\n");
    write(root, "sys/class/hwmon/hwmon0/temp1_input", "61000\n");
    let next = agent.sample(1_015_000);
    assert_eq!(next.cooling, first.cooling);
    assert_eq!(next.cpu.temperature, first.cpu.temperature);
    accepted(&next);
    let next = agent.sample(1_300_000);
    assert_eq!(next.cooling.fans.len(), 3);
    for (name, rpm) in [("applesmc fan1 (Left)", 2400.0), ("coretemp fan1", 1600.0)] {
        let metric = &next
            .cooling
            .fans
            .iter()
            .find(|fan| fan.name == name)
            .unwrap()
            .metric;
        assert_eq!(metric.value, Some(rpm));
        assert_eq!(metric.observed_at_ms, 1_300_000);
    }
    assert_eq!(next.cpu.temperature.value, Some(61.0));
    assert_eq!(next.cpu.temperature.observed_at_ms, 1_300_000);
    accepted(&next);
}

#[test]
fn absent_applesmc_leaves_hwmon_fans_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let empty = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    assert!(empty.cooling.fans.is_empty());
    assert_eq!(empty.cooling.fans_availability, Availability::Unsupported);
    write(dir.path(), "sys/class/hwmon/hwmon0/fan1_input", "1500\n");
    let sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    assert_eq!(sample.cooling.fans.len(), 1);
    assert_eq!(sample.cooling.fans[0].name, "coretemp fan1");
    assert_eq!(sample.cooling.fans[0].metric.value, Some(1500.0));
    assert_eq!(sample.cooling.fans_availability, Availability::Available);
    accepted(&sample);

    applesmc(dir.path());
    let unbound = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    assert_eq!(unbound.cooling.fans_availability, Availability::Unsupported);
    assert_eq!(unbound.cooling.fans.len(), 2);
    assert_eq!(unbound.cooling.fans[0], sample.cooling.fans[0]);
    let missing = &unbound.cooling.fans[1];
    assert_eq!(missing.name, "applesmc fans");
    assert_eq!(missing.metric.value, None);
    assert!(
        missing
            .metric
            .detail
            .as_deref()
            .unwrap()
            .contains("binding")
    );
    assert_eq!(accepted(&unbound).host.cooling, unbound.cooling);
}

#[test]
fn applesmc_invalid_rpm_and_long_labels_stay_inside_contract() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    applesmc(dir.path());
    let node = "sys/bus/acpi/devices/APP0001:00/physical_node";
    for (index, value) in ["NaN", "-1", "30001", "bad", "1200"].iter().enumerate() {
        write(dir.path(), &format!("{node}/fan{}_input", index + 1), value);
    }
    write(dir.path(), &format!("{node}/fan5_label"), &"é".repeat(300));
    let sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    assert_eq!(sample.cooling.fans.len(), 5);
    for fan in &sample.cooling.fans[..4] {
        assert_eq!(fan.metric.availability, Availability::Error);
        assert_eq!(fan.metric.value, None);
    }
    assert_eq!(sample.cooling.fans[4].metric.value, Some(1200.0));
    assert_eq!(sample.cooling.fans[4].metric.detail, None);
    accepted(&sample);
}

fn battery(root: &Path) {
    write(root, "sys/class/power_supply/ADP/type", "Mains\n");
    write(root, "sys/class/power_supply/ADP/online", "1\n");
    write(root, "sys/class/power_supply/BAT0/type", "Battery\n");
    write(root, "sys/class/power_supply/BAT0/status", "Charging\n");
    write(root, "sys/class/power_supply/BAT0/capacity", "73\n");
}

#[test]
fn power_direct_and_fallback_watts_survive_ingest_and_refresh() {
    for direct in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        console(root);
        battery(root);
        write(root, "sys/class/power_supply/BAT0/current_now", "2000000\n");
        write(
            root,
            "sys/class/power_supply/BAT0/voltage_now",
            "12000000\n",
        );
        if direct {
            write(root, "sys/class/power_supply/BAT0/power_now", "-18500000\n");
        }
        let mut agent = collector(root, &new_session_id().unwrap());
        let sample = agent.sample(1_000_000);
        let power = sample.power.as_ref().unwrap();
        assert_eq!(power.availability, Availability::Available);
        assert_eq!(power.observed_at_ms, 1_000_000);
        assert_eq!(power.adapter_online, Some(true));
        assert_eq!(power.battery_status.as_deref(), Some("Charging"));
        assert_eq!(power.battery_percent, Some(73.0));
        assert_eq!(
            power.battery_power_w,
            Some(if direct { 18.5 } else { 24.0 })
        );
        assert_eq!(accepted(&sample).host.power, sample.power);
        write(root, "sys/class/power_supply/ADP/online", "0\n");
        write(root, "sys/class/power_supply/BAT0/status", "Discharging\n");
        write(root, "sys/class/power_supply/BAT0/capacity", "72\n");
        let next = agent.sample(1_015_000);
        let power = next.power.as_ref().unwrap();
        assert_eq!(power.observed_at_ms, 1_015_000);
        assert_eq!(power.adapter_online, Some(false));
        assert_eq!(power.battery_status.as_deref(), Some("Discharging"));
        assert_eq!(power.battery_percent, Some(72.0));
        assert_eq!(accepted(&next).host.power, next.power);
    }
}

#[test]
fn power_selects_first_sorted_battery_and_any_online_mains() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    console(root);
    // Created first, but sorted after BAT0; its readings must not win.
    write(root, "sys/class/power_supply/BAT1/type", "Battery\n");
    write(root, "sys/class/power_supply/BAT1/status", "Discharging\n");
    write(root, "sys/class/power_supply/BAT1/capacity", "5\n");
    battery(root);
    write(root, "sys/class/power_supply/ADP/online", "0\n");
    write(root, "sys/class/power_supply/AC/type", "Mains\n");
    write(root, "sys/class/power_supply/AC/online", "bad\n");
    write(root, "sys/class/power_supply/OTHER/type", "Mains\n");
    write(root, "sys/class/power_supply/OTHER/online", "1\n");
    let sample = collector(root, &new_session_id().unwrap()).sample(1_000_000);
    let power = sample.power.as_ref().unwrap();
    assert_eq!(power.adapter_online, Some(true));
    assert_eq!(power.battery_percent, Some(73.0));
    assert_eq!(power.battery_status.as_deref(), Some("Charging"));
    assert_eq!(power.battery_power_w, None);
    assert_eq!(power.availability, Availability::Available);
    accepted(&sample);
    for name in ["ADP", "AC", "OTHER"] {
        fs::remove_dir_all(root.join(format!("sys/class/power_supply/{name}"))).unwrap();
    }
    write(root, "sys/class/power_supply/BAT0/status", "Unknown\n");
    let sample = collector(root, &new_session_id().unwrap()).sample(1_000_000);
    let power = sample.power.as_ref().unwrap();
    assert_eq!(power.adapter_online, None);
    assert_eq!(power.battery_status.as_deref(), Some("Unknown"));
    accepted(&sample);
}

#[test]
fn power_without_battery_is_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    for mains in [false, true] {
        if mains {
            write(dir.path(), "sys/class/power_supply/ADP/type", "Mains\n");
            write(dir.path(), "sys/class/power_supply/ADP/online", "1\n");
        }
        let sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
        let power = sample.power.as_ref().unwrap();
        assert_eq!(power.availability, Availability::Unsupported);
        assert_eq!(power.adapter_online, None);
        assert_eq!(power.battery_status, None);
        assert_eq!(power.battery_percent, None);
        assert_eq!(power.battery_power_w, None);
        assert_eq!(accepted(&sample).host.power, sample.power);
    }
}

#[test]
fn power_missing_or_malformed_required_fields_cannot_recover() {
    for (field, value) in [
        ("status", None),
        ("status", Some("")),
        ("status", Some("garbage")),
        ("capacity", None),
        ("capacity", Some("NaN")),
        ("capacity", Some("inf")),
        ("capacity", Some("101")),
        ("capacity", Some("-1")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        console(root);
        battery(root);
        let mut agent = collector(root, &new_session_id().unwrap());
        let before = agent.sample(1_000_000);
        assert_eq!(before.power.unwrap().availability, Availability::Available);
        let path = format!("sys/class/power_supply/BAT0/{field}");
        if let Some(value) = value {
            write(root, &path, value);
        } else {
            fs::remove_file(root.join(path)).unwrap();
        }
        let sample = agent.sample(1_015_000);
        let power = sample.power.as_ref().unwrap();
        assert_eq!(power.availability, Availability::Error, "{field}={value:?}");
        assert_eq!(power.battery_status, None);
        assert_eq!(power.battery_percent, None);
        assert_eq!(power.adapter_online, None);
        assert_eq!(power.battery_power_w, None);
        assert!(power.detail.is_some());
        assert_eq!(power.observed_at_ms, 1_015_000);
        accepted(&sample);
    }
}

#[test]
fn power_bad_optional_wattage_and_adapter_do_not_hide_battery() {
    for value in ["NaN", "inf", "1e300", "garbage"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        console(root);
        battery(root);
        write(root, "sys/class/power_supply/ADP/online", "bad\n");
        write(root, "sys/class/power_supply/BAT0/power_now", value);
        write(root, "sys/class/power_supply/BAT0/current_now", value);
        write(
            root,
            "sys/class/power_supply/BAT0/voltage_now",
            "12000000\n",
        );
        let sample = collector(root, &new_session_id().unwrap()).sample(1_000_000);
        let power = sample.power.as_ref().unwrap();
        assert_eq!(power.availability, Availability::Available);
        assert_eq!(power.battery_percent, Some(73.0));
        assert_eq!(power.battery_status.as_deref(), Some("Charging"));
        assert_eq!(power.battery_power_w, None, "{value}");
        assert_eq!(power.adapter_online, None);
        accepted(&sample);
    }
}

#[test]
fn power_conform_limits_fields_and_blanks_unavailable_readings() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let mut sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    for (percent, watts, expected_percent, expected_watts) in [
        (0.0, 0.0, Some(0.0), Some(0.0)),
        (100.0, 1000.0, Some(100.0), Some(1000.0)),
        (-1.0, -1.0, None, None),
        (100.1, 1000.1, None, None),
        (f64::NAN, f64::NAN, None, None),
        (f64::INFINITY, f64::NEG_INFINITY, None, None),
    ] {
        sample.power = Some(factory_api::devices::Power {
            availability: Availability::Available,
            observed_at_ms: sample.observed_at_ms + 1,
            adapter_online: Some(true),
            battery_status: Some(format!("a{}", "é".repeat(40))),
            battery_percent: Some(percent),
            battery_power_w: Some(watts),
            detail: Some(format!("a{}", "é".repeat(140))),
        });
        conform(&mut sample);
        let power = sample.power.as_ref().unwrap();
        assert_eq!(power.battery_percent, expected_percent);
        assert_eq!(power.battery_power_w, expected_watts);
        assert_eq!(power.adapter_online, Some(true));
        assert_eq!(power.observed_at_ms, sample.observed_at_ms);
        assert_eq!(
            power.battery_status.as_deref(),
            Some(format!("a{}", "é".repeat(31)).as_str())
        );
        assert_eq!(
            power.detail.as_deref(),
            Some(format!("a{}", "é".repeat(127)).as_str())
        );
        assert_eq!(accepted(&sample).host.power, sample.power);
    }
    for availability in [
        Availability::Unsupported,
        Availability::PermissionDenied,
        Availability::Stale,
        Availability::Error,
    ] {
        sample.power = Some(factory_api::devices::Power {
            availability,
            observed_at_ms: sample.observed_at_ms,
            adapter_online: Some(true),
            battery_status: Some("Charging".into()),
            battery_percent: Some(73.0),
            battery_power_w: Some(24.0),
            detail: Some("unavailable source".into()),
        });
        conform(&mut sample);
        let power = sample.power.as_ref().unwrap();
        assert_eq!(power.availability, availability);
        assert_eq!(power.adapter_online, None);
        assert_eq!(power.battery_status, None);
        assert_eq!(power.battery_percent, None);
        assert_eq!(power.battery_power_w, None);
        assert_eq!(power.detail.as_deref(), Some("unavailable source"));
        assert_eq!(accepted(&sample).host.power, sample.power);
    }
}

#[test]
fn applesmc_and_power_reads_timeout_without_rejecting_sample() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    console(root);
    applesmc(root);
    battery(root);
    fs::remove_file(root.join("sys/class/power_supply/BAT0/status")).unwrap();
    for rel in [
        "sys/bus/acpi/devices/APP0001:00/physical_node/fan1_input",
        "sys/class/power_supply/BAT0/status",
    ] {
        let path = std::ffi::CString::new(root.join(rel).to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }
    let sample = sample_within(root, Duration::from_secs(5));
    assert_eq!(sample.cooling.fans.len(), 1);
    assert_eq!(sample.cooling.fans[0].name, "applesmc fans");
    assert_eq!(sample.cooling.fans[0].metric.value, None);
    assert!(
        sample.cooling.fans[0]
            .metric
            .detail
            .as_deref()
            .unwrap()
            .contains("no applesmc driver binding or readable fan inputs")
    );
    assert_eq!(sample.cooling.fans_availability, Availability::Unsupported);
    assert_eq!(
        sample.power.as_ref().unwrap().availability,
        Availability::Error
    );
    assert_eq!(
        sample.power.as_ref().unwrap().detail.as_deref(),
        Some("timed out")
    );
    accepted(&sample);
}

#[test]
fn identity_rates_and_unpublished_status() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let session = new_session_id().unwrap();
    assert_eq!(session.len(), 36);
    assert_eq!(&session[14..15], "4", "UUID v4");
    let mut agent = collector(dir.path(), &session);
    let first = agent.sample(1_000_000);
    write(dir.path(), "proc/stat", "cpu  150 0 150 900 0 0 0 0 0 0\n");
    let second = agent.sample(1_015_000);
    let (a, b) = (json_of(&first), json_of(&second));
    assert_eq!(a["device_id"], "factory-console");
    assert_eq!(a["agent"]["name"], "factory-devices-agent");
    assert_eq!((a["seq"].as_i64(), b["seq"].as_i64()), (Some(1), Some(2)));
    assert_eq!(a["session_id"], b["session_id"]);
    assert_eq!(availability(&a["cpu"]["utilization"]), "stale");
    assert_eq!(
        a["cpu"]["utilization"]["detail"],
        "waiting for a second sample"
    );
    // 100 of 200 jiffies were busy.
    assert_eq!(b["cpu"]["utilization"]["value"], 50.0);
    assert_eq!(b["cpu"]["temperature"]["value"], 51.0);
    assert_eq!(b["identity"]["hostname"], "factory-console");
    // Not published on this node: unsupported, not an error.
    assert_eq!(availability(&b["maintenance"]["backup"]), "unsupported");
    assert_eq!(availability(&b["maintenance"]["reboot"]), "unsupported");
    assert_eq!(b["maintenance"]["clock"]["synchronized"], true);
    assert_eq!(b["drives"][0]["smart"]["passed"], true);
    // The unit's own PrivateTmp bind is not a host filesystem.
    let mounts: Vec<_> = b["filesystems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|fs| fs["mountpoint"].as_str().unwrap())
        .collect();
    assert_eq!(mounts, ["/"]);
    for (sample, at) in [(&first, 1_000_000), (&second, 1_015_000)] {
        assert_eq!(locally_valid(sample), Ok(()));
        // The server's own parser accepts it.
        let body = serde_json::to_vec(sample).unwrap();
        devices_ingest::parse(&body, DEVICE_ID, at).expect("server accepts");
    }
}

#[test]
fn published_status_is_read_and_missing_root_is_still_valid() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    write(
        dir.path(),
        REBOOT_STATUS,
        r#"{"reboot_required":true,"pending_since_ms":5,"days_pending":1,"consecutive_skips":0,"alert_due":false,"last_check_ms":5,"last_decision":"pending"}"#,
    );
    write(dir.path(), BACKUP_STATUS, "not json");
    let sample = json_of(&collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000));
    assert_eq!(availability(&sample["maintenance"]["reboot"]), "available");
    assert_eq!(sample["maintenance"]["reboot"]["reboot_required"], true);
    assert_eq!(availability(&sample["maintenance"]["backup"]), "error");

    // Nothing at all under the root: every source fails on its own metric.
    let empty = tempfile::tempdir().unwrap();
    let sample = collector(empty.path(), &new_session_id().unwrap()).sample(1_000_000);
    assert_eq!(locally_valid(&sample), Ok(()));
    let value = json_of(&sample);
    assert_eq!(availability(&value["cpu"]["load1"]), "error");
    assert_eq!(availability(&value["memory"]["total"]), "error");
    assert!(value["identity"]["hostname"].is_null());
    assert_eq!(value["filesystems"], json!([]));
}

#[test]
fn permission_denied_stays_on_its_own_source() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    write(dir.path(), REBOOT_STATUS, "{}");
    for rel in [
        "proc/meminfo",
        REBOOT_STATUS,
        "var/lib/factory-devices/smart.json",
    ] {
        fs::set_permissions(dir.path().join(rel), fs::Permissions::from_mode(0o000)).unwrap();
    }
    if fs::read(dir.path().join("proc/meminfo")).is_ok() {
        eprintln!("skipped: running with CAP_DAC_OVERRIDE");
        return;
    }
    let sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    assert_eq!(locally_valid(&sample), Ok(()));
    let value = json_of(&sample);
    assert_eq!(availability(&value["memory"]["total"]), "permission_denied");
    assert_eq!(
        availability(&value["maintenance"]["reboot"]),
        "permission_denied"
    );
    assert_eq!(value["collector"]["smart"], "permission_denied");
    assert_eq!(
        availability(&value["drives"][0]["smart"]),
        "permission_denied"
    );
    // Unrelated readings stay good.
    assert_eq!(value["cpu"]["load1"]["value"], 0.1);
    assert_eq!(value["cpu"]["temperature"]["value"], 51.0);
}

#[test]
fn hostile_sensor_values_fail_only_that_metric() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    // Out of range, non-finite, and two chips with the same sensor name.
    write(dir.path(), "sys/class/hwmon/hwmon0/temp2_input", "999999\n");
    write(dir.path(), "sys/class/hwmon/hwmon0/temp2_label", "Core 0\n");
    write(dir.path(), "sys/class/hwmon/hwmon1/name", "applesmc\n");
    write(dir.path(), "sys/class/hwmon/hwmon1/fan1_input", "inf\n");
    write(dir.path(), "sys/class/hwmon/hwmon1/fan2_input", "1800\n");
    write(dir.path(), "sys/class/hwmon/hwmon2/name", "jc42\n");
    write(dir.path(), "sys/class/hwmon/hwmon2/temp1_input", "30000\n");
    write(dir.path(), "sys/class/hwmon/hwmon3/name", "jc42\n");
    write(dir.path(), "sys/class/hwmon/hwmon3/temp1_input", "31000\n");
    write(
        dir.path(),
        "var/lib/factory-devices/smart.json",
        r#"{"drives":[{"kernel":"nvme0n1","passed":true,"temperature_c":200,"available_spare_percent":100,"spare_threshold_percent":250,"media_errors":0.5}]}"#,
    );
    let sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    assert_eq!(locally_valid(&sample), Ok(()));
    let value = json_of(&sample);
    let temps = value["cooling"]["temperatures"].as_array().unwrap();
    let by_name = |name: &str| temps.iter().find(|t| t["name"] == name).unwrap()["metric"].clone();
    assert_eq!(availability(&by_name("coretemp Core 0")), "error");
    assert!(by_name("coretemp Core 0")["value"].is_null());
    assert_eq!(by_name("coretemp Package id 0")["value"], 51.0);
    assert_eq!(by_name("jc42 jc42 temp1")["value"], 30.0);
    assert_eq!(by_name("jc42 jc42 temp1 #2")["value"], 31.0);
    let fans = value["cooling"]["fans"].as_array().unwrap();
    assert_eq!(availability(&fans[0]["metric"]), "error");
    assert_eq!(fans[1]["metric"]["value"], 1800.0);
    let drive = &value["drives"][0];
    assert_eq!(availability(&drive["temperature"]), "error");
    assert_eq!(availability(&drive["media_errors"]), "error");
    assert!(drive["spare_threshold_percent"].is_null());
    assert_eq!(drive["available_spare"]["value"], 100.0);
}

#[test]
fn clock_failure_is_an_error_not_unsynchronized() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    fn broken() -> Option<bool> {
        None
    }
    fn unsynced() -> Option<bool> {
        Some(false)
    }
    for (clock, expected, synchronized) in [
        (broken as fn() -> Option<bool>, "error", Value::Null),
        (unsynced, "available", json!(false)),
    ] {
        let mut agent = Collector::new(
            Sources {
                root: dir.path().into(),
                clock,
                probe_timeout: Duration::from_millis(500),
                units: no_failed_units,
                mac: None,
            },
            "s".into(),
        );
        let value = json_of(&agent.sample(1_000_000));
        assert_eq!(availability(&value["maintenance"]["clock"]), expected);
        assert_eq!(value["maintenance"]["clock"]["synchronized"], synchronized);
    }
}

#[test]
fn overmounted_and_long_values_are_conformed() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let long = "x".repeat(300);
    write(
        dir.path(),
        "proc/self/mountinfo",
        &format!(
            "36 35 259:2 / / ro - ext4 /dev/nvme0n1p2 rw\n\
             37 36 259:3 / /home rw - ext4 /dev/nvme0n1p3 rw\n\
             38 37 0:25 /systemd/inaccessible/dir /home ro - tmpfs tmpfs rw\n\
             39 36 259:4 / /srv/{long} rw - ext4 /dev/nvme0n1p4 rw\n"
        ),
    );
    let sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    assert_eq!(locally_valid(&sample), Ok(()));
    let value = json_of(&sample);
    let mounts: Vec<_> = value["filesystems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|fs| fs["mountpoint"].as_str().unwrap().len())
        .collect();
    // "/" stays, ProtectHome's covered /home is dropped, the long one is clipped.
    assert_eq!(mounts, [1, 256]);
}

#[test]
fn restart_is_a_new_session_and_retries_dedupe_on_the_server() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let mut queue = Queue::open(&dir.path().join("queue.db"), 1 << 30).unwrap();
    let mut first = collector(dir.path(), &new_session_id().unwrap());
    let id = queue.push(&first.sample(1_000_000)).unwrap();
    let queued = queue.unsynced(id).unwrap().unwrap();
    let body1 = serde_json::to_vec(&queued.body_at(1_000_100).unwrap()).unwrap();
    let body2 = serde_json::to_vec(&queued.body_at(1_000_900).unwrap()).unwrap();
    let (a, b): (Value, Value) = (
        serde_json::from_slice(&body1).unwrap(),
        serde_json::from_slice(&body2).unwrap(),
    );
    // A retry is the same sample: only sent_at_ms changes.
    assert_eq!(queued.seq, 1);
    for key in ["session_id", "seq", "observed_at_ms"] {
        assert_eq!(a[key], b[key]);
    }
    assert_ne!(a["sent_at_ms"], b["sent_at_ms"]);
    let stored = devices_ingest::parse(&body1, DEVICE_ID, 1_000_100).unwrap();
    assert_eq!(
        devices_ingest::decide(None, &stored, 1_000_100),
        Outcome::Stored { fresh: true }
    );
    let last = Last {
        observed_at_ms: stored.observed_at_ms,
        session_id: Some(stored.session_id.clone()),
        seq: Some(stored.seq),
    };
    let retry = devices_ingest::parse(&body2, DEVICE_ID, 1_000_900).unwrap();
    assert_eq!(
        devices_ingest::decide(Some(&last), &retry, 1_000_900),
        Outcome::Ignored("duplicate")
    );
    // Restart: new session, seq from 1, accepted because it is newer.
    let mut second = collector(dir.path(), &new_session_id().unwrap());
    let restarted = second.sample(1_020_000);
    assert_eq!(restarted.seq, 1);
    assert_ne!(restarted.session_id, stored.session_id);
    let body = serde_json::to_vec(&restarted).unwrap();
    let parsed = devices_ingest::parse(&body, DEVICE_ID, 1_020_000).unwrap();
    assert_eq!(
        devices_ingest::decide(Some(&last), &parsed, 1_020_000),
        Outcome::Stored { fresh: true }
    );
}

#[test]
fn every_contract_response_is_classified() {
    let err = |code: &str| {
        format!(r#"{{"error":{{"code":"{code}","message":"m","field":"cpu.utilization"}}}}"#)
    };
    let stored = br#"{"result":"stored","reason":null}"#;
    assert_eq!(
        classify(200, None, stored),
        Verdict::Accepted {
            result: "stored".into(),
            reason: None
        }
    );
    for reason in ["duplicate", "out_of_order", "expired"] {
        let body = format!(r#"{{"result":"ignored","reason":"{reason}"}}"#);
        assert_eq!(
            classify(200, None, body.as_bytes()),
            Verdict::Accepted {
                result: "ignored".into(),
                reason: Some(reason.into())
            }
        );
    }
    for (status, code) in [
        (400, "invalid_json"),
        (400, "unsupported_schema_version"),
        (400, "missing_field"),
        (400, "invalid_field"),
        (400, "invalid_metric"),
        (400, "too_many_items"),
        (400, "server_owned_field"),
        (400, "clock_skew"),
        (400, "device_mismatch"),
        (403, "cross_site"),
        (405, "method_not_allowed"),
        (413, "body_too_large"),
        (415, "unsupported_media_type"),
    ] {
        let verdict = classify(status, None, err(code).as_bytes());
        if code == "cross_site" {
            // 403 cannot be told apart from forbidden_device before reading;
            // both wait for an operator, which is safe for a client that never sets it.
            assert!(
                matches!(verdict, Verdict::Hold { status: 403, .. }),
                "{code}"
            );
            continue;
        }
        assert_eq!(
            verdict,
            Verdict::Rejected {
                status,
                code: code.into(),
                field: Some("cpu.utilization".into())
            },
            "{code}"
        );
    }
    for (status, code) in [
        (401, "unauthorized"),
        (403, "forbidden_device"),
        (404, "not_found"),
    ] {
        assert_eq!(
            classify(status, None, err(code).as_bytes()),
            Verdict::Hold {
                status,
                code: code.into()
            }
        );
    }
    assert_eq!(
        classify(429, Some("7"), err("rate_limited").as_bytes()),
        Verdict::Retry {
            why: "HTTP 429".into(),
            after: Some(Duration::from_secs(7))
        }
    );
    for status in [500, 502, 503, 504] {
        assert!(
            matches!(
                classify(status, None, b""),
                Verdict::Retry { after: None, .. }
            ),
            "{status}"
        );
    }
}

#[test]
fn batch_responses_are_classified() {
    let body = json!({"device_id": DEVICE_ID, "received_at_ms": 1, "results": [
        {"index": 0, "result": "stored", "reason": null, "error": null},
        {"index": 1, "result": "ignored", "reason": "duplicate", "error": null},
        {"index": 2, "result": "rejected", "reason": null, "error": {"code": "invalid_metric", "message": "m", "field": "cpu.utilization"}},
    ]})
    .to_string();
    assert_eq!(
        classify_batch(200, None, body.as_bytes()),
        BatchVerdict::Answered(vec![
            (0, "stored".into(), None),
            (1, "ignored".into(), Some("duplicate".into())),
            (2, "rejected".into(), Some("invalid_metric".into())),
        ])
    );
    // A factory-api without the batch endpoint: 405 today, 404 if routes change.
    for status in [404, 405] {
        assert_eq!(
            classify_batch(status, None, error("method_not_allowed").as_bytes()),
            BatchVerdict::Unavailable { status }
        );
    }
    assert!(matches!(
        classify_batch(413, None, error("body_too_large").as_bytes()),
        BatchVerdict::Rejected { status: 413, .. }
    ));
    assert!(matches!(
        classify_batch(401, None, error("unauthorized").as_bytes()),
        BatchVerdict::Hold { status: 401, .. }
    ));
    assert!(matches!(
        classify_batch(429, Some("2"), b""),
        BatchVerdict::Retry { after: Some(d), .. } if d == Duration::from_secs(2)
    ));
}

#[test]
fn backoff_is_full_jitter_bounded_and_honors_retry_after() {
    let timing = Timing::default();
    let mut backoff = Backoff::new(42);
    let mut ceilings = vec![];
    for attempt in 0..12 {
        let delay = backoff.next(&timing, None);
        let ceiling = Duration::from_secs(1u64 << attempt.min(6)).min(timing.backoff_max);
        assert!(
            delay >= timing.backoff_min && delay <= ceiling,
            "{attempt}: {delay:?}"
        );
        ceilings.push(ceiling);
    }
    assert_eq!(*ceilings.last().unwrap(), Duration::from_secs(60));
    // Jitter: not all the capped delays are equal.
    let capped: Vec<_> = (0..8).map(|_| backoff.next(&timing, None)).collect();
    assert!(capped.windows(2).any(|w| w[0] != w[1]));
    backoff.reset();
    assert!(backoff.next(&timing, None) <= Duration::from_secs(1));
    assert!(backoff.next(&timing, Some(Duration::from_secs(30))) >= Duration::from_secs(30));
    assert_eq!(
        backoff.next(&timing, Some(Duration::from_secs(900))),
        Duration::from_secs(60)
    );
}

#[test]
fn token_is_validated_and_never_formatted() {
    let token = Token::parse(&format!("{TOKEN}\n")).unwrap();
    assert_eq!(format!("{token:?}"), "Token(redacted)");
    assert!(Token::parse("fdv1_short").is_none());
    assert!(Token::parse(&TOKEN.replace("fdv1_", "fdv2_")).is_none());
    assert!(Token::parse(&format!("{}+", &TOKEN[..47])).is_none());
}

#[test]
fn api_url_must_be_https_except_loopback() {
    let token = || Token::parse(TOKEN).unwrap();
    let ok = Uploader::new(
        "https://factory-gpu.bearded-pompano.ts.net",
        token(),
        Timing::default(),
    )
    .unwrap();
    assert_eq!(
        ok.url.as_str(),
        "https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console/samples"
    );
    assert!(Uploader::new("http://127.0.0.1:9", token(), Timing::default()).is_ok());
    assert!(
        Uploader::new(
            "http://factory-gpu.bearded-pompano.ts.net",
            token(),
            Timing::default()
        )
        .is_err()
    );
    assert!(Uploader::new("https://u:p@example.test", token(), Timing::default()).is_err());
}

/// One scripted reply: status, Retry-After, body, delay in ms.
type Reply = (u16, Option<&'static str>, String, u64);

/// Fake factory-api: live replies from a script, then 200 stored; batch replies from
/// its own script, then every sample stored. Records every request in arrival order.
#[derive(Clone, Default)]
struct Fake {
    script: Arc<Mutex<Vec<Reply>>>,
    batch_script: Arc<Mutex<Vec<Reply>>>,
    /// A batch holding this `(session_id, seq)` is refused with 400.
    poison: Arc<Mutex<Option<(String, i64)>>>,
    seen: Arc<Mutex<Vec<(Value, bool)>>>,
    /// Each request: `None` for live, `Some(batch)` for the batch endpoint.
    requests: Arc<Mutex<Vec<Option<Vec<Value>>>>>,
}

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
        && headers.get("content-type").and_then(|v| v.to_str().ok()) == Some("application/json")
}

async fn reply(next: Option<Reply>, default: String) -> Response {
    let (status, retry_after, body, delay) = next.unwrap_or((200, None, default, 0));
    tokio::time::sleep(Duration::from_millis(delay)).await;
    let mut response = (StatusCode::from_u16(status).unwrap(), body).into_response();
    if let Some(after) = retry_after {
        response
            .headers_mut()
            .insert("retry-after", after.parse().unwrap());
    }
    response
}

fn next(script: &Mutex<Vec<Reply>>) -> Option<Reply> {
    let mut script = script.lock().unwrap();
    (!script.is_empty()).then(|| script.remove(0))
}

async fn ingest(State(fake): State<Fake>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let sample: Value = serde_json::from_slice(&body).unwrap_or_default();
    fake.seen
        .lock()
        .unwrap()
        .push((sample.clone(), authorized(&headers)));
    fake.requests.lock().unwrap().push(None);
    let default = json!({"result":"stored","seq":sample["seq"],"reason":null}).to_string();
    reply(next(&fake.script), default).await
}

async fn ingest_batch(
    State(fake): State<Fake>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    assert!(authorized(&headers));
    let body: Value = serde_json::from_slice(&body).unwrap();
    let samples = body["samples"].as_array().unwrap().clone();
    let results: Vec<Value> = (0..samples.len())
        .map(|index| json!({"index": index, "result": "stored", "reason": null, "error": null}))
        .collect();
    let poisoned = fake
        .poison
        .lock()
        .unwrap()
        .clone()
        .is_some_and(|(session, seq)| {
            samples
                .iter()
                .any(|s| s["session_id"] == session.as_str() && s["seq"] == seq)
        });
    fake.requests.lock().unwrap().push(Some(samples));
    if poisoned {
        return reply(Some((400, None, error("invalid_metric"), 0)), String::new()).await;
    }
    let default = json!({"device_id": DEVICE_ID, "received_at_ms": now_ms(), "results": results});
    reply(next(&fake.batch_script), default.to_string()).await
}

async fn serve(fake: Fake) -> String {
    let app = Router::new()
        .route("/v1/devices/factory-console/samples", post(ingest))
        .route(
            "/v1/devices/factory-console/samples/batch",
            post(ingest_batch),
        )
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

fn quick() -> Timing {
    Timing {
        fast: Duration::from_millis(40),
        attempt_timeout: Duration::from_millis(200),
        backoff_min: Duration::from_millis(5),
        backoff_max: Duration::from_millis(20),
        auth_retry: Duration::from_millis(150),
        auth_log: Duration::from_secs(3600),
        backfill_pause: Duration::from_millis(5),
        maintenance: Duration::from_secs(3600),
        offline: Duration::from_secs(45),
    }
}

struct Running {
    fake: Fake,
    shutdown: CancellationToken,
    handle: tokio::task::JoinHandle<Summary>,
    dir: tempfile::TempDir,
}

async fn start(script: Vec<Reply>, timing: Timing) -> Running {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    start_in(dir, Fake::default(), script, timing).await
}

/// Run the agent on `dir`'s fixture root and its `queue.db`, which a previous run may have left.
async fn start_in(
    dir: tempfile::TempDir,
    fake: Fake,
    script: Vec<Reply>,
    timing: Timing,
) -> Running {
    *fake.script.lock().unwrap() = script;
    let api = serve(fake.clone()).await;
    let uploader = Uploader::new(&api, Token::parse(TOKEN).unwrap(), timing).unwrap();
    let queue = Queue::open(&dir.path().join("queue.db"), queue::DEFAULT_MAX_BYTES).unwrap();
    let shutdown = CancellationToken::new();
    let handle = tokio::spawn(run(
        collector(dir.path(), &new_session_id().unwrap()),
        uploader,
        queue,
        vec![],
        shutdown.clone(),
    ));
    Running {
        fake,
        shutdown,
        handle,
        dir,
    }
}

impl Running {
    fn seen(&self) -> Vec<(i64, i64, i64)> {
        self.fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|(s, authorized)| {
                assert!(
                    authorized,
                    "bearer token and JSON content type on every request"
                );
                (
                    s["seq"].as_i64().unwrap(),
                    s["observed_at_ms"].as_i64().unwrap(),
                    s["sent_at_ms"].as_i64().unwrap(),
                )
            })
            .collect()
    }

    async fn until(&self, done: impl Fn(&[(i64, i64, i64)]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(&self.seen()) {
            assert!(
                Instant::now() < deadline,
                "timed out; saw {:?}",
                self.seen()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Every sample sent, by request: `(batch, session_id, seq)` in arrival order.
    fn sent(&self) -> Vec<(bool, String, i64)> {
        let seen = self.fake.seen.lock().unwrap();
        let mut live = seen.iter();
        let mut out = Vec::new();
        for request in self.fake.requests.lock().unwrap().iter() {
            let samples: Vec<(bool, &Value)> = match request {
                None => vec![(false, &live.next().unwrap().0)],
                Some(batch) => batch.iter().map(|s| (true, s)).collect(),
            };
            for (batch, s) in samples {
                out.push((
                    batch,
                    s["session_id"].as_str().unwrap().to_string(),
                    s["seq"].as_i64().unwrap(),
                ));
            }
        }
        out
    }

    async fn stop(self) -> (Summary, Vec<(i64, i64, i64)>) {
        let (summary, seen, _) = self.halt().await;
        (summary, seen)
    }

    /// Stop and keep the fixture directory and its queue for another run.
    async fn halt(self) -> (Summary, Vec<(i64, i64, i64)>, tempfile::TempDir) {
        let started = Instant::now();
        self.shutdown.cancel();
        let seen_before = self.seen();
        let summary = self.handle.await.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "shutdown is prompt"
        );
        (summary, seen_before, self.dir)
    }
}

fn error(code: &str) -> String {
    json!({"error":{"code":code,"message":"m","field":"cpu.utilization"}}).to_string()
}

/// Slow sampling, so a retry within the backoff still finds the same newest sample.
fn slow() -> Timing {
    Timing {
        fast: Duration::from_millis(1_000),
        ..quick()
    }
}

#[tokio::test]
async fn retryable_failures_resend_the_same_sample() {
    let script = vec![
        (503, None, error("overloaded"), 0),
        (500, None, error("internal"), 0),
        (429, Some("0"), error("rate_limited"), 0),
        (504, None, error("request_timeout"), 0),
    ];
    let agent = start(script, slow()).await;
    agent.until(|seen| seen.iter().any(|s| s.0 == 2)).await;
    let (summary, seen) = agent.stop().await;
    let first: Vec<_> = seen.iter().take_while(|s| s.0 == 1).collect();
    assert_eq!(first.len(), 5, "four retries then success: {seen:?}");
    assert!(
        first.iter().all(|s| s.1 == first[0].1),
        "same observed_at_ms"
    );
    assert!(
        first.windows(2).all(|w| w[0].2 <= w[1].2),
        "sent_at_ms moves forward"
    );
    assert!(summary.accepted >= 1);
}

#[tokio::test]
async fn non_retryable_rejections_drop_the_sample() {
    let script = vec![
        (400, None, error("invalid_metric"), 0),
        (413, None, error("body_too_large"), 0),
        (415, None, error("unsupported_media_type"), 0),
        (405, None, error("method_not_allowed"), 0),
    ];
    let mut timing = slow();
    timing.fast = Duration::from_millis(150);
    let agent = start(script, timing).await;
    agent.until(|seen| seen.iter().any(|s| s.0 == 5)).await;
    let (summary, seen) = agent.stop().await;
    let seqs: Vec<_> = seen.iter().map(|s| s.0).take(5).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5], "each rejected sample is sent once");
    assert_eq!(summary.rejected, 4);
}

#[tokio::test]
async fn auth_failure_keeps_sampling_then_sends_current_and_backfills_oldest_first() {
    let script = vec![
        (401, None, error("unauthorized"), 0),
        (403, None, error("forbidden_device"), 0),
    ];
    let agent = start(script, quick()).await;
    agent.until(|seen| seen.len() >= 3).await;
    // Wait until the backlog from the hold has been sent.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !agent.sent().iter().any(|s| s.0) {
        assert!(Instant::now() < deadline, "no backfill: {:?}", agent.sent());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let sent = agent.sent();
    let (_, seen) = agent.stop().await;
    // Held on seq 1, slowly (auth_retry, not backoff), while sampling continued.
    assert_eq!(seen[0].0, 1);
    let gap = seen[1].2 - seen[0].2;
    assert!(gap >= 140, "held for auth_retry, not backoff: {gap} ms");
    // After recovery the current sample goes first, then the backlog oldest first.
    let live: Vec<_> = sent.iter().filter(|s| !s.0).map(|s| s.2).collect();
    let recovered = live[2];
    assert!(recovered > 2, "a newer current sample: {live:?}");
    let first_batch = sent.iter().position(|s| s.0).unwrap();
    let recovery = sent.iter().position(|s| !s.0 && s.2 == recovered).unwrap();
    assert!(recovery < first_batch, "live before backlog: {sent:?}");
    // A sample taken while the recovered one was in flight is current too, so it may
    // also go live before the backlog; nothing older may.
    let current = &sent[recovery..first_batch];
    assert!(
        current.iter().all(|s| !s.0 && s.1 == sent[0].1)
            && current.windows(2).all(|w| w[0].2 < w[1].2),
        "only newer live samples before the backlog: {sent:?}"
    );
    let backfilled: Vec<_> = sent.iter().filter(|s| s.0).map(|s| s.2).collect();
    assert_eq!(backfilled[0], 1, "oldest first: {sent:?}");
    assert!(backfilled.windows(2).all(|w| w[0] < w[1]), "{backfilled:?}");
    let mut all: Vec<_> = live[2..].iter().chain(&backfilled).copied().collect();
    all.sort();
    all.dedup();
    let max = *all.last().unwrap();
    assert!(
        (1..=recovered).all(|seq| all.contains(&seq)),
        "nothing lost up to the recovery: {all:?} (max {max})"
    );
}

#[tokio::test]
async fn hanging_server_is_bounded_by_the_attempt_timeout() {
    let script = vec![
        (200, None, "{}".into(), 10_000),
        (200, None, "{}".into(), 10_000),
    ];
    let agent = start(script, quick()).await;
    agent.until(|seen| seen.len() >= 3).await;
    let (_, seen) = agent.stop().await;
    assert_eq!(seen[0].0, 1);
    let gap = seen[1].2 - seen[0].2;
    assert!(
        (190..2_000).contains(&gap),
        "attempt bounded by 200 ms timeout: {gap} ms"
    );
}

#[tokio::test]
async fn shutdown_mid_upload_is_prompt_and_unsent_samples_stay_queued() {
    let script = (0..1000)
        .map(|_| (503, None, error("overloaded"), 0))
        .collect();
    let agent = start(script, quick()).await;
    agent.until(|seen| seen.iter().any(|s| s.0 >= 6)).await;
    let (summary, _) = agent.stop().await;
    assert!(summary.pending >= 6, "{summary:?}");
    assert_eq!((summary.accepted, summary.evicted), (0, 0));

    let hang = vec![(200, None, "{}".into(), 10_000)];
    let mut timing = quick();
    timing.attempt_timeout = Duration::from_secs(30);
    let agent = start(hang, timing).await;
    agent.until(|seen| !seen.is_empty()).await;
    let fake = agent.fake.clone();
    let (summary, _) = agent.stop().await;
    assert_eq!(summary.accepted, 0);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        fake.seen.lock().unwrap().len(),
        1,
        "nothing sent after shutdown"
    );
}

#[tokio::test]
async fn queue_survives_restart_and_backfills_after_the_current_sample() {
    // Run 1: factory-api answers 503 to everything; samples pile up on disk.
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let down = (0..1000)
        .map(|_| (503, None, error("overloaded"), 0))
        .collect();
    let agent = start_in(dir, Fake::default(), down, quick()).await;
    agent.until(|seen| seen.iter().any(|s| s.0 >= 5)).await;
    let (summary, _, dir) = agent.halt().await;
    let queued = summary.pending;
    assert!(queued >= 5, "{summary:?}");
    let old_session = {
        let queue = Queue::open(&dir.path().join("queue.db"), queue::DEFAULT_MAX_BYTES).unwrap();
        let backlog = queue.backlog(1000).unwrap();
        assert_eq!(backlog.len() as u64, queued);
        backlog[0].body_at(0).unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // Run 2, same queue, factory-api back: the current sample first, then every
    // queued sample from run 1 exactly once, oldest first, then nothing pending.
    let agent = start_in(dir, Fake::default(), vec![], quick()).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while agent.sent().iter().filter(|s| s.1 == old_session).count() < queued as usize {
        assert!(
            Instant::now() < deadline,
            "backfill incomplete: {:?}",
            agent.sent()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Let the agent record the batch's answer before stopping.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let sent = agent.sent();
    let (summary, _, dir) = agent.halt().await;
    assert!(
        !sent[0].0 && sent[0].1 != old_session && sent[0].2 == 1,
        "{sent:?}"
    );
    let old: Vec<_> = sent.iter().filter(|s| s.1 == old_session).collect();
    assert!(
        old.iter().all(|s| s.0),
        "old samples go through the batch endpoint"
    );
    let seqs: Vec<_> = old.iter().map(|s| s.2).collect();
    assert_eq!(seqs, (1..=queued as i64).collect::<Vec<_>>());
    assert!(summary.backfilled >= queued, "{summary:?}");
    let queue = Queue::open(&dir.path().join("queue.db"), queue::DEFAULT_MAX_BYTES).unwrap();
    let left = queue.backlog(1000).unwrap();
    assert!(
        left.iter()
            .all(|q| q.body_at(0).unwrap()["session_id"] != old_session.as_str()),
        "run 1 fully synced; left: {:?}",
        left.iter().map(|q| q.seq).collect::<Vec<_>>()
    );
}

/// Run the agent against a factory-api that answers 503 until `count` samples are
/// queued, then stop. Returns the directory with the queue and the old session.
async fn backlog(count: u64) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let down = (0..1000)
        .map(|_| (503, None, error("overloaded"), 0))
        .collect();
    let agent = start_in(dir, Fake::default(), down, quick()).await;
    agent
        .until(|seen| seen.iter().any(|s| s.0 >= count as i64))
        .await;
    let (_, _, dir) = agent.halt().await;
    let queue = Queue::open(&dir.path().join("queue.db"), queue::DEFAULT_MAX_BYTES).unwrap();
    let session = queue.backlog(1).unwrap()[0].body_at(0).unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    (dir, session)
}

#[tokio::test]
async fn old_factory_api_without_batch_endpoint_keeps_the_backlog() {
    let (dir, _) = backlog(3).await;
    let fake = Fake::default();
    *fake.batch_script.lock().unwrap() = (0..100)
        .map(|_| (405, None, error("method_not_allowed"), 0))
        .collect();
    let agent = start_in(dir, fake, vec![], quick()).await;
    // Live keeps working; the backlog is retried only every auth_retry (150 ms).
    agent.until(|seen| seen.len() >= 10).await;
    let batches = agent
        .fake
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.is_some())
        .count();
    let (summary, seen) = agent.stop().await;
    let span = (seen[seen.len() - 1].2 - seen[0].2) as u128;
    assert!(batches >= 1, "the batch endpoint was tried");
    assert!(
        batches as u128 <= span / 150 + 1,
        "{batches} batch tries in {span} ms"
    );
    assert!(summary.pending >= 3, "backlog kept: {summary:?}");
    assert_eq!(summary.rejected, 0);
}

/// Every live upload carries a fresh queue report that factory-api accepts; backfill
/// never does. After a reconnect the backlog shows, then drains to zero.
#[tokio::test]
async fn live_uploads_report_the_queue_and_the_backlog_drains_to_zero() {
    let (dir, session) = backlog(5).await;
    let agent = start_in(dir, Fake::default(), vec![], quick()).await;
    let reports = |fake: &Fake| -> Vec<Value> {
        fake.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(s, _)| s["queue"].clone())
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    // Drained: a live upload after the old session's backlog went says 0 waiting.
    while !reports(&agent.fake)
        .iter()
        .skip(1)
        .any(|q| q["backlog_samples"] == 0)
    {
        assert!(Instant::now() < deadline, "{:?}", reports(&agent.fake));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let seen: Vec<Value> = agent
        .fake
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.0.clone())
        .collect();
    let requests = agent.fake.requests.lock().unwrap().clone();
    let (summary, _, _) = agent.halt().await;

    // The first live upload after the restart: the previous run's samples wait behind it.
    let first = &seen[0]["queue"];
    let backlog = first["backlog_samples"].as_i64().unwrap();
    assert!(backlog >= 5, "{first}");
    assert!(
        first["stored_samples"].as_i64().unwrap() > backlog,
        "{first}"
    );
    assert!(
        first["oldest_backlog_age_ms"].as_i64().unwrap() > 0,
        "{first}"
    );
    assert_eq!(first["max_bytes"], queue::DEFAULT_MAX_BYTES);
    assert!(first["used_bytes"].as_i64().unwrap() > 0);
    assert_eq!(first["observed_at_ms"], seen[0]["sent_at_ms"]);
    assert_eq!(
        (
            &first["evicted_samples"],
            &first["expired_samples"],
            &first["discarded_samples"]
        ),
        (&json!(0), &json!(0), &json!(0))
    );
    // factory-api's own parser takes every report as sent.
    for body in &seen {
        let parsed = devices_ingest::parse(body.to_string().as_bytes(), DEVICE_ID, now_ms())
            .unwrap_or_else(|r| panic!("{r:?}"));
        let report = parsed.queue.expect("every live upload reports");
        assert_eq!(serde_json::to_value(report).unwrap(), body["queue"]);
    }
    let drained = seen
        .iter()
        .skip(1)
        .find(|s| s["queue"]["backlog_samples"] == 0)
        .unwrap();
    assert!(
        drained["queue"]["oldest_backlog_age_ms"].is_null(),
        "{drained}"
    );
    assert!(
        requests
            .iter()
            .flatten()
            .flatten()
            .all(|s| s.get("queue").is_none()),
        "backfill carries no report"
    );
    assert!(
        requests
            .iter()
            .flatten()
            .flatten()
            .any(|s| s["session_id"] == session.as_str()),
        "the old backlog went through the batch endpoint"
    );
    assert!(summary.backfilled >= 5, "{summary:?}");
}

/// A rejected envelope splits the batch until the one bad sample is alone; only it is dropped.
#[tokio::test]
async fn rejected_batch_isolates_the_bad_sample() {
    let (dir, session) = backlog(6).await;
    let fake = Fake::default();
    *fake.poison.lock().unwrap() = Some((session.clone(), 2));
    let agent = start_in(dir, fake, vec![], quick()).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let alone = |requests: &[Option<Vec<Value>>]| {
        requests.iter().flatten().any(|batch| {
            batch.len() == 1 && batch[0]["session_id"] == session.as_str() && batch[0]["seq"] == 2
        })
    };
    while !alone(&agent.fake.requests.lock().unwrap()) {
        assert!(Instant::now() < deadline, "{:?}", agent.sent());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The rest of the backlog follows within a few 5 ms pauses.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = agent.sent();
    let sizes: Vec<usize> = agent
        .fake
        .requests
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .map(Vec::len)
        .collect();
    let (summary, _, dir) = agent.halt().await;
    assert!(
        sizes.windows(2).take_while(|w| w[1] < w[0]).count() >= 2,
        "halving: {sizes:?}"
    );
    assert_eq!(summary.rejected, 1, "{sizes:?} {summary:?}");
    let queue = Queue::open(&dir.path().join("queue.db"), queue::DEFAULT_MAX_BYTES).unwrap();
    assert!(
        queue
            .backlog(1000)
            .unwrap()
            .iter()
            .all(|q| q.body_at(0).unwrap()["session_id"] != session.as_str()),
        "every other old sample was backfilled"
    );
    let old: Vec<_> = sent
        .iter()
        .filter(|s| s.1 == session)
        .map(|s| s.2)
        .collect();
    assert!((1..=6).all(|seq| old.contains(&seq)), "{old:?}");
}

#[test]
fn capabilities_name_every_source() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let mut sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
    let rows = capabilities(&mut sample);
    let find = |path: &str| rows.iter().find(|r| r.0 == path).map(|r| r.1);
    assert_eq!(find("cooling.fans"), Some(Availability::Unsupported));
    assert_eq!(find("maintenance.backup"), Some(Availability::Unsupported));
    assert_eq!(find("drives[nvme0n1].smart"), Some(Availability::Available));
    assert_eq!(find("cpu.temperature"), Some(Availability::Available));
    assert_eq!(find("cpu.utilization"), Some(Availability::Stale));
}

/// Run a sample on a thread so a non-terminating collector fails the test
/// instead of hanging it.
fn sample_within(root: &Path, limit: Duration) -> DeviceSampleV1 {
    let root = root.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let sample = collector(&root, &new_session_id().unwrap()).sample(1_000_000);
        let _ = tx.send(sample);
    });
    rx.recv_timeout(limit).expect("sample finished")
}

#[test]
fn long_multibyte_sensor_collisions_stay_unique_and_terminate() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    // "a" + 130 two-byte chars: 261 bytes, so the 256-byte cut lands mid-char.
    let chip = format!("a{}", "é".repeat(130));
    for index in 1..=4 {
        let base = format!("sys/class/hwmon/hwmon{index}");
        write(dir.path(), &format!("{base}/name"), &format!("{chip}\n"));
        write(
            dir.path(),
            &format!("{base}/temp1_input"),
            &format!("{}000\n", 30 + index),
        );
        write(dir.path(), &format!("{base}/fan1_input"), "1200\n");
    }
    let sample = sample_within(dir.path(), Duration::from_secs(10));
    assert_eq!(locally_valid(&sample), Ok(()));
    let body = serde_json::to_vec(&sample).unwrap();
    assert!(String::from_utf8(body).is_ok());
    for list in [&sample.cooling.temperatures, &sample.cooling.fans] {
        let long: Vec<_> = list.iter().filter(|t| t.name.starts_with("aé")).collect();
        assert_eq!(long.len(), 4);
        let names: std::collections::BTreeSet<_> = long.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names.len(), 4, "unique: {names:?}");
        assert!(long.iter().all(|t| t.name.len() <= 256));
        for n in 2..=4 {
            assert!(
                long.iter().any(|t| t.name.ends_with(&format!(" #{n}"))),
                "#{n}"
            );
        }
    }
    let values: Vec<_> = sample
        .cooling
        .temperatures
        .iter()
        .filter(|t| t.name.starts_with("aé"))
        .map(|t| t.metric.value)
        .collect();
    assert_eq!(values, [Some(31.0), Some(32.0), Some(33.0), Some(34.0)]);
}

#[test]
fn maintenance_integers_outside_the_contract_fail_only_that_source() {
    let max = 9_007_199_254_740_991_i64;
    let reboot = |days: &str, since: &str| {
        format!(
            r#"{{"reboot_required":false,"pending_since_ms":{since},"days_pending":{days},"consecutive_skips":0,"alert_due":false,"last_check_ms":0,"last_decision":"not-needed"}}"#
        )
    };
    let backup = |at: &str| {
        format!(r#"{{"console":{{"last_success_ms":{at},"last_attempt_ms":0,"error":null}}}}"#)
    };
    let cases = [
        (
            reboot("0", &max.to_string()),
            backup(&max.to_string()),
            "available",
            "available",
        ),
        (reboot("-1", "0"), backup("0"), "error", "available"),
        (
            reboot("0", &(max + 1).to_string()),
            backup("-1"),
            "error",
            "error",
        ),
        (
            reboot("0", "0"),
            backup(&(max + 1).to_string()),
            "available",
            "error",
        ),
    ];
    for (reboot_body, backup_body, reboot_state, backup_state) in cases {
        let dir = tempfile::tempdir().unwrap();
        console(dir.path());
        write(dir.path(), REBOOT_STATUS, &reboot_body);
        write(dir.path(), BACKUP_STATUS, &backup_body);
        let sample = collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000);
        assert_eq!(
            locally_valid(&sample),
            Ok(()),
            "{reboot_body} {backup_body}"
        );
        let value = json_of(&sample);
        let m = &value["maintenance"];
        assert_eq!(availability(&m["reboot"]), reboot_state, "{reboot_body}");
        assert_eq!(availability(&m["backup"]), backup_state, "{backup_body}");
        if reboot_state == "available" {
            assert_eq!(m["reboot"]["last_check_ms"], 0);
        } else {
            assert!(
                m["reboot"]["days_pending"].is_null() && m["reboot"]["pending_since_ms"].is_null()
            );
            assert_eq!(m["reboot"]["detail"], "integer outside 0 to 2^53-1");
        }
        if backup_state == "error" {
            assert!(m["backup"]["last_success_ms"].is_null());
        }
        // The rest of the sample is kept.
        assert_eq!(value["cpu"]["load1"]["value"], 0.1);
        assert_eq!(availability(&value["memory"]["total"]), "available");
    }
    // Boundary values themselves are sent as-is.
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    write(dir.path(), REBOOT_STATUS, &reboot("0", &max.to_string()));
    write(dir.path(), BACKUP_STATUS, &backup(&max.to_string()));
    let value = json_of(&collector(dir.path(), &new_session_id().unwrap()).sample(1_000_000));
    assert_eq!(value["maintenance"]["reboot"]["pending_since_ms"], max);
    assert_eq!(value["maintenance"]["backup"]["last_success_ms"], max);
}

/// A raw HTTP server that reads one full request, sends `head` with a larger
/// Content-Length than the bytes it writes, then closes or stalls.
async fn incomplete(head: String, stall: bool) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = socket.read(&mut chunk).await.unwrap();
            request.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
            if let Some(end) = text.find("\r\n\r\n") {
                let length: usize = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map_or(0, |v| v.trim().parse().unwrap());
                if request.len() >= end + 4 + length {
                    break;
                }
            }
            assert!(read > 0, "client closed early");
        }
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(br#"{"error":{"code":"inv"#).await.unwrap();
        socket.flush().await.unwrap();
        if stall {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
    format!("http://{address}")
}

#[tokio::test]
async fn incomplete_response_bodies_keep_the_status_decision() {
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    let mut agent = collector(dir.path(), &new_session_id().unwrap());
    let body = serde_json::to_vec(&agent.sample(now_ms())).unwrap();
    type Expect = fn(&Verdict) -> bool;
    let cases: [(u16, &str, Expect); 8] = [
        (400, "", |v| {
            matches!(v, Verdict::Rejected { status: 400, .. })
        }),
        (413, "", |v| {
            matches!(v, Verdict::Rejected { status: 413, .. })
        }),
        (415, "", |v| {
            matches!(v, Verdict::Rejected { status: 415, .. })
        }),
        (401, "", |v| matches!(v, Verdict::Hold { status: 401, .. })),
        (403, "", |v| matches!(v, Verdict::Hold { status: 403, .. })),
        (503, "", |v| matches!(v, Verdict::Retry { after: None, .. })),
        (
            429,
            "Retry-After: 3\r\n",
            |v| matches!(v, Verdict::Retry { after: Some(d), .. } if *d == Duration::from_secs(3)),
        ),
        (200, "", |v| matches!(v, Verdict::Accepted { .. })),
    ];
    for stall in [false, true] {
        for (status, extra, expected) in cases {
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n{extra}Connection: close\r\n\r\n"
            );
            let api = incomplete(head, stall).await;
            let mut timing = quick();
            timing.attempt_timeout = Duration::from_millis(300);
            let uploader = Uploader::new(&api, Token::parse(TOKEN).unwrap(), timing).unwrap();
            let started = Instant::now();
            let verdict = uploader.send(body.clone()).await;
            assert!(
                expected(&verdict),
                "status {status} stall {stall}: {verdict:?}"
            );
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "bounded by the attempt timeout"
            );
        }
    }
}

/// hwmon0..hwmon2, each named with the same 256-byte name and temp1..temp8
/// inputs. With `fifo` the inputs are FIFOs with no writer, so every read
/// blocks until the probe timeout and slow inventory runs for about 24 s.
fn hwmon_fixture(root: &Path, fifo: bool) {
    console(root);
    fs::remove_dir_all(root.join("sys/class/hwmon")).unwrap();
    let name = "a".repeat(256);
    for chip in 0..3 {
        let base = format!("sys/class/hwmon/hwmon{chip}");
        write(root, &format!("{base}/name"), &format!("{name}\n"));
        for index in 1..=8 {
            let path = root.join(format!("{base}/temp{index}_input"));
            if fifo {
                let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            } else {
                fs::write(path, "31000\n").unwrap();
            }
        }
    }
}

async fn counting_api() -> (String, Arc<Mutex<Vec<Instant>>>) {
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let seen = arrivals.clone();
    let app = Router::new().route(
        "/v1/devices/factory-console/samples",
        post(move || {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(Instant::now());
                json!({"result":"stored","reason":null}).to_string()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), arrivals)
}

/// Run the real binary, signal it once `ready` holds, and require it to exit by
/// itself, successfully, well inside the unit's 15 s TimeoutStopSec, with no
/// upload arriving after the signal.
async fn signal_real_process(
    fifo: bool,
    signal: i32,
    ready: fn(&[Instant], &str) -> bool,
) -> Duration {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    hwmon_fixture(&root, fifo);
    let cred = dir.path().join("cred");
    fs::create_dir(&cred).unwrap();
    fs::write(cred.join("token"), format!("{TOKEN}\n")).unwrap();
    let log_path = dir.path().join("agent.log");
    let (api, arrivals) = counting_api().await;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_factory-devices-agent"))
        .args(["--api", &api, "--root", root.to_str().unwrap()])
        .arg("--queue")
        .arg(dir.path().join("queue.db"))
        .env_clear()
        .env("CREDENTIALS_DIRECTORY", &cred)
        .env("RUST_LOG", "factory_devices_agent=debug")
        .stdout(fs::File::create(&log_path).unwrap())
        .stderr(fs::File::create(dir.path().join("agent.err")).unwrap())
        .spawn()
        .unwrap();
    let log = || fs::read_to_string(dir.path().join("agent.err")).unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready(&arrivals.lock().unwrap(), &log()) {
        assert!(Instant::now() < deadline, "never ready: {}", log());
        assert!(
            child.try_wait().unwrap().is_none(),
            "exited early: {}",
            log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let signalled = Instant::now();
    assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if signalled.elapsed() > Duration::from_secs(12) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!(
                "still alive 12 s after signal {signal}; needed SIGKILL: {}",
                log()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let took = signalled.elapsed();
    assert!(status.success(), "exit {status:?}: {}", log());
    assert!(took < Duration::from_secs(5), "took {took:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let late = arrivals
        .lock()
        .unwrap()
        .iter()
        .filter(|at| **at > signalled + Duration::from_millis(200))
        .count();
    assert_eq!(late, 0, "uploads after the signal");
    assert!(log().contains("agent stopped"), "{}", log());
    took
}

#[tokio::test(flavor = "multi_thread")]
async fn signal_stops_the_process_while_blocking_probes_run() {
    // Ready once started; the first sample is still blocked in the FIFO reads.
    fn sampling(arrivals: &[Instant], log: &str) -> bool {
        log.contains("agent started") && arrivals.is_empty()
    }
    fn uploading(arrivals: &[Instant], _: &str) -> bool {
        !arrivals.is_empty()
    }
    let (blocked_term, blocked_int, control) = tokio::join!(
        async {
            // Give collection time to enter the blocking reads.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            signal_real_process(true, libc::SIGTERM, sampling).await
        },
        async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            signal_real_process(true, libc::SIGINT, sampling).await
        },
        signal_real_process(false, libc::SIGTERM, uploading),
    );
    eprintln!(
        "exit after signal: fifo SIGTERM {blocked_term:?}, fifo SIGINT {blocked_int:?}, control {control:?}"
    );
}

/// The real agent loop against the real factory-api router: factory-api is down for
/// a few samples, comes back, and receives the current sample live, then the queued
/// ones through the batch endpoint. Backfilled samples fill history and rollups,
/// never current state, and a replayed batch is ignored as duplicates.
#[tokio::test(flavor = "multi_thread")]
async fn end_to_end_backfill_against_factory_api() {
    use factory_api::{AppState, device_auth, devices_ingest::Registry, fleet, router};
    let dir = tempfile::tempdir().unwrap();
    console(dir.path());
    pricing::migrate(dir.path().join("pricing.db")).unwrap();
    let tokens = dir.path().join("device-tokens");
    let hash: String = device_auth::sha256(TOKEN)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    fs::write(&tokens, format!("factory-console {hash} test\n")).unwrap();
    let timing = Timing {
        fast: Duration::from_millis(400),
        backfill_pause: Duration::from_millis(300),
        ..quick()
    };
    let agent = |api: String| {
        let uploader = Uploader::new(&api, Token::parse(TOKEN).unwrap(), timing.clone()).unwrap();
        let queue = Queue::open(&dir.path().join("queue.db"), queue::DEFAULT_MAX_BYTES).unwrap();
        let shutdown = CancellationToken::new();
        let session = new_session_id().unwrap();
        let handle = tokio::spawn(run(
            collector(dir.path(), &session),
            uploader,
            queue,
            vec![],
            shutdown.clone(),
        ));
        (session, shutdown, handle)
    };

    // factory-api down: connection refused; samples stay queued.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let (old_session, shutdown, handle) = agent(down);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    shutdown.cancel();
    let summary = handle.await.unwrap();
    assert!(summary.pending >= 3, "{summary:?}");
    let queued: Vec<Value> = Queue::open(&dir.path().join("queue.db"), queue::DEFAULT_MAX_BYTES)
        .unwrap()
        .backlog(100)
        .unwrap()
        .iter()
        .map(|q| q.body_at(now_ms()).unwrap())
        .collect();

    // factory-api up.
    let mut state = AppState::new(
        "http://127.0.0.1:1".into(),
        dir.path().join("requests.db"),
        dir.path().join("pricing.db"),
        fleet::Config { nodes: vec![] },
    )
    .await
    .unwrap();
    state.remote = Arc::new(Registry::new(device_auth::Tokens::new(&tokens)));
    state
        .db
        .clock_synchronized
        .store(true, std::sync::atomic::Ordering::Release);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let app = router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (new_session, shutdown, handle) = agent(api.clone());
    let requests = rusqlite::Connection::open(dir.path().join("requests.db")).unwrap();
    let stored = |sql: &str| -> i64 { requests.query_row(sql, [], |r| r.get(0)).unwrap() };
    let deadline = Instant::now() + Duration::from_secs(15);
    while stored("SELECT COUNT(*) FROM device_samples") < queued.len() as i64 + 1 {
        assert!(Instant::now() < deadline, "backfill did not arrive");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let client = reqwest::Client::new();
    let read = |response: reqwest::Response| async move {
        serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap()
    };
    let view = read(
        client
            .get(format!("{api}/v1/devices/factory-console"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    shutdown.cancel();
    let summary = handle.await.unwrap();
    assert_eq!(summary.rejected, 0, "{summary:?}");
    assert!(summary.backfilled >= queued.len() as u64, "{summary:?}");

    // Every queued sample is in history at its own time, and rollups count every row.
    for sample in &queued {
        let at = sample["observed_at_ms"].as_i64().unwrap();
        let found: i64 = requests
            .query_row(
                "SELECT COUNT(*) FROM device_samples WHERE device_id='factory-console' AND ts_ms=?1",
                [at],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(found, 1, "sample at {at} backfilled");
    }
    assert_eq!(
        stored("SELECT SUM(sample_count) FROM device_rollup_hourly"),
        stored("SELECT COUNT(*) FROM device_samples")
    );
    // Current state is the new run's live sample, never a backfilled one.
    assert_eq!(view["ingest"]["session_id"], new_session.as_str());
    let current = view["device"]["observed_at_ms"].as_i64().unwrap();
    assert!(
        queued
            .iter()
            .all(|s| s["observed_at_ms"].as_i64().unwrap() < current)
    );
    assert_ne!(old_session, new_session);

    // A replay of the backlog is ignored: the stored rows are the dedupe record.
    let replay = read(
        client
            .post(format!("{api}/v1/devices/factory-console/samples/batch"))
            .bearer_auth(TOKEN)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&json!({ "samples": queued })).unwrap())
            .send()
            .await
            .unwrap(),
    )
    .await;
    let results = replay["results"].as_array().unwrap();
    assert_eq!(results.len(), queued.len());
    assert!(
        results
            .iter()
            .all(|r| r["result"] == "ignored" && r["reason"] == "duplicate"),
        "{replay}"
    );
}

/// Counts its runs and the backlog it saw. Takes no action.
struct Probe(Arc<Mutex<Vec<u64>>>);

impl LocalCheck for Probe {
    fn name(&self) -> &'static str {
        "probe"
    }

    fn run(&mut self, local: &Local<'_>) -> anyhow::Result<Option<String>> {
        self.0.lock().unwrap().push(local.queue.status()?.0);
        Ok(None)
    }
}

#[tokio::test]
async fn local_self_checks_run_only_while_offline() {
    // Online gets a 2 s window and runs past it: a loaded CI runner can leave a healthy upload
    // unanswered for 200 ms, but an agent that never counts its uploads still goes offline.
    for (online, script, offline, wait) in [
        (true, vec![], 2000, 2500),
        (
            false,
            (0..1000)
                .map(|_| (503, None, error("overloaded"), 0))
                .collect::<Vec<Reply>>(),
            200,
            700,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        console(dir.path());
        let fake = Fake::default();
        *fake.script.lock().unwrap() = script;
        let api = serve(fake.clone()).await;
        let timing = Timing {
            maintenance: Duration::from_millis(50),
            offline: Duration::from_millis(offline),
            ..quick()
        };
        let uploader = Uploader::new(&api, Token::parse(TOKEN).unwrap(), timing).unwrap();
        let queue = Queue::open(&dir.path().join("queue.db"), queue::DEFAULT_MAX_BYTES).unwrap();
        let runs = Arc::new(Mutex::new(Vec::new()));
        let shutdown = CancellationToken::new();
        let handle = tokio::spawn(run(
            collector(dir.path(), &new_session_id().unwrap()),
            uploader,
            queue,
            vec![Box::new(Probe(runs.clone())), Box::new(Backlog)],
            shutdown.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(wait)).await;
        shutdown.cancel();
        handle.await.unwrap();
        let runs = runs.lock().unwrap().clone();
        if online {
            assert!(runs.is_empty(), "online: no self-checks, ran {runs:?}");
        } else {
            assert!(
                runs.len() >= 3,
                "offline: every maintenance tick, ran {runs:?}"
            );
            assert!(
                runs.windows(2).all(|w| w[0] <= w[1]),
                "backlog grows: {runs:?}"
            );
            assert!(*runs.last().unwrap() >= 5);
        }
        // Self-checks never send anything: only the agent's own uploads reached factory-api.
        assert!(
            fake.seen
                .lock()
                .unwrap()
                .iter()
                .all(|(_, authorized)| *authorized)
        );
    }
}

/// factory-console's T2 platform as verified live (docs/devices.md, "Console platform
/// health"), with the traps a plausible collector could fall into.
fn t2_console(root: &Path) {
    write(root, "proc/sys/kernel/osrelease", "7.2.9-2-t2-resolute\n");
    let bat = "sys/class/power_supply/BAT0";
    write(root, &format!("{bat}/type"), "Battery\n");
    write(root, &format!("{bat}/status"), "Full\n");
    write(root, &format!("{bat}/capacity"), "90\n");
    write(root, &format!("{bat}/cycle_count"), "193\n");
    write(root, &format!("{bat}/charge_full"), "7603000\n");
    write(root, &format!("{bat}/charge_full_design"), "8790000\n");
    let smc = "sys/bus/acpi/devices/APP0001:00";
    write(root, &format!("{smc}/battery_charge_limit"), "100\n");
    write(root, &format!("{smc}/fan1_input"), "1834\n");
    write(root, &format!("{smc}/fan2_input"), "1693\n");
    // The discrete GPU's fan reads 0 and is no chassis fan.
    write(root, "sys/class/hwmon/hwmon3/name", "amdgpu\n");
    write(root, "sys/class/hwmon/hwmon3/fan1_input", "0\n");
    write(root, "sys/class/hwmon/hwmon3/temp1_input", "52000\n");
    write(root, "sys/class/hwmon/hwmon3/temp1_label", "edge\n");
    // A core runs hotter than the package sensor; the package sensor wins.
    write(root, "sys/class/hwmon/hwmon0/temp2_input", "60000\n");
    write(root, "sys/class/hwmon/hwmon0/temp2_label", "Core 0\n");
    // cpu0 and cpu1 are hyperthread siblings of core 0; every CPU repeats the package.
    for (cpu, core, count) in [(0, 0, 5), (1, 0, 5), (2, 1, 3)] {
        let dir = format!("sys/devices/system/cpu/cpu{cpu}");
        write(root, &format!("{dir}/topology/physical_package_id"), "0\n");
        write(
            root,
            &format!("{dir}/topology/core_id"),
            &format!("{core}\n"),
        );
        write(
            root,
            &format!("{dir}/thermal_throttle/core_throttle_count"),
            &format!("{count}\n"),
        );
        write(
            root,
            &format!("{dir}/thermal_throttle/package_throttle_count"),
            "7\n",
        );
    }
    write(
        root,
        "proc/pressure/memory",
        "some avg10=1.50 avg60=0.75 avg300=0.10 total=123456\nfull avg10=0.25 avg60=0.00 avg300=0.00 total=99\n",
    );
    write(root, "proc/vmstat", "nr_free_pages 1\noom_kill 2\n");
    write(root, "sys/module/t2bce_core/initstate", "live\n");
    write(root, "sys/module/applesmc/initstate", "live\n");
    write(
        root,
        "proc/bus/input/devices",
        "I: Bus=0003\nN: Name=\"Apple Inc. Touch Bar Display Keyboard\"\nH: Handlers=sysrq kbd event5\n\n\
         I: Bus=0003\nN: Name=\"Apple Inc. Apple Internal Keyboard / Trackpad\"\nH: Handlers=sysrq kbd leds event3\n",
    );
    write(
        root,
        "etc/passwd",
        "root:x:0:0::/root:/bin/bash\nconsole:x:1001:1001::/home/console:/bin/bash\n",
    );
    // The browser and renderer children that repeat --kiosk. Live Chrome rewrites
    // argv into one space-joined string with a single trailing NUL; the renderer at
    // 4100 sorts before the browser, so it must be skipped by its --type=.
    write(root, "proc/4100/comm", "chrome\n");
    write(
        root,
        "proc/4100/cmdline",
        "/opt/google/chrome/chrome --type=renderer --kiosk --app=https://elsewhere.example\0",
    );
    write(root, "proc/4100/status", "Uid:\t0\t0\t0\t0\n");
    write(root, "proc/4242/comm", "chrome\n");
    write(
        root,
        "proc/4242/cmdline",
        "/opt/google/chrome/chrome --kiosk --app=https://factory-gpu.bearded-pompano.ts.net --no-first-run\0",
    );
    write(
        root,
        "proc/4242/status",
        "Name:\tchrome\nUid:\t1001\t1001\t1001\t1001\n",
    );
    write(root, "proc/4300/comm", "chrome\n");
    write(
        root,
        "proc/4300/cmdline",
        "/opt/google/chrome/chrome\0--type=renderer\0--kiosk\0",
    );
    write(root, "proc/4300/status", "Uid:\t0\t0\t0\t0\n");
    let panel = "sys/class/drm/card1-eDP-1";
    write(root, &format!("{panel}/status"), "connected\n");
    write(root, &format!("{panel}/enabled"), "enabled\n");
    write(root, &format!("{panel}/dpms"), "On\n");
    write(
        root,
        "sys/class/backlight/appletb_backlight/brightness",
        "0\n",
    );
    write(
        root,
        "sys/class/backlight/appletb_backlight/max_brightness",
        "2\n",
    );
    write(
        root,
        "sys/class/backlight/gmux_backlight/brightness",
        "5384\n",
    );
    write(
        root,
        "sys/class/backlight/gmux_backlight/max_brightness",
        "65535\n",
    );
    write(
        root,
        "var/lib/factory-devices/smart.json",
        r#"{"observed_at_ms":1,"drives":[{"kernel":"nvme0n1","passed":true,"available_spare_percent":100,"spare_threshold_percent":2,"media_errors":0,"media_critical":false,"temperature_c":38,"percentage_used":3,"unsafe_shutdowns":42}]}"#,
    );
}

fn one_failed_unit(_: Duration) -> Result<Vec<platform::FailedUnit>, String> {
    Ok(vec![platform::FailedUnit {
        name: "foo.service".into(),
        unit_file_state: Some("enabled".into()),
    }])
}

#[test]
fn console_platform_block_reads_the_t2_laptop_and_reaches_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    console(root);
    t2_console(root);
    let mut agent = Collector::new(
        Sources {
            root: root.into(),
            clock: synced,
            probe_timeout: Duration::from_millis(500),
            units: one_failed_unit,
            mac: None,
        },
        new_session_id().unwrap(),
    );
    let sample = agent.sample(1_000_000);
    let parsed = accepted(&sample)
        .host
        .platform
        .expect("platform block kept");
    let p = sample.platform.as_ref().unwrap();
    assert_eq!(&parsed, p, "the server keeps the block as sent");
    assert_eq!(p.kernel.as_deref(), Some("7.2.9-2-t2-resolute"));
    assert_eq!(
        (
            p.battery.cycle_count,
            p.battery.health_percent,
            p.battery.unit.as_deref()
        ),
        (Some(193), Some(86.5), Some("uAh"))
    );
    assert_eq!(p.charge_limit.percent, Some(100.0));
    assert!(
        p.charge_limit
            .source
            .as_deref()
            .unwrap()
            .ends_with("APP0001:00/battery_charge_limit")
    );
    assert_eq!(p.cpu_package.value, Some(51.0));
    assert_eq!(p.gpu_temperature.value, Some(52.0));
    let fans: Vec<_> = p
        .chassis_fans
        .iter()
        .map(|f| (f.name.as_str(), f.metric.value))
        .collect();
    assert_eq!(
        fans,
        [
            ("applesmc fan1", Some(1834.0)),
            ("applesmc fan2", Some(1693.0))
        ]
    );
    assert_eq!(
        (p.throttling.core_events, p.throttling.package_events),
        (Some(8), Some(7)),
        "siblings share a core count and CPUs repeat the package count"
    );
    assert_eq!(p.memory_pressure.some.as_ref().unwrap().avg10, 1.5);
    assert_eq!(p.oom_kills.count, Some(2));
    let t2: Vec<_> =
        p.t2.components
            .iter()
            .map(|c| (c.name.as_str(), c.present))
            .collect();
    assert_eq!(
        t2,
        [
            ("t2bce_core", true),
            ("t2bce_vhci", false),
            ("applesmc", true),
            ("fans", true),
            ("keyboard", true),
            ("sensors", true),
        ]
    );
    assert_eq!(
        p.t2.components[4].detail.as_deref(),
        Some("Apple Inc. Apple Internal Keyboard / Trackpad")
    );
    assert_eq!(p.units.failed[0].name, "foo.service");
    assert_eq!(
        (p.ssd[0].percentage_used, p.ssd[0].unsafe_shutdowns),
        (Some(3.0), Some(42))
    );
    let k = &p.kiosk;
    assert_eq!(k.browser_running, Some(true));
    assert_eq!(k.browser_user.as_deref(), Some("console"));
    assert_eq!(
        k.app_host.as_deref(),
        Some("factory-gpu.bearded-pompano.ts.net")
    );
    assert_eq!(
        (k.panel.as_deref(), k.backlight.as_deref()),
        (Some("eDP-1"), Some("gmux_backlight"))
    );
    assert_eq!((k.backlight_percent, k.screen_on), (Some(8.2), Some(true)));

    // The browser gone (only a renderer left) and the panel blanked.
    fs::remove_dir_all(root.join("proc/4242")).unwrap();
    write(root, "sys/class/drm/card1-eDP-1/dpms", "Off\n");
    let p = agent.sample(1_015_000).platform.unwrap();
    assert_eq!(
        (p.kiosk.browser_running, p.kiosk.screen_on),
        (Some(false), Some(false))
    );
}

#[test]
fn platform_block_on_a_bare_host_is_unsupported_not_healthy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    console(root);
    write(root, "proc/1/comm", "systemd\n");
    fn broken_units(_: Duration) -> Result<Vec<platform::FailedUnit>, String> {
        Err("systemctl: No such file or directory".into())
    }
    let mut agent = Collector::new(
        Sources {
            root: root.into(),
            clock: synced,
            probe_timeout: Duration::from_millis(500),
            units: broken_units,
            mac: None,
        },
        new_session_id().unwrap(),
    );
    let sample = agent.sample(1_000_000);
    accepted(&sample);
    let p = sample.platform.unwrap();
    for availability in [
        p.battery.availability,
        p.charge_limit.availability,
        p.gpu_temperature.availability,
        p.throttling.availability,
        p.memory_pressure.availability,
        p.t2.availability,
    ] {
        assert_eq!(availability, Availability::Unsupported);
    }
    assert_eq!(p.units.availability, Availability::Error);
    assert!(p.chassis_fans.is_empty());
    // An older SMART snapshot passes the drive through but lacks the wear fields.
    assert_eq!(
        (p.ssd[0].percentage_used, p.ssd[0].detail.as_deref()),
        (
            None,
            Some("not reported: percentage_used, unsafe_shutdowns")
        )
    );
    assert_eq!(
        (p.kiosk.browser_running, p.kiosk.screen_on),
        (Some(false), None)
    );
}

#[test]
fn out_of_contract_platform_readings_fail_only_their_part() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    console(root);
    t2_console(root);
    // A degenerate design capacity gives a health far over the 200 % ceiling, and a
    // broken SMC reports a fan beyond 30000 rpm.
    write(
        root,
        "sys/class/power_supply/BAT0/charge_full_design",
        "1000\n",
    );
    write(
        root,
        "sys/bus/acpi/devices/APP0001:00/fan2_input",
        "65535\n",
    );
    let sample = collector(root, &new_session_id().unwrap()).sample(1_000_000);
    accepted(&sample);
    let p = sample.platform.unwrap();
    assert_eq!(p.battery.availability, Availability::Error);
    assert_eq!(p.battery.health_percent, None);
    assert_eq!(p.chassis_fans[0].metric.value, Some(1834.0));
    assert_eq!(p.chassis_fans[1].metric.availability, Availability::Error);
    assert_eq!(p.oom_kills.count, Some(2), "other parts stay");
}
