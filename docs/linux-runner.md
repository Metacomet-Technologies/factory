# Linux runner

factory-gpu runs the org's `factory-linux` GitHub Actions jobs. Each
`factory-linux-runner@N` unit is one slot: its supervisor registers one
ephemeral JIT runner in the `linux-private` group, runs it in a fresh rootless
podman container as `gha-runner`, removes the container and registers the
next. The [CI page](ci.md) shows the slots. The files live in
`deploy/linux-runner/`:

| File | Installed as |
|---|---|
| `factory-linux-runner-supervisor` | `/usr/local/lib/factory-linux-runner/factory-linux-runner-supervisor` |
| `README` | `/usr/local/lib/factory-linux-runner/README` |
| `factory-linux-runner@.service` | `/etc/systemd/system/factory-linux-runner@.service` |
| `factory-linux-runner-firewall.service` | `/etc/systemd/system/factory-linux-runner-firewall.service` |
| `factory-linux-runner.nft` | `/etc/factory-linux-runner.nft` |

The component is not in `deploy/components.conf`, so green main never
restarts a slot. Enabling slots and the GitHub App credential in
`/etc/factory-linux-runner` stay Devon's bootstrap.

## Jan 2, 2027 re-registration loop

factory-gpu lost power at 8:14 AM ET and booted at 8:15:49. The four slots
started at 8:16:00, and their first `podman create` calls failed with exit
125; the supervisor backed off 30 s. At 8:16:59 `factory-ci.service`, the
[CI collector](ci.md#data-flow), ran `podman ps` as gha-runner. It was the
first podman call after boot to succeed, so it started gha-runner's pause
process.

Rootless podman keeps one pause process per user, and every later podman
call, the job containers included, joins its mount namespace. factory-ci had
`PrivateTmp=yes`, so the pause process kept factory-ci's private `/tmp`, and
systemd deleted that directory when the oneshot exited. From 8:17:05, every
job container failed at start: pasta could not mount its `pivot_root` tmpfs
on the deleted `/tmp` ("Failed to mount empty tmpfs for pivot_root"), and
`podman start --attach` exited 125.

The supervisor took 125 from `podman start` for a finished job and registered
the next runner at once. Each slot re-registered about every 2 s, leaving
1,565 offline registrations. That spent the factory-runners GitHub App's
5,300 requests per hour, and the Mac runners could not reconnect until the
limit reset at 8:53. `podman system migrate` as gha-runner killed the pause
process, the next podman call recreated it with the host `/tmp`, and every
runner was back by 9:02.

## The fix

**factory-ci no longer uses `PrivateTmp`.** Nothing else in its mount
namespace is deleted when the unit stops, so a pause process it starts sees
the same filesystem as one a slot starts. `ProtectSystem=strict` already
makes `/tmp` read-only for the slots themselves, and podman works there.
`scripts/check-units.py` fails any deploy unit whose script runs gha-runner's
podman with `PrivateTmp` enabled, so the setting cannot come back unnoticed.

Boot ordering would not have helped. The slots already started before
factory-ci (`factory-ci.timer` fires 1 min after boot), but their first podman
calls failed, so whichever unit's podman call first succeeds still decides the
pause process's mounts.

**The supervisor stops a fast failure loop.** A cycle is an infrastructure
failure when the container never ran a job: `podman create`, staging the JIT
config or `podman cp` failed, or `podman start --attach` exited 125, 126 or
127 within 60 s. On each one the supervisor:

1. deletes the runner registration it just made, so dead runners do not pile up;
2. backs off 30 s, doubling to 900 s;
3. after 5 in a row, about 7.5 min, logs what to repair and exits 1.
   `RestartPreventExitStatus=1` keeps the slot stopped instead of restarting
   it into the same loop.

A job that ran never counts, whatever its result: the runner's exit code
does not carry the job's result, and a 125 after more than 60 s came from a
container that ran. The first job that runs resets the count and the backoff.
If all four slots stop this way, they make 20 registrations, all deleted,
and about 25 GitHub requests each.

When a slot stops, its journal says why. Repair podman once no job is running
(`podman system migrate` stops gha-runner's containers), then start the slots:

```sh
journalctl -u factory-linux-runner@1 -n 30 --no-pager
sudo runuser -u gha-runner -- podman system migrate
sudo systemctl restart factory-linux-runner@{1..4}
```

## Deploy

From a checkout of main on factory-gpu:

1. **factory-ci.service** belongs to the `devices` component, which
   autodeploy updates on green main (`update-config.py devices` installs it,
   reloads systemd and runs it once). By hand: `sudo factory-deploy --now
   devices`. The running pause process is not replaced, and factory-ci only
   joins it.
2. **Supervisor**: `sudo bash deploy/linux-runner/install-linux-runner.sh`
   snapshots the five installed files to `/var/backups/factory-linux-runner/`,
   installs them and runs `systemctl daemon-reload`. It reloads the firewall
   only when the ruleset changed, and never restarts a slot.
   `install-linux-runner.sh --preflight` confirms the installed files match.
3. **Restart each slot while it is idle**: `sudo systemctl restart
   factory-linux-runner@N`. The supervisor stops the idle runner container
   (`podman stop -t 30`), removes it and exits 0; the new supervisor registers
   a fresh runner. The old idle registration stays offline until GitHub prunes
   it, which `/ci` never counts as a dead slot. Restarting a busy slot cancels
   its job. For a busy slot, `sudo touch
   /var/lib/factory-linux-runner/drain-slot-N`, wait until `/ci` shows the slot
   offline, restart it, then remove the drain file.

Rollback: `sudo bash deploy/linux-runner/rollback-linux-runner.sh
/var/backups/factory-linux-runner/<stamp>`, then restart idle slots.

## Verify

```sh
systemctl show factory-ci.service -p PrivateTmp           # PrivateTmp=no
pid=$(sudo cat /run/user/976/libpod/tmp/pause.pid)
sudo grep -cE 'systemd-private|//deleted' /proc/$pid/mountinfo   # 0
sudo bash deploy/linux-runner/install-linux-runner.sh --preflight
journalctl -u 'factory-linux-runner@*' --since -30min --no-pager | grep -E 'exited rc=|infrastructure failure'
```

A healthy slot logs `job container … exited rc=0 after Ns` for each job and
no `infrastructure failure` lines.
