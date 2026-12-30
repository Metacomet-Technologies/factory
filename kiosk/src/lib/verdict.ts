import type { Resource } from "../api/client";
import type { StreamStatus } from "../api/stream";
import type { DeviceList, Fleet, Gpu, GpuFlag, Pricing, Usage, UpsCurrent } from "../api/types";
import type { VerdictIssue } from "../components/ui/verdict";
import type { NetworkBadge } from "./network";
import type { UpsLabel } from "../components/ups";

export type VerdictInput = {
  fleet: Resource<Fleet>;
  gpu: Resource<Gpu>;
  usage: Resource<Usage>;
  pricing: Resource<Pricing>;
  devices: Resource<DeviceList>;
  network: Resource<unknown>;
  networkBadge: NetworkBadge;
  ups: UpsLabel;
  upsCurrent: UpsCurrent | null | undefined;
  stream: StreamStatus;
};

/** One line for a GPU advisory flag; flags never page. */
export function gpuFlagText(flag: GpuFlag): string {
  return flag.key === "hw_slowdown"
    ? `GPU hardware slowdown: ${flag.detail.replaceAll("_", " ")}`
    : `GPU ${flag.detail}`;
}

/**
 * Every signal the overview panels show, reduced to one list. A check is one of: a section
 * loading (fail when it errors), a fleet node, a service, a host's health, the UPS, the
 * network link, pricing freshness and the stream. Sections still loading count as neither, and
 * neither does an offline satellite node or its host.
 */
export function verdict(input: VerdictInput): { issues: VerdictIssue[]; okCount: number } {
  const issues: VerdictIssue[] = [];
  let okCount = 0;
  const check = (ok: boolean, tone: VerdictIssue["tone"], label: string) => {
    if (ok) okCount += 1;
    else issues.push({ tone, label });
  };
  const section = (name: string, resource: Resource<unknown>) => {
    if (resource.loading) return false;
    check(!resource.error, "fail", `${name} unavailable`);
    return !resource.error;
  };

  // Satellites (factory-console, factory-mac, factory-kvm, …) are optional: off is not an
  // issue, and their problems only warn.
  const nodes = input.fleet.data?.nodes ?? [];
  const satellite = (name: string) => nodes.some((node) => node.name === name && node.satellite);
  const off = (name: string) =>
    nodes.some((node) => node.name === name && node.satellite && !node.online);
  if (section("Fleet", input.fleet)) {
    for (const node of nodes) {
      if (off(node.name)) continue;
      check(node.online, "fail", `${node.name} offline`);
      if (!node.online) continue;
      for (const service of node.services)
        check(
          service.ok,
          node.satellite ? "warn" : "fail",
          `${service.name} failing on ${node.name}`,
        );
    }
  }
  if (section("Hosts", input.devices)) {
    for (const device of input.devices.data?.devices ?? []) {
      if (device.health === "unknown" || off(device.device_id)) continue;
      check(
        device.health === "healthy",
        device.health === "critical" && !satellite(device.device_id) ? "fail" : "warn",
        `${device.device_id} host ${device.health}`,
      );
    }
  }
  if (section("GPU", input.gpu)) {
    // Sampler failure and advisory flags only add issues; a healthy GPU adds no new check.
    const details = input.gpu.data?.details;
    if (details?.status.nvidia_smi === "failed") check(false, "fail", "GPU nvidia-smi failing");
    for (const flag of details?.flags ?? []) check(false, "warn", gpuFlagText(flag));
  }
  section("Local LLM", input.usage);
  if (section("Pricing", input.pricing)) {
    const pending = input.pricing.data?.families.filter((family) => family.pending).length ?? 0;
    check(
      pending === 0,
      "warn",
      `${pending} pricing ${pending === 1 ? "family" : "families"} pending`,
    );
  }
  if (section("Network", input.network) && input.networkBadge.tone !== "neutral")
    check(
      input.networkBadge.tone === "ok",
      input.networkBadge.tone === "fail" ? "fail" : "warn",
      `Network ${input.networkBadge.label.charAt(0).toLowerCase()}${input.networkBadge.label.slice(1)}`,
    );
  if (input.ups !== "No data" || input.upsCurrent)
    check(
      input.ups === "Online",
      input.ups === "On battery" || input.ups === "Low battery" ? "fail" : "warn",
      `UPS ${input.ups.toLowerCase()}`,
    );
  if (input.stream !== "connecting") check(input.stream === "live", "warn", "Stream reconnecting");
  return { issues, okCount };
}
