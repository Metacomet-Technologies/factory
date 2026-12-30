import { useMemo } from "react";
import { CartesianGrid, Line, LineChart, XAxis, YAxis } from "recharts";
import type { PlatformPoint } from "../api/types";
import { useChartMotion } from "../lib/motion";
import { time } from "../lib/format";
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "./ui/chart";

type Row = { ts_ms: number } & Partial<Record<string, number | null>>;
type Spec = {
  title: string;
  caption: string;
  /** `right` plots the series on its own right-hand axis, for a count beside a percentage. */
  series: { key: keyof PlatformPoint; label: string; muted?: boolean; right?: boolean }[];
  domain: [number | "auto", number | "auto"];
  step?: boolean;
};

const specs: Spec[] = [
  {
    title: "Battery",
    caption:
      "Health, % of design · charge limit muted · cycles dashed, right · alerts on a 5-point drop",
    series: [
      { key: "battery_health_percent", label: "Health (%)" },
      { key: "charge_limit_percent", label: "Charge limit (%)", muted: true },
      { key: "battery_cycle_count", label: "Cycles", muted: true, right: true },
    ],
    domain: ["auto", "auto"],
  },
  {
    title: "Temperatures",
    caption: "°C · CPU package, discrete GPU muted",
    series: [
      { key: "cpu_package_c", label: "CPU package (°C)" },
      { key: "gpu_temp_c", label: "GPU (°C)", muted: true },
    ],
    domain: ["auto", "auto"],
  },
  {
    title: "Memory pressure",
    caption: "% of time stalled, 10 s average · full muted",
    series: [
      { key: "memory_some_avg10", label: "Some (%)" },
      { key: "memory_full_avg10", label: "Full (%)", muted: true },
    ],
    domain: [0, "auto"],
  },
  {
    title: "Thermal throttling",
    caption: "New throttle events per point · package muted",
    series: [
      { key: "core_throttle_events", label: "Core events" },
      { key: "package_throttle_events", label: "Package events", muted: true },
    ],
    domain: [0, "auto"],
    step: true,
  },
];

const margin = { left: 0, right: 12, top: 14, bottom: 0 };
const RIGHT = "right";

export default function PlatformCharts({
  history,
  now,
}: {
  history: PlatformPoint[];
  now: number;
}) {
  const animation = useChartMotion();
  // Same history, same array: the page's per-second clock must not restart the tween.
  const data = useMemo<Row[]>(
    () =>
      history.map((point) => ({
        ts_ms: point.ts_ms,
        ...Object.fromEntries(
          specs.flatMap((spec) =>
            spec.series.map((s) => [s.key, (point[s.key] as number | null | undefined) ?? null]),
          ),
        ),
      })),
    [history],
  );
  const span = now - (data[0]?.ts_ms ?? now);
  return (
    <div className="gpu-chart-grid">
      {specs.map((spec) => (
        <figure key={spec.title} className="gpu-chart">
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
            aria-label={`Laptop ${spec.title} history`}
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
              <YAxis width={44} domain={spec.domain} allowDecimals={!spec.step} />
              {spec.series.some((s) => s.right) && (
                <YAxis
                  yAxisId={RIGHT}
                  orientation="right"
                  width={44}
                  domain={["auto", "auto"]}
                  allowDecimals={false}
                />
              )}
              <ChartTooltip
                content={<ChartTooltipContent />}
                labelFormatter={(_, items) =>
                  new Date(Number(items[0]?.payload?.ts_ms)).toLocaleString()
                }
              />
              {spec.series.map((s) => (
                <Line
                  key={s.key}
                  dataKey={s.key}
                  {...(s.right && { yAxisId: RIGHT, strokeDasharray: "4 4" })}
                  type={spec.step ? "stepAfter" : "monotone"}
                  stroke={s.muted ? "var(--muted-foreground)" : "var(--accent-text)"}
                  strokeWidth={2}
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
