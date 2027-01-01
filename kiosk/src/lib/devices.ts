import type { DeviceHistory, DeviceList, DeviceView, Fleet, Metric } from "../api/types";
import { ms, number, seen } from "./format";
import type { SeriesPoint } from "./series";
import { band, hostStatus, LIMITS, worst, type Assessment } from "./status";

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

/** Human-readable metric: bytes become GiB/MiB, rates MB/s, seconds a duration; null is an em dash, never 0. */
export function metricText(metric: Metric | undefined) {
  if (metric?.value == null) return "—";
  const { value, unit } = metric;
  switch (unit) {
    case "bytes":
      return value >= GIB ? number(value / GIB, "GiB") : number(value / MIB, "MiB");
    case "B/s":
      return value >= 1e6 ? number(value / 1e6, "MB/s") : number(value / 1e3, "kB/s");
    case "s":
      return ms(value * 1000);
    case "load":
    case "count":
    case "metric":
      return number(value);
    default:
      return number(value, unit);
  }
}

/** Device history as chart points: CPU %, and memory as a share of `memoryTotal`. A missing
 * bucket stays null, so the chart draws a gap, never a zero. */
/**
 * The disk chart: used % of the fullest three mounts, fullest first by their latest reading,
 * merged on their sample times. A mount without a reading at a time is a gap there.
 */
export function filesystemTrend(filesystems: DeviceHistory["filesystems"]) {
  const latest = (points: { used_percent: { avg?: number | null } }[]) =>
    points.findLast((point) => point.used_percent.avg != null)?.used_percent.avg ?? -1;
  const mounts = (filesystems ?? [])
    .filter((fs) => fs.points.some((point) => point.used_percent.avg != null))
    .sort((a, b) => latest(b.points) - latest(a.points))
    .slice(0, 3);
  const byTime = new Map<number, SeriesPoint>();
  mounts.forEach((fs, index) => {
    for (const point of fs.points) {
      const row: SeriesPoint = byTime.get(point.ts_ms) ?? { ts_ms: point.ts_ms };
      row[`fs${index}`] = point.used_percent.avg ?? null;
      byTime.set(point.ts_ms, row);
    }
  });
  const keys = mounts.map((_, index) => `fs${index}`);
  const points = [...byTime.values()]
    .sort((a, b) => a.ts_ms - b.ts_ms)
    .map((row) => {
      for (const key of keys) row[key] ??= null;
      return row;
    });
  return {
    mounts: mounts.map((fs, index) => ({ key: `fs${index}`, mountpoint: fs.mountpoint })),
    points,
    sinceMs: points[0]?.ts_ms ?? null,
  };
}

export function chartPoints(points: DeviceHistory["points"], memoryTotal: number | null = null) {
  return points.map((point) => ({
    ts_ms: point.ts_ms,
    cpu: point.cpu_percent.avg ?? null,
    memory:
      point.memory_used_bytes.avg != null && memoryTotal
        ? (100 * point.memory_used_bytes.avg) / memoryTotal
        : null,
  }));
}

/** Server thresholds for remote devices: stale after 45 s; 2 min matches the telemetry alert. */
export const REMOTE_STALE_MS = 45_000;
export const REMOTE_OFFLINE_MS = 120_000;
export const WAITING_FOR_FIRST_SAMPLE = "waiting for first sample";

export type LinkState = "waiting" | "live" | "stale" | "offline";

/**
 * Agent link for a remote device, recomputed every second from the server's receive time
 * (transport age) and the sample's own time (collection age). A live link says nothing
 * about whether each metric is healthy.
 */
export function linkState(view: DeviceView, now: number): LinkState {
  const received = view.ingest?.last_received_at_ms;
  if (received == null || view.warnings.includes(WAITING_FOR_FIRST_SAMPLE)) return "waiting";
  const transport = now - received;
  if (transport > REMOTE_OFFLINE_MS) return "offline";
  if (transport > REMOTE_STALE_MS || now - view.device.observed_at_ms > REMOTE_STALE_MS)
    return "stale";
  return "live";
}

type HealthStatus = DeviceView["device"]["health"]["status"];

/** devices.rs: slow inventory is stale once older than twice its 300 s interval. */
export const SLOW_STALE_MS = 600_000;

const RANK: Record<HealthStatus, number> = {
  critical: 4,
  warning: 3,
  stale: 2,
  unknown: 1,
  healthy: 0,
};

