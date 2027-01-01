import { lazy, Suspense } from "react";
import { Activity, Gauge } from "lucide-react";
import type { Resource } from "../api/client";
import type { Gpu, GpuRange } from "../api/types";
import { number, seen, withMonth } from "../lib/format";
import { gpuFlagText } from "../lib/verdict";
import { KeyValue } from "./ui/key-value";
import { Panel } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import { ResourceState } from "./sections";
import { Stat, StatGrid } from "./ui/stat";
import { StatusChip } from "./ui/status-chip";

const GpuDetailsCharts = lazy(() => import("./gpu-details-charts"));
const ranges: GpuRange[] = ["1h", "24h", "7d"];

const mhz = (value: number | null | undefined) => number(value, "MHz");
const link = (gen: number | null | undefined, width: number | null | undefined) =>
  gen == null && width == null ? "—" : `Gen ${gen ?? "?"} x${width ?? "?"}`;

/**
 * factory-gpu's extended GPU telemetry: power limit, fan, P-state, clocks, PCIe link,
 * encoder/decoder, compute processes, sampler health, advisory flags and the history
 * charts meter stores in its database. Flags are verdict text only; paging alerts live in /v1/alerts.
 */
export function GpuDetailsPanels({
  resource,
  range,
  setRange,
  now,
}: {
  resource: Resource<Gpu>;
  range: GpuRange;
  setRange: (range: GpuRange) => void;
  now: number;
}) {
  const details = resource.data?.details;
  const current = details?.current;
  const status = details?.status;
  const failed = status?.nvidia_smi === "failed";
  const flags = details?.flags ?? [];
  return (
    <>
      <Panel
        title="GPU"
        subtitle={current ? `nvidia-smi · ${seen(current.ts_ms, now)}` : "nvidia-smi"}
        icon={<Gauge />}
        index={2}
        className="device-summary"
        tone={failed ? "fail" : flags.length ? "warn" : undefined}
        action={
          status && (
            <StatusChip tone={failed ? "fail" : status.nvidia_smi === "ok" ? "ok" : "neutral"} dot>
              nvidia-smi {status.nvidia_smi}
            </StatusChip>
          )
        }
        aria-label="GPU details"
      >
        {resource.loading || resource.error ? (
          <ResourceState resource={resource} />
        ) : !details ? (
          <p className="empty">GPU details unavailable from meter.</p>
        ) : (
          <>
            <StatGrid className="gpu-detail-stats">
              <Stat
                label="Power"
                value={current?.power_w ?? null}
                format={(n) => number(n, "W")}
                size="sm"
                note={
                  current?.power_limit_w == null
                    ? undefined
                    : `of ${number(current.power_limit_w, "W")} limit`
                }
              />
              <Stat
                label="Fan"
                value={current?.fan_percent ?? null}
                format={(n) => number(n, "%")}
                size="sm"
              />
              <Stat
                label="P-state"
                value={current?.pstate == null ? "—" : `P${current.pstate}`}
                size="sm"
                note="P8 at idle"
              />
              <Stat
                label="Enc / dec"
                value={
                  current
                    ? `${number(current.encoder_percent, "%")} / ${number(current.decoder_percent, "%")}`
                    : "—"
                }
                size="sm"
              />
              <Stat
                label="Graphics clock"
                value={current?.clock_graphics_mhz ?? null}
                format={mhz}
                size="sm"
                note={`max ${mhz(current?.clock_graphics_max_mhz)} · SM ${mhz(current?.clock_sm_mhz)}`}
              />
              <Stat
                label="Memory clock"
                value={current?.clock_memory_mhz ?? null}
                format={mhz}
                size="sm"
                note={`max ${mhz(current?.clock_memory_max_mhz)}`}
              />
              <Stat
                label="PCIe link"
                value={link(current?.pcie_gen, current?.pcie_width)}
                size="sm"
                note={`max ${link(current?.pcie_gen_max, current?.pcie_width_max)} · under load only`}
              />
              <Stat
                label="Clock events"
                value={
                  current?.clock_event_reasons == null
                    ? "—"
                    : current.clock_event_reasons.length === 0
                      ? "None"
                      : current.clock_event_reasons.join(", ").replaceAll("_", " ")
                }
                size="sm"
              />
            </StatGrid>
            {(failed || flags.length > 0) && (
              <ul className="device-reasons">
                {failed && (
                  <li className="status-fail">
                    nvidia-smi failing since {seen(status?.failing_since_ms, now)}: {status?.error}
                  </li>
                )}
                {flags.map((flag) => (
                  <li key={flag.key} className="status-warn">
                    {gpuFlagText(flag)}
                  </li>
                ))}
              </ul>
            )}
            <p className="muted">
              PCI{" "}
              {status?.pci_present == null
                ? "unreadable"
                : status.pci_present
                  ? `present at ${status.pci_devices.join(", ")}`
                  : "device missing"}
              . PCIe current versus max matters only under load; gen 1 at idle is by design.
            </p>
            <KeyValue
              rows={
                details.processes == null
                  ? [["Compute processes", "unavailable"]]
                  : details.processes.length === 0
                    ? [["Compute processes", "None"]]
                    : details.processes.map(
                        (process) =>
                          [
                            `${process.process_name} · ${process.pid}`,
                            process.used_memory_mib == null
                              ? "—"
                              : number(process.used_memory_mib / 1024, "GiB"),
                          ] as const,
                      )
              }
            />
          </>
        )}
      </Panel>
      <Panel
        title="GPU history"
        subtitle={
          range === "7d" || range === "30d"
            ? "Hourly summaries stored by meter"
            : details?.history_since_ms == null
              ? "Readings stored by meter for 7 days"
              : `Readings stored by meter for 7 days · since ${seen(details.history_since_ms, now)}`
        }
        icon={<Activity />}
        index={3}
        className="device-history"
        action={
          <RangeToggle
            value={range}
            options={withMonth(ranges, details?.samples_since_ms, now, range)}
            onChange={setRange}
            label="GPU detail range"
          />
        }
      >
        {resource.loading || resource.error ? (
          <ResourceState resource={resource} />
        ) : !details || details.history.length === 0 ? (
          <p className="empty">No GPU detail history yet.</p>
        ) : (
          <Suspense fallback={<ResourceState loading error={null} />}>
            <GpuDetailsCharts history={details.history} flags={flags} now={now} />
          </Suspense>
        )}
      </Panel>
    </>
  );
}
