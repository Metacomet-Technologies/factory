//! Filesystem used % over time in `history.db` (migration 2), for the machine pages'
//! disk charts. At most one sample a minute per device, every mountpoint with a
//! reading; a raw row and its hour's rollup commit together. Raw rows stay 7 days,
//! hourly rollups indefinitely.
use crate::devices::{Availability, HostSnapshot};
use crate::devices_history::DeviceMetric;
use anyhow::Result;
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use utoipa::ToSchema;

pub const SCHEMA: &str = include_str!("history_filesystems.sql");
const HOUR_MS: i64 = 3_600_000;
/// A sample closer than this to a stored one of the same device is skipped.
const MIN_GAP_MS: i64 = 60_000;
const RETAIN_MS: i64 = 7 * 24 * HOUR_MS;
const RETAIN_BATCH: i64 = 1000;

/// One mountpoint's used % over the range.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FilesystemHistory {
    pub mountpoint: String,
    pub points: Vec<FilesystemPoint>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FilesystemPoint {
    pub ts_ms: i64,
    pub sample_count: i64,
    pub used_percent: DeviceMetric,
}

/// One device sample's filesystem readings.
#[derive(Debug, Clone)]
pub struct Sample {
    pub device_id: String,
    pub ts_ms: i64,
    /// (mountpoint, used %), readings that are available and within 0 to 100 only.
    pub mounts: Vec<(String, f64)>,
}

impl Sample {
    pub fn from_host(host: &HostSnapshot) -> Self {
        Self {
            device_id: host.device_id.clone(),
            ts_ms: host.observed_at_ms,
            mounts: host
                .filesystems
                .iter()
                .filter(|fs| {
                    fs.used_percent.availability == Availability::Available
                        && !fs.mountpoint.is_empty()
                })
                .filter_map(|fs| {
                    let used = fs.used_percent.value?;
                    (used.is_finite() && (0.0..=100.0).contains(&used))
                        .then(|| (fs.mountpoint.clone(), used))
                })
                .collect(),
        }
    }
}

/// One statement per sample: every mount, unless the device has a stored sample
/// within a minute of it. `?3` is a JSON array of [mountpoint, used %] pairs.
pub const INSERT_SQL: &str = "INSERT INTO filesystem_samples SELECT ?1, m.value->>0, ?2, m.value->>1 FROM json_each(?3) m WHERE NOT EXISTS(SELECT 1 FROM filesystem_samples INDEXED BY filesystem_samples_device_ts WHERE device_id=?1 AND ts_ms>?2-60000 AND ts_ms<?2+60000) ON CONFLICT DO NOTHING";
/// One statement per touched hour of a device: every mount's rollup.
pub const ROLLUP_SQL: &str = "INSERT OR REPLACE INTO filesystem_rollup_hourly SELECT device_id, mountpoint, ?2, COUNT(*), MIN(used_percent), AVG(used_percent), MAX(used_percent) FROM filesystem_samples INDEXED BY filesystem_samples_device_ts WHERE device_id=?1 AND ts_ms>=?2 AND ts_ms<?2+3600000 GROUP BY mountpoint";

/// Stores samples, backfilled ones included. A sample within a minute of one already
/// stored for its device is skipped, so a retried batch changes nothing. Each hour that
/// gained a row has its rollups recomputed from its raw rows in the same transaction:
/// one statement per sample plus one per touched hour. Returns how many samples were
/// stored.
pub fn record(db: &mut Connection, samples: &[Sample]) -> Result<usize> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut stored = 0;
    let mut hours = BTreeSet::new();
    {
        let mut insert = tx.prepare_cached(INSERT_SQL)?;
        for sample in samples
            .iter()
            .filter(|s| !s.mounts.is_empty() && s.ts_ms >= 0)
        {
            let mounts = serde_json::to_string(&sample.mounts)?;
            if insert.execute(params![sample.device_id, sample.ts_ms, mounts])? > 0 {
                stored += 1;
                hours.insert((sample.device_id.as_str(), sample.ts_ms / HOUR_MS * HOUR_MS));
            }
        }
        let mut rollup = tx.prepare_cached(ROLLUP_SQL)?;
        for (device_id, hour) in hours {
            rollup.execute(params![device_id, hour])?;
        }
    }
    tx.commit()?;
    Ok(stored)
}

