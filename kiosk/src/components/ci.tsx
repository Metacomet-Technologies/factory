import { ArrowUpRight, Workflow } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import type { Resource } from "../api/client";
import type { CiDaily, CiView } from "../api/types";
import type { CiSlot } from "../api/types";
import {
  dayDetails,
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

/** A bar's tooltip: a heading and one line per fact. */
export type BarDetails = { title: string; lines: string[] };

/**
 * A day bar's label, under every bar: "Fri 1" in a week; in longer windows the day of the
 * month ("27"), with the month on the first bar and on each 1st ("Jan 1").
 */
function dayLabel(ms: number, i: number, week: boolean) {
  const date = new Date(ms);
  if (week) return `${date.toLocaleDateString("en-US", { weekday: "short" })} ${date.getDate()}`;
  return i === 0 || date.getDate() === 1
    ? date.toLocaleDateString("en-US", { month: "short", day: "numeric" })
    : String(date.getDate());
}

/**
 * Stacked bars, one per hour or day, with the totals in words for screen readers. Every day
 * bar is labelled (a week "Fri 1", longer windows "27" turned upright to fit), 24 hours
 * every sixth hour. Every bar keeps the label row, labelled or not, so all of them share one
 * baseline. `interactive` bars show a tooltip on hover, tap or focus: one tab stop, the
 * arrow keys, Home and End move between bars and Escape closes it. `details` fills the
 * tooltip; by default it gives the bar's total and parts.
 */
export function StackedBars({
  bars,
  segments,
  hourly = false,
  summary,
  unit,
  interactive = false,
  details,
}: {
  bars: ({ at: number } & Record<string, number>)[];
  segments: Segment[];
  hourly?: boolean | undefined;
  summary: string;
  /** "runs" or "jobs": what the totals count. */
  unit: string;
  interactive?: boolean | undefined;
  details?: ((index: number) => BarDetails) | undefined;
}) {
  const [active, setActive] = useState<number | null>(null);
  const focused = useRef<number | null>(null);
  const plot = useRef<HTMLDivElement>(null);
  const tip = useRef<HTMLDivElement>(null);
  const total = (bar: Record<string, number>) =>
    segments.reduce((sum, s) => sum + (bar[s.key] ?? 0), 0);
  const top = Math.max(1, ...bars.map(total));
  const week = !hourly && bars.length <= 7;
  const dense = !hourly && !week;
  const label = (ms: number, i: number) =>
    hourly
      ? (bars.length - 1 - i) % 6 === 0
        ? new Date(ms).toLocaleTimeString("en-US", { hour: "numeric" })
        : ""
      : dayLabel(ms, i, week);
  const parts = (bar: Record<string, number>) =>
    segments.map((s) => `${bar[s.key] ?? 0} ${s.label.toLowerCase()}`).join(" · ");
  const about = (i: number): BarDetails => {
    if (details) return details(i);
    const bar = bars[i]!;
    return {
      title: hourly
        ? new Date(bar.at).toLocaleString("en-US", {
            weekday: "long",
            hour: "numeric",
            minute: "2-digit",
          })
        : new Date(bar.at).toLocaleDateString("en-US", {
            weekday: "long",
            month: "long",
            day: "numeric",
          }),
      lines: [`${total(bar)} ${unit}`, parts(bar)],
    };
  };
  const sums = Object.fromEntries(
    segments.map((s) => [s.key, bars.reduce((sum, bar) => sum + (bar[s.key] ?? 0), 0)]),
  );
  const stop = active ?? bars.length - 1;
  const move = (to: number) =>
    plot.current
      ?.querySelectorAll<HTMLElement>(".ci-bar")
      [Math.max(0, Math.min(bars.length - 1, to))]?.focus();
  const keys = (event: React.KeyboardEvent, i: number) => {
    const to = {
      ArrowLeft: i - 1,
      ArrowRight: i + 1,
      Home: 0,
      End: bars.length - 1,
    }[event.key];
    if (to != null) {
      event.preventDefault();
      move(to);
    } else if (event.key === "Escape") setActive(null);
    else if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      setActive(active === i ? null : i);
    }
  };
  const shown = active != null && bars[active] ? about(active) : null;
  const n = Math.max(1, bars.length);
  // Centred over its bar, but never past either edge of the chart.
  useLayoutEffect(() => {
    const tipBox = tip.current;
    const frame = tipBox?.parentElement;
    if (!tipBox || !frame || active == null) return;
    const width = frame.clientWidth;
    const centre = ((active + 0.5) / n) * width;
    const left = Math.max(0, Math.min(width - tipBox.offsetWidth, centre - tipBox.offsetWidth / 2));
    tipBox.style.left = `${left}px`;
  }, [active, n]);
  return (
    <figure className="ci-bars">
      <div className="ci-bars-frame">
        <div
          ref={plot}
          className="ci-bars-plot"
          data-dense={dense || undefined}
          role={interactive ? "group" : "img"}
          aria-label={`${summary}: ${parts(sums)}`}
        >
          {bars.map((bar, i) => {
            const words = interactive ? about(i) : null;
            return (
              <div
                key={bar.at}
                className="ci-bar"
                data-active={active === i || undefined}
                {...(words
                  ? {
                      tabIndex: i === stop ? 0 : -1,
                      role: "img",
                      "aria-label": `${words.title}: ${words.lines.join(". ")}`,
                      onMouseEnter: () => setActive(i),
                      onMouseLeave: () => setActive(focused.current),
                      onClick: () => setActive(i),
                      onFocus: () => {
                        focused.current = i;
                        setActive(i);
                      },
                      onBlur: () => {
                        focused.current = null;
                        setActive(null);
                      },
                      onKeyDown: (event: React.KeyboardEvent) => keys(event, i),
                    }
                  : {
                      title: `${about(i).title}: ${about(i).lines.join(" · ")}`,
                    })}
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
                <span className="ci-bar-day" aria-hidden="true">
                  <span>{label(bar.at, i)}</span>
                </span>
              </div>
            );
          })}
        </div>
        {shown ? (
          <div ref={tip} className="ci-bars-tip" aria-hidden="true">
            <strong>{shown.title}</strong>
            {shown.lines.map((line) => (
              <span key={line}>{line}</span>
            ))}
          </div>
        ) : null}
      </div>
      {interactive ? (
        <p className="ci-bars-readout">
          {`${total(sums)} ${unit} in ${bars.length} ${hourly ? "hours" : "days"} · hover, tap or use the arrow keys for one ${hourly ? "hour" : "day"}`}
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

/**
 * Passed, failed and skipped or cancelled runs per day as stacked bars. On /ci each day's
 * tooltip gives its date, results, pass rate, busiest repositories and where jobs ran.
 */
export function RunsPerDay({
  days,
  interactive = false,
}: {
  days: ReturnType<typeof runsPerDay>;
  interactive?: boolean;
}) {
  return (
    <StackedBars
      bars={days.map((day) => ({
        at: day.day,
        passed: day.passed,
        failed: day.failed,
        other: day.skipped + day.cancelled,
      }))}
      segments={RUN_SEGMENTS}
      summary={`CI runs per day over ${days.length} days`}
      unit="runs"
      interactive={interactive}
      details={(i) => dayDetails(days[i]!)}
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
