import type { ComponentProps, ReactNode } from "react";
import { CircleCheck, CircleHelp, Clock, OctagonX, Power, TriangleAlert } from "lucide-react";
import { cn } from "@/lib/utils";
import { STATUS_TONE, STATUS_WORD, statusText, type Assessment, type Status } from "@/lib/status";

export type Tone = "ok" | "warn" | "fail" | "neutral" | "accent";

/**
 * StatusChip: tinted pill for state words (Online, Failing, Stale, 2 / 3 online).
 * Tone colors are the semantic tokens; the tint keeps AA text contrast in both themes.
 * `fail` is the one solid chip (the brand never fills) and carries the Down octagon unless
 * `icon={false}`. `dot` adds a leading status dot; `pulse` draws a steady ring
 * around it for live and alarm states. The ring does not animate.
 */
export function StatusChip({
  tone = "neutral",
  dot = false,
  pulse = false,
  icon = true,
  className,
  children,
  ...props
}: ComponentProps<"span"> & {
  tone?: Tone | undefined;
  dot?: boolean | undefined;
  pulse?: boolean | undefined;
  icon?: boolean | undefined;
  children: ReactNode;
}) {
  return (
    <span
      data-slot="chip"
      data-tone={tone}
      className={cn("chip", tone !== "neutral" && tone !== "accent" && `status-${tone}`, className)}
      {...props}
    >
      {tone === "fail" && icon && <OctagonX aria-hidden="true" size={14} />}
      {dot && <span className={cn("chip-dot", pulse && "chip-dot-pulse")} aria-hidden="true" />}
      {children}
    </span>
  );
}

/** Inline status text without a pill (table cells, dense rows). */
export function StatusText({
  tone,
  className,
  ...props
}: ComponentProps<"span"> & { tone: Exclude<Tone, "neutral"> }) {
  return (
    <span
      className={cn(tone === "accent" ? "accent-text" : `status-${tone}`, className)}
      {...props}
    />
  );
}

const STATUS_ICON: Record<Status, typeof CircleCheck> = {
  healthy: CircleCheck,
  degraded: TriangleAlert,
  down: OctagonX,
  stale: Clock,
  unknown: CircleHelp,
  off: Power,
};

/** The status vocabulary's icon on its own, for rows that already say the word. */
export function StatusIcon({ status, size = 14 }: { status: Status; size?: number }) {
  const Icon = STATUS_ICON[status];
  return <Icon aria-hidden="true" size={size} />;
}

/**
 * StatusBadge: one status in the dashboard's vocabulary (lib/status.ts) as a chip with its
 * icon and word, plus the reason or "last seen" time: "Degraded · disk 88%". Down is filled,
 * Healthy and Degraded tinted, and Stale, Unknown and Off outlined in muted text. `named`
 * puts `subject` in front ("CI · Down · 65% pass over 7 days"); `brief` shows only the word
 * where space is short, and screen readers still hear the reason.
 */
export function StatusBadge({
  assessment,
  now,
  subject,
  named = false,
  brief = false,
  label,
  className,
}: {
  assessment: Assessment;
  now: number;
  subject?: string | undefined;
  named?: boolean | undefined;
  brief?: boolean | undefined;
  /** A domain word in place of the status word, such as "Passed" for a CI run. */
  label?: string | undefined;
  className?: string | undefined;
}) {
  const word = label ?? STATUS_WORD[assessment.status];
  const full = label
    ? statusText(assessment, now).replace(STATUS_WORD[assessment.status], label)
    : statusText(assessment, now);
  const shown = brief ? word : full;
  return (
    <StatusChip
      tone={STATUS_TONE[assessment.status]}
      icon={false}
      data-status={assessment.status}
      className={className}
      title={assessment.seenMs ? `${full} (${new Date(assessment.seenMs).toLocaleString()})` : full}
    >
      <StatusIcon status={assessment.status} />
      <span className="chip-text">
        {named && subject ? (
          <>
            {subject} · {shown}
          </>
        ) : (
          <>
            {subject && <span className="sr-only">{subject}: </span>}
            {shown}
          </>
        )}
        {brief && full !== word && <span className="sr-only">{full.slice(word.length)}</span>}
      </span>
    </StatusChip>
  );
}
