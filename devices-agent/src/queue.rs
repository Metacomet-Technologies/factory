//! Durable local sample queue (docs/devices-ingest.md, "Agent queue").
//!
//! Every sample is written here before it is sent. A sample stays `unsynced` until
//! factory-api answers for it, so a failed send or an agent restart loses nothing.
//! Synced samples stay 24 h for local checks and for reading while the factory is
//! down; unsynced ones stay 7 days or until the size cap, oldest evicted first.
use anyhow::{Context, Result, ensure};
use factory_api::devices_ingest::DeviceSampleV1;
use factory_db::migrations::{Migration, run};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// 7 days unsent plus 24 h synced at about 7 KiB per console sample is about 330 MiB.
pub const DEFAULT_MAX_BYTES: u64 = 384 * 1024 * 1024;
pub const SYNCED_RETENTION_MS: i64 = 24 * 3_600_000;
pub const UNSYNCED_RETENTION_MS: i64 = 7 * 24 * 3_600_000;
/// Rows removed per retention statement, so one pass never holds a long write.
const DELETE_BATCH: i64 = 500;
/// Rows removed per size-cap step; small, so the cap removes little more than needed.
const EVICT_BATCH: i64 = 64;

const SCHEMA: &str = "CREATE TABLE samples (
    id INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL CHECK(seq >= 1),
    observed_at_ms INTEGER NOT NULL,
    boot_id TEXT,
    synced_at_ms INTEGER,
    body TEXT NOT NULL,
    UNIQUE(session_id, seq)
) STRICT;
CREATE INDEX samples_sync ON samples(synced_at_ms, id);
CREATE INDEX samples_observed ON samples(observed_at_ms);";

const PUSH_SQL: &str =
    "INSERT INTO samples(session_id,seq,observed_at_ms,boot_id,body) VALUES(?1,?2,?3,?4,?5)";
pub(crate) const UNSYNCED_SQL: &str =
    "SELECT id,seq,observed_at_ms,body FROM samples WHERE id=?1 AND synced_at_ms IS NULL";
pub(crate) const BACKLOG_SQL: &str = "SELECT id,seq,observed_at_ms,body FROM samples WHERE synced_at_ms IS NULL ORDER BY id LIMIT ?1";
const SYNCED_SQL: &str = "UPDATE samples SET synced_at_ms=?2 WHERE id=?1 AND synced_at_ms IS NULL";
pub(crate) const EXPIRE_SQL: &str = "DELETE FROM samples WHERE id IN (SELECT id FROM samples WHERE observed_at_ms<?1 AND (synced_at_ms IS NOT NULL OR observed_at_ms<?2) LIMIT ?3)";
pub(crate) const EVICT_UNSYNCED_SQL: &str = "DELETE FROM samples WHERE id IN (SELECT id FROM samples WHERE synced_at_ms IS NULL ORDER BY id LIMIT ?1)";
pub(crate) const EVICT_SYNCED_SQL: &str =
    "DELETE FROM samples WHERE id IN (SELECT id FROM samples ORDER BY id LIMIT ?1)";
pub(crate) const STATUS_SQL: &str =
    "SELECT COUNT(*),MIN(observed_at_ms) FROM samples WHERE synced_at_ms IS NULL";
/// Synced count, unsynced count, then the backlog without row ?1 and its oldest time.
pub(crate) const REPORT_SQL: &str = "SELECT (SELECT COUNT(*) FROM samples WHERE synced_at_ms IS NOT NULL),(SELECT COUNT(*) FROM samples WHERE synced_at_ms IS NULL),COUNT(*),MIN(observed_at_ms) FROM samples WHERE synced_at_ms IS NULL AND id<>?1";
pub(crate) const UNSYNCED_COUNT_SQL: &str =
    "SELECT COUNT(*) FROM samples WHERE synced_at_ms IS NULL";

/// One queued sample: its row, identity and request body as stored.
#[derive(Debug, Clone)]
pub struct Queued {
    pub id: i64,
    pub seq: i64,
    pub observed_at_ms: i64,
    pub body: String,
}

impl Queued {
    /// The body for this attempt: only `sent_at_ms` changes between retries. None
    /// when the stored text is not a JSON object (a damaged file).
    pub fn body_at(&self, sent_at_ms: i64) -> Option<serde_json::Value> {
        let mut value: serde_json::Value = serde_json::from_str(&self.body).ok()?;
        value.as_object_mut()?.insert(
            "sent_at_ms".into(),
            sent_at_ms.max(self.observed_at_ms).into(),
        );
        Some(value)
    }
}

