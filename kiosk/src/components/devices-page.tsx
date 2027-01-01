import { useMemo, useState, type ReactNode } from "react";
import {
  Cpu,
  HardDrive,
  MemoryStick,
  Network,
  RadioTower,
  ServerCog,
  Thermometer,
  Wrench,
} from "lucide-react";
import type { Resource } from "../api/client";
import type {
  DeviceHistory,
  DeviceRange,
  DeviceView,
  Fleet,
  Gpu,
  GpuRange,
  GpuSample,
  Metric,
  Service,
} from "../api/types";
import type { components } from "../api/generated";
import {
  chartPoints,
  freshenRemote,
  fullestFilesystem,
  linkState,
  machineInsight,
  machineStatus,
  memoryPercent,
  filesystemTrend,
  metricText,
  queueState,
  type LinkState,
} from "../lib/devices";
import { band, LIMITS, rank, statusText, worst, type Assessment } from "../lib/status";
import { gpuStatus } from "../lib/verdict";
import { ms, number, rangeWindow, seen, withMonth } from "../lib/format";
import { KeyValue } from "./ui/key-value";
import { MeterBar } from "./ui/meter-bar";
import { Drilldown } from "./ui/drilldown";
import { MetricGrid, MetricTile } from "./ui/metric-tile";
import { PageHeader } from "./ui/page-header";
import { Panel } from "./ui/panel";
import { ResourceState } from "./sections";
import { GpuDetailsPanels } from "./gpu-details";
import { HostMonitoringPanels } from "./host-monitoring";
import { KvmPanels } from "./kvm";
import { MacPanels } from "./mac";
import { PlatformPanels } from "./platform";
import { Stat, StatGrid } from "./ui/stat";
import { StatusBadge, StatusChip, type Tone } from "./ui/status-chip";
import type { SeriesPoint } from "../lib/series";
import { TrendCard } from "./trend-card";
import { useMarkers } from "../lib/markers";

type Availability = components["schemas"]["Availability"];

type FleetNode = Fleet["nodes"][number];
type HealthStatus = components["schemas"]["HealthStatus"];
const ranges: DeviceRange[] = ["1h", "24h", "7d"];
const gpuRanges: GpuRange[] = ["1h", "24h", "7d"];

function healthTone(status: HealthStatus): Tone {
  switch (status) {
    case "critical":
      return "fail";
    case "warning":
    case "stale":
      return "warn";
    case "healthy":
      return "ok";
    default:
      return "neutral";
  }
}

const percentTone = (value: number | null | undefined, warn = 80, fail = 95) =>
  value == null ? "muted" : value >= fail ? "fail" : value >= warn ? "warn" : "ok";

const availabilityText = (value: Availability) => value.replaceAll("_", " ");

/** A byte count in the units metricText uses for byte metrics. */
const bytes = (value: number): Metric => ({
  value,
  unit: "bytes",
  observed_at_ms: 0,
  availability: "available",
  detail: null,
});

/** Numeric stat that tweens on live updates while keeping the metric's unit formatting. */
function MetricStat({
  label,
  metric,
  tone,
  size,
}: {
  label: string;
  metric: Metric;
  tone?: "ok" | "warn" | "fail" | undefined;
  size?: "sm" | "md" | "lg" | undefined;
}) {
  return (
    <Stat
      label={label}
      value={metric.value ?? null}
      format={(n) => (n == null ? "—" : metricText({ ...metric, value: n }))}
      tone={tone}
      size={size}
      note={
        metric.value == null && metric.availability !== "available"
          ? availabilityText(metric.availability)
          : undefined
      }
    />
  );
}

const linkText: Record<LinkState, string> = {
  waiting: "Waiting for first sample",
  live: "Live",
  stale: "Stale",
  offline: "Offline",
};
const linkTone: Record<LinkState, Tone> = {
  waiting: "neutral",
  live: "ok",
  stale: "warn",
  offline: "fail",
};

/** Transport and collection freshness for a remote device's agent, plus its capability limits. */
function AgentLink({ view, now }: { view: DeviceView; now: number }) {
  const ingest = view.ingest!;
  const host = view.device;
  const state = linkState(view, now);
  // Remember the last time the link came back, so recovery is visible, not silent.
  const [previous, setPrevious] = useState(state);
  const [recoveredAt, setRecoveredAt] = useState<number | null>(null);
  if (previous !== state) {
    setPrevious(state);
    setRecoveredAt(
      state === "live" && (previous === "stale" || previous === "offline") ? now : null,
    );
  }
  const waiting = state === "waiting";
  const skew = ingest.clock_skew_ms;
  // The agent's local queue as its last upload reported it; null is unknown, never empty.
  const { queue, stale, text: backlog } = queueState(ingest, now);
  const queueRows: [string, string][] = queue
    ? [
        [
          "Unsent backlog",
          stale ? `${backlog} · as of ${seen(queue.received_at_ms, now)}` : backlog,
        ],
        [
          "Queue",
          `${number(queue.stored_samples)} samples · ${metricText(bytes(queue.used_bytes))} of ${metricText(bytes(queue.max_bytes))} cap`,
        ],
        [
          "Lost unsent",
          `${number(queue.evicted_samples)} evicted · ${number(queue.expired_samples)} expired · ${number(queue.discarded_samples)} discarded · since agent start ${seen(queue.since_ms, now)}`,
        ],
        ["Last sync", seen(queue.received_at_ms, now)],
      ]
    : [["Queue", backlog]];
  return (
    <Panel
      title="Agent link"
      subtitle={`Remote push · ${ingest.agent_version ? `agent ${ingest.agent_version}` : "no agent yet"}`}
      icon={<RadioTower />}
      index={1}
      className="max-sm:col-span-full"
      tone={state === "offline" ? "fail" : state === "stale" ? "warn" : undefined}
      action={
        <StatusChip tone={linkTone[state]} dot>
          {linkText[state]}
        </StatusChip>
      }
    >
      <KeyValue
        rows={[
          [
            "Transport",
            ingest.last_received_at_ms == null
              ? "No sample since factory-api started"
              : `Received ${seen(ingest.last_received_at_ms, now)}`,
          ],
          ["Collection", waiting ? "—" : `Observed ${seen(host.observed_at_ms, now)}`],
          [
            "Session",
            ingest.session_id ? `${ingest.session_id.slice(0, 8)} · seq ${ingest.seq ?? "—"}` : "—",
          ],
          [
            "Clock skew",
            skew == null ? "—" : `${skew > 0 ? "+" : skew < 0 ? "−" : ""}${ms(Math.abs(skew))}`,
          ],
          ["Dropped samples", number(ingest.dropped_samples)],
          ...queueRows,
          [
            "Capabilities",
            waiting
              ? "—"
              : `filesystems ${availabilityText(host.collector.filesystems)} · drives ${availabilityText(host.collector.drives)} · SMART ${availabilityText(host.collector.smart)} · fans ${availabilityText(host.cooling.fans_availability)}`,
          ],
        ]}
      />
      {recoveredAt != null && state === "live" && (
        <p className="status-ok">Recovered {seen(recoveredAt, now)}.</p>
      )}
      {ingest.identity_conflict && (
        <ResourceState
          loading={false}
          error="Identity conflict: two agents are using this credential"
          title="Agent identity conflict"
          retry={null}
        />
      )}
      {view.warnings.map((warning) => (
        <p key={warning} className="status-warn">
          {warning}
        </p>
      ))}
      <p className="muted">
        Stale after 45 s without a received or observed sample. A live link does not prove every
        metric is healthy; unsupported and permission-denied readings are shown as such.
      </p>
    </Panel>
  );
}

