import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Cpu, Moon, Sun, Info, Workflow } from "lucide-react";
import { useApi, useDayHistories, useDeviceViews } from "./api/client";
import { useStream } from "./api/stream";
import { useBuildUpdate } from "./api/build-update";
import type { UsageRange, GpuRange, DeviceRange, DeviceView } from "./api/types";
import { GpuSection } from "./components/sections";
import {
  EventsSection,
  MachinesSection,
  RequestsSection,
  SystemsSection,
  type Machine,
} from "./components/overview";
import { Button } from "./components/ui/button";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "./components/ui/tooltip";
import { LiveIndicator } from "./components/ui/live-indicator";
import { PageHeader } from "./components/ui/page-header";
import { Verdict } from "./components/ui/verdict";
import { VersionFooter } from "./components/version-footer";
import { UpsBadge, upsState } from "./components/ups";
import UpsPage from "./components/ups-page";
import DevicesPage from "./components/devices-page";
import LlmPage from "./components/llm-page";
import type { SyncSummary } from "./components/llm-summary";
import NetworkPage from "./components/network-page";
import CiPage from "./components/ci-page";
import { CiSection } from "./components/ci";
import { parseAmbient } from "./ambient/mode";
import { startAmbientPerf } from "./ambient/perf";
import { AmbientScene } from "./ambient/scene";
import { ciStatus, dailyQuery, passRate, runsToday } from "./lib/ci";
import { MarkerSource } from "./lib/markers";
import { machineStatus } from "./lib/devices";
import { pulse } from "./lib/motion";
import { freshStatus, networkBadge } from "./lib/network";
import { seen } from "./lib/format";
import type { Assessment } from "./lib/status";
import {
  gpuStatus,
  insight,
  llmStatus,
  networkStatus,
  rollup,
  syncStatus,
  upsStatus,
  type RollupItem,
} from "./lib/verdict";

// The topology map is gone; an old bookmark lands on the overview.
if (window.location.pathname === "/topology") history.replaceState(history.state, "", "/");

// Read once at load: `?ambient=none|static` is a diagnostic override, `?perf=1` samples frames.
const ambient = parseAmbient(window.location.search);

// The document is the page scroller, so every history entry keeps its own offset: a link opens
// its page at the top, and Back/Forward return to where that page was left. The browser's own
// restoration would run before the routed page renders and replay the previous page's offset.
history.scrollRestoration = "manual";
const newEntry = () => `${Date.now()}-${Math.random()}`;
const offsets = new Map<string, number>();
/** The current entry's key; fragment links (the skip link) add entries without one. */
function currentEntry() {
  const state = history.state as { entry?: string } | null;
  if (state?.entry) return state.entry;
  const key = newEntry();
  history.replaceState({ ...state, entry: key }, "");
  return key;
}
let entry = currentEntry();

/** Same-origin links without a modifier key route in-app; everything else falls through. */
function followLink(event: globalThis.MouseEvent) {
  if (event.defaultPrevented || event.button !== 0) return;
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const anchor = (event.target as Element | null)?.closest("a[href]");
  if (!(anchor instanceof HTMLAnchorElement) || anchor.target || anchor.hasAttribute("download"))
    return;
  if (anchor.origin !== window.location.origin || anchor.hash) return;
  event.preventDefault();
  if (anchor.pathname === window.location.pathname) return;
  entry = currentEntry();
  const next = newEntry();
  offsets.set(next, 0);
  window.history.pushState({ entry: next }, "", anchor.pathname);
  window.dispatchEvent(new PopStateEvent("popstate"));
}

/** Breadcrumb segments for the top bar; every crumb except the last links to a higher level. */
/** Tiles read in this order: the GPU server, then the satellites; others follow by name. */
const MACHINE_ORDER = ["factory-gpu", "factory-mac", "factory-kvm", "factory-console"];
const machineOrder = (id: string) => {
  const at = MACHINE_ORDER.indexOf(id);
  return at === -1 ? MACHINE_ORDER.length : at;
};

export function crumbs(path: string): { label: string; href: string }[] {
  const parts = path.split("/").filter(Boolean);
  if (parts.length === 0) return [{ label: "dashboard", href: "/" }];
  // Devices live on the dashboard fleet grid, so the "devices" crumb returns there.
  return parts.map((part, i) => ({
    label: part,
    href: i === 0 && part === "devices" ? "/" : `/${parts.slice(0, i + 1).join("/")}`,
  }));
}

