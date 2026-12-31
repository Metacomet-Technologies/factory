import { useMemo } from "react";
import { CartesianGrid, Line, LineChart, ReferenceArea, XAxis, YAxis } from "recharts";
import type { CiHistory, CiJobWindow, DeviceHistory, Gpu } from "../api/types";
import { useChartMotion } from "../lib/motion";
import { time } from "../lib/format";
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "./ui/chart";

const GIB = 1024 ** 3;
type Series = { key: string; label: string; dashed?: boolean };

/**
 * One host chart: lines over time with every job window on that host shaded, so load
 * lines up with the jobs that caused it. Teal is the first series; the second is muted
 * and dashed. Windows still running end at the last point.
 */
function HostChart({
  title,
  data,
  series,
  windows,
  domain,
  unit,
}: {
  title: string;
  data: ({ ts_ms: number } & Record<string, number | null | undefined>)[];
  series: Series[];
  windows: CiJobWindow[];
  domain: [number | "auto", number | "auto"];
  unit: string;
}) {
  const motion = useChartMotion();
  const first = data[0]?.ts_ms ?? 0;
  const last = data.at(-1)?.ts_ms ?? 0;
  const config = Object.fromEntries(
    series.map((s, i) => [
      s.key,
      { label: s.label, color: i === 0 ? "var(--accent-text)" : "var(--muted-foreground)" },
    ]),
  );
  return (
    <figure className="ci-chart">
      <figcaption className="ci-subheading">{title}</figcaption>
      {data.length === 0 ? (
        <p className="empty">No samples in this range.</p>
      ) : (
        <>
          <div className="chart-wrap">
            <ChartContainer config={config} className="trend-chart" aria-label={title}>
              <LineChart
                data={data}
                accessibilityLayer
                margin={{ left: 0, right: 8, top: 8, bottom: 0 }}
              >
                <CartesianGrid vertical={false} strokeDasharray="3 5" />
                <XAxis dataKey="ts_ms" type="number" domain={[first, last]} hide />
                <YAxis domain={domain} hide />
                <ChartTooltip
                  content={<ChartTooltipContent />}
                  labelFormatter={(_, items) => time(Number(items[0]?.payload?.ts_ms))}
                />
                {windows
                  .filter((w) => (w.completed_ms ?? last) >= first && w.started_ms <= last)
                  .map((w) => (
                    <ReferenceArea
                      key={w.id}
                      x1={Math.max(first, w.started_ms)}
                      x2={Math.min(last, w.completed_ms ?? last)}
                      ifOverflow="hidden"
                      fill="var(--accent-soft)"
                      fillOpacity={1}
                      stroke="none"
                    />
                  ))}
                {series.map((s, i) => (
                  <Line
                    key={s.key}
                    type="monotone"
                    dataKey={s.key}
                    stroke={i === 0 ? "var(--accent-text)" : "var(--muted-foreground)"}
                    {...(s.dashed ? { strokeDasharray: "4 4" } : {})}
                    strokeWidth={2}
                    dot={false}
                    connectNulls={false}
                    {...motion}
                  />
                ))}
              </LineChart>
            </ChartContainer>
          </div>
          <div className="row muted chart-caption">
            <span>{time(first)}</span>
            <span>
              {series.map((s) => s.label).join(" · ")} · {unit} · shaded: jobs
            </span>
            <span>Now</span>
          </div>
        </>
      )}
    </figure>
  );
}

export default function CiCharts({
  samples,
  windows,
  gpu,
  gpuUse,
  mac,
}: {
  samples: CiHistory["samples"];
  windows: CiJobWindow[];
  gpu: DeviceHistory["points"];
  gpuUse: Gpu["history"];
  mac: DeviceHistory["points"] | null;
}) {
  // Same responses, same arrays: the page's clock must not restart the chart tweens.
  const linux = useMemo(() => windows.filter((w) => w.local_runner === "factory-linux"), [windows]);
  const macWindows = useMemo(
    () => windows.filter((w) => w.local_runner === "factory-mac"),
    [windows],
  );
  const load = useMemo(() => {
    const byTime = gpuUse.map((p) => [p.ts_ms, p.utilization_percent] as const);
    return gpu.map((point) => {
      // The nearest GPU sample at or before this point.
      let utilization: number | null = null;
      for (const [ts, value] of byTime) {
        if (ts > point.ts_ms) break;
        utilization = value ?? null;
      }
      return { ts_ms: point.ts_ms, cpu: point.cpu_percent.avg, gpu: utilization };
    });
  }, [gpu, gpuUse]);
  const memory = useMemo(
    () =>
      gpu.map((p) => ({
        ts_ms: p.ts_ms,
        memory: p.memory_used_bytes.avg == null ? null : p.memory_used_bytes.avg / GIB,
      })),
    [gpu],
  );
  const queue = useMemo(
    () => samples.map((s) => ({ ts_ms: s.ts_ms, queued: s.queued, busy: s.runners_busy })),
    [samples],
  );
  const macLoad = useMemo(
    () => (mac ?? []).map((p) => ({ ts_ms: p.ts_ms, cpu: p.cpu_percent.avg })),
    [mac],
  );
  return (
    <div className="ci-chart-grid">
      <HostChart
        title="factory-gpu CPU and GPU"
        data={load}
        series={[
          { key: "cpu", label: "CPU %" },
          { key: "gpu", label: "GPU %", dashed: true },
        ]}
        windows={linux}
        domain={[0, 100]}
        unit="0–100%"
      />
      <HostChart
        title="factory-gpu memory used"
        data={memory}
        series={[{ key: "memory", label: "Memory GiB" }]}
        windows={linux}
        domain={[0, "auto"]}
        unit="GiB"
      />
      <HostChart
        title="Queue"
        data={queue}
        series={[
          { key: "queued", label: "Queued jobs" },
          { key: "busy", label: "Busy runners", dashed: true },
        ]}
        windows={[]}
        domain={[0, "auto"]}
        unit="count"
      />
      {mac ? (
        <HostChart
          title="factory-mac CPU"
          data={macLoad}
          series={[{ key: "cpu", label: "CPU %" }]}
          windows={macWindows}
          domain={[0, 100]}
          unit="0–100%"
        />
      ) : null}
    </div>
  );
}
