import { describe, expect, it } from "vite-plus/test";
import { ciFixtures } from "../../mock/ci-fixtures";
import { siteFixtures } from "../../mock/site-fixtures";
import { fixtures } from "../../mock/fixtures";
import type { CiDaily, CiView, DeviceView, Endpoints, Fleet, Health } from "../api/types";
import { ciStatus, passRate, waitingJobs } from "./ci";
import { machineStatus } from "./devices";
import type { Assessment } from "./status";
import { insight, rollup, syncStatus, type RollupItem } from "./verdict";

const NOW = Date.UTC(2026, 11, 31, 18);
const MIN = 60_000;
const DAY = 86_400_000;

type Node = Fleet["nodes"][number];
const node = (overrides: Partial<Node>): Node => ({
  name: "factory-gpu",
  online: true,
  satellite: false,
  tailscale_ip: null,
  os: null,
  last_seen_ms: NOW,
  services: [],
  ...overrides,
});

/** factory-gpu's own view, fresh and healthy, with memory used out of 100 GiB. */
function gpuView(memoryPercent: number): DeviceView {
  const view = structuredClone(siteFixtures().deviceView);
  view.device.observed_at_ms = NOW - 5_000;
  view.device.health = { status: "healthy", reasons: [] } as DeviceView["device"]["health"];
  view.device.memory.used = { ...view.device.memory.used, value: memoryPercent };
  view.device.memory.total = { ...view.device.memory.total, value: 100 };
  return view;
}

const item = (name: string, assessment: Assessment, machine = true): RollupItem => ({
  name,
  href: "/",
  assessment,
  machine,
});

describe("machine status", () => {
  it("keeps memory Healthy under 85%, Degraded from 85% and Down from 95%", () => {
    const status = (percent: number) => machineStatus({ view: gpuView(percent), now: NOW });
    expect(status(84.9)).toEqual({ status: "healthy" });
    expect(status(85)).toEqual({ status: "degraded", reason: "memory 85%" });
    expect(status(94.9)).toMatchObject({ status: "degraded" });
    expect(status(95)).toEqual({ status: "down", reason: "memory 95%" });
  });
  it("reads a sample older than 30 s as Stale with its last-seen time, never Healthy or Down", () => {
    const view = gpuView(99);
    view.device.observed_at_ms = NOW - 31_000;
    expect(machineStatus({ view, now: NOW })).toEqual({
      status: "stale",
      seenMs: NOW - 31_000,
    });
  });
  it("calls a node Degraded while offline under 5 min and Down from 5 min", () => {
    const away = (ms: number) =>
      machineStatus({ node: node({ online: false, last_seen_ms: NOW - ms }), now: NOW });
    expect(away(2 * MIN)).toMatchObject({ status: "degraded", reason: "offline 2 min" });
    expect(away(5 * MIN)).toMatchObject({ status: "down" });
  });
  it("calls a switched-off satellite Off, whatever its last view says", () => {
    const satellite = node({ name: "factory-mac", satellite: true, online: false });
    expect(machineStatus({ node: satellite, view: gpuView(99), now: NOW }).status).toBe("off");
  });
  it("calls a failing factory-api or meter-http Down, any other failing service Degraded", () => {
    const failing = (name: string, host = "factory-gpu") =>
      machineStatus({
        node: node({
          name: host,
          services: [
            { name, kind: "http", target: "", ok: false, latency_ms: null, checked_at_ms: NOW },
          ],
        }),
        view: gpuView(10),
        now: NOW,
      });
    expect(failing("meter-http")).toEqual({ status: "down", reason: "meter-http failing" });
    expect(failing("backup")).toEqual({ status: "degraded", reason: "backup failing" });
    expect(failing("meter-http", "factory-mac").status).toBe("degraded");
  });
});

