import { AlertTriangle, Gauge, Receipt } from "lucide-react";
import { useState } from "react";
import { apiUrl } from "../api/client";
import type { Resource } from "../api/client";
import type { Health, ModelUsage, Pricing, Usage, UsageRange } from "../api/types";
import type { LiveState } from "../api/stream";
import { count, ms, number, usd } from "../lib/format";
import { busiestModel, requestsInsight } from "../lib/llm";
import { llmStatus } from "../lib/verdict";
import { LatencyCard, SyncPanel, VolumeCard, type SyncSummary } from "./llm-summary";
import { ResourceState, TickerSection, Warnings } from "./sections";
import { Alert, AlertDescription, AlertTitle } from "./ui/alert";
import { Button } from "./ui/button";
import { Drilldown } from "./ui/drilldown";
import { KeyValue } from "./ui/key-value";
import { MetricGrid, MetricTile } from "./ui/metric-tile";
import { PageHeader } from "./ui/page-header";
import { Panel, Tile } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import { Stat } from "./ui/stat";
import { StatusBadge } from "./ui/status-chip";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table";

const ranges = ["24h", "7d", "30d"] as const;
/** `syncStatus`'s meter sentence, as one word for the Meter sync tile. */
const METER_WORD: Record<string, string> = {
  "Meter sync OK": "OK",
  "Sync lagging": "Lagging",
  "Rebuilding request history": "Rebuilding",
  "Meter sync unknown": "Unknown",
  "Meter sync starting": "Starting",
};

/**
 * Confirms a family's pending reference model. The API emits pricing.changed, so the banner
 * disappears when the pricing read that follows arrives; until then the button stays disabled.
 */
function ConfirmPending({ family, model }: { family: string; model: string }) {
  const [state, setState] = useState<"idle" | "sent" | "failed">("idle");
  const [busy, setBusy] = useState(false);
  async function confirm() {
    setBusy(true);
    try {
      const response = await fetch(apiUrl(`/v1/pricing/confirm/${encodeURIComponent(family)}`), {
        method: "POST",
      });
      // 409: nothing pending any more, for example confirmed from another screen.
      if (!response.ok && response.status !== 409) throw new Error(`HTTP ${response.status}`);
      setState("sent");
    } catch {
      setState("failed");
      setBusy(false);
    }
  }
  return (
    <div className="pending-actions">
      <Button
        size="sm"
        onClick={() => void confirm()}
        disabled={busy}
        aria-label={`Confirm ${model} for ${family}`}
      >
        Confirm
      </Button>
      <span role="status" className={state === "failed" ? "status-warn" : "muted"}>
        {state === "sent"
          ? "Confirmed. Updating…"
          : state === "failed"
            ? "Confirm failed. Try again."
            : ""}
      </span>
    </div>
  );
}

function ModelCards({ models }: { models: ModelUsage[] }) {
  return (
    <div className="model-cards">
      {models.map((model) => (
        <Tile className="model-card" key={model.model ?? "non-model"}>
          <h3>{model.model ?? "Non-model requests"}</h3>
          <KeyValue
            rows={[
              ["Requests", count(model.requests)],
              ["Tokens in / out", `${count(model.prompt_tokens)} / ${count(model.output_tokens)}`],
              [
                "Prompt / generation tps",
                `${number(model.avg_prompt_tps)} / ${number(model.avg_gen_tps)}`,
              ],
              ["Latency p50 / p95", `${ms(model.p50_latency_ms)} / ${ms(model.p95_latency_ms)}`],
              ["Total load time", ms(model.total_load_ms)],
            ]}
          />
        </Tile>
      ))}
    </div>
  );
}

/** Pending reference models: an action, so it stays above the fold while one waits. */
function PendingPricing({ pricing }: { pricing: Resource<Pricing> }) {
  const pending = pricing.data?.families.filter((family) => family.pending) ?? [];
  return pending.map((family) => (
    <Alert className="pending" key={family.family}>
      <AlertTriangle aria-hidden="true" />
      <AlertTitle>New reference model available: {family.pending!.model_id}</AlertTitle>
      <AlertDescription>
        {family.family} · Spend avoided keeps pricing at {family.selected?.model_id ?? "no model"}{" "}
        until you confirm.
        <ConfirmPending family={family.family} model={family.pending!.model_id} />
      </AlertDescription>
    </Alert>
  ));
}

