# Factory engineering

- Commit and push directly to `main`; rebase, never merge. If a ruleset blocks a push, stop and report its exact message. No PR workaround or ruleset changes.
- Run `scripts/check-all.sh` before pushing. It checks Rust, shell, installers, systemd units and compatibility. `scripts/check-all.sh --all` includes kiosk/browser groups; pass group names to shard the same checks as CI. Fix red main first; watch Linux `ci-ok` after pushing. The macOS `client` job is advisory.
- Enable the static pre-push hook once: `git config core.hooksPath .githooks`.
- Test with `scripts/sandbox` ([guide](docs/sandbox.md)), never production. Never print or commit secrets or production data. Auth works: do not set token environment variables or run `gh auth` commands.
- GPU deploy inventory and host boundaries live in `deploy/components.conf`. Green main updates bootstrapped GPU components automatically. `sudo factory-deploy --now COMPONENT...` preserves builds, probes and rollback. Do not deploy manually unless requested or recovering an outage.
- After Devon installs `deploy/install-agent-sudo.sh`, `agent` has full passwordless sudo on **factory-gpu only**. Capability is not authorization: DB migrations, credential/bootstrap changes, reboots and destructive operations need Devon's approval. Factory-console remains human-gated with no passwordless agent root. Write its commands for Devon; do not run them.
- Use `scripts/factory-ctl` for status, logs, deploy and SSH. Read [docs/PLAYBOOK.md](docs/PLAYBOOK.md) for bootstrap, rollback and non-blocking reboot commands.
- Read area guidance before changing it: [DB/API/meter/pricing](docs/agents/db.md), [kiosk](docs/agents/kiosk.md), [cloud/sandbox](docs/agents/cloud.md). Keep v1 API and migrations additive/backwards-compatible.
- Linear is an issue tracker. Comment on issues you work on with commit SHAs; create follow-ups in Backlog. Never change other issues' status, labels, assignee or priority.
