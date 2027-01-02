#!/usr/bin/env python3
"""Verify real unit artifacts in an isolated root, without host services.

Render installation placeholders and stub only external prerequisites and
executables absent on a developer machine. systemd still parses every shipped
unit, dependency graph, timer and Exec line. Nothing is started.
"""
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent


def check_runner_podman_tmp(source, text):
    """A unit that runs gha-runner's rootless podman must keep the host /tmp.

    The first podman call after boot starts gha-runner's pause process, and every later call,
    job containers included, joins its mount namespace. A PrivateTmp /tmp is deleted when its
    unit stops, and pasta then fails every job container (docs/linux-runner.md).
    """
    scripts = set()
    for executable in re.findall(r"^Exec\w+=([^\n]+)", text, re.M):
        for word in shlex.split(executable):
            path = Path(word.lstrip("-+!:@"))
            if path.is_absolute() and path.name:
                scripts.update(p for p in (ROOT / "deploy").rglob(path.name) if p.is_file())
    if not any("gha-runner" in p.read_text(errors="replace") and "podman" in p.read_text(errors="replace") for p in scripts):
        return
    values = re.findall(r"^PrivateTmp=(\S*)", text, re.M)
    if values and values[-1].lower() not in ("no", "false", "0", "off"):
        raise SystemExit(f"{source}: runs gha-runner's podman, so it must set PrivateTmp=no, not PrivateTmp={values[-1]}")


def main():
    with tempfile.TemporaryDirectory(prefix="factory-units-") as directory:
        root = Path(directory)
        units = root / "etc/systemd/system"
        units.mkdir(parents=True)
        (root / "etc/os-release").write_text("ID=ubuntu\n")
        names = []
        for source in sorted((ROOT / "deploy").rglob("*")):
            if "testdata" in source.parts or not source.name.endswith((".service", ".timer", ".path", ".service.in")):
                continue
            name = source.name.removesuffix(".in")
            text = source.read_text()
            for token, value in {"@UID@": "1000", "@LOGINS@": "admin@example.invalid", "@CALENDAR@": "*-*-* 06:00 America/New_York",
                                 "@PATH@": "/usr/bin:/bin", "@NODE@": "/usr/bin/node"}.items():
                text = text.replace(token, value)
            if re.search(r"@[A-Z_]+@", text):
                raise ValueError(f"Unrendered unit placeholder: {source}")
            check_runner_podman_tmp(source.relative_to(ROOT), text)
            (units / name).write_text(text)
            names.append(name)
            for executable in re.findall(r"^Exec\w+=([^\n]+)", text, re.M):
                binary = shlex.split(executable)[0].lstrip("-+!:@")
                if not binary.startswith("/"):
                    raise ValueError(f"Exec must use an absolute path: {source}: {binary}")
                path = root / binary.lstrip("/")
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("#!/bin/sh\nexit 0\n")
                path.chmod(0o755)
        # These units belong to Ubuntu or separately installed upstream services.
        for name in ("sysinit.target", "basic.target", "shutdown.target", "multi-user.target", "network.target",
                     "network-online.target", "time-sync.target", "timers.target", "paths.target", "sockets.target",
                     "ollama.service", "tailscaled.service", "amp-runner.service", "nut-server.service"):
            text = "[Unit]\nDescription=External prerequisite\nDefaultDependencies=no\n"
            if name.endswith(".service"):
                text += "[Service]\nExecStart=/bin/sh\n"
            (units / name).write_text(text)
        result = subprocess.run(["systemd-analyze", "--root", directory, "--man=no", "--generators=no", "verify", *names],
                                env={**os.environ, "SYSTEMD_LOG_LEVEL": "warning"}, capture_output=True, text=True)
        # Treat warnings as failures too: unknown directives otherwise exit zero.
        if result.returncode or result.stderr.strip():
            raise SystemExit(result.stderr or result.stdout or "systemd unit verification failed")
        print(f"systemd: {len(names)} rendered units verified")


if __name__ == "__main__":
    main()
