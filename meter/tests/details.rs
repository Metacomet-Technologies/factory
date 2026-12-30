//! v3 extended GPU telemetry: readings survive a real meter restart; hourly
//! rollups equal an independent oracle (NULL versus reported, ties, late rows,
//! clock event reasons); seven-day pruning removes only verified rolled-up rows
//! at a strict cutoff; hourly history merges the unrolled tail; STRICT
//! rejections; and the in-place v2 -> v3 upgrade with failure and backup rollback.
use meter::{
    AppState,
    db::{Db, GpuCycle},
    details,
};
use rusqlite::{Connection, params};
use serde_json::Value;
use shared::{GpuDetail, GpuProcess, GpuSample, HW_SLOWDOWN_MASK};
use std::{collections::BTreeMap, path::Path, process::Command, time::Duration};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;

/// Per process name and hour: samples, memory count/sum/max, last reading, last PID.
type ExpectedProcessHour = (i64, i64, f64, Option<f64>, (i64, i64), i64);
type StoredProcessHour = (i64, i64, f64, Option<f64>, i64, i64);

fn lcg(id: i64) -> i64 {
    let x = (id as u64)
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    (x >> 17) as i64
}

fn floor(ts: i64) -> i64 {
    ts - ts.rem_euclid(HOUR)
}

/// Ten days of readings in random order on two GPUs, whole-second timestamps
/// (so some repeat), each optional field missing on its own cadence.
fn reading(i: i64, now: i64) -> GpuDetail {
    let some = |m: i64, v: f64| (i % m != 0).then_some(v);
    GpuDetail {
        ts: now - lcg(i) % (10 * DAY) / 1000 * 1000,
        index: (i % 2) as u32,
        utilization_percent: (i % 101) as f64,
        temperature_c: 30.0 + (i % 41) as f64 / 4.0,
        power_w: 50.0 + (i % 251) as f64 * 1.25,
        power_limit_w: some(5, 170.0 + (i % 3) as f64),
        fan_percent: some(7, (i % 89) as f64),
        pstate: (i % 11 != 0).then_some((i % 9) as u8),
        clock_graphics_mhz: some(3, 210.0 + (i % 1900) as f64),
        clock_graphics_max_mhz: Some(2145.0),
        clock_sm_mhz: some(3, 210.0 + (i % 1900) as f64),
        clock_sm_max_mhz: Some(2145.0),
        clock_memory_mhz: some(4, 405.0 + (i % 7000) as f64),
        clock_memory_max_mhz: Some(7501.0),
        pcie_gen: (i % 6 != 0).then_some(1 + (i % 4) as u8),
        pcie_gen_max: Some(4),
        pcie_width: (i % 6 != 0).then_some(16),
        pcie_width_max: Some(16),
        encoder_percent: some(3, 0.0),
        decoder_percent: None,
        clock_event_reasons: (i % 13 != 0)
            .then_some([0x1, 0x4, 0x8 | 0x1, 0x40, 0x1 << 63][(i % 5) as usize]),
        samples: None,
    }
}

fn process(i: i64) -> GpuProcess {
    GpuProcess {
        pid: (1000 + i % 17) as u32,
        process_name: ["/usr/local/bin/ollama", "python3", "/opt/a,b/run"][(i % 3) as usize].into(),
        used_memory_mib: (i % 5 != 0).then_some(100.0 + (i % 9000) as f64),
    }
}

/// One cycle per reading, with its core sample and one or two processes.
fn cycle(d: &GpuDetail, i: i64) -> GpuCycle {
    GpuCycle {
        ts: d.ts,
        samples: vec![GpuSample {
            ts: d.ts,
            index: d.index,
            memory_used_mib: 1.0,
            memory_total_mib: 2.0,
            utilization_percent: d.utilization_percent,
            temperature_c: d.temperature_c,
            power_w: d.power_w,
        }],
        details: vec![d.clone()],
        processes: Some((0..1 + i % 2).map(|k| process(i + k)).collect()),
    }
}

fn open(path: &Path) -> Db {
    meter::migrate::migrate(None, Some(path), false).unwrap();
    Db::open(path).unwrap()
}

fn connection(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db
}