type Host = DeviceView["device"];

function MemoryPanel({ host, kvm }: { host: Host; kvm: boolean }) {
  return (
    <Panel title="Memory" subtitle={kvm ? "RAM" : "RAM and swap"} icon={<MemoryStick />} index={2}>
      <StatGrid columns={2}>
        <MetricStat label="Total" metric={host.memory.total} size="sm" />
        <MetricStat label="Available" metric={host.memory.available} size="sm" />
        {!kvm && (
          <>
            <MetricStat label="Swap total" metric={host.memory.swap_total} size="sm" />
            <MetricStat label="Swap free" metric={host.memory.swap_free} size="sm" />
          </>
        )}
      </StatGrid>
      <MeterBar
        label="Memory used"
        value={
          host.memory.used.value != null && host.memory.total.value
            ? (100 * host.memory.used.value) / host.memory.total.value
            : null
        }
        tone={percentTone(
          host.memory.used.value != null && host.memory.total.value
            ? (100 * host.memory.used.value) / host.memory.total.value
            : null,
          85,
          95,
        )}
      />
    </Panel>
  );
}

function IoPanel({ host }: { host: Host }) {
  return (
    <Panel title="Network & disk I/O" subtitle="Current rates" icon={<Network />} index={3}>
      <StatGrid columns={2}>
        <MetricStat label="Net rx" metric={host.network.rx} size="sm" />
        <MetricStat label="Net tx" metric={host.network.tx} size="sm" />
        <MetricStat label="Disk read" metric={host.disk_io.read} size="sm" />
        <MetricStat label="Disk write" metric={host.disk_io.write} size="sm" />
      </StatGrid>
      <KeyValue
        rows={[
          ["I/O wait", metricText(host.cpu.iowait)],
          ["Load 5 / 15", `${metricText(host.cpu.load5)} / ${metricText(host.cpu.load15)}`],
        ]}
      />
    </Panel>
  );
}

