#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the batching in the node-based hook wrappers.

Both wrappers split the files prek hands them into command-line-sized
batches so Windows' CreateProcess cap is honoured, and both used to return
as soon as one batch's tool failed. A batch boundary is arithmetic over path
lengths, not a unit of meaning, so that made a whole-repo run a report about
an arbitrary prefix of the repository: the files behind the first failure
were neither checked nor `--fix`ed, and the output gave no sign that
anything had been skipped. The cost is one round trip per batch -- fix what
the run named, push, and the next run names the next batch.
"""

from __future__ import annotations

import importlib.util
import os
import subprocess
import unittest
from pathlib import Path
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
REAL_RUN = subprocess.run


def load(name: str, relative: str):
    path = ROOT / relative
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None, path
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


run_eslint = load("run_eslint", "scripts/hooks/run-eslint.py")
run_node_tool = load("run_node_tool", "scripts/hooks/run-node-tool.py")


def many_files(count: int = 60) -> list[str]:
    """Paths long enough that `count` of them cannot share one batch."""
    return [f"webui/app/src/routes/{'segment/' * 30}file-{index:03d}.ts" for index in range(count)]


class Recorder:
    """Stand in for the tool: record each batch, fail the ones asked for."""

    def __init__(self, failures: dict[int, int]) -> None:
        self.failures = failures
        self.batches: list[list[str]] = []

    def __call__(self, cmd, *args, **kwargs):
        if cmd and str(cmd[0]).endswith("git"):
            # drop_symlinks' own `git ls-files`; let it answer for real.
            return REAL_RUN(cmd, *args, **kwargs)
        self.batches.append([arg for arg in cmd if arg.endswith(".ts")])
        index = len(self.batches) - 1
        return subprocess.CompletedProcess(cmd, self.failures.get(index, 0))

    @property
    def seen(self) -> list[str]:
        return [path for batch in self.batches for path in batch]


class EslintBatchingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.files = many_files()
        self.expected_batches = len(run_eslint.chunk(self.files))
        self.assertGreater(self.expected_batches, 2, "the fixture must span several batches")

    def run_hook(self, failures: dict[int, int]) -> tuple[int, Recorder]:
        recorder = Recorder(failures)
        # IN_NIX_SHELL keeps main() off its nix-build short-circuit.
        with mock.patch.dict(os.environ, {"IN_NIX_SHELL": "1"}):
            with mock.patch.object(run_eslint.subprocess, "run", recorder):
                return run_eslint.main(list(self.files)), recorder

    def test_a_failing_batch_does_not_hide_the_ones_behind_it(self) -> None:
        code, recorder = self.run_hook({0: 3})
        self.assertEqual(code, 3)
        self.assertEqual(len(recorder.batches), self.expected_batches)
        self.assertEqual(recorder.seen, self.files)

    def test_the_first_failing_code_is_the_hook_s_code(self) -> None:
        code, recorder = self.run_hook({1: 3, 2: 1})
        self.assertEqual(code, 3)
        self.assertEqual(len(recorder.batches), self.expected_batches)

    def test_all_green_is_green(self) -> None:
        code, recorder = self.run_hook({})
        self.assertEqual(code, 0)
        self.assertEqual(recorder.seen, self.files)


class NodeToolBatchingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.files = many_files()
        self.expected_batches = len(run_node_tool.chunk(self.files))
        self.assertGreater(self.expected_batches, 2, "the fixture must span several batches")

    def run_hook(self, failures: dict[int, int]) -> tuple[int, Recorder]:
        recorder = Recorder(failures)
        argv = ["prettier", "--check", "--", *self.files]
        with mock.patch.object(run_node_tool.subprocess, "run", recorder):
            return run_node_tool.main(argv), recorder

    def test_a_failing_batch_does_not_hide_the_ones_behind_it(self) -> None:
        code, recorder = self.run_hook({0: 2})
        self.assertEqual(code, 2)
        self.assertEqual(len(recorder.batches), self.expected_batches)
        self.assertEqual(recorder.seen, self.files)

    def test_all_green_is_green(self) -> None:
        code, recorder = self.run_hook({})
        self.assertEqual(code, 0)
        self.assertEqual(recorder.seen, self.files)


if __name__ == "__main__":
    unittest.main()
