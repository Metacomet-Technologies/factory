# Relay pull daemon (Layer 1)

`factory-relay-pull` copies every event from the relay
(`https://relay.devongarbalosa.com`) into SQLite on factory-gpu, downloads the
event's media, and acks each event on the relay once it is stored. Later layers
read the local copy through a read-only API on `127.0.0.1:8091`, never the relay,
and claim events to act on from the dispatch queue on the Unix socket
`/run/factory-relay-pull/dispatch.sock`.

The daemon runs as the `factory-relay-pull` system user from
`deploy/relay-pull/factory-relay-pull.service`. Devon installs it; agents do not.

## A crash loses no event

Every pull handles one page of up to 100 events in this order:

1. `GET /api/relay/events?after_id=<cursor>&limit=100`.
2. Download each `r2_keys` file to `/var/lib/factory-relay-pull/media/<key>`:
   stream to a `.partial` file, check the byte count against `content-length`
   (20 MiB maximum), fsync, rename. A file already recorded with the same size
   and SHA-256 is not fetched again.
3. In one SQLite transaction, insert the events with a `pending` dispatch row
   each, record the media and move the cursor to the last relay id of the page.
   An id already stored is never ingested twice (it only gains a missing
   dedup key, see `resync`), and an event whose `dedup_key` is already stored
   under another id is skipped. An id stored with a *different* dedup key fails
   the page with an error-level `relay id collision` and stores nothing.
4. Only after that commit, `POST /api/relay/events/ack` with `{"ids": [...]}`
   for the page's events the relay has not acked (duplicates by key included,
   straight from the page) and every stored event not yet acked, in chunks of
   up to 1000.

A crash before step 3 fetches the same page again. A crash or failed ack after
step 3 leaves the events stored with `relay_acked_at_ms` NULL, and the next
cycle acks them.

A media download that fails (a 404, a truncated body, a timeout) counts one
try for its event in `ingest_attempts`; the events before it are still stored
and acked, and the page resumes at that event next cycle. On the fifth try the
event is stored without the failed media: `events.media_error` and its
dispatch row's `last_error` say `media: <key>: <error>`, the row starts
`dead`, and the page goes on. `dlq replay` fetches the media again before
making it `pending`. 401, 503 and 429 are the relay's problem, not the
event's, and count no try. When the relay reports `has_more`, the next page follows at
once; otherwise the daemon waits 10 s (`--interval-secs`). Network errors, 429
and 5xx back off exponentially with full jitter, from 1 s to 5 min, and honor
`Retry-After`. 401 (key or token refused) and 503 (relay not configured) log
at error level, because they need an operator, and back off the same way.

Every HTTP request, including each media download and each retry, carries a
new EdDSA JWT: header `{"alg":"EdDSA","typ":"JWT"}`, claims `iat`,
`exp = iat + 45` and a UUIDv4 `jti`. The relay refuses a replayed `jti`. The
Ed25519 key is the systemd credential `relay-pull-ed25519`, loaded from
`/etc/factory-relay-pull/relay-pull-ed25519.pem` (root:root 0600). The daemon
never logs the key or a token. For a local run, pass `--key-file` or set
`RELAY_PULL_KEY_FILE`, and point `--relay-url` at a test relay; plain http is
accepted only for loopback.

## Data

`/var/lib/factory-relay-pull/relay-pull.db` (WAL, STRICT tables, `user_version`
migrations from `relay-pull/migrations/`, timestamps in UTC milliseconds):

| Table | Holds | Retention |
| --- | --- | --- |
| `events` | One row per relay id: source, event type, `received_at_ms`, the payload exactly as the relay sent it, `r2_keys`, `ingested_at_ms`, `relay_acked_at_ms`, the relay's `external_id` and `dedup_key` (unique when set), `media_error` | Kept indefinitely; volume is a few messages a day |
| `media` | One row per R2 key: relay event id, path under the media root, size, SHA-256, content type, ETag, `downloaded_at_ms` | Kept with its files |
| `cursor` | One row: the highest ingested relay id | Single row |
| `dispatch` | One row per event to act on: `state` (`pending`, `claimed`, `done`, `dead`), `attempts`, `next_attempt_at_ms`, the claim's token and lease, `last_error`, `done_at_ms`, `failed_at_ms`, `replayed_count` | Kept with its event; `dlq purge` deletes old dead rows |
| `ingest_attempts` | One row per event whose media keeps failing: tries, last error | Deleted once the event is stored |

