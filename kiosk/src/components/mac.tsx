import { lazy, Suspense } from "react";
import { Activity, Apple, Hammer } from "lucide-react";
import type { DeviceHistory, DeviceRange, MacOs } from "../api/types";
import { number, seen, withMonth } from "../lib/format";
import { KeyValue } from "./ui/key-value";
import { MeterBar } from "./ui/meter-bar";
import { Panel } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import { ResourceState } from "./sections";
import { Stat, StatGrid } from "./ui/stat";
import { StatusChip } from "./ui/status-chip";

const MacCharts = lazy(() => import("./mac-charts"));
const ranges: DeviceRange[] = ["1h", "24h", "7d"];

/** macos.rs: devices:factory-mac:disk:low_free opens under 10 % free, clears at 15 %. */
export const LOW_FREE_PERCENT = 10;
export const LOW_FREE_CLEAR_PERCENT = 15;

const words = (text: string) => text.replaceAll("_", " ");
const gib = (bytes: number | null | undefined) =>
  bytes == null ? "—" : number(bytes / 1024 ** 3, "GiB");
const level = (value: string | null | undefined, availability: string) =>
  value ? value[0]!.toUpperCase() + value.slice(1) : words(availability);

/**
 * factory-mac (Mac mini CI host) from the macOS agent: data volume free space (the one
 * alert), memory and thermal pressure, fans, SSD SMART, launchd failures, crash
 * reports, macOS updates and Time Machine; then the GitHub runner, Xcode DerivedData and
 * simulators; then 24 h of charts. A stale sample shows as Stored.
 */
