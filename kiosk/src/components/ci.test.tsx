import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";
import App from "../App";
import { ciCapacityFixture, ciDailyFixture, ciFixtures } from "../../mock/ci-fixtures";
import { fixtures } from "../../mock/fixtures";
import { siteFixtures } from "../../mock/site-fixtures";
import type { CiView } from "../api/types";

class MockSource extends EventTarget {
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onmessage: ((message: MessageEvent<string>) => void) | null = null;
  close() {}
}
beforeEach(() => {
  document.documentElement.dataset.theme = "dark";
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

/** Serves the mock API with `view` as /v1/ci. */
function serve(view: CiView) {
  const data = fixtures();
  const site = siteFixtures();
  const ci = ciFixtures(false, "1h");
  const routes: Record<string, unknown> = {
    "/v1/health": data.health,
    "/v1/fleet": data.fleet,
    "/v1/gpu": data.gpu,
    "/v1/ups": { generated_at_ms: Date.now(), current: null, warnings: [] },
    "/v1/devices": site.devices,
    "/v1/devices/factory-gpu": site.deviceView,
    "/v1/devices/factory-gpu/history": site.deviceHistory,
    "/v1/devices/factory-mac/history": site.macHistory,
    "/v1/ci": view,
    "/v1/ci/history": ci.history,
  };
  const fetch = vi.fn((path: string) => {
    const url = new URL(path, "http://localhost");
    if (url.pathname === "/v1/ci/capacity")
      return Promise.resolve(
        new Response(
          JSON.stringify(ciCapacityFixture(url.searchParams.get("range") as "24h" | "7d" | "30d")),
        ),
      );
    if (url.pathname === "/v1/ci/daily")
      return Promise.resolve(
        new Response(
          JSON.stringify(ciDailyFixture(url.searchParams.get("range") as "24h" | "7d" | "30d")),
        ),
      );
    return Promise.resolve(new Response(JSON.stringify(routes[url.pathname] ?? null)));
  });
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

async function open(path: string, view: CiView) {
  const fetch = serve(view);
  window.history.replaceState(null, "", path);
  render(<App />);
  await screen.findByRole("main");
  return fetch;
}
const region = (name: string) => screen.findByRole("region", { name });

describe("/ci", () => {
  it("shows every section with today's GitHub access and what each blocked part needs", async () => {
    // The URL hash opens every drill-down, as a reload of an opened page would.
    await open("/ci#runners,routing,hosts,repos,access", ciFixtures(false).view);
    const runners = within(await region("Runners"));
    const ephemeral = runners.getByText("factory-linux-s2-20270101185713-ad7774").closest("tr")!;
    expect(ephemeral).toHaveTextContent("factory-linux runner · ephemeral");
    expect(ephemeral).toHaveTextContent("Online · busy");
    expect(runners.getByRole("link", { name: "factory · CI / rust (tests)" })).toHaveAttribute(
      "href",
      "https://github.com/Metacomet-Technologies/factory/actions/runs/9000",
    );
    expect(
      runners.getByText("ad-engine, factory, neon, pass-the-baton, website, wingman"),
    ).toBeInTheDocument();
    expect(runners.getByText("factory-linux-runner@3.service")).toBeInTheDocument();
    expect(runners.getByText("3 total · 0 in 15 min")).toBeInTheDocument();
    expect(runners.getByText("tech.metacomet.factory-mac-runner")).toBeInTheDocument();

    const access = within(await region("GitHub access"));
    expect(
      access.getByText(
        "Repository permissions → Actions: Read, with the app installed on this repository",
      ),
    ).toBeInTheDocument();
    expect(
      access.getByText(
        "Installation repository access: add pass-the-baton, wingman (or all repositories)",
      ),
    ).toBeInTheDocument();
    expect(
      access.getByText("metadata: read · organization_self_hosted_runners: write"),
    ).toBeInTheDocument();

    const queue = within(await region("Queue"));
    expect(queue.getByText("Partial access")).toBeInTheDocument();
    expect(queue.getByRole("link", { name: "Kiosk / devices (matrix)" })).toBeInTheDocument();
    expect(queue.queryByText("Stuck: idle runner")).not.toBeInTheDocument();

    const runs = within(await region("Runs by repository"));
    expect(runs.getByText("6 of 8 readable")).toBeInTheDocument();
    expect(runs.getByText(/78% success · avg 12\.5 min over 10 runs/)).toBeInTheDocument();
    expect(runs.getAllByText("failure")).toHaveLength(2);
    expect(runs.getByText(/Not readable: pass-the-baton, wingman/)).toBeInTheDocument();

    const routing = within(await region("Routing"));
    const factory = routing.getByText("factory").closest("tr")!;
    expect(within(factory).getAllByText(/variable unreadable/)).toHaveLength(2);
    const [, linux, mac, groups] = within(factory).getAllByRole("cell");
    expect(linux).toHaveTextContent(
      "factory-linuxvariable unreadable · ran on factory-linux, GitHub-hosted",
    );
    expect(mac).toHaveTextContent("—variable unreadable");
    expect(groups).toHaveTextContent("linux-private");

    const usage = within(await region("Usage"));
    expect(usage.getByText("Computed, not billing")).toBeInTheDocument();
    expect(
      usage.getByText(/Needs Organization permissions → Administration: Read/),
    ).toBeInTheDocument();
    expect(usage.getAllByText("2,940 min").length).toBeGreaterThan(0);

    const hosts = within(await region("Runner hosts during jobs"));
    expect(hosts.getByText("2 labelled factory-linux-runner=job")).toBeInTheDocument();
    expect(hosts.getByText("6.4 GB (7, 4.1 GB reclaimable)")).toBeInTheDocument();
  });

  it("leads with the 7-day pass rate and the latest runs; details wait collapsed", async () => {
    await open("/ci", ciFixtures(false).view);
    const heading = await screen.findByRole("heading", { level: 2, name: "CI" });
    const header = heading.closest<HTMLElement>("[data-slot='page-header']")!;
    // Slots, not GitHub's registrations: two stale offline ones are not offline runners,
    // and black Mac absent is its standby.
    expect(header).toHaveTextContent(
      "CI runs on your machines: 4 of 4 Linux slots ready, 2 of 2 Mac minis ready, black Mac on standby.",
    );
    const strip = screen.getByRole("status", { name: "CI safety net" });
    expect(strip).toHaveTextContent("Fallback standing by");
    expect(strip).toHaveTextContent("checked 3 min ago");
    // ci.db's 7 days: 41 passed and 9 failed, cancelled left out: 82%, under 90%. The
    // snapshot's latest runs alone would say 78%.
    expect(strip).toHaveTextContent("82% pass over 7 days · 1 job queued, oldest 4 min");
    const machines = within(await region("Machines"));
    const gpu = within(machines.getByRole("list", { name: "factory-gpu runners" }));
    expect(gpu.getAllByRole("listitem").map((slot) => slot.textContent)).toEqual([
      "Slot 1Idle",
      "Slot 2Busy · factory · rust (tests) · 6 min",
      "Slot 3Busy · ad-engine · ci · 2 min",
      "Slot 4Idle",
    ]);
    expect(machines.getByRole("link", { name: /factory-gpu/ })).toHaveAttribute(
      "href",
      "/devices/factory-gpu",
    );
    expect(machines.getByText("Linux slots · 3 CPU · 6 GB each")).toBeInTheDocument();
    expect(machines.getByText("Standby (overflow)")).toBeInTheDocument();
    expect(
      machines.getByText(
        /2 old runner registrations GitHub still lists as offline are not counted/,
      ),
    ).toBeInTheDocument();
    expect(screen.getByRole("article", { name: "Slots ready" })).toHaveTextContent(
      "6 of 6Linux 4/4 · Mac 2/2 · 3 busy",
    );
    // Where each repo runs: neon's ci on factory-gpu, its deploy on GitHub.
    const where = within(await region("Where each repo runs"));
    const row = (name: string) => where.getByText(name).closest("li")!;
    expect(row("neon")).toHaveTextContent("Mixedci on our Linux · deploy on GitHub");
    expect(row("ad-engine")).toHaveTextContent("Our Linux");
    expect(row("ad-engine")).toHaveTextContent("Passedfactory-gpu slot 3 · tests");
    expect(row("ranger-stations")).toHaveTextContent("iPhone on our Mac · lint on GitHub");
    expect(row("xgenesports")).toHaveTextContent("GitHub");
    // History: slot use, queue wait and where jobs ran share one range.
    expect(await region("Runner slots in use")).toHaveTextContent("out of 4 Linux and 2 Mac");
    const jobs = await region("Where jobs ran");
    await waitFor(() =>
      expect(
        within(jobs).getByRole("group", {
          name: /^CI jobs per hour, last 24 h: \d+ our machines · \d+ github-hosted$/,
        }),
      ).toBeInTheDocument(),
    );
    expect(screen.getByRole("article", { name: "Pass rate 7 d" })).toHaveTextContent(
      "82%Degraded · 9 failed · 41 passed",
    );
    // Today alone: 8 passed and 2 failed.
    expect(screen.getByRole("article", { name: "Pass rate 24 h" })).toHaveTextContent(
      "80%Degraded · 2 failed · 8 passed",
    );
    expect(screen.getByRole("article", { name: "Queue" })).toHaveTextContent(
      "1 jobHealthy · oldest 4 min · not stuck",
    );
    // Failed runs are one click away, newest first.
    const runs = within(screen.getByRole("region", { name: "Recent runs" }));
    const list = () => within(runs.getByRole("list", { name: "Runs" }));
    expect(list().getAllByRole("listitem")).toHaveLength(10);
    fireEvent.click(runs.getByRole("button", { name: "Failed" }));
    await waitFor(() => expect(list().getAllByRole("listitem")).toHaveLength(2));
    for (const item of list().getAllByRole("listitem")) expect(item).toHaveTextContent("Failed");
    // GitHub access, runners and the rest are collapsed until asked for.
    expect(screen.getByText("Show details: GitHub access")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "GitHub access" })).not.toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Runners" })).not.toBeInTheDocument();
  });

  it("charts runs for today and the 6 days before, every bar labelled, on one baseline, with a tooltip per day", async () => {
    await open("/ci", ciFixtures(false, "24h").view);
    const panel = within(await region("Runs per day"));
    // /v1/ci/daily?range=7d covers 168 h, so it has 8 calendar days; the chart shows 7.
    const plot = await panel.findByRole("group", { name: /^CI runs per day over 7 days: / });
    const bars = within(plot).getAllByRole("img");
    expect(bars).toHaveLength(7);
    const ago = (offset: number) => {
      const day = new Date();
      day.setHours(0, 0, 0, 0);
      day.setDate(day.getDate() - offset);
      return day;
    };
    expect(bars.map((bar) => bar.querySelector(".ci-bar-day")?.textContent)).toEqual(
      [6, 5, 4, 3, 2, 1, 0].map(
        (offset) =>
          `${ago(offset).toLocaleDateString("en-US", { weekday: "short" })} ${ago(offset).getDate()}`,
      ),
    );
    // One tab stop, today's bar; focus opens its tooltip with every fact of the day.
    expect(bars.map((bar) => bar.tabIndex)).toEqual([-1, -1, -1, -1, -1, -1, 0]);
    fireEvent.focus(bars[6]!);
    const tip = () => document.querySelector(".ci-bars-tip")!;
    const today = ago(0).toLocaleDateString("en-US", {
      weekday: "long",
      month: "long",
      day: "numeric",
      year: "numeric",
    });
    expect(tip()).toHaveTextContent(
      `${today}11 runs · 1 still running8 passed · 2 failed · 0 skipped · 1 cancelledPass rate 80%`,
    );
    expect(tip()).toHaveTextContent(/Busiest: \w[\w-]* \(6\), \w[\w-]* \(3\), \w[\w-]* \(3\)/);
    expect(tip()).toHaveTextContent("Jobs: 24 on our machines · 12 on GitHub-hosted");
    // Screen readers hear the same facts on the bar itself.
    expect(bars[6]).toHaveAccessibleName(
      new RegExp(
        `^${today}: 11 runs · 1 still running\\. 8 passed · 2 failed · 0 skipped · 1 cancelled\\. Pass rate 80%\\. Busiest: .+\\. Jobs: 24 on our machines · 12 on GitHub-hosted$`,
      ),
    );
    // The arrow keys move between days; Escape closes the tooltip.
    fireEvent.keyDown(bars[6]!, { key: "ArrowLeft" });
    expect(document.activeElement).toBe(bars[5]);
    fireEvent.focus(bars[5]!);
    expect(tip()).toHaveTextContent(
      ago(1).toLocaleDateString("en-US", {
        weekday: "long",
        month: "long",
        day: "numeric",
        year: "numeric",
      }),
    );
    fireEvent.keyDown(bars[5]!, { key: "Escape" });
    expect(document.querySelector(".ci-bars-tip")).toBeNull();
    // A tap opens a day too.
    fireEvent.click(bars[0]!);
    expect(tip()).toHaveTextContent(/7 runs5 passed · 1 failed · 0 skipped · 1 cancelled/);
    expect(panel.getByText("Skipped/cancelled")).toBeInTheDocument();
    // 30 days: a date under every bar, the month on the first bar and on the 1st.
    fireEvent.click(panel.getByRole("button", { name: "30d" }));
    const month = await panel.findByRole("group", { name: /^CI runs per day over 30 days: / });
    const days = within(month).getAllByRole("img");
    expect(days).toHaveLength(30);
    const labels = days.map((bar) => bar.querySelector(".ci-bar-day")?.textContent);
    expect(labels).toEqual(
      Array.from({ length: 30 }, (_, i) => {
        const day = ago(29 - i);
        return i === 0 || day.getDate() === 1
          ? day.toLocaleDateString("en-US", { month: "short", day: "numeric" })
          : String(day.getDate());
      }),
    );
    expect(labels.every(Boolean)).toBe(true);
  });

  it("says when the fallback moved Linux jobs to GitHub and which repos it moved", async () => {
    await open("/ci", ciFixtures(false, "24h", "fallback").view);
    const heading = await screen.findByRole("heading", { level: 2, name: "CI" });
    const header = heading.closest<HTMLElement>("[data-slot='page-header']")!;
    expect(header).toHaveTextContent(
      "Linux CI is on GitHub's runners for now: 0 of 4 Linux slots ready, 2 of 2 Mac minis ready, black Mac on standby.",
    );
    expect(header).toHaveTextContent("Degraded");
    const strip = screen.getByRole("status", { name: "CI safety net" });
    expect(strip).toHaveTextContent("Fallback ACTIVE: jobs on GitHub runners");
    expect(strip).toHaveTextContent("9 of 9 repos moved");
    const machines = within(await region("Machines"));
    expect(machines.getByText("0 of 4 ready")).toBeInTheDocument();
    expect(machines.getAllByText("· service running, not registered with GitHub")).toHaveLength(4);
    const where = within(await region("Where each repo runs"));
    expect(where.getByText("3 moved to GitHub by the fallback")).toBeInTheDocument();
    expect(where.getByText("ad-engine").closest("li")!).toHaveTextContent(
      "GitHub · moved by the fallback",
    );
  });

  it("shows runners and fallback as unknown when an older factory-api leaves them out", async () => {
    const { fleet: _fleet, fallback: _fallback, ...older } = ciFixtures(false, "24h").view;
    await open("/ci", older);
    const heading = await screen.findByRole("heading", { level: 2, name: "CI" });
    expect(heading.closest("[data-slot='page-header']")!).toHaveTextContent(
      "CI runners unknown: the runner list could not be read.",
    );
    expect(screen.getByRole("status", { name: "CI safety net" })).toHaveTextContent(
      "Fallback status unknown",
    );
    window.history.replaceState(null, "", "/");
    window.dispatchEvent(new PopStateEvent("popstate"));
    expect(await screen.findByRole("link", { name: /^CI · / })).toBeInTheDocument();
  });

  it("turns Degraded after 15 min of a short slot and when the fallback check fails", async () => {
    await open("/ci", ciFixtures(false, "24h", "short").view);
    const strip = await screen.findByRole("status", { name: "CI safety net" });
    expect(strip).toHaveTextContent("Fallback check failingGitHub 502: Bad Gateway");
    const heading = screen.getByRole("heading", { level: 2, name: "CI" });
    expect(heading.closest("[data-slot='page-header']")!).toHaveTextContent(
      "3 of 4 Linux slots ready, 1 of 2 Mac minis ready",
    );
    expect(document.querySelector(".page-title-row [data-status]")).toHaveAttribute(
      "data-status",
      "degraded",
    );
    const gpu = within(screen.getByRole("list", { name: "factory-gpu runners" }));
    expect(gpu.getAllByRole("listitem")[2]).toHaveTextContent(
      "Slot 3Offline · service running, not registered with GitHub",
    );
    // The overview banner says why, and black Mac absent is never one of the reasons.
    window.history.replaceState(null, "", "/");
    window.dispatchEvent(new PopStateEvent("popstate"));
    const banner = await screen.findByRole("link", { name: /^CI · Degraded/ });
    expect(banner).toHaveAccessibleName(/3 of 4 Linux slots/);
    expect(banner).not.toHaveAccessibleName(/black/i);
  });

  it("flags a stuck job in the queue and on the overview tile", async () => {
    const view = ciFixtures(false).view;
    view.queue.items[0] = {
      ...view.queue.items[0]!,
      wait_ms: 22 * 60_000,
      stuck: true,
      idle_candidates: ["factory-mac"],
    };
    await open("/ci#runners", view);
    const queue = within(await region("Queue"));
    expect(queue.getByText("Stuck: idle runner")).toBeInTheDocument();
    expect(screen.getByRole("article", { name: "Queue" })).toHaveTextContent("Down · 1 stuck");
    window.history.replaceState(null, "", "/");
    window.dispatchEvent(new PopStateEvent("popstate"));
    const card = await screen.findByRole("link", { name: "CI runners, queue and runs" });
    expect(card).toHaveAttribute("href", "/ci");
    await waitFor(() => expect(card).toHaveTextContent("Down · 1 stuck"));
    expect(within(card).getByRole("region", { name: "CI" })).toHaveAttribute("data-tone", "fail");
    // The stuck job is Down in the banner too, and links to /ci.
    expect(screen.getByRole("link", { name: /^CI · Down · 1 stuck/ })).toHaveAttribute(
      "href",
      "/ci",
    );
  });

  it("links CI from the header and says when nothing is published yet", async () => {
    const empty = ciFixtures(false).view;
    await open("/ci", {
      ...empty,
      availability: "not_published",
      detail: "CI snapshot not published; the devices component installs factory-ci.timer",
      observed_at_ms: null,
    });
    expect(document.querySelector('header.topbar a[href="/ci"]')).toHaveTextContent("CI");
    expect(
      await screen.findByText(
        "Not published: CI snapshot not published; the devices component installs factory-ci.timer",
      ),
    ).toBeInTheDocument();
  });
});
