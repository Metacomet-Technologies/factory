# Relay dispatch daemon

`factory-relay-dispatch` claims the local relay-pull queue and makes one
webhook delivery attempt per event. Devon installs and updates it by hand on
factory-gpu. The component manifest exposes status/logs and fingerprints;
autodeploy skips it and `factory-ctl deploy`/`factory-deploy` refuse it.
No installer builds as root or contacts an automation webhook.

## Queue and delivery contract

The workspace uses `relay-pull/` and `relay-dispatch/`, without a `crates/`
prefix. The authoritative API is `relay-pull/src/dispatch.rs` plus
`relay-pull/src/api.rs`, documented in [relay-pull.md](relay-pull.md).

The HTTP-over-UDS API matches the proposed claim/ack/nack/extend shapes, with
two details: `idempotency_key` can be null for older events, and flattened
claims have `id`, `r2_keys`, `event_type`, `acked_at_ms`, `external_id`,
`dedup_key`, `media_error`, not `media` objects. Resend's stored envelope has
`payload.type = "email.received"` and recipients at `payload.data.to`.

Each claim requests `limit=10`, `lease_ms=120000`. At most ten deliveries run
concurrently, each with a 15-second total HTTP timeout. There is no local
retry, redirect following or proxy environment inheritance. Full batches
claim again immediately; partial/empty claims and claim errors sleep the poll
interval. SIGTERM/SIGINT cancel pending work and leave unsettled leases to
expire, without acking/nacking abandoned events. A lost claim reply likewise
leaves its leases alone. No lease extensions are needed. An unexpectedly short
lease (under 20 seconds remaining) is abandoned before starting delivery.

The consumer receives JSON with exactly these fields:

```json
{"relay_id":42,"idempotency_key":"relay:42","source":"telegram","received_at_ms":12345,"route":"chief_of_staff","payload":{},"media":[{"key":"telegram/42/photo.jpg","path":"telegram/42/photo.jpg"}]}
```

Consumers must deduplicate on `idempotency_key`. The original non-null key is
passed unchanged. A null key becomes `relay:<relay_id>` (for example
`relay:42`), stable across attempts and DLQ replay. Media paths are relative
to relay-pull's `/var/lib/factory-relay-pull/media/`, derived from `r2_keys`;
they are references, not public download URLs or accessible local files on
Cursor. No file is opened or uploaded. Resend attachments remain metadata in
the original payload. Bodies over 256 KiB are permanently nacked, never sent.

Each request has `Content-Type: application/json`, `Authorization: Bearer <key>`
and `X-Automation-Key: <key>`. Keys come only from the systemd credential
directory at startup, with trailing CR/LF removed. Neither the key nor headers
are logged. Error response text is bounded to 8 KiB before parsing, credential
values are redacted before clipping to 200 characters, and control characters
are removed. Unreadable/oversized responses omit text; network errors never
include a URL or underlying client diagnostic.

- Any 2xx: ack the event, individually.
- HTTP 400, 413 or 422: nack with `permanent:true`.
- All other statuses (including 401/403/404/408/409/410/429/5xx and redirects),
  network errors and timeouts: transient nack, omitting `permanent`.
- Ack/nack 409: log lost lease, with no retry or new delivery.
- Failed settlement: log and leave the lease to expire; never redeliver locally.

## Routing is deterministic

Telegram uses `telegram.route`, default `chief_of_staff`. Resend walks
`payload.data.to` in its original array order (a string is one recipient),
skipping non-strings. It trims whitespace, extracts `Name <mailbox>` and
compares ASCII-case-insensitively. The **first matching recipient in envelope
order wins**, not TOML order. Duplicate normalized config addresses are refused.

Unmatched defaults to `ack_and_log`: no webhook, error-level log and a health
counter, then ack. Alternatives are `nack` or `route:<name>`.
An absent route, empty URL, or unreadable/empty/invalid credential makes a route
unconfigured. Its default is transient nack with `route NAME unconfigured`;
`unconfigured_route = "ack_and_log"` explicitly discards it with a loud log.
The daemon stays alive either way, and health exposes missing configuration.

