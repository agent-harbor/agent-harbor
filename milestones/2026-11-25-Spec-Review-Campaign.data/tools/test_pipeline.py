#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for the pure parts of pipeline.py: bundle selection for the next review and the round store.
Launching, collecting and reviewing run the real fleet tools and are exercised by the campaign itself."""
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pipeline as p  # noqa: E402

READY = {"a": {"ready": True}, "b": {"ready": True}, "c": {"ready": False}, "d": {"ready": True}}


class Select(unittest.TestCase):
    def test_only_ready_and_changed_bundles_and_a_minimum_unless_idle(self):
        self.assertEqual(p.select_next(READY, {"a", "b", "c"}, 2, False), ["a", "b"])
        self.assertEqual(p.select_next(READY, {"a", "c"}, 2, False), [])
        self.assertEqual(p.select_next(READY, {"a", "c"}, 2, True), ["a"])
        self.assertEqual(p.select_next(READY, {"c"}, 1, True), [])


class Applied(unittest.TestCase):
    def test_a_rewrapped_entry_is_still_recorded(self):
        entry = "Applied: 2026-11-30 none: campaign decision (D1) lands on agents; no spec owns it"
        wrapped = "text\n\nApplied: 2026-11-30 none: campaign decision (D1) lands\non agents; no spec owns it\n"
        self.assertTrue(p.applied_recorded(wrapped, entry))
        self.assertFalse(p.applied_recorded("text only", entry))
        escaped = "Applied: 2026-11-30 none: campaign decision \\*D1\\* lands on agents; no spec owns it"
        self.assertTrue(p.applied_recorded(escaped, "Applied: 2026-11-30 none: campaign decision *D1* lands on agents; no spec owns it"))


class Restart(unittest.TestCase):
    def test_restart_is_bounded_and_waits(self):
        self.assertFalse(p.should_restart(0, 100))
        self.assertTrue(p.should_restart(0, 700))
        self.assertTrue(p.should_restart(2, 700))
        self.assertFalse(p.should_restart(3, 7000))


class Refs(unittest.TestCase):
    def test_local_ids_get_the_session_slug_and_global_ids_do_not(self):
        out = p.qualify_refs([{"state": "awaiting-decision", "ref": "new:1"}, {"state": "awaiting-decision", "ref": "Q-12"},
                              {"state": "awaiting-decision", "ref": "re5/Q1"}, {"state": "resolved", "ref": "new:2"}], "re9")
        self.assertEqual([r["ref"] for r in out], ["re9/new:1", "Q-12", "re5/Q1", "new:2"])


class Store(unittest.TestCase):
    def test_rounds_round_trip_and_liveness(self):
        with tempfile.TemporaryDirectory() as t:
            f = Path(t) / "rounds.json"
            self.assertEqual(p.load_rounds(f), [])
            p.save_rounds(f, [{"name": "r1", "root": "x", "stage": "done"}])
            self.assertEqual(p.load_rounds(f)[0]["stage"], "done")
        self.assertTrue(p.alive(os.getpid()))
        self.assertFalse(p.alive(None))
        self.assertFalse(p.alive(2 ** 22 + 12345))

    def test_a_finished_child_is_not_alive_even_before_it_is_reaped(self):
        # a driver that exited stays a zombie until its parent reaps it; `kill(pid, 0)` still succeeds on a zombie
        import subprocess
        import time
        proc = subprocess.Popen(["true"])
        for _ in range(100):
            if Path(f"/proc/{proc.pid}").exists() or True:
                time.sleep(0.05)
                break
        time.sleep(0.2)
        self.assertFalse(p.alive(proc.pid))


if __name__ == "__main__":
    unittest.main()
