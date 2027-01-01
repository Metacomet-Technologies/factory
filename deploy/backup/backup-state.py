#!/usr/bin/env python3
"""Atomic status updates and calendar-day retention for verified backup pairs."""

import datetime as dt
from contextlib import suppress
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile


def publish(path):
    destination = os.environ.get("PUBLISHED_STATUS")
    if not destination:
        return
    temp = None
    try:
        data = path.read_bytes()
        with tempfile.NamedTemporaryFile(dir=Path(destination).parent, delete=False) as out:
            temp = out.name
            out.write(data)
            os.chmod(temp, 0o640)
            shutil.chown(temp, user="root", group="factory-api")
        os.replace(temp, destination)
    except Exception as error:
        print(f"WARNING: could not publish backup status to {destination}: {error}", file=sys.stderr)
    finally:
        if temp is not None:
            with suppress(OSError):
                Path(temp).unlink(missing_ok=True)


# Copy targets, each with its own entry beside the per-DB (local) entries.
TARGETS = {"r2": ("R2_ENABLED", "Off-site push pending"),
           "peer": ("PEER_PUSH_ENABLED", "Peer push pending")}


def status(path, operation, args):
    data = json.loads(path.read_text()) if path.exists() else {}
    now = int(dt.datetime.now(dt.timezone.utc).timestamp() * 1000)
    if operation == "attempt":
        # Status describes current origins and enabled targets, not retired
        # rollback archives or disabled targets.
        previous_data = data
        data = {name: previous_data[name] for name in args if name in previous_data}
        for target, (flag, pending) in TARGETS.items():
            if os.environ.get(flag) == "1" and args:
                data[target] = previous_data.get(target, dict(
                    last_success_ms=None, last_attempt_ms=now, recovery_point_ms=None,
                    state="pending", error=pending))
        for name in args:
            previous = data.get(name, {})
            data[name] = dict(last_success_ms=previous.get("last_success_ms"),
                              last_attempt_ms=now, size_bytes=previous.get("size_bytes"),
                              integrity=None, error=None)
    elif operation == "result":
        # A DB succeeds once its snapshot is verified and local retention ran.
        name, size, integrity, error = args
        entry = data[name]
        entry.update(size_bytes=int(size), integrity=integrity, error=error or None)
        if not error:
            entry["last_success_ms"] = now
    elif operation == "target":
        target, outcome, *rest = args
        entry = data[target]
        if outcome == "pending":
            # A prior failure stays visible until this attempt succeeds.
            entry.update(last_attempt_ms=now, state="pending")
            entry["error"] = entry.get("error") or TARGETS[target][1]
        elif outcome == "ok":
            recovery_point = dt.datetime.fromisoformat(rest[0])
            entry.update(last_success_ms=now, state="ok", error=None,
                         recovery_point_ms=int(recovery_point.timestamp() * 1000))
        else:
            entry.update(state="failed", error=rest[0])
    elif operation == "fatal":
        for name, entry in data.items():
            if name in TARGETS:
                if entry.get("state") == "pending":
                    entry.update(state="failed", error=args[0])
            elif entry["error"] in (None, "Retention pending"):
                entry["error"] = args[0]
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as out:
        json.dump(data, out, indent=2)
        out.write("\n")
        temp = out.name
    os.replace(temp, path)
    publish(path)


# nodes.conf OPTIONAL_DBS: created at runtime, so their archive tree may not exist yet.
OPTIONAL = ("atuin", "ci", "history")


def prune(root, names):
    today = dt.datetime.now(dt.timezone.utc).date()
    trees = []
    for name in names:
        directory = root / name
        if root.is_symlink() or directory.is_symlink():
            raise ValueError(f"Refusing symlink tree: {directory}")
        if name in OPTIONAL and not directory.exists():
            print(f"Skipping {name}: no archive tree yet")
            continue
        copies = []
        for path in directory.glob("*.db.zst"):
            if path.is_symlink() or not path.is_file():
                continue
            match = re.fullmatch(r"(\d{8}T\d{6})\.\d{9}Z\.db\.zst", path.name)
            if match:
                day = dt.datetime.strptime(match[1], "%Y%m%dT%H%M%S").date()
                copies.append((path, day))
        copies.sort(key=lambda item: item[0].name, reverse=True)
        # Gate the entire host tree on complete, checksummed copies for today.
        current = next((path for path, day in copies if day == today), None)
        if current is None:
            print(f"No complete backup today for {name}; retention skipped")
            return
        checksum = Path(str(current) + ".sha256")
        if checksum.is_symlink() or not checksum.is_file():
            print(f"Missing checksum for {name}; retention skipped")
            return
        expected = checksum.read_text().strip()
        if not re.fullmatch(r"[0-9a-f]{64}  " + re.escape(current.name), expected):
            raise ValueError(f"Invalid checksum file: {checksum}")
        with current.open("rb") as source:
            digest = hashlib.file_digest(source, "sha256").hexdigest()
        if digest != expected[:64]:
            raise ValueError(f"Checksum mismatch: {current}")
        trees.append(copies)
    for copies in trees:
        daily, weekly = {}, {}
        for path, day in copies:
            checksum = Path(str(path) + ".sha256")
            # Interrupted publication must not displace a complete daily copy.
            if checksum.is_symlink() or not checksum.is_file():
                continue
            daily.setdefault(day, path)
            if day.weekday() == 6:
                weekly.setdefault(day, path)
        keep = {copies[0][0]} | set(list(daily.values())[:7] + list(weekly.values())[:4])
        for path, _ in copies:
            if path not in keep:
                path.unlink()
                Path(str(path) + ".sha256").unlink(missing_ok=True)
                print(f"Pruned {path}")


if __name__ == "__main__":
    command, location, *arguments = sys.argv[1:]
    if command == "prune":
        prune(Path(location), arguments)
    elif command == "publish":
        publish(Path(location))
    else:
        status(Path(location), command, arguments)