/** Reasons `assess_within` derives from freshness and presence; recomputed here as of `now`. */
const DERIVED = new Set([
  "collector.fast",
  "ingest.transport",
  "cpu.utilization",
  "memory.total",
  "filesystem.size",
]);

/**
 * A remote view as of `now`, following factory-api's `freshen_within` for remote
 * devices: fast readings expire after 45 s of collection or transport age, CPU
 * temperature and filesystems after slow inventory is older than 600000 ms, and health
 * is reassessed from the remaining reasons. Critical and warning findings whose
 * readings are still valid (SMART, spare, media, or fresh slow values) are kept, so a
 * cached frame (for example a push while GETs fail) never shows expired readings as
 * current and never hides a server finding. Transport state stays in `linkState`.
 */
export function freshenRemote(view: DeviceView, now: number): DeviceView {
  if (linkState(view, now) === "waiting") return view;
  const host = view.device;
  const received = view.ingest?.last_received_at_ms;
  const quiet = received != null && now - received > REMOTE_STALE_MS ? now - received : null;
  const fastStale = now - host.observed_at_ms > REMOTE_STALE_MS || quiet != null;
  const lastSlow = host.collector.last_slow_ms;
  const slowStale = lastSlow == null || now - lastSlow > SLOW_STALE_MS;
  if (!fastStale && !slowStale) return view;
  const expire =
    (detail: string) =>
    (metric: Metric): Metric =>
      metric.availability === "available"
        ? { ...metric, value: null, availability: "stale", detail }
        : metric;
  let { cpu, memory, disk_io, network, filesystems } = host;
  if (fastStale) {
    const fast = expire(`last sample at ${host.observed_at_ms}`);
    cpu = {
      ...cpu,
      utilization: fast(cpu.utilization),
      iowait: fast(cpu.iowait),
      load1: fast(cpu.load1),
      load5: fast(cpu.load5),
      load15: fast(cpu.load15),
    };
    memory = {
      ...memory,
      total: fast(memory.total),
      available: fast(memory.available),
      used: fast(memory.used),
    };
    disk_io = { read: fast(disk_io.read), write: fast(disk_io.write) };
    network = { rx: fast(network.rx), tx: fast(network.tx) };
  }
  if (slowStale) {
    const slow = expire("slow inventory is older than twice its interval");
    cpu = { ...cpu, temperature: slow(cpu.temperature) };
    filesystems = filesystems.map((fs) => ({
      ...fs,
      size: slow(fs.size),
      used: slow(fs.used),
      used_percent: slow(fs.used_percent),
      inodes_used_percent: slow(fs.inodes_used_percent),
    }));
  }
  // Findings from expired slow readings go; everything else the server found stays.
  const reasons = host.health.reasons.filter(
    (reason) =>
      !DERIVED.has(reason.metric) &&
      !(
        slowStale &&
        (reason.metric === "cpu.temperature" || reason.metric.startsWith("filesystem."))
      ),
  );
  const add = (
    status: HealthStatus,
    metric: string,
    threshold: string,
    value: number | null,
    detail: string,
  ) => reasons.push({ status, metric, threshold, value, detail });
  const lastFast = host.collector.last_fast_ms;
  if (!host.collector.fast_ok || (lastFast != null && now - lastFast > REMOTE_STALE_MS))
    add(
      "stale",
      "collector.fast",
      "45 s",
      lastFast == null ? null : now - lastFast,
      host.collector.fast_ok ? "latest fast sample is older than 45 s" : "device collector failed",
    );
  if (cpu.utilization.availability !== "available")
    add(
      "unknown",
      "cpu.utilization",
      "present",
      null,
      cpu.utilization.detail ?? "CPU utilization is missing",
    );
  if (memory.total.availability !== "available")
    add("unknown", "memory.total", "present", null, "memory total is missing");
  if (!filesystems.some((fs) => fs.size.availability === "available"))
    add("unknown", "filesystem.size", "present", null, "filesystem capacity is missing");
  if (quiet != null)
    add(
      "stale",
      "ingest.transport",
      "45 s",
      quiet,
      `no sample received for ${Math.floor(quiet / 1000)} s`,
    );
  reasons.sort((a, b) => RANK[b.status] - RANK[a.status] || a.metric.localeCompare(b.metric));
  return {
    ...view,
    device: {
      ...host,
      cpu,
      memory,
      disk_io,
      network,
      filesystems,
      health: { status: reasons[0]?.status ?? "healthy", reasons },
    },
  };
}

