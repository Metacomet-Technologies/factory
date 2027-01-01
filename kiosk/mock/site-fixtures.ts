import type {
  DeviceHistory,
  DeviceList,
  DeviceRange,
  DeviceView,
  Endpoints,
  HostMonitoring,
  KvmPoint,
  MacOs,
  MacPoint,
  MonitoringPoint,
  NetworkEvent,
  NetworkLinkState,
  NetworkRange,
  NetworkSample,
  NetworkSpeedTest,
  Platform,
  UpsCurrent,
  UpsRange,
} from "../src/api/types.ts";
import type { ControlState } from "../src/api/ups-control.ts";
import type { QueueReport } from "../src/lib/devices.ts";
import deviceSnapshot from "./device-view.json" with { type: "json" };
import kvmSnapshot from "./kvm-view.json" with { type: "json" };

/** Window and bucket count per history range, shared by UPS and device history. */
const windows: Record<UpsRange, { span_ms: number; buckets: number }> = {
  "1h": { span_ms: 3_600_000, buckets: 60 },
  "24h": { span_ms: 86_400_000, buckets: 96 },
  "7d": { span_ms: 604_800_000, buckets: 168 },
  "30d": { span_ms: 2_592_000_000, buckets: 180 },
  "365d": { span_ms: 31_536_000_000, buckets: 365 },
};

const metric = (value: number, swing: number) => ({
  min: value - swing,
  avg: value,
  max: value + swing,
});

/** Shifts every `*_ms` timestamp in a captured snapshot so the view reads as freshly observed. */
function shift<T>(value: T, delta: number): T {
  if (Array.isArray(value)) return value.map((item) => shift(item, delta)) as T;
  if (value && typeof value === "object")
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [
        key,
        key.endsWith("_ms") && typeof item === "number" ? item + delta : shift(item, delta),
      ]),
    ) as T;
  return value;
}

const pressure = (avg10: number, full: number | null) => ({
  availability: "available" as const,
  some: { avg10, avg60: avg10 * 0.8, avg300: avg10 * 0.6, total_us: 1_234_567 },
  full:
    full == null ? null : { avg10: full, avg60: full * 0.8, avg300: full * 0.6, total_us: 345_678 },
  detail: null,
});

/** The latest 30 s host collection: healthy, the runner busy, the standby runner idle. */
function hostMonitoring(now: number): HostMonitoring {
  return {
    observed_at_ms: now - 12_000,
    pressure: { cpu: pressure(3.2, 0), memory: pressure(0.4, 0.1), io: pressure(1.8, 0.6) },
    journal_errors: {
      availability: "available",
      last_15m: 2,
      last_hour: 7,
      capped: false,
      top_sources: [
        { name: "smartd.service", count: 4 },
        { name: "kernel", count: 3 },
      ],
      detail: null,
    },
    ollama: {
      availability: "available",
      latency_ms: 148,
      http_status: 200,
      observed_at_ms: now - 12_000,
      detail: null,
    },
    runners: [
      {
        unit: "amp-runner.service",
        status: "busy",
        active_state: "active",
        sub_state: "running",
        restarts_15m: 0,
        work_processes: 3,
        detail: null,
      },
      {
        unit: "factory-linux-runner.service",
        status: "standby",
        active_state: "inactive",
        sub_state: "dead",
        restarts_15m: 0,
        work_processes: null,
        detail: null,
      },
    ],
    units: { availability: "available", failed: [], restarting: [], detail: null },
  };
}

/** Host monitoring is kept in memory for 24 h: every 30 s up to 1 h, else 360 buckets. */
function monitoringHistory(now: number, range: DeviceRange): MonitoringPoint[] {
  const span = Math.min(windows[range].span_ms, 86_400_000);
  const count = range === "1h" ? 120 : 360;
  return Array.from({ length: count }, (_, index) => {
    const busy = Math.floor(index / 30) % 3 === 1;
    const failed = index === Math.floor(count * 0.7);
    return {
      ts_ms: now - span + ((index + 1) * span) / count,
      cpu_some_avg10: 2 + Math.abs(Math.sin(index / 9)) * (busy ? 18 : 4),
      memory_some_avg10: 0.3 + Math.abs(Math.sin(index / 13)) * 1.5,
      memory_full_avg10: Math.abs(Math.sin(index / 13)) * 0.4,
      io_some_avg10: 1 + Math.abs(Math.cos(index / 7)) * (busy ? 9 : 2),
      io_full_avg10: Math.abs(Math.cos(index / 7)) * (busy ? 3 : 0.5),
      journal_errors: index % 37 === 5 ? 4 : index % 11 === 0 ? 1 : 0,
      journal_errors_per_min: index % 37 === 5 ? 8 : index % 11 === 0 ? 2 : 0,
      ollama_latency_ms: failed ? null : 130 + Math.round(Math.abs(Math.sin(index / 5)) * 60),
      ollama_ok: !failed,
      amp_runner: busy ? "busy" : "idle",
    };
  });
}