// One shared one-second tick. Only the subtrees that show a relative time or a countdown
// subscribe through <Clock>, so the tick never re-renders the dashboard tree, and every
// subscriber receives the same timestamp in the same batch.
const ticks = new Set<(now: number) => void>();
let tick: ReturnType<typeof setInterval> | undefined;
function subscribeTick(listener: (now: number) => void) {
  if (ticks.size === 0)
    tick = setInterval(() => {
      const now = Date.now();
      for (const notify of ticks) notify(now);
    }, 1000);
  ticks.add(listener);
  return () => {
    ticks.delete(listener);
    if (ticks.size === 0) clearInterval(tick);
  };
}
function Clock({ children }: { children: (now: number) => ReactNode }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => subscribeTick(setNow), []);
  return children(now);
}

export default function App() {
  const [path, setPath] = useState(() => window.location.pathname);
  const [usageRange, setUsageRange] = useState<UsageRange>("24h");
  const [gpuRange, setGpuRange] = useState<GpuRange>("1h");
  const [deviceRange, setDeviceRange] = useState<DeviceRange>("24h");
  const [restore, setRestore] = useState<{ top: number } | null>(null);
  useLayoutEffect(() => {
    if (!restore) return;
    const apply = () => window.scrollTo({ top: restore.top, behavior: "instant" });
    apply();
    if (restore.top === 0) return;
    // The restored page may still be loading: hold the offset while the document grows (the
    // first scroll clamps, then scroll anchoring drifts), until the reader scrolls or 2 s pass.
    const growth = new ResizeObserver(apply);
    growth.observe(document.documentElement);
    const inputs = ["wheel", "touchstart", "pointerdown", "keydown"] as const;
    const stop = () => {
      growth.disconnect();
      clearTimeout(timer);
      for (const input of inputs) window.removeEventListener(input, stop);
    };
    const timer = setTimeout(stop, 2000);
    for (const input of inputs) window.addEventListener(input, stop, { passive: true });
    return stop;
  }, [restore]);
  useEffect(() => {
    const sync = () => {
      setPath(window.location.pathname);
      const next = currentEntry();
      if (next === entry) return;
      offsets.set(entry, window.scrollY);
      entry = next;
      // A fragment link's new entry has no offset yet: the browser has scrolled to its target.
      const top = offsets.get(next);
      if (top !== undefined) setRestore({ top });
    };
    window.addEventListener("popstate", sync);
    document.addEventListener("click", followLink);
    return () => {
      window.removeEventListener("popstate", sync);
      document.removeEventListener("click", followLink);
    };
  }, []);
  useEffect(() => (ambient.perf ? startAmbientPerf(ambient.mode) : undefined), []);
  const [healthOpen, setHealthOpen] = useState(false);
  const [dark, setDark] = useState(() => document.documentElement.dataset.theme === "dark");
  const [followsSystem, setFollowsSystem] = useState(
    () => !document.documentElement.dataset.themePreference,
  );
  useEffect(() => {
    if (!followsSystem) return;
    const preference = matchMedia("(prefers-color-scheme: dark)");
    const update = (event: MediaQueryListEvent) => setDark(event.matches);
    preference.addEventListener("change", update);
    return () => preference.removeEventListener("change", update);
  }, [followsSystem]);
  useEffect(() => {
    document.documentElement.dataset.theme = dark ? "dark" : "light";
    document.documentElement.classList.toggle("dark", dark);
  }, [dark]);
  const live = useStream();
  const health = useApi("/v1/health");
  const fleet = useApi("/v1/fleet", "", live.fleetRevision + live.snapshotRevision);
  const usage = useApi(
    "/v1/llm/usage",
    `?range=${usageRange}`,
    live.pricingRevision + live.snapshotRevision,
  );
  const gpu = useApi("/v1/gpu", `?range=${gpuRange}`, live.snapshotRevision);
  const ups = useApi("/v1/ups", "", live.snapshotRevision + live.upsWarningRevision);
  const upsCurrent = live.upsAt > (ups.data?.generated_at_ms ?? 0) ? live.ups : ups.data?.current;
  const upsWarnings = ups.data?.warnings ?? (ups.error ? [ups.error] : []);
  const network = useApi("/v1/network", "", live.networkRevision + live.snapshotRevision);
  // The overview's Requests card and the /llm insight and volume bars always read the last
  // 24 h, 7 days and (on /llm) 30 days, whatever range /llm last chose; a window reuses
  // `usage` while that is its range.
  const onLlm = path === "/llm";
  const usageOtherDay = useApi(
    "/v1/llm/usage",
    "?range=24h",
    live.pricingRevision + live.snapshotRevision,
    { enabled: (path === "/" || onLlm) && usageRange !== "24h" },
  );
  const usageDay = usageRange === "24h" ? usage : usageOtherDay;
  const usageOtherWeek = useApi(
    "/v1/llm/usage",
    "?range=7d",
    live.pricingRevision + live.snapshotRevision,
    { enabled: (path === "/" || onLlm) && usageRange !== "7d" },
  );
  const usageWeek = usageRange === "7d" ? usage : usageOtherWeek;
  const usageOtherMonth = useApi(
    "/v1/llm/usage",
    "?range=30d",
    live.pricingRevision + live.snapshotRevision,
    { enabled: onLlm && usageRange !== "30d" },
  );
  const usageMonth = usageRange === "30d" ? usage : usageOtherMonth;
  // Chart markers: alerts and deploys on the overview, the machine pages and /ci.
  const charted = path === "/" || path === "/ci" || path.startsWith("/devices/");
  const alerts = useApi("/v1/alerts", "", live.snapshotRevision + live.fleetRevision, {
    enabled: charted || onLlm,
  });
  const deploys = useApi("/v1/deploys", "?range=30d", live.snapshotRevision, {
    enabled: charted,
  });
  const markerSource = useMemo(
    () => ({ deploys: deploys.data, alerts: alerts.data }),
    [deploys.data, alerts.data],
  );
  const pricing = useApi("/v1/pricing", "", live.pricingRevision + live.snapshotRevision);
  // The overview's CI tile; /ci reads its own copy.
  const ci = useApi("/v1/ci", "", live.snapshotRevision, { enabled: path === "/" });
  // The true 7-day pass rate from ci.db, for the CI card, the banner and the insight.
  const ciDaily = useApi("/v1/ci/daily", dailyQuery("7d"), live.snapshotRevision, {
    enabled: path === "/",
  });
  const deviceRevision = live.devicesRevision + live.snapshotRevision;
  const devices = useApi("/v1/devices", "", deviceRevision);
  // Remote devices use the templated OpenAPI paths; factory-gpu keeps its literal ones.
  const remoteId = /^\/devices\/([a-z0-9][a-z0-9-]{0,62})$/.exec(path)?.[1];
  const remote = remoteId !== undefined && remoteId !== "factory-gpu" ? remoteId : null;
  const deviceCurrent = useApi(
    remote ? (`/v1/devices/${remote}` as "/v1/devices/{device_id}") : "/v1/devices/factory-gpu",
    "",
    deviceRevision,
  );
  const deviceHistory = useApi(
    remote
      ? (`/v1/devices/${remote}/history` as "/v1/devices/{device_id}/history")
      : "/v1/devices/factory-gpu/history",
    `?range=${deviceRange}`,
    deviceRevision,
    { enabled: path.startsWith("/devices/") },
  );
  const collectorDown = live.connected && live.devices === null;
  const deviceView = collectorDown
    ? null
    : live.connected && live.devices
      ? live.devices
      : deviceCurrent.data;
  const deviceError = collectorDown ? "Device collector unavailable" : deviceCurrent.error;
  // A pushed remote view wins only while it is newer than the last fetch, so a fetched
  // stale view is never replaced by an older live frame.
  const remoteLive = remote && live.connected ? live.remoteDevices[remote] : undefined;
  const remoteView =
    remoteLive && remoteLive.generated_at_ms > (deviceCurrent.data?.generated_at_ms ?? 0)
      ? remoteLive
      : deviceCurrent.data;
  // Fleet tiles: one read per device at load and on reconnect (60 s fallback), then the
  // stream's frames. factory-gpu reuses the view above.
  // /llm reads them too, for the agents' upload queues in its sync details.
  const tileIds =
    path === "/" || onLlm
      ? (devices.data?.devices ?? [])
          .map((device) => device.device_id)
          .filter((id) => id !== "factory-gpu")
      : [];
  const tileFetched = useDeviceViews(tileIds, live.snapshotRevision);
  const tileViews: Record<string, DeviceView | null> = { "factory-gpu": deviceView };
  for (const id of tileIds) {
    const fetched = tileFetched.data[id];
    const pushed = live.connected ? live.remoteDevices[id] : undefined;
    tileViews[id] =
      pushed && pushed.generated_at_ms > (fetched?.generated_at_ms ?? 0)
        ? pushed
        : (fetched ?? null);
  }
  // The tiles' 24 h CPU sparklines, every machine including factory-gpu.
  const dayHistories = useDayHistories(
    path === "/" ? (devices.data?.devices ?? []).map((device) => device.device_id) : [],
    live.snapshotRevision,
  );
  useBuildUpdate(live.snapshotRevision, usage.loading || gpu.loading);
  // One pulse per refresh: every revision that triggers a refetch or a pushed frame, but
  // not the per-second GPU samples. The first render is the initial load, not an event.
  const refresh =
    live.snapshotRevision +
    live.fleetRevision +
    live.pricingRevision +
    live.devicesRevision +
    live.networkRevision +
    live.upsEventRevision;
  const firstRefresh = useRef(true);
  useEffect(() => {
    if (firstRefresh.current) {
      firstRefresh.current = false;
      return;
    }
    pulse();
  }, [refresh]);
  const machines = (now: number): Machine[] => {
    const nodes = fleet.data?.nodes ?? [];
    const listed = devices.data?.devices ?? [];
    const ids = [
      ...new Set([...nodes.map((node) => node.name), ...listed.map((d) => d.device_id)]),
    ].sort((a, b) => machineOrder(a) - machineOrder(b));
    return ids.map((id) => {
      const node = nodes.find((item) => item.name === id);
      const device = listed.find((item) => item.device_id === id);
      const view = tileViews[id] ?? null;
      const error = id === "factory-gpu" ? (deviceError ?? undefined) : tileFetched.errors[id];
      return {
        id,
        href: device?.href ?? null,
        assessment: machineStatus({ node, health: device?.health, view, error, now }),
        view,
        history: dayHistories.data[id] ?? null,
        seenMs:
          view?.ingest?.last_received_at_ms ??
          view?.device.observed_at_ms ??
          node?.last_seen_ms ??
          null,
      };
    });
  };
  /** Meter sync and the agents' upload queues: the overview's Sync row and /llm's sync details. */
  const syncSummary = (fleetMachines: Machine[], now: number): SyncSummary => {
    const devices = fleetMachines.flatMap((machine) =>
      machine.view?.ingest
        ? [{ id: machine.id, view: machine.view, off: machine.assessment.status === "off" }]
        : [],
    );
    return {
      ...syncStatus(health, alerts, usageDay.data, devices, now),
      syncedAt: health.data?.meter_sync?.synced_at_ms ?? null,
      error: health.data?.meter_sync?.error ?? null,
      laggingSince:
        alerts.data?.active.find((alert) => alert.key === "meter:sync")?.opened_at_ms ?? null,
      devices,
    };
  };
  const overview = (now: number) => {
    const fleetMachines = machines(now);
    const gpuAssessment = gpuStatus(gpu, live.gpu, alerts.data, now);
    const ciAssessment = ci.data
      ? ciStatus(ci.data, now, ciDaily.data)
      : ci.error
        ? ciStatus(null, now, null)
        : null;
    const upsLabel = upsState({ current: upsCurrent, now });
    const upsAssessment = upsStatus(upsLabel, upsCurrent);
    const badge = networkBadge(freshStatus(network.data, now));
    const networkAssessment = networkStatus(network, badge);
    const sync = syncSummary(fleetMachines, now);
    const llmAssessment = llmStatus(usageDay, pricing);
    const shared: [string, string, Assessment | null][] = [
      ["GPU", "/devices/factory-gpu", gpuAssessment],
      ["CI", "/ci", ciAssessment],
      ["UPS", "/ups", upsAssessment],
      ["Network", "/network", networkAssessment],
      ["Sync", "/", sync],
      ["Local LLM", "/llm", llmAssessment],
    ];
    const items: RollupItem[] = [
      ...fleetMachines.map((machine) => ({
        name: machine.id,
        href: machine.href ?? "/",
        assessment: machine.assessment,
        machine: true,
      })),
      ...shared.flatMap(([name, href, assessment]) =>
        assessment ? [{ name, href, assessment, machine: false }] : [],
      ),
    ];
    const rate = passRate(ciDaily.data).percent;
    return {
      fleetMachines,
      gpuAssessment,
      ciAssessment,
      upsLabel,
      upsAssessment,
      badge,
      networkAssessment,
      sync,
      llmAssessment,
      banner: rollup(items),
      insight: insight({
        machines: fleetMachines.map((machine) => machine.assessment),
        ciRunsToday: ciDaily.data ? runsToday(ciDaily.data, now) : null,
        ciPass: rate,
        requests: usageDay.data ? usageDay.data.totals.requests : null,
      }),
    };
  };
  return (
    <TooltipProvider>
      <MarkerSource value={markerSource}>
        <AmbientScene mode={ambient.mode} dark={dark} />
        <a href="#main" className="skip-link">
          Skip to dashboard
        </a>
        <header className="topbar">
          <nav className="brand" aria-label="Breadcrumb">
            <a href="/" className="brand-home">
              <img src="/lockup.svg" alt="" className="brand-lockup brand-lockup-light" />
              <img src="/lockup-dark.svg" alt="" className="brand-lockup brand-lockup-dark" />
              <h1 className="sr-only">factory</h1>
            </a>
            <ol className="crumbs">
              {crumbs(path).map((crumb, i, all) => (
                <li key={crumb.href}>
                  <span className="crumb-sep" aria-hidden="true">
                    /
                  </span>
                  {i === all.length - 1 ? (
                    <span aria-current="page">{crumb.label}</span>
                  ) : (
                    <a href={crumb.href}>{crumb.label}</a>
                  )}
                </li>
              ))}
            </ol>
          </nav>
          <div className="header-actions">
            <a href="/ci" className="topbar-link">
              <Workflow aria-hidden="true" size={18} />
              <span>CI</span>
            </a>
            <LiveIndicator status={live.status} />
            <Clock>
              {(now) => <UpsBadge current={upsCurrent} now={now} warnings={upsWarnings} />}
            </Clock>
            {/* Opens on hover and focus, and toggles on a tap: touch screens have no hover. */}
            <Tooltip open={healthOpen} onOpenChange={setHealthOpen}>
              <TooltipTrigger
                closeOnClick={false}
                onClick={() => setHealthOpen((open) => !open)}
                render={
                  <Button variant="ghost" size="icon" aria-label="API health details">
                    <Info />
                  </Button>
                }
              />
              <TooltipContent>
                {health.error
                  ? `API health: ${health.error}`
                  : health.data
                    ? `API ${health.data.version} · uptime ${Math.round(health.data.uptime_ms / 60000)} min`
                    : "Checking API health…"}
              </TooltipContent>
            </Tooltip>
            <Button
              variant="ghost"
              size="icon"
              aria-label={dark ? "Use light theme" : "Use dark theme"}
              onClick={() => {
                const preference = dark ? "light" : "dark";
                const followsSystem = !dark === matchMedia("(prefers-color-scheme: dark)").matches;
                if (followsSystem) delete document.documentElement.dataset.themePreference;
                else document.documentElement.dataset.themePreference = preference;
                setFollowsSystem(followsSystem);
                setDark(!dark);
                try {
                  if (followsSystem) localStorage.removeItem("factory-theme");
                  else localStorage.setItem("factory-theme", preference);
                } catch {}
              }}
            >
              {dark ? <Sun /> : <Moon />}
            </Button>
          </div>
        </header>
        {remote ? (
          <Clock>
            {(now) => (
              <DevicesPage
                deviceId={remote}
                view={remoteView}
                node={fleet.data?.nodes.find((node) => node.name === remote)}
                history={deviceHistory.data}
                historyLoading={deviceHistory.loading}
                historyError={deviceHistory.error}
                range={deviceRange}
                setRange={setDeviceRange}
                error={deviceCurrent.error}
                loading={deviceCurrent.loading}
                connected={live.connected}
                // A pushed frame triggers a refetch, so the newer GET is just as current; the
                // page shows Live only while the agent link itself is live.
                live={live.connected && remoteView != null}
                now={now}
              />
            )}
          </Clock>
        ) : path === "/devices/factory-gpu" ? (
          <Clock>
            {(now) => (
              <DevicesPage
                deviceId="factory-gpu"
                gpu={{ resource: gpu, range: gpuRange, setRange: setGpuRange, live: live.gpu }}
                view={deviceView}
                node={fleet.data?.nodes.find((node) => node.name === "factory-gpu")}
                history={deviceHistory.data}
                historyLoading={deviceHistory.loading}
                historyError={deviceHistory.error}
                range={deviceRange}
                setRange={setDeviceRange}
                error={deviceError}
                loading={deviceCurrent.loading}
                connected={live.connected}
                live={live.connected && live.devices != null}
                now={now}
              />
            )}
          </Clock>
        ) : path === "/llm" ? (
          <Clock>
            {(now) => (
              <LlmPage
                usage={usage}
                day={usageDay}
                week={usageWeek}
                month={usageMonth}
                pricing={pricing}
                health={health.data}
                range={usageRange}
                setRange={setUsageRange}
                requests={live.requests}
                connected={live.connected}
                sync={syncSummary(machines(now), now)}
                now={now}
              />
            )}
          </Clock>
        ) : path === "/network" ? (
          <Clock>
            {(now) => <NetworkPage status={network} now={now} revision={live.snapshotRevision} />}
          </Clock>
        ) : path === "/ups" ? (
          <Clock>
            {(now) => (
              <UpsPage
                current={upsCurrent}
                status={{ loading: ups.loading && upsCurrent == null, error: ups.error }}
                now={now}
                warnings={ups.data?.warnings ?? []}
                live={live}
                revision={live.snapshotRevision + live.upsEventRevision}
              />
            )}
          </Clock>
        ) : path === "/ci" ? (
          <Clock>{(now) => <CiPage now={now} revision={live.snapshotRevision} />}</Clock>
        ) : (
          <main id="main" className="dashboard">
            <PageHeader
              eyebrow="Operations overview"
              title="Factory at a glance"
              aside="Auto-refreshes every 60s"
            />
            <Clock>
              {(now) => {
                const view = overview(now);
                const updated = Math.max(
                  fleet.data?.generated_at_ms ?? 0,
                  devices.data?.generated_at_ms ?? 0,
                );
                return (
                  <>
                    <Verdict
                      status={view.banner.status}
                      headline={view.banner.headline}
                      insight={view.insight}
                      problems={view.banner.problems}
                      updated={updated ? `Updated ${seen(updated, now)}` : undefined}
                      now={now}
                    />
                    <div className="dashboard-grid">
                      <MachinesSection
                        machines={view.fleetMachines}
                        loading={fleet.loading || devices.loading}
                        error={fleet.error ?? devices.error}
                        now={now}
                        index={0}
                      />
                      <GpuSection
                        resource={gpu}
                        live={live.gpu}
                        range={gpuRange}
                        setRange={setGpuRange}
                        assessment={view.gpuAssessment}
                        now={now}
                        icon={<Cpu />}
                        index={1}
                      />
                      <CiSection
                        resource={ci}
                        daily={ciDaily.data}
                        assessment={view.ciAssessment}
                        now={now}
                        index={2}
                      />
                      <RequestsSection
                        day={usageDay}
                        week={usageWeek}
                        pricing={pricing}
                        assessment={view.llmAssessment}
                        now={now}
                        index={3}
                      />
                      <SystemsSection
                        ups={{
                          label: view.upsLabel,
                          current: upsCurrent,
                          assessment: view.upsAssessment,
                        }}
                        network={{
                          status: network.data,
                          label: view.badge.label,
                          assessment: view.networkAssessment,
                        }}
                        sync={{
                          meter: view.sync.meter,
                          agents: view.sync.agents,
                          assessment: view.sync,
                        }}
                        now={now}
                        index={4}
                      />
                      <EventsSection alerts={alerts} now={now} index={5} />
                    </div>
                  </>
                );
              }}
            </Clock>
          </main>
        )}
        <VersionFooter
          api={health.data}
          meter={fleet.data?.nodes
            .flatMap((node) => node.services)
            .find(
              (service) =>
                service.name === "meter-http" ||
                (service.kind === "http" &&
                  URL.canParse(service.target) &&
                  new URL(service.target).pathname === "/meter/health"),
            )}
        />
      </MarkerSource>
    </TooltipProvider>
  );
}
