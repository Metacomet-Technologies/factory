#!/usr/bin/env python3
"""Publish GitHub Actions CI state for the kiosk's /ci page. Read-only on GitHub.

Runs as root from factory-ci.timer every minute. It mints a GitHub App JWT with
the root-only factory-runners key (openssl, RS256), exchanges it for an
installation token (the only POST), and makes GET requests with that token
only: never gh CLI credentials or PATs. The token is never written anywhere.

Writes /var/lib/factory-devices/ci.json (root:factory-api 0640, atomic) and
keeps its request cache in ci-cache.json (root 0600: ETags, cached bodies,
schedules, request log; no credentials). Conditional requests (If-None-Match)
keep unchanged lists free; rate-limit headers and secondary limits back off.
Every section carries its availability and, when GitHub refuses it, the
permission that is missing, so sections light up on the next poll after
access is granted.

A failure of any kind is recorded in the snapshot and the unit still exits 0,
so the devices deploy never rolls back other helpers because of GitHub.

Test hooks: FACTORY_DEVICES_ROOT (fake root), FACTORY_CI_API (GitHub API base
URL), FACTORY_CI_CREDENTIALS (credential directory), FACTORY_CI_NOW_MS (clock),
FACTORY_CI_PODMAN (JSON argv replacing podman, run without runuser),
FACTORY_CI_SYSTEMCTL (systemctl path) and FACTORY_CI_FALLBACK_URL (the fallback
Worker's status URL).
"""

import base64
import datetime
import importlib.util
import json
import os
import pwd
import re
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

# -I deliberately excludes the script directory from sys.path.
spec = importlib.util.spec_from_file_location(
    "factory_devices_smart", Path(__file__).resolve().with_name("smart-snapshot.py")
)
smart = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smart)

ORG = "Metacomet-Technologies"
API = "https://api.github.com"
CREDENTIALS = "/etc/factory-linux-runner"
SCHEMA = 1
TIMEOUT = 10
# One oneshot run must finish well inside the 60 s timer interval.
DEADLINE_S = 40
# Requests that GitHub counts (not 304s) in any rolling hour; well under 5000.
HOURLY_BUDGET = 2400
# Below this many remaining primary-limit requests, only runners and groups refresh.
LOW_REMAINING = 300
RECENT_RUNS = 10
RUN_PAGE = 20
STUCK_MS = 15 * 60_000
# GitHub fails a job that waits 24 h for a runner, so one queued longer is a leftover: it is
# checked once directly and never shown, timed or alerted on.
MAX_QUEUED_MS = 24 * 3_600_000
# Deleted runs and checked leftovers are remembered this long, so a list that still names
# them costs no request.
GONE_KEEP_MS = 7 * 24 * 3_600_000
BLOCKED_RETRY_S = 600
CAP = 4 * 1_048_576
# factory-gpu's Linux slots are factory-linux-runner@1..N, discovered every poll.
SLOT_UNITS = "factory-linux-runner@*.service"
UNITS = ("amp-runner.service",)
RUNNER_USER = "gha-runner"
# Slot N registers factory-linux-s<N>-<timestamp>-<hex> for each job; older names had no slot.
EPHEMERAL = re.compile(r"^factory-linux-(?:s\d+-)?\d{6,}-[0-9a-f]{4,}$")
# The factory-ci-fallback Worker's public status: no credentials, no repository names.
FALLBACK_URL = "https://factory-ci-fallback.metacomet.workers.dev/status"
FALLBACK_TIMEOUT = 5
HOSTED = re.compile(r"^(ubuntu|windows|macos)-")

# The permission each refused endpoint needs, phrased as the GitHub App settings show it.
NEEDS = {
    "runs": "Repository permissions → Actions: Read, with the app installed on this repository",
    "jobs": "Repository permissions → Actions: Read, with the app installed on this repository",
    "variables": "Repository permissions → Variables: Read, with the app installed on this repository",
    "repo_permissions": "Repository permissions → Administration: Read, with the app installed on this repository",
    "repo_runners": "Repository permissions → Administration: Read, with the app installed on this repository",
    "runners": "Organization permissions → Self-hosted runners: Read",
    "groups": "Organization permissions → Self-hosted runners: Read",
    "billing": "Organization permissions → Administration: Read (enhanced billing usage report)",
}


class Blocked(Exception):
    def __init__(self, status, message, accepted):
        super().__init__(message)
        self.status = status
        self.message = message
        self.accepted = accepted


class Limited(Exception):
    pass


class OutOfBudget(Exception):
    pass


def now_ms() -> int:
    fixed = os.environ.get("FACTORY_CI_NOW_MS")
    return int(fixed) if fixed else int(time.time() * 1000)


def iso_ms(value):
    """GitHub's ISO 8601 timestamps as epoch milliseconds; anything else is None."""
    if not isinstance(value, str) or not value:
        return None
    try:
        parsed = datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None:
        return None
    return int(parsed.timestamp() * 1000)


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def jwt(app_id: str, key: Path, at_s: int) -> str:
    header = b64url(json.dumps({"alg": "RS256", "typ": "JWT"}, separators=(",", ":")).encode())
    claims = b64url(json.dumps({"iat": at_s - 60, "exp": at_s + 540, "iss": app_id},
                               separators=(",", ":")).encode())
    signing = f"{header}.{claims}".encode()
    result = subprocess.run(["openssl", "dgst", "-sha256", "-sign", str(key)], input=signing,
                            capture_output=True, timeout=TIMEOUT, check=False,
                            env={"PATH": os.environ.get("PATH", "/usr/bin:/bin")})
    if result.returncode != 0 or not result.stdout:
        raise RuntimeError("openssl could not sign the GitHub App JWT")
    return f"{header}.{claims}.{b64url(result.stdout)}"


