#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests that a test run skipping scripts/run-test-suite.sh is refused while it
inherits an installed Agent Harbor's variables, which the wrapper unsets
(scripts/lib/ambient-ah-vars.sh).

`AH_BIN` is the case that matters: the e2e crates' `resolve_ah_bin` takes it
first, so a hand-typed `AH_TEST_RESOURCE_GUARD=1 cargo nextest run` from a
shell with an installed Agent Harbor tested the installed `ah` instead of the
build (issues/2026-11-24-a-local-task-created-with-ah-priority-low-is-intermittently-stored-as-normal-on-linux.org).

No mock: each test runs the real nextest guard script and the real
`dev-bin/cargo` shim. The only stand-in is the "real" cargo the shim execs, a
script that prints `admitted`, because real cargo would build the workspace
to observe whether it was started at all.
"""

from __future__ import annotations

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

_ROOT = Path(__file__).resolve().parent.parent
_GUARD = _ROOT / "scripts" / "check-test-resource-guard.sh"
_SHIM = _ROOT / "dev-bin" / "cargo"
_LIB = _ROOT / "scripts" / "lib" / "ambient-ah-vars.sh"


def _listed(array: str) -> list[str]:
    result = subprocess.run(
        ["bash", "-c", f'source "$1" && printf "%s\\n" "${{{array}[@]}}"', "_", str(_LIB)],
        capture_output=True,
        text=True,
        check=True,
    )
    return result.stdout.split()


_INSTALLED = _listed("AH_INSTALLED_AH_VARS")
_SESSION = _listed("AH_SESSION_AH_VARS")


def _clean_env() -> dict[str, str]:
    """This process's environment as the wrapper leaves it, admitted."""

    env = {name: value for name, value in os.environ.items() if name not in _INSTALLED}
    env["AH_TEST_RESOURCE_GUARD"] = "1"
    return env


class NextestGuard(unittest.TestCase):
    def _run(self, extra: dict[str, str]) -> tuple[subprocess.CompletedProcess[str], list[str]]:
        with tempfile.TemporaryDirectory() as scratch:
            nextest_env = Path(scratch) / "nextest-env"
            nextest_env.write_text("", encoding="utf-8")
            env = _clean_env() | {"NEXTEST_ENV": str(nextest_env)} | extra
            result = subprocess.run(["bash", str(_GUARD)], env=env, capture_output=True, text=True, check=False)
            return result, nextest_env.read_text(encoding="utf-8").splitlines()

    def test_the_lists_are_not_empty(self) -> None:
        # Vacuity guard: every refusal below depends on the lists being read.
        self.assertIn("AH_BIN", _INSTALLED)
        self.assertIn("AH_SESSION_ID", _SESSION)

    def test_a_clean_admitted_run_passes(self) -> None:
        # Negative control: what scripts/run-test-suite.sh hands nextest.
        result, written = self._run({})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("AH_DEV_MODE=1", written)

    def test_an_installed_ah_bin_is_refused(self) -> None:
        result, written = self._run({"AH_BIN": "/nix/store/x-agent-harbor-cli/bin/ah"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("AH_BIN", result.stdout)
        self.assertEqual(written, [], "a refused run hands its tests nothing")

    def test_every_installed_variable_is_refused(self) -> None:
        for name in _INSTALLED:
            with self.subTest(name=name):
                result, _ = self._run({name: "x"})
                self.assertEqual(result.returncode, 1, f"{name} was admitted")
                self.assertIn(name, result.stdout)

    def test_a_session_variable_is_admitted(self) -> None:
        # The command-trace preload of an agent session puts its socket back
        # after any `unset`, so the session list is not refused (see
        # ah_installed_vars_set); refusing it would refuse the wrapper's runs.
        result, _ = self._run({"AH_CMDTRACE_SOCKET": "/run/x/cmdtrace.sock"})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class CargoTestShim(unittest.TestCase):
    def _run(self, extra: dict[str, str]) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as scratch:
            fake = Path(scratch) / "cargo"
            fake.write_text('#!/usr/bin/env bash\necho admitted\n', encoding="utf-8")
            fake.chmod(0o755)
            env = _clean_env() | {
                "PATH": f"{scratch}{os.pathsep}{os.environ.get('PATH', '')}",
                "CARGO_HOME": scratch,
            } | extra
            return subprocess.run(
                ["bash", str(_SHIM), "test", "-p", "x"], env=env, capture_output=True, text=True, check=False
            )

    def test_a_clean_admitted_cargo_test_runs(self) -> None:
        result = self._run({})
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "admitted"), result.stderr)

    def test_a_cargo_test_with_an_installed_ah_bin_is_refused(self) -> None:
        result = self._run({"AH_BIN": "/nix/store/x-agent-harbor-cli/bin/ah"})
        self.assertEqual(result.returncode, 1)
        self.assertNotIn("admitted", result.stdout)
        self.assertIn("AH_BIN", result.stderr)


if __name__ == "__main__":
    unittest.main()
