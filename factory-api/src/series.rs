//! Per-node series in `history.db`: the factory-gpu monitoring, PiKVM kvmd, console
//! platform and factory-mac macOS samples that the charts hold in memory for 24 h.
//! Every sample the in-memory store accepts is also stored here with its hour's rollup,
//! in one transaction, so a restart reloads the last 24 h and 7d and 30d charts read
//! hourly points. Raw rows stay 7 days, hourly rollups indefinitely.
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;

pub const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const RETAIN_MS: i64 = 7 * DAY_MS;
const RETAIN_BATCH: i64 = 1000;
/// 31 days of hours: a 30-day window touches 721.
const HOURLY_LIMIT: i64 = 744;

pub const SCHEMA_V1: &str = include_str!("history_schema.sql");

/// Opens or creates `history.db`; later versions migrate it on open (no offline step).
pub fn initialize(db: &mut Connection) -> Result<()> {
    use factory_db::migrations::{Migration, run};
    run(
        db,
        &[
            Migration {
                version: 1,
                sql: SCHEMA_V1,
                checksum: 0x60d4952fade57fd3,
            },
            Migration {
                version: 2,
                sql: crate::filesystem_history::SCHEMA,
                checksum: 0xeef9611a8bc6b24f,
            },
            Migration {
                version: 3,
                sql: crate::deploys::SCHEMA,
                checksum: 0x869d7bd9bb560353,
            },
        ],
        None,
        |_, _| Ok(()),
        |_, _| Ok(()),
    )?;
    Ok(())
}

/// One kind of stored sample and the chart point an hour of them rolls up to.
pub trait Series: Serialize + DeserializeOwned {
    /// The `series` column.
    const KIND: &'static str;
    type Point: Serialize + DeserializeOwned;
    fn ts_ms(&self) -> i64;
    /// The hour's point from its samples, oldest first, and the sample just before
    /// them (counters are increases since the previous sample). `ts_ms` is the hour.
    fn hour(samples: &[Self], before: Option<&Self>, hour_ms: i64) -> Self::Point;
}

const INSERT_SQL: &str = "INSERT INTO series_samples VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING";
pub const HOUR_SQL: &str = "SELECT point FROM series_samples WHERE device_id=?1 AND series=?2 AND ts_ms>=?3 AND ts_ms<?4 ORDER BY ts_ms";
pub const BEFORE_SQL: &str = "SELECT point FROM series_samples WHERE device_id=?1 AND series=?2 AND ts_ms<?3 ORDER BY ts_ms DESC LIMIT 1";
const ROLLUP_SQL: &str = "INSERT OR REPLACE INTO series_rollup_hourly VALUES(?1,?2,?3,?4,?5)";

