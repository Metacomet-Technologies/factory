import { lazy, Suspense } from "react";
import { Activity, BatteryMedium, MonitorSmartphone } from "lucide-react";
import type {
  DashboardRefresh,
  DeviceHistory,
  DeviceRange,
  Platform,
  PressureResource,
} from "../api/types";
import { number, seen, withMonth } from "../lib/format";
import { KeyValue } from "./ui/key-value";
import { Panel } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import { ResourceState } from "./sections";
import { Stat, StatGrid } from "./ui/stat";
import { StatusChip } from "./ui/status-chip";

const PlatformCharts = lazy(() => import("./platform-charts"));
const ranges: DeviceRange[] = ["1h", "24h", "7d"];

/** alerts.rs: the thresholds the console alerts use, shown beside the readings. */
export const FAN_HOT_C = 70;
export const DASHBOARD_STALE_MS = 5 * 60_000;

const words = (text: string) => text.replaceAll("_", " ");

function pressureNote(resource: PressureResource) {
  const some = resource.some;
  return some
    ? `1 / 5 min ${number(some.avg60)} / ${number(some.avg300)}${resource.full ? ` · full ${number(resource.full.avg10, "%")}` : ""}`
    : words(resource.availability);
}

/** Whole ampere-hours (or watt-hours) from µAh (µWh). */
function capacity(value: number | null | undefined, unit: string | null | undefined) {
  return value == null ? "—" : number(value / 1e6, unit === "uWh" ? "Wh" : "Ah");
}

function stoppedWhileHot(platform: Platform) {
  const cpu = platform.cpu_package.value;
  return (
    cpu != null &&
    cpu >= FAN_HOT_C &&
    platform.chassis_fans.some((fan) => fan.metric.value != null && fan.metric.value <= 0)
  );
}

/** A dashboard fetch older than 5 min, or none since factory-api started 5 min ago. */
function dashboardStale(dashboard: DashboardRefresh | null | undefined, now: number) {
  if (dashboard?.availability !== "available") return null;
  return now - (dashboard.last_refresh_ms ?? dashboard.tracking_since_ms) >= DASHBOARD_STALE_MS;
}

/**
 * factory-console platform health from its agent: battery wear and charge limit, CPU
 * package and chassis fans, the discrete GPU, throttling, memory pressure, the T2
 * drivers, OOM kills, failed units, SSD wear and the kiosk itself, with 24 h history
 * charts. The console alerts live in /v1/alerts; a stale sample shows as Stored.
 */
