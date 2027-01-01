import { lazy, Suspense } from "react";
import { Activity, ServerCog } from "lucide-react";
import type {
  DeviceHistory,
  DeviceRange,
  HostMonitoring,
  PressureResource,
  RunnerStatus,
} from "../api/types";
import { ms, number, seen, withMonth } from "../lib/format";
import { KeyValue } from "./ui/key-value";
import { Panel } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import { ResourceState } from "./sections";
import { Stat, StatGrid } from "./ui/stat";
import { StatusChip, type Tone } from "./ui/status-chip";

const HostMonitoringCharts = lazy(() => import("./host-monitoring-charts"));
const ranges: DeviceRange[] = ["1h", "24h", "7d"];

const runnerTone: Record<RunnerStatus, Tone> = {
  busy: "ok",
  idle: "neutral",
  failing: "fail",
  standby: "neutral",
  stopped: "warn",
  unknown: "neutral",
};

const shortUnit = (unit: string) => unit.replace(/\.service$/, "");

function pressureStat(label: string, resource: PressureResource) {
  const some = resource.some;
  const full = resource.full;
  return (
    <Stat
      label={label}
      value={some?.avg10 ?? null}
      format={(n) => number(n, "%")}
      size="sm"
      note={
        some
          ? `1 / 5 min ${number(some.avg60)} / ${number(some.avg300)}${full ? ` · full ${number(full.avg10, "%")}` : ""}`
          : resource.availability.replaceAll("_", " ")
      }
    />
  );
}

/**
 * factory-gpu host monitoring beyond the device sample: pressure stall information,
 * the journal error rate, Ollama's /api/tags latency and runner and systemd unit state,
 * with in-memory history charts. Chart only: paging alerts live in /v1/alerts.
 */
export function HostMonitoringPanels({
  monitoring,
  history,
  historyLoading,
  historyError,
  range,
  setRange,
  now,
}: {
  monitoring: HostMonitoring | null | undefined;
  history: DeviceHistory | null;
  historyLoading: boolean;
  historyError: string | null;
  range: DeviceRange;
  setRange: (range: DeviceRange) => void;
  now: number;
}) {
  const points = history?.monitoring ?? [];
  const journal = monitoring?.journal_errors;
  const ollama = monitoring?.ollama;
  const units = monitoring?.units;
  const failing =
    monitoring?.runners.some((runner) => runner.status === "failing") ||
    (units?.failed.length ?? 0) > 0;
  const restarting = (units?.restarting.length ?? 0) > 0;
  return (
    <>
      <Panel
        title="Pressure & services"
        subtitle={
          monitoring
            ? `Collected every 30 s · ${seen(monitoring.observed_at_ms, now)}`
            : "Collected every 30 s"
        }
        icon={<ServerCog />}
        index={4}
        className="device-summary"
        tone={
          failing ? "fail" : restarting || ollama?.availability === "error" ? "warn" : undefined
        }
        aria-label="Pressure and services"
      >
        {!monitoring ? (
          <p className="empty">Waiting for the first host collection.</p>
        ) : (
          <>
            <StatGrid className="gpu-detail-stats">
              {pressureStat("CPU pressure", monitoring.pressure.cpu)}
              {pressureStat("Memory pressure", monitoring.pressure.memory)}
              {pressureStat("I/O pressure", monitoring.pressure.io)}
              <Stat
                label="Ollama /api/tags"
                value={ollama?.availability === "available" ? (ollama.latency_ms ?? null) : "—"}
                format={ms}
                size="sm"
                tone={ollama?.availability === "error" ? "fail" : undefined}
                note={
                  ollama?.availability === "available"
                    ? `HTTP ${ollama.http_status}`
                    : (ollama?.detail ?? ollama?.availability.replaceAll("_", " "))
                }
              />
            </StatGrid>
            <KeyValue
              rows={[
                ...monitoring.runners.map(
                  (runner) =>
                    [
                      shortUnit(runner.unit),
                      <StatusChip
                        key={runner.unit}
                        tone={runnerTone[runner.status]}
                        dot
                        aria-label={
                          runner.status === "failing"
                            ? `Failing: ${shortUnit(runner.unit)}`
                            : undefined
                        }
                      >
                        {runner.status}
                        {runner.status === "busy" && runner.work_processes
                          ? ` · ${runner.work_processes} process${runner.work_processes === 1 ? "" : "es"}`
                          : ""}
                      </StatusChip>,
                    ] as const,
                ),
                [
                  "Journal errors",
                  journal?.availability === "available"
                    ? `${number(journal.last_15m)} in 15 min · ${number(journal.last_hour)}${journal.capped ? "+" : ""} in 1 h`
                    : (journal?.availability.replaceAll("_", " ") ?? "—"),
                ],
                [
                  "Failed units",
                  units?.availability !== "available"
                    ? (units?.availability.replaceAll("_", " ") ?? "—")
                    : units.failed.length === 0
                      ? "None"
                      : units.failed.join(", "),
                ],
                [
                  "Restarting",
                  units?.availability !== "available"
                    ? "—"
                    : units.restarting.length === 0
                      ? "None"
                      : units.restarting
                          .map((unit) => `${shortUnit(unit.unit)} ×${unit.restarts_15m} in 15 min`)
                          .join(", "),
                ],
              ]}
            />
            {journal && journal.top_sources.length > 0 && (
              <p className="muted">
                Top error sources, last hour:{" "}
                {journal.top_sources
                  .map((source) => `${shortUnit(source.name)} ${source.count}`)
                  .join(" · ")}
              </p>
            )}
          </>
        )}
      </Panel>
      <Panel
        title="Pressure & services history"
        subtitle={
          history?.monitoring_since_ms == null
            ? "Stored by factory-api: raw 7 days, hourly after"
            : `Stored by factory-api · since ${seen(history.monitoring_since_ms, now)}`
        }
        icon={<Activity />}
        index={5}
        className="device-history"
        action={
          <RangeToggle
            value={range}
            options={withMonth(ranges, history?.monitoring_since_ms, now, range)}
            onChange={setRange}
            label="Pressure and services range"
          />
        }
      >
        {historyLoading || historyError ? (
          <ResourceState loading={historyLoading} error={historyError} />
        ) : points.length === 0 ? (
          <p className="empty">No host collections in this range yet.</p>
        ) : (
          <Suspense fallback={<ResourceState loading error={null} />}>
            <HostMonitoringCharts history={points} now={now} />
          </Suspense>
        )}
      </Panel>
    </>
  );
}
