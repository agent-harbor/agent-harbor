#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The clippy hook's dep-info workaround, and the detector that says when it is stale.

Under `cargo clippy --no-deps`, clippy 1.94.1 (e408947bf) records the clippy
arguments in the dep-info of a non-primary path dependency under the variable
name `linux`, so every run re-checks that crate and every crate above it
(issues/2026-12-04-under-no-deps-clippy-records-clippy-args-as-linux-so-every-run-re-checks-path-dependencies.org).
The hook sets `linux` to the recorded value for its one `cargo clippy`;
scripts/hooks/clippy-lint-args.sh defines the hook's clippy arguments and the
value, and scripts/hooks/check-clippy-depinfo-workaround.sh warns when the
toolchain no longer needs the workaround or the value no longer matches.

`DetectorOnTheToolchainTests` run the detector against the real toolchain (a
two-crate probe workspace, seconds), so they need the dev shell's cargo and
clippy. The others read files or run bash only.

Each detector run's output goes to its own log file; a failing assertion
names the file and its size instead of printing it.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
HELPER = ROOT / "scripts/hooks/clippy-lint-args.sh"
DETECTOR = ROOT / "scripts/hooks/check-clippy-depinfo-workaround.sh"
#: What clippy 1.94.1 recorded for `--no-deps -- -D warnings`, copied from a
#: real dep-info file (the issue quotes it).
RECORDED = "--no-deps__CLIPPY_HACKERY__-D__CLIPPY_HACKERY__warnings__CLIPPY_HACKERY__"
LOG_DIR = Path(tempfile.mkdtemp(prefix="test-clippy-depinfo-workaround-"))


def helper(expression: str, *args: str) -> str:
    """Source the helper in bash and print `expression` (bash code) with `args` as $@."""

    result = subprocess.run(
        ["bash", "-c", f'. "{HELPER}" && {expression}', "helper", *args],
        capture_output=True,
        text=True,
        check=True,
    )
    return result.stdout.rstrip("\n")


def run_detector(name: str, *args: str) -> tuple[int, str, Path]:
    """Run the detector, keep its output in a log of its own, and return (status, output, log)."""

    log = LOG_DIR / f"{name}.log"
    with log.open("w") as out:
        status = subprocess.run(
            ["bash", str(DETECTOR), *args], stdout=out, stderr=subprocess.STDOUT, cwd=ROOT, check=False
        ).returncode
    return status, log.read_text(), log


def where(log: Path) -> str:
    return f"detector output: {log} ({log.stat().st_size} bytes)"


def clippy_entry() -> str:
    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
    return next(h["entry"] for r in config["repos"] for h in r.get("hooks", []) if h.get("id") == "clippy")


class EncodingTests(unittest.TestCase):
    """The helper computes the value cargo-clippy puts in CLIPPY_ARGS."""

    def test_the_hook_value_is_what_the_toolchain_recorded(self) -> None:
        self.assertEqual(helper('printf "%s" "$CLIPPY_DEPINFO_WORKAROUND_VALUE"'), RECORDED)
        self.assertEqual(helper('printf "%s" "$CLIPPY_DEPINFO_WORKAROUND_VAR"'), "linux")

    def test_no_deps_goes_first_wherever_it_appears_before_the_separator(self) -> None:
        self.assertEqual(
            helper('clippy_args_encoding "$@"', "--locked", "-p", "x", "--no-deps", "--tests", "--", "-D", "warnings"),
            RECORDED,
        )

    def test_without_no_deps_only_the_driver_arguments_are_encoded(self) -> None:
        self.assertEqual(
            helper('clippy_args_encoding "$@"', "--workspace", "--", "-W", "clippy::pedantic"),
            "-W__CLIPPY_HACKERY__clippy::pedantic__CLIPPY_HACKERY__",
        )


class SingleSourceTests(unittest.TestCase):
    """The hook takes its clippy arguments and the workaround from the helper, and sets it for clippy only."""

    def test_the_entry_runs_clippy_with_the_helper_arguments_and_the_scoped_variable(self) -> None:
        entry = clippy_entry()
        code = "\n".join(line for line in entry.splitlines() if not line.lstrip().startswith("#"))
        self.assertIn(". scripts/hooks/clippy-lint-args.sh", code)
        clippy_lines = [line.strip() for line in code.splitlines() if "cargo clippy" in line]
        self.assertEqual(len(clippy_lines), 1, clippy_lines)
        self.assertTrue(
            clippy_lines[0].startswith('env "$CLIPPY_DEPINFO_WORKAROUND_VAR=$CLIPPY_DEPINFO_WORKAROUND_VALUE" cargo clippy '),
            clippy_lines[0],
        )
        self.assertTrue(clippy_lines[0].endswith('"${CLIPPY_HOOK_CARGO_ARGS[@]}" -- "${CLIPPY_HOOK_LINT_ARGS[@]}"'))
        # No second copy of the arguments, and the variable is never exported.
        self.assertNotIn("-D warnings", code)
        self.assertNotIn("--no-deps", code)
        self.assertNotRegex(code, r"\bexport\s+(linux|CLIPPY_DEPINFO_WORKAROUND)")
        self.assertNotRegex(code, r"(^|\s)linux=")

    def test_the_detector_sources_the_same_helper(self) -> None:
        text = DETECTOR.read_text(encoding="utf-8")
        self.assertIn('. "$here/clippy-lint-args.sh"', text)
        self.assertNotIn("-D warnings", text.split("set -uo pipefail", 1)[1])