Migration 2 marked every event already stored `done`, so history is never
dispatched again by accident (`dlq requeue` does it on purpose). Rows stored
before it have no `dedup_key` until `resync --from-id 0` refetches them.

`relay_acked_at_ms` is the relay's `acked_at_ms` when an event arrived already
acked, otherwise the time this daemon's ack succeeded. Media paths are the R2
key itself, relative to the media root, after validation: no empty or `.`/`..`
segments, no leading `/`, no backslash or control character, and the resolved
directory must stay inside the root.

Resend events carry their attachment metadata in `payload.data.attachments`
with no R2 media. They are stored as-is, and this layer downloads no Resend
attachments.

## Dispatch queue

Downstream layers claim events from the queue, act on them, then ack. A claim
leases its events to one fresh 128-bit token. Attempts count claims, so a
consumer that crashes mid-event still uses up a try:

- ack: `done`. An event already `done` acks again as success.
- nack: `pending` again after min(30 s · 2^(attempts−1), 30 min) ±20% jitter;
  `dead` when `permanent` or after the 5th attempt.
- lease expires (default 2 min, `extend` pushes it): claimable again, or
  `dead` with `last_error` `lease expired` if that was the 5th attempt.

`--dispatch-max-attempts`, `--dispatch-base-ms`, `--dispatch-cap-ms` and
`--dispatch-lease-ms` (or `RELAY_PULL_DISPATCH_*`) change the policy. Use each
event's `idempotency_key` (its `dedup_key`) to make the action idempotent: an
event can be delivered again after a lost ack.

The socket is mode 0660, group `factory-agents` (`--socket-group`,
`RELAY_PULL_SOCKET_GROUP`; the daemon must be a member). Members of that group
can claim; nothing else can. Port 8091 serves none of these routes. All bodies
are JSON; errors are `{"ok": false, "error": ...}`.

| Route | Body | Reply |
| --- | --- | --- |
| `POST /dispatch/claim` | `{"limit": 1-100 (10), "lease_ms": 1000-3600000}` | `{"token", "lease_expires_at_ms", "events": [{"relay_id", "idempotency_key", "attempt", ...event}]}` |
| `POST /dispatch/ack` | `{"token", "ids": [...]}` | `{"ok", "acked", "stale": []}`; 409 when any id is stale (lease lost) |
| `POST /dispatch/nack` | `{"token", "id", "error", "permanent": false}` | `{"ok", "state", "next_attempt_at_ms"}`; 409 when the lease is lost |
| `POST /dispatch/extend` | `{"token", "ids": [...], "lease_ms"}` | `{"ok": true}`; 409 with `stale` |
| `GET /dlq` | | `{"dead": [...]}` |
| `POST /dlq/<id>/replay` | | Fetches missing media, then `pending`; 502 if the media still fails |

```sh
S=/run/factory-relay-pull/dispatch.sock
curl -fsS --unix-socket $S -X POST http://localhost/dispatch/claim -d '{"limit":10}'
curl -sS --unix-socket $S -X POST http://localhost/dispatch/ack -d '{"token":"<token>","ids":[42]}'
```

## CLI

Run as the service user; the commands open the database beside the running
daemon (WAL):

```sh
R='sudo -u factory-relay-pull /usr/local/bin/factory-relay-pull'
$R stats                              # cursor, counts, queue as JSON
$R dlq list [--json]
$R dlq replay <relay_id>... | --all   # dead -> pending, attempts 0, last_error kept
$R dlq requeue --from-id N [--force]  # done -> pending, to dispatch again; counts without --force
$R dlq purge --older-than 30d [--confirm]
$R resync --from-id N                 # rewind the cursor; the daemon refetches
```

`dlq replay` of an event stored without its media goes through the socket,
because only the daemon holds the relay key (the user must be in
`factory-agents`). `dlq purge` deletes only dead rows replayed at least once,
unless `--confirm`; the events stay. `resync` only rewinds: refetched events
are not stored or dispatched twice, gain a missing dedup key, and are acked
again only if the relay has them unacked.

## Local API on 127.0.0.1:8091

Port 8091 is the next free port after ups-control's 8090 (factory-api is 8080);
no other service or sandbox shim uses it. The installer refuses to start when
another process listens there. All routes are GET; there are no write routes.

