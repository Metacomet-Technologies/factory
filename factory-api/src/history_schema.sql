-- history.db (owned by factory-api, beside requests.db): the per-node series
-- factory-api used to keep only in memory. Created and migrated on open, like ci.db.
-- `series` names the reading: monitoring (factory-gpu pressure, journal errors,
-- Ollama latency, amp-runner state), kvm (PiKVM kvmd), platform (factory-console
-- laptop and kiosk health) and macos (factory-mac). Each `point` is one sample as the
-- in-memory chart holds it, as a JSON object, so a new reading needs no migration.
-- Raw rows stay 7 days and are deleted in bounded batches only after their hour's
-- rollup is committed. Hourly rollups stay.
CREATE TABLE series_samples (
    device_id TEXT NOT NULL CHECK(device_id <> ''),
    series TEXT NOT NULL CHECK(series IN ('monitoring','kvm','platform','macos')),
    ts_ms INTEGER NOT NULL CHECK(ts_ms >= 0),
    point TEXT NOT NULL CHECK(json_valid(point) AND json_type(point) = 'object'),
    PRIMARY KEY (device_id, series, ts_ms)
) STRICT;
CREATE INDEX series_samples_ts ON series_samples(ts_ms);

-- One chart point per hour, bucketed the way the 24 h chart buckets raw samples
-- (means of readings, the most of counts, any or all of flags), `ts_ms` at the hour.
CREATE TABLE series_rollup_hourly (
    device_id TEXT NOT NULL CHECK(device_id <> ''),
    series TEXT NOT NULL CHECK(series IN ('monitoring','kvm','platform','macos')),
    ts_ms INTEGER NOT NULL CHECK(ts_ms >= 0 AND ts_ms % 3600000 = 0),
    sample_count INTEGER NOT NULL CHECK(sample_count > 0),
    point TEXT NOT NULL CHECK(json_valid(point) AND json_type(point) = 'object'),
    PRIMARY KEY (device_id, series, ts_ms)
) STRICT;
