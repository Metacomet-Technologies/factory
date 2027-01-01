//! Deploy history for the charts' deploy markers (history.db migration 3). factory-deploy
//! appends one JSON line per healthy component deploy to `deploys.jsonl`
//! (deploy/deploy-components.sh); a collector copies new lines into `deploy_events`, so
//! markers survive the file's 1000-line cap. Display only: no alert reads it.
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use utoipa::ToSchema;

pub const SCHEMA: &str = include_str!("history_deploys.sql");
/// Written by factory-deploy on factory-gpu.
pub const DEFAULT_LOG: &str = "/var/lib/factory-deploy/deploys.jsonl";
const READ_CAP: u64 = 1_048_576;
const LIST_LIMIT: i64 = 2000;

/// One component that passed its health probes at a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeployEvent {
    /// A deploy/components.conf name, such as factory-api or kiosk.
    pub component: String,
    /// The full commit SHA.
    pub sha: String,
    pub deployed_at_ms: i64,
}

/// `GET /v1/deploys`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Deploys {
    pub range: String,
    pub since_ms: i64,
    /// Oldest stored deploy: no deploy before it is known.
    pub history_since_ms: Option<i64>,
    /// Oldest first.
    pub events: Vec<DeployEvent>,
}

fn valid(event: &DeployEvent) -> bool {
    !event.component.is_empty()
        && event.component.len() <= 64
        && event
            .component
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && event.sha.len() == 40
        && event
            .sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && event.deployed_at_ms > 0
}

/// The log's valid lines; anything else (a torn last line, a hand edit) is skipped.
pub fn parse(text: &str) -> Vec<DeployEvent> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<DeployEvent>(line).ok())
        .filter(valid)
        .collect()
}

/// Reads the log. A missing file is no deploys yet.
pub fn read_log(path: &Path) -> Result<Vec<DeployEvent>> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    let mut text = String::new();
    file.take(READ_CAP).read_to_string(&mut text)?;
    Ok(parse(&text))
}

/// Stores events not stored yet; returns how many were new.
pub fn record(db: &mut Connection, events: &[DeployEvent]) -> Result<usize> {
    let tx = db.transaction()?;
    let mut added = 0;
    {
        let mut insert =
            tx.prepare_cached("INSERT INTO deploy_events VALUES(?1,?2,?3) ON CONFLICT DO NOTHING")?;
        for event in events {
            added += insert.execute(params![event.component, event.sha, event.deployed_at_ms])?;
        }
    }
    tx.commit()?;
    Ok(added)
}

pub const LIST_SQL: &str = "SELECT component, sha, deployed_at_ms FROM deploy_events INDEXED BY deploy_events_at WHERE deployed_at_ms>=?1 AND deployed_at_ms<=?2 ORDER BY deployed_at_ms LIMIT 2000";

/// Deploys in [since, now], oldest first, and the oldest stored one.
pub fn list(db: &Connection, range: &str, since: i64, now: i64) -> Result<Deploys> {
    debug_assert!(LIST_SQL.ends_with(&LIST_LIMIT.to_string()));
    let events = db
        .prepare_cached(LIST_SQL)?
        .query_map(params![since, now], |r| {
            Ok(DeployEvent {
                component: r.get(0)?,
                sha: r.get(1)?,
                deployed_at_ms: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Deploys {
        range: range.into(),
        since_ms: since,
        history_since_ms: db.query_row(
            "SELECT MIN(deployed_at_ms) FROM deploy_events",
            [],
            |r| r.get(0),
        )?,
        events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "c3eaac8a1b2c3d4e5f60718293a4b5c6d7e8f901";

    fn db() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        crate::series::initialize(&mut db).unwrap();
        db
    }

    #[test]
    fn log_lines_are_validated_and_stored_once() {
        let text = format!(
            "{{\"component\":\"factory-api\",\"sha\":\"{SHA}\",\"deployed_at_ms\":2000}}\n\
             {{\"component\":\"kiosk\",\"sha\":\"{SHA}\",\"deployed_at_ms\":2500}}\n\
             {{\"component\":\"Kiosk;rm\",\"sha\":\"{SHA}\",\"deployed_at_ms\":2600}}\n\
             {{\"component\":\"meter\",\"sha\":\"C3EAAC8\",\"deployed_at_ms\":2700}}\n\
             {{\"component\":\"meter\",\"sha\":\"{SHA}\",\"deployed_at_ms\":0}}\n\
             not json\n\
             {{\"component\":\"meter\",\"sha\":\"{SHA}\",\"deploy"
        );
        let events = parse(&text);
        assert_eq!(
            events
                .iter()
                .map(|e| e.component.as_str())
                .collect::<Vec<_>>(),
            ["factory-api", "kiosk"]
        );
        let mut db = db();
        assert_eq!(record(&mut db, &events).unwrap(), 2);
        assert_eq!(record(&mut db, &events).unwrap(), 0);
        let listed = list(&db, "7d", 2_100, 3_000).unwrap();
        assert_eq!(listed.events, events[1..]);
        assert_eq!(listed.history_since_ms, Some(2_000));
        assert!(
            db.execute("INSERT INTO deploy_events VALUES('kiosk','abc',1)", [])
                .is_err()
        );
        let plan = factory_db::explain::query_plan(&db, LIST_SQL, params![0, 3_000]).unwrap();
        factory_db::explain::validate(
            &plan,
            &[factory_db::explain::RequiredSearch {
                table: "deploy_events",
                index: Some("deploy_events_at"),
            }],
            &[],
        )
        .unwrap();
    }

    #[test]
    fn a_missing_log_is_no_deploys() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            read_log(&dir.path().join("deploys.jsonl"))
                .unwrap()
                .is_empty()
        );
    }
}
