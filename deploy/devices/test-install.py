#!/usr/bin/env python3
"""Unprivileged install, rollback, and SMART helper tests. No host smartctl."""

import contextlib
import grp
import importlib.util
import io
import json
import os
import pathlib
import stat
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

here = pathlib.Path(__file__).resolve().parent


def member_group():
    configured = os.environ.get("DEVICES_TEST_GROUP")
    if configured:
        group = grp.getgrnam(configured)
        if group.gr_gid == os.getgid() or group.gr_gid not in os.getgroups():
            raise AssertionError("DEVICES_TEST_GROUP must be a supplementary group")
        return group
    extra = [group for group in os.getgroups() if group != os.getgid()]
    if not extra:
        raise AssertionError("need a supplementary group to prove snapshot chown")
    return grp.getgrgid(extra[0])


def load_helper():
    spec = importlib.util.spec_from_file_location("smart_snapshot", here / "smart-snapshot.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class InstallerTest(unittest.TestCase):
    def setUp(self):
        self.assertNotEqual(os.geteuid(), 0, "Run fake-root tests unprivileged")
        self.temp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temp.name) / "root"
        self.bin = pathlib.Path(self.temp.name) / "bin"
        self.root.mkdir()
        self.bin.mkdir()
        (self.bin / "hostname").write_text('#!/bin/sh\necho "$FAKE_HOSTNAME"\n')
        (self.bin / "systemctl").write_text(
            '#!/bin/sh\necho "$*" >> "$DEVICES_TEST_ROOT/calls"\n'
            '[ -n "$FAKE_SYSTEMCTL_FAIL" ] && [ "$*" = "$FAKE_SYSTEMCTL_FAIL" ] && exit 1\n'
            'exit 0\n'
        )
        for name in ("hostname", "systemctl"):
            (self.bin / name).chmod(0o755)
        self.env = os.environ.copy()
        self.env.pop("DEVICES_TEST_GROUP", None)
        self.env["DEVICES_TEST_ROOT"] = str(self.root)
        self.env["FAKE_HOSTNAME"] = "factory-gpu"
        self.env["PATH"] = f"{self.bin}:{self.env.get('PATH', '')}"

    def tearDown(self):
        self.temp.cleanup()

    def run_install(self, *args):
        return subprocess.run(
            ["bash", str(here / "install-devices.sh"), *args],
            env=self.env,
            text=True,
            capture_output=True,
            check=False,
        )

    def test_install_is_idempotent_and_does_not_call_smartctl(self):
        first = self.run_install()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual((self.root / "calls").read_text().splitlines(), [
            "daemon-reload",
            "enable --now factory-devices-smart.timer",
            "enable --now factory-devices-maintenance.timer",
            "enable --now factory-devices-kvm.timer",
            "enable --now factory-ci.timer",
            "start factory-devices-maintenance.service",
            "start factory-devices-smart.service",
            "start factory-devices-kvm.service",
            "start factory-ci.service",
        ])
        helper = self.root / "usr/local/lib/factory-devices/smart-snapshot.py"
        self.assertEqual(helper.read_bytes(), (here / "smart-snapshot.py").read_bytes())
        mode = stat.S_IMODE((self.root / "var/lib/factory-devices").stat().st_mode)
        self.assertEqual(mode, 0o750)
        second = self.run_install()
        self.assertEqual(second.returncode, 0, second.stderr)
        calls = (self.root / "calls").read_text()
        self.assertNotIn("smartctl", calls)
        self.assertIn("enable --now factory-devices-smart.timer", calls)
        self.assertIn("enable --now factory-devices-maintenance.timer", calls)
        for name in ("maintenance-snapshot.py", "smart-snapshot.py", "kvm-snapshot.py", "ci-snapshot.py"):
            self.assertEqual((self.root / "usr/local/lib/factory-devices" / name).read_bytes(),
                             (here / name).read_bytes())
        preflight = self.run_install("--preflight")
        self.assertEqual(preflight.returncode, 0, preflight.stderr)
        self.assertIn("group-readable copy", preflight.stdout)
        installed = self.root / "etc/systemd/system/factory-devices-maintenance.timer"
        installed.write_text("changed\n")
        self.assertNotEqual(self.run_install("--preflight").returncode, 0)

    def test_failed_first_snapshot_fails_the_install(self):
        for kind in ("maintenance", "smart", "kvm"):
            with self.subTest(kind=kind):
                self.env["FAKE_SYSTEMCTL_FAIL"] = f"start factory-devices-{kind}.service"
                failed = self.run_install()
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn(f"first {kind} snapshot", failed.stderr)
                self.assertIn(f"{kind}.json", failed.stderr)
                self.assertIn("rollback-devices.sh", failed.stderr)
                self.assertNotIn("Installed factory device", failed.stdout)

    def test_failed_first_ci_snapshot_only_warns(self):
        self.env["FAKE_SYSTEMCTL_FAIL"] = "start factory-ci.service"
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("WARNING: first CI snapshot", result.stderr)
        self.assertIn("Installed factory device", result.stdout)

    def test_reinstall_restores_setgid_directory_and_snapshot_group(self):
        group = member_group()
        self.env["DEVICES_TEST_GROUP"] = group.gr_name
        first = self.run_install()
        self.assertEqual(first.returncode, 0, first.stderr)
        state = self.root / "var/lib/factory-devices"
        snapshot = state / "smart.json"
        maintenance = state / "maintenance.json"
        maintenance.write_text('{"previous": true}\n')
        os.chmod(maintenance, 0o600)
        ci = state / "ci.json"
        ci.write_text("{}\n")
        os.chmod(ci, 0o600)
        cache = state / "ci-cache.json"
        cache.write_text("{}\n")
        os.chmod(cache, 0o600)
        self.assertEqual(stat.S_IMODE(state.stat().st_mode), 0o2750)
        self.assertEqual(state.stat().st_gid, group.gr_gid)
        snapshot.write_text('{"previous": true}\n')
        os.chown(snapshot, -1, os.getgid())
        os.chmod(snapshot, 0o600)
        os.chown(state, -1, os.getgid())
        os.chmod(state, 0o750)
        second = self.run_install()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(stat.S_IMODE(state.stat().st_mode), 0o2750)
        self.assertEqual(state.stat().st_gid, group.gr_gid)
        self.assertEqual(snapshot.stat().st_gid, group.gr_gid)
        self.assertEqual(stat.S_IMODE(snapshot.stat().st_mode), 0o640)
        self.assertEqual(snapshot.read_text(), '{"previous": true}\n')
        self.assertEqual(maintenance.stat().st_gid, group.gr_gid)
        self.assertEqual(stat.S_IMODE(maintenance.stat().st_mode), 0o640)
        self.assertEqual((ci.stat().st_gid, stat.S_IMODE(ci.stat().st_mode)), (group.gr_gid, 0o640))
        # The request cache never becomes readable by factory-api.
        self.assertEqual(stat.S_IMODE(cache.stat().st_mode), 0o600)

    def test_publish_assigns_group_before_replace(self):
        module = load_helper()
        directory = pathlib.Path(self.temp.name) / "publish"
        directory.mkdir()
        os.chmod(directory, 0o750)
        destination = directory / "smart.json"
        group = member_group()
        module.write_snapshot(destination, {"drives": [], "tool": "absent"}, group.gr_gid)
        self.assertEqual(destination.stat().st_gid, group.gr_gid)
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o640)
        module.write_snapshot(
            destination, {"drives": [{"kernel": "nvme0n1"}], "observed_at_ms": 1}, group.gr_gid
        )
        self.assertEqual(destination.stat().st_gid, group.gr_gid)
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o640)
        self.assertEqual(json.loads(destination.read_text())["drives"][0]["kernel"], "nvme0n1")
        self.assertEqual(list(directory.iterdir()), [destination])

    def test_chown_failure_does_not_replace_the_live_snapshot(self):
        module = load_helper()
        directory = pathlib.Path(self.temp.name) / "publish-fail"
        directory.mkdir()
        destination = directory / "smart.json"
        destination.write_text('{"previous": true}\n')
        os.chmod(destination, 0o640)
        with self.assertRaises(PermissionError):
            module.write_snapshot(destination, {"drives": [], "tool": "absent"}, 0)
        self.assertEqual(destination.read_text(), '{"previous": true}\n')
        self.assertEqual(destination.stat().st_gid, os.getgid())
        self.assertEqual(list(directory.iterdir()), [destination])
        missing = directory / "fresh.json"
        with self.assertRaises(PermissionError):
            module.write_snapshot(missing, {"drives": []}, 0)
        self.assertFalse(missing.exists())
        self.assertEqual(list(directory.iterdir()), [destination])

    def test_missing_publish_group_fails_before_a_root_snapshot(self):
        module = load_helper()
        self.assertIsNone(module.publish_group())
        error = io.StringIO()
        with contextlib.redirect_stderr(error), self.assertRaises(SystemExit) as caught:
            module.require_group("no-such-factory-api-group")
        self.assertEqual(caught.exception.code, 1)
        self.assertIn("no-such-factory-api-group group is missing", error.getvalue())

    def test_publish_group_honors_the_console_override(self):
        module = load_helper()
        group = member_group()
        original = os.geteuid
        module.os.geteuid = lambda: 0
        try:
            with unittest.mock.patch.dict(os.environ, {"FACTORY_DEVICES_GROUP": group.gr_name}):
                self.assertEqual(module.publish_group(), group.gr_gid)
            error = io.StringIO()
            with unittest.mock.patch.dict(os.environ, {"FACTORY_DEVICES_GROUP": "../root"}), \
                    contextlib.redirect_stderr(error), self.assertRaises(SystemExit):
                module.publish_group()
            self.assertIn("not a group name", error.getvalue())
        finally:
            module.os.geteuid = original

    def test_rollback_restores_the_previous_helper(self):
        helper = self.root / "usr/local/lib/factory-devices/smart-snapshot.py"
        helper.parent.mkdir(parents=True)
        helper.write_text("previous\n")
        installed = self.run_install()
        self.assertEqual(installed.returncode, 0, installed.stderr)
        snapshot = installed.stdout.strip().split()[-1]
        self.assertNotEqual(helper.read_text(), "previous\n")
        rolled = subprocess.run(
            ["bash", str(here / "rollback-devices.sh"), snapshot],
            env=self.env,
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(rolled.returncode, 0, rolled.stderr)
        self.assertEqual(helper.read_text(), "previous\n")
        self.assertFalse((helper.parent / "maintenance-snapshot.py").exists())
        self.assertFalse((self.root / "etc/systemd/system/factory-devices-maintenance.timer").exists())
        self.assertIn("disable --now factory-devices-maintenance.timer", (self.root / "calls").read_text())
        self.assertFalse((helper.parent / "kvm-snapshot.py").exists())
        self.assertFalse((self.root / "etc/systemd/system/factory-devices-kvm.timer").exists())
        self.assertIn("disable --now factory-devices-kvm.timer", (self.root / "calls").read_text())
        self.assertFalse((helper.parent / "ci-snapshot.py").exists())
        self.assertFalse((self.root / "etc/systemd/system/factory-ci.timer").exists())
        self.assertFalse((self.root / "etc/systemd/system/factory-ci.service").exists())
        self.assertIn("disable --now factory-ci.timer", (self.root / "calls").read_text())

    def test_reinstall_rollback_preserves_existing_maintenance_artifacts(self):
        first = self.run_install()
        self.assertEqual(first.returncode, 0, first.stderr)
        helper = self.root / "usr/local/lib/factory-devices/maintenance-snapshot.py"
        helper.write_text("previous maintenance\n")
        second = self.run_install()
        self.assertEqual(second.returncode, 0, second.stderr)
        snapshot = second.stdout.strip().split()[-1]
        self.assertNotEqual(snapshot, first.stdout.strip().split()[-1])
        rolled = subprocess.run(["bash", str(here / "rollback-devices.sh"), snapshot],
                                env=self.env, capture_output=True, text=True, check=False)
        self.assertEqual(rolled.returncode, 0, rolled.stderr)
        self.assertEqual(helper.read_text(), "previous maintenance\n")
        self.assertNotIn("disable --now factory-devices-maintenance.timer", (self.root / "calls").read_text())

    def test_helper_sanitizes_smartctl_output_and_reports_an_absent_tool(self):
        fixture = pathlib.Path(self.temp.name) / "fixture"
        (fixture / "sys/block/nvme0n1").mkdir(parents=True)
        (fixture / "sys/block/nvme0n1/partition").unlink(missing_ok=True)
        stub = self.bin / "smartctl"
        stub.write_text(
            "#!/usr/bin/python3\n"
            "import json, sys\n"
            "json.dump({"
            "'smart_status': {'passed': True},"
            "'nvme_smart_health_information_log': {"
            "'available_spare': 100, 'available_spare_threshold': 10,"
            "'media_errors': 0, 'temperature': 34},"
            "'secret': 'do-not-keep', 'argv': ['hidden']"
            "}, sys.stdout)\n"
        )
        stub.chmod(0o755)
        env = self.env.copy()
        env["FACTORY_DEVICES_ROOT"] = str(fixture)
        env["PATH"] = str(self.bin)
        result = subprocess.run(
            [sys.executable, str(here / "smart-snapshot.py")],
            env=env,
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads((fixture / "var/lib/factory-devices/smart.json").read_text())
        self.assertNotIn("secret", json.dumps(payload))
        self.assertEqual(payload["drives"][0]["passed"], True)
        self.assertEqual(payload["drives"][0]["kernel"], "nvme0n1")
        stub.unlink()
        result = subprocess.run(
            [sys.executable, str(here / "smart-snapshot.py")],
            env=env,
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        absent = json.loads((fixture / "var/lib/factory-devices/smart.json").read_text())
        self.assertEqual(absent["tool"], "absent")


class MaintenanceTest(unittest.TestCase):
    def setUp(self):
        self.assertNotEqual(os.geteuid(), 0, "Run fake-root tests unprivileged")
        self.temp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.env = {"PATH": str(self.bin), "FACTORY_DEVICES_ROOT": str(self.root)}

    def tearDown(self):
        self.temp.cleanup()

    def stub(self, name, output, code=0):
        path = self.bin / name
        path.write_text(f"#!{sys.executable}\nimport sys\nsys.stdout.write({output!r})\n"
                        f"sys.stderr.write('secret stderr')\nsys.exit({code})\n")
        path.chmod(0o755)

    def snapshot(self):
        result = subprocess.run([sys.executable, "-I", str(here / "maintenance-snapshot.py")],
                                env=self.env, capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        destination = self.root / "var/lib/factory-devices/maintenance.json"
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o640)
        self.assertFalse(destination.with_suffix(".json.tmp").exists())
        payload = json.loads(destination.read_text())
        self.assertEqual(payload["schema"], 1)
        self.assertIsInstance(payload["observed_at_ms"], int)
        self.assertNotIn("secret", destination.read_text())
        return payload

    def test_normal_and_allowlisting(self):
        self.stub("apt", "Listing...\nopenssl/noble-updates,noble-security 1 amd64 [upgradable from: 0]\n"
                  "vim/noble-updates 2 amd64 [upgradable from: 1]\n")
        self.stub("apt-mark", "vim\nlinux-image:amd64\nvim\n")
        self.stub("apt-config", 'Private "secret";\nUnattended-Upgrade::Automatic-Reboot "true";\n'
                  'Unattended-Upgrade::Automatic-Reboot-Time "secret";\n')
        self.stub("tailscale", json.dumps({"AutoUpdate": {"Check": True, "Apply": False,
                                                         "Other": "secret"}, "Private": "secret"}))
        systemctl = self.bin / "systemctl"
        systemctl.write_text(f"#!{sys.executable}\nimport sys\n"
                             "states = {'unattended-upgrades.service': ('enabled', 0), "
                             "'fstrim.timer': ('disabled', 1), 'smartmontools.service': ('not-found', 4)}\n"
                             "value, code = states[sys.argv[-1]]\nprint(value)\nsys.exit(code)\n")
        systemctl.chmod(0o755)
        journal = self.root / "var/log/journal/machine"
        journal.mkdir(parents=True)
        (journal / "system.journal").write_bytes(b"12345")
        payload = self.snapshot()
        self.assertEqual(payload["updates"], {"availability": "available", "security": 1, "other": 1})
        self.assertEqual(payload["held"]["packages"], ["linux-image:amd64", "vim"])
        self.assertEqual(payload["services"], {"availability": "available", "unattended_upgrades": "enabled",
                                               "fstrim_timer": "disabled", "smartd": "absent"})
        self.assertEqual(payload["unattended_auto_reboot"]["value"], True)
        self.assertEqual(payload["tailscale_auto_update"], {"availability": "available", "check": True, "apply": False})
        self.assertEqual(payload["journal_bytes"]["value"], 5)
        # Each run replaces the published snapshot without retaining old fields.
        self.stub("apt", "Listing...\n")
        self.assertEqual(self.snapshot()["updates"]["security"], 0)

    def test_missing_empty_nonzero_and_malformed(self):
        missing = self.snapshot()
        for key in ("updates", "held", "services", "unattended_auto_reboot", "tailscale_auto_update", "journal_bytes"):
            self.assertEqual(missing[key]["availability"], "unsupported")
        for name in ("apt", "apt-mark", "apt-config", "systemctl", "tailscale"):
            self.stub(name, "")
        (self.root / "var/log/journal").mkdir(parents=True)
        empty = self.snapshot()
        self.assertEqual(empty["updates"], {"availability": "available", "security": 0, "other": 0})
        self.assertEqual(empty["held"]["packages"], [])
        self.assertEqual(empty["unattended_auto_reboot"]["value"], False)
        self.assertEqual(empty["journal_bytes"]["value"], 0)
        self.assertEqual(empty["tailscale_auto_update"]["availability"], "error")
        journal = self.root / "var/log/journal"
        journal.chmod(0o000)
        try:
            self.assertEqual(self.snapshot()["journal_bytes"]["availability"], "error")
        finally:
            journal.chmod(0o700)
        journal.rmdir()
        journal.write_text("not a journal directory")
        self.assertEqual(self.snapshot()["journal_bytes"]["availability"], "error")
        for name in ("apt", "apt-mark", "apt-config", "systemctl", "tailscale"):
            self.stub(name, "secret", 9)
        failed = self.snapshot()
        for key in ("updates", "held", "services", "unattended_auto_reboot", "tailscale_auto_update"):
            self.assertEqual(failed[key]["availability"], "error")
        self.assertEqual(failed["services"]["smartd"], "unknown")
        self.stub("apt", "secret malformed")
        self.stub("apt-mark", "secret bad package")
        self.stub("apt-config", 'Unattended-Upgrade::Automatic-Reboot "secret";')
        self.stub("systemctl", "secret")
        for prefs in ("not json secret", "[]", '{"AutoUpdate":{"check":true,"apply":false}}',
                      '{"AutoUpdate":{"Check":1,"Apply":false}}'):
            self.stub("tailscale", prefs)
            malformed = self.snapshot()
            for key in ("updates", "held", "services", "unattended_auto_reboot", "tailscale_auto_update"):
                self.assertEqual(malformed[key]["availability"], "error")

    def test_service_failure_is_independent(self):
        path = self.bin / "systemctl"
        path.write_text(f"#!{sys.executable}\nimport sys\n"
                        "print('enabled' if sys.argv[-1] == 'smartmontools.service' else 'broken')\n")
        path.chmod(0o755)
        services = self.snapshot()["services"]
        self.assertEqual(services["availability"], "error")
        self.assertEqual(services["smartd"], "enabled")
        self.assertEqual(services["fstrim_timer"], "unknown")

    def test_unsafe_shutdowns_only_nonnegative_integers(self):
        module = load_helper()
        for value in (None, -1, True, 1.5, "2"):
            self.assertNotIn("unsafe_shutdowns", module.entry("nvme0n1", {
                "nvme_smart_health_information_log": {"unsafe_shutdowns": value}}))
        for value in (0, 123):
            self.assertEqual(module.entry("nvme0n1", {
                "nvme_smart_health_information_log": {"unsafe_shutdowns": value}})["unsafe_shutdowns"], value)
        self.assertNotIn("unsafe_shutdowns", module.entry("sda", {}))

    def test_percentage_used_passes_nvme_wear_through_0_to_255(self):
        module = load_helper()
        for value in (None, -1, 256, True, 3.5, "3"):
            self.assertNotIn("percentage_used", module.entry("nvme0n1", {
                "nvme_smart_health_information_log": {"percentage_used": value}}))
        for value in (0, 3, 255):
            self.assertEqual(module.entry("nvme0n1", {
                "nvme_smart_health_information_log": {"percentage_used": value}})["percentage_used"], value)


class KvmTest(unittest.TestCase):
    """kvm-snapshot.py with FACTORY_KVM_COMMAND standing in for SSH to factory-kvm."""

    fixture = here.parent.parent / "factory-api/tests/fixtures/kvm/kvmd-info-hw.json"

    def setUp(self):
        self.assertNotEqual(os.geteuid(), 0, "Run fake-root tests unprivileged")
        self.temp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temp.name)

    def tearDown(self):
        self.temp.cleanup()

    def snapshot(self, script):
        """Runs the helper with a fake remote command; returns the published snapshot."""
        remote = self.root / "remote.py"
        remote.write_text(f"import sys, time\n{script}\n")
        env = {"PATH": os.environ.get("PATH", ""), "FACTORY_DEVICES_ROOT": str(self.root),
               "FACTORY_KVM_COMMAND": json.dumps([sys.executable, "-I", str(remote)])}
        result = subprocess.run([sys.executable, "-I", str(here / "kvm-snapshot.py")],
                                env=env, capture_output=True, text=True, check=False)
        # Unreachable or broken, the unit still succeeds and stays quiet.
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
        destination = self.root / "var/lib/factory-devices/kvm.json"
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o640)
        text = destination.read_text()
        self.assertNotIn("secret", text)
        payload = json.loads(text)
        self.assertEqual(payload["schema"], 1)
        self.assertIsInstance(payload["observed_at_ms"], int)
        return payload

    def test_live_answer_is_allowlisted(self):
        body = json.loads(self.fixture.read_text())
        body["result"]["hw"]["health"]["extra"] = "secret"
        body["result"]["hw"]["health"]["cpu"]["percent"] = True
        body["result"]["secret"] = {"token": "secret"}
        payload = self.snapshot(f"sys.stdout.write({json.dumps(body)!r})")
        self.assertEqual(payload["availability"], "available")
        hw = payload["kvmd"]["result"]["hw"]
        self.assertNotIn("serial", hw["platform"])
        self.assertNotIn("100000007945C068", json.dumps(payload))
        self.assertEqual(hw["platform"], {"base": "Raspberry Pi Compute Module 4 Rev 1.1", "board": "rpi4",
                                          "model": "v4mini", "type": "rpi", "video": "hdmi"})
        # A boolean is not a CPU percentage.
        self.assertNotIn("percent", hw["health"]["cpu"])
        self.assertEqual(hw["health"]["mem"], {"available": 1374384128, "percent": 26.9, "total": 1880272896})
        self.assertEqual(hw["health"]["temp"], {"cpu": 41.868})
        self.assertEqual(hw["health"]["throttling"]["parsed_flags"]["undervoltage"], {"now": False, "past": False})

    def test_unreachable_and_errors_publish_fixed_text_only(self):
        cases = [
            ("sys.stderr.write('secret banner'); sys.exit(255)", "unreachable", "exit 255"),
            ("sys.stdout.write('secret'); sys.exit(7)", "error", "exited 7"),
            ("sys.stdout.write('secret not json')", "error", "not JSON"),
            ("sys.stdout.write('{\"ok\": false, \"result\": {\"error\": \"secret\"}}')", "error", "not ok"),
            ("sys.stdout.write('[1]')", "error", "not ok"),
        ]
        for script, availability, error in cases:
            with self.subTest(script=script):
                payload = self.snapshot(script)
                self.assertEqual(payload["availability"], availability)
                self.assertIn(error, payload["error"])
                self.assertNotIn("kvmd", payload)

    def test_hung_ssh_is_unreachable(self):
        spec = importlib.util.spec_from_file_location("kvm_snapshot", here / "kvm-snapshot.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        module.TIMEOUT = 0.5
        result = module.read([sys.executable, "-c", "import time; time.sleep(5)"])
        self.assertEqual(result["availability"], "unreachable")
        self.assertEqual(module.read(["/no/such/ssh"])["availability"], "error")
        argv = module.command(pathlib.Path("/var/lib/factory-devices"))
        self.assertEqual(argv[0], "ssh")
        self.assertIn("BatchMode=yes", argv)
        self.assertIn("root@factory-kvm", argv)
        self.assertTrue(argv[-1].startswith("curl -s --max-time 5 --unix-socket /run/kvmd/kvmd.sock "))
        self.assertNotIn("https", " ".join(argv))


if __name__ == "__main__":
    unittest.main()
