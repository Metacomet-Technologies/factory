import { lazy, Suspense, useState, type ReactNode } from "react";
import { AlertTriangle, Radio } from "lucide-react";
import type { Resource } from "../api/client";
import type { LiveState } from "../api/stream";
import type { Gpu, GpuSample, GpuRange } from "../api/types";
import { count, ms, number, time, withMonth } from "../lib/format";
import { gpuLevel, type Assessment } from "../lib/status";
import { Panel } from "./ui/panel";
import { Stat, StatGrid } from "./ui/stat";
import { StatusBadge } from "./ui/status-chip";
import { RangeToggle } from "./ui/range-toggle";
import { Alert, AlertDescription, AlertTitle } from "./ui/alert";
import { Skeleton } from "./ui/skeleton";

const GpuChart = lazy(() => import("./gpu-chart"));

type ResourceStateProps = {
  empty?: string | undefined;
  /** Alert title; defaults to "Unable to load this section". */
  title?: string | undefined;
  /** What happens next, after the message. Defaults to the automatic refresh; null omits it. */
  retry?: string | null | undefined;
} & (
  | { resource: Resource<unknown> }
  /** For state that is not a `Resource`: the device view, paged events, lazy chunks. */
  | { loading: boolean; error: string | null | undefined }
);

/** The only loading, error and empty UI for a section: skeletons, a destructive Alert, or text. */
export function ResourceState(props: ResourceStateProps) {
  const { loading, error } = "resource" in props ? props.resource : props;
  if (loading)
    return (
      <div aria-label="Loading section" className="loading">
        <Skeleton className="h-8 w-2/3" />
        <Skeleton className="h-20 w-full" />
        <Skeleton className="h-4 w-1/2" />
      </div>
    );
  if (error)
    return (
      <Alert variant="destructive">
        <AlertTriangle />
        <AlertTitle>{props.title ?? "Unable to load this section"}</AlertTitle>
        <AlertDescription>
          {/* The server's message stays verbatim in its own element. */}
          <span data-slot="resource-error">{error}</span>
          {/[.!?]$/.test(error) ? "" : "."}
          {props.retry === null ? null : ` ${props.retry ?? "Retrying on the next refresh."}`}
        </AlertDescription>
      </Alert>
    );
  return props.empty ? <p className="empty">{props.empty}</p> : null;
}
/**
 * Section warnings. `reserve` is for live overview cards: the list sits in one fixed box, so a
 * warning appearing, wrapping or clearing never resizes the card; longer text scrolls inside
 * it, and the card's details page lists every warning in full.
 */
export function Warnings({ warnings, reserve = false }: { warnings: string[]; reserve?: boolean }) {
  const list = warnings.length ? (
    <ul className="warnings">
      {warnings.map((warning) => (
        <li key={warning}>
          <AlertTriangle aria-hidden="true" size={14} />
          <span>{warning}</span>
        </li>
      ))}
    </ul>
  ) : null;
  return reserve ? <div className="warning-slot">{list}</div> : list;
}
export function GpuSection({
  resource,
  live,
  range,
  setRange,
  assessment,
  now,
  icon,
  index,
}: {
  resource: Resource<Gpu>;
  live: GpuSample | null | undefined;
  range: GpuRange;
  setRange: (range: GpuRange) => void;
  assessment: Assessment | null;
  now: number;
  icon: ReactNode;
  index?: number;
}) {
  const data = resource.data;
  const current = live === undefined ? data?.current : live;
  const level = gpuLevel(current?.utilization_percent);
  return (
    <Panel
      title={
        <>
          GPU
          {assessment && <StatusBadge assessment={assessment} now={now} brief />}
        </>
      }
      aria-label="GPU"
      subtitle="Utilization history · temperature, VRAM and power now"
      icon={icon}
      className="gpu"
      index={index}
      action={
        <RangeToggle
          value={range}
          options={withMonth(
            ["1h", "24h", "7d"] as const,
            data?.details?.samples_since_ms,
            now,
            range,
          )}
          onChange={setRange}
          label="GPU history range"
        />
      }
    >
      <ResourceState resource={resource} />
      {!resource.loading && (
        <>
          <StatGrid columns={4}>
            <Stat
              label="Temperature"
              value={current?.temperature_c ?? null}
              format={(n) => number(n, "°C")}
            />
            <Stat
              label="VRAM"
              value={current ? current.memory_used_mib / 1024 : null}
              format={(n) => number(n, "GiB")}
              note={
                current
                  ? `of ${number(current.memory_total_mib / 1024, "GiB")}`
                  : "Telemetry unavailable"
              }
            />
            <Stat
              label="Utilization"
              value={current?.utilization_percent ?? null}
              format={(n) => number(n, "%")}
              note={level}
              tone="accent"
              className="fk-hero"
            />
            <Stat label="Power" value={current?.power_w ?? null} format={(n) => number(n, "W")} />
          </StatGrid>
          {data && data.history.length > 0 ? (
            <Suspense
              fallback={<Skeleton className="trend-chart" aria-label="Loading GPU chart" />}
            >
              <GpuChart history={data.history} />
            </Suspense>
          ) : (
            <p className="empty">No GPU history available.</p>
          )}
          <p className="muted loaded-models">
            Loaded: {data?.loaded_models.length ? data.loaded_models.join(" · ") : "—"}
          </p>
        </>
      )}
    </Panel>
  );
}
export function TickerSection({
  requests,
  connected,
  index,
}: {
  requests: LiveState["requests"];
  connected: boolean;
  index?: number;
}) {
  // Rows that arrive after mount slide in once; the keys stay stable across arrivals so the
  // existing rows keep still instead of remounting. The list is newest first, and it is empty
  // on a normal load, so an empty mount means every later row is new.
  const [since] = useState(() => requests[0]?.ts_ms ?? -Infinity);
  const keys = requests.map(
    (event, index) =>
      `${event.ts_ms}-${requests.slice(0, index).filter((prior) => prior.ts_ms === event.ts_ms).length}`,
  );
  return (
    <Panel
      title="Live requests"
      subtitle="Most recent completions"
      icon={<Radio />}
      className="requests"
      index={index}
      action={<span className="muted">{requests.length} recent</span>}
    >
      <div
        aria-live="polite"
        aria-relevant="additions"
        role="log"
        aria-label="Recent LLM requests"
        tabIndex={0}
      >
        {requests.length === 0 ? (
          <p className="empty">
            {connected
              ? "Waiting for the first request."
              : "Stream reconnecting. Requests will appear here."}
          </p>
        ) : (
          <ul className="ticker">
            {requests.map((event, index) => (
              <li key={keys[index]} className={event.ts_ms > since ? "fk-new" : undefined}>
                <div className="row">
                  <h3>{event.data.model ?? "Non-model request"}</h3>
                  <span className="muted">{time(event.ts_ms)}</span>
                </div>
                <p>
                  {count(event.data.prompt_tokens)} in · {count(event.data.output_tokens)} out
                  <span className="muted"> · {ms(event.data.latency_ms)}</span>
                </p>
                <p className="muted">{event.data.client_hostname}</p>
              </li>
            ))}
          </ul>
        )}
      </div>
    </Panel>
  );
}