fn decode<T: DeserializeOwned>(text: String) -> rusqlite::Result<T> {
    serde_json::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

/// Stores samples of one device, older ones included; a sample already stored at its
/// time is skipped. Each hour that gained a sample, and the hour after it (whose first
/// counter increase starts from it), has its rollup recomputed from its raw samples in
/// the same transaction. Returns how many samples were new.
pub fn record<S: Series>(db: &mut Connection, device_id: &str, samples: &[S]) -> Result<usize> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut hours = BTreeSet::new();
    let mut inserted = 0;
    {
        let mut insert = tx.prepare_cached(INSERT_SQL)?;
        for sample in samples {
            let ts = sample.ts_ms();
            if ts >= 0
                && insert.execute(params![
                    device_id,
                    S::KIND,
                    ts,
                    serde_json::to_string(sample)?
                ])? == 1
            {
                inserted += 1;
                let hour = ts / HOUR_MS * HOUR_MS;
                hours.extend([hour, hour + HOUR_MS]);
            }
        }
        let mut hour_rows = tx.prepare_cached(HOUR_SQL)?;
        let mut before_row = tx.prepare_cached(BEFORE_SQL)?;
        let mut rollup = tx.prepare_cached(ROLLUP_SQL)?;
        for &hour in &hours {
            let raw = hour_rows
                .query_map(params![device_id, S::KIND, hour, hour + HOUR_MS], |r| {
                    decode::<S>(r.get(0)?)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if raw.is_empty() {
                continue;
            }
            let before = before_row
                .query_row(params![device_id, S::KIND, hour], |r| {
                    decode::<S>(r.get(0)?)
                })
                .optional()?;
            let point = S::hour(&raw, before.as_ref(), hour);
            rollup.execute(params![
                device_id,
                S::KIND,
                hour,
                raw.len() as i64,
                serde_json::to_string(&point)?
            ])?;
        }
    }
    tx.commit()?;
    Ok(inserted)
}

pub const LOAD_SQL: &str =
    "SELECT device_id, series, point FROM series_samples WHERE ts_ms>=?1 ORDER BY ts_ms";

/// Every stored sample since `since`, oldest first, for reloading the in-memory
/// charts after a restart: (device, series, sample JSON).
pub fn load(db: &Connection, since: i64) -> Result<Vec<(String, String, String)>> {
    Ok(db
        .prepare(LOAD_SQL)?
        .query_map([since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub const HOURLY_SQL: &str = "SELECT point FROM series_rollup_hourly WHERE device_id=?1 AND series=?2 AND ts_ms>=?3 AND ts_ms<=?4 ORDER BY ts_ms LIMIT 744";

/// One point per stored hour from the hour containing `since` through `now`.
pub fn hourly<S: Series>(
    db: &Connection,
    device_id: &str,
    since: i64,
    now: i64,
) -> Result<Vec<S::Point>> {
    debug_assert!(HOURLY_SQL.ends_with(&HOURLY_LIMIT.to_string()));
    Ok(db
        .prepare_cached(HOURLY_SQL)?
        .query_map(
            params![device_id, S::KIND, since / HOUR_MS * HOUR_MS, now],
            |r| decode::<S::Point>(r.get(0)?),
        )?
        .collect::<rusqlite::Result<_>>()?)
}

/// A device's stored series for a history response.
#[derive(Default)]
pub struct Stored {
    /// The oldest stored hour per series.
    pub since: Vec<(String, i64)>,
    pub monitoring: Vec<crate::host::MonitoringPoint>,
    pub kvm: Vec<crate::kvm::KvmPoint>,
    pub platform: Vec<crate::platform::PlatformPoint>,
    pub macos: Vec<crate::macos::MacPoint>,
}

/// The device's oldest stored hour per series and, for `hourly = Some((since, now))`,
/// the hourly points of each series it has: one statement, plus one per series.
pub fn stored(db: &Connection, device_id: &str, hourly: Option<(i64, i64)>) -> Result<Stored> {
    let mut out = Stored {
        since: since(db, device_id)?,
        ..Default::default()
    };
    if let Some((from, to)) = hourly {
        for (kind, _) in &out.since {
            match kind.as_str() {
                "monitoring" => {
                    out.monitoring =
                        self::hourly::<crate::host::MonitoringSample>(db, device_id, from, to)?
                }
                "kvm" => out.kvm = self::hourly::<crate::kvm::KvmPoint>(db, device_id, from, to)?,
                "platform" => {
                    out.platform = self::hourly::<crate::platform::Raw>(db, device_id, from, to)?
                }
                "macos" => {
                    out.macos = self::hourly::<crate::macos::MacPoint>(db, device_id, from, to)?
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

pub const SINCE_SQL: &str = "SELECT r.series, MIN(r.ts_ms), (SELECT MIN(s.ts_ms) FROM series_samples s WHERE s.device_id=r.device_id AND s.series=r.series) FROM series_rollup_hourly r WHERE r.device_id=?1 GROUP BY r.series";

/// How far back each of the device's series reaches: its oldest raw sample while that
/// sample's hour is the oldest stored hour, else (raw rows past 7 days are gone) the
/// oldest stored hour.
pub fn since(db: &Connection, device_id: &str) -> Result<Vec<(String, i64)>> {
    Ok(db
        .prepare_cached(SINCE_SQL)?
        .query_map([device_id], |r| {
            let (hour, raw): (i64, Option<i64>) = (r.get(1)?, r.get(2)?);
            let exact = raw.filter(|raw| raw / HOUR_MS * HOUR_MS == hour);
            Ok((r.get(0)?, exact.unwrap_or(hour)))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Deletes raw samples older than 7 days whose hour has a committed rollup, at most
/// 1000 per call. Returns how many were deleted.
pub fn retain(db: &mut Connection, now: i64) -> Result<usize> {
    let tx = db.transaction()?;
    let count = tx.execute(
        "DELETE FROM series_samples WHERE (device_id, series, ts_ms) IN (SELECT device_id, series, ts_ms FROM series_samples WHERE ts_ms<?1 ORDER BY ts_ms LIMIT ?2) AND EXISTS(SELECT 1 FROM series_rollup_hourly r WHERE r.device_id=series_samples.device_id AND r.series=series_samples.series AND r.ts_ms=series_samples.ts_ms/3600000*3600000)",
        params![(now - RETAIN_MS).max(0), RETAIN_BATCH],
    )?;
    tx.commit()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_db::explain::{self, Exception, RequiredSearch};
    use serde::Deserialize;

    /// A counter series like the platform's: the hour point is the increase over the hour.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct Counter {
        ts_ms: i64,
        total: i64,
    }
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct Increase {
        ts_ms: i64,
        increase: i64,
    }
    impl Series for Counter {
        const KIND: &'static str = "platform";
        type Point = Increase;
        fn ts_ms(&self) -> i64 {
            self.ts_ms
        }
        fn hour(samples: &[Self], before: Option<&Self>, hour_ms: i64) -> Increase {
            let first = before.unwrap_or(&samples[0]).total;
            Increase {
                ts_ms: hour_ms,
                increase: samples.last().unwrap().total - first,
            }
        }
    }

    fn db() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        initialize(&mut db).unwrap();
        db
    }

    fn at(ts_ms: i64, total: i64) -> Counter {
        Counter { ts_ms, total }
    }

    #[test]
    fn migration_is_strict_and_rejects_bad_rows() {
        let mut db = db();
        initialize(&mut db).unwrap();
        for table in ["series_samples", "series_rollup_hourly"] {
            let sql: String = db
                .query_row(
                    "SELECT sql FROM sqlite_schema WHERE name=?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(sql.trim_end().ends_with("STRICT"), "{table}");
        }
        for bad in [
            "INSERT INTO series_samples VALUES('factory-kvm','cpu',1,'{}')",
            "INSERT INTO series_samples VALUES('factory-kvm','kvm',1,'[1]')",
            "INSERT INTO series_samples VALUES('','kvm',1,'{}')",
            "INSERT INTO series_rollup_hourly VALUES('factory-kvm','kvm',1,1,'{}')",
            "INSERT INTO series_rollup_hourly VALUES('factory-kvm','kvm',0,0,'{}')",
        ] {
            assert!(db.execute(bad, []).is_err(), "{bad}");
        }
    }

    #[test]
    fn hours_roll_up_with_the_sample_before_and_late_rows_recompute_the_next_hour() {
        let mut db = db();
        // Hour 0: 10 -> 12. Hour 1: 15 -> 20, so its increase counts from 12.
        let first = [
            at(1_000, 10),
            at(HOUR_MS - 100, 12),
            at(HOUR_MS + 5, 15),
            at(2 * HOUR_MS - 5, 20),
        ];
        assert_eq!(record(&mut db, "factory-console", &first).unwrap(), 4);
        // A retry stores nothing new and changes no rollup.
        assert_eq!(record(&mut db, "factory-console", &first).unwrap(), 0);
        let increases = |db: &Connection| -> Vec<(i64, i64)> {
            hourly::<Counter>(db, "factory-console", 0, 3 * HOUR_MS)
                .unwrap()
                .into_iter()
                .map(|p| (p.ts_ms, p.increase))
                .collect()
        };
        assert_eq!(increases(&db), vec![(0, 2), (HOUR_MS, 8)]);
        // A late sample at the end of hour 0 also moves hour 1's starting point.
        assert_eq!(
            record(&mut db, "factory-console", &[at(HOUR_MS - 50, 14)]).unwrap(),
            1
        );
        assert_eq!(increases(&db), vec![(0, 4), (HOUR_MS, 6)]);
        let count: i64 = db
            .query_row(
                "SELECT sample_count FROM series_rollup_hourly WHERE ts_ms=0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 3);
        // Other devices and series stay apart.
        assert!(
            hourly::<Counter>(&db, "factory-mac", 0, 3 * HOUR_MS)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            since(&db, "factory-console").unwrap(),
            vec![("platform".to_string(), 1_000)]
        );
        // Once the oldest hour's raw rows are gone, the hour is as far back as it goes.
        db.execute("DELETE FROM series_samples WHERE ts_ms<?1", [HOUR_MS])
            .unwrap();
        assert_eq!(
            since(&db, "factory-console").unwrap(),
            vec![("platform".to_string(), 0)]
        );
        let loaded = load(&db, HOUR_MS).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].1, "platform");
        assert_eq!(
            serde_json::from_str::<Counter>(&loaded[0].2).unwrap(),
            at(HOUR_MS + 5, 15)
        );
    }

    #[test]
    fn monitoring_samples_round_trip_through_record_and_reload() {
        use crate::host::{MonitoringPoint, MonitoringSample};
        let sample = |ts_ms: i64, cpu: f64| MonitoringSample {
            point: MonitoringPoint {
                ts_ms,
                cpu_some_avg10: Some(cpu),
                memory_some_avg10: Some(0.25),
                memory_full_avg10: None,
                io_some_avg10: Some(1.5),
                io_full_avg10: Some(0.0),
                journal_errors: Some(3),
                journal_errors_per_min: Some(6.0),
                ollama_latency_ms: Some(12.5),
                ollama_ok: Some(true),
                amp_runner: None,
            },
            span_ms: 30_000,
        };
        let mut db = db();
        // Two samples in one hour: the rollup decodes both stored rows.
        let samples = [sample(1_000, 2.5), sample(31_000, 4.5)];
        assert_eq!(record(&mut db, "factory-gpu", &samples).unwrap(), 2);
        let hours = hourly::<MonitoringSample>(&db, "factory-gpu", 0, HOUR_MS).unwrap();
        assert_eq!(hours.len(), 1);
        assert_eq!(hours[0].cpu_some_avg10, Some(3.5));
        // A restart reloads the raw samples exactly.
        let loaded: Vec<MonitoringSample> = load(&db, 0)
            .unwrap()
            .into_iter()
            .map(|(_, _, point)| serde_json::from_str(&point).unwrap())
            .collect();
        assert_eq!(loaded, samples);
        // The flat row the first S7 build wrote (its point's fields beside span_ms), as
        // factory-api failed to read it on factory-gpu, still reads.
        let flat = r#"{"ts_ms":1798781790000,"cpu_some_avg10":0.42,"memory_some_avg10":0.0,"memory_full_avg10":0.0,"io_some_avg10":1.27,"io_full_avg10":0.93,"journal_errors":0,"journal_errors_per_min":0.0,"ollama_latency_ms":3.841,"ollama_ok":true,"amp_runner":"idle","span_ms":30000}"#;
        let old: MonitoringSample = serde_json::from_str(flat).unwrap();
        assert_eq!((old.point.ts_ms, old.span_ms), (1_798_781_790_000, 30_000));
        assert_eq!(old.point.io_full_avg10, Some(0.93));
        assert_eq!(old.point.ollama_latency_ms, Some(3.841));
        db.execute(
            "INSERT INTO series_samples VALUES('factory-gpu','monitoring',?1,?2)",
            params![HOUR_MS + 1_000, flat],
        )
        .unwrap();
        // A new sample in that hour rolls it up with the flat row.
        let next = sample(HOUR_MS + 31_000, 1.0);
        assert_eq!(record(&mut db, "factory-gpu", &[next]).unwrap(), 1);
        let hours = hourly::<MonitoringSample>(&db, "factory-gpu", 0, 2 * HOUR_MS).unwrap();
        assert_eq!(hours.len(), 2);
        assert_eq!(hours[1].cpu_some_avg10, Some(0.71));
    }

    #[test]
    fn retention_keeps_unrolled_hours_and_is_bounded() {
        let mut db = db();
        record(&mut db, "factory-kvm", &[at(1_000, 1), at(HOUR_MS + 1, 2)]).unwrap();
        db.execute("DELETE FROM series_rollup_hourly WHERE ts_ms=?1", [HOUR_MS])
            .unwrap();
        assert_eq!(retain(&mut db, 2 * HOUR_MS).unwrap(), 0);
        assert_eq!(retain(&mut db, RETAIN_MS + 2 * HOUR_MS).unwrap(), 1);
        let left: i64 = db
            .query_row("SELECT COUNT(*) FROM series_samples", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1);
        db.execute_batch("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<1499) INSERT INTO series_samples SELECT 'factory-mac', 'macos', 10*3600000 + x, '{}' FROM n; INSERT INTO series_rollup_hourly VALUES('factory-mac','macos',36000000,1,'{}');").unwrap();
        let now = 10 * HOUR_MS + RETAIN_MS + 2_000;
        // The unrolled factory-kvm sample takes one slot of each batch and stays.
        assert_eq!(retain(&mut db, now).unwrap(), 999);
        assert_eq!(retain(&mut db, now).unwrap(), 501);
        assert_eq!(retain(&mut db, now).unwrap(), 0);
        // The rollups stay.
        assert_eq!(
            hourly::<Counter>(&db, "factory-kvm", 0, now).unwrap().len(),
            1
        );
    }

    #[test]
    fn query_plans_use_indexes() {
        let db = db();
        db.execute_batch("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<5000) INSERT INTO series_samples SELECT CASE x%3 WHEN 0 THEN 'factory-kvm' WHEN 1 THEN 'factory-mac' ELSE 'factory-console' END, CASE x%3 WHEN 0 THEN 'kvm' WHEN 1 THEN 'macos' ELSE 'platform' END, x*60000, '{}' FROM n; INSERT INTO series_rollup_hourly SELECT device_id, series, ts_ms/3600000*3600000, COUNT(*), '{}' FROM series_samples GROUP BY 1,2,3; ANALYZE;").unwrap();
        let value = |v: &str| rusqlite::types::Value::from(v.to_string());
        let number = rusqlite::types::Value::from;
        let cases: Vec<(&str, Vec<rusqlite::types::Value>, &str, Vec<Exception>)> = vec![
            (
                HOUR_SQL,
                vec![
                    value("factory-kvm"),
                    value("kvm"),
                    number(0),
                    number(HOUR_MS),
                ],
                "series_samples",
                vec![],
            ),
            (
                BEFORE_SQL,
                vec![value("factory-kvm"), value("kvm"), number(HOUR_MS)],
                "series_samples",
                vec![],
            ),
            (
                HOURLY_SQL,
                vec![
                    value("factory-kvm"),
                    value("kvm"),
                    number(0),
                    number(30 * DAY_MS),
                ],
                "series_rollup_hourly",
                vec![],
            ),
            (
                SINCE_SQL,
                vec![value("factory-kvm")],
                // Aliased: r is series_rollup_hourly, s the correlated series_samples.
                "r",
                vec![],
            ),
            (LOAD_SQL, vec![number(DAY_MS)], "series_samples", vec![]),
        ];
        for (sql, args, table, exceptions) in cases {
            let plan = explain::query_plan(&db, sql, rusqlite::params_from_iter(args)).unwrap();
            explain::validate(&plan, &[RequiredSearch { table, index: None }], &exceptions)
                .unwrap_or_else(|e| panic!("{sql}: {e}: {plan:?}"));
        }
    }
}
