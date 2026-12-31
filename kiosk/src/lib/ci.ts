import type { CiAvailability, CiSection, CiView } from "../api/types";
import type { Tone } from "../components/ui/status-chip";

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

/** The overview tile's and page header's verdict: stuck jobs first, then access. */
export function ciBadge(view: CiView | null | undefined): { tone: Tone; label: string } {
  if (!view) return { tone: "neutral", label: "Unknown" };
  if (view.availability !== "available") return availabilityChip(view.availability);
  const items = view.queue.items ?? [];
  const stuck = items.filter((job) => job.stuck).length;
  if (stuck) return { tone: "fail", label: `${stuck} stuck` };
  const waiting = items.filter((job) => job.status !== "in_progress").length;
  if (waiting) return { tone: "warn", label: `${waiting} queued` };
  const running = items.length - waiting;
  return { tone: "ok", label: running ? `${running} running` : "Idle" };
}
