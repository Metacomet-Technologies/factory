import { lazy, Suspense, useEffect, useState } from "react";
import { Gauge, Globe, History } from "lucide-react";
import { apiUrl, useApi, type Resource } from "../api/client";
import type { Endpoints, NetworkEvent, NetworkRange } from "../api/types";
import { mbps, ms, number, seen } from "../lib/format";
import { useCursorPages, usePages } from "../lib/pages";
import { networkStatus } from "../lib/verdict";
import {
  LAYERS,
  NETWORK_RANGES,
  endLabel,
  episodeLabel,
  eventBands,
  freshStatus,
  layerLabel,
  linkLabel,
  linkTone,
  layerNow,
  lossPercent,
  networkBadge,
  outcomeTone,
  rangeMs,
  speedRange,
} from "../lib/network";
import { ResourceState, Warnings } from "./sections";
import { Drilldown } from "./ui/drilldown";
import { MetricGrid, MetricTile } from "./ui/metric-tile";
import { PageHeader } from "./ui/page-header";
import { Pager } from "./ui/pager";
import { Panel } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import { StatusBadge, StatusChip } from "./ui/status-chip";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table";

const NetworkCharts = lazy(() => import("./network-charts"));
const date = (value: number) => new Date(value).toLocaleString();
const percent = (value: number | null | undefined) => (value == null ? "—" : `${number(value)}%`);
const latency = (us: number | null | undefined) => number(us == null ? null : us / 1000, "ms");

function Head({ labels }: { labels: string[] }) {
  return (
    <TableHeader>
      <TableRow>
        {labels.map((label) => (
          <TableHead key={label}>{label}</TableHead>
        ))}
      </TableRow>
    </TableHeader>
  );
}

