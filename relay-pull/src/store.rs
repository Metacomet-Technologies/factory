//! The local copy: events keyed by relay id, downloaded media, the pull
//! cursor (the highest ingested relay id) and the dispatch queue rows created
//! with each new event. One writer, readers for the API.
use crate::media::Downloaded;
use anyhow::{Context, Result, bail, ensure};
use factory_db::{
    Pool, Scope,
    migrations::{self, Migration},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{collections::HashMap, path::PathBuf};

pub const MIGRATIONS: [Migration<'static>; 2] = [
    Migration {
        version: 1,
        sql: include_str!("../migrations/001.sql"),
        checksum: 0xabb90688d444fa1c,
    },
    Migration {
        version: 2,
        sql: include_str!("../migrations/002.sql"),
        checksum: 0x14fcf6a80096e36f,
    },
];
const LATEST: u32 = MIGRATIONS[MIGRATIONS.len() - 1].version;

/// The schema's limit on stored error text.
pub const MAX_ERROR_CHARS: usize = 2048;

pub fn clip(text: &str) -> String {
    text.chars().take(MAX_ERROR_CHARS).collect()
}

/// One relay event, exactly the relay's wire shape. The local API returns the
/// same shape, with `acked_at_ms` meaning when this daemon acked it and
/// `media_error` also set when this daemon gave up on the event's media.
#[derive(Debug, Deserialize, Serialize)]
pub struct Event {
    pub id: i64,
    pub source: String,
    pub event_type: String,
    pub received_at_ms: i64,
    /// Kept byte for byte as the relay sent it.
    pub payload: Box<RawValue>,
    pub r2_keys: Vec<String>,
    pub acked_at_ms: Option<i64>,
    #[serde(default)]
    pub external_id: Option<String>,
    #[serde(default)]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub media_error: Option<String>,
}

const MEDIA_UPSERT: &str = "INSERT INTO media(key,relay_event_id,path,size,sha256,content_type,etag,downloaded_at_ms) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(key) DO UPDATE SET path=excluded.path,size=excluded.size,sha256=excluded.sha256,content_type=excluded.content_type,etag=excluded.etag,downloaded_at_ms=excluded.downloaded_at_ms";

pub(crate) const EVENT_COLUMNS: &str = "relay_id,source,event_type,received_at_ms,payload_json,r2_keys_json,relay_acked_at_ms,external_id,dedup_key,media_error";

/// What `commit` did with one page event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Inserted,
    /// The relay id was already stored (a refetch or a resync).
    DuplicateById,
    /// A different relay id carrying a dedup key already stored.
    DuplicateByKey,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Page {
    pub events: Vec<Event>,
    pub next_after_id: i64,
    pub has_more: bool,
}

#[derive(Debug, Default, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Counts {
    pub events: i64,
    pub unacked: i64,
    pub media: i64,
}

pub struct Store(pub Pool);

impl Store {
    pub async fn open(path: PathBuf, migrate: bool) -> Result<Self> {
        Ok(Self(
            Pool::open(
                path,
                factory_db::Config {
                    readers: 2,
                    capacity: 64,
                    reader_cache_kib: 4096,
                },
                move |mut db, reader| {
                    if migrate && !reader {
                        migrations::run(&mut db, &MIGRATIONS, None, |_, _| Ok(()), |_, _| Ok(()))?;
                    }
                    ensure!(
                        db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?
                            == i64::from(LATEST),
                        "run migrate before startup"
                    );
                    Ok(db)
                },
                |db| db,
            )
            .await?,
        ))
    }

    pub async fn cursor(&self, scope: &Scope) -> Result<i64> {
        self.0
            .read(scope, |db| {
                Ok(db.query_row("SELECT after_id FROM cursor WHERE id=1", [], |r| r.get(0))?)
            })
            .await
    }