Relay-pull owns exponential backoff and the five-claim DLQ policy. This bounds
repeated configuration failures without losing the event: configure the route,
then use `dlq replay`. An ack can be lost after a successful delivery, which is
why consumer dedupe is required. Inspect/replay on factory-gpu as Devon:

```sh copy Copy DLQ Commands
sudo -u factory-relay-pull /usr/local/bin/factory-relay-pull dlq list --json
sudo -u factory-relay-pull /usr/local/bin/factory-relay-pull dlq replay 42
```

## Configuration contains no secrets

Default `/etc/factory-relay-dispatch/routes.toml`; `--config` overrides
`FACTORY_RELAY_DISPATCH_CONFIG`. `--socket` overrides
`FACTORY_RELAY_DISPATCH_SOCKET`, then the TOML socket. Config is root-owned,
service-group-readable 0640; its directory is 0750. Credentials are root:root
0600 in a root:root 0700 directory. The repository example intentionally starts
unconfigured; replace empty URLs through the stdin installer:

```toml
[dispatch]
socket = "/run/factory-relay-pull/dispatch.sock"
poll_interval_ms = 1500
healthz_addr = "127.0.0.1:8092"
unmatched = "ack_and_log"
unconfigured_route = "nack"

[telegram]
route = "chief_of_staff"

[resend.recipients]
"bills@devongarbalosa.com" = "inbox_scout"
"home@devongarbalosa.com" = "chief_of_staff"
"finance@devongarbalosa.com" = "chief_of_staff"

[routes.inbox_scout]
url = ""
credential = "inbox_scout"

[routes.chief_of_staff]
url = ""
credential = "chief_of_staff"
```

Configured URLs look like
`https://api2.cursor.sh/automations/webhook/<automation-id>`. Route and credential
names allow 1–64 ASCII letters/digits/underscores/hyphens. URLs require HTTPS;
numeric loopback HTTP is accepted only for local tests. Poll interval must be
positive and health must bind loopback. Unknown fields fail startup without
echoing config contents.

## Health reports gaps without exposing keys

`GET http://127.0.0.1:8092/healthz` returns HTTP 200; all other methods are 405.
Only loopback addresses are accepted (`healthz_addr` can change address/port).

| Field | Shape and meaning |
| --- | --- |
| `status` | `ok` or `degraded`; degraded if any route is unconfigured or any error has been recorded since startup |
| `routes_configured` | Object mapping route name to boolean, e.g. `{"chief_of_staff":true,"inbox_scout":false}`; includes declared and referenced routes, but no URL, credential name or key |
| `claimed_total` | Events received in successful claims since startup |
| `acked_total` | Successful queue acks, including deliberate discards; lost leases excluded |
| `nacked_total` | Successful queue nacks, permanent or transient |
| `unmatched_total` | Events with no source/recipient match, regardless of unmatched policy |
| `last_claim_at_ms` | UTC milliseconds of last valid claim, even an empty one; null until then |
| `last_error` | Last short redacted failure, including auth failures; null initially, retained until restart |

Counters reset at restart. A historic error keeps `status=degraded`; use its
text and relay-pull queue state to distinguish a recovered incident from an
active one. The installer accepts `ok` or `degraded` so one missing route does
not prevent the other from running. It probes as the service user, never root.

## Devon builds and installs on factory-gpu

These are **commands for Devon**, never an instruction for an agent to SSH to
or execute on factory-gpu. Relay-pull must already be installed. The dedicated
`factory-relay-dispatch` user has supplementary group `factory-agents` for the
0660 socket, no root privileges, and the same sandbox hardening as relay-pull.

Run on factory-gpu as Devon. First update the clean checkout and build as agent:

```sh copy Copy Build Commands
sudo -u agent bash -lc 'cd /home/agent/work/factory && test -z "$(git status --porcelain)" && git pull --rebase origin main && cargo build --release --locked -p factory-relay-dispatch'
sudo bash /home/agent/work/factory/deploy/relay-dispatch/install-relay-dispatch.sh /home/agent/work/factory/target/release/factory-relay-dispatch --check-only
```