/// What one retention pass removed, and the file afterwards.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Retention {
    /// Synced older than 24 h, or unsynced older than 7 days.
    pub expired: u64,
    /// Unsynced (then synced) removed to get under the size cap, oldest first.
    pub evicted: u64,
    /// Of `expired`, the unsynced ones: lost without being sent.
    pub expired_unsynced: u64,
    /// Of `evicted`, the unsynced ones: lost without being sent.
    pub evicted_unsynced: u64,
    pub used_bytes: u64,
    pub file_bytes: u64,
}

/// The queue as an upload reports it (docs/devices-ingest.md, "Queue report").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Unsynced rows other than the one being sent.
    pub backlog: u64,
    /// The oldest of them.
    pub oldest_observed_ms: Option<i64>,
    /// Every row, synced or not.
    pub stored: u64,
    pub used_bytes: u64,
    pub max_bytes: u64,
}

pub struct Queue {
    db: Connection,
    max_bytes: u64,
}

fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Queued> {
    Ok(Queued {
        id: row.get(0)?,
        seq: row.get(1)?,
        observed_at_ms: row.get(2)?,
        body: row.get(3)?,
    })
}

impl Queue {
    /// Open or create the queue file. Page size and `auto_vacuum=INCREMENTAL` have to
    /// be set before the first table exists; the shared settings then switch to WAL.
    pub fn open(path: &Path, max_bytes: u64) -> Result<Self> {
        ensure!(max_bytes > 0, "queue size cap must be positive");
        let mut db = Connection::open(path)
            .with_context(|| format!("cannot open queue {}", path.display()))?;
        // A ~5 KiB sample overflows a 4 KiB page and wastes half of a second one;
        // 16 KiB pages hold three. Both settings apply only to a new file.
        db.pragma_update(None, "page_size", 16384)?;
        db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        factory_db::settings::apply(&db, false, 2048)?;
        run(
            &mut db,
            &[Migration {
                version: 1,
                sql: SCHEMA,
                checksum: 0x32bc4fd9833e2352,
            }],
            None,
            |_, _| Ok(()),
            |_, _| Ok(()),
        )?;
        let mode: i64 = db.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
        ensure!(
            mode == 2,
            "queue auto_vacuum is {mode}, expected incremental"
        );
        Ok(Self { db, max_bytes })
    }

    /// Write a sample before any send. Returns its row id.
    pub fn push(&mut self, sample: &DeviceSampleV1) -> Result<i64> {
        let body = serde_json::to_string(sample)?;
        self.db.prepare_cached(PUSH_SQL)?.execute(params![
            sample.session_id,
            sample.seq,
            sample.observed_at_ms,
            sample.identity.boot_id,
            body
        ])?;
        Ok(self.db.last_insert_rowid())
    }

    /// Row `id`, if it is still unsynced.
    pub fn unsynced(&self, id: i64) -> Result<Option<Queued>> {
        Ok(self
            .db
            .prepare_cached(UNSYNCED_SQL)?
            .query_row([id], read)
            .optional()?)
    }