/** One kvmd sample a minute; a short warm spell with frequency capping, and one missed read. */
function kvmHistory(now: number, range: DeviceRange): KvmPoint[] {
  const span = Math.min(windows[range].span_ms, 86_400_000);
  const count = range === "1h" ? 60 : 360;
  return Array.from({ length: count }, (_, index) => {
    const warm = index > count * 0.55 && index < count * 0.62;
    const missed = index === Math.floor(count * 0.3);
    return {
      ts_ms: now - span + ((index + 1) * span) / count,
      available: !missed,
      cpu_percent: missed ? null : 30 + Math.round(Math.abs(Math.sin(index / 7)) * 25),
      memory_percent: missed ? null : 26 + Math.sin(index / 20) * 2,
      cpu_temp_c: missed ? null : (warm ? 78 : 42) + Math.sin(index / 5) * 2,
      undervoltage: missed ? null : false,
      freq_capped: missed ? null : warm,
      throttled: missed ? null : false,
    };
  });
}

const GIB = 1024 ** 3;

/** factory-mac's macOS block: a CI Mac mini with fans unsupported and no Time Machine. */
function macBlock(now: number, freePercent: number): MacOs {
  const at = now - 4_000;
  const size = 228 * GIB;
  return {
    observed_at_ms: at,
    os_version: "27.3.1",
    os_build: "26C91",
    model: "Mac16,10",
    data_volume: {
      availability: "available",
      observed_at_ms: at,
      mountpoint: "/System/Volumes/Data",
      size_bytes: size,
      free_bytes: Math.round((size * freePercent) / 100),
      free_percent: freePercent,
      detail: null,
    },
    memory_pressure: {
      availability: "available",
      observed_at_ms: at,
      level: "normal",
      free_percent: 71,
      detail: null,
    },
    thermal: { availability: "available", observed_at_ms: at, level: "nominal", detail: null },
    fans: {
      availability: "unsupported",
      observed_at_ms: at,
      fans: [],
      detail: "macOS 27 powermetrics has no fan or SMC sampler; reading fans needs a new tool",
    },
    ssd: [
      {
        device: "disk0",
        model: "APPLE SSD AP0256Z",
        availability: "available",
        observed_at_ms: now - 240_000,
        smart_status: "Verified",
        healthy: true,
        detail: null,
      },
    ],
    launchd: {
      availability: "available",
      observed_at_ms: now - 50_000,
      failed_count: 1,
      failed: [{ label: "com.apple.peakpowermanagerd", domain: "system", last_exit: 1 }],
      detail: null,
    },
    crashes: {
      availability: "available",
      observed_at_ms: now - 50_000,
      last_24h: 2,
      recent: [
        { process: "xcodebuild", at_ms: now - 7_800_000 },
        { process: "Simulator", at_ms: now - 19_000_000 },
      ],
      detail: null,
    },
    updates: {
      availability: "available",
      observed_at_ms: now - 1_700_000,
      pending: 0,
      restart_required: false,
      titles: [],
      detail: null,
    },
    time_machine: {
      availability: "unsupported",
      observed_at_ms: now - 240_000,
      running: null,
      last_backup_ms: null,
      detail: "No Time Machine destination is configured",
    },
    runner: {
      availability: "available",
      observed_at_ms: now - 50_000,
      label: "tech.metacomet.factory-mac-runner",
      online: true,
      busy: true,
      detail:
        "also installed: actions.runner.Metacomet-Technologies-ranger-stations.mac-mini (user, not loaded)",
    },
    derived_data: {
      availability: "available",
      observed_at_ms: now - 240_000,
      bytes: 17 * GIB,
      detail: null,
    },
    simulators: {
      availability: "available",
      observed_at_ms: now - 240_000,
      count: 6,
      detail: null,
    },
  };
}