function FilesystemsPanel({ host }: { host: Host }) {
  return (
    <Panel title="Filesystems" subtitle="Space and inodes" icon={<HardDrive />} index={4}>
      {host.filesystems.length === 0 ? (
        <p className="empty">No filesystems reported.</p>
      ) : (
        <ul className="device-list">
          {host.filesystems.map((fs) => (
            <li key={fs.id}>
              <div className="row">
                <strong>{fs.mountpoint}</strong>
                <span className="muted">
                  {metricText(fs.used)} of {metricText(fs.size)} · inodes{" "}
                  {metricText(fs.inodes_used_percent)}
                </span>
              </div>
              <MeterBar
                label={`${fs.mountpoint} used`}
                value={fs.used_percent.value}
                tone={percentTone(fs.used_percent.value, 80, 90)}
              />
              {fs.fill && fs.fill.bytes_per_hour > 0 && (
                <p
                  className={
                    fs.fill.sustained && fs.fill.hours_to_full != null && fs.fill.hours_to_full < 24
                      ? "status-warn"
                      : "muted"
                  }
                >
                  Growing {metricText({ ...fs.used, value: fs.fill.bytes_per_hour })}/h over{" "}
                  {ms(fs.fill.window_ms)}
                  {fs.fill.hours_to_full == null
                    ? ""
                    : ` · full in about ${ms(fs.fill.hours_to_full * 3_600_000)}`}
                  {fs.fill.sustained ? "" : " · one-off writes, not a trend"}
                </p>
              )}
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

function DrivesPanel({ host }: { host: Host }) {
  return (
    <Panel title="Drives" subtitle="SMART and wear" icon={<Cpu />} index={5}>
      {host.drives.length === 0 ? (
        <p className="empty">No physical drives reported.</p>
      ) : (
        <ul className="device-list">
          {host.drives.map((drive) => (
            <li key={drive.id}>
              <div className="row">
                <strong>{drive.model ?? drive.kernel}</strong>
                <StatusChip
                  tone={
                    drive.media_critical || drive.smart.passed === false
                      ? "fail"
                      : drive.smart.passed
                        ? "ok"
                        : "neutral"
                  }
                >
                  SMART {availabilityText(drive.smart.availability)}
                  {drive.smart.passed == null ? "" : drive.smart.passed ? " · passed" : " · failed"}
                </StatusChip>
              </div>
              <p className="muted">
                {drive.id} · {metricText(drive.size)} · spare {metricText(drive.available_spare)} ·
                media errors {metricText(drive.media_errors)} · {metricText(drive.temperature)}
                {drive.smart.availability === "unsupported"
                  ? ". Unsupported SMART is not evidence this drive is healthy."
                  : ""}
              </p>
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

function CoolingPanel({ host }: { host: Host }) {
  return (
    <Panel title="Cooling" subtitle="Sensors and fans" icon={<Thermometer />} index={6}>
      {host.cooling.temperatures.length === 0 && host.cooling.fans.length === 0 ? (
        <p className="empty">
          Sensors {availabilityText(host.cooling.temperatures_availability)} · fans{" "}
          {availabilityText(host.cooling.fans_availability)}
        </p>
      ) : (
        <KeyValue
          rows={[...host.cooling.temperatures, ...host.cooling.fans].map(
            (item) => [item.name, metricText(item.metric)] as const,
          )}
        />
      )}
      {host.gpus.length > 0 && (
        <KeyValue
          rows={host.gpus.map(
            (gpu) =>
              [
                `GPU ${gpu.index}`,
                `${metricText(gpu.utilization)} · ${metricText(gpu.memory_used)} of ${metricText(gpu.memory_total)} · ${metricText(gpu.temperature)} · ${metricText(gpu.power)}`,
              ] as const,
          )}
        />
      )}
    </Panel>
  );
}

function MaintenancePanel({
  view,
  remote,
  now,
}: {
  view: DeviceView;
  remote: boolean;
  now: number;
}) {
  const host = view.device;
  const maintenance = host.maintenance!;
  const posture = view.maintenance;
  const node =
    posture?.availability === "available" || posture?.availability === "stale" ? posture : null;
  return (
    <Panel
      title="Maintenance"
      subtitle={remote ? "Backup, reboot, clock" : "Node posture · backup, reboot, clock, power"}
      icon={<Wrench />}
      index={7}
      className="max-sm:col-span-full"
    >
      {!remote && (
        <>
          <p className="muted">
            Maintenance snapshot:{" "}
            {posture?.availability === "not_published"
              ? "not yet published"
              : `${availabilityText(posture?.availability ?? "unsupported")}${
                  node ? ` · observed ${seen(node.observed_at_ms, now)}` : " · no readable snapshot"
                }`}
            {posture && "error" in posture ? ` · ${posture.error}` : ""}
          </p>
          <KeyValue
            className={node?.availability === "stale" ? "muted" : undefined}
            rows={[
              [
                "Pending updates",
                node?.updates.availability === "available"
                  ? `${node.updates.security} security · ${node.updates.other} other`
                  : (node?.updates.availability ?? "unavailable"),
              ],
              [
                "Held packages",
                node?.held.availability === "available"
                  ? node.held.packages.join(", ") || "None"
                  : (node?.held.availability ?? "unavailable"),
              ],
              ...(
                [
                  ["unattended_upgrades", "unattended-upgrades"],
                  ["fstrim_timer", "fstrim.timer"],
                  ["smartd", "smartd"],
                ] as const
              ).map(([key, label]) => {
                const state = node?.services[key] ?? "unknown";
                return [
                  label,
                  <StatusChip
                    key={key}
                    tone={state === "enabled" ? "ok" : "warn"}
                    aria-label={state === "enabled" ? undefined : `Warning: ${label} ${state}`}
                  >
                    {state}
                  </StatusChip>,
                ] as const;
              }),
              [
                "Unattended auto-reboot",
                node?.unattended_auto_reboot.availability === "available" ? (
                  <StatusChip
                    key="unattended-auto-reboot"
                    tone={node.unattended_auto_reboot.value ? "warn" : "neutral"}
                    aria-label={
                      node.unattended_auto_reboot.value
                        ? "Warning: unattended auto-reboot enabled"
                        : undefined
                    }
                  >
                    {node.unattended_auto_reboot.value ? "On" : "Off"}
                  </StatusChip>
                ) : (
                  (node?.unattended_auto_reboot.availability ?? "unavailable")
                ),
              ],
              [
                "Tailscale auto-update",
                node?.tailscale_auto_update.availability === "available"
                  ? `Check ${node.tailscale_auto_update.check ? "on" : "off"} · apply ${node.tailscale_auto_update.apply ? "on" : "off"}`
                  : (node?.tailscale_auto_update.availability ?? "unavailable"),
              ],
              [
                "Journal size",
                node?.journal_bytes.availability === "available"
                  ? number(node.journal_bytes.value / 1024 ** 2, "MiB")
                  : (node?.journal_bytes.availability ?? "unavailable"),
              ],
              ...host.drives.map(
                (drive) =>
                  [
                    `${drive.kernel} unsafe shutdowns`,
                    drive.unsafe_shutdowns == null ? "—" : number(drive.unsafe_shutdowns),
                  ] as const,
              ),
            ]}
          />
        </>
      )}
      <p>
        Backup {seen(maintenance.backup.last_success_ms, now)}. Reboot{" "}
        {maintenance.reboot.availability === "available"
          ? maintenance.reboot.reboot_required
            ? "required"
            : "not required"
          : availabilityText(maintenance.reboot.availability)}
        . Clock{" "}
        {maintenance.clock.synchronized == null
          ? "—"
          : maintenance.clock.synchronized
            ? "synchronized"
            : "not synchronized"}
        .{" "}
        {remote ? (
          "UPS is reported only for factory-gpu."
        ) : (
          <>
            <a href={maintenance.ups.href}>UPS</a>
            {maintenance.ups.status ? ` ${maintenance.ups.status}` : ""}
            {maintenance.ups.charge_percent == null
              ? ""
              : ` · ${number(maintenance.ups.charge_percent)}%`}
          </>
        )}
      </p>
      {maintenance.backup.error && <p className="status-warn">{maintenance.backup.error}</p>}
      {maintenance.reboot.detail && <p className="muted">{maintenance.reboot.detail}</p>}
      {maintenance.services.length > 0 && (
        <KeyValue
          rows={maintenance.services.map(
            (service) =>
              [
                service.name,
                <StatusChip key={service.name} tone={service.ok ? "ok" : "fail"} dot>
                  {service.ok ? "ok" : "failing"}
                </StatusChip>,
              ] as const,
          )}
        />
      )}
    </Panel>
  );
}

/** factory-api's own assessment of the host: its health word, raw readings and findings. */
function HostHealthPanel({ host, kvm, current }: { host: Host; kvm: boolean; current: boolean }) {
  const status = host.health.status;
  const temperature = host.cpu.temperature.value;
  return (
    <Panel
      title={host.identity.hostname ?? host.device_id}
      subtitle={`Host summary · ${current ? "Live" : "Stored"} · ${
        kvm ? "PiKVM · satellite" : `up ${metricText(host.identity.uptime)}`
      }`}
      icon={<HardDrive />}
      index={0}
      className="device-summary"
      tone={status === "critical" ? "fail" : status === "warning" ? "warn" : undefined}
      action={
        <StatusChip
          tone={healthTone(status ?? host.health.status)}
          dot
          pulse={current && status === "critical"}
        >
          {status}
        </StatusChip>
      }
      aria-label="Host summary"
    >
      <StatGrid columns={kvm ? 3 : 4}>
        <MetricStat label="CPU" metric={host.cpu.utilization} size="lg" />
        <MetricStat label="Memory used" metric={host.memory.used} size="lg" />
        <MetricStat
          label="Temperature"
          metric={host.cpu.temperature}
          size="lg"
          tone={
            temperature == null
              ? undefined
              : temperature >= 95
                ? "fail"
                : temperature >= 85
                  ? "warn"
                  : undefined
          }
        />
        {!kvm && <MetricStat label="Load" metric={host.cpu.load1} size="lg" />}
      </StatGrid>
      <MeterBar
        label="CPU utilization"
        value={host.cpu.utilization.value}
        tone={percentTone(host.cpu.utilization.value)}
      />
      {host.health.reasons.length > 0 && (
        <ul className="device-reasons">
          {host.health.reasons.map((reason) => (
            <li
              key={`${reason.metric}-${reason.threshold}-${reason.detail}`}
              className={reason.status === "critical" ? "status-fail" : "status-warn"}
            >
              {reason.metric} {reason.threshold} {reason.value == null ? "—" : number(reason.value)}{" "}
              {reason.detail}
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

/** Every service check the fleet runs on this node: state, latency, version and build. */
function ServicesPanel({ services, now }: { services: Service[]; now: number }) {
  return (
    <Panel title="Services" subtitle="Checked by factory-api" icon={<ServerCog />} index={0}>
      {services.length === 0 ? (
        <p className="empty">No service checks for this machine.</p>
      ) : (
        <KeyValue
          rows={services.map(
            (service) =>
              [
                service.name,
                <span key={service.name} className="service-detail">
                  <StatusChip tone={service.ok ? "ok" : "fail"} dot>
                    {service.ok ? "OK" : "Failing"}
                  </StatusChip>
                  <span className="muted">
                    {[
                      service.latency_ms == null ? null : ms(service.latency_ms),
                      service.version ? `v${service.version}` : null,
                      service.git_sha
                        ? `${service.git_sha.slice(0, 7)}${service.git_dirty ? " dirty" : ""}`
                        : null,
                      `checked ${seen(service.checked_at_ms, now)}`,
                      service.ok ? null : service.detail,
                    ]
                      .filter(Boolean)
                      .join(" · ")}
                  </span>
                </span>,
              ] as const,
          )}
        />
      )}
    </Panel>
  );
}

/** One summary line: icon, name, what it says, and a status chip at the end. */
function SummaryRow({
  icon,
  name,
  detail,
  chip,
}: {
  icon: ReactNode;
  name: string;
  detail: ReactNode;
  chip: ReactNode;
}) {
  return (
    <div className="summary-row">
      <span className="panel-icon" aria-hidden="true">
        {icon}
      </span>
      <div className="summary-row-text">
        <strong>{name}</strong>
        <span>{detail}</span>
      </div>
      {chip}
    </div>
  );
}

const pct = (n: number | null) => (n == null ? "—" : `${Math.round(n)}%`);
const celsius = (n: number | null) => (n == null ? "—" : `${Math.round(n)} °C`);
const AGENT_STATUS: Record<LinkState, Assessment["status"]> = {
  waiting: "unknown",
  live: "healthy",
  stale: "stale",
  offline: "stale",
};

/** A status for a reading against its limits; Unknown when it is missing. */
const judged = (
  value: number | null | undefined,
  limits: readonly [number, number],
  label: string,
) => {
  const status = band(value, limits);
  return {
    status,
    reason: status === "healthy" || status === "unknown" ? null : `${label} ${Math.round(value!)}%`,
  } satisfies Assessment;
};

export default function DevicesPage({
  deviceId,
  view: received,
  node: fleetNode,
  history,
  historyLoading = false,
  historyError = null,
  range,
  setRange,
  error,
  loading,
  connected,
  live,
  now,
  gpu,
}: {
  deviceId: string;
  view: DeviceView | null;
  /** The fleet's view of this machine: reachability and service checks. */
  node?: FleetNode | undefined;
  history: DeviceHistory | null;
  historyLoading?: boolean | undefined;
  historyError?: string | null | undefined;
  range: DeviceRange;
  setRange: (range: DeviceRange) => void;
  error: string | null;
  loading: boolean;
  connected: boolean;
  live: boolean;
  now: number;
  /** factory-gpu only: /v1/gpu with its extended details and range, and the streamed sample. */
  gpu?:
    | {
        resource: Resource<Gpu>;
        range: GpuRange;
        setRange: (range: GpuRange) => void;
        live?: GpuSample | null | undefined;
      }
    | undefined;
}) {
  // factory-gpu views come freshened by the server; a remote frame is freshened here
  // every second, because it may be a cached push while refetches fail.
  const view = received?.ingest != null ? freshenRemote(received, now) : received;
  const host = view?.device;
  const remote = view?.ingest != null;
  // factory-kvm: kvmd over SSH, not an agent or the local collector.
  const kvm = view?.kvm ?? null;
  const link = view && remote ? linkState(view, now) : null;
  // A remote frame is labeled Live only while its agent link is live, factory-kvm only
  // while kvmd answers.
  const current =
    live && (link == null || link === "live") && (kvm == null || kvm.availability === "available");
  const assessment = machineStatus({
    node: fleetNode,
    view: received,
    error: error ?? undefined,
    now,
  });
  const services = fleetNode?.services ?? [];
  const gpuSample = gpu ? (gpu.live === undefined ? gpu.resource.data?.current : gpu.live) : null;
  const gpuAssessment = gpu ? gpuStatus(gpu.resource, gpu.live, null, now) : null;
  const insight =
    received && host
      ? [
          statusText(assessment, now),
          ...machineInsight({ view: received, services, gpuTemp: gpuSample?.temperature_c, now }),
        ].join(" · ")
      : undefined;

  // Trend data, memoized so the page's one-second clock never restarts a chart's tween.
  const memoryTotal = host?.memory.total.value ?? null;
  const cpuMemory = useMemo<SeriesPoint[] | null>(() => {
    if (kvm)
      return (
        history?.kvm?.map((p) => ({
          ts_ms: p.ts_ms,
          cpu: p.cpu_percent ?? null,
          memory: p.memory_percent ?? null,
        })) ?? null
      );
    return history ? chartPoints(history.points, memoryTotal) : null;
  }, [history, memoryTotal, kvm]);
  const vramTotal = gpu?.resource.data?.current?.memory_total_mib ?? null;
  const gpuTrend = useMemo<SeriesPoint[] | null>(
    () =>
      gpu?.resource.data?.history.map((p) => ({
        ts_ms: p.ts_ms,
        utilization: p.utilization_percent,
        temperature: p.temperature_c,
        vram: vramTotal ? (100 * p.memory_used_mib) / vramTotal : null,
      })) ?? null,
    [gpu?.resource.data, vramTotal],
  );
  // Deploys onto this machine and its alerts mark its charts; the GPU card adds GPU alerts.
  const markers = useMarkers(
    deviceId === "factory-gpu" || deviceId === "factory-console" ? deviceId : null,
    deviceId,
  );
  const gpuMarkers = useMarkers(gpu ? "factory-gpu" : null, gpu ? "gpu" : null);
  const diskTrend = useMemo(() => filesystemTrend(history?.filesystems), [history]);
  const kvmTemp = useMemo<SeriesPoint[] | null>(
    () => history?.kvm?.map((p) => ({ ts_ms: p.ts_ms, temp: p.cpu_temp_c ?? null })) ?? null,
    [history],
  );
  const macTrend = useMemo<SeriesPoint[] | null>(
    () =>
      history?.macos?.map((p) => ({
        ts_ms: p.ts_ms,
        free: p.data_free_percent ?? null,
        memoryFree: p.memory_free_percent ?? null,
      })) ?? null,
    [history],
  );
  const platformTrend = useMemo<SeriesPoint[] | null>(
    () =>
      history?.platform?.map((p) => ({
        ts_ms: p.ts_ms,
        cpu: p.cpu_package_c ?? null,
        gpu: p.gpu_temp_c ?? null,
        battery: p.battery_health_percent ?? null,
      })) ?? null,
    [history],
  );

  const historyWindow = rangeWindow(range);
  const stale = rank(assessment.status) === rank("stale");
  const quiet = (status: Assessment): Assessment => (stale ? assessment : status);

  const tiles: ReactNode[] = [];
  const trends: ReactNode[] = [];
  const rows: ReactNode[] = [];
  const drills: ReactNode[] = [];
  if (view && host) {
    drills.push(
      <Drilldown
        key="host"
        id="host"
        title="host health"
        description="factory-api's assessment, raw readings and every finding"
      >
        <div className="device-grid">
          <HostHealthPanel host={host} kvm={kvm != null} current={current} />
        </div>
      </Drilldown>,
    );
    const memory = kvm?.health?.memory_percent ?? memoryPercent(view);
    const cpu = kvm?.health?.cpu_percent ?? host.cpu.utilization.value;
    tiles.push(
      <MetricTile
        key="cpu"
        label="CPU"
        value={cpu ?? null}
        format={pct}
        meter={{ value: cpu }}
        assessment={stale ? assessment : undefined}
        note={
          stale
            ? undefined
            : kvm
              ? undefined
              : host.cpu.load1.value == null
                ? undefined
                : `load ${number(host.cpu.load1.value)}`
        }
        now={now}
      />,
      <MetricTile
        key="memory"
        label="Memory"
        value={memory ?? null}
        format={pct}
        meter={{ value: memory, limits: LIMITS.memory }}
        assessment={quiet(
          worst([
            judged(memory, LIMITS.memory, "memory"),
            host.macos?.memory_pressure.availability === "available" &&
            host.macos.memory_pressure.level &&
            host.macos.memory_pressure.level !== "normal"
              ? { status: "degraded", reason: `pressure ${host.macos.memory_pressure.level}` }
              : { status: "healthy" },
          ]),
        )}
        now={now}
      />,
    );
    const cpuHistoryCard = (
      <TrendCard
        key="cpu-trend"
        id="cpu"
        title="CPU and memory"
        subtitle={
          kvm ? `kvmd readings · ${historyWindow}` : `Average per bucket · ${historyWindow}`
        }
        range={range}
        ranges={withMonth(
          ranges,
          kvm ? history?.kvm_since_ms : history?.hourly_since_ms,
          now,
          range,
        )}
        setRange={setRange}
        rangeLabel="History range"
        loading={historyLoading}
        error={historyError}
        data={cpuMemory}
        chart={{
          series: [
            { key: "cpu", label: "CPU %", look: "accent" },
            { key: "memory", label: "Memory %", look: "muted", area: true },
          ],
          summary: `CPU ${historyWindow}`,
          markers,
          now,
        }}
      />
    );
    if (kvm) {
      const temp = kvm.health?.cpu_temp_c ?? host.cpu.temperature.value;
      const throttling = kvm.health?.throttling;
      const flags = [
        throttling?.undervoltage?.now && "undervoltage",
        throttling?.throttled?.now && "throttled",
        throttling?.freq_capped?.now && "frequency capped",
      ].filter((flag): flag is string => Boolean(flag));
      tiles.push(
        <MetricTile
          key="temp"
          label="Temperature"
          value={temp ?? null}
          format={celsius}
          assessment={quiet({
            status: temp == null ? "unknown" : temp >= LIMITS.cpuTemp[0] ? "degraded" : "healthy",
            reason: temp != null && temp >= LIMITS.cpuTemp[0] ? `${Math.round(temp)} °C` : null,
          })}
          now={now}
        />,
        <MetricTile
          key="throttling"
          label="Throttling"
          value={throttling ? (flags.length ? "Now" : "None") : "—"}
          assessment={quiet(
            !throttling
              ? { status: "unknown" }
              : flags.length
                ? { status: "degraded", reason: flags.join(", ") }
                : { status: "healthy" },
          )}
          note={!throttling || flags.length ? undefined : "no flags now"}
          now={now}
        />,
      );
      trends.push(
        <TrendCard
          key="temp-trend"
          id="temperature"
          title="Temperature"
          subtitle={`CPU temperature · ${historyWindow}`}
          range={range}
          ranges={withMonth(ranges, history?.kvm_since_ms, now, range)}
          setRange={setRange}
          rangeLabel="Temperature range"
          loading={historyLoading}
          error={historyError}
          data={kvmTemp}
          chart={{
            series: [{ key: "temp", label: "CPU °C", look: "accent" }],
            guides: [{ y: 80, label: "80 °C", tone: "warn" }],
            summary: `PiKVM temperature ${historyWindow}`,
            markers,
            now,
          }}
        />,
        cpuHistoryCard,
      );
      drills.push(
        <Drilldown
          key="kvmd"
          id="kvmd"
          title="kvmd"
          description="Transport, platform, raw flags and PiKVM history"
        >
          <div className="device-grid">
            <KvmPanels
              kvm={kvm}
              history={history}
              historyLoading={historyLoading}
              historyError={historyError}
              range={range}
              setRange={setRange}
              now={now}
            />
          </div>
        </Drilldown>,
        <Drilldown key="memory" id="memory" title="memory" description="Total and available RAM">
          <div className="device-grid">
            <MemoryPanel host={host} kvm />
          </div>
        </Drilldown>,
      );
    } else {
      const disk = host.macos ? null : fullestFilesystem(view);
      if (host.macos) {
        const volume = host.macos.data_volume;
        const free = volume.availability === "available" ? (volume.free_percent ?? null) : null;
        tiles.push(
          <MetricTile
            key="disk"
            label="Disk free"
            value={free}
            format={pct}
            meter={{ value: free }}
            assessment={quiet(
              free == null
                ? { status: "unknown", reason: volume.availability.replaceAll("_", " ") }
                : free < 3
                  ? { status: "down", reason: `${Math.round(free)}% free` }
                  : free < 15
                    ? { status: "degraded", reason: `${Math.round(free)}% free` }
                    : { status: "healthy" },
            )}
            note={free == null || free < 15 ? undefined : "data volume"}
            now={now}
          />,
        );
      } else {
        const used = disk?.used_percent.value ?? null;
        tiles.push(
          <MetricTile
            key="disk"
            label="Disk"
            value={used}
            format={pct}
            meter={{ value: used, limits: LIMITS.disk }}
            assessment={quiet(judged(used, LIMITS.disk, "disk"))}
            note={
              used == null || used >= LIMITS.disk[0]
                ? undefined
                : `${disk?.mountpoint} is the fullest`
            }
            now={now}
          />,
        );
      }
      if (!remote) {
        const temp = gpuSample?.temperature_c ?? null;
        const vram = gpuSample?.memory_total_mib
          ? (100 * gpuSample.memory_used_mib) / gpuSample.memory_total_mib
          : null;
        const failing = services.filter((service) => !service.ok);
        const servicesAssessment: Assessment = !fleetNode
          ? { status: "unknown" }
          : failing.length === 0
            ? { status: "healthy" }
            : {
                status: failing.some((s) => s.name === "factory-api" || s.name === "meter-http")
                  ? "down"
                  : "degraded",
                reason: `${failing.map((s) => s.name).join(", ")} failing`,
              };
        if (gpu)
          tiles.push(
            <MetricTile
              key="gpu-temp"
              label="GPU temp"
              value={temp}
              format={celsius}
              assessment={
                gpuAssessment?.status === "stale" || gpuAssessment?.status === "unknown"
                  ? gpuAssessment
                  : {
                      status:
                        temp == null
                          ? "unknown"
                          : temp >= LIMITS.gpuTemp[0]
                            ? "degraded"
                            : "healthy",
                      reason:
                        temp != null && temp >= LIMITS.gpuTemp[0] ? `${Math.round(temp)} °C` : null,
                    }
              }
              now={now}
            />,
            <MetricTile
              key="vram"
              label="GPU VRAM"
              value={vram}
              format={pct}
              meter={{ value: vram, limits: LIMITS.vram }}
              assessment={
                gpuAssessment?.status === "stale" || gpuAssessment?.status === "unknown"
                  ? gpuAssessment
                  : judged(vram, LIMITS.vram, "VRAM")
              }
              note={
                vram == null || vram >= LIMITS.vram[0] || !gpuSample
                  ? undefined
                  : `${number(gpuSample.memory_used_mib / 1024)} of ${number(gpuSample.memory_total_mib / 1024)} GiB`
              }
              now={now}
            />,
          );
        tiles.push(
          <MetricTile
            key="services"
            label="Services"
            value={services.length ? `${services.length - failing.length}/${services.length}` : "—"}
            assessment={servicesAssessment}
            note={fleetNode && failing.length === 0 ? "All OK" : undefined}
            now={now}
          />,
        );
        trends.push(cpuHistoryCard);
        if (gpu)
          trends.push(
            <TrendCard
              key="gpu-trend"
              id="gpu"
              title={
                <>
                  GPU
                  {gpuAssessment && <StatusBadge assessment={gpuAssessment} now={now} brief />}
                </>
              }
              ariaLabel="GPU trend"
              subtitle={`Utilization, temperature and VRAM · ${rangeWindow(gpu.range)}`}
              range={gpu.range}
              ranges={withMonth(
                gpuRanges,
                gpu.resource.data?.details?.samples_since_ms,
                now,
                gpu.range,
              )}
              setRange={gpu.setRange}
              rangeLabel="GPU trend range"
              loading={gpu.resource.loading}
              error={gpu.resource.error}
              data={gpuTrend}
              chart={{
                series: [
                  { key: "utilization", label: "Utilization %", look: "accent", area: true },
                  { key: "temperature", label: "Temperature °C", look: "dashed" },
                  { key: "vram", label: "VRAM %", look: "muted" },
                ],
                guides: [
                  { y: 80, label: "80 °C", tone: "warn" },
                  { y: 85, label: "85 °C", tone: "fail" },
                ],
                summary: `GPU utilization ${gpu.range}`,
                markers: gpuMarkers,
                now,
              }}
            />,
          );
        rows.push(
          <SummaryRow
            key="services"
            icon={<ServerCog size={16} />}
            name="Services"
            detail={
              services.length ? services.map((s) => s.name).join(", ") : "No service checks yet"
            }
            chip={
              <StatusBadge assessment={servicesAssessment} now={now} subject="Services" brief />
            }
          />,
        );
      } else if (host.macos) {
        const mac = host.macos;
        const thermal = mac.thermal;
        const runner = mac.runner;
        tiles.push(
          <MetricTile
            key="thermal"
            label="Thermal"
            value={
              thermal.availability === "available" && thermal.level
                ? thermal.level[0]!.toUpperCase() + thermal.level.slice(1)
                : "—"
            }
            assessment={quiet(
              thermal.availability !== "available" || !thermal.level
                ? { status: "unknown" }
                : /nominal/i.test(thermal.level)
                  ? { status: "healthy" }
                  : { status: "degraded", reason: `thermal ${thermal.level.toLowerCase()}` },
            )}
            now={now}
          />,
          <MetricTile
            key="runner"
            label="Runner"
            value={
              runner.availability !== "available" || runner.online == null
                ? "—"
                : runner.online
                  ? runner.busy
                    ? "Busy"
                    : "Idle"
                  : "Offline"
            }
            assessment={quiet(
              runner.availability !== "available" || runner.online == null
                ? { status: "unknown", reason: runner.availability.replaceAll("_", " ") }
                : runner.online
                  ? { status: "healthy" }
                  : { status: "degraded", reason: "runner offline" },
            )}
            now={now}
          />,
        );
        trends.push(
          cpuHistoryCard,
          <TrendCard
            key="mac-trend"
            id="disk"
            title="Disk and memory free"
            subtitle={`Data volume and memory free · ${historyWindow}`}
            range={range}
            ranges={withMonth(ranges, history?.macos_since_ms, now, range)}
            setRange={setRange}
            rangeLabel="Disk free range"
            loading={historyLoading}
            error={historyError}
            data={macTrend}
            chart={{
              series: [
                { key: "free", label: "Disk free %", look: "accent" },
                { key: "memoryFree", label: "Memory free %", look: "muted" },
              ],
              guides: [{ y: 15, label: "15% free", tone: "warn" }],
              summary: `Mac disk free ${historyWindow}`,
              markers,
              now,
            }}
          />,
        );
      } else if (host.platform) {
        const platform = host.platform;
        const temp = platform.cpu_package.value ?? host.cpu.temperature.value;
        const battery = platform.battery;
        const kiosk = platform.kiosk;
        tiles.push(
          <MetricTile
            key="temp"
            label="CPU package"
            value={temp ?? null}
            format={celsius}
            assessment={quiet({
              status: band(temp, LIMITS.cpuTemp),
              reason: temp != null && temp >= LIMITS.cpuTemp[0] ? `${Math.round(temp)} °C` : null,
            })}
            now={now}
          />,
          <MetricTile
            key="battery"
            label="Battery health"
            value={battery.availability === "available" ? (battery.health_percent ?? null) : null}
            format={pct}
            note={
              battery.availability !== "available"
                ? battery.availability.replaceAll("_", " ")
                : battery.cycle_count == null
                  ? undefined
                  : `${number(battery.cycle_count)} cycles`
            }
            now={now}
          />,
          <MetricTile
            key="kiosk"
            label="Kiosk"
            value={
              kiosk.availability !== "available" || kiosk.browser_running == null
                ? "—"
                : kiosk.browser_running
                  ? "Running"
                  : "Stopped"
            }
            assessment={quiet(
              kiosk.availability !== "available" || kiosk.browser_running == null
                ? { status: "unknown", reason: kiosk.availability.replaceAll("_", " ") }
                : !kiosk.browser_running
                  ? { status: "degraded", reason: "browser not running" }
                  : kiosk.screen_on === false
                    ? { status: "degraded", reason: "screen off" }
                    : { status: "healthy" },
            )}
            note={kiosk.browser_running && kiosk.screen_on ? "screen on" : undefined}
            now={now}
          />,
        );
        trends.push(
          cpuHistoryCard,
          <TrendCard
            key="platform-trend"
            id="temperature"
            title="Temperature and battery"
            subtitle={`CPU package, GPU and battery health · ${historyWindow}`}
            range={range}
            ranges={withMonth(ranges, history?.platform_since_ms, now, range)}
            setRange={setRange}
            rangeLabel="Temperature range"
            loading={historyLoading}
            error={historyError}
            data={platformTrend}
            chart={{
              series: [
                { key: "cpu", label: "CPU package °C", look: "accent" },
                { key: "gpu", label: "GPU °C", look: "muted" },
                { key: "battery", label: "Battery health %", look: "dashed" },
              ],
              guides: [{ y: 80, label: "80 °C", tone: "warn" }],
              summary: `Console CPU package temperature ${historyWindow}`,
              markers,
              now,
            }}
          />,
        );
      } else {
        trends.push(cpuHistoryCard);
      }
      if (diskTrend.mounts.length || history?.filesystems)
        trends.push(
          <TrendCard
            key="disk-trend"
            id="disk-used"
            title="Disk used"
            subtitle={`Fullest filesystems · ${historyWindow}`}
            range={range}
            ranges={withMonth(ranges, history?.filesystems_since_ms, now, range)}
            setRange={setRange}
            rangeLabel="Disk used range"
            loading={historyLoading}
            error={historyError}
            data={diskTrend.points}
            chart={{
              series: diskTrend.mounts.map(({ key, mountpoint }, index) => ({
                key,
                label: `${mountpoint} %`,
                look: (["accent", "muted", "dashed"] as const)[index]!,
              })),
              guides: [
                { y: LIMITS.disk[0], label: `${LIMITS.disk[0]}%`, tone: "warn" },
                { y: LIMITS.disk[1], label: `${LIMITS.disk[1]}%`, tone: "fail" },
              ],
              summary: `Disk used ${historyWindow}`,
              markers,
              now,
            }}
          />,
        );
      if (remote && link) {
        const { text: backlog } = queueState(view.ingest!, now);
        tiles.push(
          <MetricTile
            key="agent"
            label="Agent link"
            value={linkText[link]}
            assessment={
              link === "live"
                ? { status: "healthy" }
                : link === "waiting"
                  ? { status: "unknown", reason: "waiting for first sample" }
                  : { status: "stale", seenMs: view.ingest!.last_received_at_ms ?? null }
            }
            note={link === "live" ? backlog.toLowerCase() : undefined}
            now={now}
          />,
        );
        rows.push(
          <SummaryRow
            key="agent"
            icon={<RadioTower size={16} />}
            name="Agent link"
            detail={`${
              view.ingest!.last_received_at_ms == null
                ? "No sample since factory-api started"
                : `Last sync ${seen(view.ingest!.last_received_at_ms, now)}`
            } · ${backlog} · ${number(view.ingest!.dropped_samples)} dropped`}
            chip={
              <StatusBadge
                assessment={{
                  status: AGENT_STATUS[link],
                  seenMs: view.ingest!.last_received_at_ms ?? null,
                }}
                now={now}
                subject="Agent link"
                brief
              />
            }
          />,
        );
      }
      if (!remote)
        drills.push(
          <Drilldown
            key="services"
            id="services"
            title="services"
            description="Latency, versions and builds"
          >
            <ServicesPanel services={services} now={now} />
          </Drilldown>,
        );
      if (gpu && !remote)
        drills.push(
          <Drilldown
            key="gpu-details"
            id="gpu-details"
            title="GPU"
            description="Clocks, P-state, PCIe, fan, power, processes and sampler"
          >
            <div className="device-grid">
              <GpuDetailsPanels
                resource={gpu.resource}
                range={gpu.range}
                setRange={gpu.setRange}
                now={now}
              />
            </div>
          </Drilldown>,
        );
      if (remote && host.macos)
        drills.push(
          <Drilldown
            key="macos"
            id="macos"
            title="macOS health"
            description="launchd, crashes, updates, CI host, DerivedData, simulators and history"
          >
            <div className="device-grid">
              <MacPanels
                mac={host.macos}
                live={current}
                history={history}
                historyLoading={historyLoading}
                historyError={historyError}
                range={range}
                setRange={setRange}
                now={now}
              />
            </div>
          </Drilldown>,
        );
      if (remote && host.platform)
        drills.push(
          <Drilldown
            key="platform"
            id="platform"
            title="laptop and kiosk"
            description="Charge limit, fans, throttling, T2, OOM kills, failed units, panel and history"
          >
            <div className="device-grid">
              <PlatformPanels
                platform={host.platform}
                dashboard={view.dashboard_refresh}
                live={current}
                history={history}
                historyLoading={historyLoading}
                historyError={historyError}
                range={range}
                setRange={setRange}
                now={now}
              />
            </div>
          </Drilldown>,
        );
      if (remote)
        drills.push(
          <Drilldown
            key="agent"
            id="agent"
            title="agent link"
            description="Session, sequence, backlog, queue, dropped samples and clock skew"
          >
            <div className="device-grid">
              <AgentLink view={view} now={now} />
            </div>
          </Drilldown>,
        );
      drills.push(
        <Drilldown
          key="storage"
          id="storage"
          title="filesystems and drives"
          description="Mounts, inodes, fill projection, SMART, spare and media errors"
        >
          <div className="device-grid">
            <FilesystemsPanel host={host} />
            <DrivesPanel host={host} />
          </div>
        </Drilldown>,
        <Drilldown key="cooling" id="cooling" title="cooling" description="Every sensor and fan">
          <div className="device-grid">
            <CoolingPanel host={host} />
          </div>
        </Drilldown>,
      );
      if (!remote)
        drills.push(
          <Drilldown
            key="pressure"
            id="pressure"
            title="pressure and services"
            description="Pressure stall, journal errors, Ollama latency and amp-runner"
          >
            <div className="device-grid">
              <HostMonitoringPanels
                monitoring={view.monitoring}
                history={history}
                historyLoading={historyLoading}
                historyError={historyError}
                range={range}
                setRange={setRange}
                now={now}
              />
            </div>
          </Drilldown>,
        );
      if (host.maintenance)
        drills.push(
          <Drilldown
            key="maintenance"
            id="maintenance"
            title="maintenance"
            description={
              remote ? "Backup, reboot and clock" : "Backup, clock sync, reboot policy and UPS link"
            }
          >
            <div className="device-grid">
              <MaintenancePanel view={view} remote={remote} now={now} />
            </div>
          </Drilldown>,
        );
      drills.push(
        <Drilldown
          key="io"
          id="io"
          title="memory, network and disk I/O"
          description="RAM and swap, current rates, I/O wait and load"
        >
          <div className="device-grid">
            <MemoryPanel host={host} kvm={false} />
            <IoPanel host={host} />
          </div>
        </Drilldown>,
      );
    }
  }
  return (
    <main id="main" className="dashboard devices-page">
      <PageHeader
        eyebrow="Machine"
        title={deviceId}
        status={
          received || error ? (
            <StatusBadge assessment={assessment} now={now} subject={deviceId} brief />
          ) : undefined
        }
        insight={insight}
        aside={
          <>
            {host ? `Updated ${seen(host.observed_at_ms, now)}` : "Waiting for host"}
            {connected ? "" : " · reconnecting"}
            {host ? ` · ${current ? "Live" : "Stored"}` : ""}
          </>
        }
      />
      <ResourceState
        loading={loading && !host && !error}
        error={error}
        empty={!loading && !error && !host ? "No device sample yet." : undefined}
      />
      {host && (
        <>
          <MetricGrid columns={tiles.length}>{tiles}</MetricGrid>
          <div className="trend-pair">{trends}</div>
          {rows.length > 0 && (
            <section className="panel summary-panel" aria-label="Machine summary">
              <div className="panel-body">{rows}</div>
            </section>
          )}
          {drills}
        </>
      )}
    </main>
  );
}
