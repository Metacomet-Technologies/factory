# CI

The kiosk's `/ci` page puts GitHub Actions state for the
`Metacomet-Technologies` org in one place: runners and runner groups, the job
queue, recent runs, routing, usage and runner-host load during jobs. The
overview has a CI card that links to it. Everything is display only except one
Slack alert, `ci:stuck_queue` ([alerts](alerts.md#alerts)). When factory-linux
is offline, the [CI fallback](ci-fallback.md) Worker moves the managed
repositories' Linux jobs to GitHub-hosted runners.

## Data flow

1. `factory-ci.timer` (root, every 60 s) on factory-gpu runs
   `deploy/devices/ci-snapshot.py`. It mints an RS256 JWT for the
   `factory-runners` GitHub App with `openssl` from the root-only files in
   `/etc/factory-linux-runner` (`github-app.pem`, `github-app-id`,
   `github-app-installation-id`), exchanges it for an installation token each
   run, and makes GET requests only. It never uses gh CLI credentials or PATs
   and never writes the token.
2. It writes `/var/lib/factory-devices/ci.json` (`root:factory-api 0640`,
   atomic rename) and keeps ETags, cached bodies and its request log in
   `ci-cache.json` (`root 0600`, no credentials).
3. factory-api reads `ci.json` every 15 s, merges runner unit health from host
   monitoring and the factory-mac agent, and records jobs and queue samples in
   `ci.db` next to `requests.db`. `GET /v1/ci` serves the current view and
   `GET /v1/ci/history?range=1h|24h|7d|30d` the queue and busy-runner series
   (queue samples are kept 30 days; `oldest_sample_ms` is the first one).
   `GET /v1/ci/daily?range=24h|7d|30d&utc_offset_minutes=N` counts runs per
   local day from `ci.db` jobs: runs, success, failure, cancelled, skipped and
   unfinished, with the pass rate success ÷ (success + failure). A run counts on
   the day it started, and its result is the latest attempt of each job, so a
   re-run that passed replaces the failed attempt. Days before the oldest stored
   job (`history_since_ms`) are absent.

factory-api never reads the GitHub App key.

## Run duration

A completed run's `duration_ms` runs from its `run_started_at` (which a re-run
resets) to the latest `completed_at` among the latest attempt's jobs. Without
`run_started_at`, the earliest job start is used. Skipped jobs and jobs never
given a runner don't count. GitHub moves a run's `updated_at` long after the run
ends (env-sync run 32183762801 started 2026-08-18 and was updated on
2026-12-14), so `updated_at` never ends a run. A run that is unfinished, has no
known or only a partial job list (over 100 jobs), or has no usable job
completion gets `null`, shown as "—". Such runs stay out of `avg_duration_ms`.

Durations are not stored anywhere: the collector recomputes them every poll
from the job lists in `ci-cache.json`, and `ci.db` holds jobs and queue
samples, never run durations. A reading republished during a rate-limit backoff
is recomputed from its own jobs. A cached job list that may be partial
(exactly 100 jobs, saved before totals were kept) is fetched again once.

## Request budget

Run lists use `If-None-Match`, so unchanged lists cost no rate limit. Jobs are
refetched only for runs whose `updated_at`, attempt or status changed. The collector stops at
2400 counted requests in a rolling hour and, below 300 remaining, refreshes
only runners and groups. A primary or secondary rate limit backs off until the
reset or `Retry-After`, and the snapshot republishes the last reading with
`github_observed_at_ms` showing its age. Endpoints that GitHub refuses are
retried every 10 min, so a newly granted permission shows within one poll
after that.

## Availability

Each section carries `availability` (`available`, `partial`, `blocked`,
`rate_limited`, `deferred`, `error`, `not_configured`, `not_published`,
`stale`) and, when GitHub refuses a read, `missing_permission` in the words of
the GitHub App settings page. The GitHub access panel lists everything still
missing. A failure of any kind is recorded in the snapshot and the unit exits
0, so it never fails the devices deploy.

## Install

The already bootstrapped `devices` component installs and updates the collector
(`install-devices.sh`, `rollback-devices.sh`, `update-config.py`); there is no
separate component. Check it on factory-gpu:

```sh
systemctl status factory-ci.timer --no-pager
sudo python3 -m json.tool /var/lib/factory-devices/ci.json | head -40
curl -fsS http://127.0.0.1:8080/v1/ci | python3 -m json.tool | head -40
```

Rollback with the devices snapshot removes the CI files and disables the timer;
`ci.json`, `ci-cache.json` and `ci.db` can remain as data.

## Backup

The nightly [SQLite backup](backups.md) on factory-gpu includes `ci.db` as
`ci`, like `requests.db`: a verified local snapshot in
`/var/backups/factory-db/factory-gpu/ci/`, the age-encrypted R2 copy at
`v1/daily/factory-gpu/ci/`, the optional factory-console replica, and
restore checks. Until factory-api has created `ci.db`, the backup logs
`Skipping ci` and backs up everything else; the next run after it exists
includes it. `ci.json` and `ci-cache.json` are not backed up: the collector
rebuilds them from GitHub within a few polls.
