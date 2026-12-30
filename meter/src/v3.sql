-- Extended GPU telemetry persistence (v3). Adds tables only: every v1/v2 table
-- and row is unchanged. docs/data-model.md "Extended GPU telemetry (v3)".
-- One row per GPU per sampling cycle, written in the same transaction as its
-- gpu_samples row (same ts_ms, gpu_index and the three shared measurements).
-- NULL means the driver reported [N/A], [Not Supported] or omitted the field.
-- clock_event_reasons is the u64 clocks_event_reasons.active bitmask stored as
-- the same 64 bits in a signed INTEGER.
CREATE TABLE gpu_details (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts_ms INTEGER NOT NULL CHECK(ts_ms>=0),
  gpu_index INTEGER NOT NULL CHECK(gpu_index>=0),
  utilization_percent REAL NOT NULL CHECK(utilization_percent BETWEEN 0 AND 100),
  temperature_c REAL NOT NULL,
  power_w REAL NOT NULL CHECK(power_w>=0),
  power_limit_w REAL, fan_percent REAL,
  pstate INTEGER CHECK(pstate BETWEEN 0 AND 255),
  clock_graphics_mhz REAL, clock_graphics_max_mhz REAL,
  clock_sm_mhz REAL, clock_sm_max_mhz REAL,
  clock_memory_mhz REAL, clock_memory_max_mhz REAL,
  pcie_gen INTEGER CHECK(pcie_gen BETWEEN 0 AND 255),
  pcie_gen_max INTEGER CHECK(pcie_gen_max BETWEEN 0 AND 255),
  pcie_width INTEGER CHECK(pcie_width BETWEEN 0 AND 255),
  pcie_width_max INTEGER CHECK(pcie_width_max BETWEEN 0 AND 255),
  encoder_percent REAL, decoder_percent REAL,
  clock_event_reasons INTEGER
) STRICT;
CREATE INDEX gpu_details_ts ON gpu_details(ts_ms,gpu_index);
-- One row per compute process per sampling cycle (nvidia-smi
-- --query-compute-apps is host-wide, so there is no GPU index). ts_ms is the
-- cycle's gpu_details ts_ms. NULL memory is [N/A].
CREATE TABLE gpu_detail_processes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts_ms INTEGER NOT NULL CHECK(ts_ms>=0),
  pid INTEGER NOT NULL CHECK(pid>=0),
  process_name TEXT NOT NULL,
  used_memory_mib REAL
) STRICT;
CREATE INDEX gpu_detail_processes_ts ON gpu_detail_processes(ts_ms);
-- Per-GPU hourly summaries of gpu_details. For each measurement: readings that
-- reported it (_count), their sum, min and max (NULL when none did), and _last,
-- the value at the hour's greatest (ts_ms,id) reading (NULL when that reading
-- did not report it). States (P-state, PCIe link) keep count/min/max/last.
-- clock_event_reasons_any ORs every reported bitmask; hw_slowdown_samples counts
-- readings with a hardware slowdown bit (0x8|0x40|0x80).
CREATE TABLE gpu_detail_hourly (
  bucket_ms INTEGER NOT NULL CHECK(bucket_ms>=0 AND bucket_ms%3600000=0),
  gpu_index INTEGER NOT NULL CHECK(gpu_index>=0),
  samples INTEGER NOT NULL CHECK(samples>0),
  last_sample_ms INTEGER NOT NULL CHECK(last_sample_ms>=bucket_ms AND last_sample_ms<bucket_ms+3600000),
  utilization_percent_count INTEGER NOT NULL CHECK(utilization_percent_count BETWEEN 0 AND samples),
  utilization_percent_sum REAL NOT NULL CHECK(utilization_percent_count>0 OR utilization_percent_sum=0),
  utilization_percent_min REAL CHECK((utilization_percent_min IS NULL)=(utilization_percent_count=0)),
  utilization_percent_max REAL CHECK((utilization_percent_max IS NULL)=(utilization_percent_count=0) AND utilization_percent_max>=utilization_percent_min),
  utilization_percent_last REAL CHECK(utilization_percent_last BETWEEN utilization_percent_min AND utilization_percent_max),
  temperature_c_count INTEGER NOT NULL CHECK(temperature_c_count BETWEEN 0 AND samples),
  temperature_c_sum REAL NOT NULL CHECK(temperature_c_count>0 OR temperature_c_sum=0),
  temperature_c_min REAL CHECK((temperature_c_min IS NULL)=(temperature_c_count=0)),
  temperature_c_max REAL CHECK((temperature_c_max IS NULL)=(temperature_c_count=0) AND temperature_c_max>=temperature_c_min),
  temperature_c_last REAL CHECK(temperature_c_last BETWEEN temperature_c_min AND temperature_c_max),
  power_w_count INTEGER NOT NULL CHECK(power_w_count BETWEEN 0 AND samples),
  power_w_sum REAL NOT NULL CHECK(power_w_count>0 OR power_w_sum=0),
  power_w_min REAL CHECK((power_w_min IS NULL)=(power_w_count=0)),
  power_w_max REAL CHECK((power_w_max IS NULL)=(power_w_count=0) AND power_w_max>=power_w_min),
  power_w_last REAL CHECK(power_w_last BETWEEN power_w_min AND power_w_max),
  power_limit_w_count INTEGER NOT NULL CHECK(power_limit_w_count BETWEEN 0 AND samples),
  power_limit_w_sum REAL NOT NULL CHECK(power_limit_w_count>0 OR power_limit_w_sum=0),
  power_limit_w_min REAL CHECK((power_limit_w_min IS NULL)=(power_limit_w_count=0)),
  power_limit_w_max REAL CHECK((power_limit_w_max IS NULL)=(power_limit_w_count=0) AND power_limit_w_max>=power_limit_w_min),
  power_limit_w_last REAL CHECK(power_limit_w_last BETWEEN power_limit_w_min AND power_limit_w_max),
  fan_percent_count INTEGER NOT NULL CHECK(fan_percent_count BETWEEN 0 AND samples),
  fan_percent_sum REAL NOT NULL CHECK(fan_percent_count>0 OR fan_percent_sum=0),
  fan_percent_min REAL CHECK((fan_percent_min IS NULL)=(fan_percent_count=0)),
  fan_percent_max REAL CHECK((fan_percent_max IS NULL)=(fan_percent_count=0) AND fan_percent_max>=fan_percent_min),
  fan_percent_last REAL CHECK(fan_percent_last BETWEEN fan_percent_min AND fan_percent_max),
  clock_graphics_mhz_count INTEGER NOT NULL CHECK(clock_graphics_mhz_count BETWEEN 0 AND samples),
  clock_graphics_mhz_sum REAL NOT NULL CHECK(clock_graphics_mhz_count>0 OR clock_graphics_mhz_sum=0),
  clock_graphics_mhz_min REAL CHECK((clock_graphics_mhz_min IS NULL)=(clock_graphics_mhz_count=0)),
  clock_graphics_mhz_max REAL CHECK((clock_graphics_mhz_max IS NULL)=(clock_graphics_mhz_count=0) AND clock_graphics_mhz_max>=clock_graphics_mhz_min),
  clock_graphics_mhz_last REAL CHECK(clock_graphics_mhz_last BETWEEN clock_graphics_mhz_min AND clock_graphics_mhz_max),
  clock_graphics_max_mhz_count INTEGER NOT NULL CHECK(clock_graphics_max_mhz_count BETWEEN 0 AND samples),
  clock_graphics_max_mhz_sum REAL NOT NULL CHECK(clock_graphics_max_mhz_count>0 OR clock_graphics_max_mhz_sum=0),
  clock_graphics_max_mhz_min REAL CHECK((clock_graphics_max_mhz_min IS NULL)=(clock_graphics_max_mhz_count=0)),
  clock_graphics_max_mhz_max REAL CHECK((clock_graphics_max_mhz_max IS NULL)=(clock_graphics_max_mhz_count=0) AND clock_graphics_max_mhz_max>=clock_graphics_max_mhz_min),
  clock_graphics_max_mhz_last REAL CHECK(clock_graphics_max_mhz_last BETWEEN clock_graphics_max_mhz_min AND clock_graphics_max_mhz_max),
  clock_sm_mhz_count INTEGER NOT NULL CHECK(clock_sm_mhz_count BETWEEN 0 AND samples),
  clock_sm_mhz_sum REAL NOT NULL CHECK(clock_sm_mhz_count>0 OR clock_sm_mhz_sum=0),
  clock_sm_mhz_min REAL CHECK((clock_sm_mhz_min IS NULL)=(clock_sm_mhz_count=0)),
  clock_sm_mhz_max REAL CHECK((clock_sm_mhz_max IS NULL)=(clock_sm_mhz_count=0) AND clock_sm_mhz_max>=clock_sm_mhz_min),
  clock_sm_mhz_last REAL CHECK(clock_sm_mhz_last BETWEEN clock_sm_mhz_min AND clock_sm_mhz_max),
  clock_sm_max_mhz_count INTEGER NOT NULL CHECK(clock_sm_max_mhz_count BETWEEN 0 AND samples),
  clock_sm_max_mhz_sum REAL NOT NULL CHECK(clock_sm_max_mhz_count>0 OR clock_sm_max_mhz_sum=0),
  clock_sm_max_mhz_min REAL CHECK((clock_sm_max_mhz_min IS NULL)=(clock_sm_max_mhz_count=0)),
  clock_sm_max_mhz_max REAL CHECK((clock_sm_max_mhz_max IS NULL)=(clock_sm_max_mhz_count=0) AND clock_sm_max_mhz_max>=clock_sm_max_mhz_min),
  clock_sm_max_mhz_last REAL CHECK(clock_sm_max_mhz_last BETWEEN clock_sm_max_mhz_min AND clock_sm_max_mhz_max),
  clock_memory_mhz_count INTEGER NOT NULL CHECK(clock_memory_mhz_count BETWEEN 0 AND samples),
  clock_memory_mhz_sum REAL NOT NULL CHECK(clock_memory_mhz_count>0 OR clock_memory_mhz_sum=0),
  clock_memory_mhz_min REAL CHECK((clock_memory_mhz_min IS NULL)=(clock_memory_mhz_count=0)),
  clock_memory_mhz_max REAL CHECK((clock_memory_mhz_max IS NULL)=(clock_memory_mhz_count=0) AND clock_memory_mhz_max>=clock_memory_mhz_min),
  clock_memory_mhz_last REAL CHECK(clock_memory_mhz_last BETWEEN clock_memory_mhz_min AND clock_memory_mhz_max),
  clock_memory_max_mhz_count INTEGER NOT NULL CHECK(clock_memory_max_mhz_count BETWEEN 0 AND samples),
  clock_memory_max_mhz_sum REAL NOT NULL CHECK(clock_memory_max_mhz_count>0 OR clock_memory_max_mhz_sum=0),
  clock_memory_max_mhz_min REAL CHECK((clock_memory_max_mhz_min IS NULL)=(clock_memory_max_mhz_count=0)),
  clock_memory_max_mhz_max REAL CHECK((clock_memory_max_mhz_max IS NULL)=(clock_memory_max_mhz_count=0) AND clock_memory_max_mhz_max>=clock_memory_max_mhz_min),
  clock_memory_max_mhz_last REAL CHECK(clock_memory_max_mhz_last BETWEEN clock_memory_max_mhz_min AND clock_memory_max_mhz_max),
  encoder_percent_count INTEGER NOT NULL CHECK(encoder_percent_count BETWEEN 0 AND samples),
  encoder_percent_sum REAL NOT NULL CHECK(encoder_percent_count>0 OR encoder_percent_sum=0),
  encoder_percent_min REAL CHECK((encoder_percent_min IS NULL)=(encoder_percent_count=0)),
  encoder_percent_max REAL CHECK((encoder_percent_max IS NULL)=(encoder_percent_count=0) AND encoder_percent_max>=encoder_percent_min),
  encoder_percent_last REAL CHECK(encoder_percent_last BETWEEN encoder_percent_min AND encoder_percent_max),
  decoder_percent_count INTEGER NOT NULL CHECK(decoder_percent_count BETWEEN 0 AND samples),
  decoder_percent_sum REAL NOT NULL CHECK(decoder_percent_count>0 OR decoder_percent_sum=0),
  decoder_percent_min REAL CHECK((decoder_percent_min IS NULL)=(decoder_percent_count=0)),
  decoder_percent_max REAL CHECK((decoder_percent_max IS NULL)=(decoder_percent_count=0) AND decoder_percent_max>=decoder_percent_min),
  decoder_percent_last REAL CHECK(decoder_percent_last BETWEEN decoder_percent_min AND decoder_percent_max),
  pstate_count INTEGER NOT NULL CHECK(pstate_count BETWEEN 0 AND samples),
  pstate_min INTEGER CHECK((pstate_min IS NULL)=(pstate_count=0) AND pstate_min BETWEEN 0 AND 255),
  pstate_max INTEGER CHECK((pstate_max IS NULL)=(pstate_count=0) AND pstate_max BETWEEN pstate_min AND 255),
  pstate_last INTEGER CHECK(pstate_last BETWEEN pstate_min AND pstate_max),
  pcie_gen_count INTEGER NOT NULL CHECK(pcie_gen_count BETWEEN 0 AND samples),
  pcie_gen_min INTEGER CHECK((pcie_gen_min IS NULL)=(pcie_gen_count=0) AND pcie_gen_min BETWEEN 0 AND 255),
  pcie_gen_max INTEGER CHECK((pcie_gen_max IS NULL)=(pcie_gen_count=0) AND pcie_gen_max BETWEEN pcie_gen_min AND 255),
  pcie_gen_last INTEGER CHECK(pcie_gen_last BETWEEN pcie_gen_min AND pcie_gen_max),
  pcie_gen_max_count INTEGER NOT NULL CHECK(pcie_gen_max_count BETWEEN 0 AND samples),
  pcie_gen_max_min INTEGER CHECK((pcie_gen_max_min IS NULL)=(pcie_gen_max_count=0) AND pcie_gen_max_min BETWEEN 0 AND 255),
  pcie_gen_max_max INTEGER CHECK((pcie_gen_max_max IS NULL)=(pcie_gen_max_count=0) AND pcie_gen_max_max BETWEEN pcie_gen_max_min AND 255),
  pcie_gen_max_last INTEGER CHECK(pcie_gen_max_last BETWEEN pcie_gen_max_min AND pcie_gen_max_max),
  pcie_width_count INTEGER NOT NULL CHECK(pcie_width_count BETWEEN 0 AND samples),
  pcie_width_min INTEGER CHECK((pcie_width_min IS NULL)=(pcie_width_count=0) AND pcie_width_min BETWEEN 0 AND 255),
  pcie_width_max INTEGER CHECK((pcie_width_max IS NULL)=(pcie_width_count=0) AND pcie_width_max BETWEEN pcie_width_min AND 255),
  pcie_width_last INTEGER CHECK(pcie_width_last BETWEEN pcie_width_min AND pcie_width_max),
  pcie_width_max_count INTEGER NOT NULL CHECK(pcie_width_max_count BETWEEN 0 AND samples),
  pcie_width_max_min INTEGER CHECK((pcie_width_max_min IS NULL)=(pcie_width_max_count=0) AND pcie_width_max_min BETWEEN 0 AND 255),
  pcie_width_max_max INTEGER CHECK((pcie_width_max_max IS NULL)=(pcie_width_max_count=0) AND pcie_width_max_max BETWEEN pcie_width_max_min AND 255),
  pcie_width_max_last INTEGER CHECK(pcie_width_max_last BETWEEN pcie_width_max_min AND pcie_width_max_max),
  clock_event_reasons_count INTEGER NOT NULL CHECK(clock_event_reasons_count BETWEEN 0 AND samples),
  clock_event_reasons_any INTEGER NOT NULL CHECK(clock_event_reasons_count>0 OR clock_event_reasons_any=0),
  hw_slowdown_samples INTEGER NOT NULL CHECK(hw_slowdown_samples BETWEEN 0 AND clock_event_reasons_count),
  clock_event_reasons_last INTEGER CHECK((clock_event_reasons_last & ~clock_event_reasons_any)=0),
  PRIMARY KEY(bucket_ms,gpu_index)
) STRICT, WITHOUT ROWID;
-- Hourly per-process-name summaries of gpu_detail_processes: cycles the process
-- was listed in, its last PID, and its GPU memory as count/sum/min/max/last.
CREATE TABLE gpu_process_hourly (
  bucket_ms INTEGER NOT NULL CHECK(bucket_ms>=0 AND bucket_ms%3600000=0),
  process_name TEXT NOT NULL,
  samples INTEGER NOT NULL CHECK(samples>0),
  last_sample_ms INTEGER NOT NULL CHECK(last_sample_ms>=bucket_ms AND last_sample_ms<bucket_ms+3600000),
  last_pid INTEGER NOT NULL CHECK(last_pid>=0),
  used_memory_mib_count INTEGER NOT NULL CHECK(used_memory_mib_count BETWEEN 0 AND samples),
  used_memory_mib_sum REAL NOT NULL CHECK(used_memory_mib_count>0 OR used_memory_mib_sum=0),
  used_memory_mib_min REAL CHECK((used_memory_mib_min IS NULL)=(used_memory_mib_count=0)),
  used_memory_mib_max REAL CHECK((used_memory_mib_max IS NULL)=(used_memory_mib_count=0) AND used_memory_mib_max>=used_memory_mib_min),
  used_memory_mib_last REAL CHECK(used_memory_mib_last BETWEEN used_memory_mib_min AND used_memory_mib_max),
  PRIMARY KEY(bucket_ms,process_name)
) STRICT, WITHOUT ROWID;
-- Checkpoints of the two v3 rollup jobs, with the same contract as v2's
-- rollup_state, whose job CHECK cannot change without a table rebuild.
CREATE TABLE gpu_detail_rollup_state (
  job TEXT PRIMARY KEY NOT NULL CHECK(job IN ('gpu_details','gpu_processes')),
  last_id INTEGER NOT NULL CHECK(last_id>=0),
  updated_at_ms INTEGER NOT NULL CHECK(updated_at_ms>=0),
  verified_at_ms INTEGER CHECK(verified_at_ms>=0)
) STRICT, WITHOUT ROWID;
