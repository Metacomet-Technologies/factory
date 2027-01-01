import { describe, expect, it } from "vite-plus/test";
import { deploysFixture, fixtures } from "../../mock/fixtures";
import { alertMarkers, alertsFor, deployMarkers } from "./markers";

const NOW = 1_800_000_000_000;

describe("chart markers", () => {
  it("groups one commit's components into one marker per machine", () => {
    const deploys = deploysFixture(NOW);
    expect(deployMarkers(deploys, "factory-gpu")).toEqual([
      {
        ts_ms: NOW - 5 * 3_600_000,
        label: "Deploy 0b5b55b · factory-api, kiosk",
        tone: "muted",
      },
    ]);
    // The devices agent runs on factory-console, not factory-gpu.
    expect(deployMarkers(deploys, "factory-console").map((m) => m.label)).toEqual([
      "Deploy 0b5b55b · devices-agent",
    ]);
    // The same SHA deployed again much later is a second deploy.
    deploys.events.push({
      component: "factory-api",
      sha: deploys.events[1]!.sha,
      deployed_at_ms: NOW - 60_000,
    });
    expect(deployMarkers(deploys, "factory-gpu")).toHaveLength(2);
  });
  it("marks alerts where they opened and cleared, critical openings as Down", () => {
    const { alerts } = fixtures(true, "24h", "1h", NOW);
    const gpu = alertMarkers(alerts, alertsFor("factory-gpu"));
    expect(gpu).toEqual([
      {
        ts_ms: NOW - 7 * 60_000,
        label: "Alert · factory-gpu offline for more than 5 min",
        tone: "fail",
      },
    ]);
    const mac = alertMarkers(alerts, alertsFor("factory-mac"));
    expect(mac.map((m) => [m.ts_ms, m.tone])).toEqual([
      [NOW - 3 * 3_600_000 - 120_000, "muted"],
      [NOW - 3 * 3_600_000, "muted"],
    ]);
    expect(mac[1]!.label).toMatch(/^Cleared · /);
    // CI charts only take CI alerts.
    expect(alertMarkers(alerts, alertsFor("ci"))).toEqual([]);
  });
});
