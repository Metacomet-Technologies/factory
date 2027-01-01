import type {
  Endpoints,
  Fleet,
  Gpu,
  Health,
  Pricing,
  Usage,
  UsageRange,
  GpuRange,
} from "../src/api/types.ts";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The mock serves the committed contract, as a matching factory-api would.
const openapi_sha256 = createHash("sha256")
  .update(readFileSync(join(import.meta.dirname, "../../factory-api/openapi.json")))
  .digest("hex")
  .slice(0, 12);
const meter_openapi_sha256 = createHash("sha256")
  .update(readFileSync(join(import.meta.dirname, "../../meter/openapi.json")))
  .digest("hex")
  .slice(0, 12);

const build = {
  version: "0.2.0",
  git_sha: "a1b2c3d",
  git_dirty: false,
  built_at_ms: 1_790_000_000_000,
  inputs_fingerprint: "012345abcdef",
};

export function fixtures(
  outage = false,
  usageRange: UsageRange = "24h",
  gpuRange: GpuRange = "1h",
  now = Date.now(),
) {
  const health: Health = {
    status: "ok",
    ...build,
    openapi_sha256,
    meter_openapi_expected: meter_openapi_sha256,
    meter_openapi_sha256,
    uptime_ms: 9_840_000,
    retention: { status: "ok", oldest_retained_id: 1, pruned_rows: 0, pruned_rows_since_start: 0 },
    meter_sync: { state: "ok", synced_at_ms: now - 12_000, lag_ms: 12_000, rebuilding: false },
  };
  const fleet: Fleet = {
    generated_at_ms: now,
    nodes: [
      {
        name: "factory-gpu",
        satellite: false,
        tailscale_ip: "100.91.20.10",
        online: !outage,
        last_seen_ms: outage ? null : now - 800,
        os: outage ? null : "Linux",
        services: [
          {
            name: "meter-http",
            kind: "http",
            target: "http://factory-gpu:11434/meter/health",
            ok: !outage,
            latency_ms: outage ? null : 4,
            detail: outage ? "Upstream unavailable" : null,
            checked_at_ms: now,
            ...build,
          },
          {
            name: "Ollama",
            kind: "http",
            target: "http://factory-gpu:11434/api/version",
            ok: !outage,
            latency_ms: outage ? null : 12,
            detail: null,
            checked_at_ms: now,
          },
          {
            name: "factory-api",
            kind: "http",
            target: "http://127.0.0.1:8080/v1/health",
            ok: true,
            latency_ms: 7,
            detail: null,
            checked_at_ms: now,
            ...build,
          },
          {
            name: "backup-timer",
            kind: "systemd",
            target: "factory-backup.timer",
            ok: false,
            latency_ms: null,
            detail: "Unit is inactive",
            checked_at_ms: now,
          },
        ],
      },
      {
        name: "factory-console",
        satellite: true,
        tailscale_ip: "100.91.20.11",
        online: true,
        last_seen_ms: null,
        os: "Linux",
        services: [],
      },
      {
        name: "factory-mac",
        satellite: true,
        tailscale_ip: "100.91.20.12",
        online: false,
        last_seen_ms: now - 15_300_000,
        os: "macOS",
        services: [],
      },
      {
        name: "factory-kvm",
        satellite: true,
        tailscale_ip: "100.91.20.13",
        online: true,
        last_seen_ms: null,
        os: "Linux",
        services: [],
      },
    ],
  };
  const scale = usageRange === "24h" ? 1 : usageRange === "7d" ? 7 : 30;
  const usage: Usage = {
    range: usageRange,
    generated_at_ms: now,
    totals: {
      requests: outage ? 0 : 1284 * scale,
      prompt_tokens: outage ? 0 : 1_240_000 * scale,
      output_tokens: outage ? 0 : 386_200 * scale,
    },
    spend_avoided: [
      {
        family: "Claude Sonnet",
        model_id: outage ? null : "anthropic/claude-sonnet-5.5",
        usd: outage ? 0 : 3.41 * scale,
        estimated_usd: outage ? 0 : 1.12 * scale,
        unpriced_requests: outage ? 0 : 8,
      },
      {
        family: "ChatGPT mid-tier",
        model_id: outage ? null : "openai/gpt-6.1-sol",
        usd: outage ? 0 : 6.82 * scale,
        estimated_usd: 0,
        unpriced_requests: outage ? 0 : 3,
      },
    ],
    models: outage
      ? []
      : [
          {
            model: "factory-assist",
            requests: 812 * scale,
            prompt_tokens: 760_000 * scale,
            output_tokens: 218_000 * scale,
            avg_prompt_tps: 130.2,
            avg_gen_tps: 61.2,
            p50_latency_ms: 6302,
            p95_latency_ms: 6333,
            total_load_ms: 14500 * scale,
          },
          {
            model: "factory-code",
            requests: 372 * scale,
            prompt_tokens: 380_000 * scale,
            output_tokens: 138_200 * scale,
            avg_prompt_tps: null,
            avg_gen_tps: 56.8,
            p50_latency_ms: 1280,
            p95_latency_ms: 4120,
            total_load_ms: 9200 * scale,
          },
          {
            model: "factory-assist-max",
            requests: 96 * scale,
            prompt_tokens: 100_000 * scale,
            output_tokens: 30_000 * scale,
            avg_prompt_tps: 92.4,
            avg_gen_tps: 24.7,
            p50_latency_ms: 3800,
            p95_latency_ms: 8100,
            total_load_ms: 18600 * scale,
          },
          {
            model: null,
            requests: 4 * scale,
            prompt_tokens: 0,
            output_tokens: 0,
            avg_prompt_tps: null,
            avg_gen_tps: null,
            p50_latency_ms: 104,
            p95_latency_ms: 150,
            total_load_ms: 0,
          },
        ],
    warnings: outage
      ? ["Meter unavailable. Usage cannot be retrieved."]
      : ["11 requests have no reference price. They are excluded from priced spend avoided."],
  };
  const current: Gpu["current"] = outage
    ? null
    : {
        memory_used_mib: 9255,
        memory_total_mib: 12288,
        utilization_percent: 64,
        temperature_c: 62,
        power_w: 138,
        ts_ms: now,
      };
  const window = gpuRange === "1h" ? 3_600_000 : gpuRange === "24h" ? 86_400_000 : 604_800_000;
  const gpu: Gpu = {
    current,
    loaded_models: outage ? [] : ["factory-assist:latest"],
    history: outage
      ? []
      : Array.from({ length: 36 }, (_, index) => ({
          ts_ms: now - ((35 - index) * window) / 35,
          memory_used_mib: 9255 + Math.round(Math.sin(index / 4) * 300),
          utilization_percent: 40 + Math.round(Math.sin(index / 3) * 20 + index / 3),
          temperature_c: 58 + (index % 6),
          power_w: 110 + (index % 40),
        })),
    details: outage ? null : gpuDetails(now, window),
  };
  const pricing: Pricing = {
    families: [
      {
        family: "Claude Sonnet",
        selected: outage
          ? null
          : { model_id: "anthropic/claude-sonnet-5.5", effective_from_ms: now - 86_400_000 },
        rates: outage
          ? null
          : {
              input_per_mtok: 3,
              output_per_mtok: 15,
              source: "OpenRouter",
              fetched_at_ms: now - 300_000,
            },
        pending: outage
          ? null
          : { model_id: "anthropic/claude-sonnet-5.6", effective_from_ms: now },
      },
      {
        family: "ChatGPT mid-tier",
        selected: outage
          ? null
          : { model_id: "openai/gpt-6.1-sol", effective_from_ms: now - 86_400_000 },
        rates: outage
          ? null
          : {
              input_per_mtok: 2.5,
              output_per_mtok: 15,
              source: "OpenRouter",
              fetched_at_ms: now - 300_000,
            },
        pending: null,
      },
    ],
    warnings: outage ? ["Pricing provider unavailable. Reference rates are unknown."] : [],
  };
  // Alerts as Slack saw them: none open in the healthy fixtures, a node outage while the
  // outage fixtures run, and two that cleared within the last day.
  const alerts: Endpoints["/v1/alerts"] = {
    active: outage
      ? [
          {
            key: "node:factory-gpu",
            severity: "critical",
            summary: "factory-gpu offline for more than 5 min",
            opened_at_ms: now - 7 * 60_000,
          },
        ]
      : [],
    recent: [
      {
        key: "node:factory-mac",
        severity: "info",
        summary: "factory-mac offline for more than 5 min",
        opened_at_ms: now - 3 * 3_600_000 - 120_000,
        cleared_at_ms: now - 3 * 3_600_000,
      },
      {
        key: "devices:factory-console:telemetry",
        severity: "warning",
        summary: "factory-console: device telemetry stale: no fast sample for 2 min",
        opened_at_ms: now - 6 * 3_600_000 - 230_000,
        cleared_at_ms: now - 6 * 3_600_000,
      },
    ],
  };
  return { health, fleet, usage, gpu, pricing, alerts };
}

