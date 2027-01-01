import type { Resource } from "../api/client";
import type {
  DeviceView,
  Endpoints,
  Gpu,
  GpuFlag,
  GpuSample,
  Health,
  Pricing,
  Usage,
  UpsCurrent,
} from "../api/types";
import type { UpsLabel } from "../components/ups";
import { linkState } from "./devices";
import type { NetworkBadge } from "./network";
import { band, LIMITS, rank, worst, type Assessment, type Status } from "./status";

type Alerts = Endpoints["/v1/alerts"];

/** One line for a GPU advisory flag; flags never page. */
export function gpuFlagText(flag: GpuFlag): string {
  return flag.key === "hw_slowdown"
    ? `GPU hardware slowdown: ${flag.detail.replaceAll("_", " ")}`
    : `GPU ${flag.detail}`;
}

/** A sample this old is no current reading (alert `gpu:unavailable` uses the same age). */
const GPU_SAMPLE_MAX_AGE_MS = 2 * 60_000;
/** Agent backlog older than this means uploads are not keeping up. */
const BACKLOG_MS = 5 * 60_000;

const active = (alerts: Alerts | null | undefined, key: string) =>
  alerts?.active.some((alert) => alert.key === key) ?? false;

/** A section whose read failed and has nothing cached is Unknown; still loading, nothing yet. */
const unread = (resource: Resource<unknown>): Assessment | null =>
  resource.error && !resource.data ? { status: "unknown", reason: "unavailable" } : null;

/**
 * GPU: temperature (80 °C Degraded; Down only while alert `gpu:temperature` holds, which needs
 * 85 °C for 2 min), VRAM (85% / 95%), hardware slowdown flags, and nvidia-smi or a sample older
 * than 2 min as Unknown/stale. Utilization is a level, never a status.
 */
export function gpuStatus(
  gpu: Resource<Gpu>,
  live: GpuSample | null | undefined,
  alerts: Alerts | null | undefined,
  now: number,
): Assessment | null {
  if (gpu.loading && !gpu.data) return null;
  const failed = unread(gpu);
  if (failed) return failed;
  const details = gpu.data?.details;
  if (details?.status.nvidia_smi === "failed")
    return { status: "unknown", reason: "nvidia-smi failing" };
  const sample = live === undefined ? gpu.data?.current : live;
  if (!sample) return { status: "unknown", reason: "no sample" };
  if (now - sample.ts_ms > GPU_SAMPLE_MAX_AGE_MS) return { status: "stale", seenMs: sample.ts_ms };
  const checks: Assessment[] = [];
  const temperature = Math.round(sample.temperature_c);
  if (active(alerts, "gpu:temperature"))
    checks.push({ status: "down", reason: `${temperature} °C` });
  else if (sample.temperature_c >= LIMITS.gpuTemp[0])
    checks.push({ status: "degraded", reason: `${temperature} °C` });
  const vram = sample.memory_total_mib
    ? (100 * sample.memory_used_mib) / sample.memory_total_mib
    : null;
  const vramBand = band(vram, LIMITS.vram);
  if (vramBand === "degraded" || vramBand === "down")
    checks.push({ status: vramBand, reason: `VRAM ${Math.round(vram!)}%` });
  for (const flag of details?.flags ?? [])
    checks.push({ status: "degraded", reason: gpuFlagText(flag).replace(/^GPU /, "") });
  return worst(checks);
}

/** UPS (existing `upsState`): on battery, a battery to replace, a failed self-test or charge
 * at 30% or under is Degraded; low battery is Down; no recent sample is Unknown/stale. */