fn scalar(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Independent per-hour expectations for a few representative columns: the
/// count/sum/min/max/last of a nullable measurement, a state, the reasons.
#[derive(Debug, Default, PartialEq)]
struct Expected {
    samples: i64,
    last: (i64, i64),
    fan: (i64, f64, Option<f64>, Option<f64>, Option<f64>),
    pstate: (i64, Option<i64>, Option<i64>, Option<i64>),
    power_limit_last: Option<f64>,
    reasons: (i64, i64, i64, Option<i64>),
}

fn oracle(rows: &[(i64, GpuDetail)]) -> BTreeMap<(i64, u32), Expected> {
    let mut hours = BTreeMap::<(i64, u32), Expected>::new();
    for (id, d) in rows {
        let e = hours.entry((floor(d.ts), d.index)).or_default();
        e.samples += 1;
        let newer = (d.ts, *id) >= e.last;
        if newer {
            e.last = (d.ts, *id);
            e.fan.4 = d.fan_percent;
            e.pstate.3 = d.pstate.map(i64::from);
            e.power_limit_last = d.power_limit_w;
            e.reasons.3 = d.clock_event_reasons.map(|m| m as i64);
        }
        if let Some(v) = d.fan_percent {
            e.fan.0 += 1;
            e.fan.1 += v;
            e.fan.2 = Some(e.fan.2.map_or(v, |m| m.min(v)));
            e.fan.3 = Some(e.fan.3.map_or(v, |m| m.max(v)));
        }
        if let Some(v) = d.pstate.map(i64::from) {
            e.pstate.0 += 1;
            e.pstate.1 = Some(e.pstate.1.map_or(v, |m| m.min(v)));
            e.pstate.2 = Some(e.pstate.2.map_or(v, |m| m.max(v)));
        }
        if let Some(mask) = d.clock_event_reasons {
            e.reasons.0 += 1;
            e.reasons.1 |= mask as i64;
            e.reasons.2 += i64::from(mask & HW_SLOWDOWN_MASK != 0);
        }
    }
    hours
}

fn stored(db: &Connection) -> BTreeMap<(i64, u32), Expected> {
    db.prepare(
        "SELECT bucket_ms,gpu_index,samples,last_sample_ms,fan_percent_count,fan_percent_sum,fan_percent_min,fan_percent_max,fan_percent_last,
         pstate_count,pstate_min,pstate_max,pstate_last,power_limit_w_last,
         clock_event_reasons_count,clock_event_reasons_any,hw_slowdown_samples,clock_event_reasons_last FROM gpu_detail_hourly",
    )
    .unwrap()
    .query_map([], |r| {
        Ok((
            (r.get(0)?, r.get(1)?),
            Expected {
                samples: r.get(2)?,
                last: (r.get(3)?, 0),
                fan: (r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?),
                pstate: (r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?),
                power_limit_last: r.get(13)?,
                reasons: (r.get(14)?, r.get(15)?, r.get(16)?, r.get(17)?),
            },
        ))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

fn assert_hours_match(want: &BTreeMap<(i64, u32), Expected>, got: &BTreeMap<(i64, u32), Expected>) {
    assert_eq!(want.len(), got.len());
    for (key, e) in want {
        let g = &got[key];
        assert_eq!((g.samples, g.last.0), (e.samples, e.last.0), "{key:?}");
        assert_eq!(
            (g.fan.0, g.fan.2, g.fan.3, g.fan.4),
            (e.fan.0, e.fan.2, e.fan.3, e.fan.4),
            "{key:?}"
        );
        assert!((g.fan.1 - e.fan.1).abs() < 1e-6, "{key:?}");
        assert_eq!(
            (&g.pstate, g.power_limit_last, &g.reasons),
            (&e.pstate, e.power_limit_last, &e.reasons),
            "{key:?}"
        );
    }
}

#[tokio::test]
async fn detail_rollups_match_raw_prune_only_verified_rows_and_serve_hourly_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter.db");
    let now = meter::now_ms();
    let cutoff = now - 7 * DAY;
    let mut readings: Vec<GpuDetail> = (1..=6_001).map(|i| reading(i, now)).collect();
    // Equal timestamps on one GPU: the higher ID is the hour's last reading,
    // even when it reports no fan and no P-state.
    let tie = floor(now - 9 * DAY) + 1_000;
    readings.push(GpuDetail {
        ts: tie,
        index: 5,
        fan_percent: Some(10.0),
        pstate: Some(0),
        ..reading(2, now)
    });
    readings.push(GpuDetail {
        ts: tie,
        index: 5,
        fan_percent: None,
        pstate: None,
        ..reading(2, now)
    });
    // Strict pruning boundary.
    for ts in [cutoff - 1, cutoff, cutoff + 1] {
        readings.push(GpuDetail {
            ts,
            index: 6,
            ..reading(4, now)
        });
    }
    let cycles: Vec<_> = readings
        .iter()
        .enumerate()
        .map(|(i, d)| cycle(d, i as i64))
        .collect();
    let processes: Vec<(i64, i64, GpuProcess)> = cycles
        .iter()
        .flat_map(|c| {
            c.processes
                .iter()
                .flatten()
                .map(|p| (c.ts, p.clone()))
                .collect::<Vec<_>>()
        })
        .enumerate()
        .map(|(i, (ts, p))| (i as i64 + 1, ts, p))
        .collect();
    let db = open(&path);
    db.import_cycles(cycles).await.unwrap();
    // Unverified: nothing is pruned, and the hourly history groups every raw row.
    let unrolled = db.details_history(now - 30 * DAY, true).await.unwrap();
    assert_eq!(
        unrolled.iter().map(|p| p.samples.unwrap()).sum::<u64>(),
        readings.len() as u64
    );
    let progress = db.rollups().await.unwrap();
    assert!(progress.caught_up && progress.verified, "{progress:?}");
    // 6,006 readings and ~9,000 process rows are each two 5,000-row batches.
    assert!(progress.batches >= 4, "{progress:?}");
    db.close().await.unwrap();

    let raw = connection(&path);
    let rows: Vec<(i64, GpuDetail)> = readings
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, d)| (i as i64 + 1, d))
        .collect();
    let want = oracle(&rows);
    assert_hours_match(&want, &stored(&raw));
    let tie_hour = &stored(&raw)[&(floor(tie), 5)];
    assert_eq!(
        (tie_hour.fan.4, tie_hour.pstate.3, tie_hour.fan.0),
        (None, None, 1)
    );
    // Bit 63 survives the signed INTEGER round trip.
    assert!(stored(&raw).values().any(|h| h.reasons.1 < 0));
    // Processes: per name and hour, cycles listed, memory count/sum/max, last PID.
    let mut want_processes = BTreeMap::<(i64, String), ExpectedProcessHour>::new();
    for (id, ts, p) in &processes {
        let e = want_processes
            .entry((floor(*ts), p.process_name.clone()))
            .or_insert((0, 0, 0.0, None, (i64::MIN, 0), 0));
        e.0 += 1;
        if let Some(m) = p.used_memory_mib {
            e.1 += 1;
            e.2 += m;
            e.3 = Some(e.3.map_or(m, |x: f64| x.max(m)));
        }
        if (*ts, *id) >= e.4 {
            e.4 = (*ts, *id);
            e.5 = i64::from(p.pid);
        }
    }
    let got_processes: BTreeMap<(i64, String), StoredProcessHour> = raw
        .prepare("SELECT bucket_ms,process_name,samples,used_memory_mib_count,used_memory_mib_sum,used_memory_mib_max,last_sample_ms,last_pid FROM gpu_process_hourly")
        .unwrap()
        .query_map([], |r| Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(got_processes.len(), want_processes.len());
    for (key, e) in &want_processes {
        let g = &got_processes[key];
        assert_eq!(
            (g.0, g.1, g.3, g.4, g.5),
            (e.0, e.1, e.3, e.4.0, e.5),
            "{key:?}"
        );
        assert!((g.2 - e.2).abs() < 1e-6);
    }

    // Pruning: an old reading above the checkpoint survives until rolled up.
    let last = scalar(
        &raw,
        "SELECT last_id FROM gpu_detail_rollup_state WHERE job='gpu_details'",
    );
    assert_eq!(last, readings.len() as i64);
    raw.execute(
        "INSERT INTO gpu_details(ts_ms,gpu_index,utilization_percent,temperature_c,power_w) VALUES(?1,6,3,4,5)",
        [cutoff - 1],
    )
    .unwrap();
    let at = |ts: i64| {
        scalar(
            &raw,
            &format!("SELECT COUNT(*) FROM gpu_details WHERE ts_ms={ts}"),
        )
    };
    assert_eq!((at(cutoff - 1), at(cutoff), at(cutoff + 1)), (2, 1, 1));
    let eligible = scalar(
        &raw,
        &format!("SELECT COUNT(*) FROM gpu_details WHERE ts_ms<{cutoff} AND id<={last}"),
    ) + scalar(
        &raw,
        &format!("SELECT COUNT(*) FROM gpu_detail_processes WHERE ts_ms<{cutoff}"),
    );
    assert!(eligible > 1000);
    assert_eq!(details::prune(&raw, now).unwrap() as i64, eligible);
    assert_eq!((at(cutoff - 1), at(cutoff), at(cutoff + 1)), (1, 1, 1));
    assert_eq!(
        scalar(
            &raw,
            &format!("SELECT COUNT(*) FROM gpu_detail_processes WHERE ts_ms<{cutoff}")
        ),
        0
    );
    // Rollups are never pruned, and re-verification covers the retained hours.
    assert_hours_match(&want, &stored(&raw));
    assert!(details::verify_details(&raw, last).unwrap() > 0);
    drop(raw);

    // After a restart and pruning: hourly points come from the rollups plus the
    // unrolled old reading, and 24h raw history is exactly the stored rows.
    let db = Db::open(&path).unwrap();
    let since = now - 30 * DAY;
    let hourly = db.details_history(since, true).await.unwrap();
    assert!(
        hourly
            .iter()
            .all(|p| p.ts % HOUR == 0 && p.samples.is_some())
    );
    assert_eq!(
        hourly.iter().map(|p| p.samples.unwrap()).sum::<u64>(),
        readings.len() as u64 + 1
    );
    let boundary = hourly
        .iter()
        .find(|p| p.ts == floor(cutoff - 1) && p.index == 6)
        .unwrap();
    assert_eq!(
        boundary.samples,
        Some(want[&(floor(cutoff - 1), 6)].samples as u64 + 1)
    );
    let point = hourly
        .iter()
        .find(|p| (p.ts, p.index) == (floor(tie), 5))
        .unwrap();
    assert_eq!((point.fan_percent, point.pstate), (Some(10.0), None));
    let day = db.details_history(now - DAY, false).await.unwrap();
    let mut expected: Vec<_> = readings
        .iter()
        .filter(|d| d.ts >= now - DAY)
        .cloned()
        .collect();
    expected.sort_by_key(|d| (d.ts, d.index));
    assert_eq!(day.len(), expected.len());
    assert!(
        day.windows(2)
            .all(|w| (w[0].ts, w[0].index) <= (w[1].ts, w[1].index))
    );
    assert_eq!(
        day.iter().map(|d| (d.ts, d.index)).collect::<Vec<_>>(),
        expected.iter().map(|d| (d.ts, d.index)).collect::<Vec<_>>()
    );
    db.close().await.unwrap();
}

#[tokio::test]
async fn extended_history_survives_a_real_meter_restart() {
    use std::os::unix::fs::PermissionsExt;
    tokio::time::timeout(Duration::from_secs(60), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meter.db");
        meter::migrate::migrate(None, Some(&path), false).unwrap();
        let script = dir.path().join("nvidia-smi");
        std::fs::write(
            &script,
            "#!/bin/sh\ncase \"$1\" in\n  --query-gpu=*) echo '0, 9255, 12288, 65, 62, 135.5, 170.00, 41, P2, 1890, 2145, 1890, 2145, 7501, 7501, 1, 4, 16, 16, 0, [N/A], 0x0000000000000004' ;;\n  --query-compute-apps=*) echo '4242, /usr/local/bin/ollama, 9120' ;;\n  *) exit 1 ;;\nesac\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("tailscale"), "#!/bin/sh\necho '{}'\n").unwrap();
        for name in ["nvidia-smi", "tailscale"] {
            std::fs::set_permissions(dir.path().join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let start = || {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            drop(listener);
            let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_meter"))
                .env("PATH", dir.path())
                .args(["--listen", &address.to_string(), "--upstream", "http://127.0.0.1:1", "--gpu-sample-interval", "1", "--db-path"])
                .arg(&path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            (address, child)
        };
        let history = |address: std::net::SocketAddr, range: &'static str| {
            let client = client.clone();
            async move {
                client.get(format!("http://{address}/meter/gpu/details/history?range={range}")).send().await.ok()?.json::<Vec<Value>>().await.ok()
            }
        };
        let (address, mut child) = start();
        let before = loop {
            assert!(child.try_wait().unwrap().is_none(), "meter exited");
            if let Some(rows) = history(address, "1h").await.filter(|rows| rows.len() >= 2) {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(before[0]["pstate"], 2);
        assert_eq!(before[0]["clock_event_reasons"], 4);
        assert_eq!(before[0]["decoder_percent"], Value::Null);
        assert!(before[0].get("samples").is_none());
        let first = before[0]["ts"].as_i64().unwrap();
        assert!(Command::new("kill").args(["-TERM", &child.id().unwrap().to_string()]).status().unwrap().success());
        assert!(child.wait().await.unwrap().success());

        let restarted_at = meter::now_ms();
        let (address, mut child) = start();
        let after = loop {
            assert!(child.try_wait().unwrap().is_none(), "meter exited");
            if let Some(rows) = history(address, "1h").await {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        // Pre-restart readings come back from SQLite, unchanged.
        let old: Vec<_> = after.iter().filter(|r| r["ts"].as_i64().unwrap() < restarted_at).cloned().collect();
        assert_eq!(&old[..before.len()], &before[..]);
        let details: Value = client.get(format!("http://{address}/meter/gpu/details")).send().await.unwrap().json().await.unwrap();
        assert_eq!(details["history_since_ms"], first);
        // The 7d range is hourly: one point covering every stored reading so far.
        let hourly = history(address, "7d").await.unwrap();
        let readings: u64 = hourly.iter().map(|p| p["samples"].as_u64().unwrap()).sum();
        assert!(readings as usize >= before.len(), "{hourly:?}");
        assert_eq!(hourly.last().unwrap()["pstate"], 2);
        assert!(Command::new("kill").args(["-TERM", &child.id().unwrap().to_string()]).status().unwrap().success());
        assert!(child.wait().await.unwrap().success());
        let db = connection(&path);
        let processes = scalar(&db, "SELECT COUNT(*) FROM gpu_detail_processes WHERE pid=4242 AND process_name='/usr/local/bin/ollama' AND used_memory_mib=9120");
        assert_eq!(processes, scalar(&db, "SELECT COUNT(*) FROM gpu_details"));
        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM gpu_details"), scalar(&db, "SELECT COUNT(*) FROM gpu_samples"));
    })
    .await
    .expect("restart test timed out");
}

#[tokio::test]
async fn details_history_api_reads_the_database_and_rejects_unknown_ranges() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter.db");
    let now = meter::now_ms();
    let db = open(&path);
    let hour = floor(now - 2 * HOUR);
    let readings: Vec<_> = (0..4)
        .map(|i| GpuDetail {
            ts: hour + 1_000 + i * 1_000,
            index: 0,
            ..reading(i + 1, now)
        })
        .collect();
    db.import_cycles(
        readings
            .iter()
            .enumerate()
            .map(|(i, d)| cycle(d, i as i64))
            .collect(),
    )
    .await
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = meter::router(AppState::new("http://127.0.0.1:1".into(), db.clone()));
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let get = |range: &str| reqwest::get(format!("{url}/meter/gpu/details/history?range={range}"));
    assert!(
        get("1h")
            .await
            .unwrap()
            .json::<Vec<Value>>()
            .await
            .unwrap()
            .is_empty()
    );
    let day: Vec<GpuDetail> = get("24h").await.unwrap().json().await.unwrap();
    assert_eq!(day, readings);
    // Before and after the rollup run, the hourly point is the same.
    let week: Vec<GpuDetail> = get("7d").await.unwrap().json().await.unwrap();
    assert!(db.rollups().await.unwrap().verified);
    let rolled: Vec<GpuDetail> = get("30d").await.unwrap().json().await.unwrap();
    assert_eq!(week, rolled);
    assert_eq!(week.len(), 1);
    let point = &week[0];
    assert_eq!((point.ts, point.samples), (hour, Some(4)));
    let mean = readings.iter().map(|d| d.power_w).sum::<f64>() / 4.0;
    assert!((point.power_w - mean).abs() < 1e-9);
    assert_eq!(point.power_limit_w, readings[3].power_limit_w);
    assert_eq!(
        point.clock_event_reasons,
        Some(
            readings
                .iter()
                .filter_map(|d| d.clock_event_reasons)
                .fold(0, |a, b| a | b)
        )
    );
    for range in ["365d", "2h", ""] {
        assert_eq!(get(range).await.unwrap().status(), 400, "{range}");
    }
    task.abort();
    db.close().await.unwrap();
}

#[test]
fn strict_v3_tables_reject_invalid_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter.db");
    meter::migrate::migrate(None, Some(&path), false).unwrap();
    let db = connection(&path);
    // A valid single-reading hour, then one column broken at a time.
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('gpu_detail_hourly')")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let valid = |name: &str| -> String {
        match name {
            "bucket_ms" => HOUR.to_string(),
            "gpu_index" => "0".into(),
            "samples" => "1".into(),
            "last_sample_ms" => (HOUR + 5).to_string(),
            "clock_event_reasons_any" | "clock_event_reasons_last" => "5".into(),
            "hw_slowdown_samples" => "0".into(),
            n if n.ends_with("_count") => "1".into(),
            _ => "7".into(),
        }
    };
    let insert = |overrides: &[(&str, &str)]| {
        let values: Vec<String> = columns
            .iter()
            .map(|c| {
                overrides
                    .iter()
                    .find(|(name, _)| name == c)
                    .map_or_else(|| valid(c), |(_, v)| (*v).into())
            })
            .collect();
        db.execute(
            &format!(
                "INSERT INTO gpu_detail_hourly({}) VALUES({})",
                columns.join(","),
                values.join(",")
            ),
            [],
        )
    };
    insert(&[]).unwrap();
    insert(&[
        ("gpu_index", "1"),
        ("fan_percent_count", "0"),
        ("fan_percent_sum", "0"),
        ("fan_percent_min", "NULL"),
        ("fan_percent_max", "NULL"),
        ("fan_percent_last", "NULL"),
    ])
    .unwrap();
    for overrides in [
        &[("bucket_ms", "1")][..],
        &[("gpu_index", "-1")],
        &[("samples", "0")],
        &[("last_sample_ms", &(2 * HOUR).to_string())],
        &[("fan_percent_count", "2")],
        &[("fan_percent_count", "0")],
        &[("fan_percent_min", "NULL")],
        &[("fan_percent_max", "6")],
        &[("fan_percent_last", "8")],
        &[
            ("pstate_min", "256"),
            ("pstate_max", "256"),
            ("pstate_last", "256"),
        ],
        &[("clock_event_reasons_last", "2")],
        &[("hw_slowdown_samples", "2")],
        &[("power_w_sum", "'x'")],
    ] {
        // Overrides come first, so they win over the distinct primary key.
        assert!(
            insert(&[overrides, &[("gpu_index", "2")][..]].concat()).is_err(),
            "accepted: {overrides:?}"
        );
    }
    for sql in [
        "INSERT INTO gpu_details(ts_ms,gpu_index,utilization_percent,temperature_c,power_w) VALUES(-1,0,1,2,3)",
        "INSERT INTO gpu_details(ts_ms,gpu_index,utilization_percent,temperature_c,power_w) VALUES(1,0,101,2,3)",
        "INSERT INTO gpu_details(ts_ms,gpu_index,utilization_percent,temperature_c,power_w,pstate) VALUES(1,0,1,2,3,256)",
        "INSERT INTO gpu_details(ts_ms,gpu_index,utilization_percent,temperature_c,power_w,fan_percent) VALUES(1,0,1,2,3,'fast')",
        "INSERT INTO gpu_details(ts_ms,gpu_index,utilization_percent,temperature_c,power_w) VALUES(1,0,1,2,NULL)",
        "INSERT INTO gpu_detail_processes(ts_ms,pid,process_name) VALUES(1,-1,'x')",
        "INSERT INTO gpu_detail_processes(ts_ms,pid,process_name) VALUES(1,1,NULL)",
        "INSERT INTO gpu_process_hourly VALUES(3600000,'x',1,3600001,1,0,1,NULL,NULL,NULL)",
        "INSERT INTO gpu_detail_rollup_state VALUES('gpu',0,0,NULL)",
        "INSERT INTO gpu_detail_rollup_state VALUES('gpu_details',-1,0,NULL)",
    ] {
        assert!(db.execute(sql, []).is_err(), "accepted: {sql}");
    }
}

/// A v2 database as the v2 binary leaves it: v1+v2 schema, raw rows, rollups
/// and verified checkpoints, analyzed.
fn v2(path: &Path, now: i64) {
    use factory_db::migrations::{Migration, checksum, run};
    let sql = [include_str!("../src/v1.sql"), include_str!("../src/v2.sql")];
    let mut db = Connection::open(path).unwrap();
    run(
        &mut db,
        &[
            Migration {
                version: 1,
                sql: sql[0],
                checksum: 0x963424d2b374d530,
            },
            Migration {
                version: 2,
                sql: sql[1],
                checksum: 0xdefc08deaf53df27,
            },
        ],
        None,
        |_, _| Ok(()),
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(checksum(sql[1]), 0xdefc08deaf53df27);
    let tx = db.transaction().unwrap();
    for i in 1..=2_003_i64 {
        tx.execute(
            "INSERT INTO requests(ts_ms,endpoint,model,prompt_eval_count,latency_ms,status,stream,client_ip,client_hostname) VALUES(?1,'/api/chat','m',?2,1.5,200,0,'192.0.2.1','fixture')",
            // The first ten are old enough for the retention run below.
            params![if i <= 10 { now - 40 * DAY } else { now - lcg(i) % (30 * DAY) }, i % 50],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO gpu_samples(ts_ms,gpu_index,memory_used_mib,memory_total_mib,utilization_percent,temperature_c,power_w) VALUES(?1,0,1,2,3,4,5)",
            [now - lcg(i) % (6 * DAY)],
        )
        .unwrap();
    }
    tx.execute_batch("INSERT INTO drop_episodes(started_at_ms,ended_at_ms,dropped_requests,dropped_gpu_samples) VALUES(1,2,3,4);")
        .unwrap();
    tx.commit().unwrap();
    let mut progress = meter::rollup::Progress::default();
    // Roll up most rows, leaving a late tail unrolled as a stopped meter would.
    while !(progress.caught_up && progress.verified) {
        progress = v2_rollup(&mut db, now);
    }
    // Retention has pruned verified raw requests, as MET-206 does in production.
    assert_eq!(
        meter::rollup::prune_requests(&mut db, now - 35 * DAY).unwrap(),
        meter::rollup::Prune::Deleted(10)
    );
    db.execute_batch(
        "INSERT INTO requests(ts_ms,endpoint,latency_ms,status,stream,client_ip,client_hostname) VALUES(1,'/api/version',1,200,0,'192.0.2.1','fixture');
         INSERT INTO gpu_samples(ts_ms,gpu_index,memory_used_mib,memory_total_mib,utilization_percent,temperature_c,power_w) VALUES(1,0,1,2,3,4,5);
         ANALYZE;",
    )
    .unwrap();
}

/// The v2 binary's jobs: requests and GPU only (v3 tables do not exist yet).
fn v2_rollup(db: &mut Connection, now: i64) -> meter::rollup::Progress {
    let mut progress = meter::rollup::Progress {
        caught_up: true,
        ..Default::default()
    };
    for job in [meter::rollup::request_batch, meter::rollup::gpu_batch] {
        loop {
            let rows = job(db, now).unwrap();
            progress.batches += 1;
            if rows == 0 {
                break;
            }
        }
    }
    progress.verified = scalar(
        db,
        "SELECT COUNT(*) FROM rollup_state WHERE verified_at_ms IS NOT NULL",
    ) == 2;
    progress
}

fn counts(path: &Path) -> BTreeMap<String, i64> {
    let db = Connection::open(path).unwrap();
    let tables: Vec<String> = db
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    tables
        .into_iter()
        .map(|t| {
            let n = scalar(&db, &format!("SELECT COUNT(*) FROM \"{t}\""));
            (t, n)
        })
        .collect()
}

fn cli(args: &[&std::ffi::OsStr]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_meter"))
        .args(args)
        .output()
        .unwrap()
}

#[tokio::test]
async fn v2_fixture_upgrades_in_place_reruns_refuses_failures_and_rolls_back_from_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter.db");
    let now = meter::now_ms();
    v2(&path, now);
    let before = counts(&path);
    assert_eq!(before.len(), 9, "{before:?}");
    let v2_schema =
        factory_db::migrations::schema_fingerprint(&Connection::open(&path).unwrap()).unwrap();
    // Runtime refuses the unmigrated v2 file with the offline-migration message.
    let error = Db::open(&path).err().unwrap().to_string();
    assert!(
        error.contains("requires user_version=3, found 2") && error.contains("meter migrate --db"),
        "{error}"
    );
    let check = cli(&[
        "migrate".as_ref(),
        "--check-only".as_ref(),
        "--db".as_ref(),
        path.as_os_str(),
    ]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&check.stdout).trim(),
        "meter user_version=2; schema fingerprint verified"
    );
    assert_eq!(counts(&path), before);
    // A repeat of the full raw request comparison would now fail: the upgrade
    // must not depend on it.
    {
        let db = Connection::open(&path).unwrap();
        let last = scalar(&db, "SELECT last_id FROM rollup_state WHERE job='requests'");
        assert!(factory_db::rollup::verify(&db, last, meter::rollup::TPS).is_err());
    }
    let backup = dir.path().join("backup.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch(&format!("VACUUM INTO '{}'", backup.display()))
        .unwrap();

    // An unexpected schema is refused at the read-only preflight: nothing changes.
    let broken = dir.path().join("broken.db");
    std::fs::copy(&backup, &broken).unwrap();
    Connection::open(&broken)
        .unwrap()
        .execute_batch("CREATE TABLE gpu_details(x)")
        .unwrap();
    let failed = cli(&["migrate".as_ref(), "--db".as_ref(), broken.as_os_str()]);
    assert!(!failed.status.success());
    let db = Connection::open(&broken).unwrap();
    assert_eq!(scalar(&db, "PRAGMA user_version"), 2);
    assert_eq!(
        scalar(
            &db,
            "SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('gpu_detail_hourly','gpu_detail_rollup_state')"
        ),
        0
    );
    drop(db);
    // A failure inside the migration transaction, after the v3 SQL ran and a
    // row was written, rolls back the new tables, the row and the version.
    let rolled_back = dir.path().join("rolled-back.db");
    std::fs::copy(&backup, &rolled_back).unwrap();
    {
        use factory_db::migrations::{Migration, run};
        let mut db = Connection::open(&rolled_back).unwrap();
        let sql = [
            include_str!("../src/v1.sql"),
            include_str!("../src/v2.sql"),
            include_str!("../src/v3.sql"),
        ];
        let result = run(
            &mut db,
            &[
                Migration {
                    version: 1,
                    sql: sql[0],
                    checksum: 0x963424d2b374d530,
                },
                Migration {
                    version: 2,
                    sql: sql[1],
                    checksum: 0xdefc08deaf53df27,
                },
                Migration {
                    version: 3,
                    sql: sql[2],
                    checksum: 0x574e20ec6271c066,
                },
            ],
            None,
            |_, _| Ok(()),
            |tx, _| {
                tx.execute("INSERT INTO gpu_details(ts_ms,gpu_index,utilization_percent,temperature_c,power_w) VALUES(1,0,1,2,3)", [])?;
                anyhow::bail!("injected post-migration failure")
            },
        );
        assert!(result.is_err());
        assert_eq!(scalar(&db, "PRAGMA user_version"), 2);
        assert_eq!(
            factory_db::migrations::schema_fingerprint(&db).unwrap(),
            v2_schema
        );
    }
    assert_eq!(counts(&rolled_back), before);

    // The real upgrade, twice: the second run is a no-op resume.
    let inode = std::fs::metadata(&path).unwrap();
    let mut reports = Vec::new();
    for _ in 0..2 {
        let output = cli(&["migrate".as_ref(), "--db".as_ref(), path.as_os_str()]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        reports.push(serde_json::from_slice::<Value>(&output.stdout).unwrap());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().ino(),
            inode.ino(),
            "file replaced"
        );
    }
    let report = &reports[0];
    assert_eq!(
        (report["from"].as_u64(), report["to"].as_u64()),
        (Some(2), Some(3))
    );
    // Every pre-existing table is reported; raw tables are unchanged and the
    // late unrolled request and GPU sample land in their rollups.
    for table in before.keys() {
        let (b, a) = (
            report["before"][table].as_i64().unwrap(),
            report["after"][table].as_i64().unwrap(),
        );
        assert_eq!(b, before[table], "{table}");
        match table.as_str() {
            "requests" | "gpu_samples" | "drop_episodes" | "rollup_state" => {
                assert_eq!(a, b, "{table}")
            }
            _ => assert!(a >= b, "{table}"),
        }
    }
    assert_eq!(report["rollups"]["tables"]["gpu_detail_rollup_state"], 2);
    assert_eq!(report["rollups"]["gpu_details"], 0);
    assert!(report["rollups"].get("raw_requests").is_none());
    assert_eq!(
        (
            reports[1]["from"].as_u64(),
            reports[1]["rollups"]["batches"].as_u64()
        ),
        (Some(3), Some(0))
    );
    assert_eq!(reports[1]["before"], reports[1]["after"]);
    let after = counts(&path);
    for table in ["requests", "gpu_samples", "drop_episodes", "rollup_state"] {
        assert_eq!(after[table], before[table], "{table}");
    }
    for table in [
        "gpu_details",
        "gpu_detail_processes",
        "gpu_detail_hourly",
        "gpu_process_hourly",
    ] {
        assert_eq!(after[table], 0, "{table}");
    }
    let db = Connection::open(&path).unwrap();
    assert_eq!(scalar(&db, "PRAGMA user_version"), 3);
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    drop(db);
    // The upgraded file serves and persists extended readings.
    let runtime = Db::open(&path).unwrap();
    let d = GpuDetail {
        ts: now,
        ..reading(1, now)
    };
    runtime.import_cycles(vec![cycle(&d, 1)]).await.unwrap();
    assert_eq!(
        runtime.details_history(now - HOUR, false).await.unwrap(),
        vec![d]
    );
    runtime.close().await.unwrap();

    // Backup-gated rollback: displace the v3 generation, restore the v2 copy.
    for suffix in ["-wal", "-shm", ""] {
        let file = format!("{}{suffix}", path.display());
        if Path::new(&file).exists() {
            std::fs::rename(&file, format!("{file}.displaced")).unwrap();
        }
    }
    std::fs::copy(&backup, &path).unwrap();
    assert_eq!(counts(&path), before);
    let db = Connection::open(&path).unwrap();
    assert_eq!(scalar(&db, "PRAGMA user_version"), 2);
    assert_eq!(
        factory_db::migrations::schema_fingerprint(&db).unwrap(),
        v2_schema
    );
}

/// Late readings upsert into hours an earlier run already rolled up, with the
/// measurement reported on only one side of each merge.
#[tokio::test]
async fn late_readings_merge_into_rolled_hours_with_nulls_on_either_side() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter.db");
    let now = meter::now_ms();
    let hour = floor(now - 3 * DAY);
    let base = GpuDetail {
        ts: hour + 10_000,
        ..reading(1, now)
    };
    let early = [
        GpuDetail {
            index: 7,
            fan_percent: None,
            pstate: Some(3),
            clock_event_reasons: None,
            ..base.clone()
        },
        GpuDetail {
            index: 8,
            fan_percent: Some(5.0),
            pstate: None,
            clock_event_reasons: Some(0x1),
            ..base.clone()
        },
    ];
    let late = [
        GpuDetail {
            ts: hour + 20_000,
            index: 7,
            fan_percent: Some(20.0),
            pstate: None,
            clock_event_reasons: Some(0x8),
            ..base.clone()
        },
        GpuDetail {
            ts: hour,
            index: 8,
            fan_percent: None,
            pstate: Some(1),
            clock_event_reasons: Some(0x40),
            ..base.clone()
        },
    ];
    let db = open(&path);
    db.import_cycles(
        early
            .iter()
            .enumerate()
            .map(|(i, d)| cycle(d, i as i64))
            .collect(),
    )
    .await
    .unwrap();
    assert!(db.rollups().await.unwrap().verified);
    db.import_cycles(
        late.iter()
            .enumerate()
            .map(|(i, d)| cycle(d, i as i64 + 2))
            .collect(),
    )
    .await
    .unwrap();
    // Two samples, two readings and three process rows.
    assert_eq!(db.rollups().await.unwrap().rows, 2 + 2 + 3);
    db.close().await.unwrap();
    let raw = connection(&path);
    let rows: Vec<_> = early
        .iter()
        .chain(&late)
        .cloned()
        .enumerate()
        .map(|(i, d)| (i as i64 + 1, d))
        .collect();
    let got = stored(&raw);
    assert_hours_match(&oracle(&rows), &got);
    assert_eq!(
        got[&(hour, 7)].fan,
        (1, 20.0, Some(20.0), Some(20.0), Some(20.0))
    );
    assert_eq!(got[&(hour, 7)].pstate, (1, Some(3), Some(3), None));
    assert_eq!(got[&(hour, 7)].reasons, (1, 0x8, 1, Some(0x8)));
    // The late index-8 reading is older than the rolled one: `last` keeps the newer.
    assert_eq!(
        got[&(hour, 8)].fan,
        (1, 5.0, Some(5.0), Some(5.0), Some(5.0))
    );
    assert_eq!(got[&(hour, 8)].pstate, (1, Some(1), Some(1), None));
    assert_eq!(got[&(hour, 8)].reasons, (2, 0x41, 1, Some(0x1)));
    let last = scalar(
        &raw,
        "SELECT last_id FROM gpu_detail_rollup_state WHERE job='gpu_details'",
    );
    assert_eq!(details::verify_details(&raw, last).unwrap(), 4);
    assert_eq!(
        details::verify_processes(
            &raw,
            scalar(&raw, "SELECT MAX(id) FROM gpu_detail_processes")
        )
        .unwrap(),
        6
    );
}
