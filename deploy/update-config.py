#!/usr/bin/env python3
"""Transactional updates of already-bootstrapped GPU config, not enrollment.

Never runs a backup, reboot, UPS self-test or credential installer. Preserve
host schedules, credentials and reboot mode. Snapshots contain files + unit
state only, never databases. Called under factory-deploy's exclusive lock.
"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

REPO = Path(__file__).resolve().parent.parent
ROOT = Path("/")
DEVICE_HELPERS = ("smart", "maintenance", "kvm")


def command(*args):
    return subprocess.check_output(args, text=True, stderr=subprocess.STDOUT, timeout=90).strip()


def installed(path):
    result = ROOT / path.lstrip("/")
    for parent in [result, *result.parents]:
        if parent.is_symlink():
            raise ValueError(f"Refusing symlink: {parent}")
    return result


def plan(component):
    files = {}
    if component == "backup":
        units = ["factory-backup.service", "factory-backup.timer"]
        for name in ("factory-backup.sh", "restore-check.sh", "backup-state.py", "offsite.py"):
            files[f"usr/local/lib/factory-backup/{name}"] = (REPO / "deploy/backup" / name).read_bytes()
        # nodes.conf is shipped config; host overrides live in r2.conf, which is
        # never touched. Its installed symlink in usr/local/lib stays as is.
        files["etc/factory-backup/nodes.conf"] = (REPO / "deploy/backup/nodes.conf").read_bytes()
        files["etc/systemd/system/factory-backup.service"] = (REPO / "deploy/backup/factory-backup.service").read_bytes()
        old = installed("etc/systemd/system/factory-backup.service").read_text()
        if "tailscaled.service" in old:
            files["etc/systemd/system/factory-backup.service"] = files["etc/systemd/system/factory-backup.service"].replace(
                b"After=network-online.target", b"After=network-online.target tailscaled.service")
        timer = (REPO / "deploy/backup/factory-backup.timer").read_text()
        old = installed("etc/systemd/system/factory-backup.timer").read_text()
        schedule = re.search(r"^OnCalendar=.+$", old, re.M).group()
        files["etc/systemd/system/factory-backup.timer"] = re.sub(r"^OnCalendar=.+$", schedule, timer, flags=re.M).encode()
    elif component == "alerts":
        units = ["factory-api.service"]
        files["etc/systemd/system/factory-api.service.d/50-factory-alerts.conf"] = (
            REPO / "deploy/alerts/factory-api-alerts.conf").read_bytes()
        if not installed("etc/factory-alerts/slack-token").is_file():
            raise ValueError("Devon must bootstrap the Slack credential first")
    elif component == "reboot":
        units = ["factory-reboot.service", "factory-postboot.service", "factory-reboot.timer"]
        for name in ("reboot-policy.py", "reboot-check.sh", "postboot-check.sh"):
            files[f"usr/local/lib/factory-reboot/{name}"] = (REPO / "deploy/reboot" / name).read_bytes()
        config = json.loads(installed("etc/factory-reboot/node.conf").read_text())
        if config["node"] != "factory-gpu" or config["mode"] not in ("observe", "enforce"):
            raise ValueError("Invalid existing reboot policy")
        command("systemd-analyze", "calendar", config["calendar"])
        for unit in units:
            files[f"etc/systemd/system/{unit}"] = (REPO / "deploy/reboot" / unit).read_text().replace(
                "@CALENDAR@", config["calendar"]).encode()
    elif component == "devices":
        # Read-only snapshot helpers. Devon's install-devices.sh bootstraps them and the
        # factory-api group on /var/lib/factory-devices; updates never touch that state.
        units = [f"factory-devices-{kind}.timer" for kind in DEVICE_HELPERS]
        for kind in DEVICE_HELPERS:
            name = f"{kind}-snapshot.py"
            files[f"usr/local/lib/factory-devices/{name}"] = (REPO / "deploy/devices" / name).read_bytes()
            for unit in (f"factory-devices-{kind}.service", f"factory-devices-{kind}.timer"):
                files[f"etc/systemd/system/{unit}"] = (REPO / "deploy/devices" / unit).read_bytes()
    else:
        raise ValueError(f"Unknown config component: {component}")
    return files, units


def probe(component, units):
    for unit in units:
        if unit.endswith(".timer"):
            command("systemctl", "is-active", "--quiet", unit)
    if component == "backup":
        command("runuser", "-u", "factory-backup", "--", "/usr/local/lib/factory-backup/factory-backup.sh", "--check-access")
    elif component == "reboot":
        command("timeout", "60", "/usr/local/lib/factory-reboot/reboot-check.sh", "--mode", "observe")
    elif component == "devices":
        # Each helper publishes once, read-only; an unreachable factory-kvm still succeeds.
        for kind in DEVICE_HELPERS:
            command("systemctl", "start", f"factory-devices-{kind}.service")
    else:
        command("curl", "-fsS", "--retry", "10", "--retry-connrefused", "--retry-delay", "1",
                "--max-time", "5", "http://127.0.0.1:8080/v1/health")


def restore(snapshot):
    data = json.loads((snapshot / "state.json").read_text())
    for name in data["files"]:
        shutil.copy2(snapshot / name, installed(name))
    command("systemctl", "daemon-reload")
    for unit, state in data["units"].items():
        # Never start oneshot backup/reboot services as part of restore.
        if state == "active" and (unit.endswith(".timer") or unit == "factory-api.service"):
            command("systemctl", "restart", unit)
    return data


def update(component):
    files, units = plan(component)
    states = {}
    for unit in units:
        if command("systemctl", "show", unit, "-p", "LoadState", "--value") != "loaded":
            raise ValueError(f"Devon must bootstrap {unit} first")
        state = command("systemctl", "show", unit, "-p", "ActiveState", "--value")
        if state not in ("active", "inactive"):
            raise ValueError(f"Retry after {unit} settles: {state}")
        if unit in ("factory-backup.service", "factory-reboot.service", "factory-postboot.service") and state != "inactive":
            raise ValueError(f"Retry after the running oneshot finishes: {unit}")
        states[unit] = state
    for name in files:
        if not installed(name).is_file():
            raise ValueError(f"Devon must bootstrap {name} first")
    directory = installed("var/backups/factory-config")
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    snapshot = Path(tempfile.mkdtemp(prefix=component + ".", dir=directory))
    for name in files:
        (snapshot / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(installed(name), snapshot / name)
    (snapshot / "state.json").write_text(json.dumps({"files": list(files), "units": states, "component": component}))
    print(f"Rollback snapshot: {snapshot}", flush=True)
    try:
        # Stop timers before changing scripts; never interrupt a running backup.
        for unit in units:
            if unit.endswith(".timer"):
                command("systemctl", "stop", unit)
        for name, body in files.items():
            dest = installed(name)
            staged = dest.with_name(dest.name + ".factory-new")
            shutil.copy2(dest, staged)
            staged.write_bytes(body)
            os.replace(staged, dest)
        command("systemctl", "daemon-reload")
        for unit, state in states.items():
            if state == "active" and (unit.endswith(".timer") or unit == "factory-api.service"):
                command("systemctl", "restart", unit)
        probe(component, units)
    except Exception:
        restore(snapshot)
        raise


def main():
    if os.geteuid() != 0 or command("hostname", "-s") != "factory-gpu":
        sys.exit("Run as root on factory-gpu only")
    os.umask(0o077)
    if len(sys.argv) == 3 and sys.argv[1] == "--rollback":
        restore(Path(sys.argv[2]))
    elif len(sys.argv) == 2:
        update(sys.argv[1])
    else:
        sys.exit("Usage: update-config.py backup|alerts|reboot|devices OR --rollback SNAPSHOT")


if __name__ == "__main__":
    main()
