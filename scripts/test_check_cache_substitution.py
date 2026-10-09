#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the cache-substitution verdict (scripts/check_cache_substitution.py).

The check exists so that a CI failure can be triaged without re-running
anything: it must say which actions executed, why the cache did not serve
each one, and whether this run published what it built. Each case below pins
one reason the engine can give, using the event names and detail strings
`repro build --measure=trace` writes. The `RealReports` cases replay four real
portable-cache builds of gemini-cli on a Windows workstation -- three
consecutive ones in one store, and a fresh clone of the same revision with an
empty store -- trimmed to the fields the check reads (see each fixture's
`_fixture` note), so a renamed field or event breaks them.
"""

from __future__ import annotations

import io
import json
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

from scripts.check_cache_substitution import (
    CASCADE,
    INELIGIBLE,
    LOOKUP_FAILED,
    MILESTONE,
    MISS,
    NO_TRACE,
    NOT_LOOKED_UP,
    REFUSED,
    RESTORE_FAILED,
    UNSHAREABLE,
    judge,
    main,
    render,
)

FIXTURES = Path(__file__).resolve().parent / "fixtures" / "cache-substitution"


def action(id_: str, status: str, launched: bool, decision: str = "cdHit") -> dict:
    return {"id": id_, "status": status, "launched": launched, "cacheDecision": decision}


def event(action_id: str, name: str, detail: str = "") -> dict:
    return {"seq": 0, "actionId": action_id, "event": name, "detail": detail}


def report(actions: list[dict], trace: list[dict] | None = None, provider: list[dict] | None = None) -> dict:
    return {
        "actions": actions,
        "trace": trace if trace is not None else [],
        "providerCompileActions": provider or [],
    }


def run_main(payload: object, *extra: str) -> tuple[int, str, str]:
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "report.json"
        if isinstance(payload, str):
            path.write_text(payload, encoding="utf-8", newline="\n")
        else:
            path.write_text(json.dumps(payload), encoding="utf-8", newline="\n")
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = main([str(path), *extra])
        return code, out.getvalue(), err.getvalue()


class PassingBuilds(unittest.TestCase):
    def test_every_action_served_passes(self) -> None:
        verdict = judge(
            report(
                [
                    action("fetch", "asCacheHit", False),
                    action("build", "asCacheHit", False),
                    action("install", "asUpToDate", False),
                ],
                [event("fetch", "portable-resolved", "remote strong=aa")],
            )
        )
        self.assertTrue(verdict.passed)
        text = render(verdict)
        self.assertIn("PASS", text)
        self.assertIn("2 from the cache, 1 already up to date", text)

    def test_provider_compile_is_reported_not_judged(self) -> None:
        verdict = judge(
            report(
                [action("build", "asCacheHit", False)],
                provider=[action("provider-compile", "asSucceeded", True, "cdMiss")],
            )
        )
        self.assertTrue(verdict.passed)
        self.assertIn("provider compile ran 1 time(s)", render(verdict))

    def test_exit_status_zero_on_pass(self) -> None:
        code, out, _ = run_main(report([action("a", "asCacheHit", False)]))
        self.assertEqual(code, 0)
        self.assertIn("PASS", out)


class FailingBuilds(unittest.TestCase):
    def test_miss_published_by_this_run_says_rerun(self) -> None:
        verdict = judge(
            report(
                [action("fetch", "asCacheHit", False), action("bundle", "asSucceeded", True, "cdMiss")],
                [
                    event("fetch", "portable-resolved", "remote strong=aa"),
                    event("bundle", "portable-miss", "weak=0123abcd"),
                    event("bundle", "portable-fingerprint", "strong=feed inputs=12"),
                    event("bundle", "portable-memo-published", "strong=feed"),
                ],
            )
        )
        self.assertFalse(verdict.passed)
        [executed] = verdict.executed
        self.assertEqual(executed.id, "bundle")
        self.assertEqual(executed.category, MISS)
        text = render(verdict, "configured")
        self.assertIn("1 of 2 build action(s) executed locally", text)
        self.assertIn("lookup: portable-miss weak=0123abcd", text)
        self.assertIn("published by this run: strong=feed", text)
        self.assertIn("This run PUBLISHED 1 record(s)", text)
        self.assertIn("re-running this job is the expected next step", text)
        self.assertIn(MILESTONE, text)
        self.assertIn("Expected failures, and why they self-heal", text)

    def test_miss_without_publisher_says_rerun_will_not_heal(self) -> None:
        verdict = judge(
            report(
                [action("bundle", "asSucceeded", True, "cdMiss")],
                [event("bundle", "portable-miss", "weak=0123abcd")],
            )
        )
        text = render(verdict, "absent")
        self.assertIn("published NOTHING", text)
        self.assertIn("no publishing key", text)
        self.assertIn("will fail the same way", text)
        self.assertIn("published by this run: no", text)

    def test_publish_failure_is_reported(self) -> None:
        verdict = judge(
            report(
                [action("bundle", "asSucceeded", True, "cdMiss")],
                [
                    event("bundle", "portable-miss", "weak=01"),
                    event("bundle", "portable-memo-publish-failed", "HTTP 403: signer not allowed"),
                ],
            )
        )
        text = render(verdict, "configured")
        self.assertIn("1 publication(s) failed", text)
        self.assertIn("publish FAILED: HTTP 403: signer not allowed", text)

    def test_partial_publication_does_not_promise_a_full_heal(self) -> None:
        verdict = judge(
            report(
                [action("a", "asSucceeded", True), action("b", "asSucceeded", True)],
                [
                    event("a", "portable-miss", "weak=01"),
                    event("a", "portable-memo-published", "strong=aa"),
                    event("b", "portable-miss", "weak=02"),
                    event("b", "portable-memo-publish-failed", "timeout"),
                ],
            )
        )
        text = render(verdict, "configured")
        self.assertIn("1 executed action(s) whose results could be shared were not published", text)
        self.assertNotIn("expected next step", text)

    def test_refused_record_is_a_disagreement_not_a_missing_publication(self) -> None:
        verdict = judge(
            report(
                [action("bundle", "asSucceeded", True, "cdMiss")],
                [event("bundle", "portable-record-refused", "the record names other outputs")],
            )
        )
        self.assertEqual(verdict.executed[0].category, REFUSED)
        self.assertIn("disagree", render(verdict))

    def test_restore_failure_and_its_unresolve_stay_restore_failed(self) -> None:
        verdict = judge(
            report(
                [action("install", "asSucceeded", True, "cdMiss")],
                [
                    event("install", "portable-resolved", "remote strong=aa"),
                    event("install", "portable-restore-failed", "outputs entry not found"),
                    event("install", "portable-unresolved", "its outputs cannot be put in place"),
                ],
            )
        )
        [executed] = verdict.executed
        self.assertEqual(executed.category, RESTORE_FAILED)
        self.assertIn("could not be put in place", render(verdict))

    def test_upstream_cascade(self) -> None:
        verdict = judge(
            report(
                [action("fetch", "asSucceeded", True), action("build", "asSucceeded", True)],
                [
                    event("fetch", "portable-resolved", "remote strong=aa"),
                    event("build", "portable-resolved", "remote strong=bb"),
                    event("fetch", "portable-restore-failed", "digest mismatch"),
                    event("fetch", "portable-unresolved", "its outputs cannot be put in place"),
                    event("build", "portable-unresolved", "an upstream action will execute instead"),
                ],
            )
        )
        categories = {a.id: a.category for a in verdict.executed}
        self.assertEqual(categories, {"fetch": RESTORE_FAILED, "build": CASCADE})

    def test_action_never_looked_up(self) -> None:
        verdict = judge(
            report(
                [action("fetch", "asSucceeded", True), action("build", "asSucceeded", True)],
                [event("fetch", "portable-miss", "weak=01")],
            )
        )
        categories = {a.id: a.category for a in verdict.executed}
        self.assertEqual(categories, {"fetch": MISS, "build": NOT_LOOKED_UP})

    def test_lookup_failure_is_infrastructure_though_a_miss_follows(self) -> None:
        # The engine treats a failed remote query as no hit and traces the miss
        # after it; the failure, not the miss, is the reason.
        verdict = judge(
            report(
                [action("fetch", "asSucceeded", True)],
                [
                    event("fetch", "portable-lookup-failed", "connection refused"),
                    event("fetch", "portable-miss", "weak=01"),
                ],
            )
        )
        self.assertEqual(verdict.executed[0].category, LOOKUP_FAILED)
        text = render(verdict)
        self.assertIn("lookup: portable-lookup-failed connection refused", text)
        self.assertIn("lookup: portable-miss weak=01", text)

    def test_unshareable_action_never_heals(self) -> None:
        verdict = judge(
            report(
                [action("bundle", "asSucceeded", True)],
                [
                    event("bundle", "portable-miss", "weak=01"),
                    event("bundle", "portable-fingerprint-unavailable", "read outside every root: C:/x"),
                ],
            )
        )
        self.assertEqual(verdict.executed[0].category, UNSHAREABLE)
        text = render(verdict, "configured")
        self.assertIn("can NEVER be served", text)
        self.assertIn("read outside every root: C:/x", text)

    def test_ineligible_action_is_not_healed_by_this_jobs_publication(self) -> None:
        # The shape of `node-build` in a real gemini-cli build: node reads
        # entropy, so the engine records a determinism-probe candidate and
        # publishes nothing, while the actions after it are published.
        verdict = judge(
            report(
                [
                    action("node-build", "asSucceeded", True, "cdMiss"),
                    action("node-install", "asSucceeded", True, "cdMiss"),
                ],
                [
                    event("node-build", "portable-miss", "weak=2ba7"),
                    event("node-build", "determinism-probe-candidate", "outputs recorded; the next run with the same inputs decides"),
                    event("node-build", "cache-skip-ineligible", "action-cache publication skipped; reasons=unblessed-entropy"),
                    event("node-install", "portable-memo-published", "strong=d1bf"),
                ],
            )
        )
        categories = {a.id: a.category for a in verdict.executed}
        self.assertEqual(categories, {"node-build": INELIGIBLE, "node-install": NOT_LOOKED_UP})
        text = render(verdict, "configured")
        self.assertIn("will still execute the action(s) below", text)
        self.assertNotIn("expected next step", text)
        self.assertIn("1 of them were not cacheable on this run", text)
        self.assertIn("cacheable: no -- cache-skip-ineligible action-cache publication skipped; reasons=unblessed-entropy", text)
        self.assertIn("probe: determinism-probe-candidate", text)

    def test_no_portable_events_means_the_plane_was_off(self) -> None:
        verdict = judge(
            report(
                [action("bundle", "asSucceeded", True)],
                [event("bundle", "ready", "pool=")],
            )
        )
        self.assertEqual(verdict.executed[0].category, NOT_LOOKED_UP)
        self.assertIn("portable plane was not active", render(verdict))

    def test_report_without_trace(self) -> None:
        verdict = judge(report([action("bundle", "asSucceeded", True)], trace=[]))
        self.assertEqual(verdict.executed[0].category, NO_TRACE)
        self.assertIn("--measure=trace", render(verdict))

    def test_build_failure_is_not_a_cache_verdict(self) -> None:
        verdict = judge(
            report([action("fetch", "asFailed", True), action("build", "asBlocked", False)])
        )
        self.assertFalse(verdict.passed)
        self.assertEqual(verdict.executed, [])
        text = render(verdict)
        self.assertIn("the build did not complete: 2 of 2 action(s) failed or were blocked", text)
        self.assertIn("fetch  [status=asFailed]", text)
        self.assertNotIn("Triage", text)

    def test_build_failure_after_executing_still_lists_the_executed(self) -> None:
        verdict = judge(
            report(
                [action("fetch", "asSucceeded", True), action("build", "asFailed", True)],
                [event("fetch", "portable-miss", "weak=01")],
            )
        )
        text = render(verdict)
        self.assertIn("the build did not complete: 1 of 2", text)
        self.assertIn("1 of 2 build action(s) executed locally", text)
        self.assertIn("lookup: portable-miss weak=01", text)

    def test_empty_graph_fails(self) -> None:
        verdict = judge(report([]))
        self.assertFalse(verdict.passed)
        self.assertIn("no build actions", render(verdict))

    def test_exit_status_one_and_annotation_on_fail(self) -> None:
        import os

        previous = os.environ.get("GITHUB_ACTIONS")
        os.environ["GITHUB_ACTIONS"] = "true"
        try:
            code, out, _ = run_main(report([action("a", "asSucceeded", True)]), "--publisher=absent")
        finally:
            if previous is None:
                del os.environ["GITHUB_ACTIONS"]
            else:
                os.environ["GITHUB_ACTIONS"] = previous
        self.assertEqual(code, 1)
        self.assertIn("::error title=Cache substitution::", out)
        self.assertIn(MILESTONE, out.splitlines()[-1])

    def test_summary_is_appended(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            summary = Path(tmp) / "summary.md"
            summary.write_text("earlier\n", encoding="utf-8", newline="\n")
            code, _, _ = run_main(report([action("a", "asCacheHit", False)]), f"--summary={summary}")
            self.assertEqual(code, 0)
            text = summary.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("earlier\n"))
        self.assertIn("### Cache substitution: PASS", text)

    def test_outputs_name_the_verdict_and_probe_candidates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            outputs = Path(tmp) / "outputs"
            code, _, _ = run_main(
                report(
                    [action("node-build", "asSucceeded", True), action("install", "asSucceeded", True)],
                    [
                        event("node-build", "portable-miss", "weak=01"),
                        event("node-build", "determinism-probe-candidate", "outputs recorded"),
                        event("node-build", "cache-skip-ineligible", "reasons=unblessed-entropy"),
                        event("install", "portable-memo-published", "strong=aa"),
                    ],
                ),
                f"--outputs={outputs}",
                "--summary=",
            )
            lines = outputs.read_text(encoding="utf-8").splitlines()
        self.assertEqual(code, 1)
        self.assertEqual(
            lines, ["verdict=fail", "executed=2", "published=1", "probe-candidates=1"]
        )

    def test_outputs_on_an_unjudgeable_report(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            outputs = Path(tmp) / "outputs"
            code, _, _ = run_main("{", f"--outputs={outputs}")
            self.assertEqual(code, 2)
            self.assertEqual(outputs.read_text(encoding="utf-8"), "verdict=unjudgeable\n")


class UnjudgeableReports(unittest.TestCase):
    def test_missing_file(self) -> None:
        err = io.StringIO()
        with redirect_stderr(err), redirect_stdout(io.StringIO()):
            code = main(["does-not-exist.json"])
        self.assertEqual(code, 2)
        self.assertIn("cannot read", err.getvalue())

    def test_not_json(self) -> None:
        code, _, err = run_main("{not json")
        self.assertEqual(code, 2)
        self.assertIn("is not JSON", err)

    def test_not_a_build_report(self) -> None:
        code, _, err = run_main({"schema": "something-else"})
        self.assertEqual(code, 2)
        self.assertIn("no top-level `actions` array", err)


class RealReports(unittest.TestCase):
    """Reports captured from real `repro build` runs, trimmed to what the check reads."""

    def load(self, name: str) -> dict:
        return json.loads((FIXTURES / name).read_text(encoding="utf-8"))

    # executed, admitted and served are three consecutive builds of gemini-cli
    # in one store; clean-checkout is the same revision cloned elsewhere.

    def test_real_first_build_names_the_entropy_refusal(self) -> None:
        verdict = judge(self.load("executed.json"))
        self.assertFalse(verdict.passed)
        categories = {a.id: a.category for a in verdict.executed}
        self.assertEqual(
            categories,
            {
                "node-build-geminiCliSource": INELIGIBLE,
                "node-install-geminiCliSource": NOT_LOOKED_UP,
                "autotools-stage-executable-geminiCliSource-gemini": NOT_LOOKED_UP,
                "install-mirror-geminiCliSource": NOT_LOOKED_UP,
            },
        )
        self.assertEqual([a.id for a in verdict.probe_candidates], ["node-build-geminiCliSource"])
        self.assertEqual(len(verdict.published), 3)
        text = render(verdict, "configured")
        self.assertIn("4 of 6 build action(s) executed locally (2 served)", text)
        self.assertIn("reasons=unblessed-entropy", text)
        self.assertIn("will still execute the action(s) below", text)

    def test_real_second_build_publishes_the_admitted_action(self) -> None:
        verdict = judge(self.load("admitted.json"))
        self.assertFalse(verdict.passed)
        [node_build] = [a for a in verdict.executed if a.id == "node-build-geminiCliSource"]
        self.assertEqual(node_build.category, MISS)
        self.assertEqual(node_build.probe.event, "determinism-probe-verified")
        self.assertIsNotNone(node_build.published)
        self.assertEqual(verdict.probe_candidates, [])

    def test_real_clean_checkout_names_why_everything_executed(self) -> None:
        # A fresh clone elsewhere, empty store and action cache, no publisher:
        # the job's situation on a runner.
        verdict = judge(self.load("clean-checkout.json"))
        self.assertFalse(verdict.passed)
        categories = {a.id: a.category for a in verdict.executed}
        self.assertEqual(
            categories,
            {
                "npm-fetch-geminiCliSource": RESTORE_FAILED,
                "npm-vendor-geminiCliSource": CASCADE,
                "node-build-geminiCliSource": INELIGIBLE,
                "node-install-geminiCliSource": NOT_LOOKED_UP,
                "autotools-stage-executable-geminiCliSource-gemini": NOT_LOOKED_UP,
                "install-mirror-geminiCliSource": NOT_LOOKED_UP,
            },
        )
        text = render(verdict, "absent")
        self.assertIn("6 of 6 build action(s) executed locally (0 served)", text)
        self.assertIn("restore: portable-restore-failed no outputs published for this record", text)
        self.assertIn("lookup: portable-miss weak=2ba74f91", text)
        self.assertIn("published NOTHING", text)

    def test_real_third_build_is_served_and_passes(self) -> None:
        verdict = judge(self.load("served.json"))
        self.assertTrue(verdict.passed, render(verdict))
        self.assertIn("all 6 build action(s) were served (6 from the cache", render(verdict))


if __name__ == "__main__":
    unittest.main()