describe("CI status", () => {
  /** A fresh, available snapshot with these queued jobs and runs. */
  function view(items: Partial<CiView["queue"]["items"][number]>[], runs: CiView["runs"] = []) {
    const base = structuredClone(ciFixtures(false).view);
    base.availability = "available";
    base.observed_at_ms = NOW - MIN;
    base.queue.items = items.map((job, i) => ({
      ...base.queue.items[0]!,
      id: i,
      status: "queued",
      stuck: false,
      runner_kind: "self_hosted",
      wait_ms: MIN,
      ...job,
    }));
    base.runs = runs;
    return base;
  }
  const run = (conclusion: string, ageMs = DAY) =>
    ({ status: "completed", conclusion, created_ms: NOW - ageMs }) as CiView["runs"][number];

  it("leaves GitHub-hosted jobs queued over 24 h out of the queue, but not self-hosted ones", () => {
    const abandoned = { runner_kind: "github_hosted", wait_ms: 134 * DAY };
    const old = { runner_kind: "self_hosted", wait_ms: 2 * DAY };
    expect(waitingJobs(view([abandoned, abandoned, abandoned]))).toHaveLength(0);
    expect(ciStatus(view([abandoned, abandoned, abandoned]), NOW, null)).toEqual({
      status: "healthy",
    });
    expect(waitingJobs(view([abandoned, old]))).toHaveLength(1);
  });
  it("counts 3 waiting jobs as Degraded and 10 as Down", () => {
    const jobs = (n: number) => Array.from({ length: n }, () => ({ wait_ms: MIN }));
    expect(ciStatus(view(jobs(2)), NOW, null)).toEqual({ status: "healthy" });
    expect(ciStatus(view(jobs(3)), NOW, null)).toEqual({ status: "degraded", reason: "3 queued" });
    expect(ciStatus(view(jobs(10)), NOW, null)).toEqual({ status: "down", reason: "10 queued" });
  });
  /** A `/v1/ci/daily` window with these totals. */
  const daily = (success: number, failure: number, cancelled = 0, skipped = 0): CiDaily => ({
    range: "7d",
    since_ms: NOW - 7 * DAY,
    utc_offset_minutes: 0,
    history_since_ms: NOW - 30 * DAY,
    pass_rate: null,
    totals: {
      runs: success + failure + cancelled + skipped,
      success,
      failure,
      cancelled,
      skipped,
      unfinished: 0,
    },
    days: [],
  });
  it("grades the 7-day pass rate 90% and up Healthy, 75% Degraded, under 75% Down", () => {
    // Cancelled and skipped runs are left out of the rate.
    expect(passRate(daily(9, 1, 40, 12))).toEqual({ passed: 9, failed: 1, percent: 90 });
    expect(ciStatus(view([]), NOW, daily(9, 1, 40, 12))).toEqual({ status: "healthy" });
    expect(ciStatus(view([]), NOW, daily(6, 2))).toEqual({
      status: "degraded",
      reason: "75% pass over 7 days",
    });
    expect(ciStatus(view([]), NOW, daily(74, 26))).toEqual({
      status: "down",
      reason: "74% pass over 7 days",
    });
    // Under 5 finished runs there is no rate to judge, however many were cancelled.
    expect(passRate(daily(1, 3, 20)).percent).toBeNull();
    expect(passRate(null).percent).toBeNull();
  });
  it("judges the pass rate from ci.db's daily summary, not the snapshot's latest runs", () => {
    const green = Array.from({ length: 10 }, () => run("success"));
    expect(ciStatus(view([], green), NOW, daily(13, 7))).toEqual({
      status: "down",
      reason: "65% pass over 7 days",
    });
  });
  it("reads a snapshot older than 3 min as Stale", () => {
    const stale = view([]);
    stale.observed_at_ms = NOW - 3 * MIN - 1;
    expect(ciStatus(stale, NOW, daily(1, 9))).toEqual({
      status: "stale",
      seenMs: NOW - 3 * MIN - 1,
    });
  });
});