export const DEVICE_ID = /^[a-z0-9][a-z0-9-]{0,62}$/;

type Ingest = NonNullable<DeviceView["ingest"]>;
export type QueueReport = NonNullable<Ingest["queue"]>;

/** A reading, or why there is none: availability words, never a made-up value. */
export function reading(metric: Metric | undefined) {
  if (!metric) return "—";
  const { value, unit } = metric;
  if (value != null)
    return unit === "C"
      ? number(value, "°C")
      : unit === "MiB"
        ? number(value / 1024, "GiB")
        : metricText(metric);
  return metric.availability === "available" ? "—" : metric.availability.replaceAll("_", " ");
}

/** Used share of total memory, as a percentage reading; null while either is missing. */
export function memoryPercent(view: DeviceView) {
  const { used, total } = view.device.memory;
  return used.value != null && total.value ? (100 * used.value) / total.value : null;
}

/**
 * The agent's queue, as the dashboard states it. Null `ingest.queue` is never an empty
 * queue: before any upload it is unknown, after one it means the agent does not report.
 * `stale` is true once the report is older than 45 s: nothing has got through since.
 */
export function queueState(ingest: Ingest, now: number) {
  const queue = ingest.queue ?? null;
  if (!queue)
    return {
      queue,
      stale: false,
      text:
        ingest.last_received_at_ms == null
          ? "No upload since factory-api started"
          : "Not reported by this agent",
    };
  const stale = now - queue.received_at_ms > REMOTE_STALE_MS;
  const backlog =
    queue.backlog_samples === 0
      ? "Nothing unsent"
      : `${number(queue.backlog_samples)} unsent · oldest ${ms(queue.oldest_backlog_age_ms)}`;
  return { queue, stale, text: backlog };
}

type FleetNode = Fleet["nodes"][number];
type HealthReason = DeviceView["device"]["health"]["reasons"][number];

/** factory-gpu's own collector samples every 15 s: stale after two missed samples. */
export const LOCAL_STALE_MS = 30_000;
/** kvmd is read every 60 s over SSH: stale after three missed reads. */
export const KVM_STALE_MS = 180_000;
/** A node unreachable this long is Down (alert `node:<name>`); shorter, Degraded. */
export const NODE_DOWN_MS = 5 * 60_000;
/** factory-gpu services whose failure takes the dashboard and metering down with them. */
const CORE_SERVICES = new Set(["factory-api", "meter-http"]);

/** A server health reason in a chip's few words: "disk 88%", "CPU 82 °C". */
function reasonText(reason: HealthReason | undefined) {
  if (!reason) return null;
  if (reason.value != null && reason.metric.startsWith("filesystem."))
    return `${reason.metric.endsWith(".inodes") ? "inodes" : "disk"} ${Math.round(reason.value)}%`;
  if (reason.value != null && reason.metric === "cpu.temperature")
    return `CPU ${Math.round(reason.value)} °C`;
  return reason.detail;
}

/** Whole percent of a reading, or null. */
const whole = (value: number | null | undefined) => (value == null ? null : Math.round(value));

/** The filesystem a machine's tile reports: root, else the macOS data volume, else the first. */
export function mainFilesystem(view: DeviceView) {
  const filesystems = view.device.filesystems;
  return (
    filesystems.find((fs) => fs.mountpoint === "/") ??
    filesystems.find((fs) => fs.mountpoint === "/System/Volumes/Data") ??
    filesystems[0]
  );
}

/**
 * One status for a machine (spec section b): the worst of reachability, freshness, the
 * server's host health and the client-side limits (memory, macOS data volume and memory
 * pressure, PiKVM throttling, the console's kiosk). A satellite the fleet sees offline is
 * Off. Stale readings are never Healthy, and their values are not judged.
 */
