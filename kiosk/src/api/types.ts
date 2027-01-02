import type { components, paths } from "./generated.ts";

export type UsageRange = "24h" | "7d" | "30d";
export type GpuRange = "1h" | "24h" | "7d" | "30d";
export type Health = components["schemas"]["Health"];
export type Service = components["schemas"]["Service"];
export type Fleet = components["schemas"]["Fleet"];
export type ModelUsage = components["schemas"]["ModelUsage"];
export type Usage = components["schemas"]["Usage"];
export type GpuSample = components["schemas"]["GpuCurrent"];
export type Gpu = components["schemas"]["Gpu"];
export type GpuDetailPoint = components["schemas"]["GpuDetailPoint"];
export type GpuFlag = components["schemas"]["GpuFlag"];
export type Ups = components["schemas"]["Ups"];
export type UpsCurrent = components["schemas"]["UpsCurrent"];
export type UpsEvent = components["schemas"]["UpsEvent"];
export type UpsPoint = components["schemas"]["UpsPoint"];
export type UpsSettings = components["schemas"]["UpsSettings"];
export type UpsRange = "1h" | "24h" | "7d" | "30d" | "365d";
export type DeviceRange = "1h" | "24h" | "7d" | "30d";
export type DeviceView = components["schemas"]["DeviceView"];
export type DeviceList = components["schemas"]["DeviceList"];
export type DeviceHistory = components["schemas"]["DeviceHistory"];
export type HostMonitoring = components["schemas"]["HostMonitoring"];
export type MonitoringPoint = components["schemas"]["MonitoringPoint"];
export type PressureResource = components["schemas"]["PressureResource"];
export type RunnerStatus = components["schemas"]["RunnerStatus"];
export type KvmView = components["schemas"]["KvmView"];
export type KvmFlag = components["schemas"]["KvmFlag"];
export type KvmPoint = components["schemas"]["KvmPoint"];
export type Platform = components["schemas"]["Platform"];
export type PlatformPoint = components["schemas"]["PlatformPoint"];
export type MacOs = components["schemas"]["MacOs"];
export type MacPoint = components["schemas"]["MacPoint"];
export type DashboardRefresh = components["schemas"]["DashboardRefresh"];
export type Metric = components["schemas"]["Metric"];
export type Pricing = components["schemas"]["Pricing"];
export type LlmRequest = components["schemas"]["LlmRequest"];
export type NetworkLayer = components["schemas"]["Layer"];
export type NetworkReason = components["schemas"]["NetworkReason"];
export type NetworkLinkState = components["schemas"]["NetworkLinkState"];
export type NetworkSample = components["schemas"]["Sample"];
export type NetworkTarget = components["schemas"]["NetworkTarget"];
export type NetworkStatus = components["schemas"]["NetworkStatus"];
export type NetworkEvent = components["schemas"]["NetworkEvent"];
export type NetworkSeries = components["schemas"]["NetworkSeries"];
export type NetworkSpeedTest = components["schemas"]["NetworkSpeedTest"];
export type NetworkRange = "1h" | "24h" | "7d" | "30d";
export type CiView = components["schemas"]["CiView"];
export type CiAvailability = components["schemas"]["CiAvailability"];
export type CiSection = components["schemas"]["CiSection"];
export type CiRunner = components["schemas"]["CiRunner"];
export type CiRunnerGroup = components["schemas"]["CiRunnerGroup"];
export type CiQueuedJob = components["schemas"]["CiQueuedJob"];
export type CiRun = components["schemas"]["CiRun"];
export type CiRepo = components["schemas"]["CiRepo"];
export type CiRoute = components["schemas"]["CiRoute"];
export type CiUsageWindow = components["schemas"]["CiUsageWindow"];
export type CiMinutes = components["schemas"]["CiMinutes"];
export type CiHistory = components["schemas"]["CiHistory"];
export type CiDaily = components["schemas"]["CiDaily"];
export type CiJobWindow = components["schemas"]["CiJobWindow"];
export type CiFleet = components["schemas"]["CiFleet"];
export type CiUnit = components["schemas"]["CiUnit"];
export type CiSlot = components["schemas"]["CiSlot"];
export type CiFallback = components["schemas"]["CiFallback"];
export type CiPlacement = components["schemas"]["CiPlacement"];
export type CiRunnerRef = components["schemas"]["CiRunnerRef"];
export type CiCapacity = components["schemas"]["CiCapacity"];
export type CiRange = "1h" | "24h" | "7d" | "30d";

// OpenAPI exposes an untyped SSE envelope. Payloads still come from its schemas;
// event names and the nullable GPU payload are the documented transport contract.
export type StreamEvent = Omit<components["schemas"]["StreamEvent"], "type" | "data"> &
  (
    | { type: "gpu.sample"; data: GpuSample | null }
    | { type: "ups.sample"; data: UpsCurrent | null }
    | { type: "ups.event"; data: UpsEvent }
    | { type: "llm.request"; data: LlmRequest }
    | { type: "fleet.change"; data: components["schemas"]["FleetChange"] }
    | { type: "pricing.changed"; data: components["schemas"]["PricingChanged"] }
    | { type: "devices.sample"; data: DeviceView | null }
    | { type: "network.sample"; data: NetworkSample[] }
    | { type: "network.speedtest"; data: NetworkSpeedTest }
  );
export type Endpoints = {
  [
    K in keyof paths as K extends "/v1/stream"
      ? never
      : paths[K] extends { get: unknown }
        ? K
        : never
  ]: paths[K] extends {
    get: { responses: { 200: { content: { "application/json": infer Response } } } };
  }
    ? Response
    : never;
};
