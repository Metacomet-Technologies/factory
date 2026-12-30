use super::*;
use crate::{Local, Queue, locally_valid};

const AT: i64 = 1_798_620_000_000;
const GIB: u64 = 1 << 30;

#[test]
fn parsers_read_the_tools_output_seen_on_macos_27() {
    // `sudo powermetrics -n 1 -i 100 --samplers thermal` on factory-mac.
    let powermetrics = "Machine model: Mac16,10\nOS version: 26C91\n\n**** Thermal pressure ****\n\nCurrent pressure level: Nominal\n";
    assert_eq!(thermal_level(powermetrics), Some("nominal"));
    assert_eq!(
        thermal_level("Current pressure level: Heavy\n"),
        Some("heavy")
    );
    assert_eq!(thermal_level("Current pressure level: Hot\n"), None);
    assert_eq!(
        thermal_level("powermetrics: unrecognized sampler: smc"),
        None
    );

    let list = "/dev/disk0 (internal, physical):\n   #: TYPE NAME SIZE IDENTIFIER\n   0: GUID_partition_scheme *251.0 GB disk0\n/dev/disk4 (external, physical):\n";
    assert_eq!(internal_disks(list), ["disk0"]);
    let info = "   Device Identifier:         disk0\n   Device / Media Name:       APPLE SSD AP0256Z\n   SMART Status:              Verified\n";
    assert_eq!(
        smart_status(info),
        (Some("APPLE SSD AP0256Z".into()), Some("Verified".into()))
    );

    let launchctl = "PID\tStatus\tLabel\n407\t0\tcom.apple.trustd.agent\n-\t0\tcom.apple.mdworker.mail\n-\t1\tcom.apple.peakpowermanagerd\n-\t-9\tcom.example.killed\n812\t-15\tcom.example.running\n";
    let jobs = failed_jobs(launchctl, "system");
    assert_eq!(
        jobs.iter()
            .map(|j| (j.label.as_str(), j.last_exit))
            .collect::<Vec<_>>(),
        [
            ("com.apple.peakpowermanagerd", 1),
            ("com.example.killed", -9)
        ]
    );

    assert_eq!(
        updates("Software Update Tool\n\nNo new software available.\n"),
        Some((0, false, vec![]))
    );
    let pending = "Software Update Tool\n\nSoftware Update found the following new or updated software:\n* Label: macOS 27.3.2-26C95\n\tTitle: macOS 27.3.2, Version: 27.3.2, Size: 1876543KiB, Recommended: YES, Action: restart,\n* Label: Command Line Tools for Xcode-27.2\n\tTitle: Command Line Tools for Xcode, Version: 27.2, Size: 912345KiB, Recommended: YES, \n";
    assert_eq!(
        updates(pending),
        Some((
            2,
            true,
            vec![
                "macOS 27.3.2".to_string(),
                "Command Line Tools for Xcode".to_string()
            ]
        ))
    );
    assert_eq!(
        updates("Software Update Tool\n\nFinding available software\n"),
        None
    );

    let status =
        "Backup session status:\n{\n    ClientID = \"com.apple.backupd\";\n    Running = 0;\n}\n";
    assert_eq!(tm_running(status), Some(false));
    assert_eq!(tm_running("{\n    Running = 1;\n}"), Some(true));
    let nine =
        backup_ms("/Volumes/TM/Backups.backupdb/factory-mac/2026-12-30-091500.backup").unwrap();
    let ten = backup_ms("2026-12-30-101500.previous").unwrap();
    assert_eq!(ten - nine, 3_600_000);
    assert_eq!(backup_ms("Latest"), None);

    assert_eq!(
        crash_process("xcodebuild-2026-12-22-165820.ips").as_deref(),
        Some("xcodebuild")
    );
    assert_eq!(
        crash_process("Simulator_2026-12-22-224339_factory-mac.crash").as_deref(),
        Some("Simulator")
    );
    assert_eq!(
        crash_process("ExcUserFault_iconservicesd-2026-12-22-165820.ips").as_deref(),
        Some("ExcUserFault_iconservicesd")
    );
    assert_eq!(crash_process("JetsamEvent-2026-12-22-182822.ips"), None);
    assert_eq!(
        crash_process("SpringBoard_2026-12-22-224339_host.diag"),
        None
    );

    let ps =
        "/sbin/launchd\n/Users/agent/actions-runner/bin/Runner.Listener\n/usr/libexec/trustd\n";
    assert_eq!(
        processes(ps),
        Processes {
            listener: true,
            worker: false,
            building: false
        }
    );
    let busy = format!("{ps}/Users/agent/actions-runner/bin/Runner.Worker\n");
    assert!(processes(&busy).worker && processes(&busy).building);
    assert!(processes("/Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild\n").building);
}

