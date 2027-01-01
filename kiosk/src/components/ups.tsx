import { BatteryWarning, Battery, Plug } from "lucide-react";
import type { UpsCurrent } from "../api/types";
import { number } from "../lib/format";
import { buttonVariants } from "./ui/button";
import { cn } from "@/lib/utils";
import { Tooltip, TooltipContent, TooltipTrigger } from "./ui/tooltip";

type Props = { current: UpsCurrent | null | undefined; now: number; warnings?: string[] };
export type UpsLabel = "No data" | "Low battery" | "On battery" | "Replace battery" | "Online";
export function upsState({ current, now }: Props): UpsLabel {
  if (!current || now - current.ts_ms > 30_000) return "No data";
  if (current.low_battery) return "Low battery";
  if (current.on_battery) return "On battery";
  if (current.replace_battery) return "Replace battery";
  if (current.on_line) return "Online";
  return "No data";
}
export function upsTone(label: UpsLabel) {
  return label === "On battery" || label === "Low battery"
    ? "fail"
    : label === "Replace battery"
      ? "warn"
      : label === "Online"
        ? "ok"
        : "neutral";
}
export function runtime(seconds: number | null | undefined) {
  if (seconds == null) return "—";
  if (seconds >= 3600)
    return `${Math.floor(seconds / 3600)} h ${Math.floor((seconds % 3600) / 60)} m`;
  return `${Math.floor(seconds / 60)} m ${seconds % 60} s`;
}

export function UpsBadge(props: Props) {
  const label = upsState(props);
  const current = label === "No data" ? null : props.current;
  const alarm = label === "On battery" || label === "Low battery";
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <a
            href="/ups"
            data-slot="button"
            aria-label={`UPS: ${label}`}
            className={cn(
              buttonVariants({ variant: "ghost", size: "icon" }),
              alarm
                ? "status-fail"
                : label === "Replace battery"
                  ? "status-warn"
                  : label === "No data"
                    ? "muted"
                    : "status-ok",
            )}
          >
            {label === "No data" ? (
              <span className="ups-unknown-icon" aria-hidden="true">
                <Battery />
                <span>?</span>
              </span>
            ) : alarm ? (
              <BatteryWarning aria-hidden="true" />
            ) : (
              <Plug aria-hidden="true" />
            )}
          </a>
        }
      />
      <TooltipContent>
        <div>
          UPS: {label} · Charge {number(current?.charge_percent)}% · Runtime{" "}
          {runtime(current?.runtime_s)} · Load {number(current?.load_w)} W · Input{" "}
          {number(current?.input_v)} V · Sample age{" "}
          {props.current
            ? `${Math.max(0, Math.floor((props.now - props.current.ts_ms) / 1000))} s`
            : "—"}
          {label === "No data" && props.warnings?.map((warning) => <p key={warning}>{warning}</p>)}
        </div>
      </TooltipContent>
    </Tooltip>
  );
}
