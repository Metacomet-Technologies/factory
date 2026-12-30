# Devices ingestion

Remote factory nodes push host telemetry to factory-api over one authenticated
endpoint. factory-api (`factory-api/src/devices_ingest.rs`, `device_auth.rs`)
implements the contract below: the endpoint, per-device bearer credentials,
ingest semantics, per-device health and alerts, reads and SSE; the kiosk
Devices pages show each device. The factory-console agent is `devices-agent/`,
installed by Devon with `deploy/devices-agent/install-devices-agent.sh`
([section 4](#4-factory-console-agent)). Ingest uses the existing Serve mount;
there is no separate tailnet policy, firewall or Serve configuration.
Operations are in [devices.md](devices.md#phase-2a-remote-devices) and
[devices.md](devices.md#phase-2b-factory-console-agent).

Phase 1 ([devices.md](devices.md)) collects factory-gpu inside factory-api.
Phase 2 lets another factory node, first factory-console, push its own host
telemetry to that same factory-api. factory-console is an Ubuntu T2 MacBook
(kiosk, backups, overflow Amp runner, watchdog). It has no NVIDIA GPU, and its
sensors must be discovered, not assumed.

The base types are the phase-1 types in `factory-api/src/devices.rs`
(`Metric`, `Availability`, `HostIdentity`, `Cpu`, `Ram`, `Filesystem`, `Drive`,
`SmartStatus`, `DiskIo`, `Network`, `Cooling`, `BackupView`, `ClockView`,
`RebootView`, `CollectorHealth`) and the storage in `devices_history.rs` and
`devices_schema.sql`. Everything below is additive within API v1.

## 1. Contract

### Endpoint

```
POST /v1/devices/{device_id}/samples
Host: factory-gpu.bearded-pompano.ts.net   (existing Serve "/" mount -> 127.0.0.1:8080)
Authorization: Bearer fdv1_<43 base64url characters>
Content-Type: application/json
```

One request carries exactly one sample, and only this endpoint is live: it
alone updates current state, health, SSE and alerts. Samples the agent could not
send live are backfilled through `POST /v1/devices/{device_id}/samples/batch`
([Batch backfill](#batch-backfill)), which writes history only. Any other
method on either path returns 405 with `Allow: POST`. The existing
`GET /v1/devices`, `GET /v1/devices/{device_id}` and
`GET /v1/devices/{device_id}/history` stay GET-only.

`device_id` matches `^[a-z0-9][a-z0-9-]{0,62}$`. `factory-gpu` is reserved for
the local phase-1 collector and can never be written through this endpoint.
Token enrollment also reserves `fs`, `smart`, `cpu`, `power`, and `telemetry`
to prevent collisions with local alert keys.

### Schema version

`schema_version` is a required integer. The only accepted value is `1`. The
server lists what it accepts in `accepted_schema_versions` on the
`unsupported_schema_version` error.

- Additive changes stay at version 1: a new optional field, a new array
  element type the server can ignore, or a new `Availability` value. Clients
  must not depend on new fields being honored by an older server.
- The server ignores unknown fields at any level, except the server-owned
  names listed below, which it rejects. A newer client therefore works
  against an older server.
- A breaking change (removed or renamed field, changed unit, changed meaning)
  needs version 2. The server then accepts both 1 and 2 for at least 30 days.
  Version 1 is deprecated by documenting the end date here and returning a
  `Deprecation` response header with that date. Removal returns
  `unsupported_schema_version`.

### Sample fields

All timestamps are integer Unix milliseconds UTC. All integers fit in
2^53 − 1 so JavaScript clients do not lose precision.

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `schema_version` | integer | yes | `1` |
| `device_id` | string | yes | Must equal the path id and the credential's device |
| `agent.name` | string ≤ 64 | yes | `factory-devices-agent` |
| `agent.version` | string ≤ 64 | yes | Agent semver, informational |
| `session_id` | UUID string | yes | Random v4 per agent process start |
| `seq` | integer ≥ 1 | yes | Per-session sample counter, see below |
| `observed_at_ms` | integer | yes | Device wall clock when the fast sample was taken |
| `sent_at_ms` | integer | yes | Device wall clock when this attempt was sent |
| `identity` | `HostIdentity` | yes | `hostname`, `boot_id` (Linux `/proc/sys/kernel/random/boot_id`), `uptime` |
| `cpu` | `Cpu` | yes | All six metrics |
| `memory` | `Ram` | yes | All five metrics |
| `filesystems` | `Filesystem[]` | yes, may be `[]` | Same exclusions as phase 1 |
| `drives` | `Drive[]` | yes, may be `[]` | Same shape as phase 1 |
| `disk_io` | `DiskIo` | yes | Summed over whole disks, skipping the phase-1 virtual names (`loop`, `ram`, `fd`, `dm-`, `md`, `zram`, `nbd`, `sr`, `zd`) |
| `network` | `Network` | yes | Summed over every interface except `lo`, as phase 1 |
| `cooling` | `Cooling` | yes | Temperatures and fans |
| `power` | `Power` or null | no | Adapter and battery readings from `power_supply`, added in MET-258 |
| `maintenance.backup` | `BackupView` | yes | From the node's published backup status |
| `maintenance.clock` | `ClockView` | yes | From `timedatectl`-equivalent sync state |
| `maintenance.reboot` | `RebootView` | yes | Read-only copy of the published reboot status (MET-178), mapped field for field; reboot policy is not changed |
| `collector` | `CollectorHealth` | yes | The agent's own fast/slow schedule and probe state |
| `queue` | `SampleQueue` or null | no | The agent's local queue, measured for this upload ([Queue report](#queue-report)) |

Server-owned fields are rejected with `400 server_owned_field` when present:
`health`, `gpus`, `generated_at_ms`, `warnings`, `maintenance.services`,
`maintenance.ups`. The server computes health with the phase-1 rules, takes
services from fleet, and reports `gpus: []` and UPS `unsupported` for every
remote device. A remote device cannot claim a GPU.

Every `Metric` object has all five fields: `value`, `unit`, `observed_at_ms`,
`availability`, `detail`. `detail` is a string ≤ 256 bytes or null.

- `availability` is one of `available`, `unsupported`, `permission_denied`,
  `stale`, `error`.
- `available` requires a finite numeric `value`. Every other availability
  requires `value: null`. Either mismatch is `400 invalid_metric`. Unknown is
  never sent as zero.
- A rate has no value on the first sample of a session. Send it as
  `stale` with detail `waiting for a second sample`, as phase 1 does.
- A counter reset or `boot_id` change restarts rate windows. A gap over 30 s
  between fast samples also restarts them. Rates are not interpolated.
- `observed_at_ms` on a metric may be older than the sample's
  `observed_at_ms` (slow inventory), never newer.

`SmartStatus`, `BackupView`, `ClockView` and `RebootView` follow the same rule:
fields other than `availability`, `observed_at_ms` and `detail` are null unless
`availability` is `available`.

### Power

`power` is optional in schema version 1. Omission or null preserves compatibility
with older agents. A non-null object contains all seven fields below, including
fields whose value is null.

| Field | Value |
| --- | --- |
| `availability` | `available`, `unsupported`, `permission_denied`, `stale`, or `error` |
| `observed_at_ms` | Integer UTC milliseconds, no newer than the sample's `observed_at_ms` |
| `adapter_online` | Boolean or null |
| `battery_status` | String of at most 64 bytes or null, such as `Charging` or `Discharging` |
| `battery_percent` | Finite number from 0 to 100 inclusive or null |
| `battery_power_w` | Finite watts from 0 to 1000 inclusive or null |
| `detail` | String of at most 256 bytes or null |

Unless `availability` is `available`, all four readings must be null.
`detail` may explain an unavailable source. With `available`, individual readings
may still be null when the host exposes only part of the power data.
Invalid types, ranges, or text lengths return `400 invalid_field` with the
`power.<field>` path. Non-null unavailable readings return `400 invalid_metric`.
A missing field returns `400 missing_field`.

Power uses its own observation timestamp for freshness. A fresh sample envelope
does not make an old power reading current.

### Platform block

`platform` is optional in schema version 1, like `power`: omission or null
keeps older agents and other devices valid. The factory-console agent sends it
with every fast sample (about 2 KiB). It carries the readings for
[the console platform alerts](alerts.md#factory-console-platform-alerts) and
the kiosk's Laptop health, Kiosk and Laptop history panels. The schema is
`Platform` in `factory-api/openapi.json`; the example is
`factory-api/tests/fixtures/devices-ingest/platform.json`.

| Field | Value |
| --- | --- |
| `observed_at_ms` | Integer UTC ms, no newer than the sample's |
| `kernel` | `uname -r`, at most 256 bytes, or null |
| `battery` | `cycle_count`, `full`, `full_design`, `unit` (`uAh` or `uWh`), `health_percent` (0 to 200, one decimal) from the first `type=Battery` supply |
| `charge_limit` | `percent` (0 to 100) and `source` path: applesmc `battery_charge_limit`, else `charge_control_end_threshold`; read only |
| `cpu_package` | Metric in `C`: coretemp `Package id 0` |
| `chassis_fans` | At most 8 named metrics in `rpm`, applesmc fans only (never amdgpu) |
| `gpu_temperature` | Metric in `C`: amdgpu `temp1` (edge) |
| `throttling` | `core_events`, `package_events`: `thermal_throttle` counts since boot, each core and package counted once |
| `memory_pressure` | `/proc/pressure/memory` `some` and `full` (avg10/60/300 in 0 to 100, `total_us`) |
| `t2` | At most 16 `components` with `name`, `present`, `detail`: `t2bce_core`, `t2bce_vhci`, `applesmc`, `fans`, `keyboard`, `sensors` |
| `oom_kills` | `count`: `oom_kill` from `/proc/vmstat` since boot |
| `units` | At most 64 `failed` units with `name` and `unit_file_state`; transient units are left out |
| `ssd` | At most 16 entries per SMART snapshot drive: `kernel`, `percentage_used` (0 to 255), `unsafe_shutdowns` |
| `kiosk` | `browser_running`, `browser_user`, `app_host`, `panel`, `panel_status`, `panel_dpms`, `backlight`, `backlight_percent` (0 to 100), `screen_on` |

Every sub-block has `availability` and `detail` with the usual meanings, and an
unavailable sub-block carries null readings. The agent reads all of it
unprivileged inside its existing sandbox: no root helper, capability or
writable path was added. A reading out of range becomes `error` on that
sub-block only, and the server refuses a block the agent would have changed
that way with `400 invalid_metric` at the sub-block path, or a malformed block
with `400 invalid_field` `platform`.

factory-api keeps the newest block in `/v1/devices/{id}` (`device.platform`)
and a 24 h in-memory chart series, live and backfilled alike, in
`/v1/devices/{id}/history` (`platform`, `platform_since_ms`; at most 360
points). `/v1/devices/{id}` also reports `dashboard_refresh`: the last dashboard
fetch factory-api served to the device's tailnet address. Alerts read only the
live block.

### macOS block

`macos` is optional in schema version 1, like `platform`: omission or null
keeps every other device and older agent valid. The factory-mac agent
([section 5](#5-macos-agent-factory-mac)) sends it with every fast sample
(about 2.3 KiB). The schema is `MacOs` in `factory-api/openapi.json`; the
example is `factory-api/tests/fixtures/devices-ingest/macos.json`.

| Field | Value |
| --- | --- |
| `observed_at_ms` | Integer UTC ms, no newer than the sample's |
| `os_version`, `os_build`, `model` | `kern.osproductversion`, `kern.osversion`, `hw.model`, or null |
| `data_volume` | `/System/Volumes/Data`: `size_bytes` (the APFS container), `free_bytes`, `free_percent` (0 to 100) |
| `memory_pressure` | `level` (`normal`, `warning`, `critical`) and `free_percent` from `kern.memorystatus_*` |
| `thermal` | `level` (`nominal`, `moderate`, `heavy`, `trapping`, `sleeping`) from `powermetrics --samplers thermal` (root) |
| `fans` | At most 8 named metrics in `rpm`; `unsupported` on macOS 27 (no fan or SMC sampler) |
| `ssd` | At most 8 internal disks: `device`, `model`, `smart_status`, `healthy` (true only for `Verified`, false only for `Failing`); any other status is `unsupported`, never healthy |
| `launchd` | `failed_count` and at most 32 `failed` jobs (`label`, `domain` `system` or `user`, `last_exit`): loaded, not running, last exit non-zero |
| `crashes` | `last_24h` and at most 8 `recent` (`process`, `at_ms`) `.ips`/`.crash` reports, system and CI user |
| `updates` | `pending`, `restart_required`, at most 8 `titles` from `softwareupdate -l --no-scan` (macOS's cached scan) |
| `time_machine` | `running`, `last_backup_ms`; `unsupported` when no destination is configured |
| `runner` | `label` of the runner's launchd job (the one running, else loaded, else installed: `tech.metacomet.factory-mac-runner`, `actions.runner.*` daemons, the CI user's `actions.runner.*` agents), `online` (`Runner.Listener` running), `busy` (`Runner.Worker` running), and in `detail` the other installed runner jobs; with a runner job installed but its listener down it is `available` with `online` false; `unsupported` only without any runner job |
| `derived_data` | `bytes` in the CI user's `~/Library/Developer/Xcode/DerivedData` |
| `simulators` | `count` of the CI user's simulator devices |

Every sub-block has `availability`, `observed_at_ms` and `detail`, and an
unavailable sub-block carries null readings. The slow readers run on their own
schedule (thermal and launchd 60 s, runner 30 s, crashes, simulators and Time
Machine 5 min, DerivedData 15 min, SSD and updates 30 min), so a sub-block's
`observed_at_ms` can be older than the block's. Out-of-range readings and
malformed blocks are refused the same way as `platform`, at the `macos`
sub-block path.

factory-api keeps the newest block in `/v1/devices/{id}` (`device.macos`) and
a 24 h in-memory chart series, live and backfilled alike, in
`/v1/devices/{id}/history` (`macos`, `macos_since_ms`; at most 360 points).
Only the live block's `data_volume.free_percent` alerts
([alerts.md](alerts.md#factory-mac-alert)).

### Queue report

`queue` is optional in schema version 1: omission or null keeps older agents
valid, and an older server ignores it as an unknown key. The Linux and macOS
agents measure their [local queue](#agent-queue) just before every live upload
attempt, retries included, and attach the report to that body only. Backfilled
samples carry none: their stored body is unchanged. The schema is `SampleQueue`
in `factory-api/openapi.json`. Every field is required and is an integer ≥ 0,
except `oldest_backlog_age_ms`, which may be null.

| Field | Meaning |
| --- | --- |
| `observed_at_ms` | Device clock when the agent measured the queue; at most 60 s in the future (`400 clock_skew`) |
| `backlog_samples` | Unsent samples in the queue, not counting the one this upload carries |
| `oldest_backlog_age_ms` | Age of the oldest of them at `observed_at_ms`; null when there are none |
| `stored_samples` | Every sample in the queue file, sent (kept 24 h) or not |
| `used_bytes`, `max_bytes` | Bytes the queue's rows and indexes use, and the size cap |
| `evicted_samples` | Unsent samples the size cap deleted since `since_ms` |
| `expired_samples` | Unsent samples deleted after 7 days since `since_ms` |
| `discarded_samples` | Samples never delivered since `since_ms`: they failed the agent's local contract check, could not be written to the queue, or factory-api rejected them |
| `since_ms` | Device clock when the agent process started; the three counters start there |

A malformed block refuses the sample (`400 missing_field` or `invalid_field`
at the `queue.*` path), like any other field.

factory-api keeps the report from the newest accepted live sample in
`/v1/devices/{id}` as `ingest.queue`, with `received_at_ms` (server clock) added:
the last upload that got through. A report replaces the held one only when its
`observed_at_ms` is newer. A live sample that carries no report sets
`ingest.queue` to null, so a reinstalled older agent never shows the numbers of
a newer one. Null means unknown, never an empty queue: the device runs an older
agent, or nothing has uploaded since factory-api started (the report lives in
memory only). Duplicate, out-of-order, expired and backfilled samples never
change it. factory-gpu and factory-kvm have no devices-agent and always report
`ingest` (or its queue) as null.

### Units and ranges

Each field has one fixed unit string. A different unit is
`400 invalid_metric`. Values outside the range are `400 invalid_metric`.

| Unit | Fields | Range |
| --- | --- | --- |
| `%` | `cpu.utilization`, `cpu.iowait`, filesystem `used_percent`, `inodes_used_percent`, drive `available_spare` | 0–100 |
| `load` | `cpu.load1`, `load5`, `load15` | ≥ 0 |
| `C` | `cpu.temperature`, drive `temperature`, `cooling.temperatures[]` | −40 to 150 |
| `bytes` | `memory.*`, filesystem `size`, `used`, drive `size` | integer, 0 to 2^53 − 1 |
| `B/s` | `disk_io.*`, `network.*` | ≥ 0, ≤ 1e12 |
| `s` | `identity.uptime` | ≥ 0 |
| `count` | drive `media_errors` | integer ≥ 0 |
| `rpm` | `cooling.fans[]` | 0–30000 |

`spare_threshold_percent` is 0–100 or null.

### Identity

- **Device:** `device_id`. It is bound to the credential (section 3), not to
  `hostname`. `hostname` is display and collision evidence only.
- **Boot:** `identity.boot_id`. A change means the host rebooted.
- **Session:** `session_id`. A new UUID on every agent process start.
- **Sample:** `(device_id, session_id, seq)`. `seq` starts at 1 and increases
  by exactly 1 for each fast sample the agent creates. A retry resends the
  same sample with the same `session_id`, `seq` and `observed_at_ms`; only
  `sent_at_ms` changes. A gap in `seq` means the agent dropped samples from
  its buffer.

### Capability and error states

The agent reports what it found on this host, per source:

| Situation | Encoding |
| --- | --- |
| Sensor or tool does not exist (no fan controller, no `smartctl`, T2 drive SMART not exposed) | `unsupported`, detail names the missing piece |
| Source exists but the unprivileged agent cannot read it | `permission_denied` |
| Read failed, timed out or parsed badly | `error` |
| Value not yet computable (first rate) | `stale` |
| Whole category empty and unsupported | `[]` plus `cooling.fans_availability: "unsupported"` or `collector.smart: "unsupported"` |

Phase-1 health rules apply: unsupported fans and unsupported SMART do not
fail the host, and unsupported SMART is not shown as healthy.

### Freshness

The server stamps `received_at_ms` from its own clock when the request is
accepted. Two ages are shown for a remote device:

- **Transport age:** `now − last received_at_ms`.
- **Collection age:** `now − observed_at_ms` of the current sample.

The device is `stale` when transport age exceeds 45 s (three 15 s intervals)
or collection age exceeds 45 s. A remote device that has not sent a sample
since factory-api started is `unknown` with warning `waiting for first sample`.
The next accepted fresh sample recovers it. A connected agent is not proof
any metric is healthy.

`GET /v1/devices/{device_id}` gains one additive nullable field on
`DeviceView`, `ingest`. It is null for `factory-gpu`:

```json
{
  "source": "remote",
  "last_received_at_ms": 1792238415180,
  "session_id": "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
  "seq": 42,
  "agent_version": "0.1.0",
  "clock_skew_ms": -180,
  "clock_skew_flagged": false,
  "dropped_samples": 0,
  "identity_conflict": false
}
```

`clock_skew_ms` is `sent_at_ms − received_at_ms` of the last accepted request.
It includes network latency. `clock_skew_flagged` is true while its magnitude
exceeds 5 s, more than tailnet latency explains, and the view then carries the
warning `clock skew: device clock is N s ahead of|behind factory-api`. The flag
is display only: it opens no alert and does not change health. (factory-gpu's
own `clock:ntp` alert covers only factory-gpu.)

### Limits

| Limit | Value | Error |
| --- | --- | --- |
| Request body | 64 KiB | 413 `body_too_large` |
| `filesystems` | 32 | 400 `too_many_items` |
| `drives` | 16 | 400 `too_many_items` |
| `cooling.temperatures` | 64 | 400 `too_many_items` |
| `cooling.fans` | 16 | 400 `too_many_items` |
| Any id, name, source, mountpoint, model, fstype | 256 bytes | 400 `invalid_field` |
| Any `detail` or `error` string | 256 bytes | 400 `invalid_field` |
| Duplicate filesystem or drive `id`, or duplicate sensor `name` | none allowed | 400 `invalid_field` |
| Requests per device | 4 per second, burst 8 | 429 `rate_limited` with `Retry-After` |
| Request time | 4 s (existing layer) | 504 `request_timeout` |

The complete example below is about 4.5 KiB compact.

### Example: complete sample

All sources available.

```json
{
  "schema_version": 1,
  "device_id": "factory-console",
  "agent": {
    "name": "factory-devices-agent",
    "version": "0.1.0"
  },
  "session_id": "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
  "seq": 42,
  "observed_at_ms": 1792238415000,
  "sent_at_ms": 1792238415180,
  "identity": {
    "hostname": "factory-console",
    "boot_id": "0b7d6c1e-8f2a-4c3b-9d4e-5f6a7b8c9d0e",
    "uptime": {
      "value": 86400.5,
      "unit": "s",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    }
  },
  "cpu": {
    "utilization": {
      "value": 12.5,
      "unit": "%",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "iowait": {
      "value": 0.4,
      "unit": "%",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "load1": {
      "value": 0.62,
      "unit": "load",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "load5": {
      "value": 0.55,
      "unit": "load",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "load15": {
      "value": 0.48,
      "unit": "load",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "temperature": {
      "value": 51.0,
      "unit": "C",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    }
  },
  "memory": {
    "total": {
      "value": 17179869184,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "available": {
      "value": 11811160064,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "used": {
      "value": 5368709120,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "swap_total": {
      "value": 2147483648,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "swap_free": {
      "value": 2147483648,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    }
  },
  "filesystems": [
    {
      "id": "/dev/nvme0n1p2\t/",
      "source": "/dev/nvme0n1p2",
      "mountpoint": "/",
      "fstype": "ext4",
      "size": {
        "value": 245107195904,
        "unit": "bytes",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "used": {
        "value": 61276798976,
        "unit": "bytes",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "used_percent": {
        "value": 25.0,
        "unit": "%",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "inodes_used_percent": {
        "value": 4.1,
        "unit": "%",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      }
    }
  ],
  "drives": [
    {
      "id": "eui.0025388b91b2c3d4",
      "kernel": "nvme0n1",
      "model": "APPLE SSD AP0256M",
      "size": {
        "value": 251000193024,
        "unit": "bytes",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "smart": {
        "availability": "available",
        "passed": true,
        "observed_at_ms": 1792238300000,
        "detail": null
      },
      "available_spare": {
        "value": 100,
        "unit": "%",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "spare_threshold_percent": 2,
      "media_errors": {
        "value": 0,
        "unit": "count",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "media_critical": false,
      "temperature": {
        "value": 38,
        "unit": "C",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      }
    }
  ],
  "disk_io": {
    "read": {
      "value": 4096.0,
      "unit": "B/s",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "write": {
      "value": 81920.0,
      "unit": "B/s",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    }
  },
  "network": {
    "rx": {
      "value": 2048.0,
      "unit": "B/s",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "tx": {
      "value": 1536.0,
      "unit": "B/s",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    }
  },
  "cooling": {
    "temperatures": [
      {
        "name": "coretemp Package id 0",
        "metric": {
          "value": 51.0,
          "unit": "C",
          "observed_at_ms": 1792238415000,
          "availability": "available",
          "detail": null
        }
      }
    ],
    "fans": [
      {
        "name": "applesmc fan1",
        "metric": {
          "value": 1800,
          "unit": "rpm",
          "observed_at_ms": 1792238415000,
          "availability": "available",
          "detail": null
        }
      }
    ],
    "temperatures_availability": "available",
    "fans_availability": "available"
  },
  "power": {
    "availability": "available",
    "observed_at_ms": 1792238415000,
    "adapter_online": true,
    "battery_status": "Charging",
    "battery_percent": 80,
    "battery_power_w": 26.6,
    "detail": null
  },
  "maintenance": {
    "backup": {
      "availability": "available",
      "last_success_ms": 1792234815000,
      "last_attempt_ms": 1792234815000,
      "error": null,
      "observed_at_ms": 1792238415000
    },
    "clock": {
      "synchronized": true,
      "availability": "available",
      "observed_at_ms": 1792238415000
    },
    "reboot": {
      "availability": "available",
      "reboot_required": false,
      "pending_since_ms": null,
      "days_pending": 0,
      "consecutive_skips": 0,
      "alert_due": false,
      "last_check_ms": 1792231215000,
      "last_decision": "not-needed",
      "detail": null
    }
  },
  "collector": {
    "fast_interval_ms": 15000,
    "slow_interval_ms": 300000,
    "last_fast_ms": 1792238415000,
    "last_slow_ms": 1792238300000,
    "fast_ok": true,
    "filesystems": "available",
    "drives": "available",
    "smart": "available",
    "detail": null
  }
}
```

### Example: partial sample

First sample after an agent restart. Rates wait for a second sample, the
filesystem capacity probe failed, backup status could not be parsed, and the
reboot status file is unreadable. Good readings stay.

```json
{
  "schema_version": 1,
  "device_id": "factory-console",
  "agent": {
    "name": "factory-devices-agent",
    "version": "0.1.0"
  },
  "session_id": "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d",
  "seq": 1,
  "observed_at_ms": 1792238415000,
  "sent_at_ms": 1792238415095,
  "identity": {
    "hostname": "factory-console",
    "boot_id": "0b7d6c1e-8f2a-4c3b-9d4e-5f6a7b8c9d0e",
    "uptime": {
      "value": 31.2,
      "unit": "s",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    }
  },
  "cpu": {
    "utilization": {
      "value": null,
      "unit": "%",
      "observed_at_ms": 1792238415000,
      "availability": "stale",
      "detail": "waiting for a second sample"
    },
    "iowait": {
      "value": null,
      "unit": "%",
      "observed_at_ms": 1792238415000,
      "availability": "stale",
      "detail": "waiting for a second sample"
    },
    "load1": {
      "value": 0.62,
      "unit": "load",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "load5": {
      "value": 0.55,
      "unit": "load",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "load15": {
      "value": 0.48,
      "unit": "load",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "temperature": {
      "value": 51.0,
      "unit": "C",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    }
  },
  "memory": {
    "total": {
      "value": 17179869184,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "available": {
      "value": 11811160064,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "used": {
      "value": 5368709120,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "swap_total": {
      "value": 2147483648,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    },
    "swap_free": {
      "value": 2147483648,
      "unit": "bytes",
      "observed_at_ms": 1792238415000,
      "availability": "available",
      "detail": null
    }
  },
  "filesystems": [
    {
      "id": "/dev/nvme0n1p2\t/",
      "source": "/dev/nvme0n1p2",
      "mountpoint": "/",
      "fstype": "ext4",
      "size": {
        "value": null,
        "unit": "bytes",
        "observed_at_ms": 1792238415000,
        "availability": "error",
        "detail": "capacity missing"
      },
      "used": {
        "value": null,
        "unit": "bytes",
        "observed_at_ms": 1792238415000,
        "availability": "error",
        "detail": "capacity missing"
      },
      "used_percent": {
        "value": null,
        "unit": "%",
        "observed_at_ms": 1792238415000,
        "availability": "error",
        "detail": "capacity missing"
      },
      "inodes_used_percent": {
        "value": null,
        "unit": "%",
        "observed_at_ms": 1792238415000,
        "availability": "error",
        "detail": "capacity missing"
      }
    }
  ],
  "drives": [
    {
      "id": "eui.0025388b91b2c3d4",
      "kernel": "nvme0n1",
      "model": "APPLE SSD AP0256M",
      "size": {
        "value": 251000193024,
        "unit": "bytes",
        "observed_at_ms": 1792238415000,
        "availability": "available",
        "detail": null
      },
      "smart": {
        "availability": "available",
        "passed": true,
        "observed_at_ms": 1792238415000,
        "detail": null
      },
      "available_spare": {
        "value": 100,
        "unit": "%",
        "observed_at_ms": 1792238415000,
        "availability": "available",
        "detail": null
      },
      "spare_threshold_percent": 2,
      "media_errors": {
        "value": 0,
        "unit": "count",
        "observed_at_ms": 1792238415000,
        "availability": "available",
        "detail": null
      },
      "media_critical": false,
      "temperature": {
        "value": 38,
        "unit": "C",
        "observed_at_ms": 1792238415000,
        "availability": "available",
        "detail": null
      }
    }
  ],
  "disk_io": {
    "read": {
      "value": null,
      "unit": "B/s",
      "observed_at_ms": 1792238415000,
      "availability": "stale",
      "detail": "waiting for a second sample"
    },
    "write": {
      "value": null,
      "unit": "B/s",
      "observed_at_ms": 1792238415000,
      "availability": "stale",
      "detail": "waiting for a second sample"
    }
  },
  "network": {
    "rx": {
      "value": null,
      "unit": "B/s",
      "observed_at_ms": 1792238415000,
      "availability": "stale",
      "detail": "waiting for a second sample"
    },
    "tx": {
      "value": null,
      "unit": "B/s",
      "observed_at_ms": 1792238415000,
      "availability": "stale",
      "detail": "waiting for a second sample"
    }
  },
  "cooling": {
    "temperatures": [
      {
        "name": "coretemp Package id 0",
        "metric": {
          "value": 51.0,
          "unit": "C",
          "observed_at_ms": 1792238415000,
          "availability": "available",
          "detail": null
        }
      }
    ],
    "fans": [
      {
        "name": "applesmc fan1",
        "metric": {
          "value": 1800,
          "unit": "rpm",
          "observed_at_ms": 1792238415000,
          "availability": "available",
          "detail": null
        }
      }
    ],
    "temperatures_availability": "available",
    "fans_availability": "available"
  },
  "maintenance": {
    "backup": {
      "availability": "error",
      "last_success_ms": null,
      "last_attempt_ms": null,
      "error": null,
      "observed_at_ms": 1792238415000
    },
    "clock": {
      "synchronized": true,
      "availability": "available",
      "observed_at_ms": 1792238415000
    },
    "reboot": {
      "availability": "permission_denied",
      "reboot_required": null,
      "pending_since_ms": null,
      "days_pending": null,
      "consecutive_skips": null,
      "alert_due": null,
      "last_check_ms": null,
      "last_decision": null,
      "detail": "status file unreadable"
    }
  },
  "collector": {
    "fast_interval_ms": 15000,
    "slow_interval_ms": 300000,
    "last_fast_ms": 1792238415000,
    "last_slow_ms": 1792238415000,
    "fast_ok": true,
    "filesystems": "error",
    "drives": "available",
    "smart": "available",
    "detail": "filesystem capacity probe failed"
  }
}
```

### Example: unsupported SMART and sensors

The next sample on a host where `smartctl` is absent and no CPU temperature
or fan sensor is exposed, which is possible on the T2 MacBook. It is not
evidence the drive is healthy.

```json
{
  "schema_version": 1,
  "device_id": "factory-console",
  "agent": {
    "name": "factory-devices-agent",
    "version": "0.1.0"
  },
  "session_id": "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
  "seq": 43,
  "observed_at_ms": 1792238430000,
  "sent_at_ms": 1792238430210,
  "identity": {
    "hostname": "factory-console",
    "boot_id": "0b7d6c1e-8f2a-4c3b-9d4e-5f6a7b8c9d0e",
    "uptime": {
      "value": 86400.5,
      "unit": "s",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    }
  },
  "cpu": {
    "utilization": {
      "value": 12.5,
      "unit": "%",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "iowait": {
      "value": 0.4,
      "unit": "%",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "load1": {
      "value": 0.62,
      "unit": "load",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "load5": {
      "value": 0.55,
      "unit": "load",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "load15": {
      "value": 0.48,
      "unit": "load",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "temperature": {
      "value": null,
      "unit": "C",
      "observed_at_ms": 1792238430000,
      "availability": "unsupported",
      "detail": "no CPU temperature sensor"
    }
  },
  "memory": {
    "total": {
      "value": 17179869184,
      "unit": "bytes",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "available": {
      "value": 11811160064,
      "unit": "bytes",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "used": {
      "value": 5368709120,
      "unit": "bytes",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "swap_total": {
      "value": 2147483648,
      "unit": "bytes",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "swap_free": {
      "value": 2147483648,
      "unit": "bytes",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    }
  },
  "filesystems": [
    {
      "id": "/dev/nvme0n1p2\t/",
      "source": "/dev/nvme0n1p2",
      "mountpoint": "/",
      "fstype": "ext4",
      "size": {
        "value": 245107195904,
        "unit": "bytes",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "used": {
        "value": 61276798976,
        "unit": "bytes",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "used_percent": {
        "value": 25.0,
        "unit": "%",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "inodes_used_percent": {
        "value": 4.1,
        "unit": "%",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      }
    }
  ],
  "drives": [
    {
      "id": "eui.0025388b91b2c3d4",
      "kernel": "nvme0n1",
      "model": "APPLE SSD AP0256M",
      "size": {
        "value": 251000193024,
        "unit": "bytes",
        "observed_at_ms": 1792238300000,
        "availability": "available",
        "detail": null
      },
      "smart": {
        "availability": "unsupported",
        "passed": null,
        "observed_at_ms": 1792238300000,
        "detail": "smartctl absent"
      },
      "available_spare": {
        "value": null,
        "unit": "%",
        "observed_at_ms": 1792238300000,
        "availability": "unsupported",
        "detail": "SMART unsupported"
      },
      "spare_threshold_percent": null,
      "media_errors": {
        "value": null,
        "unit": "count",
        "observed_at_ms": 1792238300000,
        "availability": "unsupported",
        "detail": "SMART unsupported"
      },
      "media_critical": false,
      "temperature": {
        "value": null,
        "unit": "C",
        "observed_at_ms": 1792238300000,
        "availability": "unsupported",
        "detail": "SMART unsupported"
      }
    }
  ],
  "disk_io": {
    "read": {
      "value": 4096.0,
      "unit": "B/s",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "write": {
      "value": 81920.0,
      "unit": "B/s",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    }
  },
  "network": {
    "rx": {
      "value": 2048.0,
      "unit": "B/s",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    },
    "tx": {
      "value": 1536.0,
      "unit": "B/s",
      "observed_at_ms": 1792238430000,
      "availability": "available",
      "detail": null
    }
  },
  "cooling": {
    "temperatures": [],
    "fans": [],
    "temperatures_availability": "unsupported",
    "fans_availability": "unsupported"
  },
  "power": {
    "availability": "unsupported",
    "observed_at_ms": 1792238430000,
    "adapter_online": null,
    "battery_status": null,
    "battery_percent": null,
    "battery_power_w": null,
    "detail": "no power_supply battery or adapter"
  },
  "maintenance": {
    "backup": {
      "availability": "available",
      "last_success_ms": 1792234815000,
      "last_attempt_ms": 1792234815000,
      "error": null,
      "observed_at_ms": 1792238430000
    },
    "clock": {
      "synchronized": true,
      "availability": "available",
      "observed_at_ms": 1792238430000
    },
    "reboot": {
      "availability": "available",
      "reboot_required": false,
      "pending_since_ms": null,
      "days_pending": 0,
      "consecutive_skips": 0,
      "alert_due": false,
      "last_check_ms": 1792231215000,
      "last_decision": "not-needed",
      "detail": null
    }
  },
  "collector": {
    "fast_interval_ms": 15000,
    "slow_interval_ms": 300000,
    "last_fast_ms": 1792238430000,
    "last_slow_ms": 1792238300000,
    "fast_ok": true,
    "filesystems": "available",
    "drives": "available",
    "smart": "unsupported",
    "detail": null
  }
}
```

### Responses

Success is always 200. Both results tell the agent to drop the sample from
its buffer.

Stored:

```json
{
  "result": "stored",
  "device_id": "factory-console",
  "session_id": "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
  "seq": 42,
  "observed_at_ms": 1792238415000,
  "received_at_ms": 1792238415180,
  "current_updated": true,
  "history_written": true,
  "reason": null
}
```

Ignored (duplicate retry, older than current, or too old):

```json
{
  "result": "ignored",
  "device_id": "factory-console",
  "session_id": "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b",
  "seq": 42,
  "observed_at_ms": 1792238415000,
  "received_at_ms": 1792238416020,
  "current_updated": false,
  "history_written": false,
  "reason": "duplicate"
}
```

`reason` is null on `stored`. On `ignored` it is `duplicate`, `out_of_order`
or `expired`. A `stored` result with `history_written: false` has reason
`clock_unsynchronized`: the server clock or the sample's
`maintenance.clock.synchronized` is not true.

Errors use the existing `ApiError` body. Some add fields, which is additive.

```json
{ "error": { "code": "unsupported_schema_version", "message": "schema_version 2 is not accepted" }, "accepted_schema_versions": [1] }
```

```json
{ "error": { "code": "invalid_metric", "message": "cpu.utilization: value 140 outside 0-100", "field": "cpu.utilization" } }
```

| Status | Code | Retry? | When |
| --- | --- | --- | --- |
| 400 | `invalid_json` | no | Body is not JSON, or a number is not representable (`NaN`, `Infinity`, `1e400` are not valid JSON numbers or overflow) |
| 400 | `unsupported_schema_version` | no | `schema_version` missing or not accepted |
| 400 | `missing_field` | no | A required field is absent |
| 400 | `invalid_field` | no | Wrong type, bad id format, string too long, duplicate id |
| 400 | `invalid_metric` | no | Unit, range, or availability/value mismatch |
| 400 | `too_many_items` | no | An array exceeds its limit |
| 400 | `server_owned_field` | no | A server-owned field is present |
| 400 | `clock_skew` | no | `observed_at_ms` or `sent_at_ms` more than 60 s ahead of `received_at_ms` |
| 400 | `device_mismatch` | no | Body `device_id` differs from the path |
| 401 | `unauthorized` | after operator fix | Missing, malformed, unknown or revoked credential. Includes `WWW-Authenticate: Bearer` |
| 403 | `forbidden_device` | after operator fix | Valid credential for another device, or path is `factory-gpu` |
| 403 | `cross_site` | no | `Sec-Fetch-Site: cross-site`, as the other write endpoints |
| 405 | `method_not_allowed` | no | Not POST |
| 413 | `body_too_large` | no | Over 64 KiB |
| 415 | `unsupported_media_type` | no | Not `application/json` |
| 429 | `rate_limited` | yes, after `Retry-After` | Over the per-device rate |
| 500 | `internal` | yes | Storage failure; nothing was half-written |
| 503 | `shutting_down`, `overloaded` | yes | Existing behavior |
| 504 | `request_timeout` | yes | Existing 4 s layer |

Checks run in this order, so a client without a valid credential learns
nothing about payload rules: method, `Sec-Fetch-Site`, credential (401),
device binding (403), content type (415), body size (413), JSON and schema
(400), rate (429).

### Agent upload rules

- Take a fast sample every 15 s and slow inventory every 5 min, as phase 1.
- Write every sample to the local queue before sending it
  ([Agent queue](#agent-queue)). A sample leaves the send path only when
  factory-api answers for it.
- Send live only the newest sample this agent process took, one request at a
  time, through `/samples`. Every older unsent sample, including the previous
  run's, is backlog: after the live sample is answered, send the backlog oldest
  first in batches of at most 100 samples and 1 MiB through `/samples/batch`,
  pausing 500 ms between batches. A new sample always goes live before the next
  batch.
- Per-attempt timeout 5 s.
- Retry network errors, 408, 429 and every 5xx with full-jitter exponential
  backoff from 1 s to 60 s, and honor `Retry-After`. A retry of the live sample
  sends the newest sample; the one it replaces becomes backlog.
- Never retry 400, 405, 413 or 415 on `/samples`. Log the code and field, and
  drop that sample from the send path. On `/samples/batch` a refused envelope
  halves the batch until the refused sample is alone, then drops only it.
- `/samples/batch` answering 404 or 405 means an older factory-api: keep the
  backlog and try again every 5 min while live samples continue.
- On 401, 403 or 404 for `/samples`, keep sampling into the queue, retry every
  5 min, and log once per hour. The operator fixes the credential.
- Logs never contain the token, the `Authorization` header, or the request
  body.

## 2. Ingest semantics

The server keeps, per remote device, the current sample and the last accepted
sample identity `(observed_at_ms, session_id, seq)` in memory, and history
in the existing `device_samples` / `device_rollup_hourly` tables, keyed
`(device_id, ts_ms)` with `ts_ms = observed_at_ms`. No schema change is needed
for history. Retention and rollups are the phase-1 rules, applied per device.

Rules, in order, after validation:

1. **Future timestamps.** `observed_at_ms` or `sent_at_ms` more than 60 s
   after `received_at_ms` is rejected with `400 clock_skew`. The agent drops it.
2. **Expired.** `observed_at_ms` more than 2 h before `received_at_ms` is
   `ignored / expired`. This bounds a replay of old captured requests.
3. **Duplicate.** Same `session_id` as the last accepted sample and
   `seq ≤` its `seq` is `ignored / duplicate`. Retries after a lost
   response land here.
4. **Out of order.** `observed_at_ms ≤` the last accepted `observed_at_ms`
   (any session) is `ignored / out_of_order`. Current state never moves
   backward. Every sample that passes this rule becomes the last accepted
   sample, whether or not it updates current.
5. **Current state.** Otherwise, the sample replaces the current sample only
   if it is fresh: `received_at_ms − observed_at_ms ≤ 45 s`. A drained backlog
   sample older than that writes history but leaves current alone, so the
   view stays honestly stale until a fresh sample arrives.
6. **History.** The existing `devices_history::record` inserts the row only if
   `ts_ms` is newer than the device's latest row, inside one immediate
   transaction with the hourly rollup. Rules 3 and 4 already drop retries;
   this check is the backstop, so a replayed sample cannot add a second row. History is skipped while the server clock or the
   sample's `maintenance.clock.synchronized` is not true, the same as phase 1.
7. **SSE.** A sample that updates current publishes the existing
   `devices.sample` event with that device's view. Clients tell devices apart
   by `device.device_id`. History-only writes publish nothing. A null event
   payload keeps its phase-1 meaning (the factory-gpu collector failed); a
   remote device never produces one.

Situations:

- **Clock skew.** The agent's wall clock is trusted for ordering within ±60 s
  in the future. Skew is shown as `ingest.clock_skew_ms`. Larger forward skew
  is rejected. Backward skew shows as collection age, and the device goes
  stale.
- **Device clock steps backward** (NTP correction). Samples older than the
  current one are `out_of_order` until the clock passes the last accepted
  time. The view goes stale in the meantime. History is never rewritten.
- **Retries and interrupted uploads.** The server commits current and history
  before responding. A lost response leads to a retry that returns
  `ignored / duplicate` or `out_of_order`. The agent drops it either way.
- **Agent restart.** New `session_id`, `seq` restarts at 1. Accepted, because
  ordering is by `observed_at_ms`, not `seq`.
- **Host reboot.** New `boot_id` and new session. Rate windows restart on the
  agent. The server shows the boot change through `identity.boot_id` and uptime.
- **Server restart.** Current state is lost and the device is `unknown` until
  the next fresh sample (≤ 15 s). The last accepted `observed_at_ms` is
  reloaded from the device's latest `device_samples` row (one indexed query
  per device), so a retry after restart is still `out_of_order`, and rule 6
  still blocks a duplicate row. Session and `seq` are unknown until the first
  sample, so the first retry reports `out_of_order`, not `duplicate`.
- **Sequence gaps.** A gap within one session adds to `ingest.dropped_samples`.
  It is not an error.
- **Identity collision.** Two agents sending under one device credential
  produce interleaved sessions or `boot_id`s. If the current session changes
  more than twice in 5 minutes, or two sessions alternate, the server sets
  `ingest.identity_conflict: true` and adds a warning naming both hostnames.
  It keeps accepting by the ordering rules, because blocking would hide the
  real host too. The fix is to revoke and reissue the credential.
- **Stale clients.** An agent with an old schema version gets
  `unsupported_schema_version` with the accepted list. An agent that stops
  sending makes the device stale after 45 s. It never shows its last frame as
  live.
- **Unknown devices.** A device exists only when a credential is enrolled for
  it. No credential matches an unenrolled id, so it gets 401 or 403. There is
  no auto-registration.
- **factory-gpu.** Always 403 on ingest. The phase-1 local flow is unchanged and
  keeps working when no remote device is enrolled or the console is broken.

Rejected values: nonfinite numbers cannot be encoded in JSON and fail as
`invalid_json`. Out-of-range or wrong-unit values, value/availability
mismatches, oversized strings, too many items and duplicate ids are rejected
as a whole request. The server never stores part of a rejected sample.

### Batch backfill

```
POST /v1/devices/{device_id}/samples/batch
Authorization: Bearer fdv1_...            (the same device credential)
Content-Type: application/json

{"samples": [<sample>, <sample>, ...]}     1 to 100 samples, oldest first
```

Each element is a complete schema version 1 sample, validated exactly like a
`/samples` body. The body may be up to 2 MiB. Checks run in the `/samples`
order (method, `Sec-Fetch-Site`, credential, device binding, content type, body
size, JSON, rate) and the request costs one token of the same per-device rate.
An envelope fault rejects the whole request with the usual `ApiError`: a body
that is not an object or has no `samples` array, an empty array
(`400 invalid_field`, field `samples`), or more than 100 samples
(`400 too_many_items`). One invalid sample does not reject the others.

Response, `200`, one result per sample in request order:

```json
{
  "device_id": "factory-console",
  "received_at_ms": 1792238415180,
  "results": [
    {"index": 0, "result": "stored", "session_id": "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b", "seq": 40, "observed_at_ms": 1792238385000, "history_written": true, "reason": null, "clock_skew_ms": -120, "error": null},
    {"index": 1, "result": "ignored", "session_id": "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b", "seq": 41, "observed_at_ms": 1792238400000, "history_written": false, "reason": "duplicate", "clock_skew_ms": -120, "error": null},
    {"index": 2, "result": "rejected", "session_id": null, "seq": null, "observed_at_ms": null, "history_written": false, "reason": null, "clock_skew_ms": null, "error": {"code": "invalid_metric", "message": "cpu.utilization: value 140 outside 0-100", "field": "cpu.utilization"}}
  ]
}
```

| `result` | `reason` / `error` | Meaning |
| --- | --- | --- |
| `stored` | — | A history row was written at the sample's `observed_at_ms` and that hour's rollup recomputed |
| `ignored` | `duplicate` | A row for this device at this `observed_at_ms` already exists |
| `ignored` | `expired` | `observed_at_ms` is more than 167 h (7 days minus 1 h) before `received_at_ms` |
| `ignored` | `clock_unsynchronized` | The server clock or the sample's `maintenance.clock.synchronized` is not true |
| `rejected` | `error.code`, `error.field` | The single-sample error, such as `invalid_metric` or `clock_skew` (more than 60 s in the future) |

Every result tells the agent the sample is done; none is retried.

**Live and backfilled.** A sample is live only when it arrives through
`/samples`, where the ordering, freshness and current-state rules above apply.
Every sample through `/samples/batch` is backfilled, whatever its timestamps,
even one newer than the current sample. A backfilled sample writes history only.
It never changes current state, the last accepted identity, `ingest`, health,
warnings, SSE, or alert inputs, so it cannot open, hold or clear an alert. Alerts
read the current state that only live samples set.

**Dedupe.** The persisted dedupe record is the history row itself: `device_samples`
is keyed `(device_id, ts_ms)` with `ts_ms = observed_at_ms`, and a backfilled
row whose key exists is skipped (`INSERT … ON CONFLICT DO NOTHING`). A retried
or replayed batch therefore changes nothing and survives factory-api restarts.
The sample's identity is `(device_id, session_id, seq)` with
`identity.boot_id` and the device's `observed_at_ms`; two samples of one device
cannot share a millisecond at a 15 s cadence. No schema migration is needed.

**History and rollups.** Rows may land at any earlier time, unlike live rows,
which only append. In one transaction the server inserts the new rows and
recomputes the hourly rollup of every hour that gained a row from that hour's
raw rows, so a late sample corrects the rollup exactly. The 167 h limit keeps
backfill one hour inside the 7-day raw retention, so every raw row of a
recomputed hour still exists. The request costs one statement per sample plus
one per touched hour.

## 3. Authentication and transport

Facts checked on 2026-10-17:

- [Serve, Identity headers](https://tailscale.com/kb/1312/serve#identity-headers):
  "These identity headers are not populated for traffic originating from
  tagged devices." Serve strips incoming identity headers to prevent spoofing.
  Both factory nodes are `tag:factory`, so `Tailscale-User-Login` cannot
  identify factory-console.
- [Serve, App capabilities header](https://tailscale.com/kb/1312/serve):
  Serve can forward granted app capabilities, for users or tagged nodes, in a
  `Tailscale-App-Capabilities` header when started with `--accept-app-caps`.
  It strips an incoming copy. The page says this needs Tailscale v1.92 or later.
- [Application capabilities](https://tailscale.com/kb/1537/grants-app-capabilities):
  capabilities are set in the `app` map of a grant, named `{domain}/{path}`.
- [Tags](https://tailscale.com/kb/1068/tags): "Applying a tag to a device
  removes any user-based authentication."
- Serve's documentation recommends the backend listen only on localhost,
  because a direct caller could forge headers. factory-api already listens on
  127.0.0.1:8080, but any local process on factory-gpu, including `agent`, can
  still reach it directly. A header-only identity check is not enough there.
  `docs/ups.md` solves the same problem for ups-control with a socket UID check.
- Existing policy (docs/PLAYBOOK.md): factory → factory on tcp
  22/443/3389/11434. factory-console already reaches
  `https://factory-gpu.bearded-pompano.ts.net` on 443. The Serve `/` mount
  proxies every path to 127.0.0.1:8080.

Tailnet reachability alone is not authorization. Admin devices and both
factory nodes can reach Serve today, and factory-api write endpoints have no
authentication beyond the cross-site check.

| Option | Security | Ops cost | Rotation / revocation | Network change |
| --- | --- | --- | --- | --- |
| **A. Serve + per-device bearer token** | Token is 256 random bits, sent only inside tailnet TLS. Server stores only its SHA-256 next to the one `device_id` it may write. A stolen console token can only write console telemetry. Works the same for Serve and loopback callers. | One secret per device in 1Password. One root-owned file on each side. | Add a second hash for the device, roll the console, remove the old hash. Revoke by deleting the line; factory-api rereads the file when its mtime changes. | None. Existing 443 and Serve `/` mount. |
| B. Serve + Tailscale app capability | No secret. Identity comes from the tailnet. Needs a per-device tag or host-specific grant, because a grant to `tag:factory` would also cover factory-gpu. A local process on factory-gpu can forge the header on 127.0.0.1:8080, so it also needs the ups-control UID check. | Policy grant, Serve restart with `--accept-app-caps`, Tailscale ≥ 1.92 on factory-gpu (not verified), header parsing incl. RFC 2047 encoding. | Edit the grant. Immediate, but every change is a tailnet policy change. | Policy change. Possibly a new tag on factory-console, which touches every existing `tag:factory` rule. |
| C. mTLS | Strong device keys. | Serve terminates TLS, and its documentation describes no client-certificate passthrough (not verified beyond the page). Needs a second TLS listener and a private CA. | Reissue certs, CRL or short lifetimes. | New port on factory-gpu, policy and ufw change. |
| D. factory-gpu pulls over SSH as `factory-backup` | No write endpoint. The server chooses the host, so identity is bound by Tailscale SSH. | Couples telemetry to the backup principal. SSH every 15 s or a long-lived stream. Console must publish a file readable by `factory-backup`. Adds a second transport beside the API the ticket asks for. | Stop the timer or edit the SSH rule. | None for SSH, but widens how the backup principal is used. |
| E. Tailscale user identity headers | Not available for tagged nodes (see above). | — | — | Rejected. |

**Recommendation: A.** It needs no new port, no second API on the console, no
tailnet policy change, no Serve change and no Tailscale version dependency.
The credential is bound to exactly one `device_id` on the server, so the
console cannot write as factory-gpu or as another device. The plaintext token
exists only on the console and in 1Password; factory-gpu holds only the hash.
It also covers the loopback bypass that header-based options must handle
separately. Option B is the upgrade path if Devon prefers no shared secret and
accepts a policy change.

Design of A:

- Token format `fdv1_` plus 43 base64url characters (32 random bytes). The
  prefix makes leaks greppable.
- factory-gpu: `/etc/factory-api/device-tokens`, `root:factory-api` mode 0640.
  One line per credential: `<device_id> <sha256 hex> <label>`. At most two
  lines per device. factory-api compares hashes in constant time. A missing
  file means no remote devices and the endpoint returns 401.
- factory-console: the agent runs as a dedicated unprivileged user and gets
  the token through systemd `LoadCredential=` from
  `/etc/factory-devices-agent/token`, `root:root` mode 0600. The token is
  never in the unit file, environment, arguments or logs.
- Enrollment: Devon generates the token on the Mac, stores it in 1Password,
  and pipes it to the installers with `op read … | ssh … sudo …`, as
  `docs/alerts.md` does for the Slack token. The gpu installer writes only
  the hash.
- Agents never put the token in a URL. Failed authentication is logged on the
  server with the claimed device and remote address, never the token.

## 4. factory-console agent

`factory-devices-agent` (crate `devices-agent/`) runs as the system user
`factory-devices` on factory-console. It calls the phase-1 collector
(`factory_api::devices::sample_timeout`) against its own `/proc` and `/sys`, so
collection is not forked. It then:

- sets the contract identity: `device_id` `factory-console`, a random v4
  `session_id` per start, and `seq` from 1;
- reports backup and reboot status as `unsupported` when no published file
  exists (`/var/lib/factory-backup-status/status.json`,
  `/var/lib/factory-reboot-status/status.json`), and `permission_denied` when
  one exists but is unreadable;
- reads clock sync from a read-only `adjtimex` (what `timedatectl` reports
  as NTPSynchronized); a failed call is `error`, not unsynchronized;
- drops filesystems it cannot see truthfully: its own PrivateTmp binds and
  mountpoints covered by a later mount;
- keeps every value inside this contract: an out-of-range, non-integer or
  non-finite reading becomes `error` on that metric only, repeated sensor names
  get ` #2`, and strings and lists are cut to the limits;
- checks each sample with the server's own `devices_ingest::parse` before
  queueing it; a sample that still fails is logged and dropped, never sent.

The upload rules are section 1's. Three choices are not spelled out there:
404 is treated like 401/403 (a rolled-back factory-api returns 404), every 5xx
is retried (Serve answers 502 while factory-api is down), and `Retry-After` is a
floor capped at 60 s. Logs never contain the token, the `Authorization`
header, a URL with credentials, or a body. Request errors are logged only by
kind (timeout, connect failed).

### Agent queue

Every sample is written to a local SQLite file before it is sent:
`/var/lib/factory-devices-agent/queue.db`, the unit's `StateDirectory=`
(mode 0700, owned by `factory-devices`), the only writable path under
`ProtectSystem=strict`. Table `samples` holds the request body as JSON text with
its `session_id`, `seq`, `observed_at_ms`, `boot_id` and `synced_at_ms` (null
until factory-api answers for it), so the data stays readable with `sqlite3`
while factory-api is down.

| Setting | Default | Change with |
| --- | --- | --- |
| Queue file | `$STATE_DIRECTORY/queue.db` | `--queue PATH` or `FACTORY_DEVICES_QUEUE` |
| Size cap | 384 MiB (402653184 bytes) | `--queue-max-bytes N` or `FACTORY_DEVICES_QUEUE_MAX_BYTES` |
| Synced samples kept | 24 h | fixed |
| Unsynced samples kept | 7 days | fixed |
| Retention timer | every 5 min and at start | fixed |

Retention deletes synced samples older than 24 h, so local checks keep a day of
readings, and unsynced samples older than 7 days. While rows and indexes
exceed the cap it then deletes the oldest unsynced samples, 64 at a time, and
only when none is left the oldest synced ones. The file uses 16 KiB pages,
`auto_vacuum=INCREMENTAL` and WAL with the shared settings
(`synchronous=NORMAL`, `journal_size_limit` 64 MiB). Each pass ends with
`PRAGMA incremental_vacuum` and `PRAGMA wal_checkpoint(TRUNCATE)`, so freed
pages leave the file. A console sample is about 7 KiB with its
[platform block](#platform-block) (about 2 KiB of that), so 7 days unsent plus
24 h synced is about 330 MiB, inside the cap.

An agent restart keeps the queue: the new process sends its own first sample
live, then the previous run's unsent samples as backlog with their original
`session_id` and `seq`.

Each live upload reports the queue as it stands at that moment
([Queue report](#queue-report)). Because the next live sample goes out every
15 s while the backlog drains between them, the dashboard's backlog falls as
batches land and reads zero on the first live upload after the last batch.

### Local self-checks

While no upload has been answered for 45 s (the device is stale on the server),
each retention tick also runs the agent's local self-checks. A check sees the
clock, the last answered upload and the queue, may act only on this host, and
reports what it did to the journal. It has no network access through the agent
and notifies nobody. The one check today, `backlog`, logs the unsent count and
the oldest unsent age. There is no destructive cleanup on Linux; the macOS
agent adds a cache cleanup ([section 5](#offline-cache-cleanup)).

### T2 fan discovery (MET-312)

On factory-console the `applesmc` driver binds the `APP0001:00` ACPI device and
exposes fan inputs there, not on its platform `physical_node`.

Discovery accepts a hwmon named `applesmc` anywhere in the hwmon class, or
one beneath `APP0001:00` or its physical node even without a name. It also
reads fan attributes directly from both nodes. Duplicate Apple fan indices
are reported once, with hwmon-class readings preferred. Readable labels add
` (label)` to `applesmc fanN`; the index keeps repeated labels distinct.

When an Apple source exists, unrelated fans do not make `fans_availability`
available. At least one Apple fan must have a valid RPM reading. If no inputs
are readable, an `applesmc fans` entry has a null value and a diagnostic in
the existing metric `detail`. Availability is `unsupported` without a driver
binding and `error` with a binding but no readable inputs. Malformed or
out-of-range Apple readings remain individual errors. Non-Apple readings
are retained.

## 5. macOS agent (factory-mac)

The same `factory-devices-agent` crate builds for macOS. On factory-mac (Mac
mini M4, a satellite) it runs as the root launchd daemon
`com.metacomet.factory-devices-agent`, with `device_id` `factory-mac`, the
section 1 upload rules and the section 4 queue. It runs as root because
`powermetrics` needs root; there is no helper and no stored password.

- Fast readings come from the kernel, not from commands: CPU ticks and
  memory (`host_statistics64`, swap from `vm.swapusage`), load averages,
  mounted filesystems (`getmntinfo`), interface byte counters (`sysctl`
  `NET_RT_IFLIST2`), uptime (`kern.boottime`), the boot id
  (`kern.bootsessionuuid`) and clock sync (`ntp_adjtime`, what `timed`
  maintains). The v1 filesystem list is the data volume
  `/System/Volumes/Data`, the one APFS volume that holds user data and caches.
- CPU temperature, iowait and disk I/O counters are `unsupported`: macOS has no
  reader for them without IOKit or a new tool. Fans are `unsupported` for the
  same reason ([macOS block](#macos-block)).
- The slow readers run commands with timeouts: `powermetrics -n 1 -i 100
  --samplers thermal`, `launchctl list` (system, and the CI user's GUI domain
  through `launchctl asuser`), `diskutil info -plist` per internal disk,
  `softwareupdate -l --no-scan`, `tmutil destinationinfo` and
  `tmutil status`, and `ps` for the runner. None of them changes anything.
  `--ci-user agent` names the user whose DerivedData, simulators, crash
  reports and GUI launchd domain are read. Runner jobs are found from their
  plists: factory-mac's supervisor daemon
  `/Library/LaunchDaemons/tech.metacomet.factory-mac-runner.plist`
  (`/usr/bin/python3 /usr/local/lib/factory-mac-runner/factory-mac-runner-supervisor`,
  which runs `/Users/agent/factory-mac-runner/bin/Runner.Listener` as `agent`), GitHub's
  `actions.runner.*` daemons, and the CI user's older `actions.runner.*`
  LaunchAgent. `launchctl print` (read only) tells which one launchd runs. No
  runner is ever loaded, unloaded, restarted or signalled. FileVault is not
  read.
- The token is read once from `--token-file`, which must be owned by the
  daemon's user and mode 0600; it is never in the plist, the environment,
  argv or the log.

| Path | Purpose |
| --- | --- |
| `/usr/local/bin/factory-devices-agent` | Binary, root:wheel 0755 |
| `/Library/LaunchDaemons/com.metacomet.factory-devices-agent.plist` | Daemon: `RunAtLoad`, `KeepAlive`, `Nice 5`, `LowPriorityIO` |
| `/usr/local/etc/factory-devices-agent/token` | Token, root:wheel 0600, directory 0700 |
| `/usr/local/var/factory-devices-agent/queue.db` | Sample queue, directory root:wheel 0700 |
| `/Library/Logs/factory-devices-agent.log` | Log; `/etc/newsyslog.d/factory-devices-agent.conf` rotates it at 1 MiB, 7 compressed kept |

### Offline cache cleanup

The macOS agent adds one local self-check, `macos-cache-cleanup`, under the
section 4 rules: it runs only while no upload has been answered for 45 s,
acts only on this host and notifies nobody. When the data volume is under 10 %
free (the alert's threshold), it removes only regenerable caches:

- every entry in the CI user's `~/Library/Developer/Xcode/DerivedData`, which
  must be a real directory (a symlinked entry is removed as a link, never
  followed);
- the simulators Xcode marks unavailable, with `xcrun simctl delete
  unavailable` run as the CI user in that user's session.

It skips the run while `xcodebuild`, `Runner.Worker` or another build is
running, and checks again before each DerivedData entry and before `simctl`:
when a runner job or build starts (or `ps` fails), it stops at once. It runs at
most once an hour on its own thread, so the queue is never held. It never
deletes anything else: no archives, no device support files, no available
simulators, no user files. It never loads, unloads or signals the GitHub
runner's LaunchDaemon. The log gets one line with what it freed.
