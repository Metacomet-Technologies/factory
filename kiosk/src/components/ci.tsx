import { ArrowUpRight, Workflow } from "lucide-react";
import type { Resource } from "../api/client";
import type { CiDaily, CiView } from "../api/types";
import { passRate, runsPerDay, waitingJobs } from "../lib/ci";
import { ms } from "../lib/format";
import type { Assessment } from "../lib/status";
import { ResourceState } from "./sections";
import { Panel } from "./ui/panel";
import { Stat, StatGrid } from "./ui/stat";
import { StatusBadge } from "./ui/status-chip";

/** Passed and failed runs per day as stacked bars, with the counts in words for screen readers.
 * A week labels each day by its weekday; longer windows label every fifth day by its date. */
export function RunsPerDay({ days }: { days: ReturnType<typeof runsPerDay> }) {
  const top = Math.max(1, ...days.map((day) => day.passed + day.failed));
  const week = days.length <= 7;
  const label = (ms: number, i: number) =>
    week
      ? new Date(ms).toLocaleDateString("en-US", { weekday: "narrow" })
      : (days.length - 1 - i) % 5 === 0
        ? String(new Date(ms).getDate())
        : "";
  const passed = days.reduce((sum, day) => sum + day.passed, 0);
  const failed = days.reduce((sum, day) => sum + day.failed, 0);
  return (
    <figure className="ci-bars">
      <div
        className="ci-bars-plot"
        role="img"
        aria-label={`CI runs per day over ${days.length} days: ${passed} passed, ${failed} failed`}
      >
        {days.map((day, i) => (
          <div
            key={day.day}
            className="ci-bar"
            title={`${new Date(day.day).toLocaleDateString()}: ${day.passed} passed · ${day.failed} failed`}
          >
            <span className="ci-bar-stack">
              <i data-tone="fail" style={{ height: `${(100 * day.failed) / top}%` }} />
              <i data-tone="ok" style={{ height: `${(100 * day.passed) / top}%` }} />
            </span>
            <span className="ci-bar-day" aria-hidden="true">
              {label(day.day, i)}
            </span>
          </div>
        ))}
      </div>
      <figcaption className="chart-caption">
        <span>
          <i data-tone="ok" /> Passed
        </span>
        <span>
          <i data-tone="fail" /> Failed
        </span>
      </figcaption>
    </figure>
  );
}

/**
 * Overview card: CI's status, the 7-day pass rate and runs per day from `/v1/ci/daily` (every
 * run ci.db holds), and what is waiting for a runner from the snapshot. Links to /ci.
 */
export function CiSection({
  resource,
  daily,
  assessment,
  now,
  index,
}: {
  resource: Resource<CiView>;
  daily: CiDaily | null;
  assessment: Assessment | null;
  now: number;
  index?: number;
}) {
  const view = resource.data;
  const rate = view ? passRate(daily) : null;
  const waiting = view ? waitingJobs(view) : [];
  const oldest = Math.max(0, ...waiting.map((job) => job.wait_ms));
  const days = runsPerDay(daily);
  return (
    <a href="/ci" className="panel-link ci-card" aria-label="CI runners, queue and runs">
      <Panel
        title={
          <>
            CI
            {assessment && <StatusBadge assessment={assessment} now={now} brief />}
          </>
        }
        aria-label="CI"
        subtitle="Runs per day · 7 days"
        icon={<Workflow />}
        index={index}
        tone={assessment?.status === "down" ? "fail" : undefined}
        action={<ArrowUpRight aria-hidden="true" size={14} className="tile-link-hint" />}
      >
        <ResourceState resource={resource} />
        {view && rate && (
          <>
            <StatGrid columns={2}>
              <Stat
                label="Pass rate · 7 d"
                value={rate.percent}
                format={(n) => (n == null ? "—" : `${Math.round(n)}%`)}
                note={`${rate.passed} passed · ${rate.failed} failed`}
              />
              <Stat
                label="Queue"
                value={waiting.length}
                note={waiting.length ? `oldest waiting ${ms(oldest)}` : "nothing waiting"}
              />
            </StatGrid>
            <RunsPerDay days={days} />
          </>
        )}
      </Panel>
    </a>
  );
}
