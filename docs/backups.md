# SQLite backups (MET-74)

On factory-gpu every run makes verified local snapshots, applies local
retention, then uploads an age-encrypted copy of the run to Cloudflare R2
(bucket `factory-sqlite-backups`). A run succeeds only when all three finish.
The rsync replica on factory-console is **optional and off by default**. See
[off-site backups](offsite-backups.md) for the R2 design, keys, restore drills
and monitoring.

`deploy/backup/` backs up running services without copying live SQLite files.
Root uses SQLite's `.backup` API (including committed WAL data), requires exactly
`ok` from `PRAGMA integrity_check`, compresses with zstd, and publishes a SHA-256
sidecar. Failed snapshots never become successful status entries. The databases are:

- factory-gpu: `meter`, `/srv/factory/meter/meter.db`; `requests`,
  `/var/lib/factory-api/requests.db`; `pricing`,
  `/var/lib/factory-api/pricing.db`; `ups-control`,
  `/var/lib/factory-ups-control/audit.db`; `atuin`,
  `/var/lib/atuin/atuin.db`; `ci`, `/var/lib/factory-api/ci.db` (CI
  history, see [CI](ci.md#backup)); and `history`,
  `/var/lib/factory-api/history.db` (per-node series, filesystem use and deploy
  events, see [devices](devices.md#persisted-series)). Follow the
  [Atuin handoff](agent-host-handoff.md) before updating backup configuration.
  `atuin`, `ci` and `history` are `OPTIONAL_DBS`:
  their services create them at runtime, so until the file exists the run logs
  `Skipping <name>` and backs up the rest; restore checks and retention skip
  them until their archive tree exists. Once the file exists it is backed up
  like any other DB, and a failed snapshot fails the run.
  relay-pull was retired on Dec 30, 2026 and is no longer backed up. Its old
  archive tree, `<host>/relay-pull/` with its `media/` mirror, stays on disk
  and in R2 until its normal expiry: no run snapshots, prunes or
  restore-checks it.
- factory-console: no originating DBs. It is a receiver only, and holds GPU
  replicas only while GPU sets `PEER_PUSH_ENABLED=1`. Its retained API DBs and
  old snapshots are rollback data, never pushed/pruned by the receiver-only
  timer. Its local status becomes `{}`.

Snapshots are `/var/backups/factory-db/<host>/<db>/<UTC-timestamp>.db.zst` with
adjacent `.sha256` files. Retention prunes only `.db.zst` copies of the
configured DBs, and the optional peer push copies the whole tree. Local
snapshots are root-owned and read-only to the `factory-backup` group.

## One run, in order

1. Snapshot every DB. Any snapshot failure exits nonzero before any upload or
   retention, so no tree loses a copy.
2. Local retention. Each DB keeps the newest copy on each of the seven newest
   available daily dates plus the four newest available Sunday copies (UTC
   dates). Overlap counts once, reruns do not consume daily slots, and the
   newest copy is never pruned. Retention runs only when every DB has today's
   complete, checksummed copy. DB status entries succeed here.
3. R2 push (`R2_ENABLED`, default 1 on factory-gpu). `offsite.py` encrypts the
   run's snapshots to `v1/daily/factory-gpu/<db>/<stamp>.tar.age` plus a
   `.sha256`, with `If-None-Match: *`. Failure is **fatal**: the run exits
   nonzero with `ERROR: R2 push ... failed` and `r2.state` is `failed`, after
   the local snapshots and retention above have completed.
4. Peer push (`PEER_PUSH_ENABLED`, default 0). Only when enabled, the
   `factory-backup` user rsyncs the local tree to the peer
   (`rsync -a --partial -e ssh` over Tailscale SSH, never `--delete`) and asks
   the receiver to prune its replica. It runs after R2, so an unreachable
   factory-console never blocks the off-site copy. Its failure is recorded
   only on the `peer` entry and also exits nonzero.

Settings live in the root-owned `/etc/factory-backup/nodes.conf`. Operator
overrides go in `/etc/factory-backup/r2.conf` (for example
`PEER_PUSH_ENABLED=1` or `R2_ENABLED=0`); the installer never writes it and
configuration rollback never touches it. Autodeploy's `backup` update
installs the repo's `nodes.conf` with the scripts, so a DB list change reaches
factory-gpu without rerunning the installer; it never touches `r2.conf`.

The oneshot service runs as root at 03:15 on factory-gpu (03:45 on
factory-console), in each host's local timezone, with `RandomizedDelaySec=10m`
and `Persistent=true`. It loads the R2 key with `LoadCredential=factory-r2`
from `/etc/credstore/factory-r2`. The unit is ordered after
`tailscaled.service` only when the peer push is enabled.

## Status

`/var/lib/factory-backup/status.json` is atomically replaced. It has one
top-level entry per local DB: `last_success_ms`, `last_attempt_ms`,
`size_bytes` (compressed), `integrity` (`ok`, `failed`, or null before
checking), and `error` (string or null). A DB succeeds once its snapshot is
verified and local retention ran; failures preserve `last_success_ms`.

Each enabled copy target has its own entry: `r2` and, when enabled, `peer`.
Both have `state` (`pending`, `ok` or `failed`), `last_attempt_ms`,
`last_success_ms`, `recovery_point_ms` (the snapshot generation's UTC time) and
`error`. A failed target keeps its previous success and recovery point. A
disabled target's entry disappears on the next run. Every failure exits
nonzero for systemd/journald. The root lock is
`/var/backups/factory-db/.backup.lock`.

On factory-gpu the backup also publishes a copy to
`/var/lib/factory-backup-status/status.json` (`PUBLISHED_STATUS` in
`deploy/backup/nodes.conf`), which factory-api reads for `backup:status`: any
entry's `error`, a stale DB `last_success_ms`, a stale `r2.recovery_point_ms`
or a stuck pending marker raises the warning. factory-console publishes none.
Inspect with:

```sh
sudo cat /var/lib/factory-backup/status.json
systemctl list-timers factory-backup.timer
journalctl -u factory-backup.service
```

## Install on factory-gpu (Devon)

Do not run the installer during development. No application service is stopped
or restarted by installation or backups. factory-gpu needs systemd, SQLite CLI,
zstd, rsync, Python 3.11+ with `venv`, and
standard Ubuntu coreutils/util-linux/account tools. It does not need ssh,
tailscale, known_hosts, a replica directory or anything on factory-console:

```sh
sudo apt-get install sqlite3 zstd rsync python3 python3-venv
```

Run everything from the deployed checkout, `/home/agent/work/factory`, after a
fast-forward of `main` as `agent`. First the read-only preflight:

```sh
sudo bash /home/agent/work/factory/deploy/backup/install-backup.sh --check-only
```

It changes nothing and lists every problem with a one-line fix: missing
commands or DBs, unit drop-ins, a masked or running unit, the R2 runtime
`/opt/factory-backup-r2` (`boto3==1.43.118`, `pyrage==1.4.0`), the age
recipient `/etc/factory-backup/age-recipient.txt` (one valid `age1...`
X25519 recipient), the credential at the first `factory-r2` match in systemd's
credstore path (normally `/etc/credstore/factory-r2`: root-owned, mode 0600,
JSON with non-empty `access_key_id` and `secret_access_key`; values are never
printed), and the R2 endpoint and bucket. Two helpers fix the operator files:

- `sudo bash deploy/backup/init-offsite-keys.sh` writes a new age recipient,
  keeps the private identity in `/root/factory-backup-age-identity.txt`
  (0600) and tells you to move it into 1Password and `shred -u` it. It never
  overwrites either file. If the 1Password identity "Factory SQLite backup age
  identity" should stay in use, write its `recipient` field to the recipient
  file instead.
- `sudo bash deploy/backup/set-r2-credential.sh` reads the access key id and
  secret with hidden prompts (never argv, environment or history) and writes
  `/etc/credstore/factory-r2`. Use `--replace` to rotate.

Then install:

```sh
sudo bash /home/agent/work/factory/deploy/backup/install-backup.sh
```

After the preflight passes it snapshots the current configuration (it prints
`rollback-backup-config.sh SNAPSHOT`), runs `reset-failed` on a failed backup
service or timer, installs the R2 runtime itself if it is missing or does not
match the lock, stops (never disables) the timer, installs the scripts in
`/usr/local/lib/factory-backup` and the config at
`/etc/factory-backup/nodes.conf`, and checks filesystem access as
`factory-backup`. It then runs one backup through systemd
(`systemctl start factory-backup.service`), runs `restore-check.sh local`, and
finishes with `systemctl enable --now factory-backup.timer`. A failure before
the units are installed leaves the old timer as it was; a failure after that
still enables and starts the timer, so daily local snapshots keep running.
`--prepare-only` stops after the access check and leaves the timer as it was.
No firewall, Tailscale policy or live DB is changed. Rerun after fixing any
reported failure.

### Optional factory-console replica

To also keep an rsync replica on factory-console, set `PEER_PUSH_ENABLED=1` in
`/etc/factory-backup/r2.conf` on factory-gpu and install on both nodes
(factory-console is always a receiver). The peer path then needs active
tailscaled with Tailscale SSH, the OpenSSH client and this rule in the
tailnet policy (`accept`, not interactive `check`):

```json
{
  "action": "accept",
  "src": ["tag:factory"],
  "dst": ["tag:factory"],
  "users": ["factory-backup"]
}
```

Install factory-console first, then factory-gpu, then run
`sudo /usr/local/lib/factory-backup/restore-check.sh all` on each. Only the
dedicated, password-locked system user `factory-backup` runs peer network
operations. Incoming replicas live at `/srv/factory/backups/replica` on
factory-gpu and `/var/backups/factory-replica` on factory-console, under
`<source-host>/<db>/`, mode 0700 and owned by `factory-backup`, whose home is
`/var/lib/factory-backup` (0700). The immediate replica parents are root-owned
0711. No sudo permissions or SSH keys are granted; `/bin/sh` supports rsync
remote commands. Every SSH operation sets
`-o UserKnownHostsFile=/var/lib/factory-backup/known_hosts` and
`-o StrictHostKeyChecking=accept-new`; first-use keys are recorded over the
trusted tailnet and changed keys still fail. With the peer push off, none of
these paths, the known_hosts file or the SSH checks are created or required.

## Read-only restore checks and manual recovery

`restore-check.sh [local|replica|all]` (default `all`) verifies the checksum of
the newest copy of every selected DB, decompresses only into a temporary
directory, checks integrity, and prints row counts for every table (including
quoted table names). Missing/corrupt copies fail; it **never replaces live DBs**.
Use `local` on factory-gpu; `replica` and `all` check received copies only when the peer push is enabled.

Manual restoration is an explicit administrator action. Choose a verified copy
from local snapshots, an R2 restore ([off-site backups](offsite-backups.md)) or, when enabled, received replicas, and retain its sidecar. For
meter use service/user `meter` and `/srv/factory/meter/meter.db`; for either
API DB use service/user `factory-api` on factory-gpu and its corresponding path above.
Restore requests and pricing together when recovering the API.
Run the following in a root Bash shell, setting the three paths/names first.
`set -e` ensures a bad checksum or integrity result stops before replacement:

```sh
set -euo pipefail
service=meter
database=/srv/factory/meter/meter.db
archive='/var/backups/factory-db/factory-gpu/meter/<UTC-timestamp>.db.zst'
systemctl stop factory-backup.timer factory-backup.service
systemctl stop "$service.service"  # meter only; does not stop Ollama
(cd "$(dirname "$archive")" && sha256sum --strict -c "$(basename "$archive").sha256")
temporary=$(mktemp -d "$(dirname "$database")/.restore.XXXXXX")
zstd -d "$archive" -o "$temporary/verified.db"
test "$(sqlite3 -readonly "$temporary/verified.db" 'PRAGMA integrity_check;')" = ok
chown "$service:$service" "$temporary/verified.db"
chmod 0600 "$temporary/verified.db"
# Keep the old DB and any WAL/SHM together; never replay stale WAL onto a restore.
recovery=/var/backups/factory-db/pre-restore-$(date -u +%Y%m%dT%H%M%S.%NZ)
mkdir -m 0700 "$recovery"
printf 'Pre-restore originals: %s\n' "$recovery"
for file in "$database" "$database-wal" "$database-shm"; do
  if test -e "$file"; then mv -- "$file" "$recovery/"; fi
done
mv -- "$temporary/verified.db" "$database"
rmdir "$temporary"
systemctl start "$service.service"
systemctl start factory-backup.timer
```

Do not restart the application between replacing requests and pricing when
restoring both. Before starting the current factory-api binary, requests.db must
be v4 and pricing.db v1. An older requests backup requires a fresh verified
snapshot and `factory-api migrate --requests-db /var/lib/factory-api/requests.db`
as the service user while stopped; never relabel `user_version` manually. A v4
restore needs no migration. Check its health endpoint and replay coverage before
declaring recovery complete.
If any step fails, keep services stopped until the paths/error are reviewed;
the originals remain at the printed/selected recovery location.

## Backup development checks (no root)

```sh
python3 -B deploy/backup/test-backup.py
python3 -B deploy/backup/test-offsite-runtime.py
uvx --from 'moto[server]==5.2.4' --with 'pyrage==1.4.0' --with 'boto3==1.43.118' python -B deploy/backup/test-offsite.py
shellcheck -x deploy/backup/*.sh deploy/backup/nodes.conf
```

`test-backup.py` runs the real scripts with local rsync, sample WAL databases
and active writers. It verifies transaction consistency, integrity,
compression, checksums, exact survivors of 40 dated copies, same-day reruns,
Sunday retention, status, read-only restore output, and no deletion on
missing/corrupt DBs or incomplete incoming copies. It covers the default
no-peer run (no ssh, runuser, replica or known_hosts), a failed peer push that
still completes local snapshots and retention, and the installer: `--check-only`
changing nothing while naming each missing runtime, credential, recipient or
endpoint with its fix, a full install over a failed service and unlinked timer,
and peer-enabled installs that need ssh and tailscale. It also exercises
kernel-enforced traversal/write failures, unsafe known_hosts links, repeatable
account migration on both node configurations, and the credential helper.
`test-offsite.py` covers R2 by default, R2 failure as a fatal exit after local
success, a failed peer that still uploads to R2, restore drills, recipient
validation against pyrage, and `init-offsite-keys.sh`. Account administration
and uid/gid changes are modelled without root; directory modes, key migration,
access probes and data preservation use the real filesystem.
Development overrides are `BACKUP_HOST`, `BACKUP_HOME`, `METER_DB`, `REQUESTS_DB`,
`PRICING_DB`, `LOCAL_ROOT`, `REPLICA_ROOT`, `PEER_REPLICA_ROOT`, `STATUS_FILE`,
`R2_ENABLED`, `PEER_PUSH_ENABLED`, and `BACKUP_TRANSPORT=local`. `BACKUP_CONFIG`
selects a trusted alternative config. The installer clears development
overrides and always uses real node defaults plus `r2.conf`. These unprivileged
checks do not prove production root permissions, credential delivery or R2
access; the immediate systemd backup and restore checks do that.
