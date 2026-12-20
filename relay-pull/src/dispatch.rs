//! The dispatch queue downstream layers claim events from (docs/relay-pull.md).
//!
//! Each stored event gets one `dispatch` row: `pending` until a consumer
//! claims it with a lease, then `done` on ack, back to `pending` with backoff
//! on nack, or `dead` after `max_attempts` (or a permanent nack). A lease that
//! expires without ack is claimable again; one that expires on the last
//! attempt is reaped to `dead`. Attempts count claims, not nacks, so a
//! consumer that crashes mid-event still uses up its tries.
use crate::store::{EVENT_COLUMNS, Event, Store, clip, event_row};
use anyhow::{Result, anyhow, bail, ensure};
use factory_db::Scope;
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{OptionalExtension, named_params, params};
use serde::Serialize;

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub max_attempts: i64,
    pub base_ms: i64,
    pub cap_ms: i64,
    pub lease_ms: i64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            base_ms: 30_000,
            cap_ms: 30 * 60_000,
            lease_ms: 120_000,
        }
    }
}

/// The delay before retry `attempts + 1`: min(base * 2^(attempts-1), cap),
/// then +/-20% jitter. `unit` is uniform in [0, 1).
pub fn backoff_ms(policy: &Policy, attempts: i64, unit: f64) -> i64 {
    let doublings = (attempts.max(1) - 1).min(40) as u32;
    let raw = policy
        .base_ms
        .saturating_mul(1i64 << doublings)
        .min(policy.cap_ms);
    (raw as f64 * (0.8 + 0.4 * unit)).round() as i64
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("system random failed"))?;
    Ok(bytes)
}

/// A fresh 128-bit claim token, hex.
pub fn token() -> Result<String> {
    Ok(crate::media::hex(&random::<16>()?))
}

/// Uniform in [0, 1), for jitter.
pub fn unit() -> Result<f64> {
    Ok((u64::from_le_bytes(random::<8>()?) >> 11) as f64 / (1u64 << 53) as f64)
}

#[derive(Debug, Serialize)]
pub struct Claimed {
    pub relay_id: i64,
    /// The event's dedup key: stable across relay retries of the same message.
    pub idempotency_key: Option<String>,
    pub attempt: i64,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Serialize)]
pub struct Claim {
    pub token: String,
    pub lease_expires_at_ms: i64,
    pub events: Vec<Claimed>,
}

const REAP: &str = "UPDATE dispatch SET state='dead', failed_at_ms=:now, last_error=coalesce(last_error,'lease expired'), claim_token=NULL, lease_expires_at_ms=NULL WHERE state='claimed' AND lease_expires_at_ms<=:now AND attempts>=:max";
const CLAIM: &str = "UPDATE dispatch SET state='claimed', attempts=attempts+1, claim_token=:token, claimed_at_ms=:now, lease_expires_at_ms=:now+:lease WHERE relay_id IN (SELECT relay_id FROM dispatch WHERE (state='pending' AND next_attempt_at_ms<=:now) OR (state='claimed' AND lease_expires_at_ms<=:now AND attempts<:max) ORDER BY relay_id LIMIT :n) RETURNING relay_id, attempts";

