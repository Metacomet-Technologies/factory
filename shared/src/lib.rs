use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Durations reported by Ollama are nanoseconds. Timestamps are Unix milliseconds.
#[derive(Debug, Default, Clone, Serialize, Deserialize, ToSchema)]
pub struct RequestRecord {
    pub id: i64,
    pub ts: i64,
    pub endpoint: String,
    pub model: Option<String>,
    pub prompt_eval_count: Option<u64>,
    pub eval_count: Option<u64>,
    pub load_duration: Option<u64>,
    pub prompt_eval_duration: Option<u64>,
    pub eval_duration: Option<u64>,
    pub total_duration: Option<u64>,
    /// The unmodified OpenAI usage object, when provided by upstream.
    pub usage: Option<serde_json::Value>,
    pub latency_ms: f64,
    pub status: u16,
    pub stream: bool,
    pub error: Option<String>,
    pub client_ip: String,
    pub client_hostname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GpuSample {
    pub ts: i64,
    pub index: u32,
    pub memory_used_mib: f64,
    pub memory_total_mib: f64,
    pub utilization_percent: f64,
    pub temperature_c: f64,
    pub power_w: f64,
}

/// nvidia-smi fields beyond `GpuSample`, stored by meter in `gpu_details` (raw,
/// seven days) and `gpu_detail_hourly` (indefinitely). `None` means the driver
/// reported `[N/A]`, `[Not Supported]`, or omitted the field.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct GpuDetail {
    pub ts: i64,
    pub index: u32,
    pub utilization_percent: f64,
    pub temperature_c: f64,
    pub power_w: f64,
    pub power_limit_w: Option<f64>,
    pub fan_percent: Option<f64>,
    /// Performance state number: 0 is maximum performance, 8 is the usual idle state.
    pub pstate: Option<u8>,
    pub clock_graphics_mhz: Option<f64>,
    pub clock_graphics_max_mhz: Option<f64>,
    pub clock_sm_mhz: Option<f64>,
    pub clock_sm_max_mhz: Option<f64>,
    pub clock_memory_mhz: Option<f64>,
    pub clock_memory_max_mhz: Option<f64>,
    pub pcie_gen: Option<u8>,
    pub pcie_gen_max: Option<u8>,
    pub pcie_width: Option<u8>,
    pub pcie_width_max: Option<u8>,
    pub encoder_percent: Option<f64>,
    pub decoder_percent: Option<f64>,
    /// Raw `clocks_event_reasons.active` bitmask; see `clock_event_reasons`.
    pub clock_event_reasons: Option<u64>,
    /// Hourly history points only: readings summarized; `ts` is the UTC hour
    /// start. Rates and current clocks are means; power limit, max clocks,
    /// P-state and PCIe link are the hour's last reading; the bitmask ORs every
    /// reading. Absent for raw readings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<u64>,
}

/// One `nvidia-smi --query-compute-apps` row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct GpuProcess {
    pub pid: u32,
    pub process_name: String,
    /// `None` when the driver does not report it (`[N/A]`).
    pub used_memory_mib: Option<f64>,
}

/// The meter GPU sampler's own health, independent of whether a reading exists.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct GpuSamplerStatus {
    /// "pending" before the first attempt, then "ok" or "failed".
    pub nvidia_smi: String,
    pub checked_at_ms: Option<i64>,
    pub last_success_ms: Option<i64>,
    /// First failure of the current failing streak.
    pub failing_since_ms: Option<i64>,
    pub consecutive_failures: u32,
    pub error: Option<String>,
    /// An NVIDIA display controller (vendor 0x10de, class 0x03xxxx) is listed under
    /// /sys/bus/pci/devices. Null when sysfs could not be read.
    pub pci_present: Option<bool>,
    /// The NVIDIA display PCI addresses found, such as 0000:2b:00.0.
    pub pci_devices: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct GpuDetailsResponse {
    pub status: GpuSamplerStatus,
    /// Latest extended reading per GPU; empty while nvidia-smi fails.
    pub gpus: Vec<GpuDetail>,
    /// Compute processes on any GPU; null when the query failed.
    pub processes: Option<Vec<GpuProcess>>,
    /// Oldest raw extended reading meter still stores (raw readings are kept
    /// seven days; hourly summaries of older readings are kept indefinitely).
    pub history_since_ms: Option<i64>,
    /// Oldest basic GPU sample (utilization, memory, temperature, power) served by
    /// `/meter/gpu/history`: the first hourly summary, else the first raw sample.
    /// Null before the first sample. Older meters omit it.
    #[serde(default)]
    pub samples_since_ms: Option<i64>,
}

