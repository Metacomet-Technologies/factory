import { render, screen, within, fireEvent, waitFor, act } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vite-plus/test";
import App from "./App";
import { fixtures } from "../mock/fixtures";
import { networkFixtures, siteFixtures } from "../mock/site-fixtures";
import { ciDailyFixture, ciFixtures } from "../mock/ci-fixtures";
import { streamReducer, initialLiveState, parseEvent, STREAM_SILENCE_MS } from "./api/stream";
import type { DeviceView, StreamEvent, UpsCurrent } from "./api/types";
import { UpsBadge, upsState } from "./components/ups";
import UpsPage from "./components/ups-page";
import { TooltipProvider } from "./components/ui/tooltip";
import { count, ms, usd, number, seen } from "./lib/format";
import { upsChartData } from "./lib/ups";
import { TickerSection } from "./components/sections";
import { MachinesSection, SystemsSection, type Machine } from "./components/overview";
import { machineStatus } from "./lib/devices";
import { upsStatus } from "./lib/verdict";
import { VersionFooter } from "./components/version-footer";
const openLlmDetails = async () => {
  fireEvent.click(
    await screen.findByRole("link", {
      name: "Requests: Local LLM usage, pricing and model details",
    }),
  );
  return screen.findByRole("heading", { name: "Local LLM · Usage & spend" });
};
/** Opens a collapsed "Show details" section by its title. */
const showDetails = (title: string) => fireEvent.click(screen.getByText(`Show details: ${title}`));

