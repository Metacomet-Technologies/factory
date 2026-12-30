import type { ReactNode } from "react";
import type { DeviceView, KvmFlag, Metric, NetworkSpeedTest, PressureResource } from "../api/types";
import {
  freshenRemote,
  linkState,
  memoryPercent,
  queueState,
  reading,
  type LinkState,
} from "../lib/devices";
import { mbps, number, seen } from "../lib/format";
import { StatusText } from "./ui/status-chip";

/** A label and its value; an empty label gives the value the full line. */
type Row = [label: string, value: ReactNode, title?: string];

const percent = (value: number | null | undefined) => number(value, "%");
/** Whole percent for the dense Host line; the device page keeps the decimals. */
const whole = (value: number | null | undefined) =>
  number(value == null ? null : Math.round(value), "%");
const wholeReading = (metric: Metric) =>
  metric.value != null && metric.unit === "%" ? whole(metric.value) : reading(metric);
const words = (value: string) => value.replaceAll("_", " ");

/** PSI `some` over 10 s: the share of time at least one task waited on the resource. */
const stall = (resource: PressureResource) =>
  resource.some ? percent(resource.some.avg10) : words(resource.availability);

const kvmFlag = (flag: KvmFlag | null | undefined) =>
  flag == null ? "—" : flag.now ? "now" : flag.past ? "since boot" : "no";

/** kvmd's throttled and frequency-capped flags as one phrase: "none", or what is set and when. */
function throttlingText(throttled: KvmFlag | null | undefined, capped: KvmFlag | null | undefined) {
  if (throttled == null && capped == null) return "—";
  const flags: [string, KvmFlag | null | undefined][] = [
    ["throttled", throttled],
    ["capped", capped],
  ];
  const set = flags.flatMap(([name, flag]) =>
    flag?.now || flag?.past ? [`${name} ${kvmFlag(flag)}`] : [],
  );
  return set.length ? set.join(" · ") : "none";
}

/** One line per row; a value that does not fit ends in an ellipsis and keeps its full text in a tooltip. */
function Rows({ rows, muted }: { rows: Row[]; muted: boolean }) {
  return (
    <dl className={muted ? "node-summary muted" : "node-summary"}>
      {rows.map(([label, value, title], index) => (
        <div key={label || index}>
          {label && <dt>{label}</dt>}
          <dd
            className={label ? undefined : "wide"}
            title={title ?? (typeof value === "string" ? value : undefined)}
          >
            {value}
          </dd>
        </div>
      ))}
    </dl>
  );
}

/** Warn only while the reading is current; an offline satellite's last frame stays neutral. */
const warn = (live: boolean, active: boolean, text: string) =>
  live && active ? <StatusText tone="warn">{text}</StatusText> : text;

const freshness: Record<Exclude<LinkState, "live">, string> = {
  waiting: "Waiting for the agent's first sample",
  stale: "Stale",
  offline: "No sample",
};

/**
 * The fleet tile's compact host reading for one device view: what the device page shows
 * in full, cut to the few values that say whether the node is well. Which rows appear
 * follows the blocks the view carries (GPU slots and host monitoring, the console
 * platform block, the macOS block, kvmd), so an older agent shows only what it sends.
 * Missing, unsupported and stale readings say so; nothing is filled in.
 */
