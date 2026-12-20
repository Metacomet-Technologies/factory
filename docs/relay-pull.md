# Relay pull daemon (Layer 1)

`factory-relay-pull` copies every event from the relay
(`https://relay.devongarbalosa.com`) into SQLite on factory-gpu, downloads the
event's media, and acks each event on the relay once it is stored. Later layers
read the local copy through a read-only API on `127.0.0.1:8091`, never the relay.

The daemon runs as the `factory-relay-pull` system user from
`deploy/relay-pull/factory-relay-pull.service`. Devon installs it; agents do not.

## A crash loses no event

Every pull handles one page of up to 100 events in this order:

1. `GET /api/relay/events?after_id=<cursor>&limit=100`.
2. Download each `r2_keys` file to `/var/lib/factory-relay-pull/media/<key>`:
   stream to a `.partial` file, check the byte count against `content-length`
   (20 MiB maximum), fsync, rename. A file already recorded with the same size
   and SHA-256 is not fetched again.
3. In one SQLite transaction, insert the events, record the media and move the
   cursor to the highest ingested relay id. An id already stored is never
   ingested twice.
4. Only after that commit, `POST /api/relay/events/ack` with `{"ids": [...]}`
   for every stored event the relay has not acked, in chunks of up to 1000.

A crash before step 3 fetches the same page again. A crash or failed ack after
step 3 leaves the events stored with `relay_acked_at_ms` NULL, and the next
cycle acks them. When the relay reports `has_more`, the next page follows at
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
| `events` | One row per relay id: source, event type, `received_at_ms`, the payload exactly as the relay sent it, `r2_keys`, `ingested_at_ms`, `relay_acked_at_ms` | Kept indefinitely; volume is a few messages a day |
| `media` | One row per R2 key: relay event id, path under the media root, size, SHA-256, content type, ETag, `downloaded_at_ms` | Kept with its files |
| `cursor` | One row: the highest ingested relay id | Single row |

`relay_acked_at_ms` is the relay's `acked_at_ms` when an event arrived already
acked, otherwise the time this daemon's ack succeeded. Media paths are the R2
key itself, relative to the media root, after validation: no empty or `.`/`..`
segments, no leading `/`, no backslash or control character, and the resolved
directory must stay inside the root.

Resend events carry their attachment metadata in `payload.data.attachments`
with no R2 media. They are stored as-is, and this layer downloads no Resend
attachments.

## Local API on 127.0.0.1:8091

Port 8091 is the next free port after ups-control's 8090 (factory-api is 8080);
no other service or sandbox shim uses it. The installer refuses to start when
another process listens there. All routes are GET; there are no write routes.

- `GET /healthz`: `status`, build `version`/`git_sha`/`git_dirty`, `cursor`,
  `counts` (`events`, `unacked`, `media`), `last_success_ms`,
  `last_attempt_ms`, `last_error`, `last_error_ms`, `consecutive_failures`.
  `status` is `ok` while the process serves; read `last_error` and
  `consecutive_failures` for pull health.
- `GET /events?after_id=&source=&limit=`: the relay's page shape from the local
  copy (`limit` 1 to 100, default 50; `source` `resend` or `telegram`);
  `acked_at_ms` is `relay_acked_at_ms`.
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

The installer refuses a binary not built from the clean checkout it lives in,
creates the `factory-relay-pull` system user, snapshots the current binary,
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
- A media key that returns 404 fails its whole page, which retries with
  backoff and shows in `last_error`; later events wait behind it.
- The off-site R2 backup prototype uploads databases only, not media.
