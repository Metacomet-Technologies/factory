# CI fallback

When factory-gpu's `factory-linux` runners are all offline for about 10 minutes,
the `factory-ci-fallback` Cloudflare Worker sets `LINUX_RUNNER=ubuntu-latest` on
the managed repositories, so their `runs-on: ${{ vars.LINUX_RUNNER || 'ubuntu-latest' }}`
jobs run on GitHub-hosted runners instead of queueing. When the runners are back
for about 10 minutes, it sets them back to `factory-linux`. It runs on Cloudflare,
outside the house, so it works when factory-gpu or the home network is down.

It ships in **dry-run**: it checks and logs what it would do, and changes nothing
until Devon completes [Going live](#going-live).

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
  "dry_run": true,
  "mode": "self-hosted",
  "fallback_active": false,
  "last_check_at": "2027-01-01T22:20:00.000Z",
  "last_check": { "online": 4, "total": 4, "error": null },
  "online_streak": 12, "offline_streak": 0,
  "last_flip_at": null, "last_flip_to": null,
  "repos": { "managed": 9, "pending": 0, "switched_to_hosted": 0, "left_alone": 0 },
  "app_permissions": null
}
```

`fallback_active` is true only when live and hosted: the flag for the factory
dashboard's "CI fallback active". In dry-run, `mode` shows the simulated mode,
kept in its own KV key (`state:dry-run`) so going live starts clean
(`state:live`). `app_permissions` is what the App's installation token was
granted, null until the Worker has the App key. Per-repository detail is in the Worker's logs
(Cloudflare dashboard → Workers → factory-ci-fallback → Logs, or `wrangler tail`).

## Deploy

No CI deploy exists for this repository's Workers. Deploy from
`workers/ci-fallback/` with a Cloudflare token for the Metacomet account that has
Workers Scripts and Workers KV write access:

```sh
npx --yes wrangler@4.177.0 deploy
```

Tests: `scripts/check-all.sh workers` (Node runs the TypeScript directly; nothing to install).

## Going live

1. **Permission.** GitHub → Metacomet-Technologies → Settings → Developer
   settings → GitHub Apps → factory-runners → Permissions & events: set
   **Repository permissions → Variables** to **Read and write** and save. Then
   accept the request under Settings → GitHub Apps → Installed GitHub Apps →
   factory-runners. Check the installation covers all nine managed repositories.
2. **Secret.** Give the Worker the App's private key. Either reuse the key in
   `/etc/factory-linux-runner/github-app.pem` on factory-gpu, or generate a second
   key on the App's settings page so each can be revoked alone. From
   `workers/ci-fallback/`:
   `npx --yes wrangler@4.177.0 secret put GITHUB_APP_PRIVATE_KEY < factory-runners.pem`.
   Both PKCS#1 (`BEGIN RSA PRIVATE KEY`, as GitHub issues it) and PKCS#8 work.
3. **Check dry-run.** After the next tick, `/status` should show
   `last_check.error: null`, four online runners and
   `app_permissions.actions_variables: "write"`.
4. **Go live.** Set `"DRY_RUN": "false"` in `wrangler.jsonc`, commit, and deploy.

To stop it, set `DRY_RUN` back to `"true"` and deploy, or delete the cron
trigger. If it is stopped while hosted, set the repositories back by hand:
`gh variable set LINUX_RUNNER --body factory-linux --repo Metacomet-Technologies/<repo>`.
