# Devices

Phase 1 reads factory-gpu from the factory-api process. There is no second GPU
sample store.

Phase 2A (MET-219) lets enrolled remote devices, first factory-console, push
host samples to the same factory-api. Phase 2B (MET-220) is the factory-console
agent that pushes them; see
[Phase 2B: factory-console agent](#phase-2b-factory-console-agent). The contract is
[devices-ingest.md](devices-ingest.md); operations are in
[Phase 2A: remote devices](#phase-2a-remote-devices). factory-gpu is never
written remotely and its local flow is unchanged.

Phase 3 reads factory-kvm, the PiKVM V4 Mini satellite, from kvmd over SSH; see
[Phase 3: factory-kvm](#phase-3-factory-kvm).

Phase 5 runs the same agent on factory-mac, the Mac mini CI satellite, as a
launchd daemon; see [Phase 5: factory-mac](#phase-5-factory-mac).

## Sources

| Reading | Source |
| --- | --- |
| CPU, memory, load, disk I/O, network, uptime | `/proc` under `FACTORY_DEVICES_ROOT` (default `/`) |
| Filesystems, drives, temperatures, fans | `/sys` and mount info under the same root |
| Filesystem capacity in a fixture | `{root}/sys/fs/factory-mountstat` |
| GPU | live `GET /meter/gpu` through `AppState::gpu_current` |
| UPS | current summary only, with href `/ups` |
| Backup | `/var/lib/factory-backup-status/status.json` |
| Clock | `require_clock` |
| SMART | `{root}/var/lib/factory-devices/smart.json` |
| Unsafe shutdown count per drive | NVMe `unsafe_shutdowns` in the same SMART snapshot; omitted when absent |
| Pending updates, held packages | `apt list --upgradable`, `apt-mark showhold`, published in `{root}/var/lib/factory-devices/maintenance.json` |
| Maintenance services | `systemctl is-enabled unattended-upgrades.service`, `fstrim.timer`, `smartmontools.service` |
| Unattended auto-reboot | exact `Unattended-Upgrade::Automatic-Reboot` key from `apt-config dump` |
| Tailscale auto-update | only `AutoUpdate.Check` and `AutoUpdate.Apply` from `tailscale debug prefs` |
| Journal size | total file bytes under `/var/log/journal` |
| Reboot age | `/var/lib/factory-reboot-status/status.json` |
| Fleet services | the factory-gpu node already collected by fleet |

factory-api does not run `nvidia-smi` or `smartctl`. A missing or unreadable
SMART file is `permission_denied`. `tool: "absent"` is `unsupported`.

## Intervals

Fast samples run every 15 seconds. Slow inventory runs every 5 minutes. One
collection runs at a time. The first CPU, disk, and network sample has a null
rate. A counter reset, boot id change, or gap longer than 30 seconds starts a
new window. History is not interpolated across that gap.

A fast sample older than 30 seconds, or a failed fast collection, makes the
host `stale`. Alerting uses a separate 2 minute stale threshold.

The root `factory-devices-maintenance.timer` publishes hourly with
`Persistent=true`. The API reads that file on the existing 5-minute slow
inventory. A maintenance observation older than 2 hours is `stale`, including
when a served cached observation crosses that boundary. Stale values remain
visible with their observation time. Maintenance does not change host health.
Update counts reflect the existing apt cache. The helper never refreshes that
cache, installs packages, or changes settings.

## Retention

`device_samples` keeps raw rows for 7 days. `device_rollup_hourly` keeps the
hourly min, avg, and max. A raw row is deleted only after its hour's rollup is
committed, and only in batches of 1000. Hourly rows stay.

`GET /v1/devices/factory-gpu/history?range=1h|24h|7d|30d` returns at most 720
raw buckets for 1 hour and at most 744 hourly points otherwise. The 1 hour range
buckets raw rows. The longer ranges read hourly rollups, so `30d` reaches back as
far as rollups exist; `hourly_since_ms` is the oldest one. Missing hours are left
empty.

## Persisted series

The per-node series the charts show beside the host samples live in
`history.db` next to `requests.db`: factory-gpu host monitoring, PiKVM kvmd,
factory-console platform and factory-mac macOS. factory-api creates and
migrates it on open, like `ci.db`, with no offline step. `series_samples` holds
each sample the in-memory chart takes, as a JSON object, with its
`(device_id, series, ts_ms)` key as the dedupe record. `series_rollup_hourly`
holds one point per hour, bucketed the way the 24 h chart buckets raw samples,
recomputed in the same transaction as each insert (and for the next hour, whose
first counter increase starts from it). Raw rows stay 7 days and are deleted in
batches of 1000 only after their hour's rollup is committed; hourly rows stay.

Migration 2 adds filesystem used % per device and mountpoint:
`filesystem_samples`, at most one sample a minute per device (a sample within a
minute of a stored one, live or backfilled, is skipped), and
`filesystem_rollup_hourly` with the hourly min, avg and max, under the same
retention. History responses carry it as `filesystems`: raw buckets for `1h` and
`24h`, hourly points for `7d` and `30d`. It starts when factory-api first stores
it; there is no earlier filesystem history.

At startup factory-api reloads the last 24 h into memory before any collector
runs, so `1h` and `24h` resume after a restart. `7d` and `30d` read the hourly
rollups. Each `*_since_ms` is the oldest stored sample, or the oldest stored hour
once raw rows of that hour are gone. The nightly
[SQLite backup](backups.md) includes `history.db` as `history`.

## Schema

Migration version 2 on the requests database adds `device_samples` and
`device_rollup_hourly`. Both tables are STRICT. Timestamps are INTEGER
milliseconds. Version 1 is unchanged.

Live readings are served from memory when the clock is not synchronized.
History writes wait for the clock, the same way UPS history does.

### Maintenance snapshot v1

`maintenance.json` contains `schema: 1`, UTC `observed_at_ms`, and these sections:

| Section | Fields when available |
| --- | --- |
| `updates` | integer `security`, `other`; security means an origin contains `-security` |
| `held` | `packages`, a sorted list of held package names |
| `services` | `unattended_upgrades`, `fstrim_timer`, `smartd`, each `enabled`, `disabled`, `absent`, or `unknown` |
| `unattended_auto_reboot` | boolean `value`; an unset apt key defaults to false |
| `tailscale_auto_update` | boolean `check`, `apply`; no other preference fields are retained |
| `journal_bytes` | integer `value`, without following symbolic links |

Each section has `availability` (`available`, `unsupported`, or `error`) and an
optional sanitized `error`. An unavailable section omits its values, except
`services`, which retains each independent service state. A failed probe does
not blank successful probes. Missing commands are `unsupported`.

`GET /v1/devices/factory-gpu` adds optional response-level `maintenance` with
these fields and overall `availability`. The existing `device.maintenance`
still holds backup, reboot, clock, power, and fleet service readings unchanged.
A missing file is `not_published` (the installer runs both helpers once); an unreadable file is `permission_denied`.
Malformed content is `error`; an unsupported schema is `unsupported`. File
failure omits snapshot fields rather than inventing zero counts.

Each `device.drives[]` optionally includes integer `unsafe_shutdowns`. A drive
without an NVMe counter omits that field. It is not a SMART health threshold.

## API

- `GET /v1/devices`
- `GET /v1/devices/factory-gpu`
- `GET /v1/devices/factory-gpu/history?range=1h|24h|7d|30d`
- `GET /v1/devices/{device_id}` and `/history` for an enrolled remote device,
  or `factory-kvm`
- `POST /v1/devices/{device_id}/samples` (remote devices, bearer token)

Other ranges return 400. Unknown device ids return 404. The list is
`factory-gpu` first, then each enrolled remote device, then `factory-kvm` when
the fleet config lists it. Each summary and view has `satellite`, true for a
fleet node with `satellite = true` (factory-console, factory-kvm). A remote device's
response has an `ingest` object (last received time, session, seq, agent
version, clock skew, dropped samples, identity conflict, and `queue`, the
agent's local queue report: unsent backlog, stored samples, size and cap,
evicted, expired and discarded counts, and when it last got through; see
[Queue report](devices-ingest.md#queue-report)); it is null for
factory-gpu. `ingest.queue` is null for an agent that predates the report.

The overview's Fleet tiles summarize each device from `/v1/devices/{id}`,
fetched once a minute and on reconnect, plus `devices.sample` pushes;
`/v1/fleet` is unchanged. factory-gpu shows GPU, host, pressure stall and the
latest speed test; factory-console its battery, charge limit and kiosk
browser; factory-mac thermal pressure and the GitHub runner; factory-kvm
temperature, throttling and undervoltage; the agent hosts a one-line queue
summary. A reading that is missing or unsupported says so, a stale or off
device's last frame is muted and never warns, and the device page has the
full readings, including the queue under Agent link.

A metric value is null unless its availability is `available`. Unknown is
never stored as zero. A failed probe leaves unrelated good readings in place.

The SSE event is `devices.sample`. History still comes from GET. A disconnect
clears the live sample in the kiosk so the last frame is not shown as current.

## Health

Status is `critical`, `warning`, `healthy`, `unknown`, or `stale`. Each reason
names the metric, the threshold, and the value. Missing CPU utilization,
memory totals, filesystem capacity, or host uptime is not healthy. Unsupported
fans, and SMART that is unsupported because the tool or permission is absent,
do not fail the host. A drive with failed SMART, spare at or below its
threshold, or a critical media counter is critical. That state is shown on the
drive. Unsupported SMART is not evidence the drive is healthy.

Immediate health thresholds match the alerts: CPU temperature warning 80 °C
and critical 95 °C, filesystem space and inodes warning 85% and critical 95%.

## Host monitoring

A separate `host` collector in factory-api reads factory-gpu every 30 seconds,
off every request path. A slow or failed part marks only itself unavailable.
Its readings are chart only and never change host health. Alerts that read
the same probes are in [alerts.md](alerts.md#host-alerts).

| Reading | Source |
| --- | --- |
| CPU, memory and I/O pressure | `/proc/pressure/{cpu,memory,io}` under `FACTORY_DEVICES_ROOT`: `some` and `full` avg10, avg60, avg300 and the total stall time |
| Journal error rate | `journalctl --priority=err --since=-1h` (at most 5000 entries): counts for the last 15 min and hour, and the 5 busiest units |
| Ollama response time | `GET {--ollama-url}/api/tags`, 3 s timeout; lists models without loading any |
| Runner states | `systemctl show` for `amp-runner.service` and `factory-linux-runner.service`, plus the processes in amp-runner's control group |
| Failed units, restart counts | `systemctl list-units --state=failed` and `NRestarts` from `systemctl show` |

`--ollama-url` defaults to `http://127.0.0.1:11435`, Ollama itself. meter
listens on `:11434` and proxies to it, so probing meter would time meter too.

amp-runner is `busy` while its main process has a work child (a
`plugin-runtime.ts official-modes@` process, the same rule the reboot policy
uses for idle), `idle` without one, `failing` when failed, waiting to restart, or
restarted automatically 3 or more times in 15 min, and `stopped` when
inactive. `factory-linux-runner.service` is `standby` whenever it is not
running, so its disabled standby state never reads as failing.

`GET /v1/devices/factory-gpu` returns the latest collection as `monitoring`
(null for remote devices and before the first collection), and the
`devices.sample` SSE frame carries the same object. The history response adds
`monitoring`, a list of points with the pressure avg10 values, journal errors
per minute, Ollama latency and the amp-runner state, plus
`monitoring_since_ms`. The collector keeps 24 hours in memory and stores every
collection in `history.db` ([Persisted series](#persisted-series)), so a restart
keeps the chart and `7d` and `30d` read hourly rollups. The 24 hour range is
bucketed to at most 360 points; a bucket reports
`failing` if any collection in it was failing, else `busy` if any was busy.

Each filesystem of factory-gpu also carries `fill`: the growth in bytes per
hour over the last 2 hours of 5 minute slow samples, the window it covers,
`hours_to_full` when it is growing, and `sustained` when the trend spans at
least an hour and at least two thirds of its intervals grew. Remote devices
and ingest payloads leave `fill` null.

The kiosk shows a **Pressure & services** panel on the factory-gpu device page:
current pressure, journal errors with their top units, Ollama latency, the
runner states and any failed or restarting units. The **Pressure & services
history** panel charts CPU and I/O pressure, memory pressure, journal errors
per minute, Ollama latency and the amp-runner state over the page's range. The
Filesystems panel adds a "Growing …/h over 2 h · full in about …" line under a
filesystem with a sustained growth trend.

## Alerts

These keys are new. Fleet already covers the other host alerts.

| Key | Fire | Clear |
| --- | --- | --- |
| `devices:cpu:temperature:warning` | 80 °C for 5 minutes | below 75 °C |
| `devices:cpu:temperature:critical` | 95 °C for 2 minutes | below 90 °C |
| `devices:<device>:cpu:temperature:sustained` | Critical at ≥ 85 °C for 15 minutes | below 80 °C for 5 minutes |
| `devices:<device>:power:discharging-on-mains` | Warning when `adapter_online` is true and `battery_status` is `Discharging` for 10 minutes | `Charging`, `Full`, or `Not charging` for 5 minutes |
| `devices:<device>:power:battery-low` | Critical immediately below 30% while `Discharging` | immediately at ≥ 35%, or `Charging`, `Full`, or `Not charging` |
| `devices:fs:{id}:space:warning` and `:inodes:warning` | 85% for 10 minutes | below 80% |
| `devices:fs:{id}:space:critical` and `:inodes:critical` | 95% for 10 minutes | below 90% |
| `devices:smart:{id}` | unhealthy for 60 seconds | healthy for 2 minutes |
| `devices:telemetry` | no fast sample for 2 minutes | a fresh fast sample |
| `devices:unsafe_shutdowns:{id}:{count}` | one notice per counter increase after the first baseline | one-shot, no recovery |
| `devices:fan:{name}` (factory-gpu) | Warning when a fan that has reported above 0 rpm reads 0 rpm or is missing in 2 consecutive slow samples | 2 consecutive spinning samples |
| `devices:fs:{id}:filling` (factory-gpu) | Warning when a sustained trend projects full within 24 hours, under 25% is free, for 3 consecutive slow samples | 3 consecutive samples projecting 48 hours or more, or no sustained trend |
| `devices:factory-kvm:kvmd:temperature` | Warning when kvmd's CPU temperature is ≥ 80 °C in 3 consecutive fresh samples | 3 consecutive samples below 75 °C |
| `devices:factory-kvm:kvmd:throttling` | Warning when a kvmd throttling flag is active `now` in 3 consecutive fresh samples | 3 consecutive samples with every `now` flag false |

An unreadable source holds open alerts. It does not clear them. A fast sample
older than 2 minutes does not open a new temperature or filesystem alert from
those stale numbers.

The MET-258 sustained-temperature and power alerts use the device id in remote
keys. Local keys omit `<device>:`. Stale or unsupported readings hold existing
alerts open and reset pending fire and clear timers. Missing readings are not
evidence of recovery. Power freshness uses its own `observed_at_ms`, not just
the sample envelope.

## Permissions

The SMART helper in `deploy/devices/` is allowlisted and read-only. It writes
`/var/lib/factory-devices/smart.json` by rename, mode 0640, and does not put
secrets, file contents, environment, or process arguments in the file. When
the `factory-api` group exists, the directory is `root:factory-api` mode
`2750`, and re-running the installer keeps that group and the setgid bit.
The helper runs as root and chowns the temporary file to `factory-api` before
rename, so the live snapshot stays `root:factory-api` mode `0640` after every
timer run. A failed chown removes the temporary file, leaves the previous
snapshot in place, and fails the service. The installer does not run
`smartctl` and does not install packages.

The maintenance helper uses the same atomic writer, directory, group, and mode
for `maintenance.json`. It publishes only the fields listed above, never raw
command output or Tailscale preferences. Its service runs as root so apt,
systemd, and journal observations do not need extra API permissions.

Private reboot status at `/var/lib/factory-reboot/status.json` stays root mode
0600 under a mode 0700 directory. factory-api cannot read that file. The reboot
installer publishes `/var/lib/factory-reboot-status/status.json` when the
`factory-api` group exists: directory `root:factory-api` mode 0750, file mode
0640 and group `factory-api`. The published copy contains `reboot_required`,
`pending_since_ms`, `days_pending`, `consecutive_skips`, `alert_due`,
`last_check_ms`, and `last_decision`. It does not include secrets, environment,
or process arguments. A missing or unreadable published file is
`permission_denied`, not healthy and not zero. `FACTORY_API_REBOOT_STATUS`
overrides the path. This does not change reboot policy and does not chmod the
private file.

Backup status that factory-api can read is
`/var/lib/factory-backup-status/status.json`, with `last_success_ms`,
`last_attempt_ms`, and `error`.

## Install and rollback

factory-api and the kiosk deploy automatically from green main
([deploy flow](PLAYBOOK.md#6-deploy-flow)). Devon installs the device helpers
from his Mac and saves the printed backup path:

```sh
gpu-ssh "sudo bash /home/agent/work/factory/deploy/devices/install-devices.sh"
gpu-ssh "sudo bash /home/agent/work/factory/deploy/devices/install-devices.sh --preflight"
gpu-ssh 'sudo systemctl start factory-devices-maintenance.service factory-devices-smart.service; sudo python3 -m json.tool /var/lib/factory-devices/maintenance.json; sudo systemctl status factory-devices-maintenance.timer --no-pager'
```

Verify the response-level `maintenance` object and the Maintenance card, and
roll back with the printed snapshot:

```sh
gpu-ssh 'curl -fsS http://127.0.0.1:8080/v1/devices/factory-gpu | python3 -c '\''import json,sys; print(json.dumps(json.load(sys.stdin).get("maintenance"), indent=2))'\'''
# Open https://factory-gpu.bearded-pompano.ts.net/devices/factory-gpu
gpu-ssh "sudo bash /home/agent/work/factory/deploy/devices/rollback-devices.sh /var/backups/factory-devices/DEVICES_SNAPSHOT"
```

Rollback restores previous helpers and units, disabling the maintenance timer
and stopping its service when those files were absent before install. The last
maintenance snapshot can remain as historical data.

Before rolling factory-api back, let pending unclean-shutdown notices drain.
The old binary cannot read outbox entries with `thread_ts: null` and moves
`alerts.json` aside as corrupt if any remain, losing the loaded alert state.

Unprivileged tests use `DEVICES_TEST_ROOT` and do not call host `smartctl`.

## After deploy

1. `GET /v1/devices` lists `factory-gpu`.
2. CPU rate is null on the first sample and a number on the next.
3. Memory, filesystem, and uptime values are null where the probe failed, never `0` standing in for unknown.
4. SMART is `permission_denied` until the timer writes a snapshot, or `unsupported`
   when `smartctl` is absent. After that write, the directory is mode `2750`,
   `smart.json` is group `factory-api`, and `collector.smart` is `available`
   or `unsupported`.
5. Reboot age stays `permission_denied` until a group-readable status file exists.
6. `GET /v1/devices/factory-gpu/history?range=30d` returns 400.
7. The kiosk links `/devices` and `/devices/factory-gpu` render, and a stream disconnect stops showing the last sample as live.

## Phase 2A: remote devices

The server side of [devices-ingest.md](devices-ingest.md), option A. Until
the agent sends its first sample, factory-console shows "Waiting for first
sample".

- Credentials: `/etc/factory-api/device-tokens`, `root:factory-api` 0640, one
  line per credential: `<device_id> <sha256 hex> <label>`. At most two per
  device. factory-api rereads the file when it changes, compares hashes in
  constant time, and fails closed (401, no remote devices listed) when the file
  is missing or unreadable. `--device-tokens` or `FACTORY_API_DEVICE_TOKENS`
  overrides the path.
- Ids `factory-gpu`, `fs`, `smart`, `cpu` and `telemetry` are reserved.
- Responses: accepted samples, stored or ignored, are 200 as the contract says
  (not 202). Errors are 400, 401, 403, 404, 405, 413, 415, 429 and 500 with the
  contract's error codes. Tokens never appear in a URL, log or response.
- Health: stale when no sample has arrived for 45 s, or the newest reading is
  older than 45 s. After a factory-api restart a remote device is unknown until
  its next fresh sample. History is written only when both clocks are
  synchronized.
- Alerts: the phase-1 keys, prefixed with the device id, for example
  `devices:factory-console:telemetry`,
  `devices:factory-console:cpu:temperature:warning` and
  `devices:factory-console:fs:{id}:space:critical`. Summaries start with the
  device id. Remote telemetry alerts stay quiet while fleet reports the node
  offline, because the `node:` alert already covers it. There is no remote
  unclean-shutdown notice (schema v1 has no `unsafe_shutdowns`).
- Kiosk: `/devices` lists both devices. `/devices/{device_id}` adds an Agent
  link panel: Live, Stale, Offline (no sample for 2 minutes) or Waiting for
  first sample, plus transport and collection age, session, clock skew,
  dropped samples and capabilities. Remote devices show no GPU or UPS.

There is no DB migration. Remote samples use the existing `device_samples`
table.

factory-api and the kiosk deploy automatically from green main. After a deploy,
an unauthenticated `POST /v1/devices/factory-console/samples` returns 401.

### Enrollment

Devon generates the token manually (`fdv1_` plus 43 base64url characters from
32 random bytes) and stores it at
`op://Factory/factory-console devices token/credential` first. Then:

```sh
op read 'op://Factory/factory-console devices token/credential' | gpu-ssh 'sudo bash /home/agent/work/factory/deploy/install-factory-api.sh --enroll-device factory-console'
```

The token is read from stdin only and never printed; only its SHA-256 is
written. Re-running with the same token changes nothing. A second token for
the same device adds a second line (rotation); a third is refused until one
is removed. The command prints the exact undo command with its snapshot path
under `/var/backups/factory-api/enroll-*`. No restart is needed.

### Checks through Serve (human only, from the Mac)

These run on Devon's Mac against the real Serve mount. Agents never run them.
The real token goes from `op read` through stdin into `curl -H @-`; it is never
in an argument, environment variable, URL, file or log.

No credential, then a wrong one; each prints `401`:

```sh
curl -s -o /dev/null -w "%{http_code}\n" -X POST -H "Content-Type: application/json" -d "{}" https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console/samples
curl -s -o /dev/null -w "%{http_code}\n" -X POST -H "Authorization: Bearer fdv1_wrongwrongwrongwrongwrongwrongwrongwrongabc" -H "Content-Type: application/json" -d "{}" https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console/samples
```

A fresh synthetic sample with the enrolled credential prints the JSON result
and `200` (`"result":"stored"`). It is the contract's partial example with
current timestamps and a new session, so factory-console shows those
synthetic values (and one history row) until its agent uploads:

```sh
gh api -H 'Accept: application/vnd.github.raw' 'repos/Metacomet-Technologies/factory/contents/factory-api/tests/fixtures/devices-ingest/partial.json?ref=main' > /tmp/factory-console-partial.json
python3 - /tmp/factory-console-partial.json > /tmp/factory-console-sample.json <<'PY'
import json, sys, time, uuid
sample = json.load(open(sys.argv[1]))
now = int(time.time() * 1000)
delta = now - sample["observed_at_ms"]
def shift(value):
    for key, item in (value.items() if isinstance(value, dict) else enumerate(value)):
        if isinstance(item, (dict, list)):
            shift(item)
        elif isinstance(key, str) and key.endswith("_ms") and not key.endswith("interval_ms") and isinstance(item, int):
            value[key] = item + delta
shift(sample)
sample.update(session_id=str(uuid.uuid4()), seq=1, sent_at_ms=now)
print(json.dumps(sample))
PY
op read 'op://Factory/factory-console devices token/credential' | sed 's/^/Authorization: Bearer /' | curl -sS -w '\n%{http_code}\n' -H @- -H "Content-Type: application/json" --data-binary @/tmp/factory-console-sample.json https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console/samples
rm -f /tmp/factory-console-partial.json /tmp/factory-console-sample.json
```

Then open `https://factory-gpu.bearded-pompano.ts.net/devices/factory-console`:
the Agent link is Live, then Stale after 45 s and Offline after 2 minutes,
because no agent keeps uploading.

### Sandbox

`scripts/sandbox up` enrolls a synthetic factory-console token
(`.sandbox/credentials/factory-console-device-token`, hash in
`.sandbox/device-tokens`). The fake Serve `/` mount forwards every header except
hop-by-hop ones, strips `Tailscale-*`, and records header names only in
`.sandbox/serve-forwarded.jsonl`. That proves the emulation forwards
`Authorization`, not that real Serve does.

```sh
scripts/sandbox up --rows 1k --kiosk
python3 scripts/sandbox-shims/devices-smoke.py --kiosk           # evidence: .sandbox/devices-check.json
python3 scripts/sandbox-shims/fake-device-agent.py --interval 5   # keeps factory-console live
scripts/sandbox down
```

### Rollback

Remove only one enrolled credential line (the path printed by enrollment):

```sh
gpu-ssh "sudo bash /home/agent/work/factory/deploy/rollback-factory-api.sh --unenroll-device /var/backups/factory-api/enroll-SNAPSHOT"
```

If the enrollment created `/etc/factory-api/device-tokens`, removing its only
line removes the file again. Other lines are untouched. Roll the binary and
kiosk back with their own printed snapshots:

```sh
gpu-ssh "sudo bash /home/agent/work/factory/deploy/rollback-factory-api.sh /var/backups/factory-api/API_SNAPSHOT"
gpu-ssh "sudo bash /home/agent/work/factory/deploy/rollback-kiosk.sh /var/backups/factory-kiosk/KIOSK_SNAPSHOT"
```

The previous binary ignores the hash file and returns 404 for the samples
endpoint. Remote rows in `device_samples` stay and age out with retention.

## Phase 2B: factory-console agent

`factory-devices-agent` (`devices-agent/`) samples factory-console every 15 s,
takes slow inventory every 5 min, and uploads to
`https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console/samples`.
What it reads, how failures are encoded, and the capability table are in
[devices-ingest.md](devices-ingest.md#4-factory-console-agent). It runs no
commands, reboots or remediation. Every sample is written to a local SQLite
queue first ([Agent queue](devices-ingest.md#agent-queue)); unsent samples
survive restarts and are backfilled through the batch endpoint, which writes
history only and never alerts.

- Unit `factory-devices-agent.service`: `User=factory-devices`,
  `NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`,
  `PrivateDevices`, no capabilities, and `LoadCredential=token:` from
  `/etc/factory-devices-agent/token` (`root:root` 0600). The token is in no unit,
  environment, argument or log. Restart on failure, at most 5 starts in 10 min.
  `StateDirectory=factory-devices-agent` (0700) holds the sample queue,
  `/var/lib/factory-devices-agent/queue.db`, the only writable path.
- SMART: the phase-1 helper and timer from `deploy/devices/`, with the drop-in
  `factory-devices-smart.service.d/console.conf` setting
  `FACTORY_DEVICES_GROUP=factory-devices`. `/var/lib/factory-devices` is
  `root:factory-devices` 2750 and `smart.json` 0640. The helper never installs
  `smartctl`; without it SMART is `unsupported`.
- Groups: `factory-devices` joins another group only for a published backup or
  reboot status file that is group-readable, not group-writable, in a
  directory of the same group that is not group-writable, and not group root.
  factory-console publishes neither today, so both are `unsupported`.
- Installer: refuses any host but factory-console, never runs the binary as
  root, reads the token from stdin only (a terminal is not read), keeps the
  existing token when stdin is empty, and is idempotent. Re-running restarts
  the agent (a new session). `--check-only` reads no stdin and changes nothing.
- Rollback stops and removes the agent unit and binary, and restores or removes
  the SMART helper files as the given snapshot recorded. The token stays unless
  `--remove-token` is passed; the user, its groups,
  `/var/lib/factory-devices` and the queue in `/var/lib/factory-devices-agent`
  stay. It never touches factory-api.

Tests: `cargo test -p factory-devices-agent` (fixture roots and a fake
factory-api) and `python3 -B deploy/devices-agent/test-install.py` (fake root,
PATH shims, no privileges).

### Deploy (Devon, from the Mac)

factory-console must be enrolled first ([Enrollment](#enrollment)). Build as `agent` in the console's main checkout,
then preflight, install, and verify:

```sh
console-ssh 'sudo -u agent bash -lc "cd /home/agent/work/factory && test -z \"\$(git status --porcelain)\" && git fetch origin && git merge --ff-only origin/main && cargo build --release --locked -p factory-devices-agent"'
console-ssh "sudo bash /home/agent/work/factory/deploy/devices-agent/install-devices-agent.sh /home/agent/work/factory/target/release/factory-devices-agent --check-only"
op read 'op://Factory/factory-console devices token/credential' | console-ssh 'sudo bash /home/agent/work/factory/deploy/devices-agent/install-devices-agent.sh /home/agent/work/factory/target/release/factory-devices-agent'
```

For the MET-312 fan-discovery update on an already enrolled console, build
and preflight as above, then reuse the installed token:

```sh
console-ssh 'sudo bash /home/agent/work/factory/deploy/devices-agent/install-devices-agent.sh /home/agent/work/factory/target/release/factory-devices-agent' </dev/null
curl -fsS https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console | jq '.device.cooling | {fans_availability, fans}'
```

Wait for the first new sample. Expect `fans_availability: "available"` and
at least one `applesmc fanN` with a non-zero RPM value. No kernel change,
module reload, or reboot is required: the driver already exposes fan inputs
on the ACPI device. See the [read-only probe evidence](devices-ingest.md#t2-fan-discovery-met-312).
The installer and rollback scripts are unchanged. Rollback below removes
the agent; it does not restore the previous agent binary or change the driver.

For the Phase 3.5 queue update (durable SQLite queue and batch backfill), first
wait for green main to auto-deploy factory-api to factory-gpu, so the batch
endpoint exists. An older factory-api answers the batch endpoint with 405 and the
agent keeps its backlog until it can. Then build and preflight as above and
reinstall with the installed token:

```sh
console-ssh 'sudo bash /home/agent/work/factory/deploy/devices-agent/install-devices-agent.sh /home/agent/work/factory/target/release/factory-devices-agent' </dev/null
console-ssh 'sudo ls -l /var/lib/factory-devices-agent; sudo journalctl -u factory-devices-agent.service -b --no-pager -o cat -g "sample queue open" -n 1'
```

Expect `queue.db` owned by `factory-devices` and a `sample queue open` line.
To prove backfill end to end, cut only the agent's network for 45 s with a
runtime drop-in (gone at reboot, nothing else affected), then restore it. The
gap stays well under the 2 min `devices:factory-console:telemetry` alert hold,
so no alert opens:

```sh
console-ssh 'sudo mkdir -p /run/systemd/system/factory-devices-agent.service.d && printf "[Service]\nIPAddressDeny=any\n" | sudo tee /run/systemd/system/factory-devices-agent.service.d/zz-backfill-test.conf >/dev/null && sudo systemctl daemon-reload && sudo systemctl restart factory-devices-agent.service'
sleep 45
console-ssh 'sudo rm /run/systemd/system/factory-devices-agent.service.d/zz-backfill-test.conf && sudo systemctl daemon-reload && sudo systemctl restart factory-devices-agent.service'
sleep 20
console-ssh 'sudo journalctl -u factory-devices-agent.service --since "-3 min" --no-pager -o cat -g "upload failed|sending backlog|backlog sent"'
curl -fsS 'https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console/history?range=1h' | jq '[.points[] | select(.ts_ms > (now*1000 - 300000))] | map(.sample_count) | add'
```

The journal shows `upload failed; retrying` during the cut, then `sending
backlog` and `backlog sent samples=N` with N of about 3 after the restart. The
history sum over the last 5 min is about 20 (one sample per 15 s, no gap).
`/v1/devices/factory-console` keeps `ingest.session_id` of the newest run and
opens no alert for the backfilled samples.

Save the printed backup path. Then:

```sh
console-ssh 'systemctl is-active factory-devices-agent.service factory-devices-smart.timer; systemctl show factory-devices-agent.service -p User -p NRestarts'
console-ssh 'sudo journalctl -u factory-devices-agent.service -b --no-pager -n 20 -o cat'
console-ssh 'sudo journalctl -u factory-devices-agent.service --no-pager -o cat | grep -ciE "fdv1_|bearer|authorization"'
curl -fsS https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console | python3 -c 'import json,sys,time; d=json.load(sys.stdin); i=d["ingest"]; print(d["device"]["health"]["status"], i["session_id"], i["seq"], int(time.time()*1000) - i["last_received_at_ms"], "ms since last sample")'
console-ssh 'sudo journalctl -u factory-devices-agent.service -b --no-pager -o cat -g "discovered sources" -n 1'
```

The first two print `active` twice, `User=factory-devices`, and an `agent
started` line with no warnings. The grep prints `0`. The curl prints a status
other than `stale` or `unknown` and an age under 45000 ms; then open
`https://factory-gpu.bearded-pompano.ts.net/devices` and check both nodes. The
last line lists the sources the agent discovered.

### Rollback

```sh
console-ssh "sudo bash /home/agent/work/factory/deploy/devices-agent/rollback-devices-agent.sh /var/backups/factory-devices-agent/SNAPSHOT"
```

Use the first install's snapshot to also remove the SMART helper it added. Add
`--remove-token` to delete `/etc/factory-devices-agent/token`. Removing the
account is separate: `console-ssh 'sudo userdel factory-devices'`. The server
keeps showing factory-console (stale, then offline) until its credential is
unenrolled with the Phase 2A rollback.

## Phase 3: factory-kvm

factory-kvm is the PiKVM V4 Mini satellite. Its root filesystem is read-only
and nothing is installed on it. factory-api runs as `factory-api` with strict
hardening and never runs SSH. A root timer on factory-gpu,
`factory-devices-kvm.timer`, runs `kvm-snapshot.py` once a minute. It runs
one fixed command over SSH and uses no PiKVM web login or credential:

```sh
ssh -T -o BatchMode=yes -o ConnectTimeout=5 root@factory-kvm 'curl -s --max-time 5 --unix-socket /run/kvmd/kvmd.sock "http://localhost/info?fields=hw"'
```

The helper publishes `/var/lib/factory-devices/kvm.json`, `root:factory-api`
0640, with the same atomic writer as SMART. It keeps only these kvmd fields:
CPU percent, memory available, percent and total, CPU temperature, the three
throttling flags (`now` and `past`), `raw_flags`, `ignore_past` and the platform
`model`, `base`, `board`, `type` and `video`. It drops the board serial, and it
never publishes SSH or curl output text. A failed SSH connection (exit 255) or a
20 s timeout is `unreachable`. A kvmd answer that is not ok JSON is `error`.
Either way the unit still succeeds and logs nothing, so an off PiKVM never
fails a unit or adds journal errors. The host key is pinned on first use in
`/var/lib/factory-devices/kvm_known_hosts`. `FACTORY_KVM_COMMAND`, a JSON argv
list, replaces the SSH command for tests and the sandbox.

factory-api reads the file every 15 s in a background task (`kvm` collector),
so `/v1/devices` and `/v1/fleet` never wait on the PiKVM. It runs only when the
fleet config has a `factory-kvm` node. `factory-kvm` is a reserved remote
device id.

| Field | Where |
| --- | --- |
| CPU %, CPU temperature, memory total, available and used | `device.cpu`, `device.memory` of `GET /v1/devices/factory-kvm`; `points` of its history (7 days in `device_samples`) |
| availability (`available`, `unreachable`, `error`, `not_published`, `permission_denied`, `stale`), last reading, detail | `kvm` of the view |
| CPU %, memory %, memory bytes, CPU °C, throttling flags `now`/`past`, `raw_flags`, `ignore_past` | `kvm.health` |
| `model`, `base`, `board`, `type`, `video` | `kvm.platform`, kept while unreachable |
| CPU %, memory %, CPU °C, each flag's `now` | `kvm` points of the history, 24 h in memory and stored in history.db, bucketed past 1 h, hourly for 7d and 30d (a flag is true if any sample had it) |

Everything kvmd does not report (uptime, load, swap, disk, network,
filesystems, drives, fans) is `unsupported` with "not reported by kvmd". A
snapshot older than 3 minutes is `stale`. Health is `unknown` while
factory-kvm is unreachable or not yet published, so an off satellite never
turns the dashboard verdict amber. It is `stale` when the helper stops, and
`warning` while kvmd reports 80 °C or more or an active throttling flag.
Otherwise it is `healthy`. The `devices.sample` SSE frame carries each new
snapshot.

The kiosk's `/devices/factory-kvm` shows the host summary (CPU, memory,
temperature), a **PiKVM** panel (reachability, temperature, CPU, memory,
throttling flags, platform, last reading) and **PiKVM history** charts
(temperature, CPU and memory, throttling timeline). It leaves out panels kvmd
cannot fill. The fleet tile links to it.

Only the two kvmd alerts in [Alerts](#alerts) exist for factory-kvm. They hold
while factory-kvm is unreachable, stale or offline in fleet, and they never
open from missing reads.

### Prerequisite: SSH from factory-gpu to factory-kvm

The tailnet policy (`Metacomet-Technologies/factory-access`) does not allow
this yet. `tag:factory` reaches `tag:kvm` only on tcp:443, and an invariant
`sshTests` entry denies `tag:factory` → `tag:kvm` as `root`. Until Devon
approves a policy change, every snapshot is `unreachable`. The device page says
so, and no alert fires. The change needs a grant from `factory-gpu` to
`tag:kvm:22` and an `accept` SSH rule for `root` on `tag:kvm`. PiKVM has only
root, and an accept rule never waits for a browser check. SSH rules cannot name
a host, so that rule's source is either `tag:factory` (every factory node) or
a new tag only factory-gpu carries. It also needs the matching
`tests`/`sshTests` updates under the repository's `policy-guard` process. Then,
from Devon's Mac:

```sh
gpu-ssh 'sudo ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=/var/lib/factory-devices/kvm_known_hosts root@factory-kvm true && echo ok'
gpu-ssh 'sudo systemctl start factory-devices-kvm.service; sudo python3 -m json.tool /var/lib/factory-devices/kvm.json'
```

### Install and update

`install-devices.sh` installs the kvm helper and timer with SMART and
maintenance, and its first run succeeds even when factory-kvm is unreachable.
After that bootstrap, the `devices` config component in
`deploy/components.conf` updates all three helpers and their units from green
main (`update-config.py devices`). It snapshots the files, stops and restarts
only the timers, runs each helper once as its probe, and restores the files on
failure. Before the bootstrap, autodeploy skips it as not bootstrapped.
`rollback-devices.sh` disables the kvm timer when the install snapshot had
none.

Tests: `cargo test -p factory-api kvm` (kvmd parsing, device view, history,
alert streaks and the two alerts through the engine) and
`python3 -B deploy/devices/test-install.py` (helper allowlist, unreachable and
error handling, installer and rollback). The sandbox runs the real helper with
the recorded kvmd answer instead of SSH. It lists factory-kvm as an offline
satellite, and `smoke.py` checks its view and history.

## Phase 4: factory-console platform

The console agent adds a `platform` block to every 15 s sample
([contract](devices-ingest.md#platform-block)). It reads everything
unprivileged inside the existing unit sandbox; no root helper, timer,
capability or writable path was added. The SMART helper now also passes NVMe
`percentage_used` through, so SSD wear needs only the existing snapshot.

| Reading | Source on factory-console | Shown as |
| --- | --- | --- |
| Battery cycles and health (full ÷ design) | `BAT0` `cycle_count`, `charge_full`, `charge_full_design` | stat, chart, alert |
| Charge limit | applesmc `APP0001:00/battery_charge_limit` (read only) | stat, chart |
| CPU package temperature, chassis fans | coretemp `Package id 0`; applesmc `fan1_input`, `fan2_input` (never amdgpu) | row, chart, alert |
| Discrete GPU temperature | amdgpu `temp1_input` | stat, chart |
| Thermal throttling | `/sys/devices/system/cpu/cpu*/thermal_throttle/*_count` | row, chart |
| Memory pressure | `/proc/pressure/memory` | stat, chart |
| T2 drivers | `/sys/module/{t2bce_core,t2bce_vhci,applesmc}/initstate`, applesmc fans, Apple keyboard in `/proc/bus/input/devices`, coretemp | chips, alert |
| OOM kills | `oom_kill` in `/proc/vmstat` | row, alert |
| Failed units | `systemctl list-units --state=failed` over D-Bus | row, alert |
| SSD wear | SMART snapshot (`smartctl` NVMe health log) | row; `unsupported`, never healthy, without data |
| Kiosk | Chrome `--kiosk` process, `--app` host and user; `eDP-1` status, DPMS, `gmux_backlight` | Kiosk panel, alert |

The API returns these in `/v1/devices/factory-console` (`device.platform`,
`dashboard_refresh`) and `/v1/devices/factory-console/history`
(`platform`, 24 h in memory and stored in history.db). The kiosk's `/devices/factory-console` shows a
**Laptop health** panel, a **Kiosk** panel (Live or Not live) and **Laptop
history** charts (battery health with charge limit and cycles, CPU and GPU
temperature, memory pressure, throttle events). `/v1/fleet` is unchanged: the
agent collects, and the API only stores what it receives. The six alerts and
their hysteresis are in
[alerts.md](alerts.md#factory-console-platform-alerts); none fires while the
console is off, and backfilled samples only fill the charts.

In the sandbox, `python3 scripts/sandbox-shims/fake-device-agent.py --interval 5
--platform` adds the fixture block to the fake console's samples.

### Charge cap

**Setting 80 is supported by the driver; that it holds charging at 80 on this
unit is credible but not yet observed.** Nothing here changes the value.

- The attribute comes from t2linux's
  [`3009-applesmc-battery-charge-limiter.patch`](https://github.com/t2linux/linux-t2-patches/blob/main/3009-applesmc-battery-charge-limiter.patch),
  which the `t2-resolute` kernel carries: on the applesmc ACPI device, reading
  returns the SMC key `BCLM`, and writing stores a whole number from 0 to 100
  into `BCLM` and rejects anything else. BCLM is the SMC's own charge ceiling,
  the key macOS tools such as `bclm` set, so the firmware enforces it, not
  Linux.
- A t2linux maintainer gives exactly this method
  ([T2-Debian-and-Ubuntu-Kernel#185](https://github.com/t2linux/T2-Debian-and-Ubuntu-Kernel/issues/185)):
  `echo 80 | sudo tee /sys/bus/acpi/drivers/applesmc/APP0001:00/battery_charge_limit`;
  the reporter tested it and set it from a boot unit. On a MacBookPro15,2 the
  same SMC limit stops charging at 80
  ([omarchy#22517](https://github.com/omacom/omarchy/issues/22517)).
- It does not persist on its own: on that MacBookPro15,2 the limit read 0
  after a reboot and the pack charged to 100, and under applesmc the same
  reporter needed a udev rule to rewrite it whenever the driver loaded. A kernel update to 7.3 or later replaces it with
  `macsmc-battery/charge_control_end_threshold`
  ([#185](https://github.com/t2linux/T2-Debian-and-Ubuntu-Kernel/issues/185)),
  which the agent also reads.
- On factory-console today the attribute reads 100 and the pack reports Full
  at 90 %, so the current state proves nothing either way.

The persistent method is a udev rule, because it runs on every applesmc bind,
including a module reload after a kernel update, where a boot-time tmpfiles
line can run before the device exists. With Devon's approval:

```sh
console-ssh 'echo "ACTION==\"add|bind\", SUBSYSTEM==\"acpi\", KERNEL==\"APP0001:00\", DRIVER==\"applesmc\", ATTR{battery_charge_limit}=\"80\"" | sudo tee /etc/udev/rules.d/90-factory-charge-limit.rules && sudo udevadm control --reload && echo 80 | sudo tee /sys/bus/acpi/devices/APP0001:00/battery_charge_limit'
```

Then the Laptop history chart shows the limit at 80. To prove enforcement,
watch `BAT0` on AC once capacity is below 80: it should rise to about 80 and
then report `Not charging` or `Full` with `current_now` near 0. After the next
planned reboot, the limit should still read 80. If either fails, remove the
rule (`sudo rm /etc/udev/rules.d/90-factory-charge-limit.rules`) and set 100.

### Install (factory-api first, then the console)

Green main deploys factory-api to factory-gpu by itself. An older factory-api
ignores the new block, so the order is safe either way, but the panels stay
empty until the new API runs. Then build and preflight the agent as in
[Phase 2B](#deploy-devon-from-the-mac) and reinstall it with the installed
token. The same installer updates the SMART helper:

```sh
console-ssh 'sudo -u agent bash -lc "cd /home/agent/work/factory && test -z \"\$(git status --porcelain)\" && git fetch origin && git merge --ff-only origin/main && cargo build --release --locked -p factory-devices-agent"'
console-ssh "sudo bash /home/agent/work/factory/deploy/devices-agent/install-devices-agent.sh /home/agent/work/factory/target/release/factory-devices-agent --check-only"
console-ssh 'sudo bash /home/agent/work/factory/deploy/devices-agent/install-devices-agent.sh /home/agent/work/factory/target/release/factory-devices-agent' </dev/null
console-ssh 'sudo systemctl start factory-devices-smart.service'
curl -fsS https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-console | jq '{platform: .device.platform | {battery, charge_limit, fans: [.chassis_fans[] | {name, rpm: .metric.value}], t2: [.t2.components[] | {name, present}], kiosk}, dashboard_refresh}'
```

Expect battery health about 86.5 % at 193 cycles, the charge limit 100, two
applesmc fans, all six T2 pieces present, the kiosk browser running as
`console` with the screen on, and `dashboard_refresh.last_refresh_ms` within
the last minute. The agent queue's default cap is now 384 MiB, so 7 days
unsent still fits with the larger sample. Rollback is the Phase 2B rollback, or
reinstalling the previous agent build.

## Phase 5: factory-mac

The devices agent runs on factory-mac (Mac mini M4, macOS 27) as the root
launchd daemon `com.metacomet.factory-devices-agent` and posts the same v1
samples every 15 s as `factory-mac`, plus the optional
[`macos` block](devices-ingest.md#macos-block). How it reads macOS, its files
and the offline cache cleanup are in
[devices-ingest.md](devices-ingest.md#5-macos-agent-factory-mac). factory-mac
was already a satellite in the fleet config, so factory-api needed no
allowlist change: enrolling its token is enough.

| Reading | Source on factory-mac | Shown as |
| --- | --- | --- |
| CPU, load, memory, swap, network, uptime, clock sync | kernel (`host_statistics64`, `sysctl`, `ntp_adjtime`) | the standard device panels and history |
| Data volume free space | `getmntinfo` for `/System/Volumes/Data` (APFS container free) | Mac health stat, Mac history chart, the one alert |
| Memory pressure | `kern.memorystatus_vm_pressure_level`, `kern.memorystatus_level` | stat, chart |
| Thermal pressure | `powermetrics --samplers thermal` (root) | stat, chart |
| Fans | none: `unsupported` | row with the reason |
| SSD health | `diskutil info -plist disk0`: `SMARTStatus` | row; `Verified` healthy, `Failing` failing, anything else `unsupported`, never healthy |
| Failed launchd jobs | `launchctl list`, system and the `agent` GUI domain | row, chart |
| Crash reports | `.ips`/`.crash` in `/Library/Logs/DiagnosticReports` and the user's | row, chart |
| Pending update or restart | `softwareupdate -l --no-scan` | row, chart |
| Time Machine | `tmutil destinationinfo`, `status`, `latestbackup` | row; `unsupported` with no destination |
| CI runner | the launchd job that runs it: `tech.metacomet.factory-mac-runner` (system supervisor daemon), else an `actions.runner.*` daemon or the `agent` LaunchAgent; `Runner.Listener` (online) and `Runner.Worker` (busy) processes | CI host panel (job, other installed jobs), chart |
| Xcode DerivedData | size of `~agent/Library/Developer/Xcode/DerivedData` | CI host panel, chart |
| Simulators | `~agent/Library/Developer/CoreSimulator/Devices` | CI host panel, chart |

The API returns these in `/v1/devices/factory-mac` (`device.macos`) and
`/v1/devices/factory-mac/history` (`macos`, 24 h in memory and stored in history.db). The kiosk's
`/devices/factory-mac` shows a **Mac health** panel, a **CI host** panel and
**Mac history** charts (free space, memory, thermal pressure, launchd jobs,
crashes and updates, DerivedData and simulators, runner online and busy).
`/v1/fleet` is unchanged. The only alert is
[`devices:factory-mac:disk:low_free`](alerts.md#factory-mac-alert); factory-mac
being off is only the fleet's `node:factory-mac` notice, and backfilled samples
only fill the charts.

Tests: `cargo test -p factory-devices-agent` covers the macOS parsers and the
cleanup with fixture roots on any OS; on a Mac,
`sudo target/debug/factory-devices-agent --discover --ci-user agent` prints
each source's availability and checks one sample against the contract.

### Install (Devon)

Green main deploys factory-api first; an older factory-api ignores the
`macos` block, so the order is safe, but the panels stay empty until
`/v1/health` reports the new `git_sha`. factory-mac reaches factory-gpu's
Serve on 443 under the existing `tag:factory` grant; no tailnet change is
needed.

Create the token in 1Password without it touching argv or the screen
(`fdv1_` plus 43 base64url characters from 32 random bytes), then enroll its
hash on factory-gpu:

```sh
python3 -c 'import base64, json, secrets; print(json.dumps({"title": "factory-mac devices token", "category": "API_CREDENTIAL", "fields": [{"id": "credential", "label": "credential", "type": "CONCEALED", "value": "fdv1_" + base64.urlsafe_b64encode(secrets.token_bytes(32)).decode().rstrip("=")}]}))' | op item create --vault Factory - >/dev/null
op read 'op://Factory/factory-mac devices token/credential' | gpu-ssh 'sudo bash /home/agent/work/factory/deploy/install-factory-api.sh --enroll-device factory-mac'
```

Build as `agent` in a clean checkout on factory-mac (cloned once if missing),
preflight, then install with the token on stdin:

```sh
ssh agent@factory-mac.bearded-pompano.ts.net 'zsh -lc "test -d ~/work/factory || git clone https://github.com/Metacomet-Technologies/factory.git ~/work/factory; cd ~/work/factory && test -z \"\$(git status --porcelain)\" && git fetch origin && git checkout -q main && git merge --ff-only origin/main && cargo build --release --locked -p factory-devices-agent"'
ssh agent@factory-mac.bearded-pompano.ts.net 'sudo bash ~/work/factory/deploy/devices-agent-mac/install-devices-agent-mac.sh ~/work/factory/target/release/factory-devices-agent --check-only'
op read 'op://Factory/factory-mac devices token/credential' | ssh agent@factory-mac.bearded-pompano.ts.net 'sudo bash ~/work/factory/deploy/devices-agent-mac/install-devices-agent-mac.sh ~/work/factory/target/release/factory-devices-agent'
```

The installer refuses any host but factory-mac and a binary not built from
the clean checkout, and only ever loads and unloads its own label. It prints
every CI runner job's pid before (`--check-only`) and after the install, under
`CI runner jobs untouched:`, as `system/tech.metacomet.factory-mac-runner pid N`
and `gui/<uid>/actions.runner.… pid` (no pid: not running), and warns if any
changed. It runs the binary only as `agent`, writes the token
root:wheel 0600 to `/usr/local/etc/factory-devices-agent/token`, loads the
daemon and waits up to 30 s for `agent started`. It prints a backup path and
the exact rollback command; save them. To update later, build again and rerun
the install with `</dev/null` to keep the installed token. Then verify:

```sh
ssh agent@factory-mac.bearded-pompano.ts.net 'sudo launchctl print system/com.metacomet.factory-devices-agent | grep -E "state =|pid ="; sudo tail -n 5 /Library/Logs/factory-devices-agent.log; sudo grep -ciE "fdv1_|bearer|authorization" /Library/Logs/factory-devices-agent.log'
curl -fsS https://factory-gpu.bearded-pompano.ts.net/v1/devices/factory-mac | jq '{health: .device.health.status, macos: .device.macos | {free: .data_volume.free_percent, thermal: .thermal.level, memory: .memory_pressure.level, ssd: [.ssd[] | {device, smart_status, availability}], runner: .runner | {label, online, busy, detail}, derived_gib: ((.derived_data.bytes // 0) / 1073741824), simulators: .simulators.count, updates: .updates | {pending, restart_required}, time_machine: .time_machine.availability, fans: .fans.availability}}'
```

Expect `state = running`, a `discovered sources` log line, `0` from the grep,
health not `stale`, thermal `nominal`, SSD `disk0` `Verified`, the runner
label `tech.metacomet.factory-mac-runner` online (the old
`actions.runner.Metacomet-Technologies-ranger-stations.mac-mini` LaunchAgent,
if its plist remains, under "Other runner jobs" as not loaded), and fans
`unsupported`. Then open
`https://factory-gpu.bearded-pompano.ts.net/devices/factory-mac`.

### Rollback

```sh
ssh agent@factory-mac.bearded-pompano.ts.net 'sudo bash ~/work/factory/deploy/devices-agent-mac/rollback-devices-agent-mac.sh /var/backups/factory-devices-agent-mac/SNAPSHOT'
```

Use the first install's snapshot to remove the daemon, binary, plist and log
rotation; a later snapshot restores and restarts that earlier install. Add
`--remove-token` to delete the token. The queue and log stay. Unenroll the
credential on factory-gpu with the [Phase 2A rollback](#rollback).

## Rollback of the API

Revert the factory-api binary. Version 2 tables can stay. They are unused by
the previous binary. Do not delete the requests database to roll this back.
