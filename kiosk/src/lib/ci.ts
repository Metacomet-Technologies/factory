import type {
  CiAvailability,
  CiDaily,
  CiFallback,
  CiFleet,
  CiPlacement,
  CiQueuedJob,
  CiRun,
  CiRunnerRef,
  CiSection,
  CiSlot,
  CiView,
} from "../api/types";
import type { Tone } from "../components/ui/status-chip";
import { ms, seen } from "./format";
import { band, LIMITS, passBand, worst, type Assessment, type Status } from "./status";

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
 * The pass rate over a `/v1/ci/daily` window: success ÷ (success + failure), cancelled and
 * skipped runs left out, from every run `ci.db` holds. Null under 5 finished runs (Unknown).
 */
export function passRate(daily: CiDaily | null | undefined) {
  const passed = daily?.totals.success ?? 0;
  const failed = daily?.totals.failure ?? 0;
  const finished = passed + failed;
  return {
    passed,
    failed,
    percent: daily && finished >= MIN_FINISHED ? Math.round((100 * passed) / finished) : null,
  };
}

/** GitHub-hosted jobs queued over 24 h: left out of the queue, named in the insight. */
export function abandonedJobs(view: CiView): CiQueuedJob[] {
  return (view.queue.items ?? []).filter(
    (job) =>
      job.status !== "in_progress" &&
      job.runner_kind === "github_hosted" &&
      job.wait_ms > ABANDONED_MS,
  );
}

/** Median duration of runs finished in the last `days` days, or null without any. */
export function medianDuration(runs: CiRun[], now: number, days = 7) {
  const durations = runs
    .filter(
      (run) =>
        run.status === "completed" &&
        run.duration_ms != null &&
        (run.created_ms ?? 0) >= now - days * DAY_MS,
    )
    .map((run) => run.duration_ms!)
    .sort((a, b) => a - b);
  if (!durations.length) return null;
  const mid = Math.floor(durations.length / 2);
  return durations.length % 2 ? durations[mid]! : (durations[mid - 1]! + durations[mid]!) / 2;
}

/** A run's result in the status vocabulary: Passed, Failed, Cancelled, Skipped or Running. */
export function runResult(run: Pick<CiRun, "status" | "conclusion">): {
  word: string;
  status: Status;
} {
  if (run.status !== "completed")
    return {
      word: run.status === "queued" || run.status === "waiting" ? "Queued" : "Running",
      status: "unknown",
    };
  if (run.conclusion === "success") return { word: "Passed", status: "healthy" };
  if (FAILED.has(run.conclusion ?? "")) return { word: "Failed", status: "down" };
  if (run.conclusion === "cancelled") return { word: "Cancelled", status: "degraded" };
  if (run.conclusion === "skipped") return { word: "Skipped", status: "off" };
  return { word: (run.conclusion ?? "Completed").replaceAll("_", " "), status: "unknown" };
}

/**
 * The /ci runs sentence under the status strip: "82% pass over 7 days · 1 job queued, oldest
 * 6 min · 1 GitHub-hosted job queued for 134 d, not counted". A part without data is left out.
 */
export function ciInsight(view: CiView, daily: CiDaily | null | undefined): string {
  const parts: string[] = [];
  const rate = passRate(daily);
  parts.push(
    rate.percent == null
      ? "Too few finished runs for a 7-day pass rate"
      : `${rate.percent}% pass over 7 days`,
  );
  const stuck = (view.queue.items ?? []).filter((job) => job.stuck).length;
  const waiting = waitingJobs(view);
  if (stuck) parts.push(`${stuck} job${stuck === 1 ? "" : "s"} stuck`);
  parts.push(
    waiting.length
      ? `${waiting.length} job${waiting.length === 1 ? "" : "s"} queued, oldest ${ms(
          Math.max(...waiting.map((job) => job.wait_ms)),
        )}`
      : "nothing queued",
  );
  const left = abandonedJobs(view);
  if (left.length)
    parts.push(
      `${left.length} GitHub-hosted job${left.length === 1 ? "" : "s"} queued for ${ms(
        Math.max(...left.map((job) => job.wait_ms)),
      )}, not counted`,
    );
  return parts.join(" · ");
}

/** `/v1/ci/daily`'s query for a window, with days split at this browser's local midnight. */
export const dailyQuery = (range: "24h" | "7d" | "30d") =>
  `?range=${range}&utc_offset_minutes=${-new Date().getTimezoneOffset()}`;

/** Runs started since local midnight, finished or not: the daily summary's last day. */
export function runsToday(daily: CiDaily | null | undefined, now: number) {
  const today = daily?.days.at(-1);
  return today && today.day_start_ms >= dayStart(now) ? today.runs + today.unfinished : 0;
}