#[test]
fn ssd_health_is_never_healthy_without_a_reported_status() {
    let info = |status: &str| {
        Ok(format!(
            "   Device / Media Name: APPLE SSD AP0256Z\n   SMART Status: {status}\n"
        ))
    };
    let verified = ssd_block("disk0", info("Verified"), AT);
    assert_eq!(
        (verified.availability, verified.healthy),
        (Availability::Available, Some(true))
    );
    let failing = ssd_block("disk0", info("Failing"), AT);
    assert_eq!(
        (failing.availability, failing.healthy),
        (Availability::Available, Some(false))
    );
    for block in [
        ssd_block("disk0", info("Not Supported"), AT),
        ssd_block("disk0", Ok("   Device / Media Name: x\n".into()), AT),
        ssd_block("disk0", Err("diskutil timed out after 20 s".into()), AT),
    ] {
        assert_ne!(block.availability, Availability::Available, "{block:?}");
        assert_eq!(block.healthy, None);
        assert_eq!(block.smart_status, None);
    }
}

#[test]
fn time_machine_and_runner_report_unsupported_when_absent() {
    let out = |stdout: &str, code| {
        Ok(Output {
            code: Some(code),
            stdout: stdout.into(),
            stderr: String::new(),
        })
    };
    let none = time_machine(
        AT,
        out("tmutil: No destinations configured.\n", 1),
        || panic!("status is not read without a destination"),
        || panic!("latestbackup is not read without a destination"),
    );
    assert_eq!(none.availability, Availability::Unsupported);
    let idle = time_machine(
        AT,
        out("Name : TM\nKind : Network\n", 0),
        || out("{\n    Running = 0;\n}\n", 0),
        || out("", 1),
    );
    assert_eq!(
        (idle.availability, idle.running),
        (Availability::Available, Some(false))
    );
    assert!(idle.detail.unwrap().contains("Full Disk Access"));
    // softwareupdate on macOS 27 prints its verdict on stderr.
    let quiet = software_updates(
        AT,
        Ok(Output {
            code: Some(0),
            stdout: "Software Update Tool\n\n".into(),
            stderr: "No new software available.\n".into(),
        }),
    );
    assert_eq!(
        (quiet.availability, quiet.pending),
        (Availability::Available, Some(0))
    );

    let root = tempfile::tempdir().unwrap();
    let paths = Paths {
        root: root.path().into(),
        ci_user: Some("agent".into()),
    };
    let ps = || out("/Users/agent/factory-mac-runner/bin/Runner.Listener\n", 0);
    let none = |_: &str, _: &str| JobState::NotLoaded;
    let missing = runner(AT, &paths, none, ps());
    assert_eq!(missing.availability, Availability::Unsupported);
    // Only the old GitHub LaunchAgent, not loaded: still reported, as the one installed.
    let old = "actions.runner.Metacomet-Technologies-ranger-stations.mac-mini";
    let agents = root.path().join("Users/agent/Library/LaunchAgents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(agents.join(format!("{old}.plist")), "").unwrap();
    let only_old = runner(AT, &paths, none, ps());
    assert_eq!(only_old.label.as_deref(), Some(old));
    assert_eq!(only_old.detail, None);
    // factory-mac's supervisor daemon runs the listener now; the old agent is not loaded.
    let daemons = root.path().join("Library/LaunchDaemons");
    fs::create_dir_all(&daemons).unwrap();
    fs::write(daemons.join(format!("{SUPERVISOR}.plist")), "").unwrap();
    fs::write(daemons.join("com.example.other.plist"), "").unwrap();
    let asked = std::cell::RefCell::new(Vec::new());
    let state = |label: &str, domain: &str| {
        asked.borrow_mut().push(format!("{domain}/{label}"));
        if label == SUPERVISOR {
            JobState::Running
        } else {
            JobState::NotLoaded
        }
    };
    let found = runner(AT, &paths, state, ps());
    assert_eq!(found.label.as_deref(), Some(SUPERVISOR));
    assert_eq!(
        found.detail.as_deref(),
        Some(format!("also installed: {old} (user, not loaded)").as_str())
    );
    assert_eq!(
        *asked.borrow(),
        [format!("system/{SUPERVISOR}"), format!("user/{old}")]
    );
    assert_eq!((found.online, found.busy), (Some(true), Some(false)));
    // Whichever job launchd runs wins, even the old one.
    let old_running = |label: &str, _: &str| {
        if label == old {
            JobState::Running
        } else {
            JobState::Loaded
        }
    };
    let found = runner(AT, &paths, old_running, ps());
    assert_eq!(found.label.as_deref(), Some(old));
    assert!(
        found
            .detail
            .unwrap()
            .contains("(system, loaded, not running)")
    );
    // factory-mac today: only the supervisor daemon, LaunchAgents empty. With the
    // listener down the runner is still found, just offline.
    fs::remove_file(agents.join(format!("{old}.plist"))).unwrap();
    let running = |_: &str, _: &str| JobState::Running;
    let up = runner(AT, &paths, running, ps());
    assert_eq!(
        (up.availability, up.label.as_deref(), up.detail.as_deref()),
        (Availability::Available, Some(SUPERVISOR), None)
    );
    let listener_down = out("/sbin/launchd\n/usr/bin/python3\n", 0);
    let down = runner(AT, &paths, running, listener_down);
    assert_eq!(
        (down.availability, down.label.as_deref()),
        (Availability::Available, Some(SUPERVISOR))
    );
    assert_eq!((down.online, down.busy), (Some(false), Some(false)));
}

#[test]
fn ci_sizes_and_counts_come_from_the_ci_users_home() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths {
        root: root.path().into(),
        ci_user: Some("agent".into()),
    };
    assert_eq!(derived_data(AT, &paths).bytes, Some(0));
    assert_eq!(simulators(AT, &paths).count, Some(0));
    let derived = paths.derived_data().unwrap();
    fs::create_dir_all(derived.join("App-abc/Build")).unwrap();
    fs::write(derived.join("App-abc/Build/big"), vec![1u8; 300_000]).unwrap();
    let size = derived_data(AT, &paths).bytes.unwrap();
    assert!(size >= 300_000, "{size}");
    let devices = root
        .path()
        .join("Users/agent/Library/Developer/CoreSimulator/Devices");
    for (name, plist) in [("A", true), ("B", true), ("C", false)] {
        fs::create_dir_all(devices.join(name)).unwrap();
        if plist {
            fs::write(devices.join(name).join("device.plist"), "").unwrap();
        }
    }
    assert_eq!(simulators(AT, &paths).count, Some(2));
    for bad in ["../etc", "Agent", "", "a/b"] {
        assert!(!valid_user(bad), "{bad}");
        let paths = Paths {
            root: root.path().into(),
            ci_user: Some(bad.into()),
        };
        assert_eq!(paths.derived_data(), None);
        assert_eq!(
            derived_data(AT, &paths).availability,
            Availability::Unsupported
        );
    }
}