function SpendPanel({
  usage,
  pricing,
  range,
}: {
  usage: Resource<Usage>;
  pricing: Resource<Pricing>;
  range: UsageRange;
}) {
  const data = usage.data;
  return (
    <Panel
      title="Spend avoided"
      subtitle={`Reference pricing · USD · last ${range}`}
      icon={<Receipt />}
      className="llm-spend"
    >
      {data && (
        <div className="spend-grid">
          {data.spend_avoided.map((family) => (
            <Tile key={family.family} className="spend-card">
              <h4>{family.family}</h4>
              <Stat
                label={null}
                value={family.usd}
                format={usd}
                size="lg"
                suffix="priced"
                className="spend-stat"
              />
              {family.estimated_usd > 0 && (
                <p className="spend-estimate">
                  + {usd(family.estimated_usd)} estimated (pre-history)
                </p>
              )}
              <p className="muted">
                {family.unpriced_requests} unpriced · {family.model_id ?? "—"}
              </p>
            </Tile>
          ))}
        </div>
      )}
      {data && data.spend_avoided.length === 0 && (
        <p className="empty">No spend-avoided estimates available.</p>
      )}
      <div className="pricing-state">
        <ResourceState
          resource={pricing}
          empty={
            pricing.data?.families.length === 0 ? "No reference pricing configured." : undefined
          }
        />
        {pricing.data?.families.map((family) =>
          family.selected == null || family.rates == null ? (
            <p className="muted" key={family.family}>
              {family.family} reference: {family.selected?.model_id ?? "—"} · rates:{" "}
              {family.rates
                ? `${usd(family.rates.input_per_mtok)} / ${usd(family.rates.output_per_mtok)} per Mtok`
                : "—"}
            </p>
          ) : null,
        )}
        <Warnings warnings={pricing.data?.warnings ?? []} />
      </div>
    </Panel>
  );
}

