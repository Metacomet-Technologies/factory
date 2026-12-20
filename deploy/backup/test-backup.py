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
        for host, names in (("factory-gpu", ["meter", "requests", "pricing", "ups-control", "atuin", "relay-pull"]),):
            peer = "factory-console" if host == "factory-gpu" else "factory-gpu"
            env = dict(os.environ, BACKUP_HOST=host, BACKUP_TRANSPORT="local",
                       LOCAL_ROOT=str(root / "local"),
                       REPLICA_ROOT=str(root / host / "replica"),
                       PEER_REPLICA_ROOT=str(root / peer / "replica"),
                       BACKUP_USER="users",
                       PUBLISHED_STATUS="",
                       # Peer push explicitly on; R2 is covered by test-offsite.py.
                       PEER_PUSH_ENABLED="1", R2_ENABLED="0",
                       STATUS_FILE=str(root / host / "status" / "status.json"))
            env["BACKUP_CONFIG"] = str(config)
            # relay-pull media: one real file, plus a symlink out of the tree and an
            # in-progress download that the mirror must both skip.
            media = root / "relay-media"
            (media / "telegram" / "1").mkdir(parents=True)
            photo = media / "telegram" / "1" / "AgAD.jpg"
            photo.write_bytes(b"jpeg bytes")
            photo.chmod(0o600)
            (media / "telegram" / "1" / ".AgAD.jpg.n.partial").write_bytes(b"half")
            (root / "outside-secret").write_text("never mirrored")
            (media / "escape").symlink_to(root / "outside-secret")
            env["RELAY_PULL_MEDIA"] = str(media)
            environments[host] = env
            for name in names:
                db = root / f"{name}.db"
                env[f"{name.upper().replace('-', '_')}_DB"] = str(db)
                ready = threading.Event()
                thread = threading.Thread(target=writer, args=(db, stop, ready))
                thread.start()
                threads.append(thread)
                assert ready.wait(5)
                if name == "relay-pull":
                    with contextlib.closing(sqlite3.connect(db, timeout=30)) as conn, conn:
                        conn.execute("CREATE TABLE media(key TEXT, path TEXT, size INTEGER, sha256 TEXT)")
                        conn.execute("INSERT INTO media VALUES(?,?,?,?)",
                                     ("telegram/1/AgAD.jpg", "telegram/1/AgAD.jpg", 10,
                                      hashlib.sha256(b"jpeg bytes").hexdigest()))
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
                    assert grp.getgrgid(latest.stat().st_gid).gr_name == "users"
                    assert grp.getgrgid(latest_checksum.stat().st_gid).gr_name == "users"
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
                if name == "relay-pull":
                    for tree in (root / "local" / host, root / peer / "replica" / host):
                        mirrored = tree / name / "media"
                        assert (mirrored / "telegram/1/AgAD.jpg").read_bytes() == b"jpeg bytes"
                        assert (mirrored / "telegram/1/AgAD.jpg").stat().st_mode & 0o777 == 0o640
                        assert sorted(p.name for p in mirrored.rglob("*")) == ["1", "AgAD.jpg", "telegram"]
                entry = status[name]
                assert entry["last_success_ms"] >= entry["last_attempt_ms"] > 0
                assert entry["integrity"] == "ok" and "pushed_to_peer" not in entry
                assert entry["error"] is None and entry["size_bytes"] > 0
            assert status["peer"]["state"] == "ok" and status["peer"]["error"] is None
            assert status["peer"]["recovery_point_ms"] <= status["peer"]["last_success_ms"]
            assert "r2" not in status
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
        assert grp.getgrgid(fresh_directory.stat().st_gid).gr_name == "users"
        run("factory-backup.sh", ssh_snapshot, "--snapshot", "relay-pull", ssh_snapshot["RELAY_PULL_DB"])
        ssh_media = Path(ssh_snapshot["LOCAL_ROOT"]) / "factory-gpu" / "relay-pull" / "media"
        for path in [ssh_media, *ssh_media.rglob("*")]:
            assert grp.getgrgid(path.stat().st_gid).gr_name == "users", path
        print("PASS: six live WAL snapshots including Atuin and relay-pull, integrity, zstd, checksum, local/replica retention; relay-pull media mirrored to both trees without symlinks or partials")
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
    print("PASS: empty-origin console succeeds without SSH/push/prune; retired archives preserved")

    assert not list(root.glob("*.db-wal")) and not list(root.glob("*.db-shm"))
    live_files = {path: hashlib.sha256(path.read_bytes()).digest() for path in root.glob("*.db*")}
    for env in environments.values():
        output = run("restore-check.sh", env, "all")
        assert output.count("integrity_check=ok") == 6, output
        assert output.count('odd"table: 3 rows') == 6, output
        assert "media mirror: 1 files match" in output, output
    assert all(hashlib.sha256(path.read_bytes()).digest() == digest for path, digest in live_files.items())
    mirrored = root / "local" / "factory-gpu" / "relay-pull" / "media" / "telegram/1/AgAD.jpg"
    mirrored.write_bytes(b"jpeg byteZ")
    gpu_env = environments["factory-gpu"]
    assert "media file differs" in run("restore-check.sh", gpu_env, "local", success=False)
    mirrored.unlink()
    assert "media file missing" in run("restore-check.sh", gpu_env, "local", success=False)
    mirrored.write_bytes(b"jpeg bytes")
    print("PASS: restore-check reports every table, verifies the relay-pull media mirror, and never changes live databases")

    # Before activation, Atuin has neither a live DB nor an archive tree.
    with tempfile.TemporaryDirectory(prefix="backup-before-atuin-") as missing_temp:
        missing = Path(missing_temp)
        pending = dict(gpu, ATUIN_DB=str(missing / "not-created.db"),
                       LOCAL_ROOT=str(missing / "local"),
                       PEER_REPLICA_ROOT=str(missing / "replica"),
                       STATUS_FILE=str(missing / "status.json"))
        names = ("meter", "requests", "pricing", "ups-control", "relay-pull")
        for tree in (missing / "local" / "factory-gpu", missing / "replica" / "factory-gpu"):
            for name in names:
                seed(tree / name)
        output = run("factory-backup.sh", pending)
        assert "Skipping atuin" in output, output
        assert not Path(pending["ATUIN_DB"]).exists()
        status = json.loads(Path(pending["STATUS_FILE"]).read_text())
        assert set(status) == set(names) | {"peer"}
        assert all(value["error"] is None for value in status.values())
        receiver = dict(console, REPLICA_ROOT=pending["PEER_REPLICA_ROOT"])
        # Re-seed expired replicas: receiver retention must not stall on Atuin.
        for name in names:
            seed(missing / "replica" / "factory-gpu" / name)
        run("factory-backup.sh", receiver, "--prune-replica")
        for tree in (missing / "local" / "factory-gpu", missing / "replica" / "factory-gpu"):
            assert not (tree / "atuin").exists()
            for name in names:
                assert len(list((tree / name).glob("*.db.zst"))) == len(expected_days)
        assert run("restore-check.sh", pending, "local").count("integrity_check=ok") == 5
        assert run("restore-check.sh", receiver, "replica").count("integrity_check=ok") == 5
        corrupt = missing / "corrupt-atuin.db"
        corrupt.write_text("not sqlite")
        run("factory-backup.sh", dict(pending, ATUIN_DB=str(corrupt)), success=False)
        # Activation is picked up on the next backup without changing config.
        pending["ATUIN_DB"] = gpu["ATUIN_DB"]
        run("factory-backup.sh", pending)
        assert run("restore-check.sh", pending, "local").count("integrity_check=ok") == 6
        assert run("restore-check.sh", receiver, "replica").count("integrity_check=ok") == 6
    print("PASS: absent Atuin is logged and skipped; other backups and both retention paths continue; activation resumes automatically")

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
    for name in ("meter", "requests", "pricing", "ups-control", "atuin", "relay-pull"):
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
        assert set(status) == {"meter", "requests", "pricing", "ups-control", "atuin", "relay-pull"}
        assert all(value["error"] is None and value["integrity"] == "ok" for value in status.values())
        assert run("restore-check.sh", solo, "local").count("integrity_check=ok") == 6
        output = run("restore-check.sh", solo, "all")
        assert output.count("integrity_check=ok") == 6 and "Peer replication disabled" in output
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
                                 REPLICA_ROOT=str(replica), LOCAL_ROOT=str(local))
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
    print("PASS: both-node legacy/already-restored migrations are idempotent; accounts, data and host keys preserved")

    # Run the real installer against rewritten absolute paths. Reuse the account
    # stubs above; systemctl is an executable stub so child rollback is safe too.
    with tempfile.TemporaryDirectory(prefix="backup-installer-") as install_temp:
        for scenario in ("new", "existing", "missing-group", "console", "symlink", "missing-atuin", "r2-enabled"):
            fixture = Path(install_temp) / scenario
            artifact = fixture / "artifact"
            artifact.mkdir(parents=True)
            for source in HERE.iterdir():
                if source.suffix in (".sh", ".py", ".conf", ".service", ".timer"):
                    text = source.read_text()
                    if source.name != "rollback-backup-config.sh":
                        for prefix in ("/var/", "/etc/", "/usr/local/", "/srv/", "/run/"):
                            text = text.replace(prefix, str(fixture) + prefix)
                    if source.name == "install-backup.sh":
                        text = text.replace('[[ $EUID -eq 0 ]]', '[[ $EUID -ne 0 ]]')
                    (artifact / source.name).write_text(text)
            (fixture / "run/systemd/system").mkdir(parents=True)
            (fixture / "etc/systemd/system").mkdir(parents=True)
            for path in ("srv/factory/meter/meter.db", "var/lib/factory-api/requests.db",
                         "var/lib/factory-api/pricing.db", "var/lib/factory-ups-control/audit.db",
                         "var/lib/atuin/atuin.db", "var/lib/factory-relay-pull/relay-pull.db"):
                if scenario == "missing-atuin" and path == "var/lib/atuin/atuin.db":
                    continue
                db = fixture / path
                db.parent.mkdir(parents=True, exist_ok=True)
                db.touch()
            home = fixture / "var/lib/factory-backup"
            home.mkdir(mode=0o700)
            status = home / "status.json"
            status.write_text('{"meter":{"error":"current status"}}\n')
            status.chmod(0o600)
            r2_config = fixture / "etc/factory-backup/r2.conf"
            r2_contents = 'R2_ENABLED=1\nR2_BUCKET=preserved-bucket\nR2_PYTHON=/operator/runtime/bin/python\n'
            if scenario == "r2-enabled":
                r2_config.parent.mkdir(parents=True)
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
            if scenario != "missing-group":
                (fixture / "factory-api").touch()
            bin_dir = fixture / "bin"
            bin_dir.mkdir()
            for name, body in {
                "hostname": 'echo "$FAKE_HOST"',
                "tailscale": "exit 0",
                "systemctl": '''case "$1" in
is-active) if [[ ${2:-} == --quiet ]]; then exit 0; else echo inactive; fi ;;
is-enabled) echo disabled ;;
show) case "$*" in *LoadState*) echo loaded ;; esac ;;
esac''',
            }.items():
                script = bin_dir / name
                script.write_text("#!/usr/bin/env bash\n" + body + "\n")
                script.chmod(0o755)
            env = dict(os.environ, FIXTURE=str(fixture), BACKUP_TEST_ROOT=str(fixture),
                       FAKE_HOST="factory-console" if scenario == "console" else "factory-gpu",
                       INSTALL_SCRIPT=str(artifact / "install-backup.sh"),
                       PATH=f"{bin_dir}:/usr/bin:/bin")
            harness = account_harness.split('source "$ACCOUNT_SCRIPT"')[0] + r'''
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
bash "$INSTALL_SCRIPT" --prepare-only
'''
            snapshots = []
            for attempt in range(2 if scenario in ("new", "existing", "r2-enabled") else 1):
                result = subprocess.run(["bash", "-c", harness], env=env,
                                        capture_output=True, text=True, timeout=30)
                output = result.stdout + result.stderr
                if scenario == "symlink":
                    assert result.returncode != 0 and "Refusing symlink destination" in output, output
                    assert not list(target.iterdir())
                    break
                assert result.returncode == 0, output
                snapshot = max((fixture / "var/backups").glob("backup-config.*"), key=lambda p: p.stat().st_mtime_ns)
                snapshots.append(snapshot)
                enabled = scenario not in ("missing-group", "console")
                assert published.exists() == enabled
                assert (snapshot / "published-status.created").exists() == (scenario in ("new", "missing-atuin", "r2-enabled") and attempt == 0)
                if enabled:
                    assert published.read_bytes() == status.read_bytes()
                    assert published.stat().st_mode & 0o777 == 0o640
                    assert published.parent.stat().st_mode & 0o777 == 0o750
                    assert f"root\tfactory-api\t{published.parent}\n" in (fixture / "owners").read_text()
                if scenario == "missing-group":
                    assert "factory-api group is missing" in output
                if scenario == "missing-atuin":
                    assert "Skipping atuin: database not created yet" in output
                if scenario == "r2-enabled":
                    assert r2_config.read_text() == r2_contents
                    assert r2_config.stat().st_mode & 0o777 == 0o644
                    configured = subprocess.run(
                        ["bash", "-c", 'source "$1"; printf "%s\\n" "$R2_ENABLED" "$R2_BUCKET" "$R2_PYTHON"',
                         "bash", str(fixture / "etc/factory-backup/nodes.conf")],
                        env=dict(env, R2_ENABLED="0", R2_BUCKET="", R2_PYTHON="python3"),
                        capture_output=True, text=True, check=True, timeout=10)
                    assert configured.stdout == '1\npreserved-bucket\n/operator/runtime/bin/python\n', configured.stdout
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
    print("PASS: installer publishes immediately, permits absent Atuin, reruns safely, preserves enabled r2.conf, skips missing groups/console, refuses symlinks; rollback preserves r2.conf and removes only newly created directory")