    /// Recorded media for `keys`, to skip files already downloaded intact.
    pub async fn known_media(&self, scope: &Scope, keys: Vec<String>) -> Result<Vec<Downloaded>> {
        let keys = serde_json::to_string(&keys)?;
        self.0
            .read(scope, move |db| {
                let mut statement = db.prepare(
                    "SELECT key,relay_event_id,path,size,sha256,content_type,etag FROM media WHERE key IN (SELECT value FROM json_each(?1))",
                )?;
                Ok(statement
                    .query_map([keys], media_row)?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Step 3 of a page: in one transaction, insert the page's new events with
    /// their dispatch rows, record their media and move the cursor from
    /// `after_id` to the last event. `poisoned` maps an event id to the media
    /// error it is stored with: its dispatch row starts dead. Already stored ids
    /// only gain a dedup key they lacked (resync of rows from before 002); a
    /// stored id with a different dedup key fails the whole page. A concurrent
    /// `resync` (cursor no longer at `after_id`) wins over this cursor move.
    pub async fn commit(
        &self,
        scope: &Scope,
        after_id: i64,
        page: Vec<Event>,
        media: Vec<Downloaded>,
        poisoned: HashMap<i64, String>,
        now_ms: i64,
    ) -> Result<Vec<(i64, Outcome)>> {
        self.0
            .write(scope, move |db| {
                let tx = db.transaction()?;
                let mut outcomes = Vec::with_capacity(page.len());
                {
                    let mut existing =
                        tx.prepare_cached("SELECT dedup_key FROM events WHERE relay_id=?1")?;
                    let mut insert = tx.prepare_cached(
                        "INSERT INTO events(relay_id,source,event_type,received_at_ms,payload_json,r2_keys_json,ingested_at_ms,relay_acked_at_ms,external_id,dedup_key,media_error) VALUES(?,?,?,?,?,?,?,?,?,?,?) \
                         ON CONFLICT(relay_id) DO UPDATE SET dedup_key=excluded.dedup_key,external_id=coalesce(external_id,excluded.external_id) WHERE dedup_key IS NULL AND excluded.dedup_key IS NOT NULL \
                         ON CONFLICT DO NOTHING",
                    )?;
                    let mut dispatch = tx.prepare_cached(
                        "INSERT INTO dispatch(relay_id,state,attempts,next_attempt_at_ms,last_error,last_error_at_ms,failed_at_ms) VALUES(?1,?2,0,?3,?4,?5,?5)",
                    )?;
                    for event in &page {
                        let stored: Option<Option<String>> =
                            existing.query_row([event.id], |r| r.get(0)).optional()?;
                        if let Some(Some(local)) = &stored
                            && let Some(incoming) = &event.dedup_key
                            && local != incoming
                        {
                            tracing::error!(
                                relay_id = event.id,
                                "relay id collision: stored dedup key differs from the relay's"
                            );
                            bail!(
                                "relay id collision: event {} is stored with a different dedup key",
                                event.id
                            );
                        }
                        let media_error = poisoned
                            .get(&event.id)
                            .map(|e| clip(e))
                            .or_else(|| event.media_error.clone());
                        let changed = insert.execute(params![
                            event.id,
                            event.source,
                            event.event_type,
                            event.received_at_ms,
                            event.payload.get(),
                            serde_json::to_string(&event.r2_keys)?,
                            now_ms,
                            event.acked_at_ms,
                            event.external_id,
                            event.dedup_key,
                            media_error,
                        ])?;
                        let outcome = match (stored, changed) {
                            (Some(_), _) => Outcome::DuplicateById,
                            (None, 0) => Outcome::DuplicateByKey,
                            (None, _) => Outcome::Inserted,
                        };
                        if outcome == Outcome::Inserted {
                            match poisoned.get(&event.id) {
                                Some(error) => dispatch.execute(params![
                                    event.id,
                                    "dead",
                                    now_ms,
                                    clip(error),
                                    now_ms
                                ])?,
                                None => dispatch.execute(params![
                                    event.id,
                                    "pending",
                                    now_ms,
                                    None::<String>,
                                    None::<i64>
                                ])?,
                            };
                        }
                        outcomes.push((event.id, outcome));
                    }
                    let mut record = tx.prepare_cached(MEDIA_UPSERT)?;
                    for file in &media {
                        // A duplicate-by-key event has no row for its media to reference.
                        if outcomes.contains(&(file.relay_event_id, Outcome::DuplicateByKey)) {
                            continue;
                        }
                        record_media(&mut record, file, now_ms)?;
                    }
                }
                if let Some(high) = page.last().map(|e| e.id) {
                    tx.execute(
                        "UPDATE cursor SET after_id=?1,updated_at_ms=?2 WHERE id=1 AND after_id=?3",
                        params![high, now_ms, after_id],
                    )?;
                    tx.execute("DELETE FROM ingest_attempts WHERE relay_id<=?1", [high])?;
                }
                tx.commit()?;
                Ok(outcomes)
            })
            .await
    }

    /// One more failed media attempt for an event; returns the attempt count.
    pub async fn record_ingest_failure(
        &self,
        scope: &Scope,
        relay_id: i64,
        error: String,
        now_ms: i64,
    ) -> Result<i64> {
        self.0
            .write(scope, move |db| {
                Ok(db.query_row(
                    "INSERT INTO ingest_attempts(relay_id,attempts,last_error,last_error_at_ms) VALUES(?1,1,?2,?3) \
                     ON CONFLICT(relay_id) DO UPDATE SET attempts=attempts+1,last_error=excluded.last_error,last_error_at_ms=excluded.last_error_at_ms RETURNING attempts",
                    params![relay_id, clip(&error), now_ms],
                    |r| r.get(0),
                )?)
            })
            .await
    }

    /// Media keys of `relay_id` with no recorded file.
    pub async fn missing_media(&self, scope: &Scope, relay_id: i64) -> Result<Vec<String>> {
        self.0
            .read(scope, move |db| {
                let mut statement = db.prepare(
                    "SELECT j.value FROM events e, json_each(e.r2_keys_json) j WHERE e.relay_id=?1 AND NOT EXISTS(SELECT 1 FROM media m WHERE m.key=j.value) ORDER BY j.key",
                )?;
                Ok(statement
                    .query_map([relay_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Record media fetched again for a poisoned event and clear its error.
    pub async fn repair_media(
        &self,
        scope: &Scope,
        relay_id: i64,
        media: Vec<Downloaded>,
        now_ms: i64,
    ) -> Result<()> {
        self.0
            .write(scope, move |db| {
                let tx = db.transaction()?;
                {
                    let mut record = tx.prepare_cached(MEDIA_UPSERT)?;
                    for file in &media {
                        record_media(&mut record, file, now_ms)?;
                    }
                }
                tx.execute(
                    "UPDATE events SET media_error=NULL WHERE relay_id=?1",
                    [relay_id],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Ingested ids the relay has not seen acked yet, oldest first.
    pub async fn pending_acks(&self, scope: &Scope, limit: i64) -> Result<Vec<i64>> {
        self.0
            .read(scope, move |db| {
                let mut statement = db.prepare(
                    "SELECT relay_id FROM events WHERE relay_acked_at_ms IS NULL ORDER BY relay_id LIMIT ?1",
                )?;
                Ok(statement
                    .query_map([limit], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    pub async fn mark_acked(&self, scope: &Scope, ids: Vec<i64>, now_ms: i64) -> Result<()> {
        let ids = serde_json::to_string(&ids)?;
        self.0
            .write(scope, move |db| {
                db.execute(
                    "UPDATE events SET relay_acked_at_ms=?2 WHERE relay_id IN (SELECT value FROM json_each(?1)) AND relay_acked_at_ms IS NULL",
                    params![ids, now_ms],
                )?;
                Ok(())
            })
            .await
    }

    /// The local API's page: events after `after_id`, optionally one source.
    pub async fn events(
        &self,
        scope: &Scope,
        after_id: i64,
        source: Option<String>,
        limit: i64,
    ) -> Result<Vec<Event>> {
        self.0
            .read(scope, move |db| {
                let columns = EVENT_COLUMNS;
                let rows = match source {
                    Some(source) => db
                        .prepare_cached(&format!("SELECT {columns} FROM events WHERE source=?1 AND relay_id>?2 ORDER BY relay_id LIMIT ?3"))?
                        .query_map(params![source, after_id, limit], event_row)?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                    None => db
                        .prepare_cached(&format!("SELECT {columns} FROM events WHERE relay_id>?1 ORDER BY relay_id LIMIT ?2"))?
                        .query_map(params![after_id, limit], event_row)?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                };
                rows.into_iter().collect()
            })
            .await
    }

    pub async fn media(&self, scope: &Scope, key: String) -> Result<Option<Downloaded>> {
        self.0
            .read(scope, move |db| {
                Ok(db
                    .query_row(
                        "SELECT key,relay_event_id,path,size,sha256,content_type,etag FROM media WHERE key=?1",
                        [key],
                        media_row,
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn counts(&self, scope: &Scope) -> Result<(i64, Counts)> {
        self.0
            .read(scope, |db| {
                Ok(db.query_row(
                    "SELECT (SELECT after_id FROM cursor WHERE id=1),(SELECT count(*) FROM events),(SELECT count(*) FROM events WHERE relay_acked_at_ms IS NULL),(SELECT count(*) FROM media)",
                    [],
                    |r| {
                        Ok((
                            r.get(0)?,
                            Counts {
                                events: r.get(1)?,
                                unacked: r.get(2)?,
                                media: r.get(3)?,
                            },
                        ))
                    },
                )?)
            })
            .await
    }
}

fn media_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Downloaded> {
    Ok(Downloaded {
        key: row.get(0)?,
        relay_event_id: row.get(1)?,
        path: row.get(2)?,
        size: row.get(3)?,
        sha256: row.get(4)?,
        content_type: row.get(5)?,
        etag: row.get(6)?,
    })
}

fn record_media(
    record: &mut rusqlite::CachedStatement<'_>,
    file: &Downloaded,
    now_ms: i64,
) -> Result<()> {
    record.execute(params![
        file.key,
        file.relay_event_id,
        file.path,
        file.size,
        file.sha256,
        file.content_type,
        file.etag,
        now_ms,
    ])?;
    Ok(())
}

/// One `EVENT_COLUMNS` row.
pub(crate) fn event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Event>> {
    let payload: String = row.get(4)?;
    let keys: String = row.get(5)?;
    let id: i64 = row.get(0)?;
    let (source, event_type, received_at_ms, acked_at_ms) =
        (row.get(1)?, row.get(2)?, row.get(3)?, row.get(6)?);
    let (external_id, dedup_key, media_error) = (row.get(7)?, row.get(8)?, row.get(9)?);
    Ok((|| {
        Ok(Event {
            id,
            source,
            event_type,
            received_at_ms,
            payload: RawValue::from_string(payload).context("stored payload")?,
            r2_keys: serde_json::from_str(&keys).context("stored r2_keys")?,
            acked_at_ms,
            external_id,
            dedup_key,
            media_error,
        })
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_db::explain::{self, Exception, ExceptionKind, RequiredSearch};
    use rusqlite::Connection;

    fn migrated() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Connection::open(dir.path().join("relay-pull.db")).unwrap();
        migrations::run(&mut db, &MIGRATIONS, None, |_, _| Ok(()), |_, _| Ok(())).unwrap();
        (dir, db)
    }

    #[test]
    fn migration_checksum_rerun_and_strict_schema() {
        for migration in &MIGRATIONS {
            assert_eq!(migration.checksum, migrations::checksum(migration.sql));
        }
        let (_dir, mut db) = migrated();
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        let report =
            migrations::run(&mut db, &MIGRATIONS, None, |_, _| Ok(()), |_, _| Ok(())).unwrap();
        assert!(report.applied.is_empty());
        for table in ["events", "media", "cursor", "dispatch", "ingest_attempts"] {
            let sql: String = db
                .query_row(
                    "SELECT sql FROM sqlite_schema WHERE type='table' AND name=?",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(sql.trim_end().ends_with("STRICT"), "{table}: {sql}");
        }
        assert_eq!(
            db.query_row("SELECT after_id FROM cursor", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        // Timestamps are integer milliseconds; bad shapes are refused.
        let insert = "INSERT INTO events(relay_id,source,event_type,received_at_ms,payload_json,r2_keys_json,ingested_at_ms,relay_acked_at_ms) VALUES(?,?,?,?,?,?,?,?)";
        let good = params![
            1,
            "telegram",
            "message",
            1_766_000_000_000i64,
            "{}",
            "[]",
            1,
            None::<i64>
        ];
        db.execute(insert, good).unwrap();
        for bad in [
            params![2, "telegram", "m", 1.5, "{}", "[]", 1, None::<i64>],
            params![3, "telegram", "m", 1, "[]", "[]", 1, None::<i64>],
            params![4, "telegram", "m", 1, "{}", "{}", 1, None::<i64>],
            params![0, "telegram", "m", 1, "{}", "[]", 1, None::<i64>],
            params![5, "", "m", 1, "{}", "[]", 1, None::<i64>],
            params![6, "telegram", "m", -1, "{}", "[]", 1, None::<i64>],
        ] {
            assert!(db.execute(insert, bad).is_err());
        }
        let media = "INSERT INTO media VALUES(?,?,?,?,?,?,?,?)";
        assert!(
            db.execute(
                media,
                params![
                    "k",
                    99,
                    "k",
                    1,
                    "a".repeat(64),
                    "image/jpeg",
                    None::<String>,
                    1
                ]
            )
            .is_err(),
            "media needs its event"
        );
        assert!(
            db.execute(
                media,
                params![
                    "k",
                    1,
                    "k",
                    1,
                    "A".repeat(64),
                    "image/jpeg",
                    None::<String>,
                    1
                ]
            )
            .is_err(),
            "sha256 is lowercase hex"
        );
        db.execute(
            media,
            params![
                "k",
                1,
                "k",
                1,
                "a".repeat(64),
                "image/jpeg",
                None::<String>,
                1
            ],
        )
        .unwrap();
    }

    #[test]
    fn migration_2_marks_history_done_and_keeps_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Connection::open(dir.path().join("relay-pull.db")).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        migrations::run(
            &mut db,
            &MIGRATIONS[..1],
            None,
            |_, _| Ok(()),
            |_, _| Ok(()),
        )
        .unwrap();
        db.execute_batch(
            "INSERT INTO events VALUES(7,'telegram','message',1,'{}','[]',1000,1001);
             INSERT INTO events VALUES(9,'resend','email.received',2,'{\"a\":1}','[]',2000,NULL);",
        )
        .unwrap();
        let report =
            migrations::run(&mut db, &MIGRATIONS, None, |_, _| Ok(()), |_, _| Ok(())).unwrap();
        assert_eq!(report.applied, [2]);
        let rows: Vec<(i64, String, i64, i64, Option<i64>)> = db
            .prepare("SELECT relay_id,state,attempts,next_attempt_at_ms,done_at_ms FROM dispatch ORDER BY relay_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (7, "done".into(), 0, 1000, Some(1000)),
                (9, "done".into(), 0, 2000, Some(2000))
            ]
        );
        // Rows from before the migration have no key; keys stay unique.
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM events WHERE dedup_key IS NULL AND relay_acked_at_ms IS NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        db.execute("UPDATE events SET dedup_key='k' WHERE relay_id=7", [])
            .unwrap();
        assert!(
            db.execute("UPDATE events SET dedup_key='k' WHERE relay_id=9", [])
                .is_err()
        );
        // claimed <=> token and lease.
        assert!(
            db.execute("UPDATE dispatch SET state='claimed' WHERE relay_id=7", [])
                .is_err()
        );
        assert!(
            db.execute(
                "INSERT INTO dispatch(relay_id,state,next_attempt_at_ms) VALUES(99,'pending',0)",
                []
            )
            .is_err(),
            "dispatch needs its event"
        );
    }

    #[test]
    fn hot_queries_use_indexes() {
        let (_dir, db) = migrated();
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2000)
             INSERT INTO events(relay_id,source,event_type,received_at_ms,payload_json,r2_keys_json,ingested_at_ms,relay_acked_at_ms) SELECT i, CASE WHEN i%20=0 THEN 'resend' ELSE 'telegram' END, 'm', i, '{}', '[]', i, CASE WHEN i<1990 THEN i END FROM n;
             INSERT INTO media SELECT 'k'||relay_id, relay_id, 'k'||relay_id, 1, printf('%064d', 0), 'image/jpeg', NULL, 1 FROM events WHERE relay_id%10=0;
             UPDATE events SET dedup_key='d'||relay_id;
             INSERT INTO dispatch(relay_id,state,attempts,next_attempt_at_ms,claim_token,lease_expires_at_ms,failed_at_ms)
             SELECT relay_id, CASE WHEN relay_id>1995 THEN 'pending' WHEN relay_id>1990 THEN 'claimed' WHEN relay_id>1985 THEN 'dead' ELSE 'done' END,
                    1, relay_id, CASE WHEN relay_id BETWEEN 1991 AND 1995 THEN 't' END, CASE WHEN relay_id BETWEEN 1991 AND 1995 THEN relay_id END,
                    CASE WHEN relay_id BETWEEN 1986 AND 1990 THEN relay_id END FROM events;
             ANALYZE;",
        )
        .unwrap();
        let check = |sql: &str,
                     values: &[&dyn rusqlite::ToSql],
                     required: &[RequiredSearch<'_>],
                     exceptions: &[Exception<'_>]| {
            let plan = explain::query_plan(&db, sql, values).unwrap();
            explain::validate(&plan, required, exceptions).unwrap_or_else(|e| panic!("{sql}: {e}"));
            plan
        };
        let events = |index| RequiredSearch {
            table: "events",
            index,
        };
        let media = || RequiredSearch {
            table: "media",
            index: None,
        };
        let page_list = |reason| Exception {
            kind: ExceptionKind::SmallWholeSetRead,
            table: "json_each",
            reason,
        };
        check(
            "SELECT relay_id FROM events WHERE relay_id>?1 ORDER BY relay_id LIMIT ?2",
            &[&10, &100],
            &[events(None)],
            &[],
        );
        // A rare source must not walk every event.
        check(
            "SELECT relay_id FROM events WHERE source=?1 AND relay_id>?2 ORDER BY relay_id LIMIT ?3",
            &[&"resend", &10, &100],
            &[events(Some("events_source"))],
            &[],
        );
        check(
            "SELECT key FROM media WHERE key=?1",
            &[&"k10"],
            &[media()],
            &[],
        );
        check(
            "SELECT key FROM media WHERE key IN (SELECT value FROM json_each(?1))",
            &[&r#"["k10","k20"]"#],
            &[media()],
            &[page_list("the page's own key list")],
        );
        check(
            "UPDATE events SET relay_acked_at_ms=1 WHERE relay_id IN (SELECT value FROM json_each(?1)) AND relay_acked_at_ms IS NULL",
            &[&"[1995,1996]"],
            &[events(None)],
            &[page_list("at most 1000 ids from one ack")],
        );
        // Pending acks walk only the partial index of unacked rows.
        let plan = check(
            "SELECT relay_id FROM events WHERE relay_acked_at_ms IS NULL ORDER BY relay_id LIMIT ?1",
            &[&1000],
            &[],
            &[Exception {
                kind: ExceptionKind::BoundedRowidWalk,
                table: "events",
                reason: "partial index events_unacked holds only unacked rows",
            }],
        );
        assert!(
            plan.iter().any(|p| p.contains("events_unacked")),
            "{plan:?}"
        );
        // Claims walk only the ready and lease partial indexes, never done history.
        let plan = check(
            "SELECT relay_id FROM dispatch WHERE (state='pending' AND next_attempt_at_ms<=:now) OR (state='claimed' AND lease_expires_at_ms<=:now AND attempts<:max) ORDER BY relay_id LIMIT :n",
            &[&3000, &5, &10],
            &[],
            &[Exception {
                kind: ExceptionKind::BoundedBatchSort,
                table: "dispatch",
                reason: "orders only the claimable rows the two partial indexes return",
            }],
        );
        assert!(
            plan.iter().any(|p| p.contains("dispatch_ready"))
                && plan.iter().any(|p| p.contains("dispatch_leases")),
            "{plan:?}"
        );
        let plan = check(
            "UPDATE dispatch SET state='dead', failed_at_ms=:now, last_error=coalesce(last_error,'lease expired'), claim_token=NULL, lease_expires_at_ms=NULL WHERE state='claimed' AND lease_expires_at_ms<=:now AND attempts>=:max",
            &[&3000, &5],
            &[],
            &[],
        );
        assert!(
            plan.iter().any(|p| p.contains("dispatch_leases")),
            "{plan:?}"
        );
        check(
            "SELECT dedup_key FROM events WHERE relay_id=?1",
            &[&5],
            &[events(None)],
            &[],
        );
        // Ack and extend: by id, or over the claimed rows only.
        let plan = check(
            "UPDATE dispatch SET state='done' WHERE relay_id IN (SELECT value FROM json_each(?1)) AND state='claimed' AND claim_token=?2",
            &[&"[1991]", &"t"],
            &[],
            &[
                page_list("at most 1000 ids from one dispatch ack"),
                Exception {
                    kind: ExceptionKind::SmallWholeSetRead,
                    table: "dispatch",
                    reason: "partial index dispatch_leases holds only claimed rows",
                },
            ],
        );
        assert!(
            plan.iter()
                .any(|p| p.starts_with("SEARCH dispatch") || p.contains("dispatch_leases")),
            "{plan:?}"
        );
        check(
            "SELECT relay_id FROM dispatch WHERE state='dead' AND failed_at_ms<?1",
            &[&1988],
            &[RequiredSearch {
                table: "dispatch",
                index: Some("dispatch_dead"),
            }],
            &[],
        );
        // Healthz queue counts: one pass over dispatch, like the event count.
        check(
            "SELECT coalesce(sum(state='pending'),0),coalesce(sum(state='claimed'),0),coalesce(sum(state='pending' AND attempts>0),0),coalesce(sum(state='dead'),0),(SELECT min(next_attempt_at_ms) FROM dispatch WHERE state='pending') FROM dispatch",
            &[],
            &[],
            &[Exception {
                kind: ExceptionKind::SmallWholeSetRead,
                table: "dispatch",
                reason: "healthz queue counts",
            }],
        );
        // /healthz counts every row: human-scale message volume, one read per probe.
        check(
            "SELECT (SELECT after_id FROM cursor WHERE id=1),(SELECT count(*) FROM events),(SELECT count(*) FROM events WHERE relay_acked_at_ms IS NULL),(SELECT count(*) FROM media)",
            &[],
            &[],
            &[
                Exception {
                    kind: ExceptionKind::SmallWholeSetRead,
                    table: "events",
                    reason: "healthz event count",
                },
                Exception {
                    kind: ExceptionKind::SmallWholeSetRead,
                    table: "media",
                    reason: "healthz media count",
                },
                Exception {
                    kind: ExceptionKind::SmallWholeSetRead,
                    table: "CONSTANT",
                    reason: "the outer row of scalar subqueries",
                },
            ],
        );
    }
}
