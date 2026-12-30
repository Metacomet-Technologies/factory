# Agent administration

Under Devon's permissions standard (approved 2026-12-29), `agent` has
`agent ALL=(ALL) NOPASSWD: ALL` in `/etc/sudoers.d/factory-agent-admin` on
**factory-gpu, factory-console and factory-mac**. On factory-kvm (PiKVM),
agents work as `root` over Tailscale SSH, the documented exception. Its root
filesystem is read-only: run `rw` before an edit and `ro` after. Devon
(`dgarbs51`) remains the personal admin.

On factory-gpu, `deploy/install-agent-sudo.sh` installs the rule. It snapshots
the previous rule and groups, validates the candidate and global sudo
configuration with `visudo -c`, grants `adm` and `systemd-journal`, and checks
sudo as agent. Its printed `rollback-agent-sudo.sh SNAPSHOT` command restores
the prior state. Reconnect agent sessions to pick up group membership. The
installer and rollback scripts refuse any other host, so the same rule was
installed by hand on factory-console and factory-mac.

The legacy `/etc/sudoers.d/factory-agent-deploy` rule has been removed on
factory-gpu and factory-console; the admin rule covers `sudo factory-deploy`.
[`factory-agent-deploy`](factory-agent-deploy) in this directory is kept only
as a record of that old rule.

Full sudo is an explicit trust decision, not permission for an agent to run
arbitrary production operations without the task's authorization.
Credential/bootstrap changes, DB migrations, tailnet ACL changes, reboots and
destructive operations still need Devon's approval on every host. Tailnet
policy changes go only through a Devon-approved pull request in
`Metacomet-Technologies/factory-access`.

David (`david`) is dashboard-only. His host account is locked and his sudo rule
removed on factory-gpu and factory-console. His tailnet access is limited to the
factory dashboard over HTTPS on factory-gpu: no SSH, RDP, VNC or PiKVM.

## factory-mac and factory-kvm

OpenSSH password and keyboard-interactive authentication are disabled on both;
Tailscale SSH is the way in. factory-mac limits SSH (22) and Screen Sharing
(5900) to the tailnet with the macOS application firewall and a pf anchor
loaded by `/Library/LaunchDaemons/tech.metacomet.factory-pf.plist`.

FileVault is intentionally off on factory-mac. It is a CI runner, so it must
auto-log in and come back unattended after a power loss. This is a deliberate
decision, not a gap.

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