class MockSource extends EventTarget {
  static latest: MockSource;
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onmessage: ((message: MessageEvent<string>) => void) | null = null;
  constructor() {
    super();
    MockSource.latest = this;
  }
  close() {}
}
beforeEach(() => {
  window.history.replaceState(null, "", "/");
  document.documentElement.dataset.theme = "dark";
  delete document.documentElement.dataset.themePreference;
  localStorage.clear();
  sessionStorage.clear();
  vi.stubGlobal("EventSource", MockSource);
  vi.stubGlobal(
    "matchMedia",
    vi.fn(() => ({ matches: true, addEventListener() {}, removeEventListener() {} })),
  );
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
});
function api(outage = false, failing = "", empty = false) {
  const fetch = vi.fn((path: string) => {
    const url = new URL(path, "http://localhost");
    if (url.pathname === "/control/v1/state")
      return Promise.resolve(
        new Response(JSON.stringify({ error: "controls denied" }), { status: 403 }),
      );
    const data = fixtures(outage, url.searchParams.get("range") === "7d" ? "7d" : "24h");
    data.fleet.nodes[0]!.services[0]!.name = "renamed-meter";
    if (empty) {
      data.fleet.nodes = [];
      data.usage.models = [];
      data.usage.spend_avoided = [];
      data.gpu.history = [];
      data.pricing.families = [];
    }
    const network = networkFixtures("healthy", outage);
    const routes: Record<string, unknown> = {
      "/v1/health": data.health,
      "/v1/fleet": data.fleet,
      "/v1/llm/usage": data.usage,
      "/v1/gpu": data.gpu,
      "/v1/network": network.status,
      "/v1/network/history": network.history,
      "/v1/ups": { generated_at_ms: Date.now(), current: null, warnings: [] },
      "/v1/devices": {
        generated_at_ms: Date.now(),
        devices: [{ device_id: "factory-gpu", health: "unknown", href: "/devices/factory-gpu" }],
      },
      "/v1/devices/factory-gpu": null,
      "/v1/devices/factory-gpu/history": {
        device_id: "factory-gpu",
        range: "1h",
        generated_at_ms: Date.now(),
        points: [],
      },
      "/v1/ups/history": [],
      "/v1/ups/events": {
        events: [
          {
            id: 9,
            kind: "on_battery",
            started_ms: Date.now() - 60_000,
            ended_ms: Date.now(),
            min_charge_percent: 43,
            min_runtime_s: 512,
            detail: "Outage",
            end_reason: "restart",
          },
        ],
        next_before_ms: null,
        next_before_id: null,
      },
      "/v1/ups/energy": {
        energy_mwh: 1234567,
        cost_nano_usd: null,
        coverage_percent: 20,
        gpu_energy_mwh: 500000,
      },
      "/v1/settings/ups": { electricity_rate_micro_usd_per_kwh: null, battery_installed_ms: null },
      "/v1/pricing": data.pricing,
      "/v1/ci": ciFixtures(outage).view,
      "/v1/ci/daily": ciDailyFixture(),
      "/v1/alerts": data.alerts,
    };
    return Promise.resolve(
      new Response(JSON.stringify(routes[url.pathname]), {
        status: url.pathname === failing ? 503 : 200,
      }),
    );
  });
  vi.stubGlobal("fetch", fetch);
  return fetch;
}
const upsSample = (flags: string[], ts_ms = Date.now()): UpsCurrent => ({
  ts_ms,
  flags,
  status: flags.join(" "),
  on_line: flags.includes("OL"),
  on_battery: flags.includes("OB"),
  low_battery: flags.includes("LB"),
  replace_battery: flags.includes("RB"),
  charge_percent: 48,
  charge_warning_percent: 20,
  charge_low_percent: 30,
  runtime_s: 847,
  runtime_low_s: 300,
  load_w: 144,
  load_nominal_w: 600,
  load_percent: 24,
  input_v: 121,
  output_v: 120,
  battery_v: 25.9,
  test_result: "Done and passed",
  model: "CyberPower synthetic",
});
describe("UPS telemetry", () => {
  it("matches nearest GPU samples within 30 seconds without carrying across gaps", () => {
    const history = [100, 300, 229, 10, 370, 431, 40].map((seconds) => ({
      ts_ms: seconds * 1000,
      sample_count: 1,
      load_w: { min: 90, avg: 100, max: 110 },
      input_v: { min: 119, avg: 120, max: 121 },
      charge_percent: { min: 80, avg: 85, max: 90 },
      runtime_s: 600,
    }));
    // Sorted GPU timestamps include duplicates; UPS timestamps need not be sorted.
    const gpu = [10, 10, 71, 131, 210, 239, 400].map((seconds) => ({
      ...fixtures().gpu.history[0]!,
      ts_ms: seconds * 1000,
      power_w: seconds,
    }));
    const data = upsChartData(history, gpu);
    expect(data.map((point) => point.gpu)).toEqual([71, undefined, 239, 10, 400, undefined, 10]);
    expect(data[0]).toEqual({
      ts_ms: 100_000,
      load: 100,
      input: 120,
      charge: 85,
      runtime: 10,
      gpu: 71,
    });
    expect(upsChartData(history, []).every((point) => point.gpu === undefined)).toBe(true);
  });
  it("refetches null SSE warnings and keeps the cause in the card and badge tooltip", async () => {
    const fetch = api();
    const defaults = fetch.getMockImplementation()!;
    let warning = "ups: initial failure";
    fetch.mockImplementation((path) =>
      path === "/v1/ups"
        ? Promise.resolve(
            new Response(
              JSON.stringify({ generated_at_ms: Date.now(), current: null, warnings: [warning] }),
            ),
          )
        : defaults(path),
    );
    render(<App />);
    const badge = await screen.findByRole("link", { name: "UPS: No data" });
    act(() => badge.focus());
    expect(await screen.findByText(/UPS: No data · Charge/)).toHaveTextContent(warning);
    warning = "ups: ERR DATA-STALE";
    act(() => {
      MockSource.latest.dispatchEvent(
        new MessageEvent("ups.sample", {
          data: JSON.stringify({ type: "ups.sample", ts_ms: Date.now() + 1, data: null }),
        }),
      );
    });
    await waitFor(() =>
      expect(screen.getByText(/UPS: No data · Charge/)).toHaveTextContent(warning),
    );
    expect(screen.queryByText(/ups: initial failure/)).not.toBeInTheDocument();
    // The overview's UPS row says it in the status words.
    expect(screen.getByRole("link", { name: /^UPS No UPS data/ })).toHaveTextContent("Unknown");
  });
  it("opens the API health details on a tap, so touch screens see them too", async () => {
    api();
    render(<App />);
    await screen.findByText("Factory at a glance");
    fireEvent.click(screen.getByRole("button", { name: "API health details" }));
    expect(await screen.findByText(/^API .+ · uptime \d+ min$/)).toBeInTheDocument();
  });
  it.each([null, "stale"])("shows warning in the %s badge tooltip", async (mode) => {
    render(
      <TooltipProvider>
        <UpsBadge
          current={mode ? upsSample(["OL"], Date.now() - 31_000) : null}
          now={Date.now()}
          warnings={["ups: ERR DATA-STALE"]}
        />
      </TooltipProvider>,
    );
    act(() => screen.getByRole("link", { name: "UPS: No data" }).focus());
    expect(await screen.findByText(/UPS: No data · Charge/)).toHaveTextContent(
      "ups: ERR DATA-STALE",
    );
  });
  it("routes /ups, switches every chart range, and renders restart wording and settings", async () => {
    window.history.replaceState(null, "", "/ups#events,settings");
    const fetch = api();
    render(<App />);
    expect(
      await screen.findByRole("heading", { name: "UPS · Power & battery" }),
    ).toBeInTheDocument();
    expect(await screen.findByText("factory shut down during outage")).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Local LLM" })).not.toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Controls" })).toHaveTextContent(
      "Controls available from Devon's or David's devices",
    );
    for (const range of ["1h", "7d", "30d", "365d", "24h"]) {
      fireEvent.click(screen.getByRole("button", { name: range }));
      await waitFor(() =>
        expect(fetch).toHaveBeenCalledWith(`/v1/ups/history?range=${range}`, expect.anything()),
      );
      expect(screen.getByRole("button", { name: range })).toHaveAttribute("aria-pressed", "true");
    }
    const rate = await screen.findByLabelText("Electricity rate · USD per kWh");
    for (const invalid of ["0.1234567", "-0.1"]) {
      fireEvent.change(rate, { target: { value: invalid } });
      fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
      const alert = screen.getByRole("alert");
      expect(alert).toHaveAttribute("data-slot", "alert");
      expect(alert).toHaveTextContent("nonnegative USD rate with at most 6 decimals");
      expect(alert).toHaveTextContent(
        "Settings may not have been saved; select Save settings to try again.",
      );
      expect(alert.textContent).not.toContain("..");
      expect(alert).not.toHaveTextContent("Retrying");
      expect(rate).toHaveAccessibleDescription(/nonnegative USD rate with at most 6 decimals/);
    }
    fireEvent.change(rate, { target: { value: "0.123456" } });
    fireEvent.change(screen.getByLabelText("Battery installed date"), {
      target: { value: "2024-02-29" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
    await waitFor(() =>
      expect(fetch).toHaveBeenCalledWith(
        "/v1/settings/ups",
        expect.objectContaining({
          method: "PUT",
          body: '{"electricity_rate_micro_usd_per_kwh":123456,"battery_installed_ms":1709164800000}',
        }),
      ),
    );
    expect(await screen.findByText("Settings saved.")).toBeInTheDocument();
  });
  it("shows a failed settings PUT in the shared Alert with the server's exact message", async () => {
    window.history.replaceState(null, "", "/ups#settings");
    const fetch = api();
    const defaults = fetch.getMockImplementation()!;
    fetch.mockImplementation((path: string, init?: RequestInit) =>
      path === "/v1/settings/ups" && init?.method === "PUT"
        ? Promise.resolve(
            new Response(JSON.stringify({ error: { message: "settings store is read-only" } }), {
              status: 503,
            }),
          )
        : defaults(path),
    );
    render(<App />);
    const rate = await screen.findByLabelText("Electricity rate · USD per kWh");
    fireEvent.change(rate, { target: { value: "0.123456" } });
    fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveAttribute("data-slot", "alert");
    expect(alert).toHaveTextContent("Settings not saved");
    expect(alert).toHaveTextContent("settings store is read-only");
    expect(alert).toHaveTextContent(
      "Settings may not have been saved; select Save settings to try again.",
    );
    expect(alert).not.toHaveTextContent("Retrying");
    expect(rate).toHaveAccessibleDescription(/settings store is read-only/);
    expect(rate).toHaveAttribute("aria-invalid", "true");
    expect(screen.queryByText("Settings saved.")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save settings" })).toBeEnabled();
  });
  it("never shows a negative duration for an event newer than the UI clock", async () => {
    window.history.replaceState(null, "", "/ups#events");
    const fetch = api();
    const defaults = fetch.getMockImplementation()!;
    fetch.mockImplementation((path) =>
      path.startsWith("/v1/ups/events")
        ? Promise.resolve(
            new Response(
              JSON.stringify({
                events: [{ id: 1, kind: "on_battery", started_ms: Date.now() + 2000 }],
                next_before_ms: null,
                next_before_id: null,
              }),
            ),
          )
        : defaults(path),
    );
    render(<App />);
    expect(await screen.findByText(/Duration 0 ms · ongoing/)).toBeInTheDocument();
  });
  it("counts down the runtime reserve, stops at 30% charge, and expires stale telemetry", () => {
    api();
    const now = Date.now();
    const current = upsSample(["OB"], now);
    const props = { current, now, warnings: [], live: initialLiveState, revision: 0 };
    const view = render(<UpsPage {...props} />);
    const live = screen.getByRole("region", { name: "Live UPS" });
    expect(within(live).getByText("547 s")).toBeInTheDocument();
    view.rerender(<UpsPage {...props} now={now + 2000} />);
    expect(within(live).getByText("545 s")).toBeInTheDocument();
    view.rerender(<UpsPage {...props} current={{ ...current, charge_percent: 30 }} />);
    expect(within(live).getByText("0 s")).toBeInTheDocument();
    view.rerender(<UpsPage {...props} current={{ ...current, runtime_s: 300 }} />);
    expect(within(live).getByText("0 s")).toBeInTheDocument();
    // Past 30 s the sample is no reading: Stale, with its last-seen time, and no values.
    view.rerender(<UpsPage {...props} now={now + 30_001} />);
    expect(within(live).getByText(/^Stale · last seen/)).toBeInTheDocument();
    expect(within(live).queryByText("144 W")).not.toBeInTheDocument();
  });
  it("pages tied event cursors, refreshes on ups.event, and limits hourly health to 70–110 W", async () => {
    window.history.replaceState(null, "", "/ups#events,battery");
    const fetch = api();
    const defaults = fetch.getMockImplementation()!;
    let detail = "Passed self-test";
    const at = Date.now() - 3_600_000;
    fetch.mockImplementation((path) => {
      if (path === "/v1/ups/history?range=365d")
        return Promise.resolve(
          new Response(
            JSON.stringify(
              [69, 70, 110, 111].map((load, index) => ({
                ts_ms: at + index * 1000,
                sample_count: 360,
                load_w: { min: load, avg: load, max: load },
                charge_percent: { min: 70, avg: 75, max: 80 },
                input_v: { min: 120, avg: 121, max: 122 },
                runtime_s: 400 + index * 100,
              })),
            ),
          ),
        );
      if (path.startsWith("/v1/ups/events"))
        return Promise.resolve(
          new Response(
            JSON.stringify({
              events: [{ id: 9, kind: "self_test", started_ms: at, ended_ms: at, detail }],
              next_before_ms: path.includes("before_ms") || path.includes("limit=200") ? null : at,
              next_before_id: 9,
            }),
          ),
        );
      return defaults(path);
    });
    render(<App />);
    const health = await screen.findByRole("region", { name: "Hourly runtime trend" });
    const trendRows = within(health).getAllByRole("row");
    expect(trendRows).toHaveLength(3);
    // Newest hour first.
    expect(trendRows[1]).toHaveTextContent("110");
    expect(trendRows[2]).toHaveTextContent("70");
    expect(screen.getByRole("region", { name: "Battery health" })).toHaveTextContent(
      new Date(at).toLocaleString(),
    );
    fireEvent.click(
      within(await screen.findByRole("navigation", { name: "Power event pages" })).getByRole(
        "button",
        {
          name: "Older",
        },
      ),
    );
    await waitFor(() =>
      expect(fetch).toHaveBeenCalledWith(
        `/v1/ups/events?limit=20&before_ms=${at}&before_id=9`,
        expect.anything(),
      ),
    );
    detail = "New self-test result";
    act(() => {
      MockSource.latest.dispatchEvent(
        new MessageEvent("ups.event", {
          data: JSON.stringify({
            type: "ups.event",
            ts_ms: Date.now(),
            data: { id: 10, kind: "self_test", started_ms: at, ended_ms: at, detail },
          }),
        }),
      );
    });
    await waitFor(() =>
      expect(screen.getByRole("region", { name: "Power events" })).toHaveTextContent(detail),
    );
  });
  it.each([
    ["OL", "Online", "plug", "Healthy"],
    ["OL OB RB", "On battery", "battery-warning", "Degraded · on battery"],
    ["OL OB LB RB", "Low battery", "battery-warning", "Down · low battery"],
    ["OL RB", "Replace battery", "plug", "Degraded · replace battery"],
    [null, "No data", "battery", "Unknown"],
    ["stale", "No data", "battery", "Stale · last seen"],
  ])("renders %s as the badge and the overview row", (flags, label, icon, status) => {
    const now = Date.now();
    const current =
      flags === null
        ? null
        : upsSample(
            flags === "stale" ? ["OL"] : flags.split(" "),
            flags === "stale" ? now - 30_001 : now,
          );
    const ups = upsState({ current, now });
    render(
      <TooltipProvider>
        <UpsBadge current={current} now={now} />
        <SystemsSection
          ups={{ label: ups, current, assessment: upsStatus(ups, current) }}
          network={{ status: null, label: "No data", assessment: null }}
          sync={{
            meter: "Meter sync OK",
            agents: "no agents online",
            assessment: { status: "healthy" },
          }}
          now={now}
        />
      </TooltipProvider>,
    );
    const row = screen.getByRole("link", { name: /^UPS / });
    expect(row).toHaveAttribute("href", "/ups");
    expect(row).toHaveTextContent(status!);
    const badge = screen.getByRole("link", { name: `UPS: ${label}` });
    expect(badge).toHaveAttribute("href", "/ups");
    expect(badge.querySelector(`.lucide-${icon}`)).not.toBeNull();
    if (label === "On battery" || label === "Low battery") expect(badge).toHaveClass("status-fail");
    else expect(badge).not.toHaveClass("status-fail");
    if (label === "Replace battery") expect(badge).toHaveClass("status-warn");
    if (label !== "No data")
      expect(row).toHaveTextContent(
        `${label === "Online" ? "On line" : label} · 48% charge · 14 m 7 s runtime`,
      );
    else expect(row).toHaveTextContent("No UPS data");
  });
  it("shows telemetry and age in the keyboard tooltip", async () => {
    const now = Date.now();
    render(
      <TooltipProvider>
        <UpsBadge current={upsSample(["OL"], now - 2000)} now={now} />
      </TooltipProvider>,
    );
    act(() => screen.getByRole("link", { name: "UPS: Online" }).focus());
    expect(await screen.findByText(/UPS: Online · Charge 48%/)).toHaveTextContent(
      "UPS: Online · Charge 48% · Runtime 14 m 7 s · Load 144 W · Input 121 V · Sample age 2 s",
    );
  });
  it("updates from named SSE, clears on failure, and expires without another event", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    api();
    await act(async () => {
      render(<App />);
    });
    expect(screen.getByRole("link", { name: "UPS: No data" })).toBeInTheDocument();
    const emit = (data: UpsCurrent | null) =>
      MockSource.latest.dispatchEvent(
        new MessageEvent("ups.sample", {
          data: JSON.stringify({ type: "ups.sample", ts_ms: Date.now() + 1, data }),
        }),
      );
    act(() => {
      emit(upsSample(["OB"]));
    });
    expect(screen.getByRole("link", { name: "UPS: On battery" })).toBeInTheDocument();
    act(() => {
      emit(null);
    });
    expect(screen.getByRole("link", { name: "UPS: No data" })).toBeInTheDocument();
    const at = Date.now();
    act(() => {
      emit(upsSample(["OL"], at));
    });
    expect(screen.getByRole("link", { name: "UPS: Online" })).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(30_000);
    });
    expect(screen.getByRole("link", { name: "UPS: Online" })).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(screen.getByRole("link", { name: "UPS: No data" })).toBeInTheDocument();
    vi.useRealTimers();
  });
});
describe("human formats", () => {
  it("formats units, boundaries, nulls and zero without confusing them", () => {
    expect(count(1_240_000)).toBe("1.2M");
    expect(count(0)).toBe("0");
    expect(usd(3.41)).toBe("$3.41");
    expect(usd(0)).toBe("$0.00");
    expect(ms(812)).toBe("812 ms");
    expect(ms(999)).toBe("999 ms");
    expect(ms(1000)).toBe("1 s");
    expect(ms(2460)).toBe("2.5 s");
    expect(ms(60_000)).toBe("1 min");
    expect(ms(3_600_000)).toBe("1 h");
    expect(ms(86_400_000)).toBe("1 d");
    expect(number(81.43)).toBe("81.4");
    expect(seen(0, 1500)).toBe("1.5 s ago");
    for (const format of [count, usd, ms, number, seen]) expect(format(null)).toBe("—");
  });
});
describe("dashboard contract", () => {
  it.each([
    [false, null, "Use dark theme", "dark"],
    [true, null, "Use light theme", "light"],
    [false, "dark", "Use light theme", null],
    [true, "light", "Use dark theme", null],
  ] as const)(
    "keeps the pre-paint theme with system dark=%s and preference=%s",
    (systemDark, saved, label, stored) => {
      api();
      vi.stubGlobal("matchMedia", () => ({
        matches: systemDark,
        addEventListener() {},
        removeEventListener() {},
      }));
      document.documentElement.dataset.theme = saved ?? (systemDark ? "dark" : "light");
      if (saved) document.documentElement.dataset.themePreference = saved;
      render(<App />);
      fireEvent.click(screen.getByRole("button", { name: label }));
      expect(
        screen.getByRole("button", {
          name: label === "Use dark theme" ? "Use light theme" : "Use dark theme",
        }),
      ).toBeVisible();
      expect(localStorage.getItem("factory-theme")).toBe(stored);
    },
  );
  it("returns from a saved light override to the dark system and follows later changes", () => {
    api();
    const media = Object.assign(new EventTarget(), { matches: true });
    vi.stubGlobal("matchMedia", () => media);
    localStorage.setItem("factory-theme", "light");
    document.documentElement.dataset.theme = "light";
    document.documentElement.dataset.themePreference = "light";
    render(<App />);
    fireEvent.click(screen.getByRole("button", { name: "Use dark theme" }));
    expect(localStorage.getItem("factory-theme")).toBeNull();
    expect(document.documentElement).not.toHaveAttribute("data-theme-preference");
    expect(screen.getByRole("button", { name: "Use light theme" })).toBeVisible();
    act(() => {
      media.matches = false;
      media.dispatchEvent(Object.assign(new Event("change"), { matches: false }));
    });
    expect(screen.getByRole("button", { name: "Use dark theme" })).toBeVisible();
  });
  it("preserves an explicit light override when remounting from the saved head theme", () => {
    api();
    const { unmount } = render(<App />);
    fireEvent.click(screen.getByRole("button", { name: "Use light theme" }));
    expect(localStorage.getItem("factory-theme")).toBe("light");
    unmount();
    // The blocking head script supplies these attributes on a full reload.
    document.documentElement.dataset.theme = localStorage.getItem("factory-theme")!;
    document.documentElement.dataset.themePreference = localStorage.getItem("factory-theme")!;
    render(<App />);
    expect(screen.getByRole("button", { name: "Use dark theme" })).toBeVisible();
    expect(localStorage.getItem("factory-theme")).toBe("light");
  });
  it("warns only on an API contract mismatch and preserves dirty and unknown warnings", () => {
    const build = {
      version: "0.2.0",
      git_sha: "a1b2c3d",
      git_dirty: false,
      built_at_ms: 1_790_000_000_000,
      inputs_fingerprint: "012345abcdef",
      expected_openapi_sha256: "9ece56431fd2",
    };
    const health = {
      ...build,
      inputs_fingerprint: "111111111111",
      openapi_sha256: "9ece56431fd2",
      meter_openapi_expected: "123456abcdef",
      meter_openapi_sha256: "123456abcdef",
      status: "ok",
      uptime_ms: 123,
      retention: { status: "pending", pruned_rows: 0, pruned_rows_since_start: 0 },
      meter_sync: { state: "ok", lag_ms: 0, rebuilding: false },
    };
    const meter = {
      ...fixtures().fleet.nodes[0]!.services[0]!,
      ...build,
      inputs_fingerprint: "222222222222",
    };
    const { rerender } = render(<VersionFooter api={health} meter={meter} kiosk={build} />);
    const footer = screen.getByRole("contentinfo", { name: "Running versions" });
    expect(footer).toHaveTextContent("factory v0.2.0api a1b2c3dkiosk a1b2c3dmeter a1b2c3d");
    expect(within(footer).queryByRole("status")).not.toBeInTheDocument();
    rerender(
      <VersionFooter
        api={{ ...health, meter_openapi_sha256: "fedcba654321" }}
        meter={meter}
        kiosk={build}
      />,
    );
    expect(within(footer).getByRole("status")).toHaveTextContent("Build mismatch");
    expect(within(footer).getByRole("status")).toHaveAttribute(
      "title",
      "API↔meter contract mismatch: api built against OpenAPI 123456abcdef, meter serves fedcba654321",
    );
    rerender(
      <VersionFooter
        api={{ ...health, openapi_sha256: "000000000000", meter_openapi_sha256: "fedcba654321" }}
        meter={meter}
        kiosk={build}
      />,
    );
    expect(within(footer).getByRole("status").title).toContain("kiosk built against");
    expect(within(footer).getByRole("status").title).toContain("API↔meter contract mismatch");
    for (const values of [
      { meter_openapi_sha256: null },
      { meter_openapi_sha256: "" },
      { meter_openapi_expected: "" },
    ]) {
      rerender(<VersionFooter api={{ ...health, ...values }} meter={meter} kiosk={build} />);
      expect(within(footer).queryByRole("status")).not.toBeInTheDocument();
    }
    // Same contract, every component on a different commit, version and inputs: no warning.
    rerender(
      <VersionFooter
        api={{ ...health, git_sha: "b0f521b", inputs_fingerprint: "444444444444" }}
        meter={{ ...meter, git_sha: "0536fc1", version: "0.1.0", inputs_fingerprint: "333" }}
        kiosk={{ ...build, git_sha: "fd58f8e" }}
      />,
    );
    expect(footer).toHaveTextContent("api b0f521bkiosk fd58f8emeter 0536fc1");
    expect(within(footer).queryByRole("status")).not.toBeInTheDocument();
    rerender(
      <VersionFooter
        api={{ ...health, openapi_sha256: "000000000000" }}
        meter={meter}
        kiosk={build}
      />,
    );
    expect(within(footer).getByRole("status")).toHaveTextContent("Build mismatch");
    expect(within(footer).getByRole("status")).toHaveAttribute(
      "title",
      "API contract mismatch: kiosk built against OpenAPI 9ece56431fd2, api serves 000000000000",
    );
    // An API that predates the contract hash cannot assert a mismatch.
    const { openapi_sha256: _hash, ...legacyHealth } = health;
    rerender(<VersionFooter api={legacyHealth as typeof health} meter={meter} kiosk={build} />);
    expect(within(footer).queryByRole("status")).not.toBeInTheDocument();
    rerender(
      <VersionFooter api={health} meter={{ ...meter, inputs_fingerprint: null }} kiosk={build} />,
    );
    expect(footer).toHaveTextContent("meter a1b2c3d (inputs unknown)");
    expect(footer).not.toHaveTextContent("Build mismatch");
    rerender(<VersionFooter api={health} meter={{ ...meter, git_dirty: true }} kiosk={build} />);
    expect(within(footer).getByRole("status")).toHaveTextContent("Dirty build");
    expect(footer).not.toHaveTextContent("Build mismatch");
    rerender(<VersionFooter api={health} meter={{ ...meter, git_sha: "unknown" }} kiosk={build} />);
    expect(footer).toHaveTextContent("meter unknown");
    expect(within(footer).getByRole("status")).toHaveTextContent("Build identity incomplete");
    expect(footer).not.toHaveTextContent("Build mismatch");
    rerender(<VersionFooter api={null} meter={undefined} kiosk={build} />);
    expect(footer).toHaveTextContent("api unknown");
    expect(footer).toHaveTextContent("meter unknown");
    expect(footer).not.toHaveTextContent("Build mismatch");
  });
  it("gives each machine one tile: status chip, one reading, a 24 h sparkline and when it was seen", () => {
    const now = 1_798_600_000_000;
    const site = siteFixtures(false, "24h", "1h", now);
    const fleet = fixtures(false, "24h", "1h", now).fleet;
    for (const node of fleet.nodes) node.online = true;
    const views: Record<string, DeviceView | null> = {
      "factory-gpu": site.deviceView,
      "factory-console": site.consoleView,
      "factory-mac": site.macView,
      "factory-kvm": site.kvmView,
    };
    const machines = (nodes = fleet.nodes, shown = views): Machine[] =>
      nodes.map((node) => {
        const view = shown[node.name] ?? null;
        return {
          id: node.name,
          href: `/devices/${node.name}`,
          assessment: machineStatus({ node, health: "healthy", view, now }),
          view,
          history: node.name === "factory-gpu" ? site.deviceHistory : null,
          seenMs: view?.device.observed_at_ms ?? node.last_seen_ms ?? null,
        };
      });
    const { rerender } = render(
      <MachinesSection machines={machines()} loading={false} error={null} now={now} />,
    );
    const tile = (name: string) => screen.getByRole("link", { name: new RegExp(`^${name}\\b`) });
    const gpu = tile("factory-gpu");
    expect(gpu).toHaveAttribute("href", "/devices/factory-gpu");
    expect(gpu).toHaveTextContent(/^factory-gpu\S*\s*\w+/);
    expect(gpu).toHaveTextContent(/CPU \d+% · RAM \d+% · disk \d+%/);
    expect(
      within(gpu).getByRole("img", { name: /^CPU 24 h: average \d+%, peak \d+%$/ }),
    ).toBeVisible();
    expect(tile("factory-kvm")).toHaveTextContent(/°C/);
    expect(tile("factory-mac")).toHaveTextContent("No CPU history yet.");
    for (const name of ["factory-gpu", "factory-console", "factory-mac", "factory-kvm"])
      expect(tile(name).querySelector("[data-status]")).not.toBeNull();

    // factory-mac switched off: Off in muted words, not counted as unhealthy. A machine with
    // no view says so instead of inventing a reading.
    const off = fleet.nodes.map((node) =>
      node.name === "factory-mac"
        ? { ...node, online: false, last_seen_ms: now - 3_600_000 }
        : node,
    );
    rerender(
      <MachinesSection
        machines={machines(off, { ...views, "factory-kvm": null })}
        loading={false}
        error={null}
        now={now}
      />,
    );
    expect(tile("factory-mac")).toHaveTextContent("Off");
    expect(tile("factory-mac")).toHaveTextContent("off · last seen 1 h ago");
    expect(tile("factory-mac").querySelector(".machine-reading.muted")).not.toBeNull();
    expect(tile("factory-kvm")).toHaveTextContent("No reading yet");
    expect(screen.getByRole("region", { name: "Machines" })).toHaveTextContent(/· 1 off ·/);
  });
  it("reads a remote agent that stopped reporting as Stale with its last-seen time", () => {
    const now = 1_798_600_000_000;
    const site = siteFixtures(false, "24h", "1h", now - 10 * 60_000);
    const node = { ...fixtures().fleet.nodes.find((item) => item.name === "factory-console")! };
    node.online = true;
    const assessment = machineStatus({ node, view: site.consoleView, now });
    expect(assessment.status).toBe("stale");
    render(
      <MachinesSection
        machines={[
          {
            id: "factory-console",
            href: "/devices/factory-console",
            assessment,
            view: site.consoleView,
            history: null,
            seenMs: site.consoleView.device.observed_at_ms,
          },
        ]}
        loading={false}
        error={null}
        now={now}
      />,
    );
    const tile = screen.getByRole("link", { name: /^factory-console/ });
    expect(tile).toHaveTextContent(/Stale · last seen [\d.]+ min ago/);
    expect(tile).not.toHaveTextContent("Healthy");
  });
  it("confirms a pending reference model from its banner and drops the banner", async () => {
    const fetch = api();
    const base = fetch.getMockImplementation()!;
    let status = 500;
    let confirmed = false;
    fetch.mockImplementation((path: string, init?: RequestInit) => {
      if (init?.method === "POST") return Promise.resolve(new Response("{}", { status }));
      if (confirmed && new URL(path, "http://localhost").pathname === "/v1/pricing") {
        const pricing = fixtures().pricing;
        for (const family of pricing.families)
          if (family.pending) ((family.selected = family.pending), (family.pending = null));
        return Promise.resolve(new Response(JSON.stringify(pricing)));
      }
      return base(path);
    });
    render(<App />);
    await openLlmDetails();
    const button = await screen.findByRole("button", {
      name: "Confirm anthropic/claude-sonnet-5.6 for Claude Sonnet",
    });
    fireEvent.click(button);
    expect(await screen.findByText("Confirm failed. Try again.")).toBeInTheDocument();
    expect(button).toBeEnabled();
    status = 200;
    fireEvent.click(button);
    expect(await screen.findByText("Confirmed. Updating…")).toBeInTheDocument();
    expect(button).toBeDisabled();
    expect(fetch).toHaveBeenCalledWith(
      "/v1/pricing/confirm/Claude%20Sonnet",
      expect.objectContaining({ method: "POST" }),
    );
    confirmed = true;
    act(() => {
      MockSource.latest.dispatchEvent(
        new MessageEvent("pricing.changed", {
          data: JSON.stringify({
            type: "pricing.changed",
            ts_ms: Date.now(),
            data: { family: "Claude Sonnet", pending_model_id: null },
          }),
        }),
      );
    });
    await waitFor(() =>
      expect(screen.queryByText(/New reference model available/)).not.toBeInTheDocument(),
    );
    expect(screen.queryByRole("button", { name: /^Confirm / })).not.toBeInTheDocument();
  });
  it("renders every section, null tps, pricing estimates and a pending banner", async () => {
    api();
    render(<App />);
    expect(screen.getAllByLabelText("Loading section").length).toBeGreaterThan(0);
    const requests = within(await screen.findByRole("region", { name: "Requests" }));
    expect(await requests.findByText("$71.61")).toBeInTheDocument();
    expect(screen.getByRole("contentinfo", { name: "Running versions" })).toHaveTextContent(
      "meter a1b2c3d",
    );
    // The banner names every problem, each linking to the page that explains it.
    const banner = screen.getByRole("status", { name: "Status" });
    await waitFor(() => expect(banner).toHaveTextContent("need attention"));
    expect(within(banner).getByRole("link", { name: /^Local LLM · Degraded/ })).toHaveAttribute(
      "href",
      "/llm",
    );
    expect(requests.getByText("Degraded")).toBeInTheDocument();
    const machines = within(screen.getByRole("region", { name: "Machines" }));
    expect(machines.getByRole("link", { name: /^factory-gpu/ })).toHaveAttribute(
      "href",
      "/devices/factory-gpu",
    );
    // factory-mac is a satellite switched off: Off, and left out of the healthy count.
    expect(screen.getByRole("region", { name: "Machines" })).toHaveTextContent("· 1 off ·");
    expect(
      within(screen.getByRole("region", { name: "GPU" })).getByText("9 GiB"),
    ).toBeInTheDocument();
    expect(await screen.findByLabelText("GPU utilization history")).toBeInTheDocument();
    await openLlmDetails();
    showDetails("pricing and spend avoided");
    showDetails("model performance");
    showDetails("recent requests");
    expect(await screen.findByText("+ $1.12 estimated (pre-history)")).toBeInTheDocument();
    expect(
      screen.getByText("New reference model available: anthropic/claude-sonnet-5.6"),
    ).toBeInTheDocument();
    expect(
      screen.getByText(
        /Spend avoided keeps pricing at anthropic\/claude-sonnet-5\.5 until you confirm/,
      ),
    ).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Claude Sonnet" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "ChatGPT mid-tier" })).toBeInTheDocument();
    expect(screen.getByText("8 unpriced · anthropic/claude-sonnet-5.5")).toBeInTheDocument();
    expect(screen.getByText("3 unpriced · openai/gpt-6.1-sol")).toBeInTheDocument();
    // Only the family with a pending model offers a confirm button.
    expect(
      screen.getAllByRole("button", { name: /^Confirm / }).map((b) => b.getAttribute("aria-label")),
    ).toEqual(["Confirm anthropic/claude-sonnet-5.6 for Claude Sonnet"]);
    expect(within(screen.getByRole("table")).getByText("— / 56.8")).toBeInTheDocument();
    // The live request log lives on /llm.
    const event: StreamEvent = {
      type: "llm.request",
      ts_ms: 1000,
      data: {
        model: "factory-code",
        prompt_tokens: 1234,
        output_tokens: 456,
        latency_ms: 812,
        client_hostname: "test-client",
      },
    };
    act(() => {
      MockSource.latest.onopen?.();
      MockSource.latest.onmessage?.(new MessageEvent("message", { data: JSON.stringify(event) }));
    });
    expect(screen.getByText("Live")).toBeInTheDocument();
    expect(screen.getByRole("log")).toHaveTextContent("test-client");
    await act(() =>
      MockSource.latest.dispatchEvent(
        new MessageEvent("llm.request", {
          data: JSON.stringify({
            type: "llm.request",
            ts_ms: 1001,
            data: {
              model: null,
              prompt_tokens: null,
              output_tokens: null,
              latency_ms: 104,
              client_hostname: "unknown-usage",
            },
          }),
        }),
      ),
    );
    expect(screen.getByRole("log")).toHaveTextContent("Non-model request");
    expect(screen.getByRole("log")).toHaveTextContent("— in · — out");
    fireEvent.click(screen.getByRole("link", { name: "factory" }));
    await screen.findByRole("heading", { name: "Factory at a glance" });
    act(() => {
      MockSource.latest.dispatchEvent(
        new MessageEvent("gpu.sample", {
          data: JSON.stringify({
            type: "gpu.sample",
            ts_ms: 1000,
            data: { ...fixtures().gpu.current, utilization_percent: 91 },
          }),
        }),
      );
    });
    expect(screen.getByText("91 %")).toBeInTheDocument();
    expect(screen.getByText("Busy")).toBeInTheDocument();
    api(true);
    act(() => MockSource.latest.onerror?.());
    expect(screen.getByText("Reconnecting")).toBeInTheDocument();
    act(() => MockSource.latest.onopen?.());
    await screen.findByText("Meter unavailable. Usage cannot be retrieved.");
    expect(await screen.findByText("factory-gpu is down")).toBeInTheDocument();
  });
  it("refreshes fleet, pricing and usage when their SSE change events arrive", async () => {
    api();
    render(<App />);
    await screen.findByText("$71.61");
    api(true);
    act(() =>
      MockSource.latest.onmessage?.(
        new MessageEvent("message", {
          data: JSON.stringify({
            type: "fleet.change",
            ts_ms: 1,
            data: { node: "factory-gpu", service: "meter", ok: false },
          }),
        }),
      ),
    );
    expect(await screen.findByText("factory-gpu is down")).toBeInTheDocument();
    expect(screen.getByText("$71.61")).toBeInTheDocument();
    await act(() =>
      MockSource.latest.dispatchEvent(
        new MessageEvent("pricing.changed", {
          data: JSON.stringify({
            type: "pricing.changed",
            ts_ms: 2,
            data: { family: "Claude Sonnet", pending_model_id: null },
          }),
        }),
      ),
    );
    await screen.findByText("Pricing provider unavailable. Reference rates are unknown.");
    expect(screen.getByText("Meter unavailable. Usage cannot be retrieved.")).toBeInTheDocument();
  });
  it("keeps cards and the mounted GPU chart while stream-triggered refetches are pending", async () => {
    const fetch = api();
    render(<App />);
    const chart = await screen.findByLabelText("GPU utilization history");
    const machines = within(screen.getByRole("region", { name: "Machines" }));
    await waitFor(() => expect(machines.getByRole("link", { name: /^factory-gpu/ })).toBeVisible());
    const calls = (path: string) => fetch.mock.calls.filter(([url]) => url === path).length;
    const before = [calls("/v1/gpu?range=1h"), calls("/v1/devices")];
    fetch.mockImplementation(() => new Promise<Response>(() => {}));
    act(() => {
      MockSource.latest.onopen?.();
      MockSource.latest.onopen?.(); // a reopen refetches every snapshot, GPU history included
      MockSource.latest.dispatchEvent(
        new MessageEvent("devices.sample", {
          data: JSON.stringify({ type: "devices.sample", ts_ms: Date.now(), data: null }),
        }),
      );
    });
    expect([calls("/v1/gpu?range=1h"), calls("/v1/devices")]).toEqual(before.map((n) => n + 1));
    expect(screen.queryByLabelText("Loading section")).not.toBeInTheDocument();
    // Same node: the chart was not remounted, so Recharts tweens from its previous series.
    expect(screen.getByLabelText("GPU utilization history")).toBe(chart);
    expect(machines.getByRole("link", { name: /^factory-gpu/ })).toBeVisible();
  });
  it("keeps the verdict chip list in place when every issue clears and comes back", async () => {
    const fetch = api();
    const serve = fetch.getMockImplementation()!;
    let recovered = false;
    fetch.mockImplementation(async (path: string) => {
      const response = await serve(path);
      if (!recovered) return response;
      if (path === "/v1/fleet") {
        const fleet = (await response.json()) as ReturnType<typeof fixtures>["fleet"];
        for (const node of fleet.nodes) {
          node.online = true;
          for (const service of node.services) Object.assign(service, { ok: true, detail: null });
        }
        return new Response(JSON.stringify(fleet));
      }
      if (path === "/v1/pricing") {
        const pricing = (await response.json()) as ReturnType<typeof fixtures>["pricing"];
        for (const family of pricing.families) family.pending = null;
        return new Response(JSON.stringify(pricing));
      }
      return response;
    });
    render(<App />);
    const banner = within(screen.getByRole("status", { name: "Status" }));
    await banner.findByText(/backup-timer failing/);
    const items = screen.getByRole("list", { name: "Attention items" });
    const issues = within(items).getAllByRole("listitem").length;
    const change = (ok: boolean) =>
      act(async () => {
        const event = (type: string, data: unknown) =>
          MockSource.latest.dispatchEvent(
            new MessageEvent(type, { data: JSON.stringify({ type, ts_ms: Date.now(), data }) }),
          );
        event("fleet.change", { node: "factory-gpu", service: "backup-timer", ok });
        event("pricing.changed", { family: "Claude Sonnet", pending_model_id: null });
      });
    recovered = true;
    await change(true);
    await waitFor(() => expect(banner.queryByText(/backup-timer failing/)).not.toBeInTheDocument());
    expect(banner.queryByText(/pricing update pending/)).not.toBeInTheDocument();
    // The chip list stays mounted; only its contents change.
    expect(screen.getByRole("list", { name: "Attention items" })).toBe(items);
    recovered = false;
    await change(false);
    expect(await banner.findByText(/backup-timer failing/)).toBeVisible();
    expect(screen.getByRole("list", { name: "Attention items" })).toBe(items);
    expect(within(items).getAllByRole("listitem")).toHaveLength(issues);
  });
  it("renders outage nulls and warnings without dropping other sections", async () => {
    api(true);
    render(<App />);
    await screen.findByText("Meter unavailable. Usage cannot be retrieved.");
    expect(screen.getByText("Telemetry unavailable")).toBeInTheDocument();
    expect(
      screen.getByText("Pricing provider unavailable. Reference rates are unknown."),
    ).toBeInTheDocument();
    await openLlmDetails();
    showDetails("pricing and spend avoided");
    showDetails("model performance");
    expect(await screen.findByText("No model requests in this range.")).toBeInTheDocument();
    expect(screen.getByText("ChatGPT mid-tier reference: — · rates: —")).toBeInTheDocument();
  });
  it("keeps endpoint errors isolated and exposes section empty states", async () => {
    api(false, "/v1/fleet", true);
    render(<App />);
    // factory-gpu still has its tile from /v1/devices; the fleet read failure is said once.
    const machines = within(await screen.findByRole("region", { name: "Machines" }));
    expect(await machines.findByText("Couldn't refresh · HTTP 503")).toBeInTheDocument();
    expect(machines.getByRole("link", { name: /^factory-gpu/ })).toBeInTheDocument();
    expect(screen.getByText("No GPU history available.")).toBeInTheDocument();
    await openLlmDetails();
    showDetails("pricing and spend avoided");
    showDetails("model performance");
    expect(await screen.findByText("No model requests in this range.")).toBeInTheDocument();
    expect(screen.getByText("No reference pricing configured.")).toBeInTheDocument();
  });
  it("changes the usage range", async () => {
    const fetch = api();
    render(<App />);
    const day = count(fixtures().usage.totals.requests);
    const requests = await screen.findByRole("region", { name: "Requests" });
    await waitFor(() => expect(requests).toHaveTextContent(`Last 24 h${day}`));
    expect(within(requests).queryByRole("button")).not.toBeInTheDocument();
    await openLlmDetails();
    showDetails("pricing and spend avoided");
    const clicked = fetch.mock.calls.length;
    fireEvent.click(screen.getByRole("button", { name: "7d" }));
    await screen.findByText("$23.87");
    // /llm's insight keeps reading the last 24 h at 7d, and the overview keeps saying the
    // last 24 h, whatever range /llm last chose.
    expect(
      fetch.mock.calls.slice(clicked).filter(([url]) => url === "/v1/llm/usage?range=24h"),
    ).toHaveLength(1);
    fireEvent.click(screen.getByRole("link", { name: "factory" }));
    const back = await screen.findByRole("region", { name: "Requests" });
    await waitFor(() => expect(back).toHaveTextContent(`Last 24 h${day}`));
  });
  it("reopens the stream after silence and refetches on the next open, not before", async () => {
    vi.useFakeTimers();
    const fetch = api();
    render(<App />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    const first = MockSource.latest;
    const closed = vi.spyOn(first, "close");
    act(() => first.onopen?.());
    expect(screen.getByText("Live")).toBeInTheDocument();
    const fleetFetches = () =>
      fetch.mock.calls.filter(([path]: [string]) => path.startsWith("/v1/fleet")).length;
    // A keepalive event just under the limit keeps the socket.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(STREAM_SILENCE_MS - 1);
    });
    act(() => first.onmessage?.(new MessageEvent("message", { data: "{}" })));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(STREAM_SILENCE_MS - 1);
    });
    expect(closed).not.toHaveBeenCalled();
    expect(screen.getByText("Live")).toBeInTheDocument();
    // Silence past the limit drops the socket and schedules a reopen within the first backoff.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(closed).toHaveBeenCalled();
    expect(screen.getByText("Reconnecting")).toBeInTheDocument();
    const before = fleetFetches();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000);
    });
    expect(MockSource.latest).not.toBe(first);
    expect(fleetFetches()).toBe(before);
    act(() => MockSource.latest.onopen?.());
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("Live")).toBeInTheDocument();
    expect(fleetFetches()).toBe(before + 1);
    vi.useRealTimers();
  });
  it("refreshes displayed values at 60 seconds, not before", async () => {
    vi.useFakeTimers();
    api();
    render(<App />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("$71.61")).toBeInTheDocument();
    // Change usage; the other contracts stay unchanged.
    const data = fixtures();
    vi.stubGlobal("fetch", (path: string) => {
      const routes: Record<string, unknown> = {
        "/v1/health": data.health,
        "/v1/fleet": data.fleet,
        "/v1/gpu": data.gpu,
        "/v1/pricing": data.pricing,
        "/v1/llm/usage": {
          ...data.usage,
          spend_avoided: [
            {
              family: "ChatGPT mid-tier",
              model_id: null,
              usd: 17.89,
              estimated_usd: 0,
              unpriced_requests: 0,
            },
          ],
        },
      };
      return Promise.resolve(new Response(JSON.stringify(routes[path.split("?")[0] ?? ""])));
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(59_999);
    });
    expect(screen.getByText("$71.61")).toBeInTheDocument();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(screen.getByText("$17.89")).toBeInTheDocument();
  });
  it("slides in only the ticker rows that arrive after mount", () => {
    const request = (ts_ms: number, model: string) =>
      ({
        type: "llm.request",
        ts_ms,
        data: { model, prompt_tokens: 10, output_tokens: 5, latency_ms: 50, client_hostname: "c" },
      }) as const;
    // The stream starts empty on a normal load; the first row to arrive is new.
    const empty = render(<TickerSection requests={[]} connected />);
    empty.rerender(<TickerSection requests={[request(1000, "first")]} connected />);
    expect(screen.getByRole("heading", { name: "first" }).closest("li")).toHaveClass("fk-new");
    empty.unmount();
    // Rows present at mount stay still (newest first); a later arrival is the only new row.
    const existing = [request(2000, "older-b"), request(1000, "older-a")];
    const { rerender } = render(<TickerSection requests={existing} connected />);
    const olderB = screen.getByRole("heading", { name: "older-b" }).closest("li");
    expect(olderB).not.toHaveClass("fk-new");
    rerender(<TickerSection requests={[request(3000, "newer"), ...existing]} connected />);
    expect(screen.getByRole("heading", { name: "newer" }).closest("li")).toHaveClass("fk-new");
    expect(screen.getByRole("heading", { name: "older-b" }).closest("li")).toBe(olderB);
    expect(olderB).not.toHaveClass("fk-new");
    expect(screen.getByRole("heading", { name: "older-a" }).closest("li")).not.toHaveClass(
      "fk-new",
    );
  });
});
it("reduces all SSE types, bounds the ticker and rejects malformed frames", () => {
  let state = streamReducer(initialLiveState, {
    type: "gpu.sample",
    ts_ms: 10,
    data: fixtures().gpu.current ?? null,
  });
  state = streamReducer(state, {
    type: "fleet.change",
    ts_ms: 11,
    data: { node: "gpu", service: "meter", ok: false },
  });
  state = streamReducer(state, {
    type: "pricing.changed",
    ts_ms: 12,
    data: { family: "ChatGPT mid-tier", pending_model_id: null },
  });
  for (let i = 0; i < 9; i++)
    state = streamReducer(state, {
      type: "llm.request",
      ts_ms: i,
      data: {
        model: `model-${i}`,
        prompt_tokens: 11,
        output_tokens: 42,
        latency_ms: 812,
        client_hostname: "client",
      },
    });
  expect(state.requests.map((event) => event.data.model)).toEqual([
    "model-8",
    "model-7",
    "model-6",
    "model-5",
    "model-4",
    "model-3",
  ]);
  expect(state.fleetRevision).toBe(1);
  expect(state.pricingRevision).toBe(1);
  expect(state.gpu?.memory_total_mib).toBe(12288);
  expect(streamReducer(state, { type: "gpu.sample", ts_ms: 20, data: null }).gpu).toBeNull();
  expect(parseEvent({ type: "llm.request", ts_ms: 1, data: { model: "bad" } })).toBeNull();
  expect(parseEvent({ type: "gpu.sample", ts_ms: 1, data: null })).not.toBeNull();
  expect(parseEvent({ type: "invented", ts_ms: 1, data: {} })).toBeNull();
});
