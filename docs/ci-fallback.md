# CI fallback

When factory-gpu's `factory-linux` runners are all offline for about 10 minutes,
the `factory-ci-fallback` Cloudflare Worker sets `LINUX_RUNNER=ubuntu-latest` on
the managed repositories, so their `runs-on: ${{ vars.LINUX_RUNNER || 'ubuntu-latest' }}`
jobs run on GitHub-hosted runners instead of queueing. When the runners are back
for about 10 minutes, it sets them back to `factory-linux`. It runs on Cloudflare,
outside the house, so it works when factory-gpu or the home network is down.

It is **live** (`DRY_RUN` is `"false"` in `workers/ci-fallback/wrangler.jsonc`).
With `"true"` it only checks and logs what it would do.

- Worker: `factory-ci-fallback`, source in `workers/ci-fallback/`
- Status: <https://factory-ci-fallback.metacomet.workers.dev/status>
- Schedule: every 5 minutes (`*/5 * * * *`)
- State: KV namespace `factory-ci-fallback-state`

## How it decides

Every 5 minutes it lists the org's self-hosted runners as the `factory-runners`
GitHub App and counts those labelled `factory-linux` that are online. Any one
online slot counts as online: the four ephemeral slots go offline between jobs.

- Two offline checks in a row switch the mode to hosted; two online checks in a
  row switch it back. A single check either way changes nothing.
- A failed runner read counts neither way.
- Going hosted, it changes a managed repository only when its value is exactly
  `factory-linux`, and remembers the previous value. Coming back, it restores only
  the repositories it changed, and only while they still say `ubuntu-latest`.
- A repository whose value is anything else, or unset, is left alone and logged.
  So is a value a person changes while hosted: the Worker never restores over it.
- A failed read or write leaves that repository pending, and the next tick retries
  it. Ticks with nothing pending write nothing.

Only the repositories in `MANAGED_REPOS` in `workers/ci-fallback/wrangler.jsonc`
are ever touched: ad-engine, bid-alerts, conneCT, metacomet-newsletter, neon,
pd-press, sub-compliance, trendwear and website.

It does not cancel or rerun jobs that queued before a flip. Those wait for their
runner or a manual rerun. Rerunning is unsafe here: neon's `deploy` job runs in
the same `tests` workflow as its `ci` job, so rerunning a queued run would
redeploy, and jobs waiting on `needs` are not visible while a run is queued.

## Status

`GET /status` returns the mode and the last check, without credentials or
repository names:

```json
{
  "worker": "factory-ci-fallback",
  "dry_run": false,
  "mode": "self-hosted",
  "fallback_active": false,
  "last_check_at": "2027-01-01T22:20:00.000Z",
  "last_check": { "online": 4, "total": 4, "error": null },
  "online_streak": 12, "offline_streak": 0,
  "last_flip_at": null, "last_flip_to": null,
  "repos": { "managed": 9, "pending": 0, "switched_to_hosted": 0, "left_alone": 0 },
  "app_permissions": { "actions_variables": "write", "organization_self_hosted_runners": "write", "...": "read" }
}
```

`fallback_active` is true only when live and hosted: the flag for the factory
dashboard's "CI fallback active". In dry-run, `mode` shows the simulated mode,
kept in its own KV key (`state:dry-run`) so going live starts clean
(`state:live`). `app_permissions` is what the App's installation token was
granted on the last tick, null while the Worker has no App key. Per-repository detail is in the Worker's logs
(Cloudflare dashboard → Workers → factory-ci-fallback → Logs, or `wrangler tail`).

## Deploy

No CI deploy exists for this repository's Workers. Deploy from
`workers/ci-fallback/` with a Cloudflare token for the Metacomet account that has
Workers Scripts and Workers KV write access:

```sh
npx --yes wrangler@4.177.0 deploy
```

Tests: `scripts/check-all.sh workers` (Node runs the TypeScript directly; nothing to install).

## Credentials

- The factory-runners App (ID 6461194, installation 199288036) needs
  **Organization → Self-hosted runners: Read** to list runners and
  **Repository → Variables: Read and write** on the nine managed repositories.
- The Worker secret `GITHUB_APP_PRIVATE_KEY` holds the App's private key, the same
  key as `/etc/factory-linux-runner/github-app.pem` on factory-gpu. After rotating
  that key, load it again from `workers/ci-fallback/` without writing it anywhere:
  `sudo cat /etc/factory-linux-runner/github-app.pem | npx --yes wrangler@4.177.0 secret put GITHUB_APP_PRIVATE_KEY`.
  Both PKCS#1 (`BEGIN RSA PRIVATE KEY`, as GitHub issues it) and PKCS#8 work.
- If the key or permission goes missing, checks fail, count neither way and
  `/status` shows the error in `last_check.error`.

## Stopping it

Set `DRY_RUN` to `"true"` and deploy, or delete the cron trigger. If it is stopped
while hosted, set the repositories back by hand:
`gh variable set LINUX_RUNNER --body factory-linux --repo Metacomet-Technologies/<repo>`.