class DepinfoClassificationTests(unittest.TestCase):
    """`--depinfo` reads one dep-info file and says whether the workaround still fits it."""

    def depinfo(self, name: str, *env_deps: str) -> Path:
        path = LOG_DIR / f"{name}.d"
        lines = [f"{LOG_DIR}/probe_dep.rmeta: src/lib.rs", "", "src/lib.rs:", "", *(f"# env-dep:{e}" for e in env_deps)]
        path.write_text("\n".join(lines) + "\n")
        return path

    def test_a_depinfo_that_records_clippy_args_says_remove_the_workaround(self) -> None:
        dep = self.depinfo("fixed", f"CLIPPY_ARGS={RECORDED}", "CLIPPY_CONF_DIR")
        status, out, log = run_detector("depinfo-fixed", "--depinfo", str(dep))
        self.assertEqual(status, 0, where(log))
        self.assertIn("WARNING", out, where(log))
        self.assertIn("no longer needed", out, where(log))

    def test_a_depinfo_with_the_bug_and_the_matching_value_is_quiet(self) -> None:
        dep = self.depinfo("matched", f"linux={RECORDED}")
        status, out, log = run_detector("depinfo-matched", "--depinfo", str(dep))
        self.assertEqual(status, 0, where(log))
        self.assertNotIn("WARNING", out, where(log))

    def test_a_depinfo_recording_another_name_or_value_says_the_workaround_drifted(self) -> None:
        for name, entry in (("other-name", f"windows={RECORDED}"), ("other-value", "linux=-D__CLIPPY_HACKERY__")):
            with self.subTest(name):
                dep = self.depinfo(name, entry)
                status, out, log = run_detector(f"depinfo-{name}", "--depinfo", str(dep))
                self.assertEqual(status, 0, where(log))
                self.assertIn("no longer matches", out, where(log))
                self.assertIn(entry, out, where(log))

    def test_without_cargo_it_warns_and_still_exits_zero(self) -> None:
        # PATH holds only what the detector needs before it looks for cargo.
        bin_dir = LOG_DIR / "no-cargo-bin"
        bin_dir.mkdir(exist_ok=True)
        dirname = shutil.which("dirname")
        assert dirname is not None
        if not (bin_dir / "dirname").exists():
            (bin_dir / "dirname").symlink_to(dirname)
        log = LOG_DIR / "no-cargo.log"
        with log.open("w") as out:
            status = subprocess.run(
                [shutil.which("bash") or "bash", str(DETECTOR)],
                stdout=out,
                stderr=subprocess.STDOUT,
                env={**os.environ, "PATH": str(bin_dir)},
                check=False,
            ).returncode
        self.assertEqual(status, 0, where(log))
        self.assertIn("WARNING: no cargo on PATH", log.read_text(), where(log))


@unittest.skipUnless(shutil.which("cargo") and shutil.which("cargo-clippy"), "needs the dev shell's cargo and clippy")
class DetectorOnTheToolchainTests(unittest.TestCase):
    """The detector against the pinned toolchain, on its two-crate probe workspace."""

    def test_the_hook_workaround_on_the_current_toolchain_is_quiet(self) -> None:
        status, out, log = run_detector("toolchain-workaround")
        self.assertEqual(status, 0, where(log))
        self.assertNotIn("WARNING", out, where(log))
        self.assertIn(": OK:", out, where(log))

    def test_a_wrong_value_warns_that_the_workaround_drifted(self) -> None:
        wrong = RECORDED.replace("warnings", "warning")
        status, out, log = run_detector("toolchain-wrong-value", "--value", wrong)
        self.assertEqual(status, 0, where(log))
        self.assertIn("no longer matches", out, where(log))
        self.assertRegex(out, re.compile(r"WARNING: a second clippy run .* re-checked crates"), where(log))
        self.assertIn("Checking probe_dep", out, where(log))



if __name__ == "__main__":
    unittest.main()
