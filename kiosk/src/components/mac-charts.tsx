import { useMemo } from "react";
import { CartesianGrid, Line, LineChart, XAxis, YAxis } from "recharts";
import type { MacPoint } from "../api/types";
import { useChartMotion } from "../lib/motion";
import { time } from "../lib/format";
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "./ui/chart";

type Row = { ts_ms: number } & Partial<Record<string, number | null>>;
type Spec = {
  title: string;
  caption: string;
  /** `right` plots the series on its own right-hand axis, for a count beside a percentage. */
  series: { key: string; label: string; muted?: boolean; right?: boolean }[];
  domain: [number | "auto", number | "auto"];
  step?: boolean;
};

const GIB = 1024 ** 3;

const specs: Spec[] = [
  {
    title: "Data volume",
    caption: "% free · the one alert: under 10 % for 10 min, clears at 15 %",
    series: [{ key: "data_free_percent", label: "Free (%)" }],
    domain: [0, 100],
  },
  {
    title: "Memory",
    caption: "% free · pressure level muted, right: 0 normal, 1 warning, 2 critical",
    series: [
      { key: "memory_free_percent", label: "Free (%)" },
      { key: "memory_pressure_level", label: "Pressure level", muted: true, right: true },
    ],
    domain: [0, 100],
  },
  {
    title: "Thermal pressure",
    caption: "0 nominal, 1 moderate, 2 heavy, 3 trapping, 4 sleeping",
    series: [{ key: "thermal_level", label: "Level" }],
    domain: [0, 4],
    step: true,
  },
  {
    title: "Failures",
    caption: "Failed launchd jobs · crash reports in 24 h muted · updates pending dashed",
    series: [
      { key: "failed_jobs", label: "Failed jobs" },
      { key: "crashes_24h", label: "Crashes, 24 h", muted: true },
      { key: "updates_pending", label: "Updates pending", muted: true, right: true },
    ],
    domain: [0, "auto"],
    step: true,
  },
  {
    title: "Xcode",
    caption: "DerivedData GiB · simulators dashed, right",
    series: [
      { key: "derived_data_gib", label: "DerivedData (GiB)" },
      { key: "simulators", label: "Simulators", muted: true, right: true },
    ],
    domain: [0, "auto"],
  },
  {
    title: "GitHub runner",
    caption: "1 = running a job · listener online muted",
    series: [
      { key: "runner_busy", label: "Busy" },
      { key: "runner_online", label: "Online", muted: true },
    ],
    domain: [0, 1],
    step: true,
  },
];

/** Chart values: bytes as GiB and states as 0/1, null when unknown. */
function values(point: MacPoint): Record<string, number | null> {
  const flag = (value: boolean | null | undefined) => (value == null ? null : value ? 1 : 0);
  return {
    ...(point as unknown as Record<string, number | null>),
    derived_data_gib: point.derived_data_bytes == null ? null : point.derived_data_bytes / GIB,
    runner_busy: flag(point.runner_busy),
    runner_online: flag(point.runner_online),
  };
}

const margin = { left: 0, right: 12, top: 14, bottom: 0 };
const RIGHT = "right";

export default function MacCharts({ history, now }: { history: MacPoint[]; now: number }) {
  const animation = useChartMotion();
  // Same history, same array: the page's per-second clock must not restart the tween.
  const data = useMemo<Row[]>(
    () =>
      history.map((point) => {
        const row = values(point);
        return {
          ts_ms: point.ts_ms,
          ...Object.fromEntries(
            specs.flatMap((spec) => spec.series.map((s) => [s.key, row[s.key] ?? null])),
          ),
        };
      }),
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
            aria-label={`Mac ${spec.title} history`}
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
