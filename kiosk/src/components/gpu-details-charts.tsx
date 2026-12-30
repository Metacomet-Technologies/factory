import { useMemo } from "react";
import {
  CartesianGrid,
  Line,
  LineChart,
  ReferenceArea,
  ReferenceLine,
  Scatter,
  ScatterChart,
  XAxis,
  YAxis,
} from "recharts";
import type { GpuDetailPoint, GpuFlag } from "../api/types";
import { useChartMotion } from "../lib/motion";
import { time } from "../lib/format";
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "./ui/chart";

type Key = Extract<keyof GpuDetailPoint, string>;
type Series = { key: Key; label: string; muted?: boolean; dashed?: boolean };
type Spec = {
  title: string;
  caption: string;
  series: Series[];
  domain: [number | "auto", number | "auto"];
  step?: boolean;
  flag?: GpuFlag["key"];
};

/** Hardware slowdown reasons alert when sustained; the rest are chart only. */
const HW_REASONS = ["hw_slowdown", "hw_thermal_slowdown", "hw_power_brake_slowdown"];

const specs: Spec[] = [
  {
    title: "Power",
    caption: "Draw in watts · limit dashed",
    series: [
      { key: "power_w", label: "Draw (W)" },
      { key: "power_limit_w", label: "Limit (W)", muted: true, dashed: true },
    ],
    domain: [0, "auto"],
  },
  {
    title: "Clocks",
    caption: "MHz · graphics and memory, max dashed",
    series: [
      { key: "clock_graphics_mhz", label: "Graphics (MHz)" },
      { key: "clock_memory_mhz", label: "Memory (MHz)", muted: true },
      { key: "clock_graphics_max_mhz", label: "Graphics max", dashed: true },
      { key: "clock_memory_max_mhz", label: "Memory max", muted: true, dashed: true },
    ],
    domain: [0, "auto"],
  },
  {
    title: "Fan",
    caption: "Percent",
    series: [{ key: "fan_percent", label: "Fan (%)" }],
    domain: [0, 100],
  },
  {
    title: "P-state",
    caption: "P0 fastest · P8 expected at idle",
    series: [{ key: "pstate", label: "P-state" }],
    domain: [0, 12],
    step: true,
    flag: "pstate_not_idle",
  },
  {
    title: "PCIe link",
    caption: "Generation · max dashed · meaningful only under load",
    series: [
      { key: "pcie_gen", label: "Gen" },
      { key: "pcie_gen_max", label: "Gen max", muted: true, dashed: true },
    ],
    domain: [0, 5],
    step: true,
  },
  {
    title: "Encoder / decoder",
    caption: "Percent · decoder muted",
    series: [
      { key: "encoder_percent", label: "Encoder (%)" },
      { key: "decoder_percent", label: "Decoder (%)", muted: true },
    ],
    domain: [0, 100],
  },
];

const margin = { left: 0, right: 12, top: 14, bottom: 0 };

function axis(data: GpuDetailPoint[], now: number) {
  const span = now - (data[0]?.ts_ms ?? now);
  return (
    <XAxis
      dataKey="ts_ms"
      type="number"
      domain={["dataMin", now]}
      tickFormatter={(value: number) =>
        span <= 86_400_000
          ? time(value).slice(0, 5)
          : new Date(value).toLocaleDateString(undefined, { month: "short", day: "numeric" })
      }
      minTickGap={60}
    />
  );
}

export default function GpuDetailsCharts({
  history,
  flags,
  now,
}: {
  history: GpuDetailPoint[];
  flags: GpuFlag[];
  now: number;
}) {
  const animation = useChartMotion();
  // One row per reason seen in range, so the reasons chart stays readable.
  const { reasons, events } = useMemo(() => {
    const reasons = [
      ...new Set(history.flatMap((point) => point.clock_event_reasons ?? [])),
    ].sort();
    return {
      reasons,
      events: history.flatMap((point) =>
        (point.clock_event_reasons ?? []).map((reason) => ({
          ts_ms: point.ts_ms,
          row: reasons.indexOf(reason),
          reason,
          hw: HW_REASONS.includes(reason),
        })),
      ),
    };
  }, [history]);
  const tooltip = (
    <ChartTooltip
      content={<ChartTooltipContent />}
      labelFormatter={(_, items) => new Date(Number(items[0]?.payload?.ts_ms)).toLocaleString()}
    />
  );
  return (
    <div className="gpu-chart-grid">
      {specs.map((spec) => {
        const flag = flags.find((f) => f.key === spec.flag);
        return (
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
              aria-label={`GPU ${spec.title.toLowerCase()} history`}
            >
              <LineChart data={history} accessibilityLayer margin={margin}>
                <CartesianGrid vertical={false} strokeDasharray="3 4" />
                {axis(history, now)}
                <YAxis width={44} domain={spec.domain} allowDecimals={false} />
                {tooltip}
                {spec.title === "P-state" && (
                  <ReferenceLine
                    y={8}
                    stroke="var(--muted-foreground)"
                    strokeDasharray="3 3"
                    label={{
                      value: "P8 idle",
                      position: "insideTopRight",
                      fill: "var(--muted-foreground)",
                      fontSize: 10,
                    }}
                  />
                )}
                {flag && (
                  <ReferenceArea
                    x1={flag.since_ms}
                    x2={now}
                    fill="var(--warn)"
                    fillOpacity={0.15}
                    ifOverflow="hidden"
                  />
                )}
                {spec.series.map((s) => (
                  <Line
                    key={s.key}
                    dataKey={s.key}
                    type={spec.step ? "stepAfter" : "monotone"}
                    stroke={s.muted ? "var(--muted-foreground)" : "var(--accent-text)"}
                    strokeWidth={s.dashed ? 1.5 : 2}
                    {...(s.dashed ? { strokeDasharray: "5 3" } : {})}
                    dot={history.length === 1}
                    connectNulls={false}
                    {...animation}
                  />
                ))}
              </LineChart>
            </ChartContainer>
          </figure>
        );
      })}
      <figure className="gpu-chart gpu-chart-wide">
        <figcaption>
          <strong>Clock event reasons</strong>{" "}
          <span className="muted">
            Hardware slowdown in the warning color; alerts only after 5 min sustained
          </span>
        </figcaption>
        {reasons.length === 0 ? (
          <p className="empty">No clock event reasons reported in this range.</p>
        ) : (
          <ChartContainer
            config={{
              hw: { label: "Hardware slowdown", color: "var(--warn)" },
              other: { label: "Other reason", color: "var(--accent-text)" },
            }}
            className="gpu-detail-chart"
            style={{ height: `${Math.max(90, 34 + reasons.length * 22)}px` }}
            aria-label="GPU clock event reasons history"
          >
            <ScatterChart accessibilityLayer margin={margin}>
              <CartesianGrid vertical={false} strokeDasharray="3 4" />
              {axis(history, now)}
              <YAxis
                type="number"
                dataKey="row"
                domain={[-0.5, reasons.length - 0.5]}
                ticks={reasons.map((_, index) => index)}
                tickFormatter={(index: number) => (reasons[index] ?? "").replaceAll("_", " ")}
                width={150}
                interval={0}
              />
              <Scatter
                name="Hardware slowdown"
                data={events.filter((event) => event.hw)}
                fill="var(--warn)"
                shape="square"
                {...animation}
              />
              <Scatter
                name="Other reason"
                data={events.filter((event) => !event.hw)}
                fill="var(--accent-text)"
                shape="square"
                {...animation}
              />
            </ScatterChart>
          </ChartContainer>
        )}
      </figure>
    </div>
  );
}