    /// Up to `limit` unsynced samples, oldest first.
    pub fn backlog(&self, limit: usize) -> Result<Vec<Queued>> {
        Ok(self
            .db
            .prepare_cached(BACKLOG_SQL)?
            .query_map([limit as i64], read)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// factory-api answered for these rows; none is sent again.
    pub fn synced(&mut self, ids: &[i64], now: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        {
            let mut statement = tx.prepare_cached(SYNCED_SQL)?;
            for id in ids {
                statement.execute(params![id, now])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Unsynced count and the oldest unsynced `observed_at_ms`.
    pub fn status(&self) -> Result<(u64, Option<i64>)> {
        let (count, oldest): (i64, Option<i64>) = self
            .db
            .prepare_cached(STATUS_SQL)?
            .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok((count as u64, oldest))
    }

    /// The queue while row `sending` is being sent: that row is not backlog.
    pub fn report(&self, sending: i64) -> Result<Report> {
        let (synced, unsynced, backlog, oldest): (i64, i64, i64, Option<i64>) = self
            .db
            .prepare_cached(REPORT_SQL)?
            .query_row([sending], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
        Ok(Report {
            backlog: backlog as u64,
            oldest_observed_ms: oldest,
            stored: (synced + unsynced) as u64,
            used_bytes: self.pages()?.0,
            max_bytes: self.max_bytes,
        })
    }

    fn unsynced_count(&self) -> Result<u64> {
        let count: i64 = self
            .db
            .prepare_cached(UNSYNCED_COUNT_SQL)?
            .query_row([], |row| row.get(0))?;
        Ok(count as u64)
    }

    /// Bytes in use by rows and indexes, and the main file's size.
    fn pages(&self) -> Result<(u64, u64)> {
        let pragma = |name: &str| -> Result<u64> {
            Ok(self
                .db
                .pragma_query_value(None, name, |r| r.get::<_, i64>(0))? as u64)
        };
        let (size, count) = (pragma("page_size")?, pragma("page_count")?);
        let free = pragma("freelist_count")?;
        Ok(((count - free) * size, count * size))
    }

    /// Delete expired rows, evict oldest unsynced (then synced) rows while the live
    /// data exceeds the cap, then return freed pages to the filesystem: incremental
    /// vacuum moves them to the end of the file and the WAL checkpoint truncates it.
    pub fn retain(&mut self, now: i64) -> Result<Retention> {
        let mut out = Retention::default();
        let unsynced = self.unsynced_count()?;
        loop {
            let removed = self.db.prepare_cached(EXPIRE_SQL)?.execute(params![
                now - SYNCED_RETENTION_MS,
                now - UNSYNCED_RETENTION_MS,
                DELETE_BATCH
            ])?;
            out.expired += removed as u64;
            if removed < DELETE_BATCH as usize {
                break;
            }
        }
        if out.expired > 0 {
            // Only this connection writes, so the difference is what expiry took.
            out.expired_unsynced = unsynced.saturating_sub(self.unsynced_count()?);
        }
        while self.pages()?.0 > self.max_bytes {
            let mut removed = self
                .db
                .prepare_cached(EVICT_UNSYNCED_SQL)?
                .execute([EVICT_BATCH])?;
            out.evicted_unsynced += removed as u64;
            if removed == 0 {
                removed = self
                    .db
                    .prepare_cached(EVICT_SYNCED_SQL)?
                    .execute([EVICT_BATCH])?;
            }
            if removed == 0 {
                break;
            }
            out.evicted += removed as u64;
        }
        // Each step frees one page, so step until it is done.
        let mut vacuum = self.db.prepare("PRAGMA incremental_vacuum")?;
        let mut steps = vacuum.query([])?;
        while steps.next()?.is_some() {}
        drop(steps);
        drop(vacuum);
        self.db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        (out.used_bytes, out.file_bytes) = self.pages()?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Collector, Sources};
    use factory_db::explain::{self, Exception, ExceptionKind, RequiredSearch};
    use std::time::Duration;

    const HOUR: i64 = 3_600_000;
    const NOW: i64 = 1_800_000_000_000;

    fn template() -> DeviceSampleV1 {
        let root = tempfile::tempdir().unwrap();
        let sources = Sources {
            root: root.path().into(),
            clock: || Some(true),
            probe_timeout: Duration::from_millis(100),
            units: |_| Ok(vec![]),
            mac: None,
        };
        Collector::new(sources, "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b".into()).sample(NOW)
    }

    fn at(template: &DeviceSampleV1, seq: i64, observed: i64) -> DeviceSampleV1 {
        let mut sample: DeviceSampleV1 =
            serde_json::from_value(serde_json::to_value(template).unwrap()).unwrap();
        sample.seq = seq;
        sample.observed_at_ms = observed;
        sample.sent_at_ms = observed;
        sample
    }

    /// Queue `count` samples from `seq` on, one second apart from `observed`; synced if asked.
    fn fill(
        queue: &mut Queue,
        t: &DeviceSampleV1,
        seq: i64,
        count: i64,
        observed: i64,
        synced: bool,
    ) {
        let ids: Vec<i64> = (0..count)
            .map(|i| queue.push(&at(t, seq + i, observed + i * 1000)).unwrap())
            .collect();
        if synced {
            queue.synced(&ids, NOW).unwrap();
        }
    }

    fn seqs(queue: &Queue, synced: bool) -> Vec<i64> {
        let sql = format!(
            "SELECT seq FROM samples WHERE synced_at_ms IS {}NULL ORDER BY id",
            if synced { "NOT " } else { "" }
        );
        queue
            .db
            .prepare(&sql)
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn survives_reopen_in_order_with_incremental_vacuum_and_wal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.db");
        let t = template();
        let ids = {
            let mut queue = Queue::open(&path, DEFAULT_MAX_BYTES).unwrap();
            let ids: Vec<i64> = (1..=3)
                .map(|seq| queue.push(&at(&t, seq, NOW + seq)).unwrap())
                .collect();
            queue.synced(&ids[..1], NOW).unwrap();
            // A sample is queued once: the same (session, seq) is refused.
            assert!(queue.push(&at(&t, 2, NOW + 2)).is_err());
            ids
        };
        let queue = Queue::open(&path, DEFAULT_MAX_BYTES).unwrap();
        assert_eq!(queue.unsynced(ids[2]).unwrap().unwrap().seq, 3);
        assert!(queue.unsynced(ids[0]).unwrap().is_none());
        let backlog: Vec<i64> = queue.backlog(10).unwrap().iter().map(|q| q.seq).collect();
        assert_eq!(backlog, [2, 3]);
        assert_eq!(queue.status().unwrap(), (2, Some(NOW + 2)));
        // While seq 3 is sent, only seq 2 is backlog; seq 1 is synced but still stored.
        let report = queue.report(ids[2]).unwrap();
        assert_eq!(
            (
                report.backlog,
                report.oldest_observed_ms,
                report.stored,
                report.max_bytes
            ),
            (1, Some(NOW + 2), 3, DEFAULT_MAX_BYTES)
        );
        assert!(report.used_bytes > 0 && report.used_bytes < DEFAULT_MAX_BYTES);
        let report = queue.report(ids[1]).unwrap();
        assert_eq!(
            (report.backlog, report.oldest_observed_ms),
            (1, Some(NOW + 3))
        );
        let pragma = |name| -> String {
            queue
                .db
                .pragma_query_value(None, name, |r| r.get::<_, rusqlite::types::Value>(0))
                .map(|v| format!("{v:?}"))
                .unwrap()
        };
        assert_eq!(pragma("auto_vacuum"), "Integer(2)");
        assert_eq!(pragma("page_size"), "Integer(16384)");
        assert_eq!(pragma("journal_mode"), "Text(\"wal\")");
        // The stored body is the sample; only sent_at_ms changes per attempt.
        let body = queue
            .unsynced(ids[2])
            .unwrap()
            .unwrap()
            .body_at(NOW + 99)
            .unwrap();
        assert_eq!(body["sent_at_ms"], NOW + 99);
        assert_eq!(body["observed_at_ms"], NOW + 3);
        assert_eq!(body["identity"], serde_json::to_value(&t.identity).unwrap());
    }

    #[test]
    fn retention_keeps_24h_synced_and_7d_unsynced_and_the_file_shrinks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.db");
        let mut queue = Queue::open(&path, DEFAULT_MAX_BYTES).unwrap();
        let t = template();
        // Synced: 1500 just past 24 h (go), 10 just inside (stay).
        fill(&mut queue, &t, 1, 1500, NOW - 26 * HOUR, true);
        fill(&mut queue, &t, 2001, 10, NOW - 23 * HOUR, true);
        // Unsynced: 10 just past 7 days (go), 10 at 6 days (stay).
        fill(
            &mut queue,
            &t,
            3001,
            10,
            NOW - 7 * 24 * HOUR - 60_000,
            false,
        );
        fill(&mut queue, &t, 4001, 10, NOW - 6 * 24 * HOUR, false);
        // Boundaries: exactly 24 h synced and exactly 7 days unsynced stay.
        let edge = queue
            .push(&at(&t, 5001, NOW - SYNCED_RETENTION_MS))
            .unwrap();
        queue.synced(&[edge], NOW).unwrap();
        queue
            .push(&at(&t, 5002, NOW - UNSYNCED_RETENTION_MS))
            .unwrap();
        queue
            .db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
        let before = std::fs::metadata(&path).unwrap().len();

        let done = queue.retain(NOW).unwrap();
        assert_eq!((done.expired, done.evicted), (1510, 0));
        assert_eq!(
            (done.expired_unsynced, done.evicted_unsynced),
            (10, 0),
            "only the unsent ones past 7 days were lost"
        );
        let mut synced: Vec<i64> = (2001..=2010).collect();
        synced.push(5001);
        assert_eq!(seqs(&queue, true), synced);
        let mut unsynced: Vec<i64> = (4001..=4010).collect();
        unsynced.push(5002);
        assert_eq!(seqs(&queue, false), unsynced);
        let after = std::fs::metadata(&path).unwrap().len();
        assert!(
            after * 10 < before,
            "file shrank from {before} to {after} bytes"
        );
        assert_eq!(done.file_bytes, after);
        let wal = std::fs::metadata(dir.path().join("queue.db-wal")).map_or(0, |m| m.len());
        assert_eq!(wal, 0, "checkpoint truncated the WAL");
        // A second pass finds nothing.
        assert_eq!(queue.retain(NOW).unwrap().expired, 0);
    }

    #[test]
    fn size_cap_evicts_oldest_unsynced_first_then_synced() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::open(&dir.path().join("queue.db"), DEFAULT_MAX_BYTES).unwrap();
        let t = template();
        fill(&mut queue, &t, 1, 100, NOW - HOUR, true);
        fill(&mut queue, &t, 101, 300, NOW - HOUR + 200_000, false);
        let full = queue.retain(NOW).unwrap().used_bytes;

        // Room for about 60% of the rows: only the oldest unsynced go.
        queue.max_bytes = full * 6 / 10;
        let done = queue.retain(NOW).unwrap();
        assert!(
            done.evicted > 0 && done.used_bytes <= queue.max_bytes,
            "{done:?}"
        );
        assert_eq!(seqs(&queue, true), (1..=100).collect::<Vec<_>>());
        let left = seqs(&queue, false);
        assert!(left.len() < 300 && left.len() > 100, "{}", left.len());
        let first = 401 - left.len() as i64;
        assert_eq!(left, (first..=400).collect::<Vec<_>>(), "the newest stay");
        assert_eq!(done.evicted, 300 - left.len() as u64);
        assert_eq!(done.evicted_unsynced, done.evicted);

        // Below what synced rows and the fixed pages need: every unsynced goes, then the
        // oldest synced.
        queue.max_bytes = full / 4;
        let done = queue.retain(NOW).unwrap();
        assert!(done.used_bytes <= queue.max_bytes, "{done:?}");
        assert_eq!(done.evicted_unsynced, left.len() as u64, "{done:?}");
        assert!(done.evicted > done.evicted_unsynced, "synced went too");
        assert!(seqs(&queue, false).is_empty());
        let synced = seqs(&queue, true);
        assert!(
            !synced.is_empty() && synced.len() < 100,
            "{synced:?} {done:?} full {full}"
        );
        assert_eq!(*synced.last().unwrap(), 100, "the newest synced stay");
    }

    #[test]
    fn queue_queries_use_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::open(&dir.path().join("queue.db"), DEFAULT_MAX_BYTES).unwrap();
        let t = template();
        // As retention finds it every 5 min: a few rows just expired, the rest recent.
        fill(&mut queue, &t, 1, 20, NOW - 25 * HOUR, true);
        fill(&mut queue, &t, 21, 430, NOW - 20 * HOUR, true);
        fill(&mut queue, &t, 451, 50, NOW - HOUR, false);
        queue.db.execute_batch("ANALYZE").unwrap();
        type Case<'a> = (&'a str, Vec<i64>, &'a str, Vec<Exception<'a>>);
        let walk = |reason| {
            vec![Exception {
                kind: ExceptionKind::BoundedRowidWalk,
                table: "samples",
                reason,
            }]
        };
        let cases: Vec<Case> = vec![
            (UNSYNCED_SQL, vec![450], "samples", vec![]),
            (BACKLOG_SQL, vec![100], "samples", vec![]),
            (STATUS_SQL, vec![], "samples", vec![]),
            (REPORT_SQL, vec![500], "samples", vec![]),
            (UNSYNCED_COUNT_SQL, vec![], "samples", vec![]),
            (
                EXPIRE_SQL,
                vec![NOW - 24 * HOUR, NOW - 7 * 24 * HOUR, 500],
                "samples",
                vec![],
            ),
            (EVICT_UNSYNCED_SQL, vec![64], "samples", vec![]),
            (
                EVICT_SYNCED_SQL,
                vec![64],
                "samples",
                walk("only when no unsynced row is left: the oldest 64 rows in rowid order"),
            ),
        ];
        for (sql, args, table, exceptions) in cases {
            let plan =
                explain::query_plan(&queue.db, sql, rusqlite::params_from_iter(args)).unwrap();
            explain::validate(&plan, &[RequiredSearch { table, index: None }], &exceptions)
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
    }
}
