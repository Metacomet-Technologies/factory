import { useMemo } from "react";
import { CartesianGrid, Line, LineChart, XAxis, YAxis } from "recharts";
import type { KvmPoint } from "../api/types";
import { useChartMotion } from "../lib/motion";
import { time } from "../lib/format";
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "./ui/chart";

/** Throttling flags as timeline rows: a flag draws on its own row only while active. */
const flags = ["undervoltage", "freq_capped", "throttled"] as const;
const flagLabel: Record<(typeof flags)[number], string> = {
  undervoltage: "Undervoltage",
  freq_capped: "Freq capped",
  throttled: "Throttled",
};

type Row = { ts_ms: number } & Partial<Record<string, number | null>>;
type Spec = {
  title: string;
  caption: string;
  series: { key: string; label: string; muted?: boolean }[];
  domain: [number | "auto", number | "auto"];
  rows?: string[];
};

const specs: Spec[] = [
  {
    title: "CPU temperature",
    caption: "°C reported by kvmd · alerts at 80 °C sustained",
    series: [{ key: "cpu_temp_c", label: "CPU (°C)" }],
    domain: ["auto", "auto"],
  },
  {
    title: "CPU & memory",
    caption: "% · memory muted",
    series: [
      { key: "cpu_percent", label: "CPU (%)" },
      { key: "memory_percent", label: "Memory (%)", muted: true },
    ],
    domain: [0, 100],
  },
  {
    title: "Throttling",
    caption: "Rows show when a kvmd flag was active · gaps are unreachable samples",
    series: flags.map((flag) => ({ key: flag, label: flagLabel[flag] })),
    domain: [-0.5, flags.length - 0.5],
    rows: flags.map((flag) => flagLabel[flag]),
  },
];

const margin = { left: 0, right: 12, top: 14, bottom: 0 };

export default function KvmCharts({ history, now }: { history: KvmPoint[]; now: number }) {
  const animation = useChartMotion();
  // Same history, same array: the page's per-second clock must not restart the tween.
  const data = useMemo<Row[]>(
    () =>
      history.map((point) => ({
        ts_ms: point.ts_ms,
        cpu_temp_c: point.cpu_temp_c ?? null,
        cpu_percent: point.cpu_percent ?? null,
        memory_percent: point.memory_percent ?? null,
        ...Object.fromEntries(
          flags.map((flag, row) => [flag, point[flag] === true ? row : null] as const),
        ),
      })),
    [history],
  );
  const span = now - (data[0]?.ts_ms ?? now);
  return (
    <div className="gpu-chart-grid">
      {specs.map((spec) => (
        <figure key={spec.title} className={spec.rows ? "gpu-chart gpu-chart-wide" : "gpu-chart"}>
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
            aria-label={`PiKVM ${spec.title} history`}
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
              {spec.rows ? (
                <YAxis
                  width={96}
                  domain={spec.domain}
                  ticks={spec.rows.map((_, index) => index)}
                  tickFormatter={(index: number) => spec.rows?.[index] ?? ""}
                  interval={0}
                />
              ) : (
                <YAxis width={44} domain={spec.domain} />
              )}
              <ChartTooltip
                content={
                  spec.rows ? (
                    <ChartTooltipContent
                      formatter={(_, name) => (
                        <div className="flex w-full justify-between gap-2">
                          <span>{flagLabel[name as (typeof flags)[number]] ?? String(name)}</span>
                          <span className="text-muted-foreground">active</span>
                        </div>
                      )}
                    />
                  ) : (
                    <ChartTooltipContent />
                  )
                }
                labelFormatter={(_, items) =>
                  new Date(Number(items[0]?.payload?.ts_ms)).toLocaleString()
                }
              />
              {spec.series.map((s) => (
                <Line
                  key={s.key}
                  dataKey={s.key}
                  type={spec.rows ? "stepAfter" : "monotone"}
                  stroke={s.muted ? "var(--muted-foreground)" : "var(--accent-text)"}
                  strokeWidth={spec.rows ? 4 : 2}
                  // A lone active sample has no neighbour to draw a segment to.
                  dot={spec.rows ? { r: 3 } : data.length === 1}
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