describe("banner rollup", () => {
  it("takes the worst status, Down over Degraded over Stale, and lists problems worst first", () => {
    const result = rollup([
      item("factory-gpu", { status: "healthy" }),
      item("factory-kvm", { status: "stale", seenMs: NOW - 4 * MIN }),
      item("CI", { status: "degraded", reason: "65% pass" }, false),
      item("factory-mac", { status: "down", reason: "offline 6 min" }),
    ]);
    expect(result.status).toBe("down");
    expect(result.headline).toBe("factory-mac is down");
    expect(result.problems.map((problem) => problem.name)).toEqual([
      "factory-mac",
      "CI",
      "factory-kvm",
    ]);
  });
  it("leaves a switched-off satellite out of the banner (Q8)", () => {
    const result = rollup([
      item("factory-gpu", { status: "healthy" }),
      item("factory-console", { status: "off" }),
    ]);
    expect(result).toEqual({ status: "healthy", headline: "All systems healthy", problems: [] });
  });
  it("raises the banner to stale only when nothing is Degraded or Down", () => {
    const stale = item("factory-kvm", { status: "stale", seenMs: NOW - 4 * MIN });
    expect(rollup([item("factory-gpu", { status: "healthy" }), stale]).headline).toBe(
      "1 machine has stale data",
    );
    const degraded = rollup([stale, item("UPS", { status: "degraded" }, false)]);
    expect(degraded.status).toBe("degraded");
    expect(degraded.headline).toBe("1 thing needs attention");
  });
  it("words the insight sentence from live counts, leaving out parts that have not loaded", () => {
    expect(
      insight({
        machines: [{ status: "healthy" }, { status: "degraded" }, { status: "off" }],
        ciRunsToday: 1,
        ciPass: 65,
        requests: 0,
      }),
    ).toBe(
      "1 of 2 machines healthy (1 off) · 1 CI run today · CI 65% pass (7d) · No LLM requests in 24 h",
    );
    expect(
      insight({ machines: [{ status: "healthy" }], ciRunsToday: null, ciPass: null, requests: 3 }),
    ).toBe("1 machine healthy · 3 LLM requests in 24 h");
  });
});

describe("sync status", () => {
  const resource = <T>(data: T | null) => ({ data, error: null, loading: false });
  const health = (meter_sync?: Partial<Health["meter_sync"]>) =>
    resource({
      ...fixtures().health,
      meter_sync: meter_sync && { lag_ms: 0, rebuilding: false, state: "ok", ...meter_sync },
    } as Health);
  const lagAlert = resource({
    active: [{ key: "meter:sync", severity: "warning", opened_at_ms: 1 }],
    recent: [],
  } as unknown as Endpoints["/v1/alerts"]);
  const quiet = resource({ active: [], recent: [] } as unknown as Endpoints["/v1/alerts"]);
  it("uses the server's meter sync state over the alert", () => {
    expect(syncStatus(health({ state: "lagging" }), quiet, null, [], 0)).toMatchObject({
      status: "degraded",
      meter: "Sync lagging",
    });
    expect(syncStatus(health({ state: "ok" }), lagAlert, null, [], 0)).toMatchObject({
      status: "healthy",
      meter: "Meter sync OK",
    });
    expect(syncStatus(health({ state: "rebuilding" }), quiet, null, [], 0)).toMatchObject({
      status: "degraded",
      meter: "Rebuilding request history",
    });
    expect(syncStatus(health({ state: "future" }), quiet, null, [], 0).status).toBe("unknown");
  });
  it("falls back to alert meter:sync when the server has no meter_sync", () => {
    expect(syncStatus(health(), lagAlert, null, [], 0)).toMatchObject({
      status: "degraded",
      meter: "Sync lagging",
    });
    expect(syncStatus(health(), quiet, null, [], 0).status).toBe("healthy");
  });
});