/** One point a minute (1 h) or bucketed to 360: DerivedData grows with builds, then a cleanup. */
function macHistory(now: number, range: DeviceRange): MacPoint[] {
  const span = Math.min(windows[range].span_ms, 86_400_000);
  const count = range === "1h" ? 60 : 360;
  return Array.from({ length: count }, (_, index) => {
    const busy = index % 9 < 4;
    const grown = (index % 120) / 120;
    return {
      ts_ms: now - span + ((index + 1) * span) / count,
      data_free_percent: 44 - grown * 6,
      data_free_bytes: (228 * (44 - grown * 6) * GIB) / 100,
      memory_free_percent: busy ? 48 + Math.sin(index / 3) * 6 : 72,
      memory_pressure_level: busy && index % 9 === 2 ? 1 : 0,
      thermal_level: busy && index % 27 === 3 ? 1 : 0,
      failed_jobs: 1,
      crashes_24h: index > count * 0.7 ? 2 : 1,
      updates_pending: 0,
      restart_required: false,
      time_machine_running: null,
      runner_online: true,
      runner_busy: busy,
      derived_data_bytes: (11 + grown * 8) * GIB,
      simulators: 6,
    };
  });
}

/** An agent's queue report measured at `at`, received at `received`, `backlog` samples behind. */
function queueReport(at: number, received: number, backlog: number): QueueReport {
  return {
    received_at_ms: received,
    observed_at_ms: at,
    backlog_samples: backlog,
    oldest_backlog_age_ms: backlog > 0 ? backlog * 15_000 : null,
    stored_samples: 5_760 + backlog,
    used_bytes: 41_943_040,
    max_bytes: 402_653_184,
    evicted_samples: 0,
    expired_samples: 0,
    discarded_samples: 0,
    since_ms: at - 2 * 86_400_000,
  };
}

/** factory-console's platform block: the 2019 MacBook Pro kiosk with its T2 drivers. */
function consolePlatform(at: number): Platform {
  const reading = (value: number, unit: string) => ({
    value,
    unit,
    observed_at_ms: at,
    availability: "available" as const,
    detail: null,
  });
  return {
    observed_at_ms: at,
    kernel: "7.2.9-2-t2-resolute",
    battery: {
      availability: "available",
      cycle_count: 193,
      full: 7_603_000,
      full_design: 8_790_000,
      unit: "uAh",
      health_percent: 86.5,
      detail: "BAT0",
    },
    charge_limit: {
      availability: "available",
      percent: 80,
      source: "/sys/bus/acpi/devices/APP0001:00/battery_charge_limit",
      detail: null,
    },
    cpu_package: reading(51, "C"),
    chassis_fans: [
      { name: "applesmc fan1", metric: reading(1834, "rpm") },
      { name: "applesmc fan2", metric: reading(1693, "rpm") },
    ],
    gpu_temperature: reading(52, "C"),
    throttling: { availability: "available", core_events: 8, package_events: 7, detail: null },
    memory_pressure: pressure(1.5, 0.25),
    t2: {
      availability: "available",
      components: ["t2bce_core", "t2bce_vhci", "applesmc", "fans", "keyboard", "sensors"].map(
        (name) => ({ name, present: true, detail: null }),
      ),
      detail: null,
    },
    oom_kills: { availability: "available", count: 0, detail: null },
    units: { availability: "available", failed: [], detail: null },
    ssd: [
      {
        kernel: "nvme0n1",
        availability: "available",
        percentage_used: 3,
        unsafe_shutdowns: 42,
        detail: null,
      },
    ],
    kiosk: {
      availability: "available",
      browser_running: true,
      browser_user: "console",
      app_host: "factory-gpu.bearded-pompano.ts.net",
      panel: "eDP-1",
      panel_status: "connected",
      panel_dpms: "On",
      backlight: "gmux_backlight",
      backlight_percent: 8.2,
      screen_on: true,
      detail: null,
    },
  };
}