fn mount(
    source: &str,
    mountpoint: &str,
    fstype: &str,
    hidden: bool,
    read_only: bool,
    blocks: u64,
    available: u64,
) -> Mount {
    Mount {
        source: source.into(),
        mountpoint: mountpoint.into(),
        fstype: fstype.into(),
        hidden,
        read_only,
        blocks,
        available,
        files: 1_000_000,
        files_free: 900_000,
        ..Mount::default()
    }
}

fn fast(ticks: [u64; 4], net: (u64, u64)) -> Fast {
    // 4 KiB blocks: a 228 GiB container with 22.8 GiB (10 %) free on every volume.
    let blocks = 228 * GIB / 4096;
    let free = blocks / 10;
    Fast {
        hostname: Some("factory-mac".into()),
        boot_id: Some("a4a4bae4-c22b-4bee-8906-25d12b706bab".into()),
        boot_ms: Some(AT - 3_600_000),
        cpu_ticks: Some(ticks),
        load: Some([1.5, 1.2, 0.9]),
        memory: Some(Memory {
            total: 16 * GIB,
            used: 6 * GIB,
            swap_total: 2 * GIB,
            swap_used: GIB / 2,
            pressure_level: Some(2),
            free_percent: Some(38),
        }),
        mounts: Ok(vec![
            mount("/dev/disk3s1s1", "/", "apfs", false, true, blocks, free),
            mount("devfs", "/dev", "devfs", false, false, 1, 0),
            mount(
                "/dev/disk3s6",
                "/System/Volumes/VM",
                "apfs",
                true,
                false,
                blocks,
                free,
            ),
            mount(
                "/dev/disk3s5",
                "/System/Volumes/Data",
                "apfs",
                true,
                false,
                blocks,
                free - 1,
            ),
            mount(
                "/dev/disk5s1",
                "/Volumes/Scratch",
                "apfs",
                false,
                false,
                1000,
                900,
            ),
            mount(
                "map auto_home",
                "/System/Volumes/Data/home",
                "autofs",
                true,
                false,
                0,
                0,
            ),
        ]),
        net: Some(net),
        clock_synchronized: Some(true),
        os_version: Some("27.3.1".into()),
        os_build: Some("26C91".into()),
        model: Some("Mac16,10".into()),
    }
}

