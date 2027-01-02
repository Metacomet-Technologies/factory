# CI

The kiosk's `/ci` page puts GitHub Actions state for the
`Metacomet-Technologies` org in one place. It leads with where CI runs: a
sentence ("CI runs on your machines: 4 of 4 Linux slots ready, 2 of 2 Mac minis
ready, black Mac on standby."), the fallback's state, one tile per machine with
each slot idle, busy or offline, where each repository's jobs run, and history
(busy slots, queue wait, jobs on our machines against GitHub-hosted). Runners
and groups, the queue, routing, usage and runner-host load wait in drill-downs.
The overview has a CI card with the same slot dots that links to it. The Slack
alerts are `ci:stuck_queue`, `ci:linux_slots`, `ci:mac_offline`,
`ci:fallback_active` and `ci:fallback_check` ([alerts](alerts.md#alerts));
everything else is display only. When factory-linux is offline, the
[CI fallback](ci-fallback.md) Worker moves the managed repositories' Linux jobs
to GitHub-hosted runners.

## Machines and slots

- **factory-gpu**: one slot per `factory-linux-runner@N` unit (the collector
  lists them with `systemctl list-units`, and reads each one's `RUNNER_CPUS` and
  `RUNNER_MEMORY`). Each job registers a new runner named
  `factory-linux-s<N>-<timestamp>-<hex>`; factory-api folds GitHub's list by
  slot number, so a slot is busy or idle through its online registration and
  offline without one. Offline registrations of old ephemeral names stay in
  GitHub's list until GitHub prunes them: they are counted once ("not counted")
  and never as offline runners, on the page, the overview card and the alerts.
  The slot supervisor, its units and its loop guard are in
  [Linux runner](linux-runner.md).
- **Mac mini**: `mac-mini` and `mac-mini-2`, one row each.
- **black Mac**: `black-mac`, Devon's laptop, registers only while every Mac
  mini is busy or offline and the laptop is awake. Not registered is its normal
  state, shown as "Standby (overflow)", never an alert.

Fewer Linux slots online than units, or no Mac mini online, starts a timer in
factory-api (memory only, so a restart restarts it); after 15 min the alert
opens and `/ci` turns Degraded.

## Where each repository runs

For each repository, the targets of the jobs in the latest run of each of its
workflows (skipped jobs left out): Our Linux (factory-gpu), Our Mac, GitHub, or
Mixed with which jobs go where (neon's `ci` on our Linux, its `deploy` on
GitHub; ranger-stations' iPhone job on a Mac mini, the rest on GitHub). Older
runs from before a repository moved do not count. While the fallback is active,
a repository whose `LINUX_RUNNER` is `ubuntu-latest` shows "moved by the
fallback". `LINUX_RUNNER` is read with the other repository variables every
10 min.

## Data flow

1. `factory-ci.timer` (root, every 60 s) on factory-gpu runs
   `deploy/devices/ci-snapshot.py`. It mints an RS256 JWT for the
   `factory-runners` GitHub App with `openssl` from the root-only files in
   `/etc/factory-linux-runner` (`github-app.pem`, `github-app-id`,
   `github-app-installation-id`), exchanges it for an installation token each
   run, and makes GET requests only. It never uses gh CLI credentials or PATs
   and never writes the token. Its podman calls run as gha-runner, and the
   unit keeps the host `/tmp` (`PrivateTmp=no`): a private `/tmp` broke every
   job container on Jan 2, 2027 ([Linux runner](linux-runner.md#jan-2-2027-re-registration-loop)).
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
   job (`history_since_ms`) are absent. Each day also names its 3 busiest
   repositories (`top_repos`, by runs started) and where its runs' jobs ran
   (`jobs_self_hosted`, `jobs_github_hosted`, `jobs_other`), for the tooltip
   each bar of /ci's Runs per day opens on hover, tap or focus.

The collector also reads the fallback Worker's public `/status`
(`https://factory-ci-fallback.metacomet.workers.dev/status`, no credentials,
5 s timeout) every poll, including during a GitHub backoff; it costs no GitHub
requests. factory-api judges it: standing by, active (with since when), or
failing when the Worker's last check errored or is over 15 min old.

`GET /v1/ci/capacity?range=24h|7d|30d&utc_offset_minutes=N` computes, from
`ci.db`'s jobs: average busy Linux slots, Mac minis and black-mac per bucket (at
most 360), and per hour (24h) or local day (7d, 30d) the jobs on self-hosted
and GitHub-hosted runners and the wait from job created to started (self-hosted
median and p95, GitHub-hosted median). Jobs are kept 400 days, so the history
survives restarts without a new table. Deploys and the CI alerts (fallback flips
among them) mark the charts.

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

The queue holds only jobs GitHub still has. A run whose job list answers 404 is
deleted: its cached jobs are dropped rather than reused, and it is skipped for
7 days even while a status list still names it. Jobs of completed runs are
never queued or running, whatever an older cached list says, and a runner
GitHub calls idle runs nothing. GitHub fails a job that waits 24 h for a runner,
so a job queued longer is a leftover (xgenesports job 95948968714 showed as
queued for 136 days): it is checked once with an unconditional
`GET actions/jobs/{id}`, evicted when that is 404 or completed, and never listed,
timed or alerted on.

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
