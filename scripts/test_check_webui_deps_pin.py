#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the WebUI dependency-pin push gate.

The verdict is a pure function of the pins the flake evaluates, so most cases
feed it pins directly. One case drives `main` against a stand-in `nix` on
PATH, because what the hook prints when evaluation itself fails is the part
an operator reads at `git push`.
"""

from __future__ import annotations

import importlib.util
import io
import json
import os
import shlex
import shutil
import stat
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "scripts" / "hooks" / "check-webui-deps-pin.py"
SPEC = importlib.util.spec_from_file_location("check_webui_deps_pin", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
check = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check)

PINNED = "ad032f923cc383e0784a042609c61e28643e2b619a6ffc3d79019309818d8c5e"
MOVED = "195e8cd0fc9e59bb62c0f016624e54f6465af44e38bbdb0e4f794a0afab54895"


def pins(fingerprint: str, expected: str) -> dict[str, object]:
    return {
        "fingerprint": fingerprint,
        "expectedFingerprint": expected,
        "cacheHash": "sha256-24plmbNs6+2VI8ZfZsfoD9vQ2XasJh8EKef71kRHheU=",
    }


class VerdictTest(unittest.TestCase):
    def test_agreeing_pins_pass(self) -> None:
        self.assertIsNone(check.verdict(pins(PINNED, PINNED)))

    def test_moved_inputs_fail_and_name_the_repin_command(self) -> None:
        message = check.verdict(pins(MOVED, PINNED))
        self.assertIsNotNone(message)
        assert message is not None
        self.assertIn(PINNED, message)
        self.assertIn(MOVED, message)
        self.assertIn("just repin-webui-deps", message)

    def test_missing_or_malformed_pins_fail_closed(self) -> None:
        for broken in (
            {},
            {"fingerprint": MOVED},
            {"fingerprint": "", "expectedFingerprint": ""},
            {"fingerprint": 1, "expectedFingerprint": 1},
        ):
            with self.subTest(broken=broken):
                self.assertIsNotNone(check.verdict(broken))


def pins_json(fingerprint: str) -> str:
    return json.dumps(
        {"fingerprint": fingerprint, "expectedFingerprint": PINNED, "cacheHash": "sha256-x"}
    )


@unittest.skipIf(os.name == "nt", "the stand-in nix is a POSIX shell script")
class MainTest(unittest.TestCase):
    """`main` against a stand-in `nix` that logs its argv and answers per attribute."""

    def run_main(
        self, answers: dict[str, str], env: dict[str, str] | None = None, nix: bool = True
    ) -> tuple[int, str, list[str]]:
        with tempfile.TemporaryDirectory() as bin_dir:
            log = Path(bin_dir) / "argv.log"
            cases = "".join(
                f"  *'#{attribute}') {body} ;;\n" for attribute, body in answers.items()
            )
            script = (
                "#!/bin/sh\n"
                f'printf \'%s\\n\' "$*" >> {shlex.quote(str(log))}\n'
                'case "$3" in\n'
                + cases
                + "  *) echo \"unexpected nix call: $*\" >&2; exit 99 ;;\n"
                "esac\n"
            )
            if nix:
                stub = Path(bin_dir) / "nix"
                stub.write_text(script, encoding="utf-8")
                stub.chmod(stub.stat().st_mode | stat.S_IXUSR)
            # Only git beside the stand-in: git's own directory may hold the
            # real nix (it does on NixOS), which would defeat `nix=False`.
            git = shutil.which("git")
            assert git is not None
            (Path(bin_dir) / "git").symlink_to(git)
            environment = {"PATH": bin_dir, **(env or {})}
            out, err = io.StringIO(), io.StringIO()
            with mock.patch.dict(os.environ, environment), redirect_stdout(out), redirect_stderr(err):
                if "PRE_COMMIT_TO_REF" not in environment:
                    os.environ.pop("PRE_COMMIT_TO_REF", None)
                code = check.main()
            calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
            return code, out.getvalue() + err.getvalue(), calls

    def test_stale_pin_blocks_the_push(self) -> None:
        code, output, _ = self.run_main(
            {"webuiDependencyPins": f"printf '%s' {shlex.quote(pins_json(MOVED))}"}
        )
        self.assertEqual(code, 1)
        self.assertIn("just repin-webui-deps", output)

    def test_agreeing_pin_passes(self) -> None:
        code, _, _ = self.run_main(
            {"webuiDependencyPins": f"printf '%s' {shlex.quote(pins_json(PINNED))}"}
        )
        self.assertEqual(code, 0)

    def test_evaluation_failure_blocks_the_push(self) -> None:
        code, output, _ = self.run_main(
            {"webuiDependencyPins": "echo 'error: boom' >&2; exit 1"}
        )
        self.assertEqual(code, 1)
        self.assertIn("error: boom", output)

    def test_the_pushed_commit_is_evaluated_not_the_checkout(self) -> None:
        head = check.git("rev-parse", "HEAD")
        assert head is not None
        code, _, calls = self.run_main(
            {"webuiDependencyPins": f"printf '%s' {shlex.quote(pins_json(PINNED))}"},
            env={"PRE_COMMIT_TO_REF": head},
        )
        self.assertEqual(code, 0)
        self.assertEqual(len(calls), 1)
        self.assertIn(f"?rev={head}#webuiDependencyPins", calls[0])

    def test_a_branch_deletion_passes_without_evaluating(self) -> None:
        code, _, calls = self.run_main({}, env={"PRE_COMMIT_TO_REF": "0" * 40})
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])

    def test_a_commit_predating_the_pins_falls_back_to_the_assertion(self) -> None:
        missing = "echo \"error: flake does not provide attribute 'webuiDependencyPins'\" >&2; exit 1"
        code, output, _ = self.run_main(
            {
                "webuiDependencyPins": missing,
                "webui-csr-deps.drvPath": "echo 'error: WebUI dependency inputs changed: expected fingerprint a, got b' >&2; exit 1",
            }
        )
        self.assertEqual(code, 1)
        self.assertIn("just repin-webui-deps", output)
        code, _, _ = self.run_main(
            {
                "webuiDependencyPins": missing,
                "webui-csr-deps.drvPath": "printf '%s' '\"/nix/store/x.drv\"'",
            }
        )
        self.assertEqual(code, 0)

    def test_no_nix_outside_windows_fails(self) -> None:
        code, output, _ = self.run_main({}, nix=False)
        self.assertEqual(code, 1)
        self.assertIn("dev shell", output)


if __name__ == "__main__":
    unittest.main()
