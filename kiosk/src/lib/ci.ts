import type { CiAvailability, CiQueuedJob, CiRun, CiSection, CiView } from "../api/types";
import type { Tone } from "../components/ui/status-chip";
import { ms } from "./format";
import { band, LIMITS, passBand, worst, type Assessment } from "./status";

/** A section's chip: its availability in words and the tone it reads at. */
export function availabilityChip(availability: CiAvailability | undefined): {
  tone: Tone;
  label: string;
} {
  switch (availability) {
    case "available":
      return { tone: "ok", label: "Live" };
    case "partial":
      return { tone: "warn", label: "Partial access" };
    case "blocked":
      return { tone: "warn", label: "Needs permission" };
    case "rate_limited":
      return { tone: "warn", label: "Rate limited" };
    case "deferred":
      return { tone: "neutral", label: "Deferred" };
    case "not_configured":
      return { tone: "warn", label: "Not configured" };
    case "not_published":
      return { tone: "neutral", label: "Not published" };
    case "stale":
      return { tone: "warn", label: "Stale" };
    case "unsupported":
      return { tone: "neutral", label: "Not installed" };
    case "error":
    case "permission_denied":
      return { tone: "fail", label: "Error" };
    default:
      return { tone: "neutral", label: "Unknown" };
  }
}

/** Where a job ran, in words. */
export const kindLabel: Record<string, string> = {
  self_hosted: "Self-hosted",
  github_hosted: "GitHub-hosted",
  blacksmith: "Blacksmith",
  mixed: "Mixed",
  unknown: "Unknown",
};

/** A routing target, in words. */
export const targetLabel = (target: string | null | undefined) =>
  target == null
    ? "—"
    : target === "github_hosted"
      ? "GitHub-hosted"
      : target === "other"
        ? "Other"
        : target;

/** A run's or job's state: its conclusion once completed, else its status. */
export function runState(
  status: string | null | undefined,
  conclusion: string | null | undefined,
): { tone: Tone; label: string } {
  if (status !== "completed")
    return { tone: "accent", label: (status ?? "unknown").replace("_", " ") };
  switch (conclusion) {
    case "success":
      return { tone: "ok", label: "success" };
    case "failure":
    case "timed_out":
    case "startup_failure":
      return { tone: "fail", label: conclusion.replace("_", " ") };
    case "cancelled":
    case "action_required":
      return { tone: "warn", label: conclusion.replace("_", " ") };
    default:
      return { tone: "neutral", label: conclusion ?? "completed" };
  }
}

/** Every distinct permission the snapshot reports missing, in first-seen order. */
export function missingPermissions(view: CiView): string[] {
  const sections: (CiSection | undefined)[] = [
    view.runners,
    view.groups,
    view.queue,
    view.billing,
    ...view.repos.flatMap((repo) => [
      repo.runs,
      repo.variables,
      repo.actions_permissions,
      repo.runners,
    ]),
  ];
  const seen = new Set<string>();
  for (const section of sections) {
    const missing = section?.missing_permission;
    if (missing) seen.add(missing);
  }
  return [...seen];
}

const DAY_MS = 86_400_000;
/** GitHub-hosted jobs queued longer than this are GitHub's leftovers, not a queue (Q7). */
export const ABANDONED_MS = DAY_MS;
/** The collector runs every 60 s; three missed runs is a stale snapshot. */
export const CI_STALE_MS = 3 * 60_000;
/** Waiting longer than this is Degraded; 15 min with an idle runner is the stuck alert. */
const SLOW_WAIT_MS = 5 * 60_000;
/** Fewer finished runs than this give no pass rate. */
const MIN_FINISHED = 5;

/**
 * Jobs waiting for a runner. A GitHub-hosted job queued over 24 h (one xgenesports job has
 * waited 134 days) is left out, so it never inflates the depth or the oldest wait.
 */
export function waitingJobs(view: CiView): CiQueuedJob[] {
  return (view.queue.items ?? []).filter(
    (job) =>
      job.status !== "in_progress" &&
      !(job.runner_kind === "github_hosted" && job.wait_ms > ABANDONED_MS),
  );
}

const FAILED = new Set(["failure", "timed_out", "startup_failure"]);