/**
 * Runs per local day, oldest first: today and the 6 (or 29) days before it. The summary's
 * 168 h (720 h) window also reaches into part of one more day, which the chart leaves out.
 */
export function runsPerDay(daily: CiDaily | null | undefined) {
  const breakdown = new Map((daily?.breakdown ?? []).map((b) => [b.day_start_ms, b]));
  return (daily?.days ?? []).slice(daily?.range === "30d" ? -30 : -7).map((day) => {
    const more = breakdown.get(day.day_start_ms);
    return {
      day: day.day_start_ms,
      passed: day.success,
      failed: day.failure,
      skipped: day.skipped,
      cancelled: day.cancelled,
      unfinished: day.unfinished,
      passRate: day.pass_rate,
      topRepos: more?.top_repos ?? [],
      // An older factory-api sends no breakdown: the tooltip then leaves these lines out.
      jobs: more ? { ours: more.jobs_self_hosted, github: more.jobs_github_hosted } : null,
    };
  });
}

/**
 * A day's tooltip: its full date, then the total, each result, the pass rate, the busiest
 * repositories and where its jobs ran, each as one line.
 */
export function dayDetails(day: ReturnType<typeof runsPerDay>[number]) {
  const finished = day.passed + day.failed + day.skipped + day.cancelled;
  const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;
  const lines = [
    `${plural(finished, "run")}${day.unfinished ? ` · ${day.unfinished} still running` : ""}`,
    `${day.passed} passed · ${day.failed} failed · ${day.skipped} skipped · ${day.cancelled} cancelled`,
    day.passRate != null
      ? `Pass rate ${Math.round(day.passRate)}%`
      : "No pass rate: none passed or failed",
  ];
  if (day.topRepos.length)
    lines.push(`Busiest: ${day.topRepos.map((repo) => `${repo.repo} (${repo.runs})`).join(", ")}`);
  if (day.jobs && day.jobs.ours + day.jobs.github > 0)
    lines.push(`Jobs: ${day.jobs.ours} on our machines · ${day.jobs.github} on GitHub-hosted`);
  return {
    title: new Date(day.day).toLocaleDateString("en-US", {
      weekday: "long",
      month: "long",
      day: "numeric",
      year: "numeric",
    }),
    lines,
  };
}

/** Linux slots short, or no Mac mini online, this long is Degraded (the Slack alerts' 15 min). */
export const SHORT_MS = 15 * 60_000;

/** Slots that can take a job now: idle or busy. */
const up = (slots: CiSlot[]) => slots.filter((slot) => slot.state !== "offline").length;

/** "4 of 4 Linux slots ready", "2 of 2 Mac minis ready", "black Mac on standby". */
export function fleetParts(fleet: CiFleet): { linux: string; mac: string; overflow: string } {
  const black = fleet.overflow[0]?.state ?? "standby";
  return {
    linux: `${up(fleet.linux)} of ${fleet.linux.length} Linux slot${fleet.linux.length === 1 ? "" : "s"} ready`,
    mac: fleet.mac.length
      ? `${up(fleet.mac)} of ${fleet.mac.length} Mac mini${fleet.mac.length === 1 ? "" : "s"} ready`
      : "no Mac mini registered",
    overflow:
      black === "busy"
        ? "black Mac helping out"
        : black === "idle"
          ? "black Mac ready to help"
          : "black Mac on standby",
  };
}

/**
 * The status strip's sentence: "CI runs on your machines: 4 of 4 Linux slots ready, 2 of 2
 * Mac minis ready, black Mac on standby." While the fallback is active the Linux jobs are on
 * GitHub's runners, and it says so first.
 */
export function fleetSentence(view: CiView): string {
  const fleet = view.fleet ?? NO_FLEET;
  if (!fleet.known) return "CI runners unknown: the runner list could not be read.";
  const parts = fleetParts(fleet);
  const lead =
    view.fallback?.state === "active"
      ? "Linux CI is on GitHub's runners for now"
      : "CI runs on your machines";
  return `${lead}: ${parts.linux}, ${parts.mac}, ${parts.overflow}.`;
}

