#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the `proxy-fed-baseline-prod` mechanism of
scripts/measure_manager_fork_live.py (specs/Manager-Agent.md FM-AREQ36).

The live measurement itself needs a provider and is run by hand; these cases
pin what the script hands the production feed stage and what it reads back,
so that a measured row is the production stage's and not the TEST-ONLY one's:

- each call's proxy gets `--manager-feed` with the spec the Manager host would
  build for it (role, conversation, the run's one state directory, the
  production margin), on the local path and through the `fleet-local` shim;
- no TEST-ONLY `AH_TEST_MANAGER_FEED_*` variable reaches that proxy;
- `report` counts the stage's answered feeds and its warm calls from each
  call's `synthesized-turns.jsonl`.
"""

from __future__ import annotations

import argparse
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from scripts import measure_manager_fork_live as live

BASELINE = "6f9a1c2e-1111-4222-8333-944455556666"


def runner(out: Path, mechanism: str, path: str = "local") -> live.Runner:
    args = argparse.Namespace(proxy_bin="/bin/llm-api-proxy", shim=None, normalize=False,
                              account_file=None, call_timeout=5)
    with mock.patch.object(live.subprocess, "run"):
        return live.Runner("claude", path, mechanism, out, args)


def manager_feed(command: list[str]) -> dict | None:
    if "--manager-feed" not in command:
        return None
    return json.loads(command[command.index("--manager-feed") + 1])


class FeedSpec(unittest.TestCase):
    def test_each_call_gets_the_spec_the_manager_host_builds(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            run = runner(Path(tmp), "proxy-fed-baseline-prod")
            state = str(Path(tmp) / "feed-state")
            for role, args, expected in [
                ("baseline", ["-p", "seed", "--session-id", BASELINE], "baseline"),
                ("feed", ["-p", "entry", "--resume", BASELINE], "baseline"),
                ("fork0", ["-p", "q", "--resume", BASELINE, "--fork-session"], "fork"),
            ]:
                spec = json.loads(run.feed_spec(role, args))
                self.assertEqual(spec, {"role": expected, "baseline_conversation": BASELINE,
                                        "state_dir": state, "fork_margin_blocks": 5})
            self.assertTrue(Path(state).is_dir())

    def test_other_mechanisms_get_none(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            for mechanism in ("proxy-fed-baseline", "native-fork", "continue-forward"):
                run = runner(Path(tmp), mechanism)
                self.assertIsNone(run.feed_spec("baseline", ["--session-id", BASELINE]))

    def test_a_call_without_a_conversation_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            run = runner(Path(tmp), "proxy-fed-baseline-prod")
            with self.assertRaises(RuntimeError):
                run.feed_spec("feed", ["-p", "entry"])


class LocalWrapper(unittest.TestCase):
    def test_the_stock_proxy_gets_the_spec_and_no_test_only_stage(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            run = runner(Path(tmp), "proxy-fed-baseline-prod")
            spec = run.feed_spec("feed", ["--resume", BASELINE])
            command, env = run.wrapper("n", Path(tmp) / "call", spec)
            self.assertEqual(command[1], "raw-tls-mitm-launch")
            self.assertEqual(manager_feed(command)["role"], "baseline")
            self.assertLess(command.index("--manager-feed"), command.index("--"))
            self.assertFalse([k for k in env if k.startswith("AH_TEST_MANAGER_FEED")])

    def test_the_poc_mechanism_still_uses_the_test_only_stage(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            run = runner(Path(tmp), "proxy-fed-baseline")
            command, env = run.wrapper("n", Path(tmp) / "call", None)
            self.assertIsNone(manager_feed(command))
            self.assertIn("AH_TEST_MANAGER_FEED_MARKER", env)


class FleetLocalShim(unittest.TestCase):
    def test_the_shims_proxy_gets_the_spec(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            run = runner(Path(tmp), "proxy-fed-baseline-prod", path="fleet-local")
            call_dir = Path(tmp) / "call-00-fork0"
            call_dir.mkdir()
            spec = run.feed_spec("fork0", ["--resume", BASELINE, "--fork-session"])
            with mock.patch.object(live.shutil, "which", return_value="/bin/true"):
                command, env = run.wrapper("n", call_dir, spec)
            self.assertEqual(command[:2], ["ah", "claude"])
            config = json.loads((call_dir / "codex-shim.json").read_text())
            self.assertEqual(config["manager_feed"], spec)
            self.assertFalse(config["feed"])
            # What the shim then runs, as `ah` would start it.
            shim_env = {live.CODEX_SHIM_CONFIG_ENV: str(call_dir / "codex-shim.json")}
            with mock.patch.dict(os.environ, shim_env, clear=True), \
                    mock.patch.object(live.os, "execve") as execve:
                live.cmd_claude_inner(["-p", "q", "--resume", BASELINE, "--fork-session"])
            proxy_command, proxy_env = execve.call_args.args[1], execve.call_args.args[2]
            self.assertEqual(manager_feed(proxy_command)["role"], "fork")
            self.assertLess(proxy_command.index("--manager-feed"), proxy_command.index("--"))
            self.assertFalse([k for k in proxy_env if k.startswith("AH_TEST_MANAGER_FEED")])


class Report(unittest.TestCase):
    def test_report_reads_the_stages_warm_calls_and_counts_feeds_fed_locally(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            (out / "meta.json").write_text(json.dumps(
                {"agent": "claude", "mechanism": "proxy-fed-baseline-prod", "path": "local",
                 "seed_entries": 12}))
            calls = [{"index": 0, "role": "baseline"}, {"index": 1, "role": "feed"},
                     {"index": 2, "role": "fork0", "cache_read": 100, "cache_write": 10,
                      "input": 3},
                     # A feed the provider answered: not fed locally.
                     {"index": 3, "role": "feed", "cache_read": 0, "cache_write": 0, "input": 0,
                      "prompt_tokens": 0},
                     {"index": 4, "role": "feed", "cache_read": 7, "input": 1}]
            (out / "calls.jsonl").write_text("".join(json.dumps(c) + "\n" for c in calls))
            warm = {"input_tokens": 4, "cache_creation_input_tokens": 1000,
                    "cache_read_input_tokens": 50}
            for name, records in [
                ("call-00-baseline", [{"kind": "manager_feed_turn", "warm": False}]),
                ("call-01-feed", [{"kind": "manager_feed_turn", "warm": True,
                                   "warm_call": {"status": 200, "usage": warm}},
                                  {"kind": "monitor_bootstrap"}]),
            ]:
                ledger = out / name / "mitm" / "synthesized-turns.jsonl"
                ledger.parent.mkdir(parents=True)
                ledger.write_text("".join(json.dumps(r) + "\n" for r in records))
            row = live.summarize(out)
            # The two feeds that report no usage; never the baseline's seed call.
            self.assertEqual(row["fed_locally"], 2)
            self.assertEqual(row["warm_calls"], 1)
            self.assertEqual(row["warm_write"], 1000)
            self.assertEqual(row["warm_read"], 50)
            self.assertEqual(row["equiv_total"],
                             round(3 + 2.0 * 10 + 0.05 * 100 + 1 + 0.05 * 7
                                   + 4 + 2.0 * 1000 + 0.05 * 50))


if __name__ == "__main__":
    unittest.main()
