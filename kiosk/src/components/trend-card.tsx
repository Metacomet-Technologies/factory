import { lazy, Suspense, type ComponentProps, type ReactNode } from "react";
import { Activity } from "lucide-react";
import { ResourceState } from "./sections";
import { Panel } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import type { SeriesPoint } from "./summary-charts";

const SeriesChart = lazy(() => import("./summary-charts"));

/**
 * A trend card on a details page: title, the window it covers, a range toggle, then the
 * chart, or the skeleton on first load, the error, or "No history yet for this window."
 */
export function TrendCard<R extends string>({
  title,
  subtitle,
  range,
  ranges,
  setRange,
  rangeLabel,
  loading = false,
  error = null,
  empty = "No history yet for this window.",
  data,
  chart,
  note,
  id,
  ariaLabel,
  index,
  className,
}: {
  title: ReactNode;
  subtitle: ReactNode;
  range?: R | undefined;
  ranges?: readonly R[] | undefined;
  setRange?: ((range: R) => void) | undefined;
  rangeLabel?: string | undefined;
  loading?: boolean | undefined;
  error?: string | null | undefined;
  empty?: string | undefined;
  data: SeriesPoint[] | null;
  chart: Omit<ComponentProps<typeof SeriesChart>, "data">;
  note?: ReactNode | undefined;
  id?: string | undefined;
  /** The region's name when `title` is not plain text. */
  ariaLabel?: string | undefined;
  index?: number | undefined;
  className?: string | undefined;
}) {
  const hasData = data != null && data.length > 0;
  return (
    <Panel
      id={id}
      aria-label={ariaLabel ?? (typeof title === "string" ? title : undefined)}
      title={title}
      subtitle={subtitle}
      icon={<Activity />}
      index={index}
      className={className ?? "trend-card"}
      action={
        range && ranges && setRange ? (
          <RangeToggle
            value={range}
            options={ranges}
            onChange={setRange}
            label={rangeLabel ?? `${typeof title === "string" ? title : "History"} range`}
          />
        ) : undefined
      }
    >
      {(loading && !hasData) || (error && !hasData) ? (
        <ResourceState loading={loading && !hasData} error={error} />
      ) : !hasData ? (
        <p className="empty trend-empty">{empty}</p>
      ) : (
        <Suspense fallback={<ResourceState loading error={null} />}>
          <SeriesChart data={data} {...chart} />
        </Suspense>
      )}
      {note}
    </Panel>
  );
}
