#!/usr/bin/env python3
"""ci-snapshot.py against a mock GitHub API: permissions, degradation, caching, backoff."""

import base64
import datetime
import importlib.util
import json
import os
import pathlib
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

here = pathlib.Path(__file__).resolve().parent
ORG = "Metacomet-Technologies"
NOW = 1_798_737_600_000  # 2026-12-31T17:20:00Z
MIN = 60_000
TOKEN = "ghs_fake_installation_token_never_published"


def iso(ms):
    return datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def load():
    spec = importlib.util.spec_from_file_location("ci_snapshot", here / "ci-snapshot.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class GitHub:
    """A mock api.github.com. `granted` widens access the way Devon would in the app settings."""

    def __init__(self):
        self.granted = False
        self.requests = []
        self.etag_hits = 0
        self.limit_runners = False
        # Extra runs for the factory repository, their jobs and jobs-list totals by run id.
        self.extra_runs, self.extra_jobs, self.totals = [], {}, {}
        # Runs deleted on GitHub (their jobs 404) and jobs answered by GET actions/jobs/{id}.
        self.deleted, self.job_status = set(), {}
        server = ThreadingHTTPServer(("127.0.0.1", 0), self.handler())
        self.server = server
        self.url = f"http://127.0.0.1:{server.server_address[1]}"
        threading.Thread(target=server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()

    def handler(self):
        github = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                self.answer("POST")

            def do_GET(self):
                self.answer("GET")

            def answer(self, method):
                length = int(self.headers.get("content-length") or 0)
                if length:
                    self.rfile.read(length)
                github.requests.append((method, self.path, dict(self.headers)))
                status, headers, body = github.route(method, self.path, self.headers)
                payload = json.dumps(body).encode() if body is not None else b""
                self.send_response(status)
                for key, value in {"content-type": "application/json", "x-ratelimit-limit": "5000",
                                   "x-ratelimit-remaining": "4990", "x-ratelimit-used": "10",
                                   "x-ratelimit-reset": str(NOW // 1000 + 3600), **headers}.items():
                    self.send_header(key, value)
                self.send_header("content-length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        return Handler

    def runs(self):
        queued = {"id": 101, "name": "CI", "path": ".github/workflows/ci.yml", "display_title": "Fix",
                  "event": "push", "status": "queued", "conclusion": None, "head_branch": "main",
                  "head_sha": "a" * 40, "html_url": "https://github.com/x/runs/101", "run_attempt": 1,
                  "created_at": iso(NOW - 20 * MIN), "run_started_at": iso(NOW - 20 * MIN),
                  "updated_at": iso(NOW - 20 * MIN)}
        done = []
        for i, conclusion in enumerate(("success", "failure", "success")):
            start = NOW - (i + 2) * 60 * MIN
            done.append({**queued, "id": 90 + i, "status": "completed", "conclusion": conclusion,
                         "created_at": iso(start), "run_started_at": iso(start),
                         "updated_at": iso(start + (4 + i) * MIN), "head_sha": f"{i}" * 40})
        return [queued, *done, *self.extra_runs]

    def jobs(self, run_id):
        if run_id in self.extra_jobs:
            return self.extra_jobs[run_id]
        if run_id == 101:
            return [{"id": 1001, "run_id": 101, "name": "check", "status": "queued", "conclusion": None,
                     "labels": ["self-hosted", "factory-linux"], "runner_name": None, "runner_group_name": None,
                     "created_at": iso(NOW - 20 * MIN), "started_at": None, "completed_at": None,
                     "html_url": "https://github.com/x/job/1001"}]
        start = NOW - (run_id - 88) * 60 * MIN
        hosted = run_id == 91
        return [{"id": run_id * 10, "run_id": run_id, "name": "check", "status": "completed",
                 "conclusion": "success", "labels": ["ubuntu-latest"] if hosted else ["self-hosted", "factory-linux"],
                 "runner_name": "GitHub Actions 7" if hosted else "factory-linux-20261231170000-ab12cd",
                 "runner_group_name": "GitHub Actions" if hosted else "factory",
                 "created_at": iso(start), "started_at": iso(start + MIN), "completed_at": iso(start + 4 * MIN),
                 "html_url": f"https://github.com/x/job/{run_id * 10}"}]

    def route(self, method, raw, headers):
        parsed = urllib.parse.urlsplit(raw)
        path, query = parsed.path, urllib.parse.parse_qs(parsed.query)
        denied = {"message": "Resource not accessible by integration"}
        missing = {"message": "Not Found"}
        if method == "POST":
            if path != "/app/installations/42/access_tokens":
                return 404, {}, missing
            assert headers["Authorization"].startswith("Bearer ey"), "JWT expected"
            permissions = {"organization_self_hosted_runners": "write", "metadata": "read"}
            if self.granted:
                permissions.update(actions="read", actions_variables="read", administration="read")
            return 201, {}, {"token": TOKEN, "expires_at": iso(NOW + 3_600_000), "permissions": permissions,
                             "repository_selection": "selected"}
        if path == "/ci-fallback/status":
            # The Worker's public status: read without any credential.
            assert "Authorization" not in headers, "the fallback status must never see the token"
            return 200, {}, {"worker": "factory-ci-fallback", "dry_run": False, "mode": "hosted",
                             "fallback_active": True, "last_check_at": "2026-12-31T17:15:10.349Z",
                             "last_check": {"online": 0, "total": 3, "error": None},
                             "last_flip_at": "2026-12-31T17:05:00Z", "last_flip_to": "hosted",
                             "repos": {"managed": 9, "pending": 0, "switched_to_hosted": 8, "left_alone": 1}}
        if headers.get("Authorization") != f"Bearer {TOKEN}":
            return 401, {}, {"message": "Bad credentials"}
        if path == f"/orgs/{ORG}/actions/runners":
            if self.limit_runners:
                return 403, {"retry-after": "120"}, {"message": "You have exceeded a secondary rate limit."}
            etag = '"runners-v1"'
            if headers.get("If-None-Match") == etag:
                self.etag_hits += 1
                return 304, {"etag": etag}, None
            return 200, {"etag": etag}, {"total_count": 2, "runners": [
                {"id": 7, "name": "factory-linux-20261231170000-ab12cd", "os": "Linux", "status": "online",
                 "busy": False, "runner_group_id": 3, "ephemeral": True, "version": "2.330.0",
                 "labels": [{"name": "self-hosted"}, {"name": "Linux"}, {"name": "X64"}, {"name": "factory-linux"}]},
                {"id": 8, "name": "factory-mac", "os": "macOS", "status": "offline", "busy": False,
                 "runner_group_id": 1, "labels": [{"name": "self-hosted"}, {"name": "macOS"}, {"name": "factory-mac"}]},
            ]}
        if path == f"/orgs/{ORG}/actions/runner-groups":
            return 200, {}, {"total_count": 2, "runner_groups": [
                {"id": 1, "name": "Default", "visibility": "all", "default": True,
                 "allows_public_repositories": False, "restricted_to_workflows": False, "selected_workflows": []},
                {"id": 3, "name": "factory", "visibility": "selected", "default": False,
                 "allows_public_repositories": True, "restricted_to_workflows": True,
                 "selected_workflows": [f"{ORG}/factory/.github/workflows/ci.yml@refs/heads/main"]},
            ]}
        if path == f"/orgs/{ORG}/actions/runner-groups/3/repositories":
            return 200, {}, {"total_count": 2, "repositories": [
                {"name": "factory", "private": False}, {"name": "wingman", "private": True}]}
        if path == "/installation/repositories":
            repos = [{"name": "wingman", "private": True}] if self.granted else []
            return 200, {}, {"total_count": len(repos), "repositories": repos}
        if path == f"/orgs/{ORG}/repos":
            return 200, {}, [{"name": "factory", "private": False}, {"name": "old", "private": False, "archived": True}]
        if path == f"/organizations/{ORG}/settings/billing/usage":
            if not self.granted:
                return 403, {"x-accepted-github-permissions": "administration=read"}, denied
            return 200, {}, {"usageItems": [
                {"product": "actions", "sku": "Actions Linux", "quantity": 120, "unitType": "minutes",
                 "grossAmount": 0.96, "discountAmount": 0.96, "netAmount": 0},
                {"product": "actions", "sku": "Actions Linux", "quantity": 30, "unitType": "minutes",
                 "grossAmount": 0.24, "discountAmount": 0.24, "netAmount": 0},
                {"product": "packages", "sku": "Storage", "quantity": 1}]}
        prefix = f"/repos/{ORG}/"
        if path.startswith(prefix):
            repo, _, rest = path[len(prefix):].partition("/")
            readable = repo == "factory" or (self.granted and repo == "wingman")
            if rest == "actions/runs":
                if not readable:
                    return 404, {}, missing
                runs = self.runs() if repo == "factory" else []
                status = query.get("status", [None])[0]
                if status:
                    runs = [r for r in runs if r["status"] == status]
                return 200, {}, {"total_count": len(runs), "workflow_runs": runs}
            if rest.startswith("actions/jobs/"):
                job_id = int(rest.split("/")[2])
                if not readable or job_id not in self.job_status:
                    return 404, {}, missing
                return 200, {}, {"id": job_id, "status": self.job_status[job_id]}
            if rest.startswith("actions/runs/") and rest.endswith("/jobs"):
                run_id = int(rest.split("/")[2])
                if not readable or run_id in self.deleted:
                    return 404, {}, missing
                jobs = self.jobs(run_id)
                return 200, {}, {"total_count": self.totals.get(run_id, len(jobs)), "jobs": jobs[:100]}
            if rest == "actions/variables":
                if not self.granted:
                    return (403 if repo == "factory" else 404), {"x-accepted-github-permissions": "actions_variables=read"}, denied
                return 200, {}, {"total_count": 1, "variables": [{"name": "LINUX_RUNNER", "value": '["ubuntu-latest"]'}]}
            if rest == "actions/permissions":
                if not self.granted:
                    return (403 if repo == "factory" else 404), {}, denied
                return 200, {}, {"enabled": True, "allowed_actions": "all"}
            if rest == "actions/runners":
                if not self.granted:
                    return (403 if repo == "factory" else 404), {}, denied
                return 200, {}, {"total_count": 0, "runners": []}
        return 404, {}, missing


class CollectorTest(unittest.TestCase):
    def setUp(self):
        self.assertNotEqual(os.geteuid(), 0, "Run fake-root tests unprivileged")
        self.temp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temp.name)
        self.github = GitHub()
        credentials = self.root / "credentials"
        credentials.mkdir()
        subprocess.run(["openssl", "genrsa", "-out", str(credentials / "github-app.pem"), "2048"],
                       check=True, capture_output=True)
        (credentials / "github-app-id").write_text("12345\n")
        (credentials / "github-app-installation-id").write_text("42\n")
        self.credentials = credentials
        fake = self.root / "fake-podman.py"
        fake.write_text(
            "import json, sys\n"
            "if sys.argv[1] == 'ps':\n"
            "    print(json.dumps([{'State': 'running', 'Labels': {'factory-linux-runner': 'job'}},"
            " {'State': 'exited', 'Labels': {'factory-linux-runner': 'job'}}, {'State': 'exited', 'Labels': None}]))\n"
            "else:\n"
            "    print(json.dumps([{'Type': 'Images', 'Total': 4, 'Active': 1, 'RawSize': 2000000000,"
            " 'RawReclaimable': 500000000}, {'Type': 'Containers', 'Total': 3, 'Active': 1, 'Size': '12MB',"
            " 'Reclaimable': '2MB'}]))\n")
        systemctl = self.root / "systemctl"
        systemctl.write_text(
            f"#!{sys.executable}\nimport sys\n"
            "if 'list-units' in sys.argv:\n"
            "    print('factory-linux-runner@2.service loaded active running slot 2')\n"
            "    print('factory-linux-runner@10.service loaded failed failed slot 10')\n"
            "    print('factory-linux-runner@1.service loaded active running slot 1')\n"
            "elif 'factory-linux-runner@10.service' in sys.argv:\n"
            "    print('LoadState=loaded\\nActiveState=failed\\nSubState=failed\\nActiveEnterTimestamp=\\nNRestarts=5')\n"
            "elif any(a.startswith('factory-linux-runner@') for a in sys.argv):\n"
            "    print('LoadState=loaded\\nActiveState=active\\nSubState=running\\nActiveEnterTimestamp=@1798720000\\nNRestarts=0\\nEnvironment=RUNNER_SLOT=1 RUNNER_CPUS=3 RUNNER_MEMORY=6g')\n"
            "elif 'amp-runner.service' in sys.argv:\n"
            "    print('LoadState=loaded\\nActiveState=active\\nSubState=running\\nActiveEnterTimestamp=@1798730000\\nNRestarts=2')\n"
            "else:\n"
            "    print('LoadState=not-found\\nActiveState=inactive\\nSubState=dead\\nActiveEnterTimestamp=\\nNRestarts=')\n")
        systemctl.chmod(0o755)
        self.env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "FACTORY_DEVICES_ROOT": str(self.root),
                    "FACTORY_CI_API": self.github.url, "FACTORY_CI_CREDENTIALS": str(credentials),
                    "FACTORY_CI_NOW_MS": str(NOW), "FACTORY_CI_SYSTEMCTL": str(systemctl),
                    "FACTORY_CI_FALLBACK_URL": f"{self.github.url}/ci-fallback/status",
                    "FACTORY_CI_PODMAN": json.dumps([sys.executable, "-I", str(fake)])}

    def tearDown(self):
        self.github.close()
        self.temp.cleanup()

    def poll(self, now=NOW):
        self.env["FACTORY_CI_NOW_MS"] = str(now)
        result = subprocess.run([sys.executable, "-I", str(here / "ci-snapshot.py")], env=self.env,
                                capture_output=True, text=True, check=False)
        # Whatever GitHub answers, the unit succeeds quietly.
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
        state = self.root / "var/lib/factory-devices"
        published = state / "ci.json"
        self.assertEqual(stat.S_IMODE(published.stat().st_mode), 0o640)
        cache = state / "ci-cache.json"
        self.assertEqual(stat.S_IMODE(cache.stat().st_mode), 0o600)
        for path in (published, cache):
            self.assertNotIn(TOKEN, path.read_text())
            self.assertNotIn("BEGIN", path.read_text())
        self.assertEqual(sorted(p.name for p in state.iterdir()), ["ci-cache.json", "ci.json"])
        snapshot = json.loads(published.read_text())
        self.assertEqual(snapshot["schema"], 1)
        return snapshot

    def test_todays_permissions_degrade_per_section_with_the_missing_permission(self):
        snapshot = self.poll()
        self.assertEqual(snapshot["auth"]["availability"], "available")
        self.assertEqual(snapshot["auth"]["permissions"]["organization_self_hosted_runners"], "write")
        # The JWT is RS256 over header.claims and verifies with the app's public key.
        method, path, headers = self.github.requests[0]
        self.assertEqual((method, path), ("POST", "/app/installations/42/access_tokens"))
        header, claims, signature = headers["Authorization"].removeprefix("Bearer ").split(".")
        pad = lambda s: s + "=" * (-len(s) % 4)
        self.assertEqual(json.loads(base64.urlsafe_b64decode(pad(header))), {"alg": "RS256", "typ": "JWT"})
        self.assertEqual(json.loads(base64.urlsafe_b64decode(pad(claims)))["iss"], "12345")
        public = self.root / "public.pem"
        subprocess.run(["openssl", "rsa", "-in", str(self.credentials / "github-app.pem"), "-pubout", "-out",
                        str(public)], check=True, capture_output=True)
        (self.root / "sig").write_bytes(base64.urlsafe_b64decode(pad(signature)))
        verified = subprocess.run(["openssl", "dgst", "-sha256", "-verify", str(public), "-signature",
                                   str(self.root / "sig")], input=f"{header}.{claims}".encode(), capture_output=True)
        self.assertEqual(verified.returncode, 0, verified.stderr)
        # Only GETs after the token, every one with the installation token.
        self.assertTrue(all(m == "GET" for m, _, _ in self.github.requests[1:]))

        runners = {r["name"]: r for r in snapshot["runners"]["items"]}
        linux = runners["factory-linux-20261231170000-ab12cd"]
        self.assertEqual((linux["local_runner"], linux["group"], linux["ephemeral"]), ("factory-linux", "factory", True))
        self.assertEqual(runners["factory-mac"]["group"], "Default")
        groups = {g["name"]: g for g in snapshot["groups"]["items"]}
        self.assertEqual(groups["factory"]["repos"], ["factory", "wingman"])
        self.assertTrue(groups["factory"]["restricted_to_workflows"])
        self.assertEqual(groups["factory"]["selected_workflows"], [f"{ORG}/factory/.github/workflows/ci.yml@refs/heads/main"])
        self.assertIsNone(groups["Default"]["repos"])

        repos = {r["name"]: r for r in snapshot["repos"]}
        self.assertNotIn("old", repos)  # archived
        self.assertEqual(repos["factory"]["runs"]["availability"], "available")
        wingman = repos["wingman"]
        self.assertTrue(wingman["private"])
        self.assertEqual(wingman["runs"]["availability"], "blocked")
        self.assertIn("Actions: Read", wingman["runs"]["missing_permission"])
        self.assertIn("installed on this repository", wingman["runs"]["missing_permission"])
        variables = repos["factory"]["variables"]
        self.assertEqual(variables["availability"], "blocked")
        self.assertIn("Variables: Read", variables["missing_permission"])
        self.assertIn("actions_variables=read", variables["detail"])
        self.assertIn("Administration: Read", repos["factory"]["actions_permissions"]["missing_permission"])
        self.assertEqual(repos["factory"]["groups"], ["factory"])
        self.assertEqual(snapshot["billing"]["availability"], "blocked")
        self.assertIn("Administration: Read", snapshot["billing"]["missing_permission"])

        # The queued job waits 20 min while an idle, online runner in an allowed group matches.
        queue = snapshot["queue"]
        self.assertEqual(queue["availability"], "partial")
        self.assertIn("wingman", queue["detail"])
        (job,) = queue["items"]
        self.assertEqual((job["repo"], job["name"], job["wait_ms"]), ("factory", "check", 20 * MIN))
        self.assertEqual(job["candidates"], ["factory-linux-20261231170000-ab12cd"])
        self.assertEqual(job["candidate_groups"], ["factory"])
        self.assertTrue(job["stuck"])
        self.assertFalse(job["no_runner"])

        runs = [r for r in snapshot["runs"] if r["repo"] == "factory"]
        self.assertEqual(len(runs), 4)
        stats = repos["factory"]["stats"]
        self.assertEqual(stats["success_rate"], round(2 / 3, 4))
        # Each run's job finishes 4 min after the run starts; updated_at (4-6 min) is not the end.
        self.assertEqual({r["id"]: r["duration_ms"] for r in runs}, {101: None, 90: 4 * MIN, 91: 4 * MIN, 92: 4 * MIN})
        self.assertEqual(stats["avg_duration_ms"], 4 * MIN)
        kinds = {r["id"]: r["runner_kind"] for r in runs}
        self.assertEqual((kinds[90], kinds[91]), ("self_hosted", "github_hosted"))
        routing = repos["factory"]["routing"]["linux"]
        self.assertEqual(routing["observed"], ["factory-linux", "github_hosted"])
        self.assertEqual(routing["latest"], "factory-linux")
        self.assertEqual(snapshot["installation"]["repos"], [])

        local = snapshot["local"]
        units = {u["unit"]: u for u in local["units"]}
        self.assertEqual(units["amp-runner.service"]["n_restarts"], 2)
        self.assertEqual(units["amp-runner.service"]["since_ms"], 1_798_730_000_000)
        # The slot units systemd lists, in slot order, then amp-runner; the retired single
        # factory-linux-runner.service is no longer read.
        self.assertEqual([u["unit"] for u in local["units"]],
                         ["factory-linux-runner@1.service", "factory-linux-runner@2.service",
                          "factory-linux-runner@10.service", "amp-runner.service"])
        self.assertEqual(units["factory-linux-runner@2.service"]["active_state"], "active")
        self.assertEqual(units["factory-linux-runner@10.service"]["n_restarts"], 5)
        self.assertEqual((units["factory-linux-runner@2.service"]["cpus"],
                          units["factory-linux-runner@2.service"]["memory"]), ("3", "6g"))
        self.assertIsNone(units["amp-runner.service"]["cpus"])
        fallback = snapshot["fallback"]
        self.assertEqual(fallback["url"], f"{self.github.url}/ci-fallback/status")
        self.assertEqual({k: fallback[k] for k in ("availability", "mode", "fallback_active", "last_check_at_ms",
                                                   "last_check_online", "last_check_error", "last_flip_at_ms",
                                                   "managed", "switched_to_hosted")},
                         {"availability": "available", "mode": "hosted", "fallback_active": True,
                          "last_check_at_ms": NOW - 5 * MIN + 10_349, "last_check_online": 0,
                          "last_check_error": None, "last_flip_at_ms": NOW - 15 * MIN, "managed": 9,
                          "switched_to_hosted": 8})
        self.assertEqual((local["podman"]["containers_total"], local["podman"]["job_containers"],
                          local["podman"]["running"]), (3, 2, 1))
        self.assertEqual(local["podman"]["df"]["images"]["bytes"], 2_000_000_000)
        self.assertEqual(local["podman"]["df"]["containers"]["bytes"], 12_000_000)
        self.assertEqual(snapshot["rate"]["remaining"], 4990)
        self.assertGreater(snapshot["rate"]["requests_this_poll"], 0)

    def test_granted_access_lights_up_on_the_next_poll_and_etags_save_requests(self):
        first = self.poll()
        self.assertEqual({r["name"]: r for r in first["repos"]}["wingman"]["runs"]["availability"], "blocked")
        self.github.requests.clear()
        # Devon grants Actions, Variables and Administration read and adds wingman a minute later.
        self.github.granted = True
        second = self.poll(NOW + MIN)
        repos = {r["name"]: r for r in second["repos"]}
        self.assertEqual(repos["wingman"]["runs"]["availability"], "available")
        self.assertTrue(repos["wingman"]["installed"])
        self.assertEqual(repos["factory"]["variables"]["linux_runner"], '["ubuntu-latest"]')
        self.assertEqual(repos["factory"]["actions_permissions"]["allowed_actions"], "all")
        routing = repos["factory"]["routing"]["linux"]
        self.assertEqual(routing["variable_target"], "github_hosted")
        self.assertTrue(routing["mismatch"])
        self.assertIn("factory-linux", routing["detail"])
        self.assertEqual(second["queue"]["availability"], "available")
        billing = second["billing"]
        self.assertEqual(billing["availability"], "available")
        self.assertEqual(billing["items"], [{"sku": "Actions Linux", "unit": "minutes", "quantity": 150.0,
                                             "gross_usd": 1.2, "discount_usd": 1.2, "net_usd": 0.0}])
        self.assertEqual(second["installation"]["repos"], ["wingman"])
        # The unchanged runner list came back as 304 with the stored ETag.
        self.assertGreaterEqual(self.github.etag_hits, 1)
        self.assertGreaterEqual(second["rate"]["not_modified_this_poll"], 1)
        # A blocked repository is not retried every minute while access is unchanged.
        self.github.granted = False
        self.github.requests.clear()
        third = self.poll(NOW + 2 * MIN)
        self.poll(NOW + 3 * MIN)
        wingman_runs = [p for _, p, _ in self.github.requests if p.startswith(f"/repos/{ORG}/wingman/actions/runs")]
        self.assertTrue(wingman_runs)  # the fingerprint changed back at third: one retry
        self.github.requests.clear()
        self.poll(NOW + 4 * MIN)
        self.assertFalse([p for _, p, _ in self.github.requests if p.startswith(f"/repos/{ORG}/wingman/")])
        self.assertEqual({r["name"]: r for r in third["repos"]}["wingman"]["runs"]["availability"], "blocked")

    def test_secondary_limit_backs_off_and_republishes_the_last_reading(self):
        first = self.poll()
        self.github.limit_runners = True
        limited = self.poll(NOW + MIN)
        self.assertEqual(limited["runners"]["availability"], "rate_limited")
        self.assertEqual(limited["rate"]["backoff_until_ms"], NOW + MIN + 120_000)
        self.github.requests.clear()
        held = self.poll(NOW + 2 * MIN)
        # Backing off GitHub still reads the fallback Worker, which is not GitHub.
        self.assertEqual([r[1] for r in self.github.requests], ["/ci-fallback/status"])
        self.assertEqual(held["fallback"]["availability"], "available")
        self.assertIn("rate limit", held["errors"][0])
        self.assertEqual(held["github_observed_at_ms"], NOW + MIN)
        self.assertEqual(held["local"]["podman"]["job_containers"], 2)
        self.github.limit_runners = False
        after = self.poll(NOW + 4 * MIN)
        self.assertEqual(after["runners"]["availability"], "available")
        self.assertEqual(after["github_observed_at_ms"], NOW + 4 * MIN)
        self.assertEqual(len(after["runners"]["items"]), len(first["runners"]["items"]))

    def add_late_updated_runs(self):
        """env-sync run 32183762801: started 2026-08-18T20:42:28Z, updated_at moved to 2026-12-14."""
        base = self.github.runs()[1]
        started, updated = "2026-08-18T20:42:28Z", "2026-12-14T11:22:43Z"
        job = {"run_id": 80, "run_attempt": 1, "name": "sync", "status": "completed", "conclusion": "success",
               "labels": ["ubuntu-latest"], "runner_name": "GitHub Actions 3", "runner_group_name": "GitHub Actions",
               "created_at": started, "started_at": "2026-08-18T20:42:31Z", "completed_at": "2026-08-18T20:44:28Z"}
        self.github.extra_runs = [
            {**base, "id": 80, "created_at": started, "run_started_at": started, "updated_at": updated},
            # A run with 150 jobs, of which one page of 100 is returned.
            {**base, "id": 81, "created_at": iso(NOW - 9 * 60 * MIN), "run_started_at": iso(NOW - 9 * 60 * MIN),
             "updated_at": iso(NOW - 60 * MIN)},
            # Every job skipped: nothing ran.
            {**base, "id": 82, "created_at": iso(NOW - 10 * 60 * MIN), "run_started_at": iso(NOW - 10 * 60 * MIN),
             "updated_at": iso(NOW - 10 * 60 * MIN + MIN)},
        ]
        self.github.extra_jobs = {
            80: [{**job, "id": 800},
                 # Skipped and never-run jobs finish "later" but do not end the run.
                 {**job, "id": 801, "conclusion": "skipped", "runner_name": None,
                  "started_at": "2026-12-14T11:22:43Z", "completed_at": "2026-12-14T11:22:43Z"},
                 {**job, "id": 802, "conclusion": "cancelled", "runner_name": None,
                  "started_at": "2026-08-18T20:42:29Z", "completed_at": "2026-08-18T21:30:00Z"}],
            81: [{**job, "id": 8100 + i, "run_id": 81, "started_at": iso(NOW - 9 * 60 * MIN),
                  "completed_at": iso(NOW - 9 * 60 * MIN + 2 * MIN)} for i in range(100)],
            82: [{**job, "id": 820, "run_id": 82, "conclusion": "skipped", "runner_name": None,
                  "started_at": iso(NOW - 10 * 60 * MIN), "completed_at": iso(NOW - 10 * 60 * MIN)}],
        }
        self.github.totals = {81: 150}

    def test_run_duration_comes_from_jobs_not_updated_at(self):
        self.add_late_updated_runs()
        snapshot = self.poll()
        durations = {r["id"]: r["duration_ms"] for r in snapshot["runs"]}
        # 20:42:28 to 20:44:28, not 117.6 days to updated_at.
        self.assertEqual(durations[80], 2 * MIN)
        self.assertIsNone(durations[81])  # partial job list
        self.assertIsNone(durations[82])  # no job ran
        stats = {r["name"]: r for r in snapshot["repos"]}["factory"]["stats"]
        self.assertEqual(stats["avg_duration_ms"], (3 * 4 * MIN + 2 * MIN) // 4)

    def test_deleted_runs_and_day_old_queued_jobs_leave_the_queue(self):
        def ghost(run_id, created):
            run = {**self.github.runs()[0], "id": run_id, "name": "pages build and deployment",
                   "created_at": iso(created), "run_started_at": iso(created), "updated_at": iso(created)}
            job = {"id": run_id * 10 + 1, "run_id": run_id, "name": "build", "status": "queued",
                   "conclusion": None, "labels": ["ubuntu-latest"], "runner_name": None,
                   "runner_group_name": None, "created_at": iso(created), "started_at": None,
                   "completed_at": None, "html_url": f"https://github.com/x/job/{run_id * 10 + 1}"}
            return run, [job]
        (fresh, fresh_jobs), (old, old_jobs) = ghost(201, NOW - 20 * MIN), ghost(202, NOW - 136 * 24 * 60 * MIN)
        self.github.extra_runs = [fresh, old]
        self.github.extra_jobs = {201: fresh_jobs, 202: old_jobs}
        self.github.granted = True
        queued = lambda snapshot: sorted(item["id"] for item in snapshot["queue"]["items"])
        asked = lambda part: sum(1 for _, path, _ in self.github.requests if part in path)
        # A job queued 136 days is checked once directly, never listed; GitHub no longer has it.
        snapshot = self.poll()
        self.assertEqual(queued(snapshot), [1001, 2011])
        self.assertEqual(asked("/actions/jobs/2021"), 1)
        # GitHub deletes run 201 while its status list still names it: its jobs 404, so the
        # cached "queued" list is dropped instead of reused, and the run is not asked again.
        self.github.deleted.add(201)
        snapshot = self.poll(NOW + MIN)
        self.assertEqual(queued(snapshot), [1001])
        self.assertFalse({2011, 2021} & {job["id"] for job in snapshot["jobs"]})
        self.assertFalse({201, 202} & {run["id"] for run in snapshot["runs"]})
        before = asked("/actions/runs/201/jobs"), asked("/actions/runs/202/jobs")
        snapshot = self.poll(NOW + 2 * MIN)
        self.assertEqual(queued(snapshot), [1001])
        self.assertEqual((asked("/actions/runs/201/jobs"), asked("/actions/runs/202/jobs")), before)
        self.assertEqual(asked("/actions/jobs/2021"), 1)

    def test_stored_readings_are_recomputed(self):
        self.add_late_updated_runs()
        self.poll()
        state = self.root / "var/lib/factory-devices"
        cache_path = state / "ci-cache.json"
        # The cache as the previous collector left it: no totals.
        cache = json.loads(cache_path.read_text())
        for entry in cache["jobs"].values():
            entry.pop("total")
        cache_path.write_text(json.dumps(cache))
        self.github.requests.clear()
        refreshed = self.poll(NOW + MIN)
        fetched = {p.split("/")[6] for _, p, _ in self.github.requests if p.endswith("/jobs?per_page=100&filter=latest")}
        # Only the list that may be partial (100 jobs) and the unfinished run are fetched again.
        self.assertEqual(fetched, {"81", "101"})
        self.assertEqual({r["id"]: r["duration_ms"] for r in refreshed["runs"]}[80], 2 * MIN)
        self.assertIsNone({r["id"]: r["duration_ms"] for r in refreshed["runs"]}[81])

        # ci.json as the previous collector wrote it: durations to updated_at, jobs without attempts.
        published = json.loads((state / "ci.json").read_text())
        for run in published["runs"]:
            if run["status"] == "completed":
                run["duration_ms"] = run["updated_ms"] - run["started_ms"]
        for job in published["jobs"]:
            job.pop("run_attempt")
        factory = {r["name"]: r for r in published["repos"]}["factory"]
        factory["stats"]["avg_duration_ms"] = 12_345_678_901
        (state / "ci.json").write_text(json.dumps(published))
        # A rate-limit backoff republishes that reading: its durations are recomputed from its jobs.
        cache = json.loads(cache_path.read_text())
        cache.update(backoff_until_ms=NOW + 30 * MIN, backoff_reason="test")
        cache_path.write_text(json.dumps(cache))
        self.github.requests.clear()
        held = self.poll(NOW + 2 * MIN)
        self.assertEqual([r[1] for r in self.github.requests], ["/ci-fallback/status"])
        durations = {r["id"]: r["duration_ms"] for r in held["runs"]}
        # Run 81's stored value cannot be checked against one page of its jobs: cleared, not guessed.
        self.assertEqual((durations[80], durations[90], durations[81], durations[82]), (2 * MIN, 4 * MIN, None, None))
        self.assertEqual({r["name"]: r for r in held["repos"]}["factory"]["stats"]["avg_duration_ms"],
                         (3 * 4 * MIN + 2 * MIN) // 4)

    def test_missing_credentials_and_unreachable_github_still_publish(self):
        for name in ("github-app.pem", "github-app-id", "github-app-installation-id"):
            (self.credentials / name).unlink()
        missing = self.poll()
        self.assertEqual(missing["auth"]["availability"], "not_configured")
        self.assertNotIn("runners", missing)
        self.assertEqual(missing["local"]["podman"]["job_containers"], 2)
        self.env["FACTORY_CI_CREDENTIALS"] = str(self.root / "nowhere")
        self.env["FACTORY_CI_API"] = "http://127.0.0.1:9"
        self.env["FACTORY_CI_FALLBACK_URL"] = "http://127.0.0.1:9/status"
        unreachable = self.poll()
        self.assertEqual(unreachable["auth"]["availability"], "not_configured")
        self.assertEqual(unreachable["fallback"]["availability"], "error")
        self.assertIn("fallback status unreadable", unreachable["fallback"]["detail"])


class HelperTest(unittest.TestCase):
    def setUp(self):
        self.ci = load()

    def test_runner_identity_and_job_kinds(self):
        ci = self.ci
        self.assertEqual(ci.local_runner("factory-linux-20261231170000-ab12cd"), "factory-linux")
        self.assertIsNone(ci.local_runner("factory-linux-blue"))
        self.assertEqual(ci.local_runner("factory-linux-s3-20270101185719-0a07e4"), "factory-linux")
        self.assertIsNone(ci.local_runner("factory-linux-php"))
        self.assertEqual(ci.local_runner("mac-mini-2"), "factory-mac")
        self.assertEqual(ci.local_runner("black-mac"), "black-mac")
        self.assertEqual(ci.job_kind({"runner_group_name": "GitHub Actions", "labels": ["ubuntu-latest"]}), "github_hosted")
        self.assertEqual(ci.job_kind({"runner_group_name": "Default", "labels": ["blacksmith-4vcpu-ubuntu-2404"],
                                      "runner_name": "blacksmith-abc"}), "blacksmith")
        self.assertEqual(ci.job_kind({"runner_group_name": "Default", "labels": ["self-hosted", "black-mac"]}), "self_hosted")
        self.assertEqual(ci.job_kind({"labels": ["ubuntu-24.04"]}), "github_hosted")
        self.assertEqual(ci.job_kind({"labels": ["factory-linux"]}), "unknown")
        self.assertEqual(ci.target('["self-hosted","factory-linux"]'), "factory-linux")
        self.assertEqual(ci.target("ubuntu-latest"), "github_hosted")
        self.assertEqual(ci.target("blacksmith-4vcpu-ubuntu-2404"), "other")
        self.assertIsNone(ci.target(""))
        self.assertEqual(ci.target({"runner_name": "black-mac", "labels": ["self-hosted"]}), "black-mac")
        self.assertIsNone(ci.iso_ms("yesterday"))
        self.assertEqual(ci.iso_ms("2026-12-31T17:20:00Z"), NOW)
        self.assertEqual(ci.iso_ms("2026-12-31T17:20:00.000+00:00"), NOW)

    def test_run_duration_uses_the_latest_attempts_jobs_that_ran(self):
        ci = self.ci
        job = lambda attempt, start, end, **extra: {"run_attempt": attempt, "status": "completed", "conclusion": "success",
                                                    "runner_name": "r", "started_ms": start, "completed_ms": end, **extra}
        # Re-run of failed jobs: attempt 1's passing job stays in the latest list but is not this attempt.
        rerun = [job(1, 0, 10 * MIN), job(2, 60 * MIN, 65 * MIN)]
        self.assertEqual(ci.run_duration({"status": "completed", "attempt": 2, "started_ms": 59 * MIN}, rerun), 6 * MIN)
        self.assertEqual(ci.run_duration({"status": "completed", "attempt": 2, "started_ms": None}, rerun), 5 * MIN)
        self.assertEqual(ci.run_duration({"status": "completed", "attempt": None, "started_ms": None}, rerun), 65 * MIN)
        done = {"status": "completed", "attempt": 1, "started_ms": 0}
        self.assertIsNone(ci.run_duration({**done, "status": "in_progress"}, [job(1, 0, MIN)]))
        self.assertIsNone(ci.run_duration(done, None))
        self.assertIsNone(ci.run_duration(done, []))
        self.assertIsNone(ci.run_duration(done, [job(1, 0, MIN), job(1, MIN, None, status="in_progress")]))
        self.assertIsNone(ci.run_duration(done, [job(1, 0, None)]))
        self.assertIsNone(ci.run_duration({**done, "started_ms": 2 * MIN}, [job(1, 0, MIN)]))
        self.assertEqual(ci.run_duration(done, [job(1, 0, MIN), job(1, 0, 9 * MIN, conclusion="skipped")]), MIN)
        self.assertEqual(ci.average_duration([{**done, "duration_ms": MIN}, {**done, "duration_ms": None},
                                              {**done, "status": "in_progress", "duration_ms": 9 * MIN}]), MIN)

    def test_candidates_respect_labels_groups_public_repos_and_workflows(self):
        ci = self.ci
        groups = {
            1: {"visibility": "all", "allows_public_repositories": False, "restricted_to_workflows": False},
            3: {"visibility": "selected", "repos": ["factory"], "allows_public_repositories": True,
                "restricted_to_workflows": True,
                "selected_workflows": [f"{ORG}/factory/.github/workflows/ci.yml@refs/heads/main"]},
            4: {"visibility": "selected", "repos": None, "allows_public_repositories": True,
                "restricted_to_workflows": False},
        }
        runner = lambda name, gid, labels, scope="org", repo=None: {
            "name": name, "group_id": gid, "labels": labels, "scope": scope, "repo": repo}
        runners = [runner("a", 1, ["self-hosted", "linux"]), runner("b", 3, ["self-hosted", "Linux", "factory-linux"]),
                   runner("c", 4, ["self-hosted", "linux"]), runner("d", 1, ["self-hosted", "black-mac"], "repo", "ranger-stations")]
        job = {"labels": ["self-hosted", "linux"]}
        names = lambda found: [r["name"] for r in found]
        # Public repository: the Default group does not allow public repositories.
        self.assertEqual(names(ci.candidates(job, "factory", True, ".github/workflows/ci.yml", runners, groups)), ["b", "c"])
        # A workflow outside the restricted list cannot use group 3.
        self.assertEqual(names(ci.candidates(job, "factory", True, ".github/workflows/deploy.yml", runners, groups)), ["c"])
        # Private repository outside group 3's list; group 4's list is unknown, so it may match.
        self.assertEqual(names(ci.candidates(job, "wingman", False, ".github/workflows/ci.yml", runners, groups)), ["a", "c"])
        # Repository runners serve only their repository; labels must all match.
        self.assertEqual(names(ci.candidates({"labels": ["self-hosted", "black-mac"]}, "ranger-stations", False, "", runners, groups)), ["d"])
        self.assertEqual(names(ci.candidates({"labels": ["self-hosted", "black-mac"]}, "wingman", False, "", runners, groups)), [])
        self.assertEqual(names(ci.candidates({"labels": []}, "wingman", False, "", runners, groups)), [])


if __name__ == "__main__":
    unittest.main()