In Cursor's Automations UI, open/create `inbox_scout` and `chief_of_staff`,
enable each webhook trigger, and copy its exact URL and webhook key. Make each
automation deduplicate using the request body's `idempotency_key`.
In 1Password's **Factory** vault, create items
`factory-relay-dispatch-inbox_scout` and `factory-relay-dispatch-chief_of_staff`.
Each needs a concealed multiline field called `dispatch_stdin`, with **exactly
two lines: URL first, key second**. These item/field names are the convention
for the commands below, not a claim that the items already exist.

Authenticate 1Password first (`opin` instead of `op` in Devon's SSH environment
if needed) and prime sudo so its password prompt cannot consume the pipe.
The first command can install binary and first route together; the second
adds the other route without replacing the binary. No secrets appear in argv:

```sh copy Copy Route Install Commands
sudo -v
op read 'op://Factory/factory-relay-dispatch-inbox_scout/dispatch_stdin' | sudo bash /home/agent/work/factory/deploy/relay-dispatch/install-relay-dispatch.sh /home/agent/work/factory/target/release/factory-relay-dispatch --route inbox_scout --stdin
op read 'op://Factory/factory-relay-dispatch-chief_of_staff/dispatch_stdin' | sudo bash /home/agent/work/factory/deploy/relay-dispatch/install-relay-dispatch.sh --route chief_of_staff --stdin
curl -fsS http://127.0.0.1:8092/healthz
```

Alternatively install the binary alone with the same first installer command
without `--route ... --stdin`. Both routes start unconfigured and transiently
nack until configured. Do not leave them that way longer than necessary.

The installer performs read-only preflight (`--check-only` changes nothing),
verifies a clean checkout and matching embedded build SHA, snapshots binary,
rendered unit, config, credentials and unit state under root-only
`/var/backups/factory-relay-dispatch/<timestamp>.<suffix>`, installs, enables,
restarts and probes. Snapshots contain keys: do not share them. Repeating a
route install preserves other routes and recipient mappings. The unit is
rendered with one `LoadCredential=NAME:/etc/factory-relay-dispatch/credentials/NAME`
for each available credential; absent files are omitted, preventing systemd
from failing before the daemon can report an unconfigured route. Rerun the
installer after adding/removing credentials manually. Do not copy the static
unit directly if either credential file is missing.

## Rotation, rollback and troubleshooting

Update the route's key in Cursor and its 1Password field, then rerun its
`--route NAME --stdin` command. Keys/config load only at startup; there is no
SIGHUP reload. Reinstalling with just a prebuilt binary preserves routing and
keys, and restarts to read them. Backoff/DLQ bounds failures during rotation.

Rollback restores keys too, including deleting config created by a first
install; it first snapshots the displaced deployment. Devon runs:

```sh copy Copy Rollback Command
sudo bash /home/agent/work/factory/deploy/relay-dispatch/rollback-relay-dispatch.sh /var/backups/factory-relay-dispatch/<timestamp>.<suffix>
```

For status and redacted logs, Devon runs:

```sh copy Copy Troubleshooting Commands
/home/agent/work/factory/scripts/factory-ctl status
/home/agent/work/factory/scripts/factory-ctl logs relay-dispatch
curl -fsS http://127.0.0.1:8092/healthz
sudo systemctl status factory-relay-pull.service factory-relay-dispatch.service
```

If claims fail, check relay-pull's service/socket and the `factory-agents`
group. If a route is false, rerun its stdin install and verify permissions
without printing the key. HTTP 401/403 means the automation's key/URL wiring
needs review, not a permanent nack. HTTP 400/413/422 goes directly to DLQ;
correct the consumer contract/size before replay. A port collision fails
preflight; change `healthz_addr` to another loopback port and reinstall.

## Hermetic verification

`cargo test -p factory-relay-dispatch` runs a real daemon process against a
mock Unix queue and ephemeral loopback webhooks with temp credentials. It
checks routing/string/array/display-name parsing, headers/body, size cap,
single attempts, response classification, redaction, timeout, stale ack,
missing credentials, health methods, polling and SIGTERM/SIGINT. No test calls
a real automation. `python3 -B deploy/relay-dispatch/test-install.py` exercises
installer/rotation/rollback and refusals using fake host/accounts/systemd.
`scripts/check-all.sh` includes both via the shared workspace/deploy discovery.