export function machineStatus({
  node,
  health,
  view: received,
  error,
  now,
}: {
  node?: FleetNode | undefined;
  /** `/v1/devices` health, for a machine whose own view has not loaded. */
  health?: DeviceList["devices"][number]["health"] | undefined;
  view?: DeviceView | null | undefined;
  error?: string | undefined;
  now: number;
}): Assessment {
  if (node?.satellite && !node.online) return { status: "off", seenMs: node.last_seen_ms ?? null };
  const checks: Assessment[] = [];
  if (node && !node.online) {
    const away = node.last_seen_ms == null ? null : now - node.last_seen_ms;
    checks.push(
      away != null && away < NODE_DOWN_MS
        ? { status: "degraded", reason: `offline ${ms(away)}` }
        : { status: "down", reason: away == null ? "offline" : `offline ${ms(away)}` },
    );
  }
  for (const service of node?.services ?? [])
    if (!service.ok)
      checks.push({
        status:
          node?.name === "factory-gpu" && CORE_SERVICES.has(service.name) ? "down" : "degraded",
        reason: `${service.name} failing`,
      });
  if (!received) {
    checks.push(
      health && health !== "healthy"
        ? { status: hostStatus(health) }
        : { status: health ? "healthy" : "unknown", reason: error ? "no reading" : null },
    );
    return worst(checks);
  }
  const remote = received.ingest != null;
  const view = remote ? freshenRemote(received, now) : received;
  const host = view.device;
  const kvm = view.kvm ?? null;
  let stale: Assessment | null = null;
  if (remote) {
    const link = linkState(received, now);
    if (link === "waiting") checks.push({ status: "unknown", reason: "waiting for first sample" });
    else if (link !== "live")
      stale = {
        status: "stale",
        seenMs: Math.min(received.ingest!.last_received_at_ms ?? now, host.observed_at_ms),
      };
  } else if (kvm) {
    const last = kvm.last_available_ms ?? host.observed_at_ms;
    if (kvm.availability !== "available" || now - last > KVM_STALE_MS)
      stale = { status: "stale", seenMs: last };
  } else if (now - host.observed_at_ms > LOCAL_STALE_MS)
    stale = { status: "stale", seenMs: host.observed_at_ms };
  if (stale) checks.push(stale);
  const server = hostStatus(host.health.status);
  // Stale and unknown findings are the freshness checks above, said once with "last seen".
  const finding = host.health.reasons.find((reason) => {
    const status = hostStatus(reason.status);
    return status === "degraded" || status === "down";
  });
  if (finding) checks.push({ status: hostStatus(finding.status), reason: reasonText(finding) });
  else if (!stale && (server === "stale" || server === "unknown"))
    checks.push(
      server === "stale"
        ? { status: "stale", seenMs: host.observed_at_ms }
        : { status: "unknown", reason: reasonText(host.health.reasons[0]) },
    );
  if (stale) return worst(checks);
  const memory = memoryPercent(view);
  const memoryBand = band(memory, LIMITS.memory);
  if (memoryBand === "degraded" || memoryBand === "down")
    checks.push({ status: memoryBand, reason: `memory ${whole(memory)}%` });
  const mac = host.macos;
  if (mac) {
    const free = mac.data_volume.free_percent;
    if (mac.data_volume.availability === "available" && free != null && free < 15)
      checks.push({ status: free < 3 ? "down" : "degraded", reason: `disk ${whole(free)}% free` });
    const pressure = mac.memory_pressure.level;
    if (mac.memory_pressure.availability === "available" && pressure && pressure !== "normal")
      checks.push({ status: "degraded", reason: `memory pressure ${pressure}` });
  }
  const throttling = kvm?.health?.throttling;
  if (throttling?.undervoltage?.now) checks.push({ status: "degraded", reason: "undervoltage" });
  if (throttling?.throttled?.now || throttling?.freq_capped?.now)
    checks.push({ status: "degraded", reason: "throttling" });
  const kiosk = host.platform?.kiosk;
  if (kiosk?.availability === "available") {
    if (kiosk.browser_running === false)
      checks.push({ status: "degraded", reason: "kiosk browser not running" });
    else if (kiosk.screen_on === false) checks.push({ status: "degraded", reason: "screen off" });
  }
  return worst(checks);
}

/**
 * The tile's one reading line, as label and value pairs: CPU and RAM, then the PiKVM's
 * temperature, the console's kiosk when it is not running, or the main disk.
 */
export function machineReading(received: DeviceView, now: number): [string, string][] {
  const view = received.ingest != null ? freshenRemote(received, now) : received;
  const host = view.device;
  const percent = (value: number | null | undefined) =>
    value == null ? "—" : `${Math.round(value)}%`;
  const parts: [string, string][] = [
    ["CPU", percent(host.cpu.utilization.value)],
    ["RAM", percent(memoryPercent(view))],
  ];
  const kiosk = host.platform?.kiosk;
  if (view.kvm) parts.push(["", reading(host.cpu.temperature)]);
  else if (kiosk?.availability === "available" && kiosk.browser_running === false)
    parts.push(["kiosk", "not running"]);
  else {
    const disk = mainFilesystem(view);
    if (disk) parts.push(["disk", percent(disk.used_percent.value)]);
  }
  return parts;
}

