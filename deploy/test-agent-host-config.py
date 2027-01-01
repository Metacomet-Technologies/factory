#!/usr/bin/env python3
"""Exercise the real prepare/rollback scripts in disposable unprivileged namespaces.

No host services, accounts, files or network are writable. Atuin's upstream
binary is tested separately; the installer fixture uses a local archive.
"""

from pathlib import Path
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest

HERE = Path(__file__).resolve().parent


class HostConfigTest(unittest.TestCase):
    def setUp(self):
        if not shutil.which("bwrap"):
            self.skipTest("Bubblewrap is required for installer integration tests")
        probe = subprocess.run(["bwrap", "--unshare-user", "--uid", "0", "--ro-bind", "/", "/", "true"],
                               capture_output=True)
        if probe.returncode:
            self.skipTest("Unprivileged user namespaces unavailable")
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        for directory in ("etc/systemd/system", "etc/atuin", "usr/local/bin", "var/backups", "var/lib/atuin"):
            (self.root / directory).mkdir(parents=True, exist_ok=True)
        (self.root / "etc/passwd").write_text("root:x:0:0:root:/root:/bin/bash\n")
        (self.root / "etc/group").write_text("root:x:0:\n")
        (self.root / "etc/gitconfig").write_text("[core]\n pager = less\n")
        (self.root / "etc/environment").write_bytes(
            b'# preserve comment\nPATH="/usr/bin:/bin"\nPAGER=cat\n GIT_PAGER = cat\n'
            b'export SYSTEMD_PAGER=cat\nNO_COLOR=1\nOTHER_NO_COLOR=keep\nLAST=value')
        self.shim("hostname", 'echo "${TEST_HOST:-factory-gpu}"')
        self.shim("systemctl", '''echo "$*" >> /var/calls
case "$*" in
  *LoadState*) echo loaded ;;
  *ActiveState*) echo "${TEST_ACTIVE:-inactive}" ;;
  *MainPID*) echo "$TEST_PID" ;;
  *DropInPaths*) ;;
  daemon-reload|"is-active --quiet amp-runner.service") ;;
  *) exit 99 ;;
esac''')
        self.shim("tailscale", '[[ $* == "serve status" ]] || exit 98; echo "factory-api -> http://127.0.0.1:8080"')
        self.shim("systemd-analyze", '[[ $1 == verify ]]')
        self.shim("useradd", '''echo 'atuin:x:999:999::/var/lib/atuin:/usr/sbin/nologin' >> /etc/passwd
echo 'atuin:x:999:' >> /etc/group''')
        self.shim("curl", '''while [[ $# -gt 0 ]]; do
  if [[ $1 == -o ]]; then cp "$TEST_ARCHIVE" "$2"; exit; fi
  shift
done
exit 97''')
        self.shim("sha256sum", 'cat >/dev/null; [[ ${TEST_CHECKSUM:-ok} == ok ]]')
        artifact = self.root / "atuin-server-x86_64-unknown-linux-gnu"
        artifact.mkdir()
        binary = artifact / "atuin-server"
        binary.write_text('#!/bin/sh\necho "atuin-server 18.23.0"\n')
        binary.chmod(0o755)
        self.archive = self.root / "release.tar.gz"
        with tarfile.open(self.archive, "w:gz") as out:
            out.add(artifact, arcname=artifact.name)

    def shim(self, name, body):
        path = self.root / "usr/local/bin" / name
        path.write_text("#!/bin/bash\nset -euo pipefail\n" + body + "\n")
        path.chmod(0o755)

    def run_script(self, script, *args, color="1", **env):
        command = ["bwrap", "--unshare-all", "--uid", "0", "--gid", "0",
                   "--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev",
                   "--bind", str(self.root / "etc"), "/etc",
                   "--bind", str(self.root / "var"), "/var",
                   "--bind", str(self.root / "usr/local/bin"), "/usr/local/bin"]
        # Installers which reset PATH still see the private /usr/local/bin shims.
        command += ["--setenv", "PATH", "/usr/local/bin:/usr/sbin:/usr/bin:/bin",
                    "--setenv", "NO_COLOR", color, "--setenv", "TEST_ARCHIVE", str(self.archive)]
        for key, value in env.items():
            command += ["--setenv", key, value]
        # The guard reads a real live process, with inherited NO_COLOR, inside /proc.
        command += ["bash", "-c", 'export TEST_PID=$$; exec bash "$@"', "fixture",
                    str(HERE / script), *args]
        return subprocess.run(command, text=True, capture_output=True, timeout=30)

    def success(self, script, *args, **env):
        result = self.run_script(script, *args, **env)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def snapshot(self, component):
        return next((self.root / f"var/backups/factory-{component}").glob("install.*"))

    def test_agent_dropin_install_rerun_and_rollback_on_the_runner_node(self):
        target = self.root / "etc/systemd/system/amp-runner.service.d/agent-env.conf"
        result = self.run_script("install-agent-env.sh", TEST_HOST="factory-console")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(target.exists(), "the console has no Amp runner to configure")
        for host in ("factory-gpu",):
            self.success("install-agent-env.sh", TEST_HOST=host)
            self.assertEqual(target.read_bytes(), (HERE / "amp-runner-agent-env.conf").read_bytes())
            initial = self.snapshot("agent-env")
            result = self.success("install-agent-env.sh", TEST_HOST=host)
            self.assertIn("Follow up explicitly, in order:", result.stdout)
            self.assertLess(result.stdout.index("systemctl restart amp-runner.service"),
                            result.stdout.index("NO_COLOR=1"))
            self.assertLess(result.stdout.index("NO_COLOR=1"),
                            result.stdout.index("rm /etc/factory/agent.env"))
            self.success("rollback-agent-env.sh", str(initial).replace(str(self.root), ""), TEST_HOST=host)
            self.assertFalse(target.exists())
            shutil.rmtree(self.root / "var/backups/factory-agent-env")
        self.assertTrue(all(line == "daemon-reload" or "LoadState" in line
                            for line in (self.root / "var/calls").read_text().splitlines()))

    def test_gpu_admin_rule_validates_with_real_visudo_and_rollback_restores_groups(self):
        if not Path("/usr/sbin/visudo").is_file():
            self.skipTest("visudo is required")
        (self.root / "etc/sudoers.d").mkdir()
        (self.root / "etc/sudoers").write_text("root ALL=(ALL) ALL\n@includedir /etc/sudoers.d\n")
        (self.root / "etc/sudoers").chmod(0o440)
        (self.root / "var/groups").write_text("agent existing\n")
        self.shim("getent", 'echo "fixture entry"')
        self.shim("id", '''case $1 in
  -nG) cat /var/groups ;;
  -gn) echo agent ;;
  *) exit 98 ;;
esac''')
        self.shim("usermod", '''case $1 in
  -aG) echo 'agent existing adm systemd-journal' > /var/groups ;;
  -G) printf 'agent %s\\n' "${2//,/ }" > /var/groups ;;
  *) exit 98 ;;
esac''')
        # User switching is outside the namespace's single-UID mapping. The real
        # visudo parser validates the grant; this shim checks its installed text.
        self.shim("runuser", "grep -Fx 'agent ALL=(ALL) NOPASSWD: ALL' /etc/sudoers.d/factory-agent-admin >/dev/null")
        result = self.run_script("install-agent-sudo.sh", TEST_HOST="factory-console")
        self.assertNotEqual(result.returncode, 0)
        rule = self.root / "etc/sudoers.d/factory-agent-admin"
        self.assertFalse(rule.exists(), "console refusal must precede any grant")
        self.success("install-agent-sudo.sh")
        initial = next((self.root / "var/backups/factory-agent-sudo").iterdir())
        self.assertEqual(rule.read_text(), "agent ALL=(ALL) NOPASSWD: ALL\n")
        self.assertEqual(rule.stat().st_mode & 0o777, 0o440)
        self.assertEqual((self.root / "var/groups").read_text(), "agent existing adm systemd-journal\n")
        self.success("install-agent-sudo.sh")
        self.success("rollback-agent-sudo.sh", str(initial).replace(str(self.root), ""))
        self.assertFalse(rule.exists())
        self.assertEqual((self.root / "var/groups").read_text(), "agent existing\n")

    def test_real_deploy_launcher_self_updates_and_now_keeps_probes_and_rollback(self):
        # Real launcher/worker, manifest and unit artifacts in a real Git main.
        # Build, component installer and systemd are the fake host boundaries.
        origin, work = self.root / "var/origin.git", self.root / "work"
        home = self.root / "home"
        checkout = home / "agent/work/factory"
        sbin = self.root / "usr/local/sbin"
        sbin.mkdir(parents=True)
        checkout.parent.mkdir(parents=True)
        env = {**os.environ, "GIT_AUTHOR_NAME": "fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
               "GIT_COMMITTER_NAME": "fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid"}

        def git(*args, cwd=None):
            return subprocess.check_output(["git", *args], cwd=cwd, env=env, text=True, stderr=subprocess.DEVNULL).strip()

        git("init", "-q", "--bare", "-b", "main", str(origin))
        git("clone", "-q", str(origin), str(work))
        (work / "deploy").mkdir()
        (work / "scripts").mkdir()
        for name in ("deploy.sh", "deploy-components.sh", "components.conf", "factory-autodeploy.service", "factory-autodeploy.timer"):
            shutil.copy2(HERE / name, work / "deploy" / name)
        (work / "scripts/build-fingerprint.sh").write_text("#!/bin/sh\necho tested-fingerprint\n")
        installer = work / "deploy/install-meter.sh"
        installer.write_text('''#!/bin/bash
set -euo pipefail
[[ $1 == --no-db-change ]]
mkdir -p /var/backups/meter/probe-snapshot
cp /var/live-meter /var/backups/meter/probe-snapshot/meter
echo 'Rollback snapshot: /var/backups/meter/probe-snapshot'
cp "$2" /var/live-meter
''')
        (work / "deploy/rollback-meter-v1.sh").write_text('#!/bin/sh\ncp "$1/meter" /var/live-meter\n')
        git("add", ".", cwd=work)
        git("commit", "-qm", "fixture main", cwd=work)
        git("push", "-q", "origin", "main", cwd=work)
        sha = git("rev-parse", "HEAD", cwd=work)
        git("clone", "-q", str(origin), str(checkout))
        git("remote", "set-url", "origin", "/var/origin.git", cwd=checkout)
        launcher = sbin / "factory-deploy"
        launcher.write_text((HERE / "deploy.sh").read_text() + "\n# stale installed copy\n")
        launcher.chmod(0o755)
        (self.root / "var/live-meter").write_text("old installed artifact\n")
        (self.root / "var/expected-sha").write_text(sha)
        self.shim("runuser", '[[ $1 == -u && $2 == agent && $3 == -- ]]; shift 3; exec "$@"')
        self.shim("cargo", 'mkdir -p target/release; echo "new built artifact" > target/release/meter')
        self.shim("systemctl", '''echo "$*" >> /var/calls
case "$*" in *LoadState*) echo loaded ;; esac''')
        self.shim("sleep", 'echo "$1" >> /var/delays')
        self.shim("curl", '''echo probe >> /var/probes
if [[ -f /var/bad-health ]]; then exit 7; fi
printf '{"git_sha":"%s","git_dirty":false}' "$(cat /var/expected-sha)"''')

        def deploy(*args):
            return subprocess.run(["bwrap", "--unshare-all", "--uid", "0", "--gid", "0", "--ro-bind", "/", "/",
                                   "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/run", "--tmpfs", "/tmp",
                                   "--bind", str(home), "/home", "--bind", str(self.root / "etc"), "/etc",
                                   "--bind", str(self.root / "var"), "/var",
                                   "--bind", str(self.root / "usr/local/bin"), "/usr/local/bin",
                                   "--bind", str(sbin), "/usr/local/sbin", "--setenv", "PATH", "/usr/local/bin:/usr/sbin:/usr/bin:/bin",
                                   "/usr/local/sbin/factory-deploy", *args], text=True, capture_output=True, timeout=30)

        result = deploy("--now", "--at", sha, "meter")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(launcher.read_bytes(), (HERE / "deploy.sh").read_bytes())
        self.assertEqual((self.root / "var/live-meter").read_text(), "new built artifact\n")
        self.assertEqual((self.root / "var/delays").read_text().splitlines(), ["1", "1", "1"])
        self.assertEqual((self.root / "var/probes").read_text().splitlines(), ["probe"] * 3)
        receipt = self.root / "var/lib/factory-deploy/meter.fingerprint"
        self.assertEqual(receipt.read_text(), "tested-fingerprint\n")
        # The healthy deploy is recorded for factory-api's deploy markers.
        deploys = self.root / "var/lib/factory-deploy/deploys.jsonl"
        [line] = deploys.read_text().splitlines()
        event = json.loads(line)
        self.assertEqual((event["component"], event["sha"]), ("meter", sha))
        self.assertGreater(event["deployed_at_ms"], 1_700_000_000_000)
        self.assertEqual(deploys.stat().st_mode & 0o777, 0o644)
        # A subsequent failed health check must restore the prior artifact and
        # leave the previous successful receipt, not publish an unverified one.
        (self.root / "var/live-meter").write_text("previous healthy artifact\n")
        (self.root / "var/bad-health").touch()
        result = deploy("--now", "meter")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("meter rolled back", result.stderr)
        self.assertEqual((self.root / "var/live-meter").read_text(), "previous healthy artifact\n")
        self.assertEqual(receipt.read_text(), "tested-fingerprint\n")
        # A rolled-back deploy is not a deploy marker.
        self.assertEqual(len(deploys.read_text().splitlines()), 1)

    def test_cleanup_refuses_wrong_live_color_and_restores_exact_file(self):
        path = self.root / "etc/environment"
        original = path.read_bytes()
        for color in ("", "0", "10"):
            result = self.run_script("install-environment-cleanup.sh", color=color)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("live amp-runner environment", result.stderr)
            self.assertEqual(path.read_bytes(), original)
            self.assertFalse((self.root / "var/backups/factory-environment").exists())
        result = self.run_script("install-environment-cleanup.sh", TEST_HOST="factory-console")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(path.read_bytes(), original)
        for host in ("factory-gpu",):
            self.success("install-environment-cleanup.sh", TEST_HOST=host)
            self.assertEqual(path.read_bytes(), b'# preserve comment\nPATH="/usr/bin:/bin"\nOTHER_NO_COLOR=keep\nLAST=value')
            initial = self.snapshot("environment")
            self.success("install-environment-cleanup.sh", TEST_HOST=host)
            self.success("rollback-environment-cleanup.sh", str(initial).replace(str(self.root), ""), TEST_HOST=host)
            self.assertEqual(path.read_bytes(), original)
            shutil.rmtree(self.root / "var/backups/factory-environment")
        self.assertEqual((self.root / "etc/gitconfig").read_text(), "[core]\n pager = less\n")

    def test_atuin_checksum_refusal_prepare_and_rollback_preserve_data(self):
        binary = self.root / "usr/local/bin/atuin-server"
        binary.write_bytes(b"old binary")
        result = self.run_script("install-atuin-server.sh", TEST_CHECKSUM="bad")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(binary.read_bytes(), b"old binary")
        self.assertNotIn("atuin:", (self.root / "etc/passwd").read_text())
        shutil.rmtree(self.root / "var/backups/factory-atuin")
        self.success("install-atuin-server.sh")
        initial = self.snapshot("atuin")
        self.assertIn(b"18.23.0", binary.read_bytes())
        self.assertEqual((self.root / "etc/atuin/server.toml").read_bytes(), (HERE / "atuin-server.toml").read_bytes())
        data = self.root / "var/lib/atuin/atuin.db"
        data.write_bytes(b"precious encrypted history")
        result = self.run_script("install-atuin-server.sh", TEST_ACTIVE="active")
        self.assertNotEqual(result.returncode, 0)
        self.success("rollback-atuin-server.sh", str(initial).replace(str(self.root), ""))
        self.assertEqual(binary.read_bytes(), b"old binary")
        self.assertFalse((self.root / "etc/atuin/server.toml").exists())
        self.assertEqual(data.read_bytes(), b"precious encrypted history")
        self.assertIn("atuin:", (self.root / "etc/passwd").read_text())
        calls = (self.root / "var/calls").read_text()
        self.assertNotIn("start", calls)
        self.assertNotIn("stop", calls)


if __name__ == "__main__":
    unittest.main()