- `GET /healthz`: `status`, build `version`/`git_sha`/`git_dirty`, `cursor`,
  `counts` (`events`, `unacked`, `media`), `last_success_ms`,
  `last_attempt_ms`, `last_error`, `last_error_ms`, `consecutive_failures`,
  `dispatch` (`pending`, `claimed`, `retrying` (the pending ones that failed
  before), `dead`, `oldest_pending_age_ms`: how long the oldest claimable
  event has waited), `relay` (`max_id`, `unacked`, `lag_ms` from the relay's
  `/api/relay/stats`, refreshed each cycle, best effort, null until it
  answers) and `alerts`. `status` is `ok` while the process serves; read
  `alerts` for health.

`alerts` lists, in this order: `dead_letters` (any dead row),
`oldest_pending` (over 10 min, so a consumer is down or missing),
`relay_lag` (the relay's oldest unacked event over 10 min) and
`consecutive_failures` (5 or more failed pulls).
- `GET /events?after_id=&source=&limit=`: the relay's page shape from the local
  copy (`limit` 1 to 100, default 50; `source` `resend` or `telegram`);
  `acked_at_ms` is `relay_acked_at_ms`, plus `external_id`, `dedup_key` and
  `media_error`.
- `GET /media/<key>`: a file recorded in `media`, by key (the key may contain
  `/`), with its content type, ETag and `X-Content-Type-Options: nosniff`.
  Anything not recorded is 404; no filesystem path is ever taken from the request.

```sh
curl -fsS http://127.0.0.1:8091/healthz
curl -fsS 'http://127.0.0.1:8091/events?source=telegram&limit=10'
journalctl -u factory-relay-pull.service -f
```

## Install (Devon, from the Mac)

The key must already be at `/etc/factory-relay-pull/relay-pull-ed25519.pem`,
root:root 0600; the installer checks its mode and owner and never reads it.
Build as agent from a clean, current checkout, check, then install:

```sh
gpu-ssh 'sudo -u agent bash -lc "cd /home/agent/work/factory && test -z \"\$(git status --porcelain)\" && git fetch origin && git merge --ff-only origin/main && cargo build --release --locked -p factory-relay-pull"'
gpu-ssh 'sudo bash /home/agent/work/factory/deploy/relay-pull/install-relay-pull.sh /home/agent/work/factory/target/release/factory-relay-pull --check-only'
gpu-ssh 'sudo bash /home/agent/work/factory/deploy/relay-pull/install-relay-pull.sh /home/agent/work/factory/target/release/factory-relay-pull'
gpu-ssh 'curl -fsS http://127.0.0.1:8091/healthz'
```

After the install that brings migration 2, fill the dedup keys of older rows
once: `gpu-ssh 'sudo -u factory-relay-pull /usr/local/bin/factory-relay-pull resync --from-id 0'`.
Add each consumer's user to `factory-agents` (`sudo usermod -aG factory-agents <user>`).

The installer refuses a binary not built from the clean checkout it lives in,
creates the `factory-agents` group if missing and the `factory-relay-pull`
system user, snapshots the current binary,
unit, unit state and (when present) the database into
`/var/backups/factory-relay-pull/<timestamp>.*`, installs, enables and
restarts the service, and requires a healthy `/healthz` as the service user.
The unit's `ExecStartPre` creates or migrates the database. The first pull
starts at `after_id=0` and ingests everything the relay holds. Reruns are safe.

Rollback restores the snapshot's binary, unit and enabled/running state. It
keeps the key, database, media and account, and never downgrades a newer schema:

```sh
gpu-ssh 'sudo bash /home/agent/work/factory/deploy/relay-pull/rollback-relay-pull.sh /var/backups/factory-relay-pull/<timestamp>.<suffix>'
```

The daemon is not part of `factory-deploy`: like ups-control and the devices
agent, it is installed by hand.

## Backups

The [MET-74 backup](backups.md) snapshots `relay-pull.db` with the other
factory-gpu databases and mirrors the media directory without deletes into
`/var/backups/factory-db/factory-gpu/relay-pull/media/`, which the peer push
copies to factory-console. `restore-check.sh` verifies every recorded media
file against the mirror. Install relay-pull first, then reinstall the backup
on factory-gpu and factory-console (`sudo bash deploy/backup/install-backup.sh`,
from the backup docs).

## Not covered yet

- Resend attachments are metadata only; downloading them is a follow-up.
- A duplicate-by-key event has no local row, so if its ack fails after the
  commit it stays unacked on the relay (`relay.unacked`) until a `resync`.
- The off-site R2 backup prototype uploads databases only, not media.
