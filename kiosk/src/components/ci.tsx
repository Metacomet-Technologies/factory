import { ArrowUpRight, Workflow } from "lucide-react";
import { useState } from "react";
import type { Resource } from "../api/client";
import type { CiDaily, CiView } from "../api/types";
import type { CiSlot } from "../api/types";
import {
  fallbackChips,
  fleetSentence,
  NO_FLEET,
  passRate,
  runsPerDay,
  waitingJobs,
} from "../lib/ci";
import { ms } from "../lib/format";
import type { Assessment } from "../lib/status";
import { ResourceState } from "./sections";
import { Panel } from "./ui/panel";
import { Stat, StatGrid } from "./ui/stat";
import { StatusBadge, StatusText } from "./ui/status-chip";

type Segment = {
  key: string;
  label: string;
  tone: "ok" | "fail" | "accent" | "muted" | "quiet";
};

const dayWord = (ms: number) =>
  new Date(ms).toLocaleDateString("en-US", { weekday: "short", month: "short", day: "numeric" });

/**
 * Stacked bars, one per hour or day, with the totals in words for screen readers. A week
 * labels each day by its weekday, 24 hours every sixth hour, longer windows every fifth day
 * by its date ("Dec 27"). Every bar keeps the label row, labelled or not, so all of them
 * share one baseline. With `readout`, a line under the bars gives the hovered or focused
 * bar's total and parts, else the window's.
 */
export function StackedBars({
  bars,
  segments,
  hourly = false,
  summary,
  unit,
  readout = false,
}: {
  bars: ({ at: number } & Record<string, number>)[];
  segments: Segment[];
  hourly?: boolean | undefined;
  summary: string;
  /** "runs" or "jobs": what the totals count. */
  unit: string;
  readout?: boolean | undefined;
}) {
  const [active, setActive] = useState<number | null>(null);
  const total = (bar: Record<string, number>) =>
    segments.reduce((sum, s) => sum + (bar[s.key] ?? 0), 0);
  const top = Math.max(1, ...bars.map(total));
  const week = !hourly && bars.length <= 7;
  const label = (ms: number, i: number) =>
    hourly
      ? (bars.length - 1 - i) % 6 === 0
        ? new Date(ms).toLocaleTimeString("en-US", { hour: "numeric" })
        : ""
      : week
        ? new Date(ms).toLocaleDateString("en-US", { weekday: "short" })
        : (bars.length - 1 - i) % 5 === 0
          ? new Date(ms).toLocaleDateString("en-US", { month: "short", day: "numeric" })
          : "";
  const when = (ms: number) =>
    hourly
      ? new Date(ms).toLocaleString("en-US", {
          weekday: "short",
          hour: "numeric",
          minute: "2-digit",
        })
      : dayWord(ms);
  const parts = (bar: Record<string, number>) =>
    segments.map((s) => `${bar[s.key] ?? 0} ${s.label.toLowerCase()}`).join(" · ");
  const describe = (bar: { at: number } & Record<string, number>) =>
    `${when(bar.at)}: ${total(bar)} ${unit} (${parts(bar)})`;
  const sums = Object.fromEntries(
    segments.map((s) => [s.key, bars.reduce((sum, bar) => sum + (bar[s.key] ?? 0), 0)]),
  );
  const shown = active != null ? bars[active] : undefined;
  return (
    <figure className="ci-bars">
      <div
        className="ci-bars-plot"
        role={readout ? "group" : "img"}
        aria-label={`${summary}: ${parts(sums)}`}
      >
        {bars.map((bar, i) => (
          <div
            key={bar.at}
            className="ci-bar"
            title={describe(bar)}
            data-active={active === i || undefined}
            {...(readout
              ? {
                  tabIndex: 0,
                  role: "img",
                  "aria-label": describe(bar),
                  onMouseEnter: () => setActive(i),
                  onMouseLeave: () => setActive(null),
                  onFocus: () => setActive(i),
                  onBlur: () => setActive(null),
                }
              : {})}
          >
            <span className="ci-bar-stack">
              {[...segments].reverse().map((s) => (
                <i
                  key={s.key}
                  data-tone={s.tone}
                  style={{ height: `${(100 * (bar[s.key] ?? 0)) / top}%` }}
                />
              ))}
            </span>
            <span
              className="ci-bar-day"
              data-edge={(!week && i === bars.length - 1) || undefined}
              aria-hidden="true"
            >
              {label(bar.at, i)}
            </span>
          </div>
        ))}
      </div>
      {readout ? (
        <p className="ci-bars-readout">
          {shown
            ? describe(shown)
            : `${total(sums)} ${unit} in ${bars.length} ${hourly ? "hours" : "days"} · hover or tap a bar for its total`}
        </p>
      ) : null}
      <figcaption className="chart-caption">
        {segments.map((s) => (
          <span key={s.key}>
            <i data-tone={s.tone} /> {s.label}
          </span>
        ))}
      </figcaption>
    </figure>
  );
}

