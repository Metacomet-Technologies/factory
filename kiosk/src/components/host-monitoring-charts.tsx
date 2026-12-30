import { useMemo } from "react";
import { CartesianGrid, Line, LineChart, XAxis, YAxis } from "recharts";
import type { MonitoringPoint, RunnerStatus } from "../api/types";
import { useChartMotion } from "../lib/motion";
import { time } from "../lib/format";
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "./ui/chart";

type Row = MonitoringPoint & { runner: number | null };
type Series = { key: Extract<keyof Row, string>; label: string; muted?: boolean; dashed?: boolean };
type Spec = {
  title: string;
  caption: string;
  series: Series[];
  domain: [number | "auto", number | "auto"];
  step?: boolean;
  ticks?: string[];
  wide?: boolean;
};

/** amp-runner states on one axis, quiet at the bottom. */
const runnerRows: RunnerStatus[] = ["stopped", "idle", "busy", "failing"];

const specs: Spec[] = [
  {
    title: "CPU & I/O pressure",
    caption: "% of time stalled, 10 s average · I/O muted, I/O full dashed",
    series: [
      { key: "cpu_some_avg10", label: "CPU some (%)" },
      { key: "io_some_avg10", label: "I/O some (%)", muted: true },
      { key: "io_full_avg10", label: "I/O full (%)", muted: true, dashed: true },
    ],
    domain: [0, "auto"],
  },
  {
    title: "Memory pressure",
    caption: "% of time stalled, 10 s average · full (every task stalled) dashed",
    series: [
      { key: "memory_some_avg10", label: "Memory some (%)" },
      { key: "memory_full_avg10", label: "Memory full (%)", dashed: true },
    ],
    domain: [0, "auto"],
  },
  {
    title: "Journal errors",
    caption: "Entries at priority err or worse, per minute",
    series: [{ key: "journal_errors_per_min", label: "Errors / min" }],
    domain: [0, "auto"],
  },
  {
    title: "Ollama response time",
    caption: "GET /api/tags in ms · gaps are failed probes",
    series: [{ key: "ollama_latency_ms", label: "Latency (ms)" }],
    domain: [0, "auto"],
  },
  {
    title: "amp-runner",
    caption: "Busy when running a tool or other work process",
    series: [{ key: "runner", label: "State" }],
    domain: [-0.5, runnerRows.length - 0.5],
    step: true,
    ticks: runnerRows,
    wide: true,
  },
];

const margin = { left: 0, right: 12, top: 14, bottom: 0 };

export default function HostMonitoringCharts({
  history,
  now,
}: {
  history: MonitoringPoint[];
  now: number;
}) {
  const animation = useChartMotion();
  // Same history, same array: the page's per-second clock must not restart the tween.
  const data = useMemo<Row[]>(
    () =>
      history.map((point) => {
        const row = point.amp_runner == null ? -1 : runnerRows.indexOf(point.amp_runner);
        return { ...point, runner: row < 0 ? null : row };
      }),
    [history],
  );
  const span = now - (data[0]?.ts_ms ?? now);
  const tooltip = (
    <ChartTooltip
      content={<ChartTooltipContent />}
      labelFormatter={(_, items) => new Date(Number(items[0]?.payload?.ts_ms)).toLocaleString()}
    />
  );
  return (
    <div className="gpu-chart-grid">
      {specs.map((spec) => (
        <figure key={spec.title} className={spec.wide ? "gpu-chart gpu-chart-wide" : "gpu-chart"}>
          <figcaption>
            <strong>{spec.title}</strong> <span className="muted">{spec.caption}</span>
          </figcaption>
          <ChartContainer
            config={Object.fromEntries(
              spec.series.map((s) => [
                s.key,
                {
                  label: s.label,
                  color: s.muted ? "var(--muted-foreground)" : "var(--accent-text)",
                },
              ]),
            )}
            className="gpu-detail-chart"
            aria-label={`${spec.title} history`}
          >
            <LineChart data={data} accessibilityLayer margin={margin}>
              <CartesianGrid vertical={false} strokeDasharray="3 4" />
              <XAxis
                dataKey="ts_ms"
                type="number"
                domain={["dataMin", now]}
                tickFormatter={(value: number) =>
                  span <= 86_400_000
                    ? time(value).slice(0, 5)
                    : new Date(value).toLocaleDateString(undefined, {
                        month: "short",
                        day: "numeric",
                      })
                }
                minTickGap={60}
              />
              {spec.ticks ? (
                <YAxis
                  width={64}
                  domain={spec.domain}
                  ticks={spec.ticks.map((_, index) => index)}
                  tickFormatter={(index: number) => spec.ticks?.[index] ?? ""}
                  interval={0}
                />
              ) : (
                <YAxis width={44} domain={spec.domain} />
              )}
              {spec.ticks ? (
                <ChartTooltip
                  content={
                    <ChartTooltipContent
                      formatter={(value) => (
                        <div className="flex w-full justify-between gap-2">
                          <span className="text-muted-foreground">State</span>
                          <span>{spec.ticks?.[Number(value)] ?? "unknown"}</span>
                        </div>
                      )}
                    />
                  }
                  labelFormatter={(_, items) =>
                    new Date(Number(items[0]?.payload?.ts_ms)).toLocaleString()
                  }
                />
              ) : (
                tooltip
              )}
              {spec.series.map((s) => (
                <Line
                  key={s.key}
                  dataKey={s.key}
                  type={spec.step ? "stepAfter" : "monotone"}
                  stroke={s.muted ? "var(--muted-foreground)" : "var(--accent-text)"}
                  strokeWidth={s.dashed ? 1.5 : 2}
                  {...(s.dashed ? { strokeDasharray: "5 3" } : {})}
                  dot={data.length === 1}
                  connectNulls={false}
                  {...animation}
                />
              ))}
            </LineChart>
          </ChartContainer>
        </figure>
      ))}
    </div>
  );
}
