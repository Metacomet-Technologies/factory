-- Filesystem used % per device and mountpoint, at most one sample a minute per
-- device. Raw rows stay 7 days and are deleted in bounded batches only after their
-- hour's rollup is committed. Hourly rollups (min, avg, max) stay.
CREATE TABLE filesystem_samples (
    device_id TEXT NOT NULL CHECK(device_id <> ''),
    mountpoint TEXT NOT NULL CHECK(mountpoint <> ''),
    ts_ms INTEGER NOT NULL CHECK(ts_ms >= 0),
    used_percent REAL NOT NULL CHECK(used_percent >= 0 AND used_percent <= 100),
    PRIMARY KEY (device_id, mountpoint, ts_ms)
) STRICT;
CREATE INDEX filesystem_samples_device_ts ON filesystem_samples(device_id, ts_ms);
CREATE INDEX filesystem_samples_ts ON filesystem_samples(ts_ms);

CREATE TABLE filesystem_rollup_hourly (
    device_id TEXT NOT NULL CHECK(device_id <> ''),
    mountpoint TEXT NOT NULL CHECK(mountpoint <> ''),
    ts_ms INTEGER NOT NULL CHECK(ts_ms >= 0 AND ts_ms % 3600000 = 0),
    sample_count INTEGER NOT NULL CHECK(sample_count > 0),
    used_min REAL NOT NULL CHECK(used_min >= 0 AND used_min <= 100),
    -- No ordering check on the mean: a float mean can round past min or max.
    used_avg REAL NOT NULL,
    used_max REAL NOT NULL CHECK(used_max >= used_min AND used_max <= 100),
    PRIMARY KEY (device_id, mountpoint, ts_ms)
) STRICT;
CREATE INDEX filesystem_rollup_hourly_device_ts ON filesystem_rollup_hourly(device_id, ts_ms);