pub const RAW_SQL: &str = "SELECT mountpoint, MIN(ts_ms), COUNT(*), MIN(used_percent), AVG(used_percent), MAX(used_percent) FROM filesystem_samples INDEXED BY filesystem_samples_device_ts WHERE device_id=?1 AND ts_ms>=?2 AND ts_ms<=?3 GROUP BY mountpoint, (ts_ms-?2)/?4 ORDER BY 2";
pub const SINCE_SQL: &str = "SELECT MIN(ts_ms) FROM filesystem_rollup_hourly INDEXED BY filesystem_rollup_hourly_device_ts WHERE device_id=?1";
pub const HOURLY_SQL: &str = "SELECT mountpoint, ts_ms, sample_count, used_min, used_avg, used_max FROM filesystem_rollup_hourly INDEXED BY filesystem_rollup_hourly_device_ts WHERE device_id=?1 AND ts_ms>=?2 AND ts_ms<=?3 ORDER BY ts_ms LIMIT 20000";

/// Oldest hourly rollup stored for a device (kept indefinitely): how far back the disk
/// history reaches. Null before the first sample.
pub fn since(db: &Connection, device_id: &str) -> Result<Option<i64>> {
    Ok(db
        .prepare_cached(SINCE_SQL)?
        .query_row(params![device_id], |r| r.get(0))?)
}