/// NVML clocks event reason bits (`nvmlClocksEventReason*`), in bit order.
pub const CLOCK_EVENT_REASONS: [(u64, &str); 9] = [
    (0x1, "gpu_idle"),
    (0x2, "applications_clocks_setting"),
    (0x4, "sw_power_cap"),
    (0x8, "hw_slowdown"),
    (0x10, "sync_boost"),
    (0x20, "sw_thermal_slowdown"),
    (0x40, "hw_thermal_slowdown"),
    (0x80, "hw_power_brake_slowdown"),
    (0x100, "display_clock_setting"),
];
/// Hardware slowdown bits: hw_slowdown, hw_thermal_slowdown, hw_power_brake_slowdown.
pub const HW_SLOWDOWN_MASK: u64 = 0x8 | 0x40 | 0x80;

/// Named reasons for a `clocks_event_reasons.active` bitmask. Unknown bits are
/// named `unknown_0x…` so they are never silently dropped.
pub fn clock_event_reasons(mask: u64) -> Vec<String> {
    let known = CLOCK_EVENT_REASONS
        .iter()
        .fold(0, |all, (bit, _)| all | bit);
    let mut names: Vec<String> = CLOCK_EVENT_REASONS
        .iter()
        .filter(|(bit, _)| mask & bit != 0)
        .map(|(_, name)| (*name).into())
        .collect();
    if mask & !known != 0 {
        names.push(format!("unknown_{:#x}", mask & !known));
    }
    names
}

#[derive(Serialize, ToSchema)]
pub struct GpuResponse {
    pub gpus: Vec<GpuSample>,
    pub ollama_ps: serde_json::Value,
}

#[derive(Serialize, ToSchema)]
pub struct Health {
    pub status: String,
    pub version: String,
    pub git_sha: String,
    pub git_dirty: bool,
    pub built_at_ms: u64,
    pub inputs_fingerprint: String,
}

/// Identity embedded at compilation, shared by the meter and aggregation API.
pub fn build_info(inputs_fingerprint: &str) -> Health {
    Health {
        status: "ok".into(),
        version: env!("FACTORY_VERSION").into(),
        git_sha: env!("FACTORY_GIT_SHA").into(),
        git_dirty: env!("FACTORY_GIT_DIRTY") == "true",
        built_at_ms: env!("FACTORY_BUILT_AT_MS").parse().unwrap(),
        inputs_fingerprint: inputs_fingerprint.into(),
    }
}

/// The health build fields (every field but `status`) as one JSON object.
pub fn build_info_json(inputs_fingerprint: &str) -> serde_json::Value {
    let mut info = serde_json::to_value(build_info(inputs_fingerprint)).unwrap();
    info.as_object_mut().unwrap().remove("status");
    info
}

/// `<binary> --build-info`: print the health build fields as one JSON line and
/// exit 0. Call first in `main`, before any database, socket or config.
pub fn exit_if_build_info(inputs_fingerprint: &str) {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--build-info")
    {
        println!("{}", build_info_json(inputs_fingerprint));
        std::process::exit(0);
    }
}

#[derive(Serialize, ToSchema)]
pub struct ApiError {
    pub error: String,
}

#[derive(Serialize, ToSchema)]
pub struct ModelStats {
    pub model: Option<String>,
    pub requests: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub avg_prompt_tokens_per_second: Option<f64>,
    pub avg_generation_tokens_per_second: Option<f64>,
    pub p50_total_latency_ms: f64,
    pub p95_total_latency_ms: f64,
    /// True when percentiles come from merged fixed-bucket histograms (ranges
    /// beyond 30 days); otherwise they are exact nearest-rank raw values.
    #[serde(default)]
    pub percentiles_approximate: bool,
}

#[derive(Default, Deserialize, ToSchema)]
pub struct MeterQuery {
    pub range: Option<String>,
    pub model: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Default, Deserialize, ToSchema)]
pub struct MeterRequestsQuery {
    pub limit: Option<usize>,
    pub after_id: Option<i64>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn clock_event_reasons_decode_every_bit_and_keep_unknown_ones() {
        assert_eq!(super::clock_event_reasons(0), Vec::<String>::new());
        assert_eq!(super::clock_event_reasons(0x1), ["gpu_idle"]);
        // sw_power_cap + hw_thermal_slowdown, not adjacent names.
        assert_eq!(
            super::clock_event_reasons(0x44),
            ["sw_power_cap", "hw_thermal_slowdown"]
        );
        assert_eq!(
            super::clock_event_reasons(0x88 | 0x1000),
            ["hw_slowdown", "hw_power_brake_slowdown", "unknown_0x1000"]
        );
        assert_eq!(super::clock_event_reasons(0x1ff).len(), 9);
        assert_eq!(super::HW_SLOWDOWN_MASK, 0xc8);
    }

    #[test]
    fn build_info_json_is_exactly_the_health_build_fields() {
        let health = super::build_info("0123456789ab");
        assert_eq!(
            super::build_info_json("0123456789ab"),
            serde_json::json!({
                "version": health.version,
                "git_sha": health.git_sha,
                "git_dirty": health.git_dirty,
                "built_at_ms": health.built_at_ms,
                "inputs_fingerprint": "0123456789ab",
            })
        );
    }
}
