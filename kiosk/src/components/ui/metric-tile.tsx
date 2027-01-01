import type { CSSProperties, ReactNode } from "react";
import { cn } from "@/lib/utils";
import { rank, STATUS_TONE, STATUS_WORD, statusText, type Assessment } from "@/lib/status";
import { MeterBar } from "./meter-bar";
import { Stat } from "./stat";
import { StatusIcon } from "./status-chip";

/**
 * MetricTile: one key indicator at the top of a details page. A label, a tabular value, an
 * optional meter with markers at the Degraded and Down limits, and a status line with its
 * icon and word ("Degraded · disk 88%") whenever the metric has a limit; `note` replaces
 * the words after the status ("All OK", "0 busy"). A stale or unknown reading keeps its
 * value in muted text with the Clock icon and "last seen", never a made-up number.
 */
export function MetricTile({
  label,
  value,
  format,
  suffix,
  assessment,
  note,
  meter,
  now,
}: {
  label: string;
  value: number | string | null | undefined;
  format?: ((value: number | null) => string) | undefined;
  suffix?: ReactNode | undefined;
  /** The metric's status; leave it out for a metric without limits. */
  assessment?: Assessment | null | undefined;
  /** Shown after the status word, or alone in muted text without a status. */
  note?: ReactNode | undefined;
  meter?:
    | {
        value: number | null | undefined;
        limits?: readonly number[] | undefined;
        /** Named markers in place of the Degraded and Down limits, such as a UPS's low charge. */
        markers?: { at: number; label: string }[] | undefined;
      }
    | undefined;
  now: number;
}) {
  const status = assessment?.status;
  const quiet = status != null && rank(status) === rank("stale");
  const tone = status ? STATUS_TONE[status] : undefined;
  return (
    <article
      data-slot="metric-tile"
      data-status={status}
      className={cn("tile metric-tile", quiet && "metric-quiet")}
      aria-label={label}
    >
      <Stat label={label} value={value} format={format} suffix={suffix} size="md" />
      {meter && (
        <MeterBar
          label={`${label} used`}
          value={meter.value}
          tone={
            quiet
              ? "muted"
              : tone === "fail"
                ? "fail"
                : tone === "warn"
                  ? "warn"
                  : meter.value == null
                    ? "muted"
                    : "accent"
          }
          markers={
            meter.markers ??
            (meter.limits ?? []).map((at, i) => ({
              at,
              label: i === 0 ? `Degraded at ${at}%` : `Down at ${at}%`,
            }))
          }
        />
      )}
      {assessment ? (
        <p className="metric-status" data-tone={tone}>
          <StatusIcon status={assessment.status} size={13} />
          <span>
            {note == null ? (
              statusText(assessment, now)
            ) : (
              <>
                {STATUS_WORD[assessment.status]} · {note}
              </>
            )}
          </span>
        </p>
      ) : note != null ? (
        <p className="metric-status muted">{note}</p>
      ) : null}
    </article>
  );
}

/** Metric tiles two across on phones, `columns` across from 1024 px. */
export function MetricGrid({
  columns = 4,
  className,
  children,
}: {
  columns?: number | undefined;
  className?: string | undefined;
  children: ReactNode;
}) {
  return (
    <div
      data-slot="metric-grid"
      className={cn("metric-grid", className)}
      style={{ "--metric-columns": columns } as CSSProperties}
    >
      {children}
    </div>
  );
}
