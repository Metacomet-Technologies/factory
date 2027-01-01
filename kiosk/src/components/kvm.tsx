import { lazy, Suspense } from "react";
import { Activity, MonitorCog } from "lucide-react";
import type { DeviceHistory, DeviceRange, KvmFlag, KvmView } from "../api/types";
import { number, seen, withMonth } from "../lib/format";
import { KeyValue } from "./ui/key-value";
import { Panel } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import { ResourceState } from "./sections";
import { Stat, StatGrid } from "./ui/stat";
import { StatusChip, type Tone } from "./ui/status-chip";

const KvmCharts = lazy(() => import("./kvm-charts"));
const ranges: DeviceRange[] = ["1h", "24h", "7d"];

/** kvm.rs: the alert thresholds, shown so a warm reading is read against them. */
export const KVM_HOT_C = 80;

const availability: Record<KvmView["availability"], [string, Tone]> = {
  available: ["Reachable", "ok"],
  // An off satellite is expected: neutral, like the fleet tile's "Off · satellite".
  unreachable: ["Unreachable", "neutral"],
  error: ["kvmd error", "warn"],
  not_published: ["Not published", "neutral"],
  permission_denied: ["Not readable", "warn"],
  stale: ["Stale", "warn"],
};

function flagChip(name: string, flag: KvmFlag | null | undefined) {
  if (!flag) return "—";
  const label = flag.now ? "Now" : flag.past ? "Since boot" : "Clear";
  return (
    <StatusChip
      key={name}
      tone={flag.now ? "warn" : "neutral"}
      aria-label={flag.now ? `Warning: ${name} now` : undefined}
    >
      {label}
    </StatusChip>
  );
}

/**
 * factory-kvm (PiKVM) hardware health from kvmd, read over SSH by a factory-gpu timer:
 * temperature, memory, throttling flags and platform, with in-memory history charts.
 * Chart only; the two kvmd alerts live in /v1/alerts.
 */
export function KvmPanels({
  kvm,
  history,
  historyLoading,
  historyError,
  range,
  setRange,
  now,
}: {
  kvm: KvmView;
  history: DeviceHistory | null;
  historyLoading: boolean;
  historyError: string | null;
  range: DeviceRange;
  setRange: (range: DeviceRange) => void;
  now: number;
}) {
  const [label, tone] = availability[kvm.availability];
  const health = kvm.health;
  const throttling = health?.throttling;
  const temp = health?.cpu_temp_c;
  const active = [throttling?.undervoltage, throttling?.freq_capped, throttling?.throttled].some(
    (flag) => flag?.now,
  );
  const platform = kvm.platform;
  const points = history?.kvm ?? [];
  return (
    <>
      <Panel
        title="PiKVM"
        subtitle={`kvmd over SSH every ${kvm.interval_ms / 1000} s${
          kvm.observed_at_ms == null ? "" : ` · ${seen(kvm.observed_at_ms, now)}`
        }`}
        icon={<MonitorCog />}
        index={4}
        className="device-summary"
        tone={active || (temp != null && temp >= KVM_HOT_C) ? "warn" : undefined}
        action={
          <StatusChip tone={tone} dot>
            {label}
          </StatusChip>
        }
        aria-label="PiKVM"
      >
        {health ? (
          <StatGrid className="gpu-detail-stats">
            <Stat
              label="CPU temperature"
              value={temp ?? null}
              format={(n) => number(n, "°C")}
              size="sm"
              tone={temp != null && temp >= KVM_HOT_C ? "warn" : undefined}
            />
            <Stat
              label="CPU"
              value={health.cpu_percent ?? null}
              format={(n) => number(n, "%")}
              size="sm"
            />
            <Stat
              label="Memory"
              value={health.memory_percent ?? null}
              format={(n) => number(n, "%")}
              size="sm"
              note={
                health.memory_available_bytes != null && health.memory_total_bytes != null
                  ? `${number(health.memory_available_bytes / 1024 ** 3, "GiB")} free of ${number(health.memory_total_bytes / 1024 ** 3, "GiB")}`
                  : undefined
              }
            />
          </StatGrid>
        ) : (
          <p className="muted">{kvm.detail ?? "No kvmd reading."}</p>
        )}
        <KeyValue
          rows={[
            ["Undervoltage", flagChip("undervoltage", throttling?.undervoltage)],
            ["Frequency capped", flagChip("frequency capped", throttling?.freq_capped)],
            ["Throttled", flagChip("throttled", throttling?.throttled)],
            [
              "Platform",
              platform
                ? [platform.model, platform.base, platform.board].filter(Boolean).join(" · ") || "—"
                : "—",
            ],
            ["Last reading", seen(kvm.last_available_ms ?? null, now)],
          ]}
        />
        <p className="muted">
          Alerts only when kvmd reports {KVM_HOT_C} °C or more, or a throttling flag now, for 3
          samples in a row; never while the PiKVM is off.
        </p>
      </Panel>
      <Panel
        title="PiKVM history"
        subtitle={
          history?.kvm_since_ms == null
            ? "Stored by factory-api: raw 7 days, hourly after"
            : `Stored by factory-api · since ${seen(history.kvm_since_ms, now)}`
        }
        icon={<Activity />}
        index={5}
        className="device-history"
        action={
          <RangeToggle
            value={range}
            options={withMonth(ranges, history?.kvm_since_ms, now, range)}
            onChange={setRange}
            label="PiKVM range"
          />
        }
      >
        {historyLoading || historyError ? (
          <ResourceState loading={historyLoading} error={historyError} />
        ) : points.length === 0 ? (
          <p className="empty">No kvmd samples in this range yet.</p>
        ) : (
          <Suspense fallback={<ResourceState loading error={null} />}>
            <KvmCharts history={points} now={now} />
          </Suspense>
        )}
      </Panel>
    </>
  );
}