function ModelsPanel({ usage, range }: { usage: Resource<Usage>; range: UsageRange }) {
  const data = usage.data;
  return (
    <Panel
      title="Model performance"
      subtitle={`Last ${range} · latency includes load; total load is also reported separately.`}
      icon={<Gauge />}
      className="llm-models"
    >
      {data &&
        (data.models.length === 0 ? (
          <p className="empty">No model requests in this range.</p>
        ) : (
          <>
            <div className="model-table">
              <Table>
                <TableHeader>
                  <TableRow>
                    {[
                      "Model",
                      "Requests",
                      "Tokens in / out",
                      "Prompt / gen tps",
                      "p50 / p95",
                      "Total load",
                    ].map((label) => (
                      <TableHead key={label}>{label}</TableHead>
                    ))}
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {data.models.map((model) => (
                    <TableRow key={model.model ?? "non-model"}>
                      <TableCell className="font-medium">
                        {model.model ?? "Non-model requests"}
                      </TableCell>
                      <TableCell>{count(model.requests)}</TableCell>
                      <TableCell>
                        {count(model.prompt_tokens)} / {count(model.output_tokens)}
                      </TableCell>
                      <TableCell>
                        {number(model.avg_prompt_tps)} / {number(model.avg_gen_tps)}
                      </TableCell>
                      <TableCell>
                        {ms(model.p50_latency_ms)} / {ms(model.p95_latency_ms)}
                      </TableCell>
                      <TableCell>{ms(model.total_load_ms)}</TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            </div>
            <ModelCards models={data.models} />
          </>
        ))}
    </Panel>
  );
}

/**
 * Requests (Local LLM): status and the insight sentence, then requests, tokens, median
 * latency, spend avoided and sync as tiles, request volume beside latency per model, and the
 * live log, model table, pricing and sync details behind drill-downs. The range toggle picks
 * the window for the tiles, latency and drill-downs; the insight always says 24 h and 7 days.
 */
export default function LlmPage({
  usage,
  day,
  week,
  month,
  pricing,
  health,
  range,
  setRange,
  requests,
  connected,
  sync,
  now,
}: {
  usage: Resource<Usage>;
  day: Resource<Usage>;
  week: Resource<Usage>;
  month: Resource<Usage>;
  pricing: Resource<Pricing>;
  health: Health | null | undefined;
  range: UsageRange;
  setRange: (range: UsageRange) => void;
  requests: LiveState["requests"];
  connected: boolean;
  sync: SyncSummary;
  now: number;
}) {
  const data = usage.data;
  const assessment = llmStatus(day, pricing);
  const busiest = busiestModel(data);
  const avoided = data ? data.spend_avoided.reduce((sum, family) => sum + family.usd, 0) : null;
  const estimated = data
    ? data.spend_avoided.reduce((sum, family) => sum + family.estimated_usd, 0)
    : 0;
  const span = range === "24h" ? "24 h" : range === "7d" ? "7 days" : "30 days";
  return (
    <main id="main" className="dashboard llm-page">
      <PageHeader
        eyebrow="Requests"
        title="Local LLM · Usage & spend"
        status={
          assessment ? (
            <StatusBadge assessment={assessment} now={now} subject="Local LLM" brief />
          ) : undefined
        }
        insight={
          requestsInsight({ day: day.data, week: week.data, meter: sync.meter }) || undefined
        }
        aside={
          <RangeToggle value={range} options={ranges} onChange={setRange} label="Usage range" />
        }
      />
      <ResourceState resource={usage} title="Usage unavailable" />
      {data && (
        <>
          <MetricGrid columns={5}>
            <MetricTile
              label={`Requests ${range}`}
              value={data.totals.requests}
              format={count}
              note={`last ${span}`}
              now={now}
            />
            <MetricTile
              label="Tokens in / out"
              value={`${count(data.totals.prompt_tokens)} / ${count(data.totals.output_tokens)}`}
              note={`last ${span}`}
              now={now}
            />
            <MetricTile
              label="Median latency"
              value={busiest?.p50_latency_ms == null ? "—" : ms(busiest.p50_latency_ms)}
              note={
                busiest
                  ? `${busiest.model} · p95 ${ms(busiest.p95_latency_ms)}`
                  : "no requests in this window"
              }
              now={now}
            />
            <MetricTile
              label="Spend avoided"
              value={avoided}
              format={usd}
              note={estimated > 0 ? `+ ${usd(estimated)} estimated · last ${span}` : `last ${span}`}
              now={now}
            />
            <MetricTile
              label="Meter sync"
              value={METER_WORD[sync.meter] ?? sync.meter}
              assessment={sync}
              note={sync.agents}
              now={now}
            />
          </MetricGrid>
          <Warnings warnings={data.warnings} />
        </>
      )}
      <PendingPricing pricing={pricing} />
      <div className="trend-pair">
        <VolumeCard
          windows={[
            { label: "24 h", days: 1, resource: day },
            { label: "7 days", days: 7, resource: week },
            { label: "30 days", days: 30, resource: month },
          ]}
          lastRequestMs={requests[0]?.ts_ms ?? null}
          now={now}
        />
        <LatencyCard usage={usage} range={span} />
      </div>
      <Drilldown
        id="requests"
        title="recent requests"
        description="The live request log, newest first"
      >
        <TickerSection requests={requests} connected={connected} />
      </Drilldown>
      <Drilldown
        id="models"
        title="model performance"
        description="Requests, tokens, throughput, latency and load per model"
      >
        <ModelsPanel usage={usage} range={range} />
      </Drilldown>
      <Drilldown
        id="pricing"
        title="pricing and spend avoided"
        description="Spend avoided per family and the reference pricing state"
      >
        <SpendPanel usage={usage} pricing={pricing} range={range} />
      </Drilldown>
      <Drilldown
        id="sync"
        title="sync"
        description="Meter request sync, retention and agent upload queues"
      >
        <SyncPanel sync={sync} health={health} now={now} />
      </Drilldown>
    </main>
  );
}
