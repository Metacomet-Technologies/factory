import { useMemo } from "react";
import { Area, CartesianGrid, ComposedChart, Line, ReferenceLine, XAxis, YAxis } from "recharts";
import { useChartMotion } from "../lib/motion";
import { time } from "../lib/format";
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "./ui/chart";

export type SeriesPoint = { ts_ms: number } & Record<string, number | null>;

export type Series = {
  key: string;
  label: string;
  /** Teal for the main series, muted for the second, foreground dashed for the third. */
  look: "accent" | "muted" | "dashed";
  /** A filled area (utilization, memory) instead of a line (temperatures). */
  area?: boolean | undefined;
};

const STROKE = {
  accent: "var(--accent-text)",
  muted: "var(--muted-foreground)",
  dashed: "var(--foreground)",
} as const;

/**
 * A details page's trend card chart: up to three series on one 0–100 axis, drawn with gaps
 * where samples are missing (a gap longer than two sample intervals breaks the line, never
 * drops to zero), dashed threshold guides with their labels, a legend under the chart and a
 * text summary of the first series for screen readers.
 */
export default function SeriesChart({
  data,
  series,
  guides = [],
  domain = [0, 100],
  unit,
  summary,
  now,
}: {
  data: SeriesPoint[];
  series: Series[];
  guides?: { y: number; label: string; tone: "warn" | "fail" }[] | undefined;
  domain?: [number | "auto", number | "auto"] | undefined;
  /** The first series' unit in the text summary; "%" unless its label says °C. */
  unit?: string | undefined;
  /** "CPU 24 h" becomes "CPU 24 h: average 4%, peak 62%". */
  summary: string;
  now: number;
}) {
  const motion = useChartMotion();
  // Break the line where consecutive points are more than two intervals apart.
  const points = useMemo(() => {
    const steps = data.slice(1).map((point, i) => point.ts_ms - data[i]!.ts_ms);
    const interval = Math.min(...steps.filter((step) => step > 0), Infinity);
    const out: SeriesPoint[] = [];
    data.forEach((point, i) => {
      const previous = data[i - 1];
      if (previous && Number.isFinite(interval) && point.ts_ms - previous.ts_ms > 2 * interval) {
        const gap: SeriesPoint = { ts_ms: previous.ts_ms + interval };
        for (const s of series) gap[s.key] = null;
        out.push(gap);
      }
      out.push(point);
    });
    return out;
  }, [data, series]);
  const main = series[0]!;
  const values = data.flatMap((point) =>
    typeof point[main.key] === "number" ? [point[main.key] as number] : [],
  );
  const average = values.length
    ? Math.round(values.reduce((sum, value) => sum + value, 0) / values.length)
    : null;
  const peak = values.length ? Math.round(Math.max(...values)) : null;
  const suffix = unit ?? (main.label.includes("°C") ? " °C" : "%");
  const start = data[0]?.ts_ms ?? now;
  const span = now - start;
  return (
    <figure className="series-chart">
      <ChartContainer
        config={Object.fromEntries(
          series.map((s) => [s.key, { label: s.label, color: STROKE[s.look] }]),
        )}
        className="series-chart-plot"
        role="img"
        aria-label={
          average == null
            ? `${summary}: no readings`
            : `${summary}: average ${average}${suffix}, peak ${peak}${suffix}`
        }
      >
        <ComposedChart
          data={points}
          accessibilityLayer
          margin={{ left: 0, right: 8, top: 14, bottom: 0 }}
        >
          <CartesianGrid vertical={false} strokeDasharray="3 5" />
          <XAxis
            dataKey="ts_ms"
            type="number"
            domain={[start, now]}
            tickFormatter={(value: number) =>
              span <= 36 * 3_600_000
                ? time(value).slice(0, 5)
                : new Date(value).toLocaleDateString(undefined, { month: "short", day: "numeric" })
            }
            minTickGap={48}
            tickLine={false}
          />
          <YAxis
            width={32}
            domain={domain}
            allowDataOverflow
            tickLine={false}
            axisLine={false}
            tickCount={5}
          />
          <ChartTooltip
            content={<ChartTooltipContent />}
            labelFormatter={(_, items) =>
              new Date(Number(items[0]?.payload?.ts_ms)).toLocaleString()
            }
          />
          {guides.map((guide) => (
            <ReferenceLine
              key={guide.label}
              y={guide.y}
              stroke={`var(--${guide.tone})`}
              strokeDasharray="4 4"
              ifOverflow="extendDomain"
              label={{
                value: guide.label,
                position: guide.tone === "fail" ? "insideTopRight" : "insideBottomRight",
                fill: `var(--${guide.tone})`,
                fontSize: 10,
              }}
            />
          ))}
          {series.map((s) =>
            s.area ? (
              <Area
                key={s.key}
                dataKey={s.key}
                type="monotone"
                stroke={STROKE[s.look]}
                fill={STROKE[s.look]}
                fillOpacity={0.14}
                strokeWidth={2}
                connectNulls={false}
                dot={false}
                activeDot={{ r: 3, strokeWidth: 0 }}
                {...motion}
              />
            ) : (
              <Line
                key={s.key}
                dataKey={s.key}
                type="monotone"
                stroke={STROKE[s.look]}
                strokeWidth={s.look === "dashed" ? 1.5 : 2}
                {...(s.look === "dashed" ? { strokeDasharray: "5 3" } : {})}
                connectNulls={false}
                dot={points.length === 1}
                activeDot={{ r: 3, strokeWidth: 0 }}
                {...motion}
              />
            ),
          )}
        </ComposedChart>
      </ChartContainer>
      <figcaption className="series-legend">
        {series.map((s) => (
          <span key={s.key}>
            <i data-look={s.look} aria-hidden="true" />
            {s.label}
          </span>
        ))}
      </figcaption>
    </figure>
  );
}
