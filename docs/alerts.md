# Factory alerts

Factory problems post to Slack `#factory-alerts` (`C0C9N9HCRG8`) as the
`factoryalerts` bot (scope `chat:write`). Decisions are in MET-76. MET-253 changes
message presentation and recovery delivery, not alert rules, database schemas,
or Slack scopes.

- **factory-api** on factory-gpu evaluates every 30 s and posts one message per
  alert key when it opens. When it clears, a recovery reply goes in the thread
  of the original message (`thread_ts`), and the parent is updated to resolved.
  Nothing is reposted while an alert is open.
- **factory-watchdog** on factory-console checks
  `https://factory-gpu.bearded-pompano.ts.net/v1/health` every 60 s, because
  factory-api cannot report its own node going down.
- `GET /v1/alerts` lists active alerts and the last 20 cleared ones, so the kiosk
  can show them too.

## Shared Slack Block Kit contract (MET-253)

Factory-api alerts, the console watchdog, and UPS control audit notifications
use this contract. The top-level `text` is an emoji and a short title, with no
URL, for notifications and accessibility. The unclean-shutdown fallback is the
exact transition text [below](#unclean-shutdown-notice-met-217), without an emoji.
Every payload disables both `unfurl_links` and `unfurl_media`.

| Style | Attachment color | Fallback emoji |
| --- | --- | --- |
| Critical | `#ff6a4f` | `:rotating_light:` / 🚨 |
| Warning | `#ffd447` | `:warning:` / ⚠️ |
| Resolved | `#7ee081` | `:white_check_mark:` / ✅ |
| Neutral | `#728894` | `:information_source:` / ℹ️ |

Except for pricing info messages, each payload has exactly one colored
attachment. Its blocks appear in this order:

1. One `section` with a bold `mrkdwn` title, without the fallback emoji.
2. An optional `section.fields` array with at most 10 entries. Each entry is one
   bold label followed by a newline and one value, not a paragraph of metrics.
3. One `context` block with `node · alert key or audit ID · Slack date · page link`.

Dynamic text escapes `&`, `<`, and `>` as `&amp;`, `&lt;`, and `&gt;` before it
enters `mrkdwn`. Every text object sets `verbatim: true` to prevent Slack from
automatically turning raw URLs or mentions in those values into links or pings.
Explicit dashboard links and dates still render. Slack dates use Unix **seconds**,
not stored milliseconds:
`<!date^<seconds>^{date_short_pretty} {time}|<YYYY-MM-DD HH:MM:SS UTC>>`.
Slack localizes the displayed time; the fallback explicitly names UTC.

Page links use `https://factory-gpu.bearded-pompano.ts.net` with these paths:

| Message | Path |
| --- | --- |
| Node, any `gpu:` alert, or unclean shutdown | `/devices/<node>` |
| Console watchdog | `/devices/factory-gpu` |
| Network | `/network` |
| UPS alert or UPS control audit | `/ups` |
| Meter sync or pricing | `/llm` |
| All others, including service alerts | `/` |

Pricing info uses a single top-level `context` block with the info emoji, title,
details, and LLM page link, with no attachment. Confirmation updates that same
message to `Confirmed: <title>` and sends no thread reply.

### Recovery messages

For a cleared non-info alert, the recovery reply uses the resolved style and
`Resolved after <duration>: <title>`. Its fields contain recovery-only facts,
such as UPS minimum charge and runtime, rather than repeating the opening
fields. Its context uses the recovery time. The parent update uses
`Resolved: <title>`, retains the original fields and opening time, and appends
`resolved after <duration>` to the context. Both use the same page route.

The reply (`chat.postMessage` with `thread_ts`) and parent update (`chat.update`
with `ts`) are separate persisted deliveries. A failed update does not replay
an accepted reply. The [state rules](#state-and-configuration) describe retries.
UPS control audit notifications are one-shot audit messages, not this recovery
lifecycle; their [severity mapping](ups.md#ups-control-slack-severity) follows
the recorded outcome.

Rendered Slack appearance remains unverified until Devon runs the approved
test in `#factory-alerts`. Payload tests do not prove Slack's rendered layout.

## Alerts

| Key | Opens when | Severity | Source |
| --- | --- | --- | --- |
| `node:<name>` | Tailscale reports the node offline for 5 min | critical | fleet collector (`tailscale status`) |
| `service:<node>/<service>` | the service fails 3 consecutive fleet checks (> 2) | warning | fleet collector |
| `gpu:temperature` | GPU 0 is above 85 °C for 2 min | critical | meter `/meter/gpu` sample (15 s) |
| `gpu:unavailable` | `nvidia-smi` has failed in every sample for 2 min and at least 4 samples in a row; the summary says whether the GPU is also gone from PCI; clears after 2 min of successful samples | critical | meter `/meter/gpu/details` sampler status and PCI presence |
| `gpu:hw_slowdown` | `hw_slowdown`, `hw_thermal_slowdown` or `hw_power_brake_slowdown` is active in every GPU 0 sample for 5 min; clears after 2 min without them | warning | meter `/meter/gpu/details/history` clock event reasons |
| `gpu:xid` | a new `NVRM: Xid` kernel log line appears in the current boot; summary gives the Xid code(s), the count and the newest line; clears after 30 min without a new Xid line | warning | `journalctl -k` (current boot) |
| `kernel:oom` | a new `Out of memory: Killed process` kernel line appears in the current boot; summary gives the count and the killed process; clears after 30 min without a new OOM line | warning | `journalctl -k` (current boot) |
| `kernel:hardware` | a new machine check, EDAC CE/UE, disk I/O error or uncorrected PCIe AER line appears in the current boot; clears after 30 min without a new one | critical | `journalctl -k` (current boot) |
| `systemd:failed:<unit>` | the unit has been `failed` for 1 min; clears after 2 min not failed | warning | `systemctl list-units --state=failed` (host collector, 30 s) |
| `systemd:restart_loop:<unit>` | systemd restarted the service automatically 3 or more times in 15 min (`NRestarts`); clears once 15 min pass without an automatic restart | warning | `systemctl show` `NRestarts` |
| `devices:fan:<name>` | a factory-gpu fan that has reported above 0 rpm reads 0 rpm or is missing in 2 consecutive slow samples; clears after 2 spinning samples | warning | `/sys/class/hwmon` fans (5 min slow sample) |
| `devices:fs:<id>:filling` | 3 consecutive slow samples project the filesystem full within 24 h from a sustained 2 h growth trend while under 25 % is free; clears after 3 samples projecting 48 h or more, or without a sustained trend | warning | factory-gpu filesystem capacity (5 min slow sample) |
| `devices:factory-kvm:kvmd:temperature` | kvmd's `hw.health.temp.cpu` is 80 °C or more in 3 consecutive fresh samples (1 min apart); clears after 3 consecutive samples below 75 °C, so readings from 75 to 80 °C hold it open | warning | factory-kvm kvmd over SSH (`kvm.json`, 1 min) |
| `devices:factory-kvm:kvmd:throttling` | kvmd reports `undervoltage`, `freq_capped` or `throttled` with `now: true` in 3 consecutive fresh samples; clears after 3 consecutive samples with every `now` flag false | warning | factory-kvm kvmd over SSH (`kvm.json`, 1 min) |
| `devices:factory-mac:disk:low_free` | factory-mac's data volume (`/System/Volumes/Data`) is under 10 % free in every live sample for 10 min; clears after 10 min at 15 % or more | warning | factory-mac agent `macos.data_volume` (15 s) |
| `ci:stuck_queue` | a GitHub Actions job has been queued over 15 min while a matching self-hosted runner (labels, runner group repository and workflow access) is online and idle; clears when no job meets that. The only CI alert: failures and offline runners are display only on `/ci` ([CI](ci.md)) | warning | `ci.json` (factory-ci.timer, 60 s) |
| `meter:sync` | no successful meter sync for 5 min (10 cycles) | warning | factory-api meter sync |
| `pricing:<family>:<model>` | `pricing.changed`: a new reference model is pending | info | pricing DB |
| `backup:status` | status is unavailable/unreadable, a backup or off-site push failed, a pending marker is stuck for 2 h, local success is older than 26 h, or the off-site recovery point is older than 26 h | warning | `/var/lib/factory-backup-status/status.json` |
| `clock:ntp` | `timedatectl show -p NTPSynchronized --value` is `no` | warning | timedatectl |
| `network:lan_down` | the open network event is `Down { lan }` and started 2 min or more ago; clears when that event closes or changes | critical | `net_events` (network collector, 30 s) |
| `network:wan_down` | the same for `Down { wan }`, an ISP outage | critical | `net_events` |
| `network:dns_down` | the same for `Down { dns }` | critical | `net_events` |
| `network:throughput_low` | the 3 most recent `ok` speed tests are all below `--network-throughput-low-mbps` (250 Mb/s) in either direction, skipping failed and timed-out tests between them; clears when the newest `ok` test is at or above it both ways | warning | `net_speed_tests` |
| `network:speedtest_failing` | the 3 most recent speed tests all failed or timed out; clears on the next `ok` test | warning | `net_speed_tests` |
| `retention:api`, `retention:meter` | 365-day request retention has skipped or failed for 24 h (`skipped_since_ms`); clears on a run that is allowed to prune | warning | API `/v1/health` `retention`; meter `/meter/health` `maintenance.retention` |
| watchdog | factory-gpu health fails 5 consecutive minutes | critical | factory-console |

### GPU alerts

Each `gpu:` key is one alert at a time, posted once when it opens and resolved
in its thread. The GPU source is unavailable only when the temperature sample,
meter's GPU details and the kernel log are all unreadable; otherwise each key
holds its own open alert while its own input is unreadable or stale (older
than 2 min) and neither fires nor clears.

- `gpu:unavailable` counts meter's failing streak, which meter keeps per 15 s
  sample: the first failure time and the consecutive failures. It fires at 2 min
  and 4 samples, so one failed or slow `nvidia-smi` never pages. A success resets
  the streak. The summary starts with `GPU not present on PCI` when no NVIDIA
  display controller (vendor `0x10de`, class `0x03xxxx`) is listed under
  `/sys/bus/pci/devices` (fallen off the bus); otherwise it gives the
  `nvidia-smi` error and the PCI address the GPU is still at. It clears after
  2 min of continuous successful samples with the GPU present; any failure
  restarts that 2 min. A missing reading alone (meter down, stale sample) is
  not this alert.
- `gpu:hw_slowdown` reads meter's stored raw detail history (last hour). A run starts at the
  first sample of the newest stretch where every sample has a hardware slowdown
  bit; a sample without one, or a gap of more than 60 s between samples, ends
  it. It fires when the run is 5 min old, never on a blip. While open, a short
  clear spell or a new short run keeps it open; it clears after 2 min of
  samples without those bits. `sw_power_cap`, `sw_thermal_slowdown`,
  `gpu_idle`, `sync_boost`, `applications_clocks_setting` and
  `display_clock_setting` are chart only.
- `gpu:xid` reads `journalctl --dmesg --boot --output=json --grep=Xid` every
  30 s and keeps the `NVRM: Xid` lines (journald may split `NVRM` into
  `SYSLOG_IDENTIFIER`; it is put back). Each read continues after the last
  cursor it read, at most 200 lines at a time. The first read after deployment records a baseline: lines already in
  the journal never alert. Earlier boots are never read; after a reboot, every
  Xid line of the new boot is new, including lines logged before factory-api
  started. A line alerts once: the cursor and the newest line time are kept in
  `alerts.json`, so a restart does not repeat it. New lines while it is open
  keep it open without another post.

**Journal access.** `factory-api.service` runs with
`SupplementaryGroups=systemd-journal`, which lets it read the journal
(`journalctl -k`) and nothing else: no journal writes, no `/dev/kmsg`, no root.
`install-factory-api.sh` installs that unit from the repository, so the
auto-deploy timer applies it with the binary. Without the group, `journalctl`
shows only factory-api's own journal, and with `--grep` it says nothing about
that. So each read first asks for one kernel message of the current boot
without `--grep`; when none is visible the journal counts as unreadable (logged
once as `kernel Xid lines unreadable`) and `gpu:xid` holds instead of reporting
a false all-clear. meter, which serves the
tailnet on `0.0.0.0:11434`, gets no extra privilege.

### Host alerts

These keys watch factory-gpu itself and never fire for a remote device or a
satellite. Each opens once, posts no repeat while open, and posts a threaded
recovery only after its clear rule holds. An unreadable or stale input holds an
open alert instead of clearing it. Pressure (PSI), the journal error rate,
Ollama latency and runner states are chart only: see
[Host monitoring](devices.md#host-monitoring).

- `kernel:oom` and `kernel:hardware` share one kernel log read with `gpu:xid`
  (`journalctl --dmesg --boot --grep=…`, 30 s, at most 200 lines per read) and
  follow its baseline, cursor and reboot rules. A line counts as hardware when it
  is a machine check (`[Hardware Error]`, `Machine check events logged`), an
  EDAC correctable or uncorrectable error, a block or NVMe I/O error, medium
  error or controller timeout (loop, optical, floppy and zram devices excluded),
  or a non-fatal or fatal PCIe AER error. Corrected AER errors and boot banners
  such as `EDAC MC: Ver:` never count. Their cursor is saved separately in
  `alerts.json`.
- `systemd:failed:<unit>` skips `factory-linux-runner.service` (standby), units
  a `service:` alert already watches (the `unit` entries in
  `factory-api/config/services.toml`), and `factory-backup.service` and
  `factory-autodeploy.service`, which `backup:status` and the `deploy:` alerts
  cover. A read older than 2 min holds open alerts.
- Transient `systemd-run` units (named `run-*` with a description starting
  `[systemd-run]`, such as the CI runner's podman probes) are not host units:
  they are never listed as failed and never open `systemd:failed:<unit>` or
  `systemd:restart_loop:<unit>`. An alert already open for one clears.
- `systemd:restart_loop:<unit>` compares each service's `NRestarts` with the
  previous reads in a 15 min window. A lower count, as after a manual restart,
  resets the baseline. A stopped or manually restarted unit never counts.
- `devices:fan:<name>` remembers every fan that has ever reported a nonzero speed
  in `alerts.json`, so a restart keeps that list. Headers that have always read
  0 rpm (`fan1` and `fan3`…`fan10` on factory-gpu today) never alert. A malformed
  reading or an unreadable hwmon directory holds instead of counting.
- `devices:fs:<id>:filling` needs a growth trend at least 1 h long within the
  last 2 h, with at least two thirds of the 5 min intervals growing, so one
  large write that is then deleted never fires. The 25 % free guard keeps a
  mostly empty disk quiet. The space alerts at 85 % and 95 % still apply.

`backup:status` already opens when the R2 recovery point is older than 26 h,
the last push failed, or the `r2` entry is missing while R2 is configured. Its
summary now also says when the last successful push finished.

**Advisory flags, never paged.** `GET /v1/gpu` `details.flags` and the kiosk
verdict strip show `pstate_not_idle` when GPU 0 utilization has stayed at or
below 5 % for 5 min and every sample in the last 2 min of that stretch reports a
P-state above P8 (P0 to P7); P8 or deeper (P12) is fine. They show
`hw_slowdown` as soon as a hardware slowdown run is active, before the alert's
5 min. PCIe current versus max is shown, not flagged: the driver drops the link
to gen 1 when the bus is idle, so the comparison means something only under load.

### factory-kvm alerts

factory-kvm (the PiKVM) is a satellite. These two keys are its only alerts;
CPU, memory, platform and past flags are chart only, and its being off is the
fleet's one-time `node:factory-kvm` info notice. Each needs 3 consecutive fresh
kvmd readings, counted per helper snapshot, so the 30 s engine never counts one
snapshot twice. An unreachable or failing read, a snapshot older than 3 min, or
fleet reporting factory-kvm offline neither opens nor clears either alert:
open alerts hold, and a missing reading breaks a run, so recovery needs 3 real
readings. Details are in [devices.md](devices.md#phase-3-factory-kvm).

### factory-console platform alerts

factory-console is a satellite, so these six keys are warnings and its being
off is only the fleet's `node:factory-console` notice. They read the
`platform` block of the console's newest live sample
([devices-ingest.md](devices-ingest.md#platform-block)). Batch-backfilled
samples never reach them. While the console is offline, its sample is stale
(45 s), or a reading is not `available`, every open alert holds and nothing
opens or clears; a gap restarts a pending timer. The engine runs every 30 s,
so a hold can take up to 30 s longer than written. Slack titles name the
console, and the link opens `/devices/factory-console`.

| Key | Opens when | Clears when |
| --- | --- | --- |
| `devices:factory-console:battery:health_drop` | battery health (full ÷ design capacity) is 5 points or more under the stored baseline for 30 min | health is back within 3 points of the baseline for 30 min |
| `devices:factory-console:t2:drivers` | a T2 piece seen present before is missing for 30 s (3 samples): `t2bce_core`, `t2bce_vhci` or `applesmc` not live in `/sys/module`, no readable applesmc fan, no Apple keyboard, or no readable coretemp sensor | every piece is present again for 30 s |
| `devices:factory-console:cooling:fan_stopped` | an applesmc chassis fan reads 0 rpm while the CPU package is 70 °C or more for 45 s (4 samples); the amdgpu fan is never used | every applesmc fan spins for 45 s |
| `devices:factory-console:kernel:oom` | `oom_kill` in `/proc/vmstat` rises within a boot, or a new boot starts with kills; the first reading ever stored is only a baseline | 30 min pass without another kill |
| `devices:factory-console:systemd:failed:<unit>` | the unit is `failed` for 1 min; a disabled or masked unit is ignored | 2 min not failed |
| `devices:factory-console:kiosk:liveness` | for 2 min: the kiosk Chrome is not running, the internal panel is off (disconnected, disabled, DPMS not `On`, or backlight 0 or blanked), or factory-api has seen no dashboard fetch from the console for 5 min | 2 min with the browser running, the screen on and a fetch within 5 min |

The battery baseline starts at the first reading, rises with any higher
reading, and re-anchors to the current reading after 30 days when no alert is
open and the reading is within 5 points, so slow aging never alerts. A dashboard
fetch is any successful `GET /v1/...` or `/version.json` that Tailscale Serve
forwards from one of the console's tailnet addresses; factory-api records it
without probing anything. Until factory-api knows the console's address, the
fetch check is `unsupported` and the alert uses only the browser and screen.
The battery baseline, the T2 pieces seen present, and the OOM count and boot
live in the alert state file (`platform` per device), so a factory-api restart
neither re-alerts old kills nor forgets the baseline. Dashboard fetches are kept
in memory: after a restart the 5 min starts again from the restart.

### factory-mac alert

factory-mac (the Mac mini CI host) is a satellite. `devices:factory-mac:disk:low_free`
is its only alert; its being off is only the fleet's `node:factory-mac` notice.
It reads `macos.data_volume.free_percent` from the newest live sample
([devices-ingest.md](devices-ingest.md#macos-block)), free space in the APFS
container the data volume shares.

| Opens when | Clears when |
| --- | --- |
| under 10 % free in every live sample for 10 min | 15 % or more free for 10 min |

Readings from 10 % to 15 % hold the alert as it is, so a volume hovering at
10 % opens once and posts one recovery. Batch-backfilled samples never reach
it. While factory-mac is offline, its sample is stale (45 s), or the data
volume is not `available`, an open alert holds and nothing opens or clears; a
gap restarts a pending timer. CPU, memory and thermal pressure, filesystems,
clock skew, failed launchd jobs, crashes, updates, SSD, Time Machine, the
runner, DerivedData and simulators are chart only: the phase 1 device keys
(telemetry, CPU, memory, filesystem space) never fire for factory-mac. FileVault is
intentionally off on factory-mac (it must log in unattended after a power
loss); nothing reads or alerts on it. The
Slack title is "factory-mac low on disk space", and the link opens
`/devices/factory-mac`. The agent's offline cache cleanup uses the same 10 %
([devices-ingest.md](devices-ingest.md#offline-cache-cleanup)) and notifies
nobody.

### Unclean shutdown notice (MET-217)

Each drive's first `unsafe_shutdowns` observation records a baseline without
posting. A later increase queues one top-level message in `#factory-alerts`:

```text
factory-gpu: unclean shutdown recorded on <drive> (N → M)
```

That exact string remains the top-level fallback `text`. The attachment uses
the warning layout and links to `/devices/factory-gpu`. This one-shot notice
has no parent update and no thread reply.

`<drive>` is the existing stable drive ID, preferring WWN or serial over the
kernel name. Baselines and queued notices share `alerts.json`, so a normal
factory-api restart does not post the same increase again. A lower counter
resets that drive's baseline without posting. Missing counters leave baselines
unchanged. A replacement with a new ID gets a new baseline.

This notice has no recovery, does not become an active health condition, and
does not duplicate SMART failure, spare, or media-error alerts. No update,
service, or maintenance-freshness alerts are added.

The condition stays open until it is actually gone. A node offline for 3 min after
a restart, or a service with only one failed check after a restart, therefore
**keeps** an existing alert open rather than clearing it. Services on a node that
Tailscale reports offline are covered by the node alert. Info alerts (pricing)
clear with a `Confirmed:` parent update and no recovery reply once the pending
selection is confirmed.

Network alerts follow `net_events` and `net_speed_tests` (docs/network.md). The
2 minutes count from the stored event's start, not from an engine timer. A down
event younger than 2 min holds a down alert that is already open. A factory-api
restart during an outage closes the event as `restart`, and the first tick after
it is only degraded by loss, so the down alert clears and opens again 2 min after
the next down tick. A newest `ok` test that is still slow, or a newest test that
still failed, holds its open alert. A tailnet outage has no alert in v1.

Production note: measured upload runs 325 to 515 Mb/s (daily median) against ~920 Mb/s download, so the default is 250 Mb/s; at 500 the alert would have opened 36 times on a healthy link.

**Unavailable sources.** A source that cannot be read (missing file, permission
denied, `tailscale status` failing, a stale GPU sample, a timer that is not
installed) is normally logged once as `alert source unavailable` and never alerts. Its
open alerts are held until it is readable again, then they clear normally.

**Backup status is an exception.** The collector turns missing, unreadable,
malformed, empty, or oversized backup status into a `backup:status` failure.
It uses the same Slack notification, deduplication, and recovery path as backup
errors. `backup-state.py` keeps the private original and atomically publishes
a `root:factory-api 0640` copy at the path above. No backup permissions are widened.
Local freshness uses `last_success_ms`; the optional `r2` entry uses
`recovery_point_ms`, not the upload receipt time. Both thresholds are 26 hours,
matching the proposed daily RPO with schedule margin. Pending attempts do not
hide an expired recovery point. See [off-site monitoring](offsite-backups.md#monitoring)
for detection ownership, tests, and the independent off-house monitoring requirement.

## State and configuration

State lives in `/var/lib/factory-api/alerts.json` (0600, written atomically with
fsync + rename, in the service's `StateDirectory`). It holds open alerts with
their Slack `ts`, the last 20 cleared alerts, per-drive unsafe-shutdown baselines,
the kernel Xid read position (boot ID, journal cursor, newest line time and when
new Xid lines last arrived), the same position and last-seen times for the
`kernel:oom` and `kernel:hardware` lines (`kernel`), the fans that have
reported a nonzero speed (`fans`), and pending recovery replies, parent
updates, and shutdown notices. Both new fields are optional, so older files
still load.
It is not in SQLite (the cache DB is due for its MET-92
rebuild). An unreadable file is moved aside as `alerts.json.corrupt-<ms>`.

Recovery replies and parent updates retry independently, starting at 30 s and
doubling to a 15 min cap, with at most 12 attempts per delivery. The engine
attempts due replies before parent updates. The watchdog uses the same policy;
its timer checks due retries once per minute. Openings and shutdown notices keep retrying.
Every Slack result is saved before the next network request, so an accepted
reply is not replayed when an update fails or the process restarts.
If the state file cannot be written, delivery pauses until it can be saved;
alert evaluation and `GET /v1/alerts` continue. This also prevents a failed
acknowledgement write from allowing another Slack request in the same tick.

Existing `alerts.json` and watchdog state remain readable, including old queued
messages. MET-253 does not change SQLite schemas or the ambiguous acceptance
window: a Slack timeout, or a crash after Slack accepts a post but before its
acknowledgement is saved, can still cause a duplicate. Local state and Slack do
not share a transaction.
Pending condition timers (5 min offline, 2 min hot, the 2 min GPU recovery
holds) and consecutive-failure counts restart with the process. The
`gpu:unavailable` streak and `gpu:hw_slowdown` run come from meter and restart
with meter instead.

| Setting | Default |
| --- | --- |
| `$CREDENTIALS_DIRECTORY/slack-bot-token` | absent: alerts are evaluated and logged, never posted |
| `FACTORY_ALERTS_CHANNEL` / `--alerts-channel` | `C0C9N9HCRG8` |
| `FACTORY_ALERTS_SLACK_URL` / `--alerts-slack-url` | `https://slack.com/api` |
| `FACTORY_API_ALERTS_STATE` / `--alerts-state` | `/var/lib/factory-api/alerts.json` |
| `FACTORY_API_BACKUP_STATUS` / `--backup-status` | `/var/lib/factory-backup-status/status.json` |
| `FACTORY_API_NETWORK_THROUGHPUT_LOW_MBPS` / `--network-throughput-low-mbps` | `250` (1 to 100000) |

The token is never logged. Startup logs only `alerts: Slack token loaded; posting
enabled` or `alerts: Slack token absent; ...`.

The watchdog reads the same credential name and `FACTORY_ALERTS_CHANNEL` /
`FACTORY_ALERTS_SLACK_URL`, plus `FACTORY_WATCHDOG_HEALTH_URL`,
`FACTORY_WATCHDOG_STATE` (`/var/lib/factory-watchdog/state.json`) and
`FACTORY_WATCHDOG_THRESHOLD` (5). It does not count a failure while
factory-console's own clock is unsynchronized, because TLS then fails for
reasons unrelated to factory-gpu (MET-99).

## Install

The installers take the bot token **on stdin only** and store it as
`/etc/factory-alerts/slack-token` (root, 0600):

- `--node factory-gpu` adds
  `/etc/systemd/system/factory-api.service.d/50-factory-alerts.conf`
  (`LoadCredential=slack-bot-token:/etc/factory-alerts/slack-token`). It restarts
  factory-api only if the token or drop-in changed, then checks health and the
  `Slack token loaded` log line. The installed factory-api must already include
  MET-150. `install-factory-api.sh` and `rollback-factory-api.sh` accept this
  one drop-in, but only when it matches the repository copy.
- `--node factory-console` installs `factory-watchdog.py` in
  `/usr/local/lib/factory-alerts`, plus `factory-watchdog.service` (`DynamicUser`,
  `LoadCredential`) and `.timer`. It enables the timer and runs one check. A
  token change needs no restart.
- `--test-alert` (no stdin) posts one live test message, a resolved threaded
  reply, and a resolved parent update from that node through a transient unit
  using the same credential.

**Snapshots and restore.** Before changing anything, each install run saves a
root-only snapshot in `/var/backups/factory-alerts/<UTC time>.XXXXXX` (0700). It
holds the previous token copy (0600), the previous drop-in or watchdog files (or
markers that they were absent), and the previous factory-api or timer state. The
installer prints the snapshot path. If a later step fails, such as factory-api
not reporting the token as loaded or the first watchdog run failing, the
installer restores that snapshot automatically: the previous working token,
files and service state. A rerun that changes nothing takes no snapshot.
Snapshots are kept until removed by hand, and each one holds a copy of the token.

`rollback-alerts.sh --node <node> <snapshot>` restores the state saved before that
run. Rolling back a first-install snapshot, or running without a snapshot, removes
everything the installer adds. On factory-gpu, removal deletes the drop-in, then
the token, and restarts factory-api if it is running. On the console, removal
disables and removes the timer, service, script and state. The API's
`alerts.json` stays; without a token the engine only logs.

Pipe the token over plain `ssh -T`, a byte stream with no PTY, for example
`op read 'op://Factory/Factory Alerts Slack bot token/credential' | ssh -T "$FACTORY_USER@$FACTORY_GPU" 'sudo -n bash /home/agent/work/factory/deploy/alerts/install-alerts.sh --node factory-gpu'`.
Do not pipe it through `gpu-ssh` or `console-ssh`, whose `_factory_ready` step
can print or fail, and never put it in argv, an environment variable or a
staging file.

## Tests and sandbox check

- `cargo test -p factory-api --lib alerts` covers the engine with a fake clock and
  a fake Slack server. It checks:
  - open, debounce and threaded recovery;
  - restart, missing token, unavailable source and retries;
  - every signal rule, including the host alerts: kernel lines alert once
    per new line, failed units skip standby and covered units, restart loops
    skip the standby runner, never-spinning fans stay quiet, and a fill trend needs three
    sustained samples under the free guard;
  - interrupted deliveries. One post is acknowledged and the next hangs, then the
    engine is aborted and restarted. The acknowledged opening or recovery is never
    reposted, and later recoveries still thread under the original `ts`. Each
    Slack result is persisted before the next network call.
- `cargo test -p factory-api --test deploy_alerts` runs
  `deploy/alerts/test-watchdog.py` and `deploy/alerts/test-install.py`. The first
  checks the watchdog against a fake health endpoint and a fake Slack server. The
  second checks the installers, snapshots, failed-update restore and rollback
  against a fake root, with synthetic tokens.

`scripts/sandbox` has no Slack hook. There factory-api runs without a token, so
alerts are evaluated and logged but never posted. To see payloads, give a local
sandbox run a namespace-local fake Slack. That means a synthetic
`CREDENTIALS_DIRECTORY` token plus `FACTORY_ALERTS_SLACK_URL` on the factory-api
command in `scripts/sandbox-shims/runtime.py`, as a temporary change you do not
commit. To force an alert, pause the fake Ollama with
`kill -STOP <host pid of target/release/fake-ollama>`. Killing it would stop the
whole sandbox. The `fake-ollama` service alert opens after three failed fleet
checks. Resume it with `kill -CONT` to get the threaded recovery, and compare
`GET /v1/alerts` before and after.
