# GPU agent administration

Devon grants `agent ALL=(ALL) NOPASSWD: ALL` on **factory-gpu only** with
`deploy/install-agent-sudo.sh`. It snapshots the previous rule and groups,
validates the candidate and global sudo configuration with `visudo -c`, grants
`adm` and `systemd-journal`, and checks sudo as agent. Its printed
`rollback-agent-sudo.sh SNAPSHOT` command restores the prior state. Reconnect
agent sessions to pick up group membership. Nothing grants root on factory-console.

The legacy `factory-agent-deploy` rule may remain; the new admin rule supersedes
it on the GPU. Full sudo is an explicit trust decision, not permission for an
agent to run arbitrary production operations without the task's authorization.

## One-time bootstrap

Run this single line **on factory-gpu as Devon**, including from Blink after
`ssh gpu`. It refuses a dirty checkout, fast-forwards main, installs the admin
rule and self-updating deploy launcher, and restarts the 30-second timer. It
does not bootstrap relay credentials or other components. Existing systemd
drop-ins must be reviewed first if the timer installer refuses them.

```sh copy Copy GPU Bootstrap
sudo -u agent bash -lc 'set -e; cd /home/agent/work/factory; test "$(git branch --show-current)" = main; test -z "$(git status --porcelain)"; git fetch origin main; git merge --ff-only origin/main' && sudo bash /home/agent/work/factory/deploy/install-agent-sudo.sh && sudo install -o root -g root -m 0755 /home/agent/work/factory/deploy/deploy.sh /usr/local/sbin/factory-deploy && sudo bash /home/agent/work/factory/deploy/install-autodeploy.sh
```

The launcher now refreshes itself atomically from the selected main commit on
every deployment. Its worker also updates the autodeploy units when changed;
future launcher/timer edits need no repeated bootstrap. It builds as `agent`,
installs as root, probes three times, and restores the installer's snapshot on
failure. `--now` reduces probe spacing from 20 seconds to 1 second; no checks
are skipped. The kiosk must still render every page in headless Chromium.
Meter's `--no-db-change` remains mandatory for automatic deployments.

See [the playbook](../../docs/PLAYBOOK.md#6-deploy-flow) for the inventory,
console boundary and config-only deployment behavior. The timer reads green
`ci-ok` from GitHub; it never deploys an untested tip.