class Client:
    """GitHub REST with ETags, a rolling request budget and rate-limit backoff."""

    def __init__(self, base: str, cache: dict, started: float):
        self.base = base.rstrip("/")
        self.cache = cache
        self.token = None
        self.started = started
        self.rate = cache.setdefault("rate", {})
        self.log = [t for t in cache.get("requests", []) if t > now_ms() - 3_600_000]
        cache["requests"] = self.log
        self.etags = cache.setdefault("etags", {})
        self.counted = 0
        self.cached = 0

    def remaining(self):
        value = self.rate.get("remaining")
        return value if isinstance(value, int) else None

    def low(self) -> bool:
        """Only essential reads run: the hour's budget or GitHub's limit is nearly spent."""
        remaining = self.remaining()
        return len(self.log) >= HOURLY_BUDGET * 0.9 or (remaining is not None and remaining < LOW_REMAINING)

    def request(self, method: str, path: str, auth: str, body=None, conditional=True):
        if time.monotonic() - self.started > DEADLINE_S:
            raise OutOfBudget("deadline")
        if self.cache.get("backoff_until_ms", 0) > now_ms():
            raise Limited("backing off")
        if len(self.log) >= HOURLY_BUDGET:
            raise OutOfBudget("hourly budget")
        headers = {
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
            "User-Agent": "factory-ci-snapshot",
            "Authorization": f"Bearer {auth}",
        }
        cached = self.etags.get(path) if conditional and method == "GET" else None
        if cached:
            headers["If-None-Match"] = cached["etag"]
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(self.base + path, data=data, headers=headers, method=method)
        status, reply_headers, payload = 0, {}, b""
        try:
            with urllib.request.urlopen(request, timeout=TIMEOUT) as response:
                status, reply_headers, payload = response.status, response.headers, response.read(CAP + 1)
        except urllib.error.HTTPError as error:
            status, reply_headers = error.code, error.headers
            try:
                payload = error.read(CAP + 1)
            except OSError:
                payload = b""
        self.note_rate(reply_headers)
        if status == 304 and cached:
            self.cached += 1
            return cached["body"]
        self.log.append(now_ms())
        self.counted += 1
        try:
            parsed = json.loads(payload) if payload and len(payload) <= CAP else None
        except (json.JSONDecodeError, UnicodeDecodeError):
            parsed = None
        message = parsed.get("message", "") if isinstance(parsed, dict) else ""
        if status in (403, 429) and (
            reply_headers.get("retry-after") or "rate limit" in message.lower()
            or reply_headers.get("x-ratelimit-remaining") == "0"
        ):
            self.back_off(reply_headers, message)
            raise Limited(message or f"HTTP {status}")
        if status >= 400 or status == 0:
            raise Blocked(status, (message or f"HTTP {status}")[:200],
                          (reply_headers.get("x-accepted-github-permissions") or "")[:200] or None)
        if parsed is None and status != 204:
            raise Blocked(status, "answer is not JSON", None)
        etag = reply_headers.get("etag")
        if method == "GET" and conditional and etag and len(payload) < 1_048_576:
            self.etags[path] = {"etag": etag, "body": parsed}
        return parsed

    def note_rate(self, headers):
        for key in ("limit", "remaining", "used", "reset"):
            value = headers.get(f"x-ratelimit-{key}") if headers else None
            if value is not None and value.isdigit():
                self.rate[key] = int(value)

    def back_off(self, headers, message):
        retry = headers.get("retry-after") if headers else None
        if retry and retry.isdigit():
            wait = int(retry)
        elif headers and headers.get("x-ratelimit-remaining") == "0" and (headers.get("x-ratelimit-reset") or "").isdigit():
            wait = max(60, int(headers["x-ratelimit-reset"]) - now_ms() // 1000)
        else:
            # Secondary limit without a hint: one minute, doubling while it repeats, at most 30 min.
            previous = self.cache.get("backoff_s", 0)
            wait = min(1800, max(60, previous * 2))
        self.cache["backoff_s"] = wait
        self.cache["backoff_until_ms"] = now_ms() + wait * 1000
        self.cache["backoff_reason"] = (message or "rate limited")[:200]

    def get(self, path, conditional=True):
        return self.request("GET", path, self.token, conditional=conditional)

    def pages(self, path, key, limit=5):
        """Every item of a paginated list (per_page=100), at most `limit` pages."""
        items = []
        separator = "&" if "?" in path else "?"
        for page in range(1, limit + 1):
            body = self.get(f"{path}{separator}per_page=100&page={page}")
            batch = body.get(key) if isinstance(body, dict) else None
            if not isinstance(batch, list):
                raise Blocked(200, f"answer has no {key} list", None)
            items.extend(batch)
            total = body.get("total_count") if isinstance(body, dict) else None
            if len(batch) < 100 or (isinstance(total, int) and len(items) >= total):
                break
        return items


def section(availability="available", **extra):
    return {"availability": availability, "missing_permission": None, "detail": None, **extra}


def refused(error, need, **extra):
    """A section GitHub refused: blocked on a permission, or an error."""
    if isinstance(error, Limited):
        return section("rate_limited", detail=str(error), **extra)
    if isinstance(error, OutOfBudget):
        return section("deferred", detail=f"skipped this poll: {error}", **extra)
    blocked = error.status in (401, 403, 404)
    result = section("blocked" if blocked else "error", **extra)
    result["missing_permission"] = need if blocked else None
    accepted = f"; GitHub says it accepts: {error.accepted}" if error.accepted else ""
    result["detail"] = f"HTTP {error.status}: {error.message}{accepted}"
    return result


def due(cache, key, every_s, fingerprint):
    """True when `key` was last fetched more than `every_s` ago, or access changed since."""
    entry = cache.setdefault("schedule", {}).get(key)
    if not entry:
        return True
    if entry.get("fingerprint") != fingerprint:
        return True
    return now_ms() - entry.get("at_ms", 0) >= every_s * 1000


def done(cache, key, fingerprint, value):
    cache.setdefault("schedule", {})[key] = {"at_ms": now_ms(), "fingerprint": fingerprint}
    cache.setdefault("values", {})[key] = value
    return value


def remembered(cache, key):
    return cache.setdefault("values", {}).get(key)


def scheduled(cache, client, key, every_s, fingerprint, fetch, need, blocked_every_s=BLOCKED_RETRY_S):
    """fetch() on its schedule, else the remembered result; refusals retry less often."""
    previous = remembered(cache, key)
    interval = blocked_every_s if previous and previous.get("availability") == "blocked" else every_s
    if previous is not None and not due(cache, key, interval, fingerprint):
        return previous
    if previous is not None and client.low():
        return previous
    try:
        return done(cache, key, fingerprint, fetch())
    except (Blocked, Limited, OutOfBudget) as error:
        if isinstance(error, (Limited, OutOfBudget)) and previous is not None:
            return previous
        if isinstance(error, (Limited, OutOfBudget)):
            return refused(error, need)
        return done(cache, key, fingerprint, refused(error, need))


def labels_of(runner):
    return [label.get("name") for label in runner.get("labels", []) if isinstance(label, dict) and isinstance(label.get("name"), str)]


def local_runner(name):
    """The factory host a runner name belongs to, if any."""
    if not isinstance(name, str):
        return None
    if name == "factory-linux" or EPHEMERAL.match(name):
        return "factory-linux"
    if name.startswith("black-mac"):
        return "black-mac"
    if name.startswith("factory-mac") or name.startswith("mac-mini"):
        return "factory-mac"
    return None


def runner_entry(runner, scope, repo=None):
    # Repository runners report their repository's own group ids (1 is its Default).
    return {
        "id": runner.get("id"),
        "name": runner.get("name"),
        "os": runner.get("os"),
        "status": runner.get("status"),
        "busy": bool(runner.get("busy")),
        "labels": labels_of(runner),
        "group_id": runner.get("runner_group_id"),
        "group": "Default" if scope == "repo" and runner.get("runner_group_id") == 1 else None,
        "scope": scope,
        "repo": repo,
        "ephemeral": bool(runner.get("ephemeral")) or bool(EPHEMERAL.match(runner.get("name") or "")),
        "local_runner": local_runner(runner.get("name")),
        "version": runner.get("version"),
        "current_job": None,
    }


def job_kind(job):
    """github_hosted, blacksmith or self_hosted for a job GitHub assigned; else from labels."""
    group = job.get("runner_group_name")
    name = job.get("runner_name") or ""
    labels = [label.lower() for label in job.get("labels") or [] if isinstance(label, str)]
    if any(label.startswith("blacksmith") for label in labels) or name.lower().startswith("blacksmith"):
        return "blacksmith"
    if group == "GitHub Actions":
        return "github_hosted"
    if group or "self-hosted" in labels:
        return "self_hosted"
    if labels and all(HOSTED.match(label) or label in ("ubuntu-latest", "windows-latest", "macos-latest") for label in labels):
        return "github_hosted"
    return "unknown"


def target(job_or_value):
    """factory-linux, factory-mac, black-mac, github_hosted, other or None for a value or a job."""
    if isinstance(job_or_value, dict):
        named = local_runner(job_or_value.get("runner_name"))
        if named:
            return named
        kind = job_kind(job_or_value)
        if kind == "github_hosted":
            return "github_hosted"
        text = " ".join(job_or_value.get("labels") or [])
        if kind == "unknown" and not text:
            return None
    else:
        text = job_or_value if isinstance(job_or_value, str) else ""
        if not text.strip():
            return None
    lowered = text.lower()
    for name in ("factory-linux", "factory-mac", "black-mac"):
        if name in lowered:
            return name
    if HOSTED.search(lowered) or re.search(r"(^|[\s\"'\[,])(ubuntu|windows|macos)-", lowered):
        return "github_hosted"
    return "other"


def is_mac(job):
    labels = " ".join(job.get("labels") or []).lower()
    return "mac" in labels or (job.get("runner_name") or "").lower().find("mac") >= 0


def workflow_allowed(group, repo, path):
    if not group.get("restricted_to_workflows"):
        return True
    prefix = f"{ORG}/{repo}/{path}@".lower()
    return any(isinstance(w, str) and w.lower().startswith(prefix) for w in group.get("selected_workflows") or [])


def group_allows(group, repo, public, path):
    """True, False, or None when the group's repository list is not readable."""
    if group is None:
        return None
    if public and not group.get("allows_public_repositories"):
        return False
    if not workflow_allowed(group, repo, path or ""):
        return False
    if group.get("visibility") == "all":
        return True
    repos = group.get("repos")
    if repos is None:
        return None
    return repo in repos


def candidates(job, repo, public, path, runners, groups):
    wanted = {label.lower() for label in job.get("labels") or [] if isinstance(label, str)}
    found = []
    for runner in runners:
        have = {label.lower() for label in runner.get("labels") or []}
        if not wanted or not wanted <= have:
            continue
        if runner.get("scope") == "repo":
            allowed = runner.get("repo") == repo
        else:
            allowed = group_allows(groups.get(runner.get("group_id")), repo, public, path)
        if allowed is False:
            continue
        found.append(runner)
    return found


def slot_units(command):
    """factory-linux-runner@N units systemd knows, in slot order; a failed listing is none."""
    try:
        result = subprocess.run(
            [command, "list-units", "--all", "--plain", "--no-legend", "--no-pager", SLOT_UNITS],
            capture_output=True, text=True, timeout=TIMEOUT, check=False,
            env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LC_ALL": "C"})
    except (OSError, subprocess.TimeoutExpired):
        return []
    names = {line.split()[0] for line in result.stdout.splitlines() if line.strip()} if result.returncode == 0 else set()
    slots = [n for n in names if re.match(r"^factory-linux-runner@\d+\.service$", n)]
    return sorted(slots, key=lambda n: int(n.split("@")[1].split(".")[0]))


def systemctl_units():
    command = os.environ.get("FACTORY_CI_SYSTEMCTL", "systemctl")
    units = []
    for unit in (*slot_units(command), *UNITS):
        entry = {"unit": unit, "availability": "available", "active_state": None, "sub_state": None,
                 "since_ms": None, "n_restarts": None, "detail": None}
        try:
            result = subprocess.run(
                [command, "show", unit, "-p", "LoadState,ActiveState,SubState,ActiveEnterTimestamp,NRestarts,Environment",
                 "--timestamp=unix"],
                capture_output=True, text=True, timeout=TIMEOUT, check=False,
                env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LC_ALL": "C"})
        except (OSError, subprocess.TimeoutExpired):
            entry.update(availability="error", detail="systemctl unreadable")
            units.append(entry)
            continue
        values = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
        if result.returncode != 0 or not values:
            entry.update(availability="error", detail=f"systemctl show exited {result.returncode}")
        elif values.get("LoadState") == "not-found":
            entry.update(availability="unsupported", detail="unit not installed")
        else:
            entry["active_state"] = values.get("ActiveState") or None
            entry["sub_state"] = values.get("SubState") or None
            since = values.get("ActiveEnterTimestamp", "").lstrip("@")
            entry["since_ms"] = int(since) * 1000 if since.isdigit() and since != "0" else None
            restarts = values.get("NRestarts", "")
            entry["n_restarts"] = int(restarts) if restarts.isdigit() else None
            # A slot's container limits, from its unit's RUNNER_CPUS and RUNNER_MEMORY.
            environment = dict(pair.split("=", 1) for pair in values.get("Environment", "").split() if "=" in pair)
            entry["cpus"] = environment.get("RUNNER_CPUS") or None
            entry["memory"] = environment.get("RUNNER_MEMORY") or None
        units.append(entry)
    return units


def podman(argv):
    configured = os.environ.get("FACTORY_CI_PODMAN")
    if configured:
        command = json.loads(configured) + argv
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
    else:
        user = pwd.getpwnam(RUNNER_USER)
        runtime = f"/run/user/{user.pw_uid}"
        if not Path(runtime).is_dir():
            raise RuntimeError(f"{runtime} is missing: {RUNNER_USER} has no user session")
        command = ["runuser", "-u", RUNNER_USER, "--", "podman", *argv]
        env = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "HOME": user.pw_dir,
               "XDG_RUNTIME_DIR": runtime, "LC_ALL": "C"}
    result = subprocess.run(command, cwd="/tmp", capture_output=True, timeout=20, check=False,
                            stdin=subprocess.DEVNULL, env=env)
    if result.returncode != 0:
        raise RuntimeError(f"podman {argv[0]} exited {result.returncode}")
    return json.loads(result.stdout or b"null")


def size_bytes(value):
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return int(value)
    if isinstance(value, str):
        match = re.match(r"^\s*([\d.]+)\s*([kKMGT]?)B?\s*", value)
        if match:
            scale = {"": 1, "k": 1e3, "K": 1e3, "M": 1e6, "G": 1e9, "T": 1e12}[match.group(2)]
            return int(float(match.group(1)) * scale)
    return None


def podman_state(cache):
    result = {"availability": "available", "detail": None, "observed_at_ms": now_ms(),
              "containers_total": None, "job_containers": None, "running": None, "df": None,
              "df_observed_at_ms": None}
    try:
        containers = podman(["ps", "-a", "--format", "json"])
        if not isinstance(containers, list):
            raise RuntimeError("podman ps answer is not a list")
        result["containers_total"] = len(containers)
        result["job_containers"] = sum(
            1 for c in containers if isinstance(c, dict) and (c.get("Labels") or {}).get("factory-linux-runner") == "job")
        result["running"] = sum(1 for c in containers if isinstance(c, dict) and c.get("State") == "running")
    except (KeyError, OSError, RuntimeError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
        result.update(availability="error", detail=str(error)[:200])
        return result
    # `system df` walks storage: every 5 minutes is enough.
    previous = cache.get("podman_df")
    if previous and now_ms() - previous.get("at_ms", 0) < 300_000:
        result["df"], result["df_observed_at_ms"] = previous["df"], previous["at_ms"]
        return result
    try:
        rows = podman(["system", "df", "--format", "json"])
        df = {}
        for row in rows if isinstance(rows, list) else []:
            kind = str(row.get("Type", "")).lower().replace("local ", "")
            df[kind] = {"total": row.get("Total"), "active": row.get("Active"),
                        "bytes": size_bytes(row.get("RawSize", row.get("Size"))),
                        "reclaimable_bytes": size_bytes(row.get("RawReclaimable", row.get("Reclaimable")))}
        cache["podman_df"] = {"at_ms": now_ms(), "df": df}
        result["df"], result["df_observed_at_ms"] = df, now_ms()
    except (OSError, RuntimeError, subprocess.TimeoutExpired, json.JSONDecodeError, AttributeError) as error:
        result["detail"] = f"podman system df: {str(error)[:160]}"
    return result


def fallback_state():
    """The fallback Worker's /status, flattened; any failure is recorded, never raised."""
    url = os.environ.get("FACTORY_CI_FALLBACK_URL", FALLBACK_URL)
    result = {"availability": "available", "detail": None, "observed_at_ms": now_ms(), "url": url}
    try:
        request = urllib.request.Request(url, headers={"Accept": "application/json",
                                                       "User-Agent": "factory-ci-snapshot"})
        with urllib.request.urlopen(request, timeout=FALLBACK_TIMEOUT) as response:
            body = json.loads(response.read(65_536))
        if not isinstance(body, dict):
            raise ValueError("status is not an object")
    except Exception as error:  # Never fail the unit: the page says it is unreadable.
        result.update(availability="error", detail=f"fallback status unreadable: {str(error)[:160]}")
        return result
    check = body.get("last_check") if isinstance(body.get("last_check"), dict) else {}
    repos = body.get("repos") if isinstance(body.get("repos"), dict) else {}
    number = lambda value: value if isinstance(value, int) and not isinstance(value, bool) else None
    flag = lambda value: value if isinstance(value, bool) else None
    text = lambda value: value[:200] if isinstance(value, str) else None
    result.update(
        dry_run=flag(body.get("dry_run")), mode=text(body.get("mode")),
        fallback_active=flag(body.get("fallback_active")),
        last_check_at_ms=iso_ms(body.get("last_check_at")),
        last_check_online=number(check.get("online")), last_check_total=number(check.get("total")),
        last_check_error=text(check.get("error")),
        last_flip_at_ms=iso_ms(body.get("last_flip_at")), last_flip_to=text(body.get("last_flip_to")),
        managed=number(repos.get("managed")), switched_to_hosted=number(repos.get("switched_to_hosted")))
    return result


def run_entry(repo, run):
    started = iso_ms(run.get("run_started_at")) or iso_ms(run.get("created_at"))
    updated = iso_ms(run.get("updated_at"))
    return {
        "id": run.get("id"),
        "repo": repo,
        "workflow": run.get("name"),
        "path": (run.get("path") or "").split("@")[0],
        "title": (run.get("display_title") or "")[:200] or None,
        "event": run.get("event"),
        "status": run.get("status"),
        "conclusion": run.get("conclusion"),
        "branch": run.get("head_branch"),
        "sha": (run.get("head_sha") or "")[:40] or None,
        "url": run.get("html_url"),
        "attempt": run.get("run_attempt"),
        "created_ms": iso_ms(run.get("created_at")),
        "started_ms": started,
        "updated_ms": updated,
        # Set from the run's jobs once they are known (run_duration).
        "duration_ms": None,
        "runner_kind": None,
    }


def run_duration(run, jobs):
    """How long a completed run took, from its jobs; None when that is not known.

    GitHub moves a run's updated_at long after it finished (months later for some runs),
    so the run's own timestamps cannot say when it ended. A run lasts from its start
    (run_started_at, which a re-run resets; else its earliest job start) to the latest
    completion among the latest attempt's jobs that ran. Skipped jobs and jobs never given
    a runner do not count. Unfinished runs, unknown or partial job lists and runs with no
    usable completion time have no duration and stay out of averages.
    """
    if run.get("status") != "completed" or jobs is None:
        return None
    attempt = run.get("attempt")
    latest = [j for j in jobs if not isinstance(attempt, int) or j.get("run_attempt") in (None, attempt)]
    if any(j.get("status") != "completed" for j in latest):
        return None
    ran = [j for j in latest if j.get("conclusion") != "skipped" and j.get("runner_name")
           and isinstance(j.get("started_ms"), int) and isinstance(j.get("completed_ms"), int)]
    if not ran:
        return None
    end = max(j["completed_ms"] for j in ran)
    start = run.get("started_ms")
    if not isinstance(start, int):
        start = min(j["started_ms"] for j in ran)
    return end - start if end >= start else None


def average_duration(runs):
    durations = [r["duration_ms"] for r in runs if r.get("status") == "completed" and r.get("duration_ms") is not None]
    return int(sum(durations) / len(durations)) if durations else None


def whole(entry):
    """True when a cached job list holds all of the run's latest jobs (one page is 100)."""
    total = entry.get("total")
    return len(entry["jobs"]) >= total if isinstance(total, int) else len(entry["jobs"]) < 100


def recompute_durations(snapshot):
    """Durations and averages of a republished reading, from its own jobs.

    A reading written before durations came from jobs carries updated_at-based values;
    one written since recomputes to the same values. None stays None, and 100 jobs or more
    may be one page of a longer list: neither is timed from the reading's jobs."""
    jobs = {}
    for job in snapshot.get("jobs") or []:
        jobs.setdefault(job.get("run_id"), []).append(job)
    runs = snapshot.get("runs") or []
    for run in runs:
        if run.get("duration_ms") is not None:
            listed = jobs.get(run.get("id"))
            run["duration_ms"] = run_duration(run, listed if listed is not None and len(listed) < 100 else None)
    for row in snapshot.get("repos") or []:
        if isinstance(row.get("stats"), dict):
            row["stats"]["avg_duration_ms"] = average_duration([r for r in runs if r.get("repo") == row.get("name")])


def leftover(client, cache, job, checked):
    """Checks a job queued over 24 h once, directly: a 404 or completed job is evicted."""
    key = str(job["id"])
    if key in checked or client.low():
        return
    try:
        # Unconditional: a 304 would hand back the cached body this check doubts.
        body = client.get(f"/repos/{ORG}/{job['repo']}/actions/jobs/{job['id']}", conditional=False)
        result = body.get("status") if isinstance(body, dict) else None
    except Blocked as error:
        result = "gone" if error.status == 404 else f"HTTP {error.status}"
    except (Limited, OutOfBudget):
        return
    checked[key] = {"at_ms": now_ms(), "run_id": job["run_id"], "result": result}
    run = str(job["run_id"])
    if result == "gone":
        cache.setdefault("gone_runs", {})[run] = now_ms()
    if result in ("gone", "completed"):
        # The next poll lists the run's jobs afresh, or skips the run.
        cache.setdefault("jobs", {}).pop(run, None)


def job_entry(repo, run, job):
    return {
        "id": job.get("id"),
        "run_id": job.get("run_id"),
        "run_attempt": job.get("run_attempt"),
        "repo": repo,
        "workflow": run.get("workflow"),
        "name": job.get("name"),
        "status": job.get("status"),
        "conclusion": job.get("conclusion"),
        "labels": [l for l in job.get("labels") or [] if isinstance(l, str)],
        "runner_name": job.get("runner_name") or None,
        "runner_group": job.get("runner_group_name") or None,
        "runner_kind": job_kind(job),
        "local_runner": local_runner(job.get("runner_name")),
        "created_ms": iso_ms(job.get("created_at")),
        "started_ms": iso_ms(job.get("started_at")),
        "completed_ms": iso_ms(job.get("completed_at")),
        "url": job.get("html_url"),
    }


def collect(client: Client, cache: dict, credentials: Path) -> dict:
    snapshot = {"schema": SCHEMA, "org": ORG, "errors": []}
    errors = snapshot["errors"]

    # Authentication: re-minted every poll, so granted permissions show up on the next one.
    auth = {"availability": "available", "detail": None, "permissions": {}, "repository_selection": None}
    snapshot["auth"] = auth
    try:
        app_id = (credentials / "github-app-id").read_text().strip()
        installation = (credentials / "github-app-installation-id").read_text().strip()
        key = credentials / "github-app.pem"
        if not (app_id.isdigit() and installation.isdigit() and key.is_file()):
            raise RuntimeError("GitHub App credentials are incomplete")
        token = client.request("POST", f"/app/installations/{installation}/access_tokens",
                               jwt(app_id, key, now_ms() // 1000), body={}, conditional=False)
        client.token = token.get("token") if isinstance(token, dict) else None
        if not client.token:
            raise RuntimeError("installation token answer has no token")
        auth["permissions"] = {k: v for k, v in (token.get("permissions") or {}).items() if isinstance(v, str)}
        auth["repository_selection"] = token.get("repository_selection")
    except OSError:
        auth.update(availability="not_configured", detail=f"GitHub App credentials are not readable in {credentials}")
    except (RuntimeError, subprocess.TimeoutExpired) as error:
        auth.update(availability="error", detail=str(error))
    except (Blocked, Limited, OutOfBudget) as error:
        auth.update(refused(error, "the factory-runners app installation"))
        auth["availability"] = "error" if auth["availability"] == "blocked" else auth["availability"]
    if not client.token:
        snapshot["rate"] = rate(client, cache)
        return snapshot
    fingerprint = json.dumps([auth["permissions"], auth["repository_selection"]], sort_keys=True)

    # Organization runners and groups: every poll (ETags keep them free when unchanged).
    runners = []
    try:
        runners = [runner_entry(r, "org") for r in client.pages(f"/orgs/{ORG}/actions/runners", "runners")]
        runner_section = section()
    except (Blocked, Limited, OutOfBudget) as error:
        runner_section = refused(error, NEEDS["runners"])
    groups = {}
    try:
        raw_groups = client.pages(f"/orgs/{ORG}/actions/runner-groups", "runner_groups")
        group_section = section()
    except (Blocked, Limited, OutOfBudget) as error:
        raw_groups = []
        group_section = refused(error, NEEDS["groups"])
    for raw in raw_groups:
        gid = raw.get("id")
        entry = {
            "id": gid, "name": raw.get("name"), "visibility": raw.get("visibility"),
            "default": bool(raw.get("default")),
            "allows_public_repositories": bool(raw.get("allows_public_repositories")),
            "restricted_to_workflows": bool(raw.get("restricted_to_workflows")),
            "selected_workflows": [w for w in raw.get("selected_workflows") or [] if isinstance(w, str)],
            "repos": None, "repos_detail": None, "runner_names": [],
        }
        if raw.get("visibility") == "selected":
            def fetch_repos(gid=gid):
                repos = client.pages(f"/orgs/{ORG}/actions/runner-groups/{gid}/repositories", "repositories")
                return {"availability": "available",
                        "repos": sorted(r.get("name") for r in repos if r.get("name")),
                        "private": sorted(r.get("name") for r in repos if r.get("private") and r.get("name"))}
            listed = scheduled(cache, client, f"group-repos:{gid}", 300, fingerprint, fetch_repos, NEEDS["groups"])
            if listed.get("availability") == "available":
                entry["repos"] = listed["repos"]
                for name in listed.get("private", []):
                    cache.setdefault("private_repos", {})[name] = True
            else:
                entry["repos_detail"] = listed.get("detail")
        groups[gid] = entry
    for runner in runners:
        group = groups.get(runner["group_id"]) if runner["scope"] == "org" else None
        runner["group"] = group["name"] if group else None
        if group:
            group["runner_names"].append(runner["name"])
    snapshot["runners"] = {**runner_section, "items": runners}
    snapshot["groups"] = {**group_section, "items": list(groups.values())}

    # Repositories: the installation's own, the org's visible ones, and names runner groups list.
    repos = {}
    def fetch_installation():
        listed = client.pages("/installation/repositories", "repositories")
        return {"availability": "available", "repos": [
            {"name": r.get("name"), "private": bool(r.get("private")), "archived": bool(r.get("archived"))}
            for r in listed if r.get("name")]}
    installed = scheduled(cache, client, "installation-repos", 300, fingerprint, fetch_installation,
                          "the factory-runners app installation", blocked_every_s=300)
    def fetch_org():
        return {"availability": "available", "repos": _org_repos(client)}
    visible = scheduled(cache, client, "org-repos", 600, fingerprint, fetch_org, "Metadata: Read")
    for source, installed_flag in ((visible, False), (installed, True)):
        for repo in source.get("repos") or []:
            entry = repos.setdefault(repo["name"], {"name": repo["name"], "private": repo["private"],
                                                    "archived": repo.get("archived", False), "installed": False})
            entry["installed"] = entry["installed"] or installed_flag
            entry["private"] = repo["private"]
    for group in groups.values():
        for name in group["repos"] or []:
            repos.setdefault(name, {"name": name, "private": bool(cache.get("private_repos", {}).get(name)),
                                    "archived": False, "installed": False})
    snapshot["installation"] = {
        "availability": installed.get("availability"),
        "repository_selection": auth["repository_selection"],
        "repos": sorted(r["name"] for r in repos.values() if r["installed"]),
        "detail": installed.get("detail"),
    }

    # Per repository: runs and their jobs, Actions settings, variables and repo-level runners.
    all_runs, all_jobs, repo_rows = [], [], []
    job_cache = cache.setdefault("jobs", {})
    # Runs GitHub answered 404 for: deleted, though a list may still name them for a while.
    gone = cache.setdefault("gone_runs", {})
    for key in [k for k, at in gone.items() if at < now_ms() - GONE_KEEP_MS]:
        del gone[key]
    live_runs = set()
    for name in sorted(repos):
        repo = repos[name]
        if repo["archived"]:
            continue
        # Runner groups whose repository access includes this repository.
        row = {"name": name, "private": repo["private"], "installed": repo["installed"],
               "groups": sorted(g["name"] for g in groups.values()
                                if (g["visibility"] == "all" and (repo["private"] or g["allows_public_repositories"]))
                                or name in (g["repos"] or [])),
               "runs": None, "variables": None, "actions_permissions": None, "runners": None}
        base = f"/repos/{ORG}/{name}"

        def fetch_runs(base=base, name=name):
            listed = client.get(f"{base}/actions/runs?per_page={RUN_PAGE}&exclude_pull_requests=true")
            runs = listed.get("workflow_runs") if isinstance(listed, dict) else None
            if not isinstance(runs, list):
                raise Blocked(200, "answer has no workflow_runs list", None)
            active = []
            # Older queued or running runs fall off a busy repository's first page.
            for status in ("queued", "in_progress"):
                more = client.get(f"{base}/actions/runs?status={status}&per_page=50&exclude_pull_requests=true")
                active.extend(more.get("workflow_runs") or [] if isinstance(more, dict) else [])
            seen = {r.get("id") for r in runs}
            runs.extend(r for r in active if r.get("id") not in seen)
            return {"availability": "available", "runs": runs}
        # Repositories the app cannot read retry every 10 minutes or when access changes.
        listed = scheduled(cache, client, f"runs:{name}", 0, fingerprint, fetch_runs, NEEDS["runs"])
        row["runs"] = {k: v for k, v in listed.items() if k != "runs"}
        for raw in listed.get("runs") or []:
            run = run_entry(name, raw)
            if not isinstance(run["id"], int):
                continue
            key = str(run["id"])
            if key in gone:
                continue
            stamp = [raw.get("updated_at"), raw.get("run_attempt"), raw.get("status")]
            cached = job_cache.get(key)
            # Entries cached before totals were kept are refetched once when they may be partial.
            reuse = (cached and cached.get("stamp") == stamp and run["status"] == "completed"
                     and ("total" in cached or whole(cached)))
            current = cached if reuse else None
            if current is None and client.low():
                current = cached
            elif current is None:
                path = f"{base}/actions/runs/{run['id']}/jobs?per_page=100&filter=latest"
                try:
                    body = client.get(path)
                    jobs = [j for j in (body.get("jobs") or []) if isinstance(j, dict)]
                    total = body.get("total_count")
                    current = job_cache[key] = {"stamp": stamp, "jobs": jobs, "at_ms": now_ms(),
                                                "total": total if isinstance(total, int) else None}
                except Blocked as error:
                    if error.status == 404:
                        # The run is gone: its last cached jobs must not live on in the queue.
                        gone[key] = now_ms()
                        job_cache.pop(key, None)
                        client.etags.pop(path, None)
                        continue
                    run["jobs_detail"] = refused(error, NEEDS["jobs"])["detail"]
                    current = cached
                except (Limited, OutOfBudget) as error:
                    run["jobs_detail"] = refused(error, NEEDS["jobs"])["detail"]
                    current = cached
            jobs = current["jobs"] if current else None
            live_runs.add(key)
            entries = [job_entry(name, run, job) for job in jobs or []]
            # A list fetched for an older stamp is shown but never times a run.
            timed = current is not None and current.get("stamp") == stamp and whole(current)
            run["duration_ms"] = run_duration(run, entries if timed else None)
            kinds = {job["runner_kind"] for job in entries if job["runner_kind"] != "unknown"}
            run["runner_kind"] = kinds.pop() if len(kinds) == 1 else ("mixed" if kinds else None)
            all_runs.append(run)
            all_jobs.extend(entries)

        row["variables"] = scheduled(cache, client, f"variables:{name}", 600, fingerprint,
                                     lambda base=base: _variables(client, base), NEEDS["variables"])
        row["actions_permissions"] = scheduled(cache, client, f"permissions:{name}", 1800, fingerprint,
                                               lambda base=base: _repo_permissions(client, base),
                                               NEEDS["repo_permissions"])
        repo_runners = scheduled(cache, client, f"repo-runners:{name}", 300, fingerprint,
                                 lambda base=base: {"availability": "available",
                                                    "runners": client.pages(f"{base}/actions/runners", "runners")},
                                 NEEDS["repo_runners"])
        row["runners"] = {k: v for k, v in repo_runners.items() if k != "runners"}
        for raw in repo_runners.get("runners") or []:
            runners.append(runner_entry(raw, "repo", name))
        repo_rows.append(row)
    # Forget job lists of runs that left every list, and their ETag bodies with them.
    for key in [k for k in job_cache if k not in live_runs]:
        del job_cache[key]
        for path in [p for p in client.etags if f"/actions/runs/{key}/jobs" in p]:
            del client.etags[path]

    # A job list cached while the budget was low can predate its run's end: once the run is
    # completed, none of its jobs is queued or running.
    run_status = {r["id"]: r["status"] for r in all_runs}
    active = [j for j in all_jobs if run_status.get(j["run_id"]) != "completed"]

    # Busy runners: the in-progress job each one runs, matched by runner_name. GitHub's runner
    # list is read every poll, so a runner it calls idle runs nothing.
    for job in active:
        if job["status"] == "in_progress" and job["runner_name"]:
            for runner in runners:
                if runner["name"] == job["runner_name"] and runner["busy"]:
                    run = next((r for r in all_runs if r["id"] == job["run_id"]), {})
                    runner["current_job"] = {"repo": job["repo"], "workflow": job["workflow"], "job": job["name"],
                                             "run_id": job["run_id"], "url": job["url"] or run.get("url"),
                                             "started_ms": job["started_ms"]}

    # Queue: queued and running jobs with who could take each, stuck and no-runner flags.
    at = now_ms()
    queue = []
    path_of = {r["id"]: r["path"] for r in all_runs}
    leftovers = cache.setdefault("old_queued", {})
    for key in [k for k, v in leftovers.items() if v["at_ms"] < at - GONE_KEEP_MS]:
        del leftovers[key]
    for job in active:
        if job["status"] not in ("queued", "in_progress", "waiting", "pending", "requested"):
            continue
        if job["status"] != "in_progress" and at - (job["created_ms"] or at) > MAX_QUEUED_MS:
            leftover(client, cache, job, leftovers)
            continue
        repo = repos.get(job["repo"], {})
        public = not repo.get("private", True)
        matches = candidates(job, job["repo"], public, path_of.get(job["run_id"]), runners, groups)
        labels = [l.lower() for l in job["labels"]]
        kind = job["runner_kind"]
        if job["status"] != "in_progress" and kind == "unknown" and matches:
            kind = "self_hosted"
        waiting = job["status"] != "in_progress"
        wait_ms = max(0, ((job["started_ms"] if not waiting else at) or at) - (job["created_ms"] or at))
        idle = [r["name"] for r in matches if r["status"] == "online" and not r["busy"]]
        online = [r["name"] for r in matches if r["status"] == "online"]
        hosted = kind in ("github_hosted", "blacksmith") or (labels and all(HOSTED.match(l) for l in labels))
        long_wait = waiting and wait_ms > STUCK_MS
        queue.append({
            **{k: job[k] for k in ("id", "run_id", "repo", "workflow", "name", "status", "labels", "runner_name",
                                   "runner_group", "created_ms", "started_ms", "url")},
            "runner_kind": kind,
            "wait_ms": wait_ms,
            "candidates": [r["name"] for r in matches],
            "candidate_groups": sorted({r["group"] for r in matches if r["group"]}),
            "idle_candidates": idle,
            "stuck": bool(long_wait and idle and not hosted),
            "no_runner": bool(long_wait and not online and not hosted),
        })
    queue.sort(key=lambda q: (q["status"] == "in_progress", q["created_ms"] or 0))
    readable = [r for r in repo_rows if (r["runs"] or {}).get("availability") == "available"]
    queue_section = section("available" if readable and len(readable) == len(repo_rows) else
                            "partial" if readable else "blocked")
    if len(readable) < len(repo_rows):
        queue_section["missing_permission"] = NEEDS["runs"]
        queue_section["detail"] = (f"{len(repo_rows) - len(readable)} of {len(repo_rows)} repositories are not readable: "
                                   + ", ".join(r["name"] for r in repo_rows if r not in readable))
    snapshot["queue"] = {**queue_section, "items": queue}

    # Recent runs: the last RECENT_RUNS per repository; jobs of those runs and of live ones.
    recent = []
    for row in repo_rows:
        runs = sorted((r for r in all_runs if r["repo"] == row["name"]), key=lambda r: -(r["created_ms"] or 0))
        shown = runs[:RECENT_RUNS]
        recent.extend(shown)
        done_runs = [r for r in shown if r["status"] == "completed"]
        good = [r for r in done_runs if r["conclusion"] == "success"]
        decided = [r for r in done_runs if r["conclusion"] in ("success", "failure", "timed_out", "startup_failure")]
        row["stats"] = {
            "runs": len(shown),
            "success_rate": round(len(good) / len(decided), 4) if decided else None,
            "avg_duration_ms": average_duration(shown),
        }
        row["routing"] = routing(row, [j for j in all_jobs if j["repo"] == row["name"]])
    keep = {r["id"] for r in recent} | {q["run_id"] for q in queue}
    snapshot["runs"] = recent
    snapshot["jobs"] = [j for j in all_jobs if j["run_id"] in keep]
    snapshot["repos"] = repo_rows

    # Billing: the enhanced billing usage report for the current month, every 30 minutes.
    def fetch_billing():
        year, month = time.gmtime(now_ms() / 1000)[:2]
        body = client.get(f"/organizations/{ORG}/settings/billing/usage?year={year}&month={month}")
        items = body.get("usageItems") if isinstance(body, dict) else None
        if not isinstance(items, list):
            raise Blocked(200, "answer has no usageItems list", None)
        totals = {}
        for item in items:
            if str(item.get("product", "")).lower() != "actions":
                continue
            sku = str(item.get("sku") or "Actions")
            row = totals.setdefault(sku, {"sku": sku, "unit": item.get("unitType"), "quantity": 0.0,
                                          "gross_usd": 0.0, "discount_usd": 0.0, "net_usd": 0.0})
            for field, source in (("quantity", "quantity"), ("gross_usd", "grossAmount"),
                                  ("discount_usd", "discountAmount"), ("net_usd", "netAmount")):
                value = item.get(source)
                if isinstance(value, (int, float)) and not isinstance(value, bool):
                    row[field] = round(row[field] + value, 6)
        return {"availability": "available", "period": f"{year:04d}-{month:02d}", "items": list(totals.values())}
    snapshot["billing"] = scheduled(cache, client, "billing", 1800, fingerprint, fetch_billing, NEEDS["billing"])
    snapshot["rate"] = rate(client, cache)
    return snapshot


def _org_repos(client):
    repos, page = [], 1
    while page <= 3:
        body = client.get(f"/orgs/{ORG}/repos?type=all&per_page=100&page={page}")
        if not isinstance(body, list):
            raise Blocked(200, "answer is not a repository list", None)
        repos.extend({"name": r.get("name"), "private": bool(r.get("private")), "archived": bool(r.get("archived"))}
                     for r in body if isinstance(r, dict) and r.get("name"))
        if len(body) < 100:
            break
        page += 1
    return repos


def _variables(client, base):
    """LINUX_RUNNER and MAC_RUNNER from the repository's variables; an unset one is null."""
    listed = client.get(f"{base}/actions/variables?per_page=30")
    variables = listed.get("variables") if isinstance(listed, dict) else None
    if not isinstance(variables, list):
        raise Blocked(200, "answer has no variables list", None)
    values = {v.get("name"): v.get("value") for v in variables if isinstance(v, dict)}
    return {"availability": "available",
            "linux_runner": values.get("LINUX_RUNNER"), "mac_runner": values.get("MAC_RUNNER")}


def _repo_permissions(client, base):
    body = client.get(f"{base}/actions/permissions")
    return {"availability": "available", "enabled": body.get("enabled"),
            "allowed_actions": body.get("allowed_actions"),
            "sha_pinning_required": body.get("sha_pinning_required")}


def routing(row, jobs):
    """Where the repository's Linux and Mac jobs go, by variable and by recent jobs."""
    variables = row.get("variables") or {}
    readable = variables.get("availability") == "available"
    result = {}
    for family, variable in (("linux", "linux_runner"), ("mac", "mac_runner")):
        configured = variables.get(variable) if readable else None
        ran = [j for j in jobs if j["status"] == "completed" and j["runner_kind"] != "unknown"
               and is_mac(j) == (family == "mac")]
        ran.sort(key=lambda j: -(j["completed_ms"] or 0))
        observed = [t for t in (target(j) for j in ran[:20]) if t]
        latest = observed[0] if observed else None
        expected = target(configured) if configured else None
        mismatch = bool(expected and observed and any(t != expected for t in observed[:5]))
        result[family] = {
            "variable": configured,
            "variable_target": expected,
            "observed": sorted(set(observed)),
            "latest": latest,
            "target": expected or latest,
            "mismatch": mismatch,
            "detail": (f"{variable.upper()} says {expected} but recent jobs ran on "
                       + ", ".join(sorted({t for t in observed[:5] if t != expected}))) if mismatch else None,
        }
    return result


def rate(client, cache):
    return {
        "limit": client.rate.get("limit"),
        "remaining": client.rate.get("remaining"),
        "used": client.rate.get("used"),
        "reset_ms": client.rate.get("reset") * 1000 if isinstance(client.rate.get("reset"), int) else None,
        "requests_last_hour": len(client.log),
        "requests_this_poll": client.counted,
        "not_modified_this_poll": client.cached,
        "budget_per_hour": HOURLY_BUDGET,
        "backoff_until_ms": cache.get("backoff_until_ms") if cache.get("backoff_until_ms", 0) > now_ms() else None,
        "backoff_reason": cache.get("backoff_reason") if cache.get("backoff_until_ms", 0) > now_ms() else None,
    }


def load_cache(path: Path) -> dict:
    try:
        cache = json.loads(path.read_text())
        return cache if isinstance(cache, dict) and cache.get("schema") == SCHEMA else {"schema": SCHEMA}
    except (OSError, json.JSONDecodeError, UnicodeDecodeError):
        return {"schema": SCHEMA}


def save_cache(path: Path, cache: dict) -> None:
    temporary = path.with_name(path.name + ".tmp")
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as handle:
        json.dump(cache, handle, separators=(",", ":"))
    os.chmod(temporary, 0o600)
    os.replace(temporary, path)


def main() -> None:
    group = smart.publish_group()
    state = smart.root() / "var/lib/factory-devices"
    state.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    started_ms = now_ms()
    cache_path = state / "ci-cache.json"
    cache = load_cache(cache_path)
    client = Client(os.environ.get("FACTORY_CI_API", API), cache, started)
    credentials = Path(os.environ.get("FACTORY_CI_CREDENTIALS", CREDENTIALS))
    try:
        previous = json.loads((state / "ci.json").read_text())
    except (OSError, json.JSONDecodeError, UnicodeDecodeError):
        previous = None
    try:
        if cache.get("backoff_until_ms", 0) > now_ms() and isinstance(previous, dict) and previous.get("schema") == SCHEMA:
            # Backing off a rate limit: republish the last GitHub reading, marked with its age.
            snapshot = {k: v for k, v in previous.items()
                        if k not in ("local", "fallback", "observed_at_ms", "duration_ms", "rate", "errors")}
            snapshot["errors"] = [f"GitHub rate limit: no requests until the backoff ends ({cache.get('backoff_reason')})"]
            recompute_durations(snapshot)
            snapshot["rate"] = rate(client, cache)
        else:
            snapshot = collect(client, cache, credentials)
            snapshot["github_observed_at_ms"] = now_ms()
    except Exception as error:  # Never fail the unit: record what broke instead.
        snapshot = {"schema": SCHEMA, "org": ORG, "auth": {"availability": "error", "detail": None},
                    "errors": [f"collector error: {type(error).__name__}: {str(error)[:200]}"],
                    "rate": rate(client, cache)}
    client.token = None
    # Not GitHub: read even while backing off, and never with the token.
    snapshot["fallback"] = fallback_state()
    try:
        snapshot["local"] = {"units": systemctl_units(), "podman": podman_state(cache)}
    except Exception as error:
        snapshot.setdefault("errors", []).append(f"local runner state: {type(error).__name__}")
    try:
        save_cache(cache_path, cache)
    except OSError as error:
        snapshot.setdefault("errors", []).append(f"cache not saved: {error.strerror}")
    finished = now_ms()
    snapshot.update(observed_at_ms=finished, duration_ms=max(0, finished - started_ms))
    smart.write_snapshot(state / "ci.json", snapshot, group)


if __name__ == "__main__":
    main()
