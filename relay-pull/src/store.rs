//! The local copy: events keyed by relay id, downloaded media, and the pull
//! cursor (the highest ingested relay id). One writer, readers for the API.
use crate::media::Downloaded;
use anyhow::{Context, Result, ensure};
use factory_db::{
    Pool, Scope,
    migrations::{self, Migration},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::path::PathBuf;

pub const MIGRATIONS: [Migration<'static>; 1] = [Migration {
    version: 1,
    sql: include_str!("../migrations/001.sql"),
    checksum: 0xabb90688d444fa1c,
}];

/// One relay event, exactly the relay's wire shape. The local API returns the
/// same shape, with `acked_at_ms` meaning when this daemon acked it.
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
                        db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))? == 1,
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

    /// Step 3 of a page: in one transaction, insert the page's new events,
    /// record its media and advance the cursor. Already ingested ids are left
    /// unchanged. Returns how many events were new.
    pub async fn commit(
        &self,
        scope: &Scope,
        page: Vec<Event>,
        media: Vec<Downloaded>,
        now_ms: i64,
    ) -> Result<usize> {
        self.0
            .write(scope, move |db| {
                let tx = db.transaction()?;
                let mut inserted = 0;
                let mut high = 0;
                {
                    let mut insert = tx.prepare_cached(
                        "INSERT INTO events(relay_id,source,event_type,received_at_ms,payload_json,r2_keys_json,ingested_at_ms,relay_acked_at_ms) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(relay_id) DO NOTHING",
                    )?;
                    for event in &page {
                        inserted += insert.execute(params![
                            event.id,
                            event.source,
                            event.event_type,
                            event.received_at_ms,
                            event.payload.get(),
                            serde_json::to_string(&event.r2_keys)?,
                            now_ms,
                            event.acked_at_ms,
                        ])?;
                        high = high.max(event.id);
                    }
                    let mut record = tx.prepare_cached(
                        "INSERT INTO media(key,relay_event_id,path,size,sha256,content_type,etag,downloaded_at_ms) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(key) DO UPDATE SET path=excluded.path,size=excluded.size,sha256=excluded.sha256,content_type=excluded.content_type,etag=excluded.etag,downloaded_at_ms=excluded.downloaded_at_ms",
                    )?;
                    for file in &media {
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
                    }
                }
                if high > 0 {
                    tx.execute(
                        "UPDATE cursor SET after_id=max(after_id,?1),updated_at_ms=?2 WHERE id=1",
                        params![high, now_ms],
                    )?;
                }
                tx.commit()?;
                Ok(inserted)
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
                let columns = "relay_id,source,event_type,received_at_ms,payload_json,r2_keys_json,relay_acked_at_ms";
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

fn event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Event>> {
    let payload: String = row.get(4)?;
    let keys: String = row.get(5)?;
    let id: i64 = row.get(0)?;
    let (source, event_type, received_at_ms, acked_at_ms) =
        (row.get(1)?, row.get(2)?, row.get(3)?, row.get(6)?);
    Ok((|| {
        Ok(Event {
            id,
            source,
            event_type,
            received_at_ms,
            payload: RawValue::from_string(payload).context("stored payload")?,
            r2_keys: serde_json::from_str(&keys).context("stored r2_keys")?,
            acked_at_ms,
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
        assert_eq!(
            MIGRATIONS[0].checksum,
            migrations::checksum(MIGRATIONS[0].sql)
        );
        let (_dir, mut db) = migrated();
        let report =
            migrations::run(&mut db, &MIGRATIONS, None, |_, _| Ok(()), |_, _| Ok(())).unwrap();
        assert!(report.applied.is_empty());
        for table in ["events", "media", "cursor"] {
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
        let insert = "INSERT INTO events VALUES(?,?,?,?,?,?,?,?)";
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
    fn hot_queries_use_indexes() {
        let (_dir, db) = migrated();
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2000)
             INSERT INTO events SELECT i, CASE WHEN i%20=0 THEN 'resend' ELSE 'telegram' END, 'm', i, '{}', '[]', i, CASE WHEN i<1990 THEN i END FROM n;
             INSERT INTO media SELECT 'k'||relay_id, relay_id, 'k'||relay_id, 1, printf('%064d', 0), 'image/jpeg', NULL, 1 FROM events WHERE relay_id%10=0;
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
