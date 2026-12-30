# Factory engineering

- Commit and push directly to `main`; rebase, never merge. If a ruleset blocks a push, stop and report its exact message. No PR workaround or ruleset changes.
- Run `scripts/check-all.sh` before pushing. It checks Rust, shell, installers, systemd units and compatibility. `scripts/check-all.sh --all` includes kiosk/browser groups; pass group names to shard the same checks as CI. Fix red main first; watch Linux `ci-ok` after pushing. The macOS `client` job is advisory.
- Enable the static pre-push hook once: `git config core.hooksPath .githooks`.
- Test with `scripts/sandbox` ([guide](docs/sandbox.md)), never production. Never print or commit secrets or production data. Auth works: do not set token environment variables or run `gh auth` commands.
- GPU deploy inventory and host boundaries live in `deploy/components.conf`. Green main updates bootstrapped GPU components automatically. `sudo factory-deploy --now COMPONENT...` preserves builds, probes and rollback. Do not deploy manually unless requested or recovering an outage.
- `agent` has full passwordless sudo (`agent ALL=(ALL) NOPASSWD: ALL` in `/etc/sudoers.d/factory-agent-admin`) on factory-gpu, factory-console and factory-mac, and root over Tailscale SSH on factory-kvm (PiKVM: read-only root, so `rw` before edits and `ro` after). Capability is not authorization: DB migrations, credential/bootstrap changes, tailnet ACL changes, reboots and destructive operations need Devon's approval. Tailnet policy changes go only through a Devon-approved PR in `Metacomet-Technologies/factory-access`. Details: [deploy/sudoers/README.md](deploy/sudoers/README.md).
- Use `scripts/factory-ctl` for status, logs, deploy and SSH. Read [docs/PLAYBOOK.md](docs/PLAYBOOK.md) for bootstrap, rollback and non-blocking reboot commands.
- Read area guidance before changing it: [DB/API/meter/pricing](docs/agents/db.md), [kiosk](docs/agents/kiosk.md), [cloud/sandbox](docs/agents/cloud.md). Keep v1 API and migrations additive/backwards-compatible.
- Linear is an issue tracker. Comment on issues you work on with commit SHAs; create follow-ups in Backlog. Never change other issues' status, labels, assignee or priority.
