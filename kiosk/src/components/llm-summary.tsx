import { Gauge, RefreshCw, Timer } from "lucide-react";
import type { Resource } from "../api/client";
import type { DeviceView, Health, Usage } from "../api/types";
import { linkState, queueState } from "../lib/devices";
import { count, ms, number, seen } from "../lib/format";
import type { Assessment } from "../lib/status";
import { ResourceState } from "./sections";
import { KeyValue } from "./ui/key-value";
import { Panel } from "./ui/panel";
import { StatusBadge } from "./ui/status-chip";

/** Meter sync and every agent's upload queue, as `syncStatus` judges them. */
export type SyncSummary = Assessment & {
  meter: string;
  agents: string;
  /** `/v1/health` `meter_sync`: the last successful sync and the last attempt's error. */
  syncedAt: number | null;
  error: string | null;
  /** When alert `meter:sync` opened, while it is active: the fallback for older servers. */
  laggingSince: number | null;
  devices: { id: string; view: DeviceView; off: boolean }[];
};

/**
 * Requests in each window the API serves (24 h, 7 days, 30 days): the total, and a bar for
 * the average per day so the windows compare like for like. The API keeps no per-hour or
 * per-day series, so this compares windows instead of drawing a made-up timeline.
 */
export function VolumeCard({
  windows,
  lastRequestMs,
  now,
}: {
  windows: { label: string; days: number; resource: Resource<Usage> }[];
  lastRequestMs: number | null;
  now: number;
}) {
  const values = windows.map((window) => window.resource.data?.totals.requests ?? null);
  const perDay = values.map((value, i) => (value == null ? null : value / windows[i]!.days));
  const top = Math.max(1, ...perDay.map((value) => value ?? 0));
  const loading = windows.some((window) => window.resource.loading && !window.resource.data);
  const error = windows.find((window) => window.resource.error && !window.resource.data);
  const empty = values.every((value) => value === 0);
  return (
    <Panel
      title="Request volume"
      subtitle="Total requests in each window; bars compare the average per day"
      icon={<Timer />}
      className="volume-card"
    >
      {loading || error ? (
        <ResourceState loading={loading} error={error?.resource.error} />
      ) : empty ? (
        <p className="empty trend-empty">
          No LLM requests in this window.
          {lastRequestMs != null ? ` Last request ${seen(lastRequestMs, now)}.` : ""}
        </p>
      ) : (
        <ul
          className="volume-bars"
          aria-label={windows
            .map(
              (window, i) =>
                `${window.label}: ${values[i] ?? "unknown"} requests, ${perDay[i] == null ? "unknown" : number(perDay[i])} per day`,
            )
            .join(", ")}
        >
          {windows.map((window, i) => {
            const value = values[i];
            return (
              <li key={window.label}>
                <span className="volume-label">{window.label}</span>
                <span className="volume-track" aria-hidden="true">
                  <i style={{ width: `${(100 * (perDay[i] ?? 0)) / top}%` }} />
                </span>
                <span className="volume-value">
                  {value == null ? "—" : count(value)}
                  <small>{perDay[i] == null ? "" : `${number(perDay[i])}/day`}</small>
                </span>
              </li>
            );
          })}
        </ul>
      )}
    </Panel>
  );
}

/** Median and p95 latency per model in the chosen range, longest p95 first. */
export function LatencyCard({ usage, range }: { usage: Resource<Usage>; range: string }) {
  const models = (usage.data?.models ?? [])
    .filter((model) => model.requests > 0 && model.p95_latency_ms != null)
    .sort((a, b) => (b.p95_latency_ms ?? 0) - (a.p95_latency_ms ?? 0))
    .slice(0, 6);
  const top = Math.max(1, ...models.map((model) => model.p95_latency_ms ?? 0));
  return (
    <Panel
      title="Latency by model"
      subtitle={`Median and p95 · last ${range} · includes model load`}
      icon={<Gauge />}
      className="latency-card"
    >
      {!usage.data ? (
        <ResourceState resource={usage} />
      ) : models.length === 0 ? (
        <p className="empty trend-empty">No LLM requests in this window.</p>
      ) : (
        <>
          <ul className="latency-bars">
            {models.map((model) => (
              <li key={model.model ?? "non-model"}>
                <span className="volume-label" title={model.model ?? undefined}>
                  {model.model ?? "Non-model requests"}
                </span>
                <span
                  className="latency-track"
                  role="img"
                  aria-label={`${model.model}: median ${ms(model.p50_latency_ms)}, p95 ${ms(model.p95_latency_ms)}`}
                >
                  <i
                    data-look="p95"
                    style={{ width: `${(100 * (model.p95_latency_ms ?? 0)) / top}%` }}
                  />
                  <i
                    data-look="p50"
                    style={{ width: `${(100 * (model.p50_latency_ms ?? 0)) / top}%` }}
                  />
                </span>
                <span className="volume-value">
                  {ms(model.p50_latency_ms)}
                  <small>p95 {ms(model.p95_latency_ms)}</small>
                </span>
              </li>
            ))}
          </ul>
          <p className="series-legend">
            <span>
              <i aria-hidden="true" />
              Median
            </span>
            <span>
              <i data-look="muted" aria-hidden="true" />
              p95
            </span>
          </p>
        </>
      )}
    </Panel>
  );
}

/**
 * Sync details: the meter → factory-api request sync (alert `meter:sync` after 5 min, the
 * rebuild warning, retention) and each remote agent's upload queue.
 */
export function SyncPanel({
  sync,
  health,
  now,
}: {
  sync: SyncSummary;
  health: Health | null | undefined;
  now: number;
}) {
  const retention = health?.retention;
  return (
    <Panel
      title="Sync"
      subtitle="Meter request sync and agent upload queues"
      icon={<RefreshCw />}
      action={<StatusBadge assessment={sync} now={now} subject="Sync" brief />}
    >
      <KeyValue
        rows={[
          [
            "Meter",
            sync.syncedAt != null
              ? `${sync.meter} · last sync ${seen(sync.syncedAt, now)}${
                  sync.error ? ` · last attempt failed: ${sync.error}` : ""
                }`
              : sync.laggingSince != null
                ? `${sync.meter} since ${seen(sync.laggingSince, now)} (alert meter:sync, after 5 min without a sync)`
                : sync.meter,
          ],
          [
            "Retention",
            retention
              ? `${number(retention.pruned_rows_since_start)} rows pruned since start${
                  retention.checked_at_ms ? ` · checked ${seen(retention.checked_at_ms, now)}` : ""
                }${retention.detail ? ` · ${retention.detail}` : ""}`
              : "—",
          ],
          ...sync.devices.map(({ id, view, off }) => {
            const ingest = view.ingest!;
            if (off) return [id, "Off · not counted"] as const;
            const { text } = queueState(ingest, now);
            const queue = ingest.queue;
            const skew = ingest.clock_skew_ms;
            return [
              id,
              [
                `${linkState(view, now)} · last sync ${seen(ingest.last_received_at_ms, now)}`,
                text,
                queue ? `${number(queue.stored_samples)} stored` : null,
                `${number(ingest.dropped_samples)} dropped`,
                skew == null ? null : `clock skew ${skew < 0 ? "−" : "+"}${ms(Math.abs(skew))}`,
              ]
                .filter(Boolean)
                .join(" · "),
            ] as const;
          }),
        ]}
      />
      <p className="muted">
        Meter sync turns Degraded after 5 min without a sync; an agent backlog older than 5 min does
        too.
      </p>
    </Panel>
  );
}