#[test]
fn macos_samples_pass_the_servers_parser_and_rates_need_two() {
    let slow = Slow::new(AT - 1);
    let mut rates = Rates::default();
    let first = build(
        &fast([100, 50, 800, 50], (1_000, 2_000)),
        &slow,
        &mut rates,
        AT,
        "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
        1,
    );
    assert_eq!(locally_valid(&first), Ok(()));
    assert_eq!(first.device_id, "factory-mac");
    assert_eq!(first.cpu.utilization.availability, Availability::Stale);
    assert_eq!(first.network.rx.availability, Availability::Stale);
    assert_eq!(first.maintenance.clock.synchronized, Some(true));
    assert_eq!(first.identity.uptime.value, Some(3600.0));
    // Only the data volume and the browsable external volume; no `/`, devfs, VM or autofs.
    assert_eq!(
        first
            .filesystems
            .iter()
            .map(|f| f.mountpoint.as_str())
            .collect::<Vec<_>>(),
        ["/System/Volumes/Data", "/Volumes/Scratch"]
    );
    let mac = first.macos.as_ref().unwrap();
    assert_eq!(
        mac.data_volume.mountpoint.as_deref(),
        Some("/System/Volumes/Data")
    );
    // One block under 10 % is under: no rounding moves the alert's boundary.
    assert!(mac.data_volume.free_percent.unwrap() < 10.0);
    assert!(mac.data_volume.free_bytes.unwrap() < (228 * GIB / 10) as i64);
    assert!(first.filesystems[0].used_percent.value.unwrap() > 90.0);
    assert_eq!(mac.memory_pressure.level.as_deref(), Some("warning"));
    assert_eq!(mac.memory_pressure.free_percent, Some(38.0));
    assert_eq!(mac.fans.availability, Availability::Unsupported);
    assert_eq!(mac.thermal.availability, Availability::Stale);
    assert_eq!(first.memory.available.value, Some((10 * GIB) as f64));

    let second = build(
        &fast([160, 70, 900, 70], (31_000, 17_000)),
        &slow,
        &mut rates,
        AT + 15_000,
        "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
        2,
    );
    assert_eq!(locally_valid(&second), Ok(()));
    // (60 + 20 + 20) busy of 200 ticks.
    assert_eq!(second.cpu.utilization.value, Some(50.0));
    assert_eq!(second.network.rx.value, Some(2_000.0));
    assert_eq!(second.network.tx.value, Some(1_000.0));
    // A counter that went backwards (wrap or reset) is not a rate.
    let third = build(
        &fast([10, 10, 10, 10], (5, 5)),
        &slow,
        &mut rates,
        AT + 30_000,
        "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
        3,
    );
    assert_eq!(third.cpu.utilization.availability, Availability::Stale);
    assert_eq!(third.network.tx.availability, Availability::Stale);

    // Unreadable kernel sources fail their own metric only.
    let mut broken = fast([1, 1, 1, 1], (1, 1));
    broken.mounts = Err("getmntinfo failed".into());
    broken.memory = None;
    broken.clock_synchronized = None;
    let sample = build(
        &broken,
        &slow,
        &mut Rates::default(),
        AT,
        "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
        1,
    );
    assert_eq!(locally_valid(&sample), Ok(()));
    let mac = sample.macos.unwrap();
    assert_eq!(mac.data_volume.availability, Availability::Error);
    assert_eq!(mac.memory_pressure.availability, Availability::Error);
    assert_eq!(sample.collector.filesystems, Availability::Error);
    assert_eq!(sample.maintenance.clock.availability, Availability::Error);
}

