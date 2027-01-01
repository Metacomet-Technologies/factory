import type { components } from "../api/generated";
import type { Tone } from "../components/ui/status-chip";
import { seen } from "./format";

/**
 * The dashboard's one status vocabulary (spec section b). Every chip, tile and banner item
 * says one of these words with its icon, never color alone. `stale` and `unknown` are the
 * spec's Unknown/stale pair; `off` is a satellite switched off on purpose, which never counts
 * against the banner.
 */
export type Status = "healthy" | "degraded" | "down" | "stale" | "unknown" | "off";

/** A status, why (short, lower case: "disk 88%"), and for stale data when it was last seen. */
export type Assessment = { status: Status; reason?: string | null; seenMs?: number | null };

export const STATUS_WORD: Record<Status, string> = {
  healthy: "Healthy",
  degraded: "Degraded",
  down: "Down",
  stale: "Stale",
  unknown: "Unknown",
  off: "Off",
};

export const STATUS_TONE: Record<Status, Tone> = {
  healthy: "ok",
  degraded: "warn",
  down: "fail",
  stale: "neutral",
  unknown: "neutral",
  off: "neutral",
};

/** Down > Degraded > Unknown/stale > Healthy; Off never raises anything. */
const RANK: Record<Status, number> = {
  down: 4,
  degraded: 3,
  stale: 2,
  unknown: 2,
  healthy: 1,
  off: 0,
};

export const rank = (status: Status) => RANK[status];

/** The worst assessment, the first one listed among equals; Healthy when there are none. */
export function worst(assessments: Assessment[]): Assessment {
  return assessments.reduce<Assessment>(
    (bad, next) => (RANK[next.status] > RANK[bad.status] ? next : bad),
    { status: "healthy" },
  );
}

/**
 * Approved limits (spec section b, Q10): Degraded from the first number, Down from the second.
 * CPU temperature and disk match factory-api's `assess`, so a chip never disagrees with Slack.
 */
export const LIMITS = {
  memory: [85, 95],
  vram: [85, 95],
  disk: [85, 95],
  cpuTemp: [80, 95],
  gpuTemp: [80, 85],
  queue: [3, 10],
} as const satisfies Record<string, readonly [number, number]>;

/** A reading against its limits: under the first is Healthy; a missing reading is Unknown. */
export function band(
  value: number | null | undefined,
  [degraded, down]: readonly [number, number],
): Status {
  if (value == null) return "unknown";
  return value >= down ? "down" : value >= degraded ? "degraded" : "healthy";
}

/** CI pass rate is the one limit where lower is worse: 90% and up Healthy, under 75% Down. */
export function passBand(percent: number): Status {
  return percent >= 90 ? "healthy" : percent >= 75 ? "degraded" : "down";
}

/** GPU utilization is a level, never a health state: high use is normal work. */
export function gpuLevel(percent: number | null | undefined) {
  if (percent == null) return null;
  return percent < 5 ? "Idle" : percent > 90 ? "Busy" : "Active";
}

/** factory-api's host health in the dashboard's words. */
export function hostStatus(health: components["schemas"]["HealthStatus"]): Status {
  switch (health) {
    case "healthy":
      return "healthy";
    case "warning":
      return "degraded";
    case "critical":
      return "down";
    case "stale":
      return "stale";
    default:
      return "unknown";
  }
}

/** "Degraded · disk 88%", "Stale · last seen 4 min ago", "Healthy". */
export function statusText(assessment: Assessment, now: number) {
  const word = STATUS_WORD[assessment.status];
  if (assessment.status === "stale" && assessment.seenMs != null)
    return `${word} · last seen ${seen(assessment.seenMs, now)}`;
  return assessment.reason ? `${word} · ${assessment.reason}` : word;
}
