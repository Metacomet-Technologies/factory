#!/usr/bin/env python3
"""Exercise the CLI without opening a network connection."""
import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent


class CtlTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.bin = Path(self.temp.name)
        for name, script in {"hostname": "echo fixture-orb", "ssh": 'printf "%s\\n" "$@"'}.items():
            path = self.bin / name
            path.write_text("#!/bin/sh\n" + script + "\n")
            path.chmod(0o755)

    def run_ctl(self, *args):
        return subprocess.run([str(ROOT / "scripts/factory-ctl"), *args], text=True, capture_output=True,
                              env={**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "FACTORY_USER": "devon"}, timeout=5)

    def test_logs_deploy_and_status_use_manifest_and_bounded_noninteractive_ssh(self):
        for args, expected in ((["logs", "ups-control"], ["journalctl", "--no-pager", "-u", "factory-ups-control.service", "-n", "100"]),
                               (["deploy", "--now", "ups-control"], ["sudo", "-n", "/usr/local/sbin/factory-deploy", "--now", "ups-control"])):
            result = self.run_ctl(*args)
            self.assertEqual(result.returncode, 0, result.stderr)
            lines = result.stdout.splitlines()
            self.assertEqual(lines[:-1], ["-n", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "devon@factory-gpu"])
            self.assertEqual(shlex.split(lines[-1]), expected)
        result = self.run_ctl("--host", "console", "status")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("factory-devices-agent.service", result.stdout)
        self.assertNotIn("factory-autodeploy.timer", result.stdout)

    def test_console_and_unknown_deploys_refuse_before_ssh(self):
        for args in (("--host", "console", "deploy", "devices-agent"), ("deploy", "devices-agent"),
                     ("deploy", "meter;reboot")):
            result = self.run_ctl(*args)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "", "Refusal must not connect over SSH")

    def test_default_remote_account_is_agent_not_a_personal_admin(self):
        env = {k: v for k, v in os.environ.items() if k != "FACTORY_USER"}
        env["PATH"] = f"{self.bin}:{env['PATH']}"
        result = subprocess.run([str(ROOT / "scripts/factory-ctl"), "logs"], env=env,
                                text=True, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("agent@factory-gpu", result.stdout.splitlines())


if __name__ == "__main__":
    unittest.main()