struct Fixture {
    _root: tempfile::TempDir,
    root: PathBuf,
    queue: Queue,
    deleted: Arc<Mutex<Vec<String>>>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let derived = root.join("Users/agent/Library/Developer/Xcode/DerivedData");
    fs::create_dir_all(derived.join("App-abc/Build/Products")).unwrap();
    fs::write(
        derived.join("App-abc/Build/Products/App"),
        vec![0u8; 100_000],
    )
    .unwrap();
    fs::create_dir_all(derived.join("ModuleCache.noindex")).unwrap();
    fs::write(derived.join("info.plist"), "x").unwrap();
    // User data next to the cache, and a link inside it that points at user data.
    fs::create_dir_all(root.join("Users/agent/Documents")).unwrap();
    fs::write(root.join("Users/agent/Documents/keep.txt"), "mine").unwrap();
    std::os::unix::fs::symlink(root.join("Users/agent/Documents"), derived.join("link")).unwrap();
    let queue = Queue::open(&root.join("queue.db"), crate::queue::DEFAULT_MAX_BYTES).unwrap();
    Fixture {
        _root: dir,
        root,
        queue,
        deleted: Default::default(),
    }
}

fn cleanup(f: &Fixture, free: f64, ps: &'static str) -> CacheCleanup {
    cleanup_with(f, free, Arc::new(move || Ok(ps.into())))
}

type Ps = Arc<dyn Fn() -> Result<String, String> + Send + Sync>;

fn cleanup_with(f: &Fixture, free: f64, processes: Ps) -> CacheCleanup {
    let deleted = f.deleted.clone();
    CacheCleanup {
        paths: Paths {
            root: f.root.clone(),
            ci_user: Some("agent".into()),
        },
        free_percent: Box::new(move |_| Some(free)),
        processes,
        delete_unavailable: Arc::new(move |user| {
            deleted.lock().unwrap().push(user.into());
            Ok(())
        }),
        last_run: None,
        running: Arc::new(AtomicBool::new(false)),
    }
}

