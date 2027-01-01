import { createContext, useContext, useMemo } from "react";
import type { Endpoints } from "../api/types";

/** A vertical chart marker: a deploy, or an alert opening or clearing. */
export type Marker = {
  ts_ms: number;
  label: string;
  /** Down events (a critical alert opening) dash in `--fail`; the rest in `--muted-foreground`. */
  tone: "muted" | "fail";
};

type Deploys = Endpoints["/v1/deploys"];
type Alerts = Endpoints["/v1/alerts"];

/** Deploy history and alerts for every chart, provided once by the app. */
export const MarkerSource = createContext<{
  deploys: Deploys | null;
  alerts: Alerts | null;
}>({ deploys: null, alerts: null });

/** Components that deploy onto another machine than factory-gpu (deploy/components.conf). */
const REMOTE_COMPONENTS: Record<string, string> = { "devices-agent": "factory-console" };

/** Which machine a deploy/components.conf component runs on. */
export const deployHost = (component: string) => REMOTE_COMPONENTS[component] ?? "factory-gpu";

/**
 * One marker per deployed commit: components of the same SHA deployed within 10 minutes share
 * a marker at the first one's time, as "Deploy 1a2b3c4 · factory-api, kiosk".
 */
export function deployMarkers(deploys: Deploys | null | undefined, host: string): Marker[] {
  const out: (Marker & { sha: string; components: string[] })[] = [];
  for (const event of deploys?.events ?? []) {
    if (deployHost(event.component) !== host) continue;
    const same = out.findLast(
      (marker) => marker.sha === event.sha && event.deployed_at_ms - marker.ts_ms <= 600_000,
    );
    if (same) {
      if (!same.components.includes(event.component)) same.components.push(event.component);
      continue;
    }
    out.push({
      ts_ms: event.deployed_at_ms,
      sha: event.sha,
      components: [event.component],
      label: "",
      tone: "muted",
    });
  }
  return out.map(({ ts_ms, sha, components }) => ({
    ts_ms,
    label: `Deploy ${sha.slice(0, 7)} · ${components.join(", ")}`,
    tone: "muted",
  }));
}

/** Alerts matching `match` as markers where they opened and, once cleared, where they cleared. */
export function alertMarkers(alerts: Alerts | null | undefined, match: (key: string) => boolean) {
  const out: Marker[] = [];
  const seen = new Set<string>();
  for (const alert of [...(alerts?.active ?? []), ...(alerts?.recent ?? [])]) {
    if (!match(alert.key)) continue;
    const id = `${alert.key}@${alert.opened_at_ms}`;
    if (seen.has(id)) continue;
    seen.add(id);
    out.push({
      ts_ms: alert.opened_at_ms,
      label: `Alert · ${alert.summary}`,
      tone: alert.severity === "critical" ? "fail" : "muted",
    });
    const cleared = "cleared_at_ms" in alert ? (alert.cleared_at_ms as number | null) : null;
    if (cleared != null)
      out.push({ ts_ms: cleared, label: `Cleared · ${alert.summary}`, tone: "muted" });
  }
  return out;
}

/**
 * Which alerts belong on a chart: a machine's (by its device ID), the GPU's (`gpu`) or CI's
 * (`ci`, whose stuck-queue alert marks stuck periods).
 */
export function alertsFor(subject: string) {
  if (subject === "gpu" || subject === "ci") return (key: string) => key.startsWith(`${subject}:`);
  return (key: string) =>
    key.includes(subject) ||
    (subject === "factory-kvm" && key.startsWith("kvmd:")) ||
    (subject === "factory-mac" && key.startsWith("disk:")) ||
    (subject === "factory-gpu" && /^(kernel|systemd|gpu|backup):/.test(key));
}

/** A chart's markers: deploys onto `deploysOn`, if set, and the alerts for `alertsOf`. */
export function useMarkers(deploysOn: string | null, alertsOf: string | null): Marker[] {
  const { deploys, alerts } = useContext(MarkerSource);
  return useMemo(
    () =>
      [
        ...(deploysOn ? deployMarkers(deploys, deploysOn) : []),
        ...(alertsOf ? alertMarkers(alerts, alertsFor(alertsOf)) : []),
      ].sort((a, b) => a.ts_ms - b.ts_ms),
    [deploys, alerts, deploysOn, alertsOf],
  );
}