export function NodeSummary({
  view: received,
  standby,
  speedTest,
  now,
}: {
  view: DeviceView;
  /** A satellite the fleet sees offline: its last frame shows muted and neutral. */
  standby: boolean;
  speedTest?: NetworkSpeedTest | null | undefined;
  now: number;
}) {
  const remote = received.ingest != null;
  const view = remote ? freshenRemote(received, now) : received;
  const host = view.device;
  const link = remote ? linkState(view, now) : null;
  const kvm = view.kvm ?? null;
  // factory-gpu's views are freshened by the server; kvmd and agents are current only while they answer.
  const live =
    !standby &&
    (link == null || link === "live") &&
    (kvm == null || kvm.availability === "available");
  const memory = whole(memoryPercent(view));
  const cpu = wholeReading(host.cpu.utilization);
  const rows: Row[] = [];
  const gpu = host.gpus[0];
  if (gpu)
    rows.push([
      "GPU",
      `${reading(gpu.utilization)} · ${reading(gpu.temperature)} · ${reading(gpu.memory_used)} of ${reading(gpu.memory_total)}`,
    ]);
  if (kvm) {
    const health = kvm.health;
    rows.push(["Host", `CPU ${cpu} · RAM ${memory}`]);
    rows.push(["Temp", reading(host.cpu.temperature)]);
    const throttling = health?.throttling;
    const capped = throttling?.throttled?.now || throttling?.freq_capped?.now;
    rows.push([
      "Throttling",
      warn(live, !!capped, throttlingText(throttling?.throttled, throttling?.freq_capped)),
    ]);
    rows.push([
      "Undervoltage",
      warn(live, !!throttling?.undervoltage?.now, kvmFlag(throttling?.undervoltage)),
    ]);
  } else {
    const root =
      host.filesystems.find((fs) => fs.mountpoint === "/") ??
      host.filesystems.find((fs) => fs.mountpoint === "/System/Volumes/Data") ??
      host.filesystems[0];
    rows.push([
      "Host",
      `CPU ${cpu} · RAM ${memory}${root ? ` · disk ${wholeReading(root.used_percent)}` : ""}`,
    ]);
  }
  const pressure = view.monitoring?.pressure;
  if (pressure)
    rows.push([
      "Pressure",
      `CPU ${stall(pressure.cpu)} · mem ${stall(pressure.memory)} · I/O ${stall(pressure.io)}`,
      "Pressure stall over 10 s: the share of time tasks waited on CPU, memory or I/O",
    ]);
  if (speedTest !== undefined)
    rows.push([
      "Speed",
      speedTest == null
        ? "none yet"
        : speedTest.outcome === "ok"
          ? `↓ ${mbps(speedTest.download_bps)} · ↑ ${mbps(speedTest.upload_bps)} · ${seen(speedTest.started_ms, now)}`
          : `${speedTest.outcome === "failed" ? "failed" : "timed out"} ${seen(speedTest.started_ms, now)}`,
    ]);
  const platform = host.platform;
  if (platform) {
    const battery = platform.battery;
    rows.push([
      "Battery",
      battery.availability === "available"
        ? `${percent(battery.health_percent)} health · ${number(battery.cycle_count)} cycles`
        : words(battery.availability),
    ]);
    const limit = platform.charge_limit;
    rows.push([
      "Charge",
      limit.availability === "available"
        ? `limit ${percent(limit.percent)}`
        : `limit ${words(limit.availability)}`,
    ]);
    const kiosk = platform.kiosk;
    rows.push([
      "Kiosk",
      kiosk.availability === "available"
        ? warn(
            live,
            kiosk.browser_running === false || kiosk.screen_on === false,
            `browser ${kiosk.browser_running == null ? "—" : kiosk.browser_running ? "running" : "not running"} · screen ${kiosk.screen_on == null ? "—" : kiosk.screen_on ? "on" : "off"}`,
          )
        : words(kiosk.availability),
    ]);
  }
  const mac = host.macos;
  if (mac) {
    const thermal = mac.thermal;
    rows.push([
      "Thermal",
      thermal.availability === "available"
        ? warn(live, !!thermal.level && thermal.level !== "nominal", thermal.level ?? "—")
        : words(thermal.availability),
    ]);
    const runner = mac.runner;
    rows.push([
      "Runner",
      runner.availability === "available"
        ? warn(
            live,
            runner.online === false,
            `${runner.online == null ? "—" : runner.online ? "online" : "offline"} · ${runner.busy == null ? "—" : runner.busy ? "busy" : "idle"}`,
          )
        : words(runner.availability),
    ]);
    if (runner.label) rows.push(["", runner.label]);
  }
  if (remote && !kvm) {
    const queue = queueState(view.ingest!, now);
    // A stale report while the link is live gets its age; otherwise the note below says it.
    rows.push([
      "Queue",
      queue.queue && queue.stale && live
        ? `${queue.text} · as of ${seen(queue.queue.received_at_ms, now)}`
        : queue.text,
    ]);
  }
  const note =
    standby || !live
      ? link && link !== "live"
        ? `${freshness[link]}${link === "waiting" ? "" : ` · last sample ${seen(host.observed_at_ms, now)}`}`
        : kvm && kvm.availability !== "available"
          ? `kvmd ${words(kvm.availability)} · last read ${seen(kvm.last_available_ms, now)}`
          : `Last sample ${seen(host.observed_at_ms, now)}`
      : null;
  return (
    <>
      <Rows rows={rows} muted={!live} />
      {note && <p className="muted node-summary-note">{note}</p>}
    </>
  );
}

/** When the tile has no view to summarize: loading shows nothing, a failed read says so. */
export function NodeSummaryError({ error }: { error: string }) {
  return <p className="muted node-summary-note">Host details unavailable · {error}</p>;
}
