#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for run_round.py.

Mock justification: the module's only external effect is the `ah ask` subprocess, which talks to
a live ChatGPT account and costs a Pro submission. The tests therefore put a stand-in `ah`
shell script on the path (a real executable run by the real subprocess machinery, real files in a
temporary directory); nothing is patched inside the module. What the stand-in cannot show is how
the real service words a limit or a login screen; `classify` is tested on assumed phrases and the
real wording is a friction-log item once seen.
"""
import stat
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import run_round as rr  # noqa: E402

GOOD = "finding " * 80  # 640 characters, above the 400-character floor


def make_root(tmp: Path, clusters, ah_body: str, packs=None):
    """packs: cluster -> list of pack file names (default: one file named after the cluster)."""
    for c in clusters:
        (tmp / "prompts" / c).mkdir(parents=True)
        (tmp / "prompts" / c / "P.txt").write_text("review this")
        (tmp / "bundles" / c / "packed").mkdir(parents=True)
        for name in (packs or {}).get(c, [f"{c}.md"]):
            (tmp / "bundles" / c / "packed" / name).write_text("spec")
    ah = tmp / "fake-ah"
    ah.write_text("#!/bin/sh\n" + ah_body)
    ah.chmod(ah.stat().st_mode | stat.S_IEXEC)
    ok = tmp / "SUBMISSIONS-APPROVED"
    ok.write_text("approved-by: Someone\nbudget: 10\ndate: 2026-11-28\n")
    return ah, ok


class Modality(unittest.TestCase):
    def test_deep_think_is_always_in_the_command(self):
        argv = rr.build_argv("ah", "p", Path("P.txt"), Path("b.md"), timeout=60, incognito=True)
        self.assertIn("--deep-think", argv)
        self.assertEqual(argv[-2:], ["-f", "b.md"])  # bundle last on the command line
        self.assertLess(argv.index("--prompt-file"), argv.index("-f"))

    def test_weaker_or_missing_modality_is_refused(self):
        for bad in (["ah", "ask"], ["ah", "ask", "--instant", "--deep-think"],
                    ["ah", "ask", "--deep-research", "--deep-think"],
                    ["ah", "ask", "--think", "--deep-think"]):
            with self.assertRaises(rr.RoundError, msg=bad):
                rr.assert_modality(bad)
        rr.assert_modality(["ah", "ask", "--pro"])  # the alias is allowed


class Classify(unittest.TestCase):
    def test_verdicts(self):
        self.assertEqual(rr.classify(0, GOOD, ""), "ok")
        self.assertEqual(rr.classify(0, "short", ""), "failed:short")
        self.assertEqual(rr.classify(1, "", "You have reached the usage limit"), "failed:limit")
        self.assertEqual(rr.classify(1, "", "please sign in"), "failed:login")
        self.assertEqual(rr.classify(1, "", "boom"), "failed:unknown")


class Approval(unittest.TestCase):
    def test_missing_or_invalid_refuses(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "A"
            with self.assertRaises(rr.RoundError):
                rr.approval_budget(p)
            for text in ("approved-by: X\ndate: d\nbudget: zero\n", "approved-by: X\ndate: d\nbudget: 0\n",
                         "budget: 5\ndate: d\n", "approved-by: X\nbudget: 5\n"):
                p.write_text(text)
                with self.assertRaises(rr.RoundError, msg=text):
                    rr.approval_budget(p)
            p.write_text("# c\napproved-by: X\nbudget: 5\ndate: d\n")
            self.assertEqual(rr.approval_budget(p), 5)


class RunRound(unittest.TestCase):
    def test_runs_every_cluster_logs_each_and_resumes(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            ah, ok = make_root(tmp, ["a", "b", "c"], f"echo '{GOOD}'\n")
            r = rr.Round(tmp, str(ah), ["p1", "p2"], ["a", "b", "c"], ok)
            res = r.run(log=lambda *_: None)
            self.assertEqual(res, {"a": "ok", "b": "ok", "c": "ok"})
            rows = (tmp / "submission-log.tsv").read_text().splitlines()
            self.assertEqual(len(rows), 4)  # header + three attempts
            self.assertTrue(all("\tdeep-think\t" in x for x in rows[1:]))
            again = rr.Round(tmp, str(ah), ["p1"], ["a", "b", "c"], ok).run(log=lambda *_: None)
            self.assertEqual(again, {})  # nothing left: resume skips finished clusters
            self.assertEqual(len((tmp / "submission-log.tsv").read_text().splitlines()), 4)

    def test_failing_profile_is_paused_and_work_moves_to_the_other(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            body = ('case "$*" in *bad*) echo "usage limit reached" >&2; exit 1;; '
                    f"*) echo '{GOOD}';; esac\n")
            ah, ok = make_root(tmp, ["a", "b", "c"], body)
            r = rr.Round(tmp, str(ah), ["bad", "good"], ["a", "b", "c"], ok)
            res = r.run(log=lambda *_: None)
            self.assertEqual(res, {"a": "ok", "b": "ok", "c": "ok"})
            log = (tmp / "submission-log.tsv").read_text()
            self.assertIn("failed:limit", log)

    def test_hung_ah_is_killed_at_the_wall_clock_and_its_profile_paused(self):
        # `ah ask --timeout` did not stop a review blocked on a Keychain prompt (observed
        # 2026-11-28), so the driver has its own limit: timeout + grace seconds.
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            body = f'case "$*" in *hung*) sleep 30;; *) echo \'{GOOD}\';; esac\n'
            ah, ok = make_root(tmp, ["a", "b"], body)
            r = rr.Round(tmp, str(ah), ["hung", "good"], ["a", "b"], ok, timeout=0, grace=1)
            t0 = __import__("time").time()
            res = r.run(log=lambda *_: None)
            self.assertLess(__import__("time").time() - t0, 20)  # not 30 s of sleeping
            self.assertEqual(res, {"a": "ok", "b": "ok"})        # the good profile took both
            log = (tmp / "submission-log.tsv").read_text()
            self.assertIn("failed:timeout", log)
            self.assertEqual(log.count("\thung\t"), 1)          # paused after the first timeout

    def test_a_cluster_packed_per_repository_passes_every_file(self):
        # 24 of the 74 clusters span repositories, so their pack is one file per checkout
        # (<cluster>--<repo>.md). ah ask takes -f repeatedly; the driver must pass them all.
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            body = f'echo "$@" > "$0.args"; echo \'{GOOD}\'\n'
            ah, ok = make_root(tmp, ["m"], body, {"m": ["m--platform.md", "m--agent-harbor.md"]})
            res = rr.Round(tmp, str(ah), ["p"], ["m"], ok).run(log=lambda *_: None)
            self.assertEqual(res, {"m": "ok"})
            args = (tmp / "fake-ah.args").read_text()
            self.assertEqual(args.count(" -f "), 2)
            self.assertLess(args.index("m--agent-harbor.md"), args.index("m--platform.md"))  # sorted

    def test_missing_packs_neither_retry_nor_pause_the_profile(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            ah, ok = make_root(tmp, ["m1", "m2", "m3", "n"], f"echo '{GOOD}'\n",
                               {"m1": [], "m2": [], "m3": []})
            res = rr.Round(tmp, str(ah), ["p"], ["m1", "m2", "m3", "n"], ok).run(log=lambda *_: None)
            self.assertEqual(res["n"], "ok")  # reached although three clusters failed before it
            self.assertEqual(sum(v == "failed:no-pack" for v in res.values()), 3)
            self.assertEqual((tmp / "submission-log.tsv").read_text().count("failed:no-pack"), 3)

    def test_a_cluster_with_no_pack_file_fails_without_running_ah(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            ah, ok = make_root(tmp, ["m"], "echo ran > \"$0.ran\"\n", {"m": []})
            res = rr.Round(tmp, str(ah), ["p"], ["m"], ok).run(log=lambda *_: None)
            self.assertEqual(res, {"m": "failed:no-pack"})
            self.assertFalse((tmp / "fake-ah.ran").exists())

    def test_several_workers_per_profile_run_at_the_same_time(self):
        # The operator confirmed (2026-11-28) that concurrent sessions on one browser profile are
        # fine. The stand-in records the peak number of overlapping runs.
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            body = ('d="$0.live"; mkdir -p "$d"; touch "$d/$$"; n=$(ls "$d" | wc -l); '
                    'echo $n >> "$0.peaks"; sleep 1; rm "$d/$$"; '
                    f"echo '{GOOD}'\n")
            cl = ["a", "b", "c", "d"]
            ah, ok = make_root(tmp, cl, body)
            r = rr.Round(tmp, str(ah), ["only"], cl, ok, workers_per_profile=3)
            res = r.run(log=lambda *_: None)
            self.assertEqual(res, {c: "ok" for c in cl})
            peak = max(int(x) for x in (tmp / "fake-ah.peaks").read_text().split())
            self.assertGreaterEqual(peak, 2)
            self.assertLessEqual(peak, 3)

    def test_a_stuck_profile_pauses_all_its_workers(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            body = f'case "$*" in *hung*) sleep 30;; *) echo \'{GOOD}\';; esac\n'
            cl = ["a", "b", "c", "d", "e"]
            ah, ok = make_root(tmp, cl, body)
            r = rr.Round(tmp, str(ah), ["hung", "good"], cl, ok, timeout=0, grace=1,
                         workers_per_profile=2)
            res = r.run(log=lambda *_: None)
            self.assertEqual(res, {c: "ok" for c in cl})
            # at most the attempts already running when the first timeout hit
            self.assertLessEqual((tmp / "submission-log.tsv").read_text().count("\thung\t"), 2)

    def test_two_rounds_on_one_root_never_run_the_same_cluster_twice(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            body = f'echo "$@" >> "$0.calls"; sleep 1; echo \'{GOOD}\'\n'
            cl = ["a", "b", "c", "d", "e", "f"]
            ah, ok = make_root(tmp, cl, body)
            r1 = rr.Round(tmp, str(ah), ["p1"], cl, ok, workers_per_profile=2)
            r2 = rr.Round(tmp, str(ah), ["p2"], list(reversed(cl)), ok, workers_per_profile=2)
            import threading
            ts = [threading.Thread(target=r.run, kwargs={"log": lambda *_: None}) for r in (r1, r2)]
            [x.start() for x in ts]
            [x.join() for x in ts]
            calls = (tmp / "fake-ah.calls").read_text().splitlines()
            self.assertEqual(len(calls), 6)  # one run per cluster, none repeated
            self.assertTrue(all(r1.done(c) for c in cl))

    def test_a_stale_claim_is_taken_over_and_a_fresh_one_is_respected(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            ah, ok = make_root(tmp, ["a", "b"], f"echo '{GOOD}'\n")
            claims = tmp / "answers" / ".claims"
            claims.mkdir(parents=True)
            (claims / "a").write_text("other driver")           # fresh: respected
            (claims / "b").write_text("dead driver")            # stale: taken over
            import os
            old = __import__("time").time() - 10_000
            os.utime(claims / "b", (old, old))
            res = rr.Round(tmp, str(ah), ["p"], ["a", "b"], ok).run(log=lambda *_: None)
            self.assertEqual(res, {"b": "ok"})
            self.assertFalse(rr.Round(tmp, str(ah), ["p"], ["a"], ok).done("a"))

    def test_budget_caps_submissions_and_missing_approval_refuses(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            ah, ok = make_root(tmp, ["a", "b", "c"], f"echo '{GOOD}'\n")
            ok.write_text("approved-by: X\nbudget: 2\ndate: d\n")
            res = rr.Round(tmp, str(ah), ["p"], ["a", "b", "c"], ok).run(log=lambda *_: None)
            self.assertEqual(len(res), 2)
            ok.unlink()
            with self.assertRaises(rr.RoundError):
                rr.Round(tmp, str(ah), ["p"], ["c"], ok).run(log=lambda *_: None)


if __name__ == "__main__":
    unittest.main()
