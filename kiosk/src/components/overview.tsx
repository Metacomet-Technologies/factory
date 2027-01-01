import { Fragment, useMemo, type CSSProperties, type ReactNode } from "react";
import { Activity, ArrowUpRight, BellRing, Globe, Plug, RefreshCw, Server } from "lucide-react";
import type { Resource } from "../api/client";
import type {
  DeviceHistory,
  DeviceView,
  Endpoints,
  NetworkStatus,
  Pricing,
  Usage,
  UpsCurrent,
} from "../api/types";
import { machineReading } from "../lib/devices";
import { count, mbps, number, seen, usd } from "../lib/format";
import { layerNow } from "../lib/network";
import { rank, STATUS_TONE, type Assessment, type Status } from "../lib/status";
import { ResourceState, Warnings } from "./sections";
import { runtime, type UpsLabel } from "./ups";
import { Panel } from "./ui/panel";
import { Stat, StatGrid } from "./ui/stat";
import { StatusBadge, StatusChip, StatusIcon } from "./ui/status-chip";

/** One machine tile: its status, current view, 24 h history and when it was last heard from. */
export type Machine = {
  id: string;
  href: string | null;
  assessment: Assessment;
  view: DeviceView | null;
  history: DeviceHistory | null;
  /** The newest sample time, for "seen now" / "last seen 4 min ago". */
  seenMs: number | null;
};

type SparkPoint = { ts: number; value: number | null };

/**
 * 24 h CPU sparkline: one teal line, broken wherever a bucket is missing or two buckets are
 * more than two intervals apart (a gap is never drawn as zero), with the last point in the
 * machine's status color. The text summary is what screen readers get.
 */
function Sparkline({ points, status }: { points: SparkPoint[]; status: Status }) {
  const values = points.flatMap((point) => (point.value == null ? [] : [point.value]));
  if (values.length === 0)
    return <p className="machine-spark machine-spark-empty muted">No CPU history yet.</p>;
  const start = points[0]!.ts;
  const span = Math.max(1, points[points.length - 1]!.ts - start);
  const steps = points.slice(1).map((point, i) => point.ts - points[i]!.ts);
  const interval = Math.min(...steps.filter((step) => step > 0), Infinity);
  // A quiet machine still shows its shape; 5% keeps idle noise from filling the box.
  const top = Math.max(5, ...values) * 1.1;
  const x = (ts: number) => (100 * (ts - start)) / span;
  const y = (value: number) => 30 - (28 * value) / top;
  let d = "";
  let previous: SparkPoint | null = null;
  for (const point of points) {
    if (point.value == null) {
      previous = null;
      continue;
    }
    const joined = previous && point.ts - previous.ts <= 2 * interval;
    d += `${joined ? "L" : "M"}${x(point.ts).toFixed(2)} ${y(point.value).toFixed(2)}`;
    if (!joined) d += `h0.01`;
    previous = point;
  }
  const last = points.findLast((point) => point.value != null)!;
  const average = values.reduce((sum, value) => sum + value, 0) / values.length;
  const peak = Math.max(...values);
  return (
    <div
      className="machine-spark"
      role="img"
      aria-label={`CPU 24 h: average ${Math.round(average)}%, peak ${Math.round(peak)}%`}
    >
      <svg viewBox="0 0 100 32" preserveAspectRatio="none" aria-hidden="true">
        <path d={d} />
      </svg>
      <span
        className="machine-spark-dot"
        data-tone={STATUS_TONE[status]}
        style={
          {
            left: `${x(last.ts)}%`,
            top: `${(100 * y(last.value!)) / 32}%`,
          } as CSSProperties
        }
        aria-hidden="true"
      />
    </div>
  );
}

function MachineTile({ machine, now }: { machine: Machine; now: number }) {
  const { id, href, assessment, view, history } = machine;
  const points = useMemo(
    () =>
      (history?.points ?? []).map((point) => ({
        ts: point.ts_ms,
        value: point.cpu_percent.avg ?? null,
      })),
    [history],
  );
  const reading = view ? machineReading(view, now) : null;
  const age = machine.seenMs == null ? null : now - machine.seenMs;
  const seenText =
    assessment.status === "off"
      ? (assessment.seenMs ?? machine.seenMs) == null
        ? "off"
        : `off · last seen ${seen(assessment.seenMs ?? machine.seenMs, now)}`
      : assessment.status === "stale"
        ? `last seen ${seen(assessment.seenMs ?? machine.seenMs, now)}`
        : age == null
          ? "not seen yet"
          : age < 60_000
            ? "seen now"
            : `seen ${seen(machine.seenMs, now)}`;
  const tone =
    assessment.status === "down" ? "fail" : assessment.status === "degraded" ? "warn" : undefined;
  const body = (
    <>
      <div className="machine-head">
        <h3 className="machine-name">
          <span>{id}</span>
          {href && <ArrowUpRight aria-hidden="true" size={14} className="tile-link-hint" />}
        </h3>
        <StatusBadge assessment={assessment} now={now} brief />
      </div>
      <p
        className={
          rank(assessment.status) === rank("stale") || assessment.status === "off"
            ? "machine-reading muted"
            : "machine-reading"
        }
      >
        {reading
          ? reading.map(([label, value], i) => (
              <Fragment key={label || i}>
                {i > 0 && " · "}
                {label && `${label} `}
                <b>{value}</b>
              </Fragment>
            ))
          : "No reading yet"}
      </p>
      <Sparkline points={points} status={assessment.status} />
      <p className="machine-meta">
        <span>CPU · 24 h</span>
        <span>{seenText}</span>
      </p>
    </>
  );
  return href ? (
    <a href={href} className="tile machine-tile" data-tone={tone}>
      {body}
    </a>
  ) : (
    <article className="tile machine-tile" data-tone={tone}>
      {body}
    </article>
  );
}