/** The fullest filesystem with a reading: the disk a machine's page reports. */
export function fullestFilesystem(view: DeviceView) {
  return view.device.filesystems.reduce<DeviceView["device"]["filesystems"][number] | undefined>(
    (fullest, fs) =>
      fs.used_percent.value != null &&
      (fullest?.used_percent.value == null || fs.used_percent.value > fullest.used_percent.value)
        ? fs
        : fullest,
    undefined,
  );
}

/** A reading in whole units, or null. */
const round = (value: number | null | undefined) => (value == null ? null : Math.round(value));

/**
 * The sentence under a machine page's title, after its status: what matters on that machine,
 * in its own words. factory-gpu: uptime, GPU temperature, disk, services. The Mac: runner,
 * free disk, thermal level, last sync. The PiKVM: temperature, throttling, the last kvmd read.
 * The console: kiosk, battery health, CPU package temperature. A part without a reading is
 * left out, never guessed.
 */
export function machineInsight({
  view: received,
  services,
  gpuTemp,
  now,
}: {
  view: DeviceView;
  services?: { ok: boolean }[] | undefined;
  gpuTemp?: number | null | undefined;
  now: number;
}): string[] {
  const view = received.ingest != null ? freshenRemote(received, now) : received;
  const host = view.device;
  const parts: string[] = [];
  const kvm = view.kvm;
  if (kvm) {
    const temp = round(kvm.health?.cpu_temp_c ?? host.cpu.temperature.value);
    if (temp != null) parts.push(`CPU ${temp} °C`);
    const throttling = kvm.health?.throttling;
    if (throttling) {
      const flags = [
        throttling.undervoltage?.now && "undervoltage",
        throttling.throttled?.now && "throttled",
        throttling.freq_capped?.now && "frequency capped",
      ].filter(Boolean);
      parts.push(flags.length ? flags.join(", ") : "no throttling");
    }
    const read = kvm.last_available_ms ?? kvm.observed_at_ms;
    if (read != null) parts.push(`kvmd read ${seen(read, now)}`);
    return parts;
  }
  const mac = host.macos;
  const platform = host.platform;
  if (mac) {
    const runner = mac.runner;
    if (runner.availability === "available" && runner.online != null)
      parts.push(
        runner.online ? `runner online and ${runner.busy ? "busy" : "idle"}` : "runner offline",
      );
    const free = round(mac.data_volume.free_percent);
    if (mac.data_volume.availability === "available" && free != null)
      parts.push(`disk ${free}% free`);
    if (mac.thermal.availability === "available" && mac.thermal.level)
      parts.push(`thermal ${mac.thermal.level.toLowerCase()}`);
  } else if (platform) {
    const kiosk = platform.kiosk;
    if (kiosk.availability === "available" && kiosk.browser_running != null)
      parts.push(
        kiosk.browser_running
          ? `kiosk browser running, screen ${kiosk.screen_on === false ? "off" : kiosk.screen_on ? "on" : "unknown"}`
          : "kiosk browser not running",
      );
    const health = round(platform.battery.health_percent);
    if (platform.battery.availability === "available" && health != null)
      parts.push(`battery ${health}% health`);
    const temp = round(platform.cpu_package.value ?? host.cpu.temperature.value);
    if (temp != null) parts.push(`CPU ${temp} °C`);
  } else {
    const uptime = host.identity.uptime.value;
    if (uptime != null) parts.push(`up ${metricText(host.identity.uptime)}`);
    const temp = round(gpuTemp);
    if (temp != null) parts.push(`GPU ${temp} °C`);
    const disk = fullestFilesystem(view);
    const used = round(disk?.used_percent.value);
    if (used != null) parts.push(`disk ${used}% used`);
    if (services?.length)
      parts.push(`${services.filter((s) => s.ok).length} of ${services.length} services OK`);
  }
  const synced = view.ingest?.last_received_at_ms;
  if (synced != null) parts.push(`last sync ${seen(synced, now)}`);
  return parts;
}