/** The safety net's chip: standing by, ACTIVE since when, or its check failing. */
export function fallbackChips(
  fallback: CiFallback | undefined,
  now: number,
): { tone: Tone; label: string; detail: string }[] {
  if (!fallback)
    return [
      { tone: "neutral", label: "Fallback status unknown", detail: "not reported by this server" },
    ];
  const checked =
    fallback.last_check_at_ms != null ? `checked ${seen(fallback.last_check_at_ms, now)}` : "";
  const chips: { tone: Tone; label: string; detail: string }[] = [];
  if (fallback.state === "active")
    chips.push({
      tone: "warn",
      label: "Fallback ACTIVE: jobs on GitHub runners",
      detail: [
        fallback.last_flip_at_ms != null
          ? `since ${new Date(fallback.last_flip_at_ms).toLocaleString([], {
              month: "short",
              day: "numeric",
              hour: "numeric",
              minute: "2-digit",
            })}`
          : "",
        fallback.switched_to_hosted != null
          ? `${fallback.switched_to_hosted} of ${fallback.managed ?? "?"} repos moved`
          : "",
      ]
        .filter(Boolean)
        .join(" · "),
    });
  if (fallback.check_failing)
    chips.push({
      tone: "fail",
      label: "Fallback check failing",
      detail: fallback.last_check_error ?? (checked ? `last ${checked}` : "never checked"),
    });
  if (!chips.length)
    chips.push(
      fallback.state === "standby"
        ? { tone: "ok", label: "Fallback standing by", detail: checked }
        : fallback.state === "dry_run"
          ? { tone: "neutral", label: "Fallback in dry run", detail: checked }
          : {
              tone: "neutral",
              label: "Fallback status unknown",
              detail: fallback.detail ?? "not read yet",
            },
    );
  return chips;
}

/** The fleet an older factory-api leaves out of `/v1/ci`: nothing known, shown as unknown. */
export const NO_FLEET: CiFleet = {
  known: false,
  linux: [],
  mac: [],
  overflow: [],
  linux_online: 0,
  linux_busy: 0,
  mac_online: 0,
  mac_busy: 0,
  stale_registrations: 0,
  linux_short_since_ms: null,
  mac_none_since_ms: null,
};

/** A slot's state in words: "Idle", "Busy", "Offline", "Standby". */
export const slotWord: Record<string, string> = {
  busy: "Busy",
  idle: "Idle",
  offline: "Offline",
  standby: "Standby",
};

/** Where a repository runs, in words. */
export const runsOnLabel: Record<string, string> = {
  our_linux: "Our Linux",
  our_mac: "Our Mac",
  ours: "Our machines",
  github: "GitHub",
  mixed: "Mixed",
  unknown: "—",
};

/** A placement target in words. */
const targetWord: Record<string, string> = {
  linux: "our Linux",
  mac: "our Mac",
  github: "GitHub",
  other: "other",
};

/** "ci on our Linux · deploy on GitHub" for a Mixed repository; empty otherwise. */
export function placementDetail(placement: CiPlacement): string {
  if (placement.runs_on !== "mixed") return "";
  const by = new Map<string, string[]>();
  for (const part of placement.parts) {
    const word = targetWord[part.target] ?? part.target;
    by.set(word, [...(by.get(word) ?? []), part.job ?? "?"]);
  }
  return [...by]
    .map(([word, jobs]) => `${[...new Set(jobs)].slice(0, 3).join(", ")} on ${word}`)
    .join(" · ");
}

/** The runner a job used, as the machine Devon knows: "factory-gpu slot 2", "mac-mini". */
export function runnerWord(runner: CiRunnerRef): string {
  if (runner.host === "factory-linux")
    return runner.slot ? `factory-gpu slot ${runner.slot}` : "factory-gpu";
  if (runner.host) return runner.slot ?? runner.host;
  if (runner.kind === "github_hosted") return "GitHub";
  if (runner.kind === "blacksmith") return "Blacksmith";
  return runner.name ?? "unknown";
}

/**
 * CI as one status: snapshot freshness and access, stuck jobs, queue depth (3 Degraded, 10
 * Down), the oldest wait (5 min Degraded), the 7-day pass rate (under 90% Degraded, under
 * 75% Down), and the alerts' runner conditions: Linux slots short or no Mac mini online for
 * 15 min, the fallback active or its check failing (each Degraded). black-mac never counts.
 */
export function ciStatus(
  view: CiView | null | undefined,
  now: number,
  daily: CiDaily | null | undefined,
): Assessment {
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
  // Runner and fallback problems come before the pass rate: the first of equal rank is the
  // reason the banner shows, and these are the ones to act on.
  const fleet = view.fleet;
  const long = (since: number | null | undefined) => since != null && now - since >= SHORT_MS;
  if (fleet?.known && long(fleet.linux_short_since_ms))
    checks.push({
      status: "degraded",
      reason: `${fleet.linux_online} of ${fleet.linux.length} Linux slots`,
    });
  if (fleet?.known && long(fleet.mac_none_since_ms))
    checks.push({ status: "degraded", reason: "no Mac mini online" });
  if (view.fallback?.state === "active")
    checks.push({ status: "degraded", reason: "fallback active" });
  if (view.fallback?.check_failing)
    checks.push({ status: "degraded", reason: "fallback check failing" });
  const rate = passRate(daily);
  if (rate.percent != null && rate.percent < 90)
    checks.push({ status: passBand(rate.percent), reason: `${rate.percent}% pass over 7 days` });
  return worst(checks);
}
