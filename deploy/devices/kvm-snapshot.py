#!/usr/bin/env python3
"""Publish factory-kvm's kvmd hardware health. Read-only, no web credentials.

Runs one fixed command on root@factory-kvm over SSH: curl against kvmd's local
unix socket. Only allowlisted fields reach /var/lib/factory-devices/kvm.json.
An unreachable PiKVM is a normal state for a satellite: the snapshot says so
and the service still succeeds, so a powered-off PiKVM never fails a unit or
writes error-priority journal lines. FACTORY_KVM_COMMAND (a JSON argv list)
replaces the SSH command in tests and the sandbox.
"""

import importlib.util
import json
import os
import subprocess
import time
from pathlib import Path

# -I deliberately excludes the script directory from sys.path.
spec = importlib.util.spec_from_file_location(
    "factory_devices_smart", Path(__file__).resolve().with_name("smart-snapshot.py")
)
smart = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smart)

TIMEOUT = 20
KVMD = 'curl -s --max-time 5 --unix-socket /run/kvmd/kvmd.sock "http://localhost/info?fields=hw"'
FLAG = {"now": bool, "past": bool}
NUMBER = (int, float)
# kvmd /info?fields=hw, minus the board serial and anything not listed here.
ALLOWED = {
    "health": {
        "cpu": {"percent": NUMBER},
        "mem": {"available": int, "percent": NUMBER, "total": int},
        "temp": {"cpu": NUMBER},
        "throttling": {
            "ignore_past": bool,
            "raw_flags": int,
            "parsed_flags": {"freq_capped": FLAG, "throttled": FLAG, "undervoltage": FLAG},
        },
    },
    "platform": {"base": str, "board": str, "model": str, "type": str, "video": str},
}


def command(state: Path) -> list[str]:
    configured = os.environ.get("FACTORY_KVM_COMMAND")
    if configured:
        argv = json.loads(configured)
        if not (isinstance(argv, list) and argv and all(isinstance(a, str) for a in argv)):
            raise SystemExit("FACTORY_KVM_COMMAND must be a JSON list of strings")
        return argv
    # Tailscale authenticates the peer; the pinned host key only guards against a
    # renamed node. BatchMode never waits for a password or a check-mode login.
    return [
        "ssh", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5",
        "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2",
        "-o", "StrictHostKeyChecking=accept-new",
        "-o", f"UserKnownHostsFile={state / 'kvm_known_hosts'}",
        "-o", "LogLevel=ERROR", "root@factory-kvm", KVMD,
    ]


def allowed(value, spec):
    """The parts of `value` that `spec` lists, with the listed types; booleans are not numbers."""
    if isinstance(spec, dict):
        if not isinstance(value, dict):
            return None
        kept = {}
        for key, child in spec.items():
            item = allowed(value.get(key), child)
            if item is not None:
                kept[key] = item
        return kept
    if isinstance(value, bool) and spec is not bool:
        return None
    if isinstance(value, spec) and not (isinstance(value, float) and value != value):
        return value
    return None


def read(argv: list[str]) -> dict:
    try:
        result = subprocess.run(
            argv, stdin=subprocess.DEVNULL, capture_output=True, timeout=TIMEOUT, check=False,
            env={"PATH": os.environ.get("PATH", "/usr/sbin:/usr/bin:/sbin:/bin"), "LC_ALL": "C",
                 "HOME": os.environ.get("HOME", "/root")},
        )
    except FileNotFoundError:
        return {"availability": "error", "error": f"{Path(argv[0]).name} is not installed"}
    except subprocess.TimeoutExpired:
        return {"availability": "unreachable", "error": f"no answer within {TIMEOUT} s"}
    # Never publish stderr or stdout text: SSH banners and errors are not allowlisted.
    if result.returncode == 255:
        return {"availability": "unreachable", "error": "ssh could not connect (exit 255)"}
    if result.returncode != 0:
        return {"availability": "error", "error": f"kvmd read exited {result.returncode}"}
    if len(result.stdout) > smart.CAP:
        return {"availability": "error", "error": "kvmd answer is too large"}
    try:
        body = json.loads(result.stdout)
    except (json.JSONDecodeError, UnicodeDecodeError):
        return {"availability": "error", "error": "kvmd answer is not JSON"}
    hw = body.get("result", {}).get("hw") if isinstance(body, dict) and isinstance(body.get("result"), dict) else None
    if not isinstance(body, dict) or body.get("ok") is not True or not isinstance(hw, dict):
        return {"availability": "error", "error": "kvmd answer is not ok"}
    return {"availability": "available", "kvmd": {"ok": True, "result": {"hw": allowed(hw, ALLOWED)}}}


def main() -> None:
    group = smart.publish_group()
    state = smart.root() / "var/lib/factory-devices"
    started = int(time.time() * 1000)
    payload = {"schema": 1, **read(command(state))}
    now = int(time.time() * 1000)
    payload.update(observed_at_ms=now, duration_ms=now - started)
    smart.write_snapshot(state / "kvm.json", payload, group)


if __name__ == "__main__":
    main()
