#!/usr/bin/env python3
"""Real installed files, fake systemd: config update, failure and rollback."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("config", Path(__file__).with_name("update-config.py"))
config = importlib.util.module_from_spec(spec)
spec.loader.exec_module(config)


class UpdateTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        config.ROOT = Path(self.temp.name)
        self.calls = []
        self.fail_probe = False

        def command(*args):
            self.calls.append(args)
            if self.fail_probe and args[0] == "runuser":
                raise RuntimeError("access probe failed")
            if "LoadState" in args:
                return "loaded"
            if "ActiveState" in args:
                return "active" if args[2].endswith(".timer") or args[2] == "factory-api.service" else "inactive"
            return ""
        config.command = command

    def write(self, path, body):
        path = config.ROOT / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)
        return path

    def bootstrap_backup(self):
        self.write("etc/systemd/system/factory-backup.service", "[Unit]\nAfter=network-online.target tailscaled.service\n")
        self.write("etc/systemd/system/factory-backup.timer", "[Timer]\nOnCalendar=*-*-* 03:19:00\n")
        for name in ("factory-backup.sh", "restore-check.sh", "backup-state.py", "offsite.py"):
            self.write(f"usr/local/lib/factory-backup/{name}", f"old {name}")
        self.write("etc/factory-backup/nodes.conf", "old nodes.conf\n")
        self.write("etc/factory-backup/r2.conf", "R2_ENABLED=1\n")
        self.write("var/lib/factory-backup/private.db", "database must survive\n")

    def test_backup_updates_shipped_files_and_nodes_conf_preserves_r2_conf_and_never_runs_backup(self):
        self.bootstrap_backup()
        config.update("backup")
        root = config.ROOT
        self.assertEqual((root / "usr/local/lib/factory-backup/factory-backup.sh").read_bytes(),
                         (config.REPO / "deploy/backup/factory-backup.sh").read_bytes())
        self.assertIn("03:19:00", (root / "etc/systemd/system/factory-backup.timer").read_text())
        self.assertIn("tailscaled.service", (root / "etc/systemd/system/factory-backup.service").read_text())
        # A retired DB must leave the installed list, or the nightly backup fails on it.
        self.assertEqual((root / "etc/factory-backup/nodes.conf").read_bytes(),
                         (config.REPO / "deploy/backup/nodes.conf").read_bytes())
        self.assertEqual((root / "etc/factory-backup/r2.conf").read_text(), "R2_ENABLED=1\n")
        self.assertEqual((root / "var/lib/factory-backup/private.db").read_text(), "database must survive\n")
        self.assertFalse(any(c[:3] in (("systemctl", "start", "factory-backup.service"),
                                       ("systemctl", "restart", "factory-backup.service")) for c in self.calls))
        snapshot = next((root / "var/backups/factory-config").iterdir())
        config.restore(snapshot)
        self.assertEqual((root / "usr/local/lib/factory-backup/factory-backup.sh").read_text(), "old factory-backup.sh")
        self.assertEqual((root / "etc/factory-backup/nodes.conf").read_text(), "old nodes.conf\n")

    def test_probe_failure_restores_all_files_and_timer(self):
        self.bootstrap_backup()
        before = {p: p.read_bytes() for p in config.ROOT.rglob("*") if p.is_file()}
        self.fail_probe = True
        with self.assertRaisesRegex(RuntimeError, "access probe failed"):
            config.update("backup")
        self.assertEqual(before, {p: p.read_bytes() for p in before})
        self.assertIn(("systemctl", "restart", "factory-backup.timer"), self.calls)

    def test_devices_updates_helpers_and_units_and_runs_each_once(self):
        for kind in config.DEVICE_HELPERS:
            self.write(f"usr/local/lib/factory-devices/{kind}-snapshot.py", "old")
            for suffix in ("service", "timer"):
                self.write(f"etc/systemd/system/factory-devices-{kind}.{suffix}", "old")
        self.write("var/lib/factory-devices/kvm.json", "published\n")
        config.update("devices")
        root = config.ROOT
        for path in ("usr/local/lib/factory-devices/kvm-snapshot.py", "etc/systemd/system/factory-devices-kvm.timer"):
            self.assertEqual((root / path).read_bytes(),
                             (config.REPO / "deploy/devices" / Path(path).name).read_bytes())
        # Published snapshots are state, not code.
        self.assertEqual((root / "var/lib/factory-devices/kvm.json").read_text(), "published\n")
        for kind in ("smart", "maintenance", "kvm"):
            self.assertIn(("systemctl", "stop", f"factory-devices-{kind}.timer"), self.calls)
            self.assertIn(("systemctl", "restart", f"factory-devices-{kind}.timer"), self.calls)
            self.assertIn(("systemctl", "start", f"factory-devices-{kind}.service"), self.calls)
        # A running oneshot never blocks the update: only timers are checked and stopped.
        self.assertFalse(any(c[1:3] == ("stop", "factory-devices-kvm.service") for c in self.calls))
        snapshot = next((root / "var/backups/factory-config").iterdir())
        config.restore(snapshot)
        self.assertEqual((root / "usr/local/lib/factory-devices/kvm-snapshot.py").read_text(), "old")

    def test_devices_installs_the_ci_collector_on_first_update_and_rollback_removes_it(self):
        for kind in config.DEVICE_HELPERS:
            self.write(f"usr/local/lib/factory-devices/{kind}-snapshot.py", "old")
            for suffix in ("service", "timer"):
                self.write(f"etc/systemd/system/factory-devices-{kind}.{suffix}", "old")
        base = self.calls

        def command(*args):
            base.append(args)
            if "LoadState" in args:
                return "not-found" if args[2] == "factory-ci.timer" else "loaded"
            if "ActiveState" in args:
                return "active"
            if args[:2] == ("systemctl", "start") and args[2] == "factory-ci.service":
                raise config.subprocess.CalledProcessError(1, args)
            return ""
        config.command = command
        config.update("devices")
        root = config.ROOT
        collector = root / "usr/local/lib/factory-devices/ci-snapshot.py"
        self.assertEqual(collector.read_bytes(), (config.REPO / "deploy/devices/ci-snapshot.py").read_bytes())
        self.assertEqual(collector.stat().st_mode & 0o777, 0o755)
        self.assertEqual((root / "etc/systemd/system/factory-ci.timer").stat().st_mode & 0o777, 0o644)
        self.assertIn(("systemctl", "enable", "--now", "factory-ci.timer"), self.calls)
        # A failing first collector run warns; the other helpers' update stands.
        self.assertIn(("systemctl", "start", "factory-ci.service"), self.calls)
        self.assertNotIn(("systemctl", "stop", "factory-ci.timer"), self.calls)
        self.assertEqual((root / "usr/local/lib/factory-devices/kvm-snapshot.py").read_bytes(),
                         (config.REPO / "deploy/devices/kvm-snapshot.py").read_bytes())
        snapshot = next((root / "var/backups/factory-config").iterdir())
        self.assertEqual(sorted(json.loads((snapshot / "state.json").read_text())["new"]),
                         sorted(config.DEVICE_ADDITIONS))
        self.calls.clear()
        config.restore(snapshot)
        self.assertEqual(self.calls[0], ("systemctl", "disable", "--now", "factory-ci.timer"))
        for path in config.DEVICE_ADDITIONS:
            self.assertFalse((root / path).exists(), path)
        self.assertEqual((root / "usr/local/lib/factory-devices/kvm-snapshot.py").read_text(), "old")

    def test_reboot_preserves_enforce_mode_and_only_probes_observe(self):
        policy = {"node": "factory-gpu", "mode": "enforce", "calendar": "*-*-* 06:00 America/New_York"}
        path = self.write("etc/factory-reboot/node.conf", json.dumps(policy))
        for name in ("reboot-policy.py", "reboot-check.sh", "postboot-check.sh"):
            self.write(f"usr/local/lib/factory-reboot/{name}", "old")
        for unit in ("factory-reboot.service", "factory-postboot.service", "factory-reboot.timer"):
            self.write(f"etc/systemd/system/{unit}", "old")
        config.update("reboot")
        self.assertEqual(json.loads(path.read_text()), policy)
        self.assertIn(("timeout", "60", "/usr/local/lib/factory-reboot/reboot-check.sh", "--mode", "observe"), self.calls)
        self.assertFalse(any(c[0] == "systemctl" and len(c) > 2 and c[1] in ("start", "restart")
                             and c[2] in ("factory-reboot.service", "factory-postboot.service") for c in self.calls))


if __name__ == "__main__":
    unittest.main()
