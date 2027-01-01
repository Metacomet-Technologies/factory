import type { ModelUsage, Usage } from "../api/types";
import { count, ms, usd } from "./format";

/** The model that served the most requests: its p50 is the page's "median latency". */
export function busiestModel(usage: Usage | null | undefined): ModelUsage | null {
  return (
    usage?.models
      .filter((model) => model.model != null && model.requests > 0)
      .reduce<ModelUsage | null>(
        (top, model) => (top == null || model.requests > top.requests ? model : top),
        null,
      ) ?? null
  );
}

const spend = (usage: Usage | null | undefined) =>
  usage ? usage.spend_avoided.reduce((sum, family) => sum + family.usd, 0) : null;

/**
 * The /llm insight sentence from live reads: "42 requests in 24 h · 310 this week · median 1.8 s
 * (llama3.1:8b) · spend avoided $3.10 this week · meter sync OK". With no traffic: "No
 * requests in the last 24 h · 0 this week · spend avoided $0.00 this week". A part whose read
 * has not arrived is left out.
 */
export function requestsInsight({
  day,
  week,
  meter,
}: {
  day: Usage | null | undefined;
  week: Usage | null | undefined;
  meter: string | null;
}): string {
  const parts: string[] = [];
  if (day)
    parts.push(
      day.totals.requests === 0
        ? "No requests in the last 24 h"
        : `${count(day.totals.requests)} request${day.totals.requests === 1 ? "" : "s"} in 24 h`,
    );
  if (week) parts.push(`${count(week.totals.requests)} this week`);
  const busiest = busiestModel(day);
  if (busiest?.p50_latency_ms != null)
    parts.push(`median ${ms(busiest.p50_latency_ms)} (${busiest.model})`);
  const avoided = spend(week);
  if (avoided != null) parts.push(`spend avoided ${usd(avoided)} this week`);
  if (meter) parts.push(meter.charAt(0).toLowerCase() + meter.slice(1));
  return parts.join(" · ");
}