const RUN_SEGMENTS: Segment[] = [
  { key: "passed", label: "Passed", tone: "ok" },
  { key: "failed", label: "Failed", tone: "fail" },
  { key: "other", label: "Skipped/cancelled", tone: "quiet" },
];

/** Passed, failed and skipped or cancelled runs per day as stacked bars. */
export function RunsPerDay({
  days,
  readout = false,
}: {
  days: ReturnType<typeof runsPerDay>;
  readout?: boolean;
}) {
  return (
    <StackedBars
      bars={days.map((day) => ({
        at: day.day,
        passed: day.passed,
        failed: day.failed,
        other: day.other,
      }))}
      segments={RUN_SEGMENTS}
      summary={`CI runs per day over ${days.length} days`}
      unit="runs"
      readout={readout}
    />
  );
}

function Dots({ slots }: { slots: CiSlot[] }) {
  return (
    <>
      {slots.map((slot) => (
        <span key={slot.slot} className="ci-slot-dot" data-state={slot.state} aria-hidden="true" />
      ))}
    </>
  );
}

/** The card's runner line: Linux and Mac slot dots with their counts, and the fallback. */
function FleetLine({ view, now }: { view: CiView; now: number }) {
  const fleet = view.fleet ?? NO_FLEET;
  const up = (slots: CiSlot[]) => slots.filter((slot) => slot.state !== "offline").length;
  // The card's short words for the /ci strip's chip: the worst one shows.
  const chip = fallbackChips(view.fallback, now)
    .map((c) => ({
      tone: c.tone,
      word:
        c.tone === "fail"
          ? "Fallback failing"
          : c.tone === "warn"
            ? "Fallback ACTIVE"
            : c.tone === "ok"
              ? "Fallback OK"
              : c.label.replace("status ", ""),
    }))
    .sort((a, b) => (b.tone === "fail" ? 1 : 0) - (a.tone === "fail" ? 1 : 0))[0]!;
  return (
    <p className="ci-card-fleet" aria-label={fleetSentence(view)}>
      {fleet.known ? (
        <>
          <span>
            Linux <Dots slots={fleet.linux} /> {up(fleet.linux)}/{fleet.linux.length}
          </span>
          <span>
            Mac <Dots slots={fleet.mac} /> {up(fleet.mac)}/{fleet.mac.length}
          </span>
        </>
      ) : (
        <span className="muted">Runners unknown</span>
      )}
      <span>
        {chip.tone === "neutral" ? (
          <span className="muted">{chip.word}</span>
        ) : (
          <StatusText tone={chip.tone}>{chip.word}</StatusText>
        )}
      </span>
    </p>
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
            <FleetLine view={view} now={now} />
            <RunsPerDay days={days} />
          </>
        )}
      </Panel>
    </a>
  );
}