/** UPS and device fixtures for the mock API; device views are captured sandbox snapshots. */
export function siteFixtures(
  outage = false,
  upsRange: UpsRange = "24h",
  deviceRange: DeviceRange = "1h",
  now = Date.now(),
) {
  const current: UpsCurrent | null = outage
    ? null
    : {
        ts_ms: now - 2_000,
        status: "OL",
        flags: ["OL"],
        on_line: true,
        on_battery: false,
        low_battery: false,
        replace_battery: false,
        charge_percent: 100,
        charge_low_percent: 30,
        charge_warning_percent: 20,
        runtime_s: 4_200,
        runtime_low_s: 300,
        load_percent: 24,
        load_w: 144,
        load_nominal_w: 600,
        input_v: 121,
        output_v: 120,
        battery_v: 25.9,
        test_result: "Done and passed",
        model: "CyberPower CP1500PFCLCD",
      };
  const ups: Endpoints["/v1/ups"] = {
    generated_at_ms: now,
    current,
    warnings: outage ? ["UPS collector offline since 14:02"] : [],
  };
  const upsWindow = windows[upsRange];
  const upsHistory: Endpoints["/v1/ups/history"] = outage
    ? []
    : Array.from({ length: upsWindow.buckets }, (_, index) => {
        const dip = index === Math.floor(upsWindow.buckets * 0.6);
        return {
          ts_ms: now - upsWindow.span_ms + (index * upsWindow.span_ms) / upsWindow.buckets,
          sample_count: 4,
          charge_percent: metric(dip ? 86 : 100, dip ? 6 : 0),
          load_w: metric(140 + Math.round(Math.sin(index / 5) * 30), 8),
          input_v: metric(dip ? 0 : 121 + Math.round(Math.sin(index / 7) * 2), 1),
          runtime_s: dip ? 3_300 : 4_200,
        };
      });
  const upsEvents: Endpoints["/v1/ups/events"] = {
    events: outage
      ? []
      : [
          {
            id: 2,
            kind: "on_battery",
            started_ms: now - 0.4 * upsWindow.span_ms,
            ended_ms: now - 0.4 * upsWindow.span_ms + 48_000,
            end_reason: "line_restored",
            min_charge_percent: 86,
            min_runtime_s: 3_300,
            detail: "Input dropped to 0 V",
          },
          {
            id: 1,
            kind: "self_test",
            started_ms: now - 6 * 86_400_000,
            ended_ms: now - 6 * 86_400_000 + 12_000,
            end_reason: "passed",
            min_charge_percent: null,
            min_runtime_s: null,
            detail: "Done and passed",
          },
        ],
    next_before_ms: null,
    next_before_id: null,
  };
  // Milliwatt-hours: a 144 W load over the window, with the GPU share at 121 W.
  const hours = upsWindow.span_ms / 3_600_000;
  const upsEnergy: Endpoints["/v1/ups/energy"] = {
    energy_mwh: Math.round(144 * hours * 1_000),
    gpu_energy_mwh: Math.round(121 * hours * 1_000),
    cost_nano_usd: Math.round(144 * hours * 180_000),
    electricity_rate_micro_usd_per_kwh: 180_000,
    coverage_percent: outage ? 0 : 98.4,
  };
  const upsSettings: Endpoints["/v1/settings/ups"] = {
    battery_installed_ms: now - 400 * 86_400_000,
    electricity_rate_micro_usd_per_kwh: 180_000,
  };
  const devices: DeviceList = {
    generated_at_ms: now,
    devices: [
      {
        device_id: "factory-gpu",
        health: outage ? "unknown" : "healthy",
        href: "/devices/factory-gpu",
        satellite: false,
      },
      {
        device_id: "factory-kvm",
        health: outage ? "unknown" : "healthy",
        href: "/devices/factory-kvm",
        satellite: true,
      },
      {
        device_id: "factory-mac",
        health: outage ? "stale" : "healthy",
        href: "/devices/factory-mac",
        satellite: true,
      },
      {
        device_id: "factory-console",
        health: "healthy",
        href: "/devices/factory-console",
        satellite: true,
      },
    ],
  };
  const snapshot = deviceSnapshot as DeviceView;
  const shifted = shift(snapshot, now - snapshot.generated_at_ms - 5_000);
  const deviceView: DeviceView = {
    ...shifted,
    device: {
      ...shifted.device,
      filesystems: shifted.device.filesystems.map((fs, index) =>
        index === 0
          ? {
              ...fs,
              fill: {
                bytes_per_hour: 1.3e9,
                window_ms: 7_200_000,
                hours_to_full: 910,
                sustained: true,
              },
            }
          : fs,
      ),
    },
    monitoring: outage ? null : hostMonitoring(now),
  };
  // factory-kvm read over SSH; in the outage fixtures it is unreachable (an off satellite).
  const kvmFresh = shift(kvmSnapshot as DeviceView, now - kvmSnapshot.generated_at_ms - 20_000);
  const kvmView: DeviceView = outage
    ? {
        ...kvmFresh,
        warnings: ["kvm: ssh could not connect (exit 255)"],
        device: {
          ...kvmFresh.device,
          cpu: {
            ...kvmFresh.device.cpu,
            utilization: {
              ...kvmFresh.device.cpu.utilization,
              value: null,
              availability: "unsupported",
            },
            temperature: {
              ...kvmFresh.device.cpu.temperature,
              value: null,
              availability: "unsupported",
            },
          },
          memory: {
            ...kvmFresh.device.memory,
            used: { ...kvmFresh.device.memory.used, value: null, availability: "unsupported" },
          },
          health: {
            status: "unknown",
            reasons: [
              {
                status: "unknown",
                metric: "kvm.snapshot",
                threshold: "available",
                value: null,
                detail: "ssh could not connect (exit 255)",
              },
            ],
          },
        },
        kvm: {
          ...kvmFresh.kvm!,
          availability: "unreachable",
          detail: "ssh could not connect (exit 255)",
          health: null,
          last_available_ms: now - 3_600_000,
        },
      }
    : kvmFresh;
  const kvmHistoryView: DeviceHistory = {
    device_id: "factory-kvm",
    range: deviceRange,
    generated_at_ms: now,
    points: [],
    monitoring: [],
    monitoring_since_ms: null,
    kvm: kvmHistory(now, deviceRange),
    kvm_since_ms: now - 86_400_000,
  };
  // factory-mac through the macOS agent; in the outage fixtures its last sample is an hour old.
  const macAt = outage ? now - 3_600_000 : now - 4_000;
  const macBase = shift(snapshot, macAt - snapshot.device.observed_at_ms);
  const macView: DeviceView = {
    generated_at_ms: now,
    warnings: [],
    satellite: true,
    maintenance: null,
    monitoring: null,
    ingest: {
      source: "agent",
      agent_version: "0.2.0",
      session_id: "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
      seq: 4211,
      last_received_at_ms: macAt + 300,
      clock_skew_ms: 120,
      clock_skew_flagged: false,
      dropped_samples: 0,
      identity_conflict: false,
      // Reconnected after a network outage: the backlog is still draining.
      queue: queueReport(macAt, macAt + 300, 12),
    },
    device: {
      ...macBase.device,
      device_id: "factory-mac",
      identity: { ...macBase.device.identity, hostname: "factory-mac", boot_id: "mac-boot" },
      cpu: {
        ...macBase.device.cpu,
        iowait: { ...macBase.device.cpu.iowait, value: null, availability: "unsupported" },
        temperature: {
          ...macBase.device.cpu.temperature,
          value: null,
          availability: "unsupported",
        },
      },
      gpus: [],
      drives: [],
      cooling: {
        temperatures: [],
        fans: [],
        temperatures_availability: "unsupported",
        fans_availability: "unsupported",
      },
      collector: { ...macBase.device.collector, drives: "unsupported", smart: "unsupported" },
      maintenance: {
        ...macBase.device.maintenance,
        // What the agent sends: unsupported carries no readings.
        backup: {
          ...macBase.device.maintenance.backup,
          availability: "unsupported",
          last_success_ms: null,
          last_attempt_ms: null,
        },
        reboot: {
          ...macBase.device.maintenance.reboot,
          availability: "unsupported",
          reboot_required: null,
          consecutive_skips: null,
          alert_due: null,
          last_check_ms: null,
          last_decision: null,
          detail: "macOS restarts are reported in macos.updates",
        },
      },
      filesystems: macBase.device.filesystems.map((fs) => ({
        ...fs,
        id: "/dev/disk3s5\t/System/Volumes/Data",
        source: "/dev/disk3s5",
        mountpoint: "/System/Volumes/Data",
        fstype: "apfs",
        size: { ...fs.size, value: 228 * GIB },
        used: { ...fs.used, value: 134 * GIB },
        used_percent: { ...fs.used_percent, value: 58.8 },
      })),
      macos: macBlock(macAt, 41.2),
    },
  };
  // factory-console through the Linux agent, with its platform block; current in both
  // fixture sets, since the console shows the dashboard.
  const consoleAt = now - 6_000;
  const consoleBase = shift(snapshot, consoleAt - snapshot.device.observed_at_ms);
  const consoleView: DeviceView = {
    generated_at_ms: now,
    warnings: [],
    satellite: true,
    maintenance: null,
    monitoring: null,
    dashboard_refresh: {
      availability: "available",
      last_refresh_ms: now - 9_000,
      tracking_since_ms: now - 86_400_000,
      detail: null,
    },
    ingest: {
      source: "remote",
      agent_version: "0.2.0",
      session_id: "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d",
      seq: 8812,
      last_received_at_ms: consoleAt + 200,
      clock_skew_ms: -40,
      clock_skew_flagged: false,
      dropped_samples: 0,
      identity_conflict: false,
      queue: queueReport(consoleAt, consoleAt + 200, 0),
    },
    device: {
      ...consoleBase.device,
      device_id: "factory-console",
      identity: {
        ...consoleBase.device.identity,
        hostname: "factory-console",
        boot_id: "console-boot",
      },
      gpus: [],
      memory: {
        ...consoleBase.device.memory,
        total: { ...consoleBase.device.memory.total, value: 16 * GIB },
        used: { ...consoleBase.device.memory.used, value: 5.2 * GIB },
        available: { ...consoleBase.device.memory.available, value: 10.8 * GIB },
      },
      cpu: {
        ...consoleBase.device.cpu,
        utilization: { ...consoleBase.device.cpu.utilization, value: 9.5 },
      },
      platform: consolePlatform(consoleAt),
    },
  };
  const deviceWindow = windows[deviceRange];
  const deviceHistory: DeviceHistory = {
    device_id: "factory-gpu",
    range: deviceRange,
    generated_at_ms: now,
    points: outage
      ? []
      : Array.from({ length: deviceWindow.buckets }, (_, index) => ({
          ts_ms: now - deviceWindow.span_ms + (index * deviceWindow.span_ms) / deviceWindow.buckets,
          sample_count: 4,
          cpu_percent: metric(18 + Math.round(Math.sin(index / 6) * 12 + 12), 5),
          cpu_temp_c: metric(52 + Math.round(Math.sin(index / 9) * 6), 2),
          load1: metric(1.2 + Math.sin(index / 6) * 0.8, 0.3),
          memory_used_bytes: metric(21e9 + Math.round(Math.sin(index / 10) * 3e9), 4e8),
          disk_read_bps: metric(4e6 + (index % 7) * 1e6, 1e6),
          disk_write_bps: metric(9e5 + (index % 5) * 2e5, 2e5),
          net_rx_bps: metric(3e6 + Math.round(Math.sin(index / 4) * 2e6 + 2e6), 5e5),
          net_tx_bps: metric(8e5 + (index % 9) * 1e5, 1e5),
        })),
    monitoring: outage ? [] : monitoringHistory(now, deviceRange),
    monitoring_since_ms: outage ? null : now - 86_400_000,
    hourly_since_ms: outage ? null : now - 40 * 86_400_000,
    filesystems_since_ms: outage ? null : now - 12 * 86_400_000,
    filesystems: outage
      ? []
      : [
          { mountpoint: "/", base: 10 },
          { mountpoint: "/var/lib/ollama", base: 46 },
        ].map(({ mountpoint, base }) => ({
          mountpoint,
          points: Array.from({ length: deviceWindow.buckets }, (_, index) => ({
            ts_ms:
              now - deviceWindow.span_ms + (index * deviceWindow.span_ms) / deviceWindow.buckets,
            sample_count: 1,
            used_percent: metric(base + (index * 2) / deviceWindow.buckets, 0),
          })),
        })),
  };
  const macHistoryView: DeviceHistory = {
    device_id: "factory-mac",
    range: deviceRange,
    generated_at_ms: now,
    points: deviceHistory.points,
    monitoring: [],
    monitoring_since_ms: null,
    macos: outage ? [] : macHistory(now, deviceRange),
    macos_since_ms: outage ? null : now - 86_400_000,
    hourly_since_ms: deviceHistory.hourly_since_ms ?? null,
  };
  // Read-only in the mock: the server answers control POSTs with 405, so no action can be confirmed.
  const control: ControlState = {
    login: "synthetic@github",
    actions: [
      {
        action: "test.quick",
        label: "Quick self-test",
        tier: "safe",
        confirm_phrase: "CONFIRM",
        enabled: true,
        disabled_reason: null,
      },
      {
        action: "beeper.mute",
        label: "Mute beeper",
        tier: "safe",
        confirm_phrase: "CONFIRM",
        enabled: true,
        disabled_reason: null,
      },
      {
        action: "input.sensitivity",
        label: "Input sensitivity",
        tier: "settings",
        confirm_phrase: "CONFIRM",
        enabled: true,
        disabled_reason: null,
      },
      {
        action: "ups.delay.start",
        label: "Startup delay",
        tier: "settings",
        confirm_phrase: "CONFIRM",
        enabled: true,
        disabled_reason: null,
      },
      {
        action: "power.cycle",
        label: "Power cycle outlets",
        tier: "power",
        confirm_phrase: "CONFIRM",
        enabled: true,
        disabled_reason: null,
      },
      {
        action: "power.off_stay",
        label: "Shut down and stay off",
        tier: "power",
        confirm_phrase: "CONFIRM",
        enabled: false,
        disabled_reason: "Final shutdown hook overrides stay-off",
      },
    ],
    settings: {
      "input.sensitivity": {
        value: "normal",
        allowed_values: ["low", "normal", "high"],
        ranges: [],
        range_source: "upsd",
      },
      "ups.delay.start": {
        value: "35",
        allowed_values: [],
        ranges: [
          [30, 40],
          [60, 90],
        ],
        range_source: "upsd",
      },
    },
    pending_power_action: null,
    audit: [
      {
        id: 2,
        ts_ms: now - 3 * 86_400_000,
        login: "synthetic@github",
        action: "test.quick",
        value: null,
        result: "ok",
      },
      {
        id: 1,
        ts_ms: now - 9 * 86_400_000,
        login: "synthetic@github",
        action: "input.sensitivity",
        value: "normal",
        result: "ok",
      },
    ],
  };
  return {
    ups,
    upsHistory,
    upsEvents,
    upsEnergy,
    upsSettings,
    devices,
    deviceView,
    deviceHistory,
    kvmView,
    kvmHistory: kvmHistoryView,
    macView,
    macHistory: macHistoryView,
    consoleView,
    consoleHistory: {
      device_id: "factory-console",
      range: deviceRange,
      generated_at_ms: now,
      points: deviceHistory.points,
      monitoring: [],
      monitoring_since_ms: null,
      hourly_since_ms: deviceHistory.hourly_since_ms ?? null,
    } satisfies DeviceHistory,
    control,
  };
}