/** Local midnight `days - 1` days before `now`'s day: the start of a `days`-day window. */
export function dayStart(now: number, days = 1) {
  const start = new Date(now);
  start.setHours(0, 0, 0, 0);
  start.setDate(start.getDate() - (days - 1));
  return start.getTime();
}

/**
 * Pass rate over the last 7 days of the snapshot's runs (the latest 10 per repository):
 * success ÷ (success + failure); cancelled and skipped runs are left out. Null under 5
 * finished runs.
 */
export function passRate(runs: CiRun[], now: number) {
  let passed = 0;
  let failed = 0;
  for (const run of runs) {
    if (run.status !== "completed" || (run.created_ms ?? 0) < now - 7 * DAY_MS) continue;
    if (run.conclusion === "success") passed += 1;
    else if (FAILED.has(run.conclusion ?? "")) failed += 1;
  }
  const finished = passed + failed;
  return {
    passed,
    failed,
    percent: finished >= MIN_FINISHED ? Math.round((100 * passed) / finished) : null,
  };
}

/** Runs started since local midnight. */
export const runsToday = (runs: CiRun[], now: number) =>
  runs.filter((run) => (run.created_ms ?? 0) >= dayStart(now)).length;

/** Passed and failed runs per local day, oldest first, `days` days ending today. */
export function runsPerDay(runs: CiRun[], now: number, days = 7) {
  const start = dayStart(now, days);
  const out = Array.from({ length: days }, (_, i) => {
    const day = new Date(start);
    day.setDate(day.getDate() + i);
    return { day: day.getTime(), passed: 0, failed: 0 };
  });
  for (const run of runs) {
    const at = run.created_ms ?? 0;
    if (at < start || run.status !== "completed") continue;
    const bucket = out.findLast((entry) => entry.day <= at);
    if (!bucket) continue;
    if (run.conclusion === "success") bucket.passed += 1;
    else if (FAILED.has(run.conclusion ?? "")) bucket.failed += 1;
  }
  return out;
}

/**
 * CI as one status: snapshot freshness and access, stuck jobs, queue depth (3 Degraded, 10
 * Down), the oldest wait (5 min Degraded) and the 7-day pass rate (under 90% Degraded,
 * under 75% Down).
 */
export function ciStatus(view: CiView | null | undefined, now: number): Assessment {
  if (!view) return { status: "unknown" };
  const observed = view.observed_at_ms ?? null;
  if (view.availability === "stale" || (observed != null && now - observed > CI_STALE_MS))
    return { status: "stale", seenMs: observed };
  if (view.availability !== "available")
    return { status: "unknown", reason: availabilityChip(view.availability).label.toLowerCase() };
  const checks: Assessment[] = [];
  const stuck = (view.queue.items ?? []).filter((job) => job.stuck).length;
  if (stuck) checks.push({ status: "down", reason: `${stuck} stuck` });
  const waiting = waitingJobs(view);
  const depth = band(waiting.length, LIMITS.queue);
  if (depth !== "healthy") checks.push({ status: depth, reason: `${waiting.length} queued` });
  const oldest = Math.max(0, ...waiting.map((job) => job.wait_ms));
  if (oldest >= SLOW_WAIT_MS) checks.push({ status: "degraded", reason: `waiting ${ms(oldest)}` });
  const rate = passRate(view.runs, now);
  if (rate.percent != null && rate.percent < 90)
    checks.push({ status: passBand(rate.percent), reason: `${rate.percent}% pass over 7 days` });
  return worst(checks);
}

/** The /ci page header's verdict: stuck jobs first, then access. */
export function ciBadge(view: CiView | null | undefined): { tone: Tone; label: string } {
  if (!view) return { tone: "neutral", label: "Unknown" };
  if (view.availability !== "available") return availabilityChip(view.availability);
  const items = view.queue.items ?? [];
  const stuck = items.filter((job) => job.stuck).length;
  if (stuck) return { tone: "fail", label: `${stuck} stuck` };
  const waiting = waitingJobs(view).length;
  if (waiting) return { tone: "warn", label: `${waiting} queued` };
  const running = items.filter((job) => job.status === "in_progress").length;
  return { tone: "ok", label: running ? `${running} running` : "Idle" };
}