function Targets({ status, now }: { status: Resource<Endpoints["/v1/network"]>; now: number }) {
  const test = status.data?.latest_speed_test;
  return (
    <Panel
      title="Probe targets"
      subtitle="Probed every 30 s from factory-gpu"
      icon={<Globe />}
      aria-label="Network targets"
    >
      <ResourceState resource={status} />
      {status.data && (
        <Table>
          <Head labels={["Layer", "Target", "Address", "Latency", "Loss", "Jitter", "Sampled"]} />
          <TableBody>
            {status.data.targets.map(({ layer, target, latest }) => (
              <TableRow key={target}>
                <TableCell>{layerLabel[layer]}</TableCell>
                <TableCell className="font-medium">{target}</TableCell>
                <TableCell>{latest?.address ?? "—"}</TableCell>
                <TableCell>{latency(latest?.rtt?.avg_us)}</TableCell>
                <TableCell>{percent(latest ? lossPercent(latest) : null)}</TableCell>
                <TableCell>{latency(latest?.rtt?.mdev_us)}</TableCell>
                <TableCell>{latest ? seen(latest.ts_ms, now) : "No sample yet"}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
      {test && (
        <p className="muted">
          Last speed test {date(test.started_ms)} · {test.outcome} · {mbps(test.download_bps)} down
          · {mbps(test.upload_bps)} up · idle {number(test.idle_latency_ms, "ms")}
          {test.colo ? ` · ${test.colo}` : ""}
          {test.error ? ` · ${test.error}` : ""}
        </p>
      )}
    </Panel>
  );
}

/**
 * The live state as tiles: the server's link state, WAN latency, the worst layer's loss and
 * the latest speed test. Each layer counts its healthiest target, as the overview does.
 */
function Live({ status, now }: { status: Resource<Endpoints["/v1/network"]>; now: number }) {
  const badge = networkBadge(freshStatus(status.data, now));
  const assessment = networkStatus(status, badge);
  const open = status.data?.open_event;
  const test = status.data?.latest_speed_test;
  const targets = status.data?.targets ?? [];
  const layers = LAYERS.map((layer) => ({ layer, ...layerNow(targets, layer) }));
  const wan = layers.find((item) => item.layer === "wan")!;
  const lossy = layers
    .filter((item) => item.loss != null)
    .reduce<(typeof layers)[number] | null>(
      (top, item) => (top == null || item.loss! > top.loss! ? item : top),
      null,
    );
  return (
    <section aria-label="Live network" className="network-live">
      <ResourceState resource={status} />
      {status.data && (
        <MetricGrid columns={4}>
          <MetricTile
            label="State"
            value={badge.label}
            assessment={assessment}
            note={
              open
                ? `for ${ms(Math.max(0, now - open.started_ms))}`
                : assessment?.status === "healthy"
                  ? "LAN, WAN, DNS and Tailnet"
                  : undefined
            }
            now={now}
          />
          <MetricTile
            label="WAN latency"
            value={wan.latency == null ? null : number(wan.latency, "ms")}
            note={layers
              .filter((item) => item.layer !== "wan" && item.latency != null)
              .map((item) => `${layerLabel[item.layer]} ${number(item.latency, "ms")}`)
              .join(" · ")}
            now={now}
          />
          <MetricTile
            label="Loss"
            value={lossy ? percent(lossy.loss) : null}
            note={
              lossy == null
                ? "no samples yet"
                : lossy.loss! > 0
                  ? `worst layer: ${layerLabel[lossy.layer]}`
                  : "no loss on any layer"
            }
            now={now}
          />
          <MetricTile
            label="Throughput"
            value={test?.outcome === "ok" ? mbps(test.download_bps) : null}
            note={
              test
                ? test.outcome === "ok"
                  ? `down · ${mbps(test.upload_bps)} up · ${seen(test.started_ms, now)}`
                  : `last test ${test.outcome} · ${seen(test.started_ms, now)}`
                : "no speed test yet"
            }
            now={now}
          />
        </MetricGrid>
      )}
      {open && (
        <p className={linkTone(open) === "fail" ? "status-fail" : "status-warn"}>
          {linkLabel(open)} since {date(open.started_ms)} · {ms(Math.max(0, now - open.started_ms))}{" "}
          · peak loss {percent(open.peak_loss_percent)}
        </p>
      )}
      <Warnings warnings={status.data?.warnings ?? []} />
    </section>
  );
}

/** "Network healthy · 940 Mb/s down · WAN 11 ms · 0% loss"; a missing reading is left out. */
function networkInsight(status: Endpoints["/v1/network"] | null | undefined, now: number) {
  const fresh = freshStatus(status, now);
  if (!fresh) return status ? "No network samples in the last 90 s" : undefined;
  const badge = networkBadge(fresh);
  const wan = layerNow(fresh.targets, "wan");
  const test = fresh.latest_speed_test;
  return [
    badge.tone === "ok"
      ? "Network healthy"
      : `Network ${badge.label.charAt(0).toLowerCase()}${badge.label.slice(1)}`,
    test?.outcome === "ok" ? `${mbps(test.download_bps)} down` : null,
    wan.latency == null ? null : `WAN ${number(wan.latency, "ms")}`,
    wan.loss == null ? null : `${percent(wan.loss)} WAN loss`,
  ]
    .filter(Boolean)
    .join(" · ");
}

function Events({ now }: { now: number }) {
  const pages = useCursorPages();
  const events = useApi("/v1/network/events", `?limit=20${pages.cursor}`, 0, {
    keepPrevious: true,
  });
  const page = events.data;
  return (
    <Panel
      title="Network events"
      subtitle="Degraded and down episodes, newest first"
      icon={<History />}
      aria-label="Network events"
    >
      <ResourceState
        resource={events}
        empty={page?.events.length === 0 ? "No network events." : undefined}
      />
      {!!page?.events.length && (
        <Table aria-busy={events.refreshing} className={events.refreshing ? "paging" : undefined}>
          <Head
            labels={[
              "Started",
              "State",
              "Layer",
              "Duration",
              "Peak loss",
              "Peak latency",
              "Peak jitter",
              "Ended",
            ]}
          />
          <TableBody>
            {page.events.map((event) => (
              <TableRow key={event.id}>
                <TableCell>{date(event.started_ms)}</TableCell>
                <TableCell>
                  <StatusChip tone={linkTone(event)}>{episodeLabel(event)}</StatusChip>
                </TableCell>
                <TableCell>{event.state === "healthy" ? "—" : layerLabel[event.layer]}</TableCell>
                <TableCell>
                  {ms(Math.max(0, (event.ended_ms ?? now) - event.started_ms))}
                  {event.ended_ms == null ? " · ongoing" : ""}
                </TableCell>
                <TableCell>{percent(event.peak_loss_percent)}</TableCell>
                <TableCell>{latency(event.peak_rtt_us)}</TableCell>
                <TableCell>{latency(event.peak_mdev_us)}</TableCell>
                <TableCell>{event.end_reason ? endLabel[event.end_reason] : "Ongoing"}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
      <Pager
        label="Network event pages"
        page={pages.page}
        busy={events.refreshing}
        onNewer={pages.newer}
        onOlder={
          page?.next_before != null ? () => pages.older(`&before=${page.next_before}`) : undefined
        }
      />
    </Panel>
  );
}

function SpeedTests({
  resource,
  range,
  now,
}: {
  resource: Resource<Endpoints["/v1/network/speed-tests"]>;
  range: NetworkRange;
  now: number;
}) {
  const tests = resource.data?.tests ?? [];
  const { rows: recent, page, pages, newer, older } = usePages([...tests].reverse(), 10);
  return (
    <Panel
      title="Speed tests"
      subtitle={
        tests.length
          ? `${tests.length} in the last ${speedRange[range]}, newest first`
          : `Last ${speedRange[range]}`
      }
      icon={<Gauge />}
      aria-label="Speed tests"
    >
      <ResourceState
        resource={resource}
        empty={resource.data && !tests.length ? "No speed tests in this range." : undefined}
      />
      {!!recent.length && (
        <Table>
          <Head labels={["Started", "Outcome", "Download", "Upload", "Idle", "Loaded", "Detail"]} />
          <TableBody>
            {recent.map((test) => (
              <TableRow key={test.id}>
                <TableCell title={date(test.started_ms)}>{seen(test.started_ms, now)}</TableCell>
                <TableCell>
                  <StatusChip tone={outcomeTone[test.outcome]}>{test.outcome}</StatusChip>
                </TableCell>
                <TableCell>{mbps(test.download_bps)}</TableCell>
                <TableCell>{mbps(test.upload_bps)}</TableCell>
                <TableCell>{number(test.idle_latency_ms, "ms")}</TableCell>
                <TableCell>
                  {number(test.download_loaded_latency_ms, "ms")} /{" "}
                  {number(test.upload_loaded_latency_ms, "ms")}
                </TableCell>
                <TableCell>{test.error ?? test.colo ?? "—"}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
      <Pager label="Speed test pages" page={page} pages={pages} onNewer={newer} onOlder={older} />
    </Panel>
  );
}

/**
 * Network: status and the insight sentence, the live state as tiles, per-layer history with
 * event bands, then probe targets, events and speed tests behind "Show details".
 */
export default function NetworkPage({
  status,
  now,
  revision,
}: {
  status: Resource<Endpoints["/v1/network"]>;
  now: number;
  revision: number;
}) {
  const [range, setRange] = useState<NetworkRange>("24h");
  const episode = status.data?.open_event?.id ?? 0;
  const testId = status.data?.latest_speed_test?.id ?? 0;
  const history = useApi("/v1/network/history", `?range=${range}`, revision);
  const speed = useApi("/v1/network/speed-tests", `?range=${speedRange[range]}`, revision + testId);
  const [episodes, setEpisodes] = useState<{ events: NetworkEvent[]; error: string }>({
    events: [],
    error: "",
  });
  useEffect(() => {
    const controller = new AbortController();
    // Bands need every episode that overlaps the window, beyond the table's page.
    void (async () => {
      const events: NetworkEvent[] = [];
      const since = Date.now() - rangeMs[range];
      let cursor = "";
      try {
        do {
          const response = await fetch(apiUrl(`/v1/network/events?limit=200${cursor}`), {
            signal: controller.signal,
          });
          if (!response.ok) throw new Error(`HTTP ${response.status}`);
          const page = (await response.json()) as Endpoints["/v1/network/events"];
          events.push(...page.events);
          if (page.next_before == null || page.events.some((event) => event.started_ms < since))
            break;
          cursor = `&before=${page.next_before}`;
        } while (!controller.signal.aborted);
        if (!controller.signal.aborted) setEpisodes({ events, error: "" });
      } catch (error) {
        if (!controller.signal.aborted)
          setEpisodes({
            events: [],
            error: error instanceof Error ? error.message : "Request failed",
          });
      }
    })();
    return () => controller.abort();
  }, [range, revision, episode]);
  const since = now - rangeMs[range];
  const assessment = networkStatus(status, networkBadge(freshStatus(status.data, now)));
  return (
    <main id="main" className="dashboard network-page">
      <PageHeader
        eyebrow="Network"
        title="Network · Latency, loss & throughput"
        status={
          assessment ? (
            <StatusBadge assessment={assessment} now={now} subject="Network" brief />
          ) : undefined
        }
        insight={networkInsight(status.data, now)}
        aside="factory-gpu · LAN, WAN, DNS and Tailnet"
      />
      <Live status={status} now={now} />
      <section aria-label="Network history" className="network-history">
        <div className="row section-head">
          <h3>History</h3>
          <RangeToggle
            value={range}
            options={NETWORK_RANGES}
            onChange={setRange}
            label="History range"
          />
        </div>
        <ResourceState resource={history} title="Unable to load history" />
        <ResourceState loading={false} error={speed.error} title="Unable to load speed tests" />
        <ResourceState loading={false} error={episodes.error} title="Event bands unavailable" />
        {!history.loading && (
          <Suspense fallback={<ResourceState loading error={null} />}>
            <NetworkCharts
              series={history.data?.series ?? []}
              tests={speed.data?.tests ?? (speed.loading ? null : [])}
              bands={eventBands(episodes.events, since, now)}
              since={since}
              speedSince={now - rangeMs[speedRange[range]]}
              now={now}
              range={range}
            />
          </Suspense>
        )}
      </section>
      <Drilldown
        id="targets"
        title="probe targets"
        description="Latency, loss and jitter per target, and the last speed test"
      >
        <Targets status={status} now={now} />
      </Drilldown>
      <Drilldown id="events" title="network events" description="Degraded and down episodes">
        <Events key={episode} now={now} />
      </Drilldown>
      <Drilldown
        id="speed"
        title="speed tests"
        description="Download, upload and loaded latency per test"
      >
        <SpeedTests resource={speed} range={range} now={now} />
      </Drilldown>
    </main>
  );
}