export type NetworkMode = "healthy" | "degraded" | "down";
const registry = [
  { layer: "lan", target: "gateway", address: "192.168.4.1", probe: "icmp", rtt_ms: 0.4 },
  { layer: "wan", target: "1.1.1.1", address: "1.1.1.1", probe: "icmp", rtt_ms: 9 },
  { layer: "wan", target: "8.8.8.8", address: "8.8.8.8", probe: "icmp", rtt_ms: 11 },
  { layer: "dns", target: "dns", address: "cloudflare.com", probe: "resolve", rtt_ms: 14 },
  {
    layer: "tailnet",
    target: "tailnet",
    address: "100.91.20.11:22",
    probe: "tcp_connect",
    rtt_ms: 4,
  },
] as const;

/**
 * Network fixtures for the mock API. `mode` picks the open episode on the wan layer; closed
 * episodes on every layer sit 6 h, 30 h and 5 d back. Outage means no sample has arrived yet.
 */
export function networkFixtures(
  mode: NetworkMode = "healthy",
  outage = false,
  range: NetworkRange = "24h",
  speedRange: Exclude<NetworkRange, "1h"> = "7d",
  now = Date.now(),
) {
  const episode = (
    id: number,
    link: Pick<NetworkEvent, "state"> & Partial<NetworkEvent>,
    started_ms: number,
    ended_ms: number | null,
  ) =>
    ({
      id,
      started_ms,
      ended_ms,
      end_reason: ended_ms == null ? null : "recovered",
      peak_loss_percent: link.state === "down" ? 100 : 0,
      peak_rtt_us: null,
      peak_mdev_us: null,
      ...link,
    }) as NetworkEvent;
  const link: NetworkLinkState =
    mode === "down"
      ? { state: "down", layer: "wan" }
      : mode === "degraded"
        ? { state: "degraded", layer: "wan", reason: "latency" }
        : { state: "healthy" };
  const open =
    link.state === "healthy"
      ? null
      : episode(
          4,
          { ...link, peak_rtt_us: link.state === "down" ? null : 241_000 },
          now - 180_000,
          null,
        );
  const closed = [
    episode(3, { state: "down", layer: "wan" }, now - 6 * 3_600_000, now - 6 * 3_600_000 + 300_000),
    episode(
      2,
      { state: "degraded", layer: "lan", reason: "loss", peak_loss_percent: 30 },
      now - 30 * 3_600_000,
      now - 30 * 3_600_000 + 1_200_000,
    ),
    {
      ...episode(
        1,
        {
          state: "degraded",
          layer: "dns",
          reason: "latency",
          peak_rtt_us: 312_000,
          peak_mdev_us: 48_000,
        },
        now - 5 * 86_400_000,
        now - 5 * 86_400_000 + 3_600_000,
      ),
      end_reason: "restart",
    } as NetworkEvent,
  ];
  const events = outage ? [] : [...(open ? [open] : []), ...closed];
  const during = (ts_ms: number, layer: string) =>
    events.find(
      (event) =>
        event.state !== "healthy" &&
        event.layer === layer &&
        event.started_ms <= ts_ms &&
        ts_ms <= (event.ended_ms ?? now),
    );
  const reading = (entry: (typeof registry)[number], ts_ms: number, index: number) => {
    const event = during(ts_ms, entry.layer);
    const rtt_ms = entry.rtt_ms * (1 + 0.15 * Math.sin(index / 4 + entry.rtt_ms));
    if (event?.state === "down") return { loss: 100, rtt_ms: null };
    if (event?.state === "degraded" && event.reason === "loss") return { loss: 30, rtt_ms };
    if (event?.state === "degraded") return { loss: 0, rtt_ms: (event.peak_rtt_us ?? 0) / 1000 };
    return { loss: index % 41 === 19 ? 10 : 0, rtt_ms };
  };
  const tick = now - 4_000;
  const status: Endpoints["/v1/network"] = {
    generated_at_ms: now,
    device_id: "factory-gpu",
    state: outage ? { state: "healthy" } : link,
    open_event: open,
    targets: registry.map((entry) => {
      const { loss, rtt_ms } = reading(entry, tick, -1);
      const received = 10 - loss / 10;
      const latest: NetworkSample = {
        ts_ms: tick,
        layer: entry.layer,
        target: entry.target,
        address: entry.address,
        sent: 10,
        received,
        rtt:
          rtt_ms == null
            ? null
            : {
                min_us: Math.round(rtt_ms * 800),
                avg_us: Math.round(rtt_ms * 1000),
                max_us: Math.round(rtt_ms * 1300),
                mdev_us: Math.round(rtt_ms * 90),
              },
      };
      return {
        layer: entry.layer,
        target: entry.target,
        probe: entry.probe,
        latest: outage ? null : latest,
      };
    }),
    latest_speed_test: null,
    warnings: outage ? ["network: ping: connect: Network is unreachable"] : [],
  };
  const window = windows[range];
  const history: Endpoints["/v1/network/history"] = {
    range,
    resolution: range === "1h" || range === "24h" ? "raw" : "hourly",
    series: outage
      ? []
      : registry.map((entry) => ({
          layer: entry.layer,
          target: entry.target,
          points: Array.from({ length: window.buckets }, (_, index) => {
            const ts_ms = Math.round(
              now - window.span_ms + ((index + 1) * window.span_ms) / window.buckets,
            );
            const { loss, rtt_ms } = reading(entry, ts_ms, index);
            return {
              ts_ms,
              sample_count: 4,
              loss_percent: loss,
              latency_ms:
                rtt_ms == null
                  ? { min: null, avg: null, max: null }
                  : { min: rtt_ms * 0.8, avg: rtt_ms, max: rtt_ms * 1.3 },
              jitter_ms: rtt_ms == null ? null : rtt_ms * 0.09,
            };
          }),
        })),
  };
  const count = outage ? 0 : Math.floor(windows[speedRange].span_ms / 10_800_000);
  const tests: NetworkSpeedTest[] = Array.from({ length: count }, (_, index) => {
    const started_ms = now - (count - index) * 10_800_000 + 600_000;
    const failed = index % 9 === 4;
    const timeout = index % 13 === 7;
    const ok = !failed && !timeout;
    return {
      id: 1_000 + index,
      started_ms,
      ended_ms: started_ms + (timeout ? 60_000 : ok ? 11_000 : 400),
      outcome: failed ? "failed" : timeout ? "timeout" : "ok",
      download_bps: ok ? Math.round(930e6 + 12e6 * Math.sin(index)) : null,
      upload_bps: ok ? Math.round(912e6 + 9e6 * Math.cos(index)) : null,
      download_bytes: ok ? 440_000_000 : timeout ? 25_000_000 : 0,
      upload_bytes: ok ? 290_000_000 : 0,
      idle_latency_ms: ok || timeout ? 9.1 : null,
      download_loaded_latency_ms: ok ? 14 + (index % 5) : null,
      upload_loaded_latency_ms: ok ? 19 + (index % 3) : null,
      colo: ok || timeout ? "IAD" : null,
      error: failed ? "HTTP 500 from speed endpoint" : timeout ? "test exceeded 60 s" : null,
    };
  });
  status.latest_speed_test = tests.at(-1) ?? null;
  const speedTests: Endpoints["/v1/network/speed-tests"] = { range: speedRange, tests };
  return { status, history, speedTests, events };
}