/** The four machines as tiles: two across on phones, four across from 768 px. */
export function MachinesSection({
  machines,
  loading,
  error,
  now,
  index,
}: {
  machines: Machine[];
  loading: boolean;
  error: string | null;
  now: number;
  index?: number;
}) {
  const counted = machines.filter((machine) => machine.assessment.status !== "off");
  const healthy = counted.filter((machine) => machine.assessment.status === "healthy").length;
  return (
    <Panel
      title="Machines"
      subtitle={
        machines.length
          ? `${healthy} of ${counted.length} healthy${counted.length < machines.length ? ` · ${machines.length - counted.length} off` : ""} · tap a machine for details`
          : "Hosts in the fleet"
      }
      icon={<Server />}
      className="machines"
      index={index}
    >
      <ResourceState
        loading={loading && machines.length === 0}
        error={machines.length ? null : error}
        empty={!loading && !error && machines.length === 0 ? "No machines configured." : undefined}
      />
      {/* The tiles keep their last reading; reachability could not be refreshed. */}
      {machines.length > 0 && error && <Warnings warnings={[`Couldn't refresh · ${error}`]} />}
      {machines.length > 0 && (
        <div className="machine-grid">
          {machines.map((machine) => (
            <MachineTile key={machine.id} machine={machine} now={now} />
          ))}
        </div>
      )}
    </Panel>
  );
}

/** Local LLM requests: the last 24 h and 7 days, spend avoided, and its status. Links to /llm. */
export function RequestsSection({
  day,
  week,
  pricing,
  assessment,
  now,
  index,
}: {
  day: Resource<Usage>;
  week: Resource<Usage>;
  pricing: Resource<Pricing>;
  assessment: Assessment | null;
  now: number;
  index?: number;
}) {
  const avoided = week.data?.spend_avoided.reduce((sum, family) => sum + family.usd, 0);
  const warnings = [...(day.data?.warnings ?? []), ...(pricing.data?.warnings ?? [])];
  return (
    <a
      href="/llm"
      className="panel-link requests-card"
      aria-label="Requests: Local LLM usage, pricing and model details"
    >
      <Panel
        title={
          <>
            Requests
            {assessment && <StatusBadge assessment={assessment} now={now} brief />}
          </>
        }
        aria-label="Requests"
        subtitle="Local LLM · last 24 h and 7 days"
        icon={<Activity />}
        index={index}
        action={<ArrowUpRight aria-hidden="true" size={14} className="tile-link-hint" />}
      >
        <ResourceState resource={day} />
        {day.data && (
          <>
            <StatGrid columns={3}>
              <Stat label="Last 24 h" value={day.data.totals.requests} format={count} />
              <Stat label="7 days" value={week.data?.totals.requests ?? null} format={count} />
              <Stat label="Avoided · 7 d" value={avoided ?? null} format={usd} />
            </StatGrid>
            {day.data.totals.requests === 0 && (
              <p className="empty">No LLM requests in this window.</p>
            )}
          </>
        )}
        <Warnings warnings={warnings} reserve />
      </Panel>
    </a>
  );
}

/** One shared system as a row: icon, name, one sentence, and its status word. */
function SystemRow({
  icon,
  name,
  detail,
  href,
  assessment,
  now,
}: {
  icon: ReactNode;
  name: string;
  detail: string;
  href?: string | undefined;
  assessment: Assessment | null;
  now: number;
}) {
  const body = (
    <>
      <span className="insight-icon" aria-hidden="true">
        {icon}
      </span>
      <span className="insight-text">
        <b>{name}</b> <span className="muted">{detail}</span>
      </span>
      {assessment && <StatusBadge assessment={assessment} now={now} brief />}
      {/* Rows without a page keep the arrow's slot, so every chip lines up. */}
      <ArrowUpRight
        aria-hidden="true"
        size={14}
        className="tile-link-hint"
        visibility={href ? undefined : "hidden"}
      />
    </>
  );
  return (
    <li>
      {href ? (
        <a href={href} className="insight-row">
          {body}
        </a>
      ) : (
        <div className="insight-row">{body}</div>
      )}
    </li>
  );
}

