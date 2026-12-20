-- factory-relay-pull/migrations/002_dispatch.sql  (SQLite, user_version 1 -> 2)
-- Local copy of the relay events + the dispatch queue that downstream layers
-- claim from. STRICT tables, UTC milliseconds, same style as 001.sql.

ALTER TABLE events ADD COLUMN external_id TEXT;
ALTER TABLE events ADD COLUMN dedup_key   TEXT;
ALTER TABLE events ADD COLUMN media_error TEXT;
-- Partial: rows ingested before this migration have no key until a resync
-- (see RELIABILITY.md, "Rollout") fills them with
-- ON CONFLICT(relay_id) DO UPDATE ... WHERE dedup_key IS NULL.
CREATE UNIQUE INDEX events_dedup_key ON events(dedup_key) WHERE dedup_key IS NOT NULL;

CREATE TABLE dispatch (
    relay_id            INTEGER PRIMARY KEY REFERENCES events(relay_id),
    state               TEXT    NOT NULL CHECK(state IN ('pending','claimed','done','dead')),
    attempts            INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    next_attempt_at_ms  INTEGER NOT NULL CHECK(next_attempt_at_ms >= 0),
    claim_token         TEXT,
    claimed_at_ms       INTEGER,
    lease_expires_at_ms INTEGER,
    last_error          TEXT CHECK(length(last_error) <= 2048),
    last_error_at_ms    INTEGER,
    done_at_ms          INTEGER,
    failed_at_ms        INTEGER,                     -- set when state = 'dead'
    replayed_count      INTEGER NOT NULL DEFAULT 0,
    CHECK ((state = 'claimed') = (claim_token IS NOT NULL AND lease_expires_at_ms IS NOT NULL))
) STRICT;
CREATE INDEX dispatch_ready  ON dispatch(next_attempt_at_ms, relay_id) WHERE state = 'pending';
CREATE INDEX dispatch_leases ON dispatch(lease_expires_at_ms)          WHERE state = 'claimed';
CREATE INDEX dispatch_dead   ON dispatch(failed_at_ms)                 WHERE state = 'dead';

-- Everything already ingested was handled before the queue existed: mark it
-- done so the first start never re-dispatches history. (Re-dispatch on purpose
-- with: factory-relay-pull dlq requeue --from-id N)
INSERT INTO dispatch(relay_id, state, attempts, next_attempt_at_ms, done_at_ms)
SELECT relay_id, 'done', 0, ingested_at_ms, ingested_at_ms FROM events;

-- Ingest-side poison tracking (a page that keeps failing on one event's media).
CREATE TABLE ingest_attempts (
    relay_id         INTEGER PRIMARY KEY,
    attempts         INTEGER NOT NULL CHECK(attempts >= 1),
    last_error       TEXT NOT NULL CHECK(length(last_error) <= 2048),
    last_error_at_ms INTEGER NOT NULL
) STRICT;