/** Busy, then idle in P8, with one hardware thermal slowdown spell mid-range. Healthy: no flags. */
function gpuDetails(now: number, window: number): NonNullable<Gpu["details"]> {
  const points = 120;
  const history = Array.from({ length: points }, (_, index) => {
    const ts_ms = now - ((points - 1 - index) * window) / (points - 1);
    const idle = index >= points - 12;
    const slowdown = index >= 60 && index < 72;
    return {
      ts_ms,
      utilization_percent: idle ? 1 : 55 + Math.round(Math.sin(index / 5) * 30),
      power_w: idle ? 32 : 120 + (index % 9) * 4,
      power_limit_w: 170,
      fan_percent: idle ? 30 : 45 + (index % 7) * 3,
      pstate: idle ? 8 : 2,
      clock_graphics_mhz: idle ? 1410 : slowdown ? 1100 : 1890,
      clock_graphics_max_mhz: 2145,
      clock_sm_mhz: idle ? 1410 : slowdown ? 1100 : 1890,
      clock_sm_max_mhz: 2145,
      clock_memory_mhz: 7501,
      clock_memory_max_mhz: 7501,
      pcie_gen: idle ? 1 : 4,
      pcie_gen_max: 4,
      pcie_width: 16,
      pcie_width_max: 16,
      encoder_percent: 0,
      decoder_percent: index % 30 < 3 ? 12 : 0,
      clock_event_reasons: idle
        ? ["gpu_idle"]
        : slowdown
          ? ["sw_power_cap", "hw_thermal_slowdown"]
          : index % 11 === 0
            ? ["sw_power_cap"]
            : [],
    };
  });
  return {
    current: history[points - 1] ?? null,
    processes: [{ pid: 4242, process_name: "/usr/local/bin/ollama", used_memory_mib: 9120 }],
    status: {
      nvidia_smi: "ok",
      checked_at_ms: now,
      last_success_ms: now,
      failing_since_ms: null,
      consecutive_failures: 0,
      error: null,
      pci_present: true,
      pci_devices: ["0000:2b:00.0"],
    },
    flags: [],
    history,
    history_since_ms: history[0]?.ts_ms ?? null,
    samples_since_ms: now - 40 * 86_400_000,
  };
}

/** `/v1/deploys`: factory-api and kiosk at one commit 5 h ago, the devices agent 2 days ago. */
export function deploysFixture(now = Date.now()): Endpoints["/v1/deploys"] {
  const sha = "0b5b55b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7";
  return {
    range: "30d",
    since_ms: now - 30 * 86_400_000,
    history_since_ms: now - 2 * 86_400_000,
    events: [
      { component: "devices-agent", sha, deployed_at_ms: now - 2 * 86_400_000 },
      { component: "factory-api", sha, deployed_at_ms: now - 5 * 3_600_000 },
      { component: "kiosk", sha, deployed_at_ms: now - 5 * 3_600_000 + 40_000 },
    ],
  };
}