/** UPS, Network and Sync, one row each. UPS and Network link to their pages. */
export function SystemsSection({
  ups,
  network,
  sync,
  now,
  index,
}: {
  ups: { label: UpsLabel; current: UpsCurrent | null | undefined; assessment: Assessment };
  network: {
    status: NetworkStatus | null | undefined;
    label: string;
    assessment: Assessment | null;
  };
  sync: { meter: string; agents: string; assessment: Assessment };
  now: number;
  index?: number;
}) {
  const current = ups.label === "No data" ? null : ups.current;
  const test = network.status?.latest_speed_test;
  const wan = layerNow(network.status?.targets ?? [], "wan");
  const networkDetail = [
    network.status ? network.label : "No network data",
    test?.outcome === "ok" ? `${mbps(test.download_bps)} down` : null,
    wan.latency != null ? `WAN ${number(wan.latency, "ms")}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Panel
      title="Shared systems"
      subtitle="Power, network and sync"
      icon={<Plug />}
      className="systems"
      index={index}
    >
      <ul className="insight-rows">
        <SystemRow
          icon={<Plug />}
          name="UPS"
          href="/ups"
          detail={
            current
              ? `${ups.label === "Online" ? "On line" : ups.label} · ${number(current.charge_percent)}% charge · ${runtime(current.runtime_s)} runtime`
              : "No UPS data"
          }
          assessment={ups.assessment}
          now={now}
        />
        <SystemRow
          icon={<Globe />}
          name="Network"
          href="/network"
          detail={networkDetail}
          assessment={network.assessment}
          now={now}
        />
        <SystemRow
          icon={<RefreshCw />}
          name="Sync"
          detail={`${sync.meter} · ${sync.agents}`}
          assessment={sync.assessment}
          now={now}
        />
      </ul>
    </Panel>
  );
}

type Alert = Endpoints["/v1/alerts"]["active"][number];
type Cleared = Endpoints["/v1/alerts"]["recent"][number];

const DAY_MS = 86_400_000;
const severityStatus: Record<Alert["severity"], Status> = {
  critical: "down",
  warning: "degraded",
  info: "unknown",
};

/** "node:factory-mac" → factory-mac, "devices:factory-console:telemetry" → factory-console. */
function alertSubject(key: string) {
  const [source, subject] = key.split(":");
  if ((source === "node" || source === "devices") && subject) return subject;
  if (source === "service" && subject) return subject.split("/")[0]!;
  return source ? source.charAt(0).toUpperCase() + source.slice(1) : key;
}

const clock = (ms: number) =>
  new Date(ms).toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit" });

/** Alerts open now and those cleared in the last 24 h, newest first, as Slack saw them. */
export function EventsSection({
  alerts,
  now,
  index,
}: {
  alerts: Resource<Endpoints["/v1/alerts"]>;
  now: number;
  index?: number;
}) {
  const events: { at: number; alert: Alert | Cleared; open: boolean }[] = [
    ...(alerts.data?.active ?? []).map((alert) => ({ at: alert.opened_at_ms, alert, open: true })),
    ...(alerts.data?.recent ?? [])
      .filter((alert) => alert.cleared_at_ms >= now - DAY_MS)
      .map((alert) => ({ at: alert.cleared_at_ms, alert, open: false })),
  ].sort((a, b) => b.at - a.at);
  return (
    <Panel
      title="Recent events"
      subtitle="Alerts opened and cleared · 24 h"
      icon={<BellRing />}
      className="events"
      index={index}
    >
      <ResourceState
        resource={alerts}
        empty={alerts.data && events.length === 0 ? "No alerts in the last 24 h." : undefined}
      />
      {events.length > 0 && (
        <ul className="events-list" aria-label="Recent alerts" tabIndex={0}>
          {events.map(({ at, alert, open }) => (
            <li key={`${alert.key}-${alert.opened_at_ms}`} className="insight-row">
              <span className="insight-text">
                <b>{alertSubject(alert.key)}</b>{" "}
                <span className="muted">
                  {alert.summary} ·{" "}
                  {open
                    ? `open since ${clock(alert.opened_at_ms)}`
                    : `${clock(alert.opened_at_ms)}, cleared ${clock(at)}`}
                </span>
              </span>
              {open ? (
                alert.severity === "info" ? (
                  <StatusChip tone="neutral" icon={false}>
                    Notice
                  </StatusChip>
                ) : (
                  <StatusBadge
                    assessment={{ status: severityStatus[alert.severity] }}
                    now={now}
                    brief
                  />
                )
              ) : (
                <StatusChip tone="ok" icon={false}>
                  <StatusIcon status="healthy" />
                  Recovered
                </StatusChip>
              )}
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}