fn check(check: &mut CacheCleanup, queue: &Queue) -> Option<String> {
    let local = Local {
        now_ms: AT,
        last_upload_ms: AT - 600_000,
        queue,
    };
    let result = check.run(&local).unwrap();
    let started = Instant::now();
    while check.running.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(10));
    }
    result
}

fn entries(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |e| e.count())
}

#[test]
fn offline_cleanup_clears_only_regenerable_caches_when_low_and_idle() {
    let f = fixture();
    let derived = f
        .root
        .join("Users/agent/Library/Developer/Xcode/DerivedData");
    // Exactly 10 % is not low.
    assert_eq!(check(&mut cleanup(&f, 10.0, ""), &f.queue), None);
    assert_eq!(entries(&derived), 4);
    // Low, but a runner job is building.
    let worker = "/Users/agent/actions-runner/bin/Runner.Worker\n";
    let said = check(&mut cleanup(&f, 9.9, worker), &f.queue).unwrap();
    assert!(said.contains("cleanup skipped"), "{said}");
    assert_eq!(entries(&derived), 4);
    assert!(f.deleted.lock().unwrap().is_empty());
    let xcode = "/Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild\n";
    check(&mut cleanup(&f, 9.9, xcode), &f.queue);
    assert_eq!(entries(&derived), 4);

    // Low and idle: every DerivedData entry goes, the link as a link only.
    let mut check_once = cleanup(&f, 9.9, "/sbin/launchd\n");
    let said = check(&mut check_once, &f.queue).unwrap();
    assert!(said.contains("clearing"), "{said}");
    assert!(derived.is_dir());
    assert_eq!(entries(&derived), 0);
    assert_eq!(
        fs::read_to_string(f.root.join("Users/agent/Documents/keep.txt")).unwrap(),
        "mine"
    );
    assert_eq!(*f.deleted.lock().unwrap(), ["agent"]);
    // At most once an hour.
    fs::create_dir_all(derived.join("App-def")).unwrap();
    assert_eq!(check(&mut check_once, &f.queue), None);
    assert_eq!(entries(&derived), 1);
    assert_eq!(f.deleted.lock().unwrap().len(), 1);
}

#[test]
fn offline_cleanup_never_follows_a_derived_data_symlink() {
    let f = fixture();
    let developer = f.root.join("Users/agent/Library/Developer/Xcode");
    fs::rename(developer.join("DerivedData"), f.root.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(f.root.join("elsewhere"), developer.join("DerivedData")).unwrap();
    check(&mut cleanup(&f, 5.0, ""), &f.queue);
    assert_eq!(entries(&f.root.join("elsewhere")), 4);
    assert!(empty_dir(&developer.join("DerivedData"), &|| false).is_err());
}

#[test]
fn offline_cleanup_stops_when_a_runner_job_starts() {
    let f = fixture();
    let derived = f
        .root
        .join("Users/agent/Library/Developer/Xcode/DerivedData");
    // Idle for the start check and the first entry, then a job starts.
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    let ps: Ps = Arc::new(move || {
        Ok(if seen.fetch_add(1, Ordering::SeqCst) < 2 {
            "/sbin/launchd\n".into()
        } else {
            "/Users/agent/actions-runner/bin/Runner.Worker\n".into()
        })
    });
    check(&mut cleanup_with(&f, 9.9, ps), &f.queue).unwrap();
    assert_eq!(
        entries(&derived),
        3,
        "only the entry before the job started"
    );
    assert!(
        f.deleted.lock().unwrap().is_empty(),
        "simulators left alone"
    );
    // `ps` failing counts as busy: nothing is removed.
    let f = fixture();
    let failing: Ps = {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Arc::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(String::new())
            } else {
                Err("ps timed out".into())
            }
        })
    };
    check(&mut cleanup_with(&f, 9.9, failing), &f.queue).unwrap();
    assert_eq!(
        entries(
            &f.root
                .join("Users/agent/Library/Developer/Xcode/DerivedData")
        ),
        4
    );
}