/// Used % per mountpoint since `since`: raw samples in at most 360 buckets (`raw`),
/// else one point per stored hour. Mountpoints in name order, points oldest first.
pub fn history(
    db: &Connection,
    device_id: &str,
    since: i64,
    now: i64,
    raw: bool,
) -> Result<Vec<FilesystemHistory>> {
    let mut mounts: BTreeMap<String, Vec<FilesystemPoint>> = BTreeMap::new();
    let row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(String, FilesystemPoint)> {
        Ok((
            r.get(0)?,
            FilesystemPoint {
                ts_ms: r.get(1)?,
                sample_count: r.get(2)?,
                used_percent: DeviceMetric {
                    min: r.get(3)?,
                    avg: r.get(4)?,
                    max: r.get(5)?,
                },
            },
        ))
    };
    let rows = if raw {
        let width = ((now - since) / 360).max(MIN_GAP_MS);
        db.prepare_cached(RAW_SQL)?
            .query_map(params![device_id, since, now, width], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        db.prepare_cached(HOURLY_SQL)?
            .query_map(params![device_id, since / HOUR_MS * HOUR_MS, now], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (mountpoint, point) in rows {
        mounts.entry(mountpoint).or_default().push(point);
    }
    Ok(mounts
        .into_iter()
        .map(|(mountpoint, points)| FilesystemHistory { mountpoint, points })
        .collect())
}

/// Deletes raw rows older than 7 days whose hour has a committed rollup, at most 1000
/// per call. Returns how many were deleted.
pub fn retain(db: &mut Connection, now: i64) -> Result<usize> {
    let tx = db.transaction()?;
    let count = tx.execute(
        "DELETE FROM filesystem_samples WHERE (device_id, mountpoint, ts_ms) IN (SELECT device_id, mountpoint, ts_ms FROM filesystem_samples WHERE ts_ms<?1 ORDER BY ts_ms LIMIT ?2) AND EXISTS(SELECT 1 FROM filesystem_rollup_hourly r WHERE r.device_id=filesystem_samples.device_id AND r.mountpoint=filesystem_samples.mountpoint AND r.ts_ms=filesystem_samples.ts_ms/3600000*3600000)",
        params![(now - RETAIN_MS).max(0), RETAIN_BATCH],
    )?;
    tx.commit()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_db::explain::{self, Exception, ExceptionKind, RequiredSearch};

    fn db() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        crate::series::initialize(&mut db).unwrap();
        db
    }

    fn sample(device: &str, ts_ms: i64, mounts: &[(&str, f64)]) -> Sample {
        Sample {
            device_id: device.into(),
            ts_ms,
            mounts: mounts.iter().map(|(m, u)| (m.to_string(), *u)).collect(),
        }
    }

    #[test]
    fn one_sample_a_minute_rolls_up_per_mount_and_hour() {
        let mut db = db();
        let samples = [
            sample("factory-gpu", 0, &[("/", 10.0), ("/srv", 50.0)]),
            // Under a minute later: skipped.
            sample("factory-gpu", 30_000, &[("/", 90.0)]),
            sample("factory-gpu", 60_000, &[("/", 12.0), ("/srv", 52.0)]),
            sample("factory-gpu", HOUR_MS + 5, &[("/", 20.0)]),
            // Another device is not throttled by this one.
            sample("factory-mac", 30_000, &[("/", 40.0)]),
        ];
        assert_eq!(record(&mut db, &samples).unwrap(), 4);
        // A retried batch, and a backfilled sample between two stored ones, store nothing.
        assert_eq!(record(&mut db, &samples).unwrap(), 0);
        assert_eq!(
            record(&mut db, &[sample("factory-gpu", 90_000, &[("/", 1.0)])]).unwrap(),
            0
        );
        let hourly = history(&db, "factory-gpu", 0, 2 * HOUR_MS, false).unwrap();
        assert_eq!(
            hourly
                .iter()
                .map(|m| m.mountpoint.as_str())
                .collect::<Vec<_>>(),
            ["/", "/srv"]
        );
        let root = &hourly[0].points;
        assert_eq!(root.len(), 2);
        assert_eq!(
            (
                root[0].ts_ms,
                root[0].sample_count,
                root[0].used_percent.min,
                root[0].used_percent.max
            ),
            (0, 2, Some(10.0), Some(12.0))
        );
        assert_eq!(root[0].used_percent.avg, Some(11.0));
        assert_eq!(
            (root[1].ts_ms, root[1].used_percent.avg),
            (HOUR_MS, Some(20.0))
        );
        assert_eq!(hourly[1].points.len(), 1);
        let raw = history(&db, "factory-gpu", 0, HOUR_MS, true).unwrap();
        assert_eq!(raw[0].points.len(), 2);
        assert_eq!(raw[0].points[1].used_percent.avg, Some(12.0));
        assert!(
            history(&db, "factory-kvm", 0, HOUR_MS, true)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn readings_out_of_range_never_reach_the_table_and_retention_waits_for_rollups() {
        let mut db = db();
        assert!(
            db.execute(
                "INSERT INTO filesystem_samples VALUES('factory-gpu','/',1,101)",
                []
            )
            .is_err()
        );
        record(&mut db, &[sample("factory-gpu", 1_000, &[("/", 5.0)])]).unwrap();
        db.execute("DELETE FROM filesystem_rollup_hourly", [])
            .unwrap();
        assert_eq!(retain(&mut db, RETAIN_MS + 2 * HOUR_MS).unwrap(), 0);
        record(&mut db, &[sample("factory-gpu", 2 * 60_000, &[("/", 6.0)])]).unwrap();
        assert_eq!(retain(&mut db, RETAIN_MS + 2 * HOUR_MS).unwrap(), 2);
        assert_eq!(
            history(&db, "factory-gpu", 0, HOUR_MS, false).unwrap()[0].points[0].sample_count,
            2
        );
    }

    #[test]
    fn query_plans_use_indexes() {
        let db = db();
        db.execute_batch("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<6000) INSERT INTO filesystem_samples SELECT CASE x%2 WHEN 0 THEN 'factory-gpu' ELSE 'factory-mac' END, CASE x%3 WHEN 0 THEN '/' ELSE '/srv' END, x*60000, x%100 FROM n; INSERT INTO filesystem_rollup_hourly SELECT device_id, mountpoint, ts_ms/3600000*3600000, COUNT(*), MIN(used_percent), AVG(used_percent), MAX(used_percent) FROM filesystem_samples GROUP BY 1,2,3; ANALYZE;").unwrap();
        let v = |s: &str| rusqlite::types::Value::from(s.to_string());
        let n = rusqlite::types::Value::from;
        let grouped: Vec<Exception> = vec![Exception {
            kind: ExceptionKind::ReviewedLegacySort,
            table: "",
            reason: "one device's range-bounded samples group into at most 360 buckets per mount; dynamic buckets cannot use a persistent index",
        }];
        for (sql, args, table, exceptions) in [
            (
                INSERT_SQL,
                vec![v("factory-gpu"), n(60_000), v(r#"[["/",1.5]]"#)],
                "filesystem_samples",
                vec![Exception {
                    kind: ExceptionKind::SmallWholeSetRead,
                    table: "m",
                    reason: "json_each over one sample's mountpoints",
                }],
            ),
            (
                ROLLUP_SQL,
                vec![v("factory-gpu"), n(0)],
                "filesystem_samples",
                vec![Exception {
                    kind: ExceptionKind::BoundedBatchSort,
                    table: "",
                    reason: "one device-hour of samples grouped by mountpoint",
                }],
            ),
            (
                RAW_SQL,
                vec![v("factory-gpu"), n(0), n(24 * HOUR_MS), n(240_000)],
                "filesystem_samples",
                grouped,
            ),
            (
                HOURLY_SQL,
                vec![v("factory-gpu"), n(0), n(30 * 24 * HOUR_MS)],
                "filesystem_rollup_hourly",
                vec![],
            ),
            (
                SINCE_SQL,
                vec![v("factory-gpu")],
                "filesystem_rollup_hourly",
                vec![],
            ),
        ] {
            let plan = explain::query_plan(&db, sql, rusqlite::params_from_iter(args)).unwrap();
            explain::validate(&plan, &[RequiredSearch { table, index: None }], &exceptions)
                .unwrap_or_else(|e| panic!("{sql}: {e}: {plan:?}"));
        }
    }
}