export function MacPanels({
  mac,
  live,
  history,
  historyLoading,
  historyError,
  range,
  setRange,
  now,
}: {
  mac: MacOs;
  live: boolean;
  history: DeviceHistory | null;
  historyLoading: boolean;
  historyError: string | null;
  range: DeviceRange;
  setRange: (range: DeviceRange) => void;
  now: number;
}) {
  const disk = mac.data_volume;
  const free = disk.free_percent ?? null;
  const low = free != null && free < LOW_FREE_PERCENT;
  const memory = mac.memory_pressure;
  const thermal = mac.thermal;
  const jobs = mac.launchd;
  const crashes = mac.crashes;
  const updates = mac.updates;
  const tm = mac.time_machine;
  const runner = mac.runner;
  const read = `${live ? "Live" : "Stored"} · read ${seen(mac.observed_at_ms, now)}`;
  const points = history?.macos ?? [];
  const ssd =
    mac.ssd.length === 0
      ? "No internal disk found"
      : mac.ssd
          .map((s) =>
            s.availability === "available"
              ? `${s.device} ${s.smart_status}${s.model ? ` · ${s.model}` : ""}`
              : `${s.device} ${words(s.availability)}${s.detail ? `: ${s.detail}` : ""}`,
          )
          .join(" · ");
  const failing = mac.ssd.some((s) => s.healthy === false);
  return (
    <>
      <Panel
        title="Mac health"
        subtitle={`Agent, every 15 s · ${read}`}
        icon={<Apple />}
        index={4}
        className="device-summary"
        tone={live && low ? "warn" : undefined}
        aria-label="Mac health"
      >
        <StatGrid className="gpu-detail-stats">
          <Stat
            label="Data volume free"
            value={free}
            format={(n) => number(n, "%")}
            size="sm"
            tone={low ? "warn" : undefined}
            note={
              disk.availability === "available"
                ? `${gib(disk.free_bytes)} of ${gib(disk.size_bytes)}`
                : words(disk.availability)
            }
          />
          <Stat
            label="Memory pressure"
            value={level(memory.level, memory.availability)}
            size="sm"
            tone={memory.level === "critical" ? "warn" : undefined}
            note={
              memory.availability === "available"
                ? number(memory.free_percent, "% free")
                : undefined
            }
          />
          <Stat
            label="Thermal pressure"
            value={level(thermal.level, thermal.availability)}
            size="sm"
            tone={thermal.level && thermal.level !== "nominal" ? "warn" : undefined}
            note={
              thermal.availability === "available" ? "powermetrics" : (thermal.detail ?? undefined)
            }
          />
          <Stat
            label="SSD SMART"
            value={
              failing
                ? "Failing"
                : mac.ssd.some((s) => s.healthy === true)
                  ? "Verified"
                  : "Unsupported"
            }
            size="sm"
            tone={failing ? "warn" : undefined}
          />
        </StatGrid>
        <MeterBar
          label="Data volume used"
          value={free == null ? null : 100 - free}
          tone={
            free == null
              ? undefined
              : free < LOW_FREE_PERCENT
                ? "fail"
                : free < LOW_FREE_CLEAR_PERCENT
                  ? "warn"
                  : "ok"
          }
        />
        <KeyValue
          rows={[
            ["Disk", ssd],
            [
              "Fans",
              mac.fans.availability === "available"
                ? mac.fans.fans.map((f) => `${f.name} ${number(f.metric.value, "rpm")}`).join(" · ")
                : `${words(mac.fans.availability)}${mac.fans.detail ? `: ${mac.fans.detail}` : ""}`,
            ],
            [
              "Failed launchd jobs",
              jobs.availability !== "available"
                ? words(jobs.availability)
                : jobs.failed.length === 0
                  ? "None"
                  : `${number(jobs.failed_count)}: ${jobs.failed
                      .map((job) => `${job.label} (${job.last_exit})`)
                      .join(", ")}`,
            ],
            [
              "Crash reports, 24 h",
              crashes.availability !== "available"
                ? words(crashes.availability)
                : crashes.recent.length === 0
                  ? number(crashes.last_24h)
                  : `${number(crashes.last_24h)} · latest ${crashes.recent
                      .slice(0, 3)
                      .map((c) => `${c.process} ${seen(c.at_ms, now)}`)
                      .join(", ")}`,
            ],
            [
              "macOS updates",
              updates.availability !== "available"
                ? words(updates.availability)
                : updates.pending === 0
                  ? `None pending · checked ${seen(updates.observed_at_ms, now)}`
                  : `${number(updates.pending)} pending${updates.restart_required ? ", restart required" : ""}: ${updates.titles.join(", ")}`,
            ],
            [
              "Time Machine",
              tm.availability !== "available"
                ? (tm.detail ?? words(tm.availability))
                : `${tm.running ? "Backing up" : "Idle"} · last backup ${seen(tm.last_backup_ms, now)}`,
            ],
            ["macOS", `${mac.os_version ?? "—"} (${mac.os_build ?? "—"}) · ${mac.model ?? "—"}`],
          ]}
        />
        <p className="muted">
          Alerts only when the data volume stays under {LOW_FREE_PERCENT}% free for 10 min; clears
          at {LOW_FREE_CLEAR_PERCENT}%. Never while the Mac is off. Everything else is charted.
        </p>
      </Panel>
      <Panel
        title="CI host"
        subtitle={read}
        icon={<Hammer />}
        index={5}
        className="device-summary"
        action={
          runner.availability === "available" ? (
            <StatusChip tone={!live ? "neutral" : runner.online ? "ok" : "warn"} dot>
              {!live ? "Stored" : !runner.online ? "Runner offline" : runner.busy ? "Busy" : "Idle"}
            </StatusChip>
          ) : undefined
        }
        aria-label="CI host"
      >
        <StatGrid columns={2}>
          <Stat
            label="Xcode DerivedData"
            value={mac.derived_data.bytes ?? null}
            format={gib}
            size="sm"
            note={
              mac.derived_data.availability === "available"
                ? `measured ${seen(mac.derived_data.observed_at_ms, now)}`
                : (mac.derived_data.detail ?? words(mac.derived_data.availability))
            }
          />
          <Stat
            label="Simulators"
            value={mac.simulators.count ?? null}
            format={(n) => number(n)}
            size="sm"
            note={
              mac.simulators.availability === "available"
                ? "devices in the CI user's set"
                : (mac.simulators.detail ?? words(mac.simulators.availability))
            }
          />
        </StatGrid>
        <KeyValue
          rows={[
            [
              "GitHub runner",
              runner.availability !== "available"
                ? (runner.detail ?? words(runner.availability))
                : `${runner.online ? "Listener running" : "Listener not running"} · ${runner.busy ? "job running" : "no job"}`,
            ],
            ["Runner job", runner.label ?? "—"],
            ...(runner.availability === "available" && runner.detail
              ? [["Also installed", runner.detail.replace(/^also installed: /, "")] as const]
              : []),
          ]}
        />
        <p className="muted">
          While factory-api is unreachable and free space is under {LOW_FREE_PERCENT}%, the agent
          clears DerivedData and unavailable simulators itself, never during a build.
        </p>
      </Panel>
      <Panel
        title="Mac history"
        subtitle={
          history?.macos_since_ms == null
            ? "Stored by factory-api: raw 7 days, hourly after"
            : `Stored by factory-api · since ${seen(history.macos_since_ms, now)}`
        }
        icon={<Activity />}
        index={6}
        className="device-history"
        action={
          <RangeToggle
            value={range}
            options={withMonth(ranges, history?.macos_since_ms, now, range)}
            onChange={setRange}
            label="Mac range"
          />
        }
      >
        {historyLoading || historyError ? (
          <ResourceState loading={historyLoading} error={historyError} />
        ) : points.length === 0 ? (
          <p className="empty">No macOS samples in this range yet.</p>
        ) : (
          <Suspense fallback={<ResourceState loading error={null} />}>
            <MacCharts history={points} now={now} />
          </Suspense>
        )}
      </Panel>
    </>
  );
}