export function PlatformPanels({
  platform,
  dashboard,
  live,
  history,
  historyLoading,
  historyError,
  range,
  setRange,
  now,
}: {
  platform: Platform;
  dashboard: DashboardRefresh | null | undefined;
  live: boolean;
  history: DeviceHistory | null;
  historyLoading: boolean;
  historyError: string | null;
  range: DeviceRange;
  setRange: (range: DeviceRange) => void;
  now: number;
}) {
  const battery = platform.battery;
  const limit = platform.charge_limit;
  const throttling = platform.throttling;
  const t2 = platform.t2;
  const units = platform.units;
  const kiosk = platform.kiosk;
  const missing = t2.components.filter((component) => !component.present);
  const hotStop = stoppedWhileHot(platform);
  const failed = units.availability === "available" ? units.failed : [];
  const fetchStale = dashboardStale(dashboard, now);
  const kioskDown =
    kiosk.browser_running === false || kiosk.screen_on === false || fetchStale === true;
  const read = `${live ? "Live" : "Stored"} · read ${seen(platform.observed_at_ms, now)}`;
  const points = history?.platform ?? [];
  const t2Chips = (
    <span className="flex flex-wrap gap-1">
      {t2.components.map((component) => (
        <StatusChip
          key={component.name}
          tone={component.present ? "ok" : "warn"}
          dot
          aria-label={component.present ? undefined : `Missing: ${component.name}`}
        >
          {component.name.replaceAll("_", " ")}
        </StatusChip>
      ))}
    </span>
  );
  return (
    <>
      <Panel
        title="Laptop health"
        subtitle={`Agent, every 15 s · ${read}`}
        icon={<BatteryMedium />}
        index={4}
        className="device-summary"
        tone={live && (missing.length > 0 || hotStop || failed.length > 0) ? "warn" : undefined}
        aria-label="Laptop health"
      >
        <StatGrid className="gpu-detail-stats">
          <Stat
            label="Battery health"
            value={battery.health_percent ?? null}
            format={(n) => number(n, "%")}
            size="sm"
            note={
              battery.availability === "available"
                ? `${number(battery.cycle_count)} cycles · ${capacity(battery.full, battery.unit)} of ${capacity(battery.full_design, battery.unit)} design`
                : words(battery.availability)
            }
          />
          <Stat
            label="Charge limit"
            value={limit.percent ?? null}
            format={(n) => number(n, "%")}
            size="sm"
            note={
              limit.availability === "available"
                ? (limit.source?.split("/").pop()?.replaceAll("_", " ") ?? undefined)
                : words(limit.availability)
            }
          />
          <Stat
            label="GPU temperature"
            value={platform.gpu_temperature.value ?? null}
            format={(n) => number(n, "°C")}
            size="sm"
            note={
              platform.gpu_temperature.availability === "available"
                ? "amdgpu edge"
                : words(platform.gpu_temperature.availability)
            }
          />
          <Stat
            label="Memory pressure"
            value={platform.memory_pressure.some?.avg10 ?? null}
            format={(n) => number(n, "%")}
            size="sm"
            note={pressureNote(platform.memory_pressure)}
          />
        </StatGrid>
        <KeyValue
          rows={[
            [
              "CPU package · fans",
              `${number(platform.cpu_package.value, "°C")} · ${
                platform.chassis_fans.length === 0
                  ? "no applesmc fans"
                  : platform.chassis_fans
                      .map(
                        (fan) =>
                          `${fan.name.replace("applesmc ", "")} ${number(fan.metric.value, "rpm")}`,
                      )
                      .join(" · ")
              }`,
            ],
            [
              "Thermal throttling",
              throttling.availability === "available"
                ? `${number(throttling.core_events)} core · ${number(throttling.package_events)} package events since boot`
                : words(throttling.availability),
            ],
            ["T2 drivers", t2.availability !== "available" ? words(t2.availability) : t2Chips],
            [
              "OOM kills",
              platform.oom_kills.availability === "available"
                ? `${number(platform.oom_kills.count)} since boot`
                : words(platform.oom_kills.availability),
            ],
            [
              "Failed units",
              units.availability !== "available"
                ? words(units.availability)
                : units.failed.length === 0
                  ? "None"
                  : units.failed
                      .map((unit) =>
                        unit.unit_file_state === "disabled" || unit.unit_file_state === "masked"
                          ? `${unit.name} (${unit.unit_file_state})`
                          : unit.name,
                      )
                      .join(", "),
            ],
            [
              "SSD wear",
              platform.ssd.length === 0
                ? "No SMART snapshot"
                : platform.ssd
                    .map((ssd) =>
                      ssd.availability !== "available"
                        ? `${ssd.kernel} unsupported`
                        : `${ssd.kernel} ${number(ssd.percentage_used, "% used")} · ${number(ssd.unsafe_shutdowns)} unsafe shutdowns`,
                    )
                    .join(" · "),
            ],
            ["Kernel", platform.kernel ?? "—"],
          ]}
        />
        <p className="muted">
          Alerts on a sharp battery health drop, T2 drivers missing, a chassis fan at 0 rpm at{" "}
          {FAN_HOT_C} °C or more, OOM kills and failed units; never while the console is off.
        </p>
      </Panel>
      <Panel
        title="Kiosk"
        subtitle={read}
        icon={<MonitorSmartphone />}
        index={5}
        className="device-summary"
        tone={live && kioskDown ? "warn" : undefined}
        action={
          kiosk.availability === "available" ? (
            <StatusChip tone={!live ? "neutral" : kioskDown ? "warn" : "ok"} dot>
              {!live ? "Stored" : kioskDown ? "Not live" : "Live"}
            </StatusChip>
          ) : undefined
        }
        aria-label="Kiosk"
      >
        <KeyValue
          rows={[
            [
              "Browser",
              kiosk.browser_running == null
                ? words(kiosk.availability)
                : kiosk.browser_running
                  ? `Running as ${kiosk.browser_user ?? "?"} · ${kiosk.app_host ?? "no --app"}`
                  : "Not running",
            ],
            [
              "Screen",
              kiosk.screen_on == null
                ? (kiosk.detail ?? "—")
                : `${kiosk.screen_on ? "On" : "Off"} · ${kiosk.panel ?? "panel"} ${kiosk.panel_status ?? "?"}, DPMS ${kiosk.panel_dpms ?? "?"}, backlight ${number(kiosk.backlight_percent, "%")}`,
            ],
            [
              "Dashboard fetch",
              dashboard?.availability !== "available"
                ? (dashboard?.detail ?? "Address not known yet")
                : dashboard.last_refresh_ms == null
                  ? `None since factory-api started ${seen(dashboard.tracking_since_ms, now)}`
                  : seen(dashboard.last_refresh_ms, now),
            ],
          ]}
        />
        <p className="muted">
          Not live when the browser is gone, the screen is off, or factory-api has seen no dashboard
          fetch from the console for 5 min; alerts after 2 min.
        </p>
      </Panel>
      <Panel
        title="Laptop history"
        subtitle={
          history?.platform_since_ms == null
            ? "Stored by factory-api: raw 7 days, hourly after"
            : `Stored by factory-api · since ${seen(history.platform_since_ms, now)}`
        }
        icon={<Activity />}
        index={6}
        className="device-history"
        action={
          <RangeToggle
            value={range}
            options={withMonth(ranges, history?.platform_since_ms, now, range)}
            onChange={setRange}
            label="Laptop range"
          />
        }
      >
        {historyLoading || historyError ? (
          <ResourceState loading={historyLoading} error={historyError} />
        ) : points.length === 0 ? (
          <p className="empty">No platform samples in this range yet.</p>
        ) : (
          <Suspense fallback={<ResourceState loading error={null} />}>
            <PlatformCharts history={points} now={now} />
          </Suspense>
        )}
      </Panel>
    </>
  );
}
