#!/usr/bin/env python3
"""No-root contract check: live WAL writers, retention, failures and restores."""

import datetime as dt
import contextlib
import grp
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shlex
import sqlite3
import subprocess
import tempfile
import threading
import time
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
PRIMARY_GROUP = grp.getgrgid(os.getgid()).gr_name


def run(script, env, *args, success=True):
    result = subprocess.run(["bash", str(HERE / script), *args], env=env,
                            text=True, capture_output=True, timeout=60)
    assert (result.returncode == 0) == success, result.stdout + result.stderr
    return result.stdout + result.stderr


def seed(directory):
    directory.mkdir(parents=True, exist_ok=True)
    today = dt.datetime.now(dt.timezone.utc).date()
    for age in range(1, 41):
        day = today - dt.timedelta(days=age)
        name = day.strftime("%Y%m%d") + "T120000.000000000Z.db.zst"
        path = directory / name
        path.write_bytes(f"fake dated snapshot {age}".encode())
        Path(str(path) + ".sha256").write_text(
            f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {name}\n")


def writer(path, stop, ready):
    with contextlib.closing(sqlite3.connect(path)) as db:
        db.execute("PRAGMA journal_mode=WAL")
        db.execute("PRAGMA wal_autocheckpoint=0")
        db.executescript('CREATE TABLE events(id INTEGER); CREATE TABLE children(id INTEGER);'
                         'CREATE TABLE "odd""table"(id INTEGER);'
                         'INSERT INTO "odd""table" VALUES(1),(2),(3);')
        ready.set()
        while not stop.is_set():
            with db:
                db.execute("INSERT INTO events VALUES(1)")
                db.execute("INSERT INTO children VALUES(1)")
            time.sleep(0.002)


with tempfile.TemporaryDirectory(prefix="factory-backup-test ' ") as temp:
    root = Path(temp)
    config = root / "nodes.conf"
    config.write_text((HERE / "nodes.conf").read_text().replace(
        "/etc/factory-backup/r2.conf", shlex.quote(str(root / "r2.conf"))))
    spec = importlib.util.spec_from_file_location("backup_state", HERE / "backup-state.py")
    state_module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(state_module)
    home = root / "private-home"
    home.mkdir(mode=0o700)
    main_status = home / "status.json"
    published = root / "published" / "status.json"
    published.parent.mkdir(mode=0o750)
    owners = {}

    def chown(path, *, user, group):
        owners[Path(path).parent] = (user, group)

    with patch.dict(os.environ, PUBLISHED_STATUS=str(published)), \
            patch("shutil.chown", chown):
        for operation, args in (("attempt", ["meter"]),
                                ("result", ["meter", "321", "ok", ""]),
                                ("fatal", ["test failure"])):
            state_module.status(main_status, operation, args)
            assert published.read_bytes() == main_status.read_bytes()
            assert published.stat().st_mode & 0o777 == 0o640
            assert owners[published.parent] == ("root", "factory-api")
            assert main_status.stat().st_mode & 0o777 == 0o600
            assert home.stat().st_mode & 0o777 == 0o700
        with patch.dict(os.environ, R2_ENABLED="1", PEER_PUSH_ENABLED="1"):
            state_module.status(main_status, "attempt", ["meter"])
            state_module.status(main_status, "result", ["meter", "321", "ok", ""])
            state_module.status(main_status, "target", ["r2", "pending"])
            state_module.status(main_status, "target", ["r2", "failed", "Off-site push failed; test"])
            state_module.status(main_status, "target", ["peer", "pending"])
            assert published.read_bytes() == main_status.read_bytes()
            data = json.loads(published.read_text())
            assert data["r2"]["state"] == "failed" and data["r2"]["error"] == "Off-site push failed; test"
            assert data["peer"]["state"] == "pending" and data["peer"]["error"] == "Peer push pending"
            assert data["meter"]["error"] is None
            # An interrupted run fails the in-flight target but keeps a finished target's result.
            state_module.status(main_status, "fatal", ["Backup failed at line 1"])
            data = json.loads(main_status.read_text())
            assert (data["peer"]["state"], data["peer"]["error"]) == ("failed", "Backup failed at line 1")
            assert data["r2"]["error"] == "Off-site push failed; test"
            # A new attempt keeps the prior target failures visible until each succeeds.
            state_module.status(main_status, "attempt", ["meter"])
            data = json.loads(main_status.read_text())
            assert data["r2"]["error"] and data["peer"]["error"] and "pushed_to_peer" not in data["meter"]
        with patch.dict(os.environ, R2_ENABLED="1", PEER_PUSH_ENABLED="0"):
            state_module.status(main_status, "attempt", ["meter"])
            assert set(json.loads(main_status.read_text())) == {"meter", "r2"}
        previous_copy = published.read_bytes()
        replace = os.replace

        def failed_replace(source, destination):
            if str(destination) == str(published):
                raise OSError("test publication failure")
            replace(source, destination)

        warning = io.StringIO()
        with patch.object(state_module.os, "replace", failed_replace), contextlib.redirect_stderr(warning):
            state_module.status(main_status, "attempt", ["requests"])
        assert "WARNING: could not publish backup status" in warning.getvalue()
        assert published.read_bytes() == previous_copy
        assert set(json.loads(main_status.read_text())) == {"requests"}
        assert list(published.parent.iterdir()) == [published]
        with patch("shutil.chown", side_effect=PermissionError("test chown failure")), \
                contextlib.redirect_stderr(warning):
            state_module.status(main_status, "fatal", ["still recorded"])
        assert json.loads(main_status.read_text())["requests"]["error"] == "still recorded"
        assert published.read_bytes() == previous_copy
        assert list(published.parent.iterdir()) == [published]
    with patch.dict(os.environ, PUBLISHED_STATUS=""):
        state_module.status(main_status, "attempt", [])
    assert published.read_bytes() == previous_copy
    print("PASS: atomic 0640 root:factory-api copy; publish failures preserve main status and previous copy; empty disables publication")
    stop = threading.Event()
    threads = []
    environments = {}
    try:
        for host, names in (("factory-gpu", ["meter", "requests", "pricing", "ups-control", "atuin", "ci", "history"]),):
            peer = "factory-console" if host == "factory-gpu" else "factory-gpu"
            env = dict(os.environ, BACKUP_HOST=host, BACKUP_TRANSPORT="local",
                       LOCAL_ROOT=str(root / "local"),
                       REPLICA_ROOT=str(root / host / "replica"),
                       PEER_REPLICA_ROOT=str(root / peer / "replica"),
                       BACKUP_USER=PRIMARY_GROUP,
                       PUBLISHED_STATUS="",
                       # Peer push explicitly on; R2 is covered by test-offsite.py.
                       PEER_PUSH_ENABLED="1", R2_ENABLED="0",
                       STATUS_FILE=str(root / host / "status" / "status.json"))
            env["BACKUP_CONFIG"] = str(config)
            environments[host] = env
            # relay-pull was retired on 2026-12-30. Its archive trees, media mirror
            # included, are kept as they are: never snapshotted, pruned or checked.
            for tree in (root / "local" / host, root / peer / "replica" / host):
                seed(tree / "relay-pull")
                (tree / "relay-pull" / "media" / "telegram").mkdir(parents=True)
                (tree / "relay-pull" / "media" / "telegram" / "AgAD.jpg").write_bytes(b"jpeg bytes")
            retired_relay = {path: path.read_bytes() for tree in (root / "local", root / peer / "replica")
                             for path in (tree / host / "relay-pull").rglob("*") if path.is_file()}
            for name in names:
                db = root / f"{name}.db"
                env[f"{name.upper().replace('-', '_')}_DB"] = str(db)
                ready = threading.Event()
                thread = threading.Thread(target=writer, args=(db, stop, ready))
                thread.start()
                threads.append(thread)
                assert ready.wait(5)
                seed(root / "local" / host / name)
                seed(root / peer / "replica" / host / name)
            # Same-day duplicate: keep the later copy, not two copies per day.
            directory = root / "local" / host / names[0]
            first = sorted(directory.glob("*.db.zst"))[-1]
            duplicate = directory / first.name.replace("T120000", "T230000")
            duplicate.write_bytes(first.read_bytes())
            Path(str(duplicate) + ".sha256").write_text(
                f"{hashlib.sha256(duplicate.read_bytes()).hexdigest()}  {duplicate.name}\n")
            orphan_day = dt.datetime.now(dt.timezone.utc).date() - dt.timedelta(days=3)
            orphan = directory / (orphan_day.strftime("%Y%m%d") + "T235959.000000000Z.db.zst")
            orphan.write_bytes(b"interrupted publication without a checksum")
            with contextlib.closing(sqlite3.connect(root / f"{names[0]}.db")) as db:
                before = db.execute("SELECT count(*) FROM events").fetchone()[0]
            run("factory-backup.sh", env)
            assert not orphan.exists()
            with contextlib.closing(sqlite3.connect(root / f"{names[0]}.db")) as db:
                assert db.execute("SELECT count(*) FROM events").fetchone()[0] > before
            status = json.loads(Path(env["STATUS_FILE"]).read_text())
            today = dt.datetime.now(dt.timezone.utc).date()
            # Independent calendar expectation: seven days plus four Sundays.
            sunday_age = (today.weekday() + 1) % 7
            expected_days = {today - dt.timedelta(days=age)
                             for age in list(range(7)) + [sunday_age + 7 * n for n in range(4)]}
            for name in names:
                for tree in (root / "local" / host, root / peer / "replica" / host):
                    copies = sorted((tree / name).glob("*.db.zst"))
                    assert len(copies) == len(expected_days), copies
                    assert {dt.datetime.strptime(p.name[:8], "%Y%m%d").date()
                            for p in copies} == expected_days
                    assert len(list((tree / name).glob("*.sha256"))) == len(copies)
                    if name == names[0]:
                        assert duplicate.name in {p.name for p in copies}
                    latest = copies[-1]
                    latest_checksum = Path(str(latest) + ".sha256")
                    assert latest.stat().st_mode & 0o777 == 0o640
                    assert latest_checksum.stat().st_mode & 0o777 == 0o640
                    assert grp.getgrgid(latest.stat().st_gid).gr_name == PRIMARY_GROUP
                    assert grp.getgrgid(latest_checksum.stat().st_gid).gr_name == PRIMARY_GROUP
                    subprocess.run(["zstd", "-q", "-t", str(latest)], check=True)
                    subprocess.run(["sha256sum", "-c", latest.name + ".sha256"],
                                   cwd=latest.parent, check=True, capture_output=True)
                    restored = root / "restored.db"
                    subprocess.run(["zstd", "-q", "-d", "-f", str(latest), "-o", str(restored)], check=True)
                    with contextlib.closing(sqlite3.connect(restored)) as db:
                        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
                        assert db.execute("SELECT count(*) FROM events").fetchone() == \
                            db.execute("SELECT count(*) FROM children").fetchone()
                        if name == names[0]:
                            assert db.execute("SELECT count(*) FROM events").fetchone()[0] >= before
                        assert db.execute('SELECT count(*) FROM "odd""table"').fetchone() == (3,)
                entry = status[name]
                assert entry["last_success_ms"] >= entry["last_attempt_ms"] > 0
                assert entry["integrity"] == "ok" and "pushed_to_peer" not in entry
                assert entry["error"] is None and entry["size_bytes"] > 0
            assert status["peer"]["state"] == "ok" and status["peer"]["error"] is None
            assert status["peer"]["recovery_point_ms"] <= status["peer"]["last_success_ms"]
            assert "r2" not in status and "relay-pull" not in status
            assert all(path.read_bytes() == data for path, data in retired_relay.items())
        # The production service runs this root-owned script. Exercise its SSH
        # branch with a DB name that did not exist when the host tree was made.
        fresh = root / "freshly-added.db"
        with contextlib.closing(sqlite3.connect(fresh)) as db:
            db.execute("CREATE TABLE sample(value INTEGER)")
        ssh_snapshot = dict(environments["factory-gpu"], BACKUP_TRANSPORT="ssh", LOCAL_ROOT=str(root / "ssh-local"),
                            STAMP="20261025T191000.000000000Z")
        run("factory-backup.sh", ssh_snapshot, "--snapshot", "freshly-added", str(fresh))
        fresh_directory = Path(ssh_snapshot["LOCAL_ROOT"]) / "factory-gpu" / "freshly-added"
        assert fresh_directory.stat().st_mode & 0o777 == 0o750
        assert grp.getgrgid(fresh_directory.stat().st_gid).gr_name == PRIMARY_GROUP
        print("PASS: seven live WAL snapshots including Atuin, CI and per-node history, integrity, zstd, checksum, local/replica retention; retired relay-pull archives untouched")
    finally:
        stop.set()
        for thread in threads:
            thread.join(5)
            assert not thread.is_alive()

    gpu = environments["factory-gpu"]
    console = dict(gpu, BACKUP_HOST="factory-console",
                   REPLICA_ROOT=str(root / "factory-console" / "replica"),
                   PEER_REPLICA_ROOT=str(root / "factory-gpu" / "replica"),
                   STATUS_FILE=str(root / "factory-console" / "status" / "status.json"))
    environments["factory-console"] = console
    # Old console originals and GPU-held console replicas remain rollback data.
    for tree in (root / "local" / "factory-console",
                 root / "factory-gpu" / "replica" / "factory-console"):
        for name in ("requests", "pricing"):
            seed(tree / name)
    retired = {path: path.read_bytes() for tree in
               (root / "local" / "factory-console",
                root / "factory-gpu" / "replica" / "factory-console")
               for path in tree.rglob("*") if path.is_file()}
    status_path = Path(console["STATUS_FILE"])
    status_path.parent.mkdir(parents=True)
    status_path.write_text(json.dumps({"requests": {"error": "old failure"}}))
    for transport in ("local", "ssh"):
        output = run("factory-backup.sh", dict(console, BACKUP_TRANSPORT=transport,
                     PEER_REPLICA_ROOT=str(root / "must-not-create")))
        assert "No originating databases" in output
        assert json.loads(status_path.read_text()) == {}
        assert not (root / "must-not-create").exists()
        assert all(path.read_bytes() == data for path, data in retired.items())
    run("factory-backup.sh", gpu, "--prune-replica")
    assert all(path.read_bytes() == data for path, data in retired.items())
    assert all(path.read_bytes() == data for path, data in retired_relay.items())
    print("PASS: empty-origin console succeeds without SSH/push/prune; retired archives preserved")

    assert not list(root.glob("*.db-wal")) and not list(root.glob("*.db-shm"))
    live_files = {path: hashlib.sha256(path.read_bytes()).digest() for path in root.glob("*.db*")}
    for env in environments.values():
        output = run("restore-check.sh", env, "all")
        assert output.count("integrity_check=ok") == 7, output
        assert output.count('odd"table: 3 rows') == 7, output
        assert "relay-pull" not in output, output
    assert all(hashlib.sha256(path.read_bytes()).digest() == digest for path, digest in live_files.items())
    assert all(path.read_bytes() == data for path, data in retired_relay.items())
    print("PASS: restore-check reports every table, ignores retired relay-pull archives, and never changes live databases")

    # Before their services create them, Atuin, ci.db and history.db have neither a live DB nor an archive tree.
    with tempfile.TemporaryDirectory(prefix="backup-before-optional-") as missing_temp:
        missing = Path(missing_temp)
        pending = dict(gpu, ATUIN_DB=str(missing / "not-created.db"), CI_DB=str(missing / "ci-not-created.db"),
                       HISTORY_DB=str(missing / "history-not-created.db"),
                       LOCAL_ROOT=str(missing / "local"),
                       PEER_REPLICA_ROOT=str(missing / "replica"),
                       STATUS_FILE=str(missing / "status.json"))
        names = ("meter", "requests", "pricing", "ups-control")
        for tree in (missing / "local" / "factory-gpu", missing / "replica" / "factory-gpu"):
            for name in names:
                seed(tree / name)
        output = run("factory-backup.sh", pending)
        assert "Skipping atuin: database not created yet" in output, output
        assert "Skipping ci: database not created yet" in output, output
        assert "Skipping history: database not created yet" in output, output
        assert not any(Path(pending[key]).exists() for key in ("ATUIN_DB", "CI_DB", "HISTORY_DB"))
        status = json.loads(Path(pending["STATUS_FILE"]).read_text())
        assert set(status) == set(names) | {"peer"}
        assert all(value["error"] is None for value in status.values())
        receiver = dict(console, REPLICA_ROOT=pending["PEER_REPLICA_ROOT"])
        # Re-seed expired replicas: receiver retention must not stall on Atuin or ci.
        for name in names:
            seed(missing / "replica" / "factory-gpu" / name)
        output = run("factory-backup.sh", receiver, "--prune-replica")
        assert "Skipping ci: no archive tree yet" in output, output
        assert "Skipping history: no archive tree yet" in output, output
        for tree in (missing / "local" / "factory-gpu", missing / "replica" / "factory-gpu"):
            assert not any((tree / name).exists() for name in ("atuin", "ci", "history"))
            for name in names:
                assert len(list((tree / name).glob("*.db.zst"))) == len(expected_days)
        assert run("restore-check.sh", pending, "local").count("integrity_check=ok") == 4
        assert run("restore-check.sh", receiver, "replica").count("integrity_check=ok") == 4
        corrupt = missing / "corrupt.db"
        corrupt.write_text("not sqlite")
        # Once a file exists it must back up: a corrupt one fails the whole run.
        run("factory-backup.sh", dict(pending, CI_DB=str(corrupt)), success=False)
        # factory-api creating ci.db is picked up on the next backup without changing config.
        pending["CI_DB"] = gpu["CI_DB"]
        output = run("factory-backup.sh", pending)
        assert "Skipping ci" not in output and "Skipping atuin" in output, output
        assert set(json.loads(Path(pending["STATUS_FILE"]).read_text())) == set(names) | {"ci", "peer"}
        assert run("restore-check.sh", pending, "local").count("integrity_check=ok") == 5
        assert run("restore-check.sh", receiver, "replica").count("integrity_check=ok") == 5
        run("factory-backup.sh", dict(pending, ATUIN_DB=str(corrupt)), success=False)
        pending["ATUIN_DB"] = gpu["ATUIN_DB"]
        run("factory-backup.sh", pending)
        assert run("restore-check.sh", pending, "local").count("integrity_check=ok") == 6
        assert run("restore-check.sh", receiver, "replica").count("integrity_check=ok") == 6
        # factory-api creating history.db joins the same way.
        run("factory-backup.sh", dict(pending, HISTORY_DB=str(corrupt)), success=False)
        pending["HISTORY_DB"] = gpu["HISTORY_DB"]
        output = run("factory-backup.sh", pending)
        assert "Skipping" not in output, output
        assert set(json.loads(Path(pending["STATUS_FILE"]).read_text())) == set(names) | {"atuin", "ci", "history", "peer"}
        assert run("restore-check.sh", pending, "local").count("integrity_check=ok") == 7
        assert run("restore-check.sh", receiver, "replica").count("integrity_check=ok") == 7
    print("PASS: absent Atuin, ci.db and history.db are logged and skipped; other backups and both retention paths continue; each joins automatically once created")

    env = environments["factory-gpu"]
    trees = [root / "local" / "factory-gpu", root / "factory-console" / "replica" / "factory-gpu"]
    for tree in trees:
        for name in ("meter", "requests", "pricing"):
            seed(tree / name)
    prior_files = {path for tree in trees for path in tree.rglob("*.db.zst*")}
    previous = json.loads(Path(env["STATUS_FILE"]).read_text())
    run("factory-backup.sh", dict(env, PRICING_DB=str(root / "missing.db")), success=False)
    assert all(path.exists() for path in prior_files)
    status = json.loads(Path(env["STATUS_FILE"]).read_text())
    for name in ("meter", "requests", "pricing"):
        assert status[name]["last_success_ms"] == previous[name]["last_success_ms"]
        assert status[name]["error"]
    assert status["peer"] == previous["peer"]
    bad = root / "invalid.db"
    bad.write_text("not sqlite")
    run("factory-backup.sh", dict(env, PRICING_DB=str(bad)), success=False)
    assert all(path.exists() for path in prior_files)
    print("PASS: missing/corrupt DB exits nonzero before any push or retention; neither tree loses files")
    # A failed peer push must not undo or skip the local run: today's snapshots
    # exist, local retention ran, the replica is untouched and only peer fails.
    replica_files = {path for path in trees[1].rglob("*") if path.is_file()}
    blocked = root / "blocked"
    blocked.write_text("not a directory")
    output = run("factory-backup.sh", dict(env, PEER_REPLICA_ROOT=str(blocked)), success=False)
    assert "ERROR: Peer push to factory-console failed" in output, output
    assert all(path.exists() for path in replica_files)
    status = json.loads(Path(env["STATUS_FILE"]).read_text())
    for name in ("meter", "requests", "pricing", "ups-control", "atuin", "ci", "history"):
        copies = sorted((trees[0] / name).glob("*.db.zst"))
        assert len(copies) == len(expected_days), copies
        assert copies[-1].name.startswith(today.strftime("%Y%m%d")), copies[-1]
        entry = status[name]
        assert entry["integrity"] == "ok" and entry["error"] is None
        assert entry["last_success_ms"] > previous[name]["last_success_ms"]
    assert status["peer"]["state"] == "failed"
    assert status["peer"]["error"].startswith("Peer push to factory-console failed")
    assert status["peer"]["last_success_ms"] == previous["peer"]["last_success_ms"]
    print("PASS: failed peer push exits nonzero after local snapshots and retention; only the peer entry fails and the replica keeps its files")
    output = run("factory-backup.sh", dict(env, PUBLISHED_STATUS=str(root / "missing-publish-dir" / "status.json")))
    assert "WARNING: could not publish backup status" in output
    status = json.loads(Path(env["STATUS_FILE"]).read_text())
    assert all(value["error"] is None and value["last_success_ms"] > previous[name]["last_success_ms"]
               for name, value in status.items())
    assert status["peer"]["state"] == "ok"
    print("PASS: retry clears errors and resumes retention even when status publication fails")

    # Default factory-gpu: no peer. ssh/runuser stubs record any peer contact.
    with tempfile.TemporaryDirectory(prefix="backup-no-peer-") as no_peer_temp:
        alone = Path(no_peer_temp)
        stubs = alone / "bin"
        stubs.mkdir()
        for name in ("ssh", "runuser"):
            (stubs / name).write_text(f'#!/bin/sh\necho "$0 $*" >> {shlex.quote(str(alone / "peer-contact"))}\nexit 1\n')
            (stubs / name).chmod(0o755)
        solo = dict(env, PEER_PUSH_ENABLED="0", BACKUP_TRANSPORT="ssh",
                    PATH=f"{stubs}:{os.environ['PATH']}",
                    LOCAL_ROOT=str(alone / "local"), STATUS_FILE=str(alone / "status.json"),
                    BACKUP_HOME=str(alone / "home"), REPLICA_ROOT=str(alone / "replica"),
                    PEER_REPLICA_ROOT=str(alone / "peer-replica"))
        output = run("factory-backup.sh", solo)
        assert "local snapshots verified and retained." in output, output
        assert not (alone / "peer-contact").exists()
        assert not any((alone / name).exists() for name in ("home", "replica", "peer-replica"))
        status = json.loads((alone / "status.json").read_text())
        assert set(status) == {"meter", "requests", "pricing", "ups-control", "atuin", "ci", "history"}
        assert all(value["error"] is None and value["integrity"] == "ok" for value in status.values())
        assert run("restore-check.sh", solo, "local").count("integrity_check=ok") == 7
        output = run("restore-check.sh", solo, "all")
        assert output.count("integrity_check=ok") == 7 and "Peer replication disabled" in output
        assert not (alone / "peer-contact").exists()
    print("PASS: default no-peer run makes verified, retained local snapshots with no ssh/runuser, replica or known_hosts; restore-check passes")

    replica = root / "factory-console" / "replica" / "factory-gpu"
    for name in ("meter", "requests", "pricing"):
        seed(replica / name)
    run("factory-backup.sh", console, "--prune-replica")
    for name in ("meter", "requests", "pricing"):
        assert len(list((replica / name).glob("*.db.zst"))) == len(expected_days)
        # Reintroduce expired copies so a broken gate would actually delete data.
        seed(replica / name)
    current = sorted((replica / "pricing").glob("*.db.zst"))[-1]
    checksum = Path(str(current) + ".sha256")
    checksum.unlink()
    before_files = {path for path in replica.rglob("*") if path.is_file()}
    run("factory-backup.sh", console, "--prune-replica")
    assert all(path.exists() for path in before_files)
    run("restore-check.sh", console, "replica", success=False)
    checksum.write_text(f"{'0' * 64}  {current.name}\n")
    run("factory-backup.sh", console, "--prune-replica", success=False)
    assert all(path.exists() for path in before_files)
    run("restore-check.sh", console, "replica", success=False)
    for path in (replica / "pricing").glob(today.strftime("%Y%m%d") + "*"):
        path.unlink()
    before_files = {path for path in replica.rglob("*") if path.is_file()}
    run("factory-backup.sh", console, "--prune-replica")
    assert all(path.exists() for path in before_files)
    print("PASS: receiver skips retention without today's complete backups; checksum corruption fails")

    # Exercise the actual access probe under the current unprivileged identity.
    assert os.geteuid() != 0, "Run these permission checks without root"
    home = root / "access-home"
    home.mkdir(mode=0o700)
    access = dict(gpu, BACKUP_HOME=str(home), HOME=str(root / "unrelated-home"))
    known = home / "known_hosts"
    known.write_text("preserve this host key\n")
    known.chmod(0o600)
    parent = Path(gpu["REPLICA_ROOT"]).parent
    original_mode = parent.stat().st_mode & 0o777
    parent.chmod(0o600)  # No execute bit: the kernel denies ancestor traversal.
    try:
        output = run("factory-backup.sh", access, "--check-access", success=False)
        assert "Cannot traverse/read/write replica root" in output
    finally:
        parent.chmod(original_mode)
    home.chmod(0o500)
    try:
        run("factory-backup.sh", access, "--check-access", success=False)
    finally:
        home.chmod(0o700)
    known.chmod(0o400)
    try:
        run("factory-backup.sh", access, "--check-access", success=False)
    finally:
        known.chmod(0o600)
    known.unlink()
    victim = root / "must-not-truncate"
    victim.write_text("leave unchanged")
    known.symlink_to(victim)
    run("factory-backup.sh", access, "--check-access", success=False)
    assert victim.read_text() == "leave unchanged"
    known.unlink()
    known.write_text("preserve this host key\n")
    known.chmod(0o600)
    run("factory-backup.sh", access, "--check-access")
    # Without a peer the probe ignores the replica root and never creates known_hosts.
    known.unlink()
    parent.chmod(0o600)
    try:
        output = run("factory-backup.sh", dict(access, PEER_PUSH_ENABLED="0"), "--check-access")
        assert "peer push disabled" in output
    finally:
        parent.chmod(original_mode)
    assert not known.exists()
    known.write_text("preserve this host key\n")
    known.chmod(0o600)
    assert known.read_text() == "preserve this host key\n"
    assert not list(Path(access["REPLICA_ROOT"]).glob(".access.*"))
    # The root lock no longer follows a file in the SSH user's writable home.
    old_lock = Path(env["STATUS_FILE"]).parent / "backup.lock"
    old_lock.symlink_to(victim)
    run("factory-backup.sh", env)
    assert victim.read_text() == "leave unchanged"
    print("PASS: kernel traversal/write failures and unsafe known_hosts fail; legacy lock cannot truncate files")

    # No root: account commands and ownership are modelled; all directory modes,
    # key migration, access probes, file contents and deletions use the real FS.
    account_harness = r'''
set -Eeuo pipefail
fail() { echo "$*" >&2; exit 1; }
id() {
    local user=${@: -1}
    [[ -f "$FIXTURE/$user" ]] || return 1
    case $1 in
        -u) cut -d: -f3 "$FIXTURE/$user" ;;
        -Gn) printf '%s\n' "$user" ;;
    esac
}
getent() {
    if [[ $1 == passwd ]]; then
        [[ -f "$FIXTURE/$2" ]] || return 1
        cat "$FIXTURE/$2"
    else
        [[ -f "$FIXTURE/$2" ]] || return 1
        printf '%s:x:900:\n' "$2"
    fi
}
usermod() {
    local user=${@: -1} name password uid gid description home shell
    IFS=: read -r name password uid gid description home shell < "$FIXTURE/$user"
    while (( $# > 1 )); do
        case $1 in
            --home) home=$2; shift 2 ;;
            --shell) shell=$2; shift 2 ;;
            --password) password=$2; shift 2 ;;
            --lock) password="!${password#!}"; shift ;;
            *) fail "Unexpected usermod option: $1" ;;
        esac
    done
    printf '%s:%s:%s:%s:%s:%s:%s\n' "$name" "$password" "$uid" "$gid" "$description" "$home" "$shell" > "$FIXTURE/$user"
}
useradd() {
    local user=${@: -1} home shell
    while (( $# > 1 )); do
        case $1 in
            --home-dir) home=$2; shift 2 ;;
            --shell) shell=$2; shift 2 ;;
            --system|--user-group|--no-create-home) shift ;;
            *) fail "Unexpected useradd option: $1" ;;
        esac
    done
    printf '%s:!:900:900::%s:%s\n' "$user" "$home" "$shell" > "$FIXTURE/$user"
}
install() {
    local owner group args=() paths=()
    while (( $# )); do
        case $1 in
            -o) owner=$2; shift 2 ;;
            -g) group=$2; shift 2 ;;
            -m) args+=("$1" "$2"); shift 2 ;;
            -d) args+=("$1"); shift ;;
            *) args+=("$1"); paths+=("$1"); shift ;;
        esac
    done
    command install "${args[@]}"
    for path in "${paths[@]}"; do
        printf '%s\t%s\t%s\n' "$owner" "$group" "$path" >> "$FIXTURE/owners"
    done
}
chown() {
    [[ $1 == -hR ]] || fail 'Recursive chown must not follow links'
    find "$3" -print | while IFS= read -r path; do
        printf '%s\t%s\t%s\n' "${2%:*}" "${2#*:}" "$path" >> "$FIXTURE/owners"
    done
}
chgrp() {
    [[ $1 == -hR ]] || fail 'Recursive chgrp must not follow links'
    find "$3" -print | while IFS= read -r path; do
        printf 'root\t%s\t%s\n' "$2" "$path" >> "$FIXTURE/owners"
    done
}
runuser() {
    [[ $1 == -u && $2 == factory-backup && $3 == -- ]] || fail 'Wrong runtime account'
    shift 3
    "$@"
}
source "$ACCOUNT_SCRIPT"
preflight_backup_account
prepare_backup_account
'''
    for host in ("factory-gpu", "factory-console"):
        for already_restored, has_keys in ((False, True), (True, True), (True, False)):
            fixture = root / f"migration-{host}-{already_restored}-{has_keys}"
            fixture.mkdir()
            replica = fixture / ("srv/factory/backups/replica" if host == "factory-gpu"
                                 else "var/backups/factory-replica")
            legacy_ssh = replica / ".ssh"
            legacy_ssh.mkdir(parents=True)
            replica.parent.chmod(0o700)
            legacy_ssh.chmod(0o700)
            old_key = "factory-peer ssh-ed25519 old-trusted-key\n"
            if has_keys:
                (legacy_ssh / "known_hosts").write_text(old_key)
                (legacy_ssh / "known_hosts.old").write_text("obsolete key\n")
            archive = replica / host / "test.db.zst"
            archive.parent.mkdir()
            archive.write_bytes(b"preserve replica data")
            local = fixture / "var/backups/factory-db"
            local_archive = local / host / "test.db.zst"
            local_archive.parent.mkdir(parents=True)
            local_archive.write_bytes(b"preserve local data")
            home = fixture / "var/lib/factory-backup"
            home.mkdir(mode=0o700, parents=True)
            status = home / "status.json"
            status.write_text('{"last_success_ms":123}')
            (home / "backup.lock").touch()
            known = home / "known_hosts"
            new_key = "factory-other ssh-ed25519 new-trusted-key\n"
            if has_keys:
                known.write_text(new_key)
            builtin = fixture / "backup"
            # An already-restored account retains its password state too.
            default_account = f"backup:{'!*' if already_restored else '*'}:34:34:backup:/var/backups:/usr/sbin/nologin\n"
            builtin.write_text(default_account if already_restored else
                               f"backup:!*:34:34:backup:{replica}:/bin/sh\n")
            migration_env = dict(os.environ, FIXTURE=str(fixture), ACCOUNT_SCRIPT=str(HERE / "account.sh"),
                                 BACKUP_CONFIG=str(config), BACKUP_HOST=host,
                                 BACKUP_USER="factory-backup", BACKUP_HOME=str(home),
                                 REPLICA_ROOT=str(replica), LOCAL_ROOT=str(local),
                                 PEER_PUSH_ENABLED="1")
            for attempt in range(2):
                result = subprocess.run(["bash", "-c", account_harness], env=migration_env,
                                        text=True, capture_output=True, timeout=30)
                assert result.returncode == 0, result.stdout + result.stderr
                assert builtin.read_text() == default_account
                account = (fixture / "factory-backup").read_text().split(":")
                assert account[1].startswith("!") and account[5] == str(home) and account[6].strip() == "/bin/sh"
                assert replica.stat().st_mode & 0o777 == 0o700
                assert replica.parent.stat().st_mode & 0o777 == 0o711
                assert home.stat().st_mode & 0o777 == 0o700
                assert known.stat().st_mode & 0o777 == 0o600
                assert known.read_text() == ("".join(sorted([old_key, new_key])) if has_keys else "")
                assert not legacy_ssh.exists() and not (home / "backup.lock").exists()
                assert archive.read_bytes() == b"preserve replica data"
                assert local_archive.read_bytes() == b"preserve local data"
                assert status.read_text() == '{"last_success_ms":123}'
                owners = {}
                for line in (fixture / "owners").read_text().splitlines():
                    owner, group, path = line.split("\t")
                    owners[path] = (owner, group)
                assert owners[str(replica)] == owners[str(archive)] == ("factory-backup", "factory-backup")
                assert owners[str(home)] == ("factory-backup", "factory-backup")
                assert owners[str(local_archive)] == ("root", "factory-backup")
                assert owners[str(replica.parent)] == ("root", "root")
                run("factory-backup.sh", migration_env, "--check-access")
            # Do not silently remove administrator-added SSH keys or trust links.
            legacy_ssh.mkdir()
            key = legacy_ssh / "authorized_keys"
            key.write_text("administrator-added key")
            result = subprocess.run(["bash", "-c", account_harness], env=migration_env,
                                    text=True, capture_output=True, timeout=30)
            assert result.returncode != 0 and "Review unexpected legacy SSH artifact" in result.stderr
            assert key.read_text() == "administrator-added key"
    # Without the peer push the account keeps its home and local tree, but the
    # replica root, legacy .ssh trust files and known_hosts are left alone.
    fixture = root / "migration-no-peer"
    replica = fixture / "srv/factory/backups/replica"
    (replica / ".ssh").mkdir(parents=True)
    (replica / ".ssh" / "known_hosts").write_text("legacy key\n")
    replica.chmod(0o755)
    home = fixture / "var/lib/factory-backup"
    (fixture / "backup").write_text("backup:*:34:34:backup:/var/backups:/usr/sbin/nologin\n")
    no_peer = dict(migration_env, FIXTURE=str(fixture), BACKUP_HOST="factory-gpu", BACKUP_HOME=str(home),
                   REPLICA_ROOT=str(replica), LOCAL_ROOT=str(fixture / "var/backups/factory-db"),
                   PEER_PUSH_ENABLED="0")
    before = {path: path.stat().st_mode for path in [replica, *replica.rglob("*")]}
    result = subprocess.run(["bash", "-c", account_harness], env=no_peer, text=True, capture_output=True, timeout=30)
    assert result.returncode == 0, result.stdout + result.stderr
    assert {path: path.stat().st_mode for path in [replica, *replica.rglob("*")]} == before
    assert (replica / ".ssh" / "known_hosts").read_text() == "legacy key\n"
    assert home.stat().st_mode & 0o777 == 0o700 and not (home / "known_hosts").exists()
    assert str(replica) not in (fixture / "owners").read_text()
    run("factory-backup.sh", no_peer, "--check-access")
    print("PASS: both-node legacy/already-restored migrations are idempotent; accounts, data and host keys preserved; no-peer leaves replica and known_hosts alone")

    # Run the real installer against rewritten absolute paths. Reuse the account
    # stubs above; systemctl is a logging executable stub so child rollback is
    # safe too. PATH holds every system tool except ssh and tailscale, which
    # only a peer-enabled install may require.
    recipient_text = "age1yra5mkqe2xcy6dyygfm367cc93h4h00695zdgdkpt3sf7s8nmatqqvs7em\n"  # public test key
    tools = root / "tools-without-peer"
    tools.mkdir()
    for directory in (Path("/usr/bin"), Path("/bin")):
        for tool in directory.iterdir():
            if tool.name not in ("ssh", "tailscale", "tailscaled") and not (tools / tool.name).exists():
                (tools / tool.name).symlink_to(tool)
    harness = account_harness.split('source "$ACCOUNT_SCRIPT"')[0] + r"""
python3() {
    if [[ ${2:-} == publish ]]; then
        command python3 -c 'import os,runpy,shutil,sys
def chown(path, *, user, group):
    with open(os.environ["FIXTURE"] + "/owners", "a") as out:
        out.write(f"{user}\t{group}\t{path}\n")
shutil.chown = chown
sys.argv = sys.argv[1:]
runpy.run_path(sys.argv[0], run_name="__main__")' "$@"
    else
        command python3 "$@"
    fi
}
export -f id getent usermod useradd install chown chgrp runuser python3
bash "$INSTALL_SCRIPT" ${INSTALL_ARGS:-}
"""
    systemctl_stub = r"""printf '%s\n' "$*" >> "$FIXTURE/systemctl.log"
unit=${*: -1}
state() {
    case $unit in
        factory-backup.service) echo "${FAKE_SERVICE_ACTIVE:-inactive}" ;;
        factory-backup.timer)
            case $(grep -E '^(enable --now|start|stop) factory-backup.timer$' "$FIXTURE/systemctl.log" | tail -n 1) in
                stop*) echo inactive ;;
                '') echo "${FAKE_TIMER_ACTIVE:-inactive}" ;;
                *) echo active ;;
            esac ;;
        *) echo active ;;
    esac
}
case "$1" in
is-active) if [[ $2 == --quiet ]]; then [[ $(state) == active ]]; else state; fi ;;
is-enabled) echo "${FAKE_TIMER_ENABLED:-disabled}" ;;
show) case "$*" in *LoadState*) echo loaded ;; esac ;;
esac"""
    # The real runtime installer is covered by test-offsite-runtime.py.
    runtime_stub = r"""#!/usr/bin/env bash
set -eu
python="$FIXTURE/opt/factory-backup-r2/bin/python"
if [[ ${1:-} == --check ]]; then [[ -x $python ]]; exit; fi
echo install >> "$FIXTURE/runtime.log"
mkdir -p "$(dirname "$python")"
printf '#!/bin/sh\nexit 0\n' > "$python"
chmod 0755 "$python"
"""

    def make_fixture(parent, scenario, host="factory-gpu", credential=True, recipient=True,
                     runtime=True, peer_tools=False, snapshots=False):
        fixture = parent / scenario
        artifact = fixture / "artifact"
        artifact.mkdir(parents=True)
        for source in HERE.iterdir():
            if source.suffix in (".sh", ".py", ".conf", ".service", ".timer", ".txt"):
                text = source.read_text()
                if source.name != "rollback-backup-config.sh":
                    for prefix in ("/var/", "/etc/", "/usr/local/", "/srv/", "/run/", "/opt/", "/root/"):
                        text = text.replace(prefix, str(fixture) + prefix)
                if source.name == "install-backup.sh":
                    text = text.replace('[[ $EUID -eq 0 ]]', '[[ $EUID -ne 0 ]]')
                (artifact / source.name).write_text(text)
        (artifact / "install-offsite-runtime.sh").write_text(runtime_stub)
        (fixture / "run/systemd/system").mkdir(parents=True)
        (fixture / "etc/systemd/system").mkdir(parents=True)
        databases = ("srv/factory/meter/meter.db", "var/lib/factory-api/requests.db",
                     "var/lib/factory-api/pricing.db", "var/lib/factory-ups-control/audit.db",
                     "var/lib/atuin/atuin.db", "var/lib/factory-api/ci.db",
                     "var/lib/factory-api/history.db")
        for path in databases:
            if scenario == "missing-optional" and path in ("var/lib/atuin/atuin.db", "var/lib/factory-api/ci.db",
                                                           "var/lib/factory-api/history.db"):
                continue
            db = fixture / path
            db.parent.mkdir(parents=True, exist_ok=True)
            db.touch()
        if snapshots:
            # A verified copy per DB, as the stubbed `systemctl start` would leave.
            sample = fixture / "sample.db"
            with contextlib.closing(sqlite3.connect(sample)) as db:
                db.execute("CREATE TABLE sample(value INTEGER)")
                db.commit()
            name = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%S.000000000Z.db.zst")
            # The retired relay-pull archive stays on disk; nothing checks or needs its DB.
            for db in ("meter", "requests", "pricing", "ups-control", "atuin", "ci", "history", "relay-pull"):
                directory = fixture / "var/backups/factory-db/factory-gpu" / db
                directory.mkdir(parents=True)
                subprocess.run(["zstd", "-q", str(sample), "-o", str(directory / name)], check=True)
                (directory / (name + ".sha256")).write_text(
                    f"{hashlib.sha256((directory / name).read_bytes()).hexdigest()}  {name}\n")
            sample.unlink()
        home = fixture / "var/lib/factory-backup"
        home.mkdir(mode=0o700, parents=True)
        status = home / "status.json"
        status.write_text('{"meter":{"error":"current status"}}\n')
        status.chmod(0o600)
        if credential:
            credstore = fixture / "etc/credstore"
            credstore.mkdir(mode=0o700, parents=True)
            (credstore / "factory-r2").write_text(
                '{"access_key_id": "test-id", "secret_access_key": "test-secret-must-not-leak"}')
            (credstore / "factory-r2").chmod(0o600)
        if recipient:
            (fixture / "etc/factory-backup").mkdir(parents=True, exist_ok=True)
            (fixture / "etc/factory-backup/age-recipient.txt").write_text(recipient_text)
        if runtime:
            python = fixture / "opt/factory-backup-r2/bin/python"
            python.parent.mkdir(parents=True)
            python.write_text("#!/bin/sh\nexit 0\n")
            python.chmod(0o755)
        if scenario != "missing-group":
            (fixture / "factory-api").touch()
        bin_dir = fixture / "bin"
        bin_dir.mkdir()
        stubs = {"hostname": 'echo "$FAKE_HOST"', "systemctl": systemctl_stub}
        if peer_tools:
            stubs["tailscale"] = "exit 0"
            stubs["ssh"] = 'printf "%s\\n" "$*" >> "$FIXTURE/ssh.log"'
        for name, body in stubs.items():
            script = bin_dir / name
            script.write_text("#!/usr/bin/env bash\n" + body + "\n")
            script.chmod(0o755)
        env = dict(os.environ, FIXTURE=str(fixture), BACKUP_TEST_ROOT=str(fixture), FAKE_HOST=host,
                   INSTALL_SCRIPT=str(artifact / "install-backup.sh"), PATH=f"{bin_dir}:{tools}")
        return fixture, artifact, env

    def install(env, args, success=True):
        result = subprocess.run(["bash", "-c", harness], env=dict(env, INSTALL_ARGS=args),
                                capture_output=True, text=True, timeout=60)
        output = result.stdout + result.stderr
        assert (result.returncode == 0) == success, output
        assert "test-secret-must-not-leak" not in output
        return output

    def tree(path):
        return {str(entry.relative_to(path)): (entry.lstat().st_mode,
                os.readlink(entry) if entry.is_symlink() else
                entry.read_bytes() if entry.is_file() else None)
                for entry in sorted(path.rglob("*")) if entry.name != "systemctl.log"}

    def systemctl_calls(fixture):
        log = fixture / "systemctl.log"
        return log.read_text().splitlines() if log.exists() else []

    def read_only(calls):
        return all(call.split()[0] in ("show", "is-enabled", "is-active") for call in calls)

    with tempfile.TemporaryDirectory(prefix="backup-installer-") as install_temp:
        for scenario in ("new", "existing", "missing-group", "console", "symlink", "missing-optional", "r2-enabled"):
            host = "factory-console" if scenario == "console" else "factory-gpu"
            fixture, artifact, env = make_fixture(Path(install_temp), scenario, host=host,
                                                  peer_tools=scenario == "console")
            home = fixture / "var/lib/factory-backup"
            status = home / "status.json"
            r2_config = fixture / "etc/factory-backup/r2.conf"
            operator_python = fixture / "operator/python"
            r2_contents = f'R2_ENABLED=1\nR2_BUCKET=preserved-bucket\nR2_PYTHON={operator_python}\n'
            if scenario == "r2-enabled":
                operator_python.parent.mkdir()
                operator_python.write_text("#!/bin/sh\n")
                operator_python.chmod(0o755)
                r2_config.write_text(r2_contents)
                r2_config.chmod(0o644)
            published = fixture / "var/lib/factory-backup-status/status.json"
            if scenario == "existing":
                published.parent.mkdir()
                (published.parent / "keep").write_text("administrator file")
            if scenario == "symlink":
                target = fixture / "symlink-target"
                target.mkdir()
                published.parent.symlink_to(target, target_is_directory=True)
            snapshots = []
            for attempt in range(2 if scenario in ("new", "existing", "r2-enabled") else 1):
                if scenario == "symlink":
                    output = install(env, "--prepare-only", success=False)
                    assert "Refusing symlink destination" in output, output
                    assert not list(target.iterdir())
                    break
                output = install(env, "--prepare-only")
                snapshot = max((fixture / "var/backups").glob("backup-config.*"), key=lambda p: p.stat().st_mtime_ns)
                snapshots.append(snapshot)
                enabled = scenario not in ("missing-group", "console")
                assert published.exists() == enabled
                assert (snapshot / "published-status.created").exists() == (scenario in ("new", "missing-optional", "r2-enabled") and attempt == 0)
                if enabled:
                    assert published.read_bytes() == status.read_bytes()
                    assert published.stat().st_mode & 0o777 == 0o640
                    assert published.parent.stat().st_mode & 0o777 == 0o750
                    assert f"root\tfactory-api\t{published.parent}\n" in (fixture / "owners").read_text()
                if scenario == "missing-group":
                    assert "factory-api group is missing" in output
                if scenario == "missing-optional":
                    assert "Skipping atuin: database not created yet" in output
                    assert "Skipping ci: database not created yet" in output
                    assert "Skipping history: database not created yet" in output
                if scenario == "r2-enabled":
                    assert r2_config.read_text() == r2_contents
                    assert r2_config.stat().st_mode & 0o777 == 0o644
                    configured = subprocess.run(
                        ["bash", "-c", 'source "$1"; printf "%s\\n" "$R2_ENABLED" "$R2_BUCKET" "$R2_PYTHON"',
                         "bash", str(fixture / "etc/factory-backup/nodes.conf")],
                        env=dict(env, R2_ENABLED="0", R2_BUCKET="", R2_PYTHON="python3"),
                        capture_output=True, text=True, check=True, timeout=10)
                    assert configured.stdout == f'1\npreserved-bucket\n{operator_python}\n', configured.stdout
                unit = (fixture / "etc/systemd/system/factory-backup.service").read_text()
                if scenario == "console":
                    # The receiver keeps its replica tree, known_hosts and tailscaled ordering.
                    assert (fixture / "var/backups/factory-replica").stat().st_mode & 0o777 == 0o700
                    assert (home / "known_hosts").exists()
                    assert "After=network-online.target tailscaled.service\n" in unit
                    assert "is-active --quiet tailscaled.service" in systemctl_calls(fixture)
                else:
                    # factory-gpu defaults: no ssh/tailscale on PATH, no replica, no known_hosts.
                    assert not (fixture / "srv/factory/backups").exists()
                    assert not (home / "known_hosts").exists()
                    assert "After=network-online.target\n" in unit and "target tailscaled.service" not in unit
                    assert not any("tailscaled" in call for call in systemctl_calls(fixture))
                assert not any(call.startswith("disable") for call in systemctl_calls(fixture))
                assert home.stat().st_mode & 0o777 == 0o700
                assert status.stat().st_mode & 0o777 == 0o600
            if scenario == "symlink":
                continue
            for snapshot in reversed(snapshots):
                run("rollback-backup-config.sh", env, str(snapshot))
            if scenario == "r2-enabled":
                assert r2_config.read_text() == r2_contents
            assert published.parent.exists() == (scenario == "existing")
            if scenario == "existing":
                assert (published.parent / "keep").read_text() == "administrator file"
            assert status.read_text() == '{"meter":{"error":"current status"}}\n'
            assert home.stat().st_mode & 0o777 == 0o700
        print("PASS: installer publishes immediately, permits absent Atuin, ci.db and history.db, reruns safely, preserves enabled r2.conf, skips missing groups, refuses symlinks; gpu needs no ssh/tailscale/replica/known_hosts; console stays a receiver; rollback preserves r2.conf and removes only newly created directory")

        # --check-only is read-only, including with an active timer and a failed service.
        fixture, artifact, env = make_fixture(Path(install_temp), "check-only")
        before = tree(fixture)
        output = install(dict(env, FAKE_TIMER_ACTIVE="active", FAKE_SERVICE_ACTIVE="failed"), "--check-only")
        assert "Preflight passed; nothing was changed." in output, output
        assert "R2=on (factory-sqlite-backups at https://25c7d5cf9a2dbcd9238a95f54cfeedff.r2.cloudflarestorage.com" in output
        assert "peer=off" in output and "will reset-failed: factory-backup.service" in output
        assert tree(fixture) == before and read_only(systemctl_calls(fixture))

        # Missing runtime, credential and recipient: one fix line each, nothing changed.
        fixture, artifact, env = make_fixture(Path(install_temp), "check-missing",
                                              credential=False, recipient=False, runtime=False)
        before = tree(fixture)
        env = dict(env, FAKE_TIMER_ACTIVE="active", FAKE_TIMER_ENABLED="enabled")
        output = install(env, "--check-only", success=False)
        assert "Preflight found 3 problem(s); nothing was changed:" in output, output
        assert (f"runtime: {fixture}/opt/factory-backup-r2 is missing or does not match offsite-requirements.txt"
                f" (boto3==1.43.118, pyrage==1.4.0); fix: sudo bash {artifact}/install-offsite-runtime.sh\n") in output, output
        assert f"credential: {fixture}/etc/credstore/factory-r2 is missing; fix: sudo bash {artifact}/set-r2-credential.sh\n" in output
        assert (f"recipient: {fixture}/etc/factory-backup/age-recipient.txt is missing;"
                f" fix: sudo bash {artifact}/init-offsite-keys.sh\n") in output
        # A real install with the same gaps stops before touching the timer; it
        # would install the runtime itself, so only two problems remain.
        output = install(env, "", success=False)
        assert "Preflight found 2 problem(s)" in output, output
        assert tree(fixture) == before and read_only(systemctl_calls(fixture))

        # Wrong mode, malformed JSON, invalid recipient and an endpoint override.
        fixture, artifact, env = make_fixture(Path(install_temp), "check-bad")
        credential = fixture / "etc/credstore/factory-r2"
        credential.write_text('{"access_key_id": "test-secret-must-not-leak"}')
        credential.chmod(0o644)
        (fixture / "etc/factory-backup/age-recipient.txt").write_text(recipient_text.replace("q", "p", 1))
        (fixture / "etc/factory-backup/r2.conf").write_text("R2_ENDPOINT=https://example.com\n")
        output = install(env, "--check-only", success=False)
        assert "Preflight found 4 problem(s)" in output, output
        assert f"fix: sudo chown root:root {credential} && sudo chmod 0600 {credential}\n" in output
        assert ("is not JSON with non-empty access_key_id and secret_access_key strings;"
                f" fix: sudo bash {artifact}/set-r2-credential.sh --replace\n") in output
        assert "is not one age X25519 recipient (age1...)" in output
        assert "endpoint: R2_ENDPOINT='https://example.com' is not https://<32-hex account id>.r2.cloudflarestorage.com" in output
        print("PASS: --check-only changes nothing, names each missing or invalid runtime/credential/recipient/endpoint with a one-line fix and never prints credential values; a failing install leaves the timer alone")

        # Full install over a failed service and an unlinked timer (left by an earlier
        # failed install): reset-failed, install the runtime, back up, then enable --now.
        fixture, artifact, env = make_fixture(Path(install_temp), "full", runtime=False, snapshots=True)
        output = install(dict(env, FAKE_SERVICE_ACTIVE="failed"), "")
        assert "Immediate backup and local restore-check passed; factory-backup.timer is enabled and started." in output, output
        assert output.count("integrity_check=ok") == 7
        assert (fixture / "runtime.log").read_text() == "install\n"
        writes = [call for call in systemctl_calls(fixture)
                  if call.split()[0] not in ("show", "is-enabled", "is-active", "list-timers")]
        assert writes == ["reset-failed factory-backup.service", "stop factory-backup.timer", "stop factory-backup.service",
                          "daemon-reload", "start factory-backup.service", "enable --now factory-backup.timer"], writes
        snapshot = max((fixture / "var/backups").glob("backup-config.*"))
        assert (snapshot / "factory-backup.service.active").read_text() == "failed\n"
        run("rollback-backup-config.sh", env, str(snapshot))
        print("PASS: full install resets a failed unit, installs the runtime, runs the backup and restore-check, then enables and starts the timer; its snapshot rolls back")

        # Peer explicitly enabled: ssh and tailscale become required, then used.
        fixture, artifact, env = make_fixture(Path(install_temp), "peer", snapshots=True)
        (fixture / "etc/factory-backup/r2.conf").write_text("PEER_PUSH_ENABLED=1\n")
        output = install(env, "--check-only", success=False)
        assert "Missing command ssh; fix: sudo apt-get install -y sqlite3 zstd rsync python3 python3-venv openssh-client\n" in output, output
        assert "Missing command tailscale" in output
        fixture, artifact, env = make_fixture(Path(install_temp), "peer-tools", snapshots=True, peer_tools=True)
        (fixture / "etc/factory-backup/r2.conf").write_text("PEER_PUSH_ENABLED=1\n")
        output = install(env, "")
        assert "peer=on (factory-console)" in output, output
        assert "After=network-online.target tailscaled.service\n" in (fixture / "etc/systemd/system/factory-backup.service").read_text()
        assert "factory-backup@factory-console test -x" in (fixture / "ssh.log").read_text()
        assert (fixture / "var/lib/factory-backup/known_hosts").exists()
        print("PASS: PEER_PUSH_ENABLED=1 requires ssh/tailscale, prepares known_hosts and the replica, orders after tailscaled and checks the peer")

    # The credential helper reads hidden prompts from stdin and never overwrites.
    with tempfile.TemporaryDirectory(prefix="backup-credential-") as credential_temp:
        fixture = Path(credential_temp)
        helper = fixture / "set-r2-credential.sh"
        helper.write_text((HERE / "set-r2-credential.sh").read_text()
                          .replace("/etc/credstore", str(fixture) + "/etc/credstore")
                          .replace('[[ $EUID -eq 0 ]]', '[[ $EUID -ne 0 ]]'))
        (fixture / "offsite.py").write_bytes((HERE / "offsite.py").read_bytes())
        stubs = fixture / "bin"
        stubs.mkdir()
        (stubs / "chown").write_text("#!/bin/sh\nexit 0\n")
        (stubs / "install").write_text('#!/usr/bin/env bash\nargs=()\nwhile (($#)); do case $1 in -o|-g) shift 2 ;; *) args+=("$1"); shift ;; esac; done\nexec /usr/bin/install "${args[@]}"\n')
        for stub in stubs.iterdir():
            stub.chmod(0o755)
        helper_env = dict(os.environ, PATH=f"{stubs}:{os.environ['PATH']}")
        access, secret = "0123456789abcdef" * 2, "fedcba9876543210" * 4

        def credential_helper(stdin, *args, success=True):
            result = subprocess.run(["bash", str(helper), *args], input=stdin, env=helper_env,
                                    capture_output=True, text=True, timeout=30)
            output = result.stdout + result.stderr
            assert (result.returncode == 0) == success, output
            assert access not in output and secret not in output
            return output

        stored = fixture / "etc/credstore/factory-r2"
        output = credential_helper(f"{access}\n{secret}\n")
        assert "Warning" not in output, output
        assert json.loads(stored.read_text()) == {"access_key_id": access, "secret_access_key": secret}
        assert stored.stat().st_mode & 0o777 == 0o600 and stored.parent.stat().st_mode & 0o777 == 0o700
        assert "already exists; nothing changed" in credential_helper("other\nvalues\n")
        assert json.loads(stored.read_text())["access_key_id"] == access
        assert "without spaces; nothing was written" in credential_helper("\n\n", "--replace", success=False)
        assert json.loads(stored.read_text())["access_key_id"] == access
        output = credential_helper(f"  {access}  \nnot-hex\n", "--replace")
        assert "secret access keys are 64 lowercase hex" in output
        assert json.loads(stored.read_text()) == {"access_key_id": access, "secret_access_key": "not-hex"}
        assert sorted(p.name for p in stored.parent.iterdir()) == ["factory-r2"]
    print("PASS: set-r2-credential.sh stores 0600 JSON from hidden stdin prompts, never echoes values, refuses empty input and overwrites only with --replace")