export function upsStatus(label: UpsLabel, current: UpsCurrent | null | undefined): Assessment {
  switch (label) {
    case "Low battery":
      return { status: "down", reason: "low battery" };
    case "On battery":
      return { status: "degraded", reason: "on battery" };
    case "Replace battery":
      return { status: "degraded", reason: "replace battery" };
    case "No data":
      return current ? { status: "stale", seenMs: current.ts_ms } : { status: "unknown" };
  }
  if (current?.test_result && /fail/i.test(current.test_result))
    return { status: "degraded", reason: "self-test failed" };
  if (current?.charge_percent != null && current.charge_percent <= 30)
    return { status: "degraded", reason: `charge ${Math.round(current.charge_percent)}%` };
  return { status: "healthy" };
}

/** Network: the server's link state, as the /network page shows it. */
export function networkStatus(
  network: Resource<Endpoints["/v1/network"]>,
  badge: NetworkBadge,
): Assessment | null {
  if (network.loading && !network.data) return null;
  const failed = unread(network);
  if (failed) return failed;
  const reason = badge.label.replace(/^(Degraded|Down)( · )?/, "") || null;
  switch (badge.tone) {
    case "ok":
      return { status: "healthy" };
    case "warn":
      return { status: "degraded", reason };
    case "fail":
      return { status: "down", reason };
    default:
      // No target has a sample from the last 90 s (`freshStatus`).
      const newest = Math.max(
        0,
        ...(network.data?.targets ?? []).map((target) => target.latest?.ts_ms ?? 0),
      );
      return newest ? { status: "stale", seenMs: newest } : { status: "unknown" };
  }
}

/** `/v1/health` `meter_sync.state` as the Sync row's sentence and status. */
const METER_SYNC: Record<string, [string, Assessment]> = {
  ok: ["Meter sync OK", { status: "healthy" }],
  lagging: ["Sync lagging", { status: "degraded", reason: "meter sync lagging" }],
  stalled: ["Sync lagging", { status: "degraded", reason: "no meter sync for 5 min" }],
  rebuilding: [
    "Rebuilding request history",
    { status: "degraded", reason: "rebuilding request history" },
  ],
  starting: ["Meter sync starting", { status: "unknown", reason: "no meter sync yet" }],
};

/**
 * Sync: the meter → factory-api request sync, as `/v1/health` reports it, and every live agent's
 * upload queue. A server without `meter_sync` falls back to alert `meter:sync` and the usage
 * warning while request history rebuilds. A satellite that is off is left out; its machine tile
 * already says so.
 */
export function syncStatus(
  health: Resource<Health>,
  alerts: Resource<Alerts>,
  usage: Usage | null | undefined,
  agents: { id: string; view: DeviceView; off: boolean }[],
  now: number,
): Assessment & { meter: string; agents: string } {
  const checks: Assessment[] = [];
  let meter = "Meter sync OK";
  const reported = health.data?.meter_sync as Health["meter_sync"] | undefined;
  const known = reported && METER_SYNC[reported.state];
  if (known) {
    meter = known[0];
    checks.push(known[1]);
  } else if (reported) {
    meter = "Meter sync unknown";
    checks.push({ status: "unknown", reason: "meter sync unknown" });
  } else if (alerts.error && !alerts.data) {
    meter = "Meter sync unknown";
    checks.push({ status: "unknown", reason: "alerts unavailable" });
  } else {
    if (active(alerts.data, "meter:sync")) {
      meter = "Sync lagging";
      checks.push({ status: "degraded", reason: "meter sync lagging" });
    }
    if (usage?.warnings.some((warning) => warning.startsWith("meter: rebuilding"))) {
      meter = "Rebuilding request history";
      checks.push({ status: "degraded", reason: "rebuilding request history" });
    }
  }
  let backlog = 0;
  let stale = 0;
  for (const { id, view, off } of agents) {
    if (off) continue;
    const link = linkState(view, now);
    if (link === "stale" || link === "offline") {
      stale += 1;
      checks.push({ status: "stale", reason: `${id} link stale` });
      continue;
    }
    const queue = view.ingest?.queue;
    if (!queue) continue;
    backlog += queue.backlog_samples;
    if (queue.backlog_samples > 0 && (queue.oldest_backlog_age_ms ?? 0) > BACKLOG_MS)
      checks.push({ status: "degraded", reason: `${id} upload backlog` });
  }
  const live = agents.filter((agent) => !agent.off).length;
  return {
    ...worst(checks),
    meter,
    agents: !live
      ? "no agents online"
      : stale
        ? `${stale} of ${live} agent links stale`
        : `agents synced · ${backlog} backlog`,
  };
}