/// Reap leases that expired on their last attempt, then claim up to `limit`
/// ready events under one new token, in one write transaction.
pub async fn claim(
    store: &Store,
    policy: &Policy,
    limit: i64,
    lease_ms: i64,
    now: i64,
) -> Result<Claim> {
    let token = token()?;
    let max = policy.max_attempts;
    let claim_token = token.clone();
    let events = store
        .0
        .write(&Scope::default(), move |db| {
            let tx = db.transaction()?;
            tx.execute(REAP, named_params! {":now": now, ":max": max})?;
            let mut claimed: Vec<(i64, i64)> = tx
                .prepare_cached(CLAIM)?
                .query_map(
                    named_params! {":token": claim_token, ":now": now, ":lease": lease_ms, ":max": max, ":n": limit},
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?
                .collect::<rusqlite::Result<_>>()?;
            claimed.sort_unstable();
            let ids = serde_json::to_string(&claimed.iter().map(|c| c.0).collect::<Vec<_>>())?;
            let rows = tx
                .prepare_cached(&format!(
                    "SELECT {EVENT_COLUMNS} FROM events WHERE relay_id IN (SELECT value FROM json_each(?1)) ORDER BY relay_id"
                ))?
                .query_map([ids], event_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            tx.commit()?;
            ensure!(rows.len() == claimed.len(), "claimed rows without events");
            claimed
                .into_iter()
                .zip(rows)
                .map(|((relay_id, attempt), event)| {
                    let event = event?;
                    Ok(Claimed {
                        relay_id,
                        idempotency_key: event.dedup_key.clone(),
                        attempt,
                        event,
                    })
                })
                .collect::<Result<Vec<_>>>()
        })
        .await?;
    Ok(Claim {
        token,
        lease_expires_at_ms: now + lease_ms,
        events,
    })
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Acked {
    pub acked: usize,
    /// Ids this token no longer holds: the lease expired and another claim
    /// took it, or it was never claimed with this token.
    pub stale: Vec<i64>,
}

/// Mark `ids` done if this token still holds them. An id already done counts
/// as acked, so retrying an ack is safe.
pub async fn ack(store: &Store, token: String, ids: Vec<i64>, now: i64) -> Result<Acked> {
    store
        .0
        .write(&Scope::default(), move |db| {
            let tx = db.transaction()?;
            let list = serde_json::to_string(&ids)?;
            tx.prepare_cached("UPDATE dispatch SET state='done', done_at_ms=?3, claim_token=NULL, lease_expires_at_ms=NULL WHERE relay_id IN (SELECT value FROM json_each(?1)) AND state='claimed' AND claim_token=?2")?
                .execute(params![list, token, now])?;
            // Includes the rows just marked: done now, by this ack or an earlier one.
            let done: Vec<i64> = tx
                .prepare_cached("SELECT relay_id FROM dispatch WHERE relay_id IN (SELECT value FROM json_each(?1)) AND state='done'")?
                .query_map([list], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            tx.commit()?;
            let mut stale: Vec<i64> = ids.into_iter().filter(|id| !done.contains(id)).collect();
            stale.sort_unstable();
            stale.dedup();
            Ok(Acked {
                acked: done.len(),
                stale,
            })
        })
        .await
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Nacked {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_attempt_at_ms: Option<i64>,
}

/// Give back one claimed event. Permanent, or out of attempts: dead.
/// Otherwise pending again after `backoff_ms`. `None`: this token does not
/// hold the event.
pub async fn nack(
    store: &Store,
    policy: &Policy,
    token: String,
    relay_id: i64,
    error: String,
    permanent: bool,
    now: i64,
) -> Result<Option<Nacked>> {
    let (policy, jitter) = (*policy, unit()?);
    store
        .0
        .write(&Scope::default(), move |db| {
            let tx = db.transaction()?;
            let Some(attempts) = tx
                .query_row(
                    "SELECT attempts FROM dispatch WHERE relay_id=?1 AND state='claimed' AND claim_token=?2",
                    params![relay_id, token],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            else {
                return Ok(None);
            };
            let error = clip(&error);
            let result = if permanent || attempts >= policy.max_attempts {
                tx.execute(
                    "UPDATE dispatch SET state='dead', failed_at_ms=?2, last_error=?3, last_error_at_ms=?2, claim_token=NULL, lease_expires_at_ms=NULL WHERE relay_id=?1",
                    params![relay_id, now, error],
                )?;
                Nacked {
                    state: "dead",
                    next_attempt_at_ms: None,
                }
            } else {
                let next = now + backoff_ms(&policy, attempts, jitter);
                tx.execute(
                    "UPDATE dispatch SET state='pending', next_attempt_at_ms=?3, last_error=?4, last_error_at_ms=?2, claim_token=NULL, lease_expires_at_ms=NULL WHERE relay_id=?1",
                    params![relay_id, now, next, error],
                )?;
                Nacked {
                    state: "pending",
                    next_attempt_at_ms: Some(next),
                }
            };
            tx.commit()?;
            Ok(Some(result))
        })
        .await
}

/// Push the lease of `ids` still held by this token to `now + lease_ms`.
/// Returns the ids it does not hold.
pub async fn extend(
    store: &Store,
    token: String,
    ids: Vec<i64>,
    lease_ms: i64,
    now: i64,
) -> Result<Vec<i64>> {
    store
        .0
        .write(&Scope::default(), move |db| {
            let list = serde_json::to_string(&ids)?;
            let held: Vec<i64> = db
                .prepare_cached("UPDATE dispatch SET lease_expires_at_ms=?3 WHERE relay_id IN (SELECT value FROM json_each(?1)) AND state='claimed' AND claim_token=?2 RETURNING relay_id")?
                .query_map(params![list, token, now + lease_ms], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut stale: Vec<i64> = ids.into_iter().filter(|id| !held.contains(id)).collect();
            stale.sort_unstable();
            stale.dedup();
            Ok(stale)
        })
        .await
}

#[derive(Debug, Serialize)]
pub struct DeadLetter {
    pub relay_id: i64,
    pub source: String,
    pub event_type: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub last_error_at_ms: Option<i64>,
    pub failed_at_ms: Option<i64>,
    pub replayed_count: i64,
    pub media_error: Option<String>,
}

pub async fn dead_letters(store: &Store) -> Result<Vec<DeadLetter>> {
    store
        .0
        .read(&Scope::default(), |db| {
            let mut statement = db.prepare(
                "SELECT d.relay_id,e.source,e.event_type,d.attempts,d.last_error,d.last_error_at_ms,d.failed_at_ms,d.replayed_count,e.media_error FROM dispatch d JOIN events e ON e.relay_id=d.relay_id WHERE d.state='dead' ORDER BY d.relay_id",
            )?;
            Ok(statement
                .query_map([], |r| {
                    Ok(DeadLetter {
                        relay_id: r.get(0)?,
                        source: r.get(1)?,
                        event_type: r.get(2)?,
                        attempts: r.get(3)?,
                        last_error: r.get(4)?,
                        last_error_at_ms: r.get(5)?,
                        failed_at_ms: r.get(6)?,
                        replayed_count: r.get(7)?,
                        media_error: r.get(8)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
}

const REQUEUE: &str = "state='pending', attempts=0, next_attempt_at_ms=:now, failed_at_ms=NULL, done_at_ms=NULL, replayed_count=replayed_count+1";

/// Dead letters back to pending with fresh attempts; `last_error` is kept.
/// Returns the ids replayed (ids not dead are skipped). The caller fetches
/// missing media first (see `Store::missing_media`).
pub async fn replay(store: &Store, ids: Vec<i64>, now: i64) -> Result<Vec<i64>> {
    store
        .0
        .write(&Scope::default(), move |db| {
            let mut replayed: Vec<i64> = db
                .prepare_cached(&format!("UPDATE dispatch SET {REQUEUE} WHERE state='dead' AND relay_id IN (SELECT value FROM json_each(:ids)) RETURNING relay_id"))?
                .query_map(named_params! {":now": now, ":ids": serde_json::to_string(&ids)?}, |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            replayed.sort_unstable();
            Ok(replayed)
        })
        .await
}

/// Record a failed replay attempt on a dead letter, keeping it dead.
pub async fn record_error(store: &Store, relay_id: i64, error: String, now: i64) -> Result<()> {
    store
        .0
        .write(&Scope::default(), move |db| {
            db.execute(
                "UPDATE dispatch SET last_error=?2, last_error_at_ms=?3 WHERE relay_id=?1 AND state='dead'",
                params![relay_id, clip(&error), now],
            )?;
            Ok(())
        })
        .await
}

/// Done rows from `from_id` on back to pending, to dispatch them again on
/// purpose. `force` false only counts them.
pub async fn requeue(store: &Store, from_id: i64, force: bool, now: i64) -> Result<usize> {
    store
        .0
        .write(&Scope::default(), move |db| {
            Ok(if force {
                db.execute(
                    &format!(
                        "UPDATE dispatch SET {REQUEUE} WHERE state='done' AND relay_id>=:from"
                    ),
                    named_params! {":now": now, ":from": from_id},
                )?
            } else {
                db.query_row(
                    "SELECT count(*) FROM dispatch WHERE state='done' AND relay_id>=?1",
                    [from_id],
                    |r| r.get::<_, i64>(0),
                )? as usize
            })
        })
        .await
}

/// Delete dead letters that failed before `before_ms`: only ones replayed at
/// least once, unless `confirmed`. The events stay in the local copy.
/// Returns (purged, old enough but never replayed and kept).
pub async fn purge(store: &Store, before_ms: i64, confirmed: bool) -> Result<(usize, i64)> {
    store
        .0
        .write(&Scope::default(), move |db| {
            let tx = db.transaction()?;
            let purged = tx.execute(
                "DELETE FROM dispatch WHERE state='dead' AND failed_at_ms<?1 AND (replayed_count>0 OR ?2)",
                params![before_ms, confirmed],
            )?;
            let kept = tx.query_row(
                "SELECT count(*) FROM dispatch WHERE state='dead' AND failed_at_ms<?1",
                [before_ms],
                |r| r.get(0),
            )?;
            tx.commit()?;
            Ok((purged, kept))
        })
        .await
}

/// Rewind the pull cursor to `from_id` so the daemon fetches from there
/// again: stored ids gain missing dedup keys and are acked again if the relay
/// has them unacked; nothing is dispatched twice. Returns the old cursor.
pub async fn resync(store: &Store, from_id: i64, now: i64) -> Result<i64> {
    ensure!(from_id >= 0, "--from-id must be >= 0");
    store
        .0
        .write(&Scope::default(), move |db| {
            let tx = db.transaction()?;
            let old: i64 =
                tx.query_row("SELECT after_id FROM cursor WHERE id=1", [], |r| r.get(0))?;
            if from_id > old {
                bail!("resync only rewinds: the cursor is at {old}, below {from_id}");
            }
            tx.execute(
                "UPDATE cursor SET after_id=?1,updated_at_ms=?2 WHERE id=1",
                params![from_id, now],
            )?;
            tx.commit()?;
            Ok(old)
        })
        .await
}

/// Queue state for `/healthz` and `stats`. `retrying` is the part of
/// `pending` that failed before; `oldest_pending_age_ms` is how long the
/// longest-waiting ready event has been claimable.
#[derive(Debug, Default, Clone, Serialize, PartialEq, Eq)]
pub struct Counts {
    pub pending: i64,
    pub claimed: i64,
    pub retrying: i64,
    pub dead: i64,
    pub oldest_pending_age_ms: Option<i64>,
}

pub async fn counts(store: &Store, now: i64) -> Result<Counts> {
    store
        .0
        .read(&Scope::default(), move |db| {
            Ok(db.query_row(
                "SELECT coalesce(sum(state='pending'),0),coalesce(sum(state='claimed'),0),coalesce(sum(state='pending' AND attempts>0),0),coalesce(sum(state='dead'),0),(SELECT min(next_attempt_at_ms) FROM dispatch WHERE state='pending') FROM dispatch",
                [],
                |r| {
                    Ok(Counts {
                        pending: r.get(0)?,
                        claimed: r.get(1)?,
                        retrying: r.get(2)?,
                        dead: r.get(3)?,
                        oldest_pending_age_ms: r
                            .get::<_, Option<i64>>(4)?
                            .map(|oldest| (now - oldest).max(0)),
                    })
                },
            )?)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_caps_and_jitters_within_20_percent() {
        let policy = Policy::default();
        for (attempts, nominal) in [
            (1, 30_000),
            (2, 60_000),
            (3, 120_000),
            (6, 960_000),
            (7, 1_800_000),
            (60, 1_800_000),
        ] {
            assert_eq!(backoff_ms(&policy, attempts, 0.5), nominal, "{attempts}");
            assert_eq!(backoff_ms(&policy, attempts, 0.0), nominal * 8 / 10);
            assert_eq!(
                backoff_ms(&policy, attempts, 0.999_999_9),
                nominal * 12 / 10
            );
        }
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let delay = backoff_ms(&policy, 2, unit().unwrap());
            assert!((48_000..=72_000).contains(&delay), "{delay}");
            seen.insert(delay);
        }
        assert!(seen.len() > 10, "jitter varies");
        assert_eq!(token().unwrap().len(), 32);
        assert_ne!(token().unwrap(), token().unwrap());
    }
}
