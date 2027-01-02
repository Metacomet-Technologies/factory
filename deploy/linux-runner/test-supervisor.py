#!/usr/bin/env python3
"""The supervisor's loop guard: job containers that never run a job back off, are
deregistered and stop the slot; jobs that ran, whatever their result, never count."""
import importlib.machinery
import importlib.util
import os
import signal
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
handlers = {s: signal.getsignal(s) for s in (signal.SIGTERM, signal.SIGINT)}
loader = importlib.machinery.SourceFileLoader("supervisor", str(HERE / "factory-linux-runner-supervisor"))
sup = importlib.util.module_from_spec(importlib.util.spec_from_loader("supervisor", loader))
loader.exec_module(sup)
for number, handler in handlers.items():
    signal.signal(number, handler)


class Host:
    """Fake podman and GitHub. Each cycle plays one outcome: ("create", rc) fails
    `podman create`; ("start", rc, seconds) is `podman start --attach` exiting rc."""

    def __init__(self, outcomes, delete_fails=False):
        self.outcomes = list(outcomes)
        self.delete_fails = delete_fails
        self.registered, self.deleted, self.sleeps, self.started = [], [], [], 0
        self.clock = 1000.0

    def outcome(self):
        if len(self.registered) >= len(self.outcomes):
            sup.stop_requested = True
        return self.outcomes[len(self.registered) - 1]

    def api(self, method, path, token, body=None):
        if path.endswith("/generate-jitconfig"):
            self.registered.append(len(self.registered) + 1)
            return {"runner": {"id": self.registered[-1], "runner_group_id": sup.GROUP_ID,
                               "labels": [{"name": sup.PRIMARY_LABEL}]}, "encoded_jit_config": "jit-secret"}
        if method == "DELETE":
            self.deleted.append(int(path.rsplit("/", 1)[1]))
            if self.delete_fails:
                raise RuntimeError(f"{method} {path}: HTTP 500")
            return {}
        raise AssertionError(f"unexpected request {method} {path}")

    def podman(self, args, check=True, input_bytes=None, timeout=None):
        outcome = self.outcome() if args[0] == "create" else None
        if outcome and outcome[0] == "create" and check:
            raise subprocess.CalledProcessError(outcome[1], ["podman", *args], b"", b"Error: pasta failed\n")
        return subprocess.CompletedProcess(args, 0, b"", b"")

    def popen(self, argv, **kwargs):
        _, rc, seconds = self.outcome()
        self.started += 1
        host = self

        class Process:
            def wait(self):
                host.clock += seconds
                return rc
        return Process()


class LoopGuardTest(unittest.TestCase):
    def run_main(self, outcomes, **options):
        host = Host(outcomes, **options)
        tmp = Path(self.enterContext(tempfile.TemporaryDirectory()))

        def configure_slot():
            sup.RUNTIME_DIR, sup.JOB_ROOT = str(tmp / "runtime"), str(tmp / "jobs")
            sup.SLOT_DRAIN_FILE = str(tmp / "drain-slot-1")

        (tmp / "user").mkdir()
        sup.stop_requested = False
        patches = [
            mock.patch.object(sup, "configure_slot", configure_slot),
            mock.patch.object(sup, "DRAIN_FILE", str(tmp / "drain")),
            mock.patch.object(sup, "read_credential", lambda: ("1", "2")),
            mock.patch.object(sup, "installation_token", lambda *a: "token"),
            mock.patch.object(sup, "verify_group", lambda token: ["Metacomet-Technologies/factory"]),
            mock.patch.object(sup, "api", host.api),
            mock.patch.object(sup, "runner_podman", host.podman),
            mock.patch.object(sup, "runner_uid", os.getuid),
            mock.patch.object(sup, "runner_gid", os.getgid),
            mock.patch.object(sup, "runner_env", lambda: {}),
            mock.patch.object(sup, "runner_runtime_dir", lambda: str(tmp / "user")),
            mock.patch.object(sup, "sleep_interruptible", host.sleeps.append),
            mock.patch.object(sup.subprocess, "Popen", host.popen),
            mock.patch.object(sup.time, "monotonic", lambda: host.clock),
            mock.patch.object(sup.os, "geteuid", lambda: 0),
            mock.patch("builtins.print"),
        ]
        for patch in patches:
            self.enterContext(patch)
        rc = sup.main()
        # No JIT config or staged copy outlives a cycle.
        self.assertEqual(list((tmp / "runtime").iterdir()) + list((tmp / "user").iterdir()), [])
        return rc, host

    def test_containers_that_fail_fast_back_off_deregister_and_stop_the_slot(self):
        rc, host = self.run_main([("start", 125, 1), ("start", 126, 0), ("start", 127, 2),
                                  ("start", 125, sup.FAST_FAIL_S - 1), ("start", 125, 1), ("start", 0, 600)])
        self.assertEqual(rc, 1)
        self.assertEqual(host.sleeps, [30, 60, 120, 240])
        self.assertEqual(host.registered, [1, 2, 3, 4, 5])
        self.assertEqual(host.deleted, [1, 2, 3, 4, 5])

    def test_create_failures_count_even_when_deregistering_fails(self):
        rc, host = self.run_main([("create", 125)] * 6, delete_fails=True)
        self.assertEqual(rc, 1)
        self.assertEqual(host.started, 0)
        self.assertEqual(host.sleeps, [30, 60, 120, 240])
        self.assertEqual(host.deleted, [1, 2, 3, 4, 5])

    def test_jobs_that_ran_never_trip_the_guard(self):
        # Failed jobs, fast non-podman exits and podman errors after a long run all ran.
        outcomes = [("start", 0, 120), ("start", 1, 5), ("start", 125, sup.FAST_FAIL_S),
                    ("start", 2, 3), ("start", 1, 900), ("start", 125, 3600), ("start", 0, 10)]
        rc, host = self.run_main(outcomes)
        self.assertEqual(rc, 0)
        self.assertEqual(host.registered, list(range(1, len(outcomes) + 1)))
        self.assertEqual((host.sleeps, host.deleted), ([], []))

    def test_a_job_that_ran_resets_the_count_and_the_backoff(self):
        fast = [("start", 125, 1)] * 4
        rc, host = self.run_main(fast + [("start", 1, 300)] + fast)
        self.assertEqual(rc, 0)
        self.assertEqual(host.sleeps, [30, 60, 120, 240] * 2)
        self.assertEqual(host.deleted, [1, 2, 3, 4, 6, 7, 8, 9])


if __name__ == "__main__":
    unittest.main()