/** Local LLM: its usage read, and a reference price waiting for confirmation. */
export function llmStatus(usage: Resource<Usage>, pricing: Resource<Pricing>): Assessment | null {
  if (usage.loading && !usage.data) return null;
  const failed = unread(usage);
  if (failed) return failed;
  const pending = pricing.data?.families.filter((family) => family.pending).length ?? 0;
  return pending ? { status: "degraded", reason: "pricing update pending" } : { status: "healthy" };
}

/** One banner entry: a machine or a shared system, where it is explained, and its status. */
export type RollupItem = {
  name: string;
  href: string;
  assessment: Assessment;
  machine: boolean;
};

/**
 * The banner (spec section b, "Rollup"): the worst status of every machine and shared
 * system, Down > Degraded > Unknown/stale > Healthy. An off satellite never counts. The
 * problems are every item that is not Healthy, worst first.
 */
export function rollup(items: RollupItem[]): {
  status: Status;
  headline: string;
  problems: RollupItem[];
} {
  const counted = items.filter((item) => item.assessment.status !== "off");
  const status = worst(counted.map((item) => item.assessment)).status;
  const problems = counted
    .filter((item) => rank(item.assessment.status) > rank("healthy"))
    .sort((a, b) => rank(b.assessment.status) - rank(a.assessment.status));
  const down = problems.filter((item) => item.assessment.status === "down");
  const attention = problems.filter((item) => rank(item.assessment.status) >= rank("degraded"));
  const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
  const headline =
    status === "healthy"
      ? "All systems healthy"
      : status === "down"
        ? down.length === 1
          ? `${down[0]!.name} is down`
          : `${down.length} things are down`
        : status === "degraded"
          ? `${plural(attention.length, "thing needs", "things need")} attention`
          : problems.every((item) => item.machine)
            ? `${plural(problems.length, "machine has", "machines have")} stale data`
            : `${plural(problems.length, "thing has", "things have")} stale data`;
  return { status, headline, problems };
}

/**
 * The sentence under the headline: "All 4 machines healthy · 38 CI runs today · CI 65% pass
 * (7d) · No LLM requests in 24 h". A part whose data has not loaded is left out.
 */
export function insight({
  machines,
  ciRunsToday,
  ciPass,
  requests,
}: {
  machines: Assessment[];
  ciRunsToday: number | null;
  ciPass: number | null;
  requests: number | null;
}): string {
  const parts: string[] = [];
  const counted = machines.filter((machine) => machine.status !== "off");
  const off = machines.length - counted.length;
  if (machines.length) {
    const healthy = counted.filter((machine) => machine.status === "healthy").length;
    parts.push(
      healthy === counted.length
        ? `${counted.length === 1 ? "1 machine" : `All ${counted.length} machines`} healthy${off ? ` (${off} off)` : ""}`
        : `${healthy} of ${counted.length} machines healthy${off ? ` (${off} off)` : ""}`,
    );
  }
  if (ciRunsToday != null) parts.push(`${ciRunsToday} CI run${ciRunsToday === 1 ? "" : "s"} today`);
  if (ciPass != null) parts.push(`CI ${ciPass}% pass (7d)`);
  if (requests != null)
    parts.push(
      requests === 0
        ? "No LLM requests in 24 h"
        : `${requests} LLM request${requests === 1 ? "" : "s"} in 24 h`,
    );
  return parts.join(" · ");
}
