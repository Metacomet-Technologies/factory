import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";
import App from "../App";
import { ciDailyFixture, ciFixtures } from "../../mock/ci-fixtures";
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
    const ephemeral = runners.getByText("factory-linux runner · ephemeral").closest("tr")!;
    expect(ephemeral).toHaveTextContent("factory-linux-20261231170512-9f3a2c");
    expect(ephemeral).toHaveTextContent("Online · busy");
    expect(runners.getByRole("link", { name: "factory · CI / rust (tests)" })).toHaveAttribute(
      "href",
      "https://github.com/Metacomet-Technologies/factory/actions/runs/9000",
    );
    expect(runners.getByText("factory, pass-the-baton, wingman")).toBeInTheDocument();
    expect(runners.getByText("factory-linux-runner.service")).toBeInTheDocument();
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
    expect(runs.getByText("1 of 3 readable")).toBeInTheDocument();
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
    expect(groups).toHaveTextContent("factory-linux");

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
    // ci.db's 7 days: 41 passed and 9 failed, cancelled left out: 82%, under 90%. The
    // snapshot's latest runs alone would say 78%.
    expect(header).toHaveTextContent(
      "CI 82% pass over 7 days · 2 of 2 runners online · 1 job queued, oldest 4 min",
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
