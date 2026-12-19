#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The clippy hook's dep-info workaround, and the detector that says when it is stale.

Under `cargo clippy --no-deps`, clippy 1.94.1 (e408947bf) records the clippy
arguments in the dep-info of a non-primary path dependency under a variable
name other than CLIPPY_ARGS, one that differs by platform and crate (`linux`,
`macos`, `64`, a feature name, ...), so every run re-checks that crate and
every crate above it
(issues/2026-12-15-clippy-records-clippy-args-under-names-other-than-linux-so-the-depinfo-workaround-misses-some-crates.org).
The hook reads those names from the dep-info in its target directory and sets
each to the recorded value for its one `cargo clippy`;
scripts/hooks/clippy-lint-args.sh defines the hook's clippy arguments, the
value and that derivation, and scripts/hooks/check-clippy-depinfo-workaround.sh
warns when the toolchain no longer needs the workaround or the workaround no
longer keeps a repeated run warm.

`DetectorOnTheToolchainTests` run the detector against the real toolchain (a
three-crate probe workspace, seconds), so they need the dev shell's cargo and
clippy. `HookEntryTests` run the hook entry itself with stub tools (the
fixture of scripts/test_clippy_hook_preload.py, whose docstring justifies the
stubs: the entry's own logic is under test, not cargo). The others read files
or run bash only.

Each detector run's output goes to its own log file; a failing assertion
names the file and its size instead of printing it.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.test_clippy_hook_preload import EntryFixture  # noqa: E402

HELPER = ROOT / "scripts/hooks/clippy-lint-args.sh"
DETECTOR = ROOT / "scripts/hooks/check-clippy-depinfo-workaround.sh"
#: What clippy 1.94.1 recorded for `--no-deps -- -D warnings`, copied from a
#: real dep-info file (the issue quotes it).
RECORDED = "--no-deps__CLIPPY_HACKERY__-D__CLIPPY_HACKERY__warnings__CLIPPY_HACKERY__"
LOG_DIR = Path(tempfile.mkdtemp(prefix="test-clippy-depinfo-workaround-"))


def helper(expression: str, *args: str, env: dict[str, str] | None = None) -> str:
    """Source the helper in bash and print `expression` (bash code) with `args` as $@."""

    result = subprocess.run(
        ["bash", "-c", f'. "{HELPER}" && {expression}', "helper", *args],
        capture_output=True,
        text=True,
        check=True,
        env=env,
    )
    return result.stdout.rstrip("\n")


def write_depinfo(path: Path, *env_deps: str) -> Path:
    """A dep-info file shaped like rustc's, with one `# env-dep:` line per entry."""

    path.parent.mkdir(parents=True, exist_ok=True)
    lines = [f"{path.with_suffix('.rmeta')}: src/lib.rs", "", "src/lib.rs:", "", *(f"# env-dep:{e}" for e in env_deps)]
    path.write_text("\n".join(lines) + "\n")
    return path


def run_detector(name: str, *args: str) -> tuple[int, str, Path]:
    """Run the detector, keep its output in a log of its own, and return (status, output, log)."""

    log = LOG_DIR / f"{name}.log"
    with log.open("w") as out:
        status = subprocess.run(
            ["bash", str(DETECTOR), *args], stdout=out, stderr=subprocess.STDOUT, cwd=ROOT, check=False
        ).returncode
    return status, log.read_text(), log


def where(log: Path) -> str:
    return f"output: {log} ({log.stat().st_size} bytes)"


def clippy_entry() -> str:
    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
    return next(h["entry"] for r in config["repos"] for h in r.get("hooks", []) if h.get("id") == "clippy")


class EncodingTests(unittest.TestCase):
    """The helper computes the value cargo-clippy puts in CLIPPY_ARGS."""

    def test_the_hook_value_is_what_the_toolchain_recorded(self) -> None:
        self.assertEqual(helper('printf "%s" "$CLIPPY_DEPINFO_WORKAROUND_VALUE"'), RECORDED)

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


#: Prints the two arrays clippy_depinfo_workaround_env sets, one element per line.
SHOW_WORKAROUND_ENV = (
    'clippy_depinfo_workaround_env "$@"; '
    'for x in "${CLIPPY_DEPINFO_WORKAROUND_ENV[@]}"; do printf "env %s\\n" "$x"; done; '
    'for x in "${CLIPPY_DEPINFO_WORKAROUND_REFUSED[@]}"; do printf "refused %s\\n" "$x"; done'
)


class WorkaroundNamesTests(unittest.TestCase):
    """The hook derives the variables to set from the dep-info in its target directory."""

    def setUp(self) -> None:
        self.target = Path(tempfile.mkdtemp(prefix="target-", dir=LOG_DIR))

    def derived(self, *args: str, env: dict[str, str] | None = None) -> tuple[list[str], list[str]]:
        lines = helper(SHOW_WORKAROUND_ENV, *args, env=env).splitlines()
        return (
            [line.removeprefix("env ") for line in lines if line.startswith("env ")],
            [line.removeprefix("refused ") for line in lines if line.startswith("refused ")],
        )

    def test_every_name_the_target_directory_records_the_value_under_is_set_once(self) -> None:
        deps = self.target / "debug/deps"
        # The names the issue and the macOS target directory show, as the
        # crates' and the build scripts' dep-info record them.
        write_depinfo(deps / "dep2-1.d", f"macos={RECORDED}")
        write_depinfo(deps / "dep-2.d", "CARGO_PKG_NAME=dep", f"64={RECORDED}")
        write_depinfo(deps / "again-3.d", f"macos={RECORDED}")
        write_depinfo(deps / "top-4.d", f"CLIPPY_ARGS={RECORDED}", "CLIPPY_CONF_DIR")
        write_depinfo(self.target / "debug/build/mux-5/build_script_build-5.d", f"copilot-cli={RECORDED}")
        write_depinfo(self.target / "aarch64-apple-darwin/debug/deps/cross-6.d", f"little={RECORDED}")
        # Another value (a hand run with other lint arguments), a file that is
        # not dep-info, and a file below a build script's directory: none is read.
        write_depinfo(deps / "other-7.d", "linux=-D__CLIPPY_HACKERY__")
        write_depinfo(deps / "notdepinfo-8.rmeta", f"rmeta={RECORDED}")
        write_depinfo(self.target / "debug/build/mux-5/out/nested.d", f"nested={RECORDED}")
        names, refused = self.derived(str(self.target))
        self.assertEqual(names, [f"{n}={RECORDED}" for n in ("64", "copilot-cli", "little", "macos")])
        self.assertEqual(refused, [])

    def test_names_that_could_change_the_build_are_refused(self) -> None:
        deps = self.target / "debug/deps"
        write_depinfo(
            deps / "a-1.d",
            f"RUSTC_WRAPPER={RECORDED}",
            f"https_proxy={RECORDED}",
            f"already_set={RECORDED}",
            f"linux={RECORDED}",
        )
        names, refused = self.derived(str(self.target), env={**os.environ, "already_set": "1"})
        self.assertEqual(names, [f"linux={RECORDED}"])
        self.assertEqual(refused, ["RUSTC_WRAPPER", "already_set", "https_proxy"])

    def test_names_a_crate_or_build_script_reads_are_refused(self) -> None:
        # Setting a variable that some crate reads with `env!`/`option_env!`
        # (its dep-info records the name unset or with its own value), or that
        # a build script declares with `rerun-if-env-changed`, would change
        # what that crate compiles, not just cargo's fingerprint.
        deps = self.target / "debug/deps"
        write_depinfo(deps / "a-1.d", f"macos={RECORDED}", f"64={RECORDED}", f"little={RECORDED}")
        write_depinfo(deps / "b-2.d", f"neovim={RECORDED}", f"linux={RECORDED}", f"gnu={RECORDED}")
        write_depinfo(deps / "reads-macos-3.d", "macos", "CARGO_PKG_NAME=reads")
        write_depinfo(self.target / "debug/build/x-4/build_script_build-4.d", "64=a value of its own")
        out = self.target / "debug/build/y-5/output"
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text("cargo:rerun-if-changed=build.rs\ncargo:rerun-if-env-changed=little\n")
        out = self.target / "aarch64-apple-darwin/debug/build/z-6/output"
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text("cargo::rerun-if-env-changed=neovim\n")
        # Another clippy argument encoding under `linux` is the same defect
        # (a hand run with other lint arguments), not a crate reading it.
        write_depinfo(deps / "hand-7.d", "linux=-W__CLIPPY_HACKERY__")
        names, refused = self.derived(str(self.target))
        self.assertEqual(names, [f"{n}={RECORDED}" for n in ("gnu", "linux")])
        self.assertEqual(refused, ["64", "little", "macos", "neovim"])

    def test_a_missing_or_empty_target_directory_sets_nothing(self) -> None:
        self.assertEqual(self.derived(str(self.target / "absent")), ([], []))
        self.assertEqual(self.derived(str(self.target)), ([], []))
        (self.target / "debug/deps").mkdir(parents=True)
        (self.target / "debug/build").mkdir(parents=True)
        self.assertEqual(self.derived(str(self.target)), ([], []))

    def test_a_given_value_replaces_the_hooks(self) -> None:
        write_depinfo(self.target / "debug/deps/a-1.d", f"macos={RECORDED}", "linux=-W__CLIPPY_HACKERY__")
        names, _ = self.derived(str(self.target), "-W__CLIPPY_HACKERY__")
        self.assertEqual(names, ["linux=-W__CLIPPY_HACKERY__"])


class SingleSourceTests(unittest.TestCase):
    """The hook takes its clippy arguments and the workaround from the helper, and sets it for clippy only."""

    def test_the_entry_runs_clippy_with_the_helper_arguments_and_the_scoped_variable(self) -> None:
        entry = clippy_entry()
        code = "\n".join(line for line in entry.splitlines() if not line.lstrip().startswith("#"))
        self.assertIn(". scripts/hooks/clippy-lint-args.sh", code)
        lines = [line.strip() for line in code.splitlines()]
        clippy_lines = [line for line in lines if "cargo clippy" in line]
        self.assertEqual(len(clippy_lines), 1, clippy_lines)
        self.assertTrue(
            clippy_lines[0].startswith('env "${CLIPPY_DEPINFO_WORKAROUND_ENV[@]}" cargo clippy '),
            clippy_lines[0],
        )
        # The variables are derived from cargo's own target directory, before the run.
        derive = 'clippy_depinfo_workaround_env "${CARGO_TARGET_DIR:-${CARGO_BUILD_TARGET_DIR:-target}}"'
        self.assertIn(derive, lines)
        self.assertLess(lines.index(derive), lines.index(clippy_lines[0]))
        self.assertTrue(clippy_lines[0].endswith('"${CLIPPY_HOOK_CARGO_ARGS[@]}" -- "${CLIPPY_HOOK_LINT_ARGS[@]}"'))
        # No second copy of the arguments, and the variable is never exported.
        self.assertNotIn("-D warnings", code)
        self.assertNotIn("--no-deps", code)
        self.assertNotRegex(code, r"\bexport\s+(linux|macos|CLIPPY_DEPINFO_WORKAROUND)")
        self.assertNotRegex(code, r"(^|\s)(linux|macos)=")

    def test_the_detector_sources_the_same_helper(self) -> None:
        text = DETECTOR.read_text(encoding="utf-8")
        self.assertIn('. "$here/clippy-lint-args.sh"', text)
        self.assertNotIn("-D warnings", text.split("set -uo pipefail", 1)[1])


class DepinfoClassificationTests(unittest.TestCase):
    """`--depinfo` reads one dep-info file and says whether the workaround still fits it."""

    def depinfo(self, name: str, *env_deps: str) -> Path:
        return write_depinfo(LOG_DIR / f"{name}.d", *env_deps)

    def test_a_depinfo_that_records_clippy_args_says_remove_the_workaround(self) -> None:
        dep = self.depinfo("fixed", f"CLIPPY_ARGS={RECORDED}", "CLIPPY_CONF_DIR")
        status, out, log = run_detector("depinfo-fixed", "--depinfo", str(dep))
        self.assertEqual(status, 0, where(log))
        self.assertIn("WARNING", out, where(log))
        self.assertIn("no longer needed", out, where(log))

    def test_a_depinfo_with_the_bug_and_the_matching_value_is_quiet(self) -> None:
        # Under whichever name: each is one the workaround sets.
        for name in ("linux", "macos", "64", "neovim", "copilot-cli"):
            with self.subTest(name):
                dep = self.depinfo(f"matched-{name}", f"{name}={RECORDED}")
                status, out, log = run_detector(f"depinfo-matched-{name}", "--depinfo", str(dep))
                self.assertEqual(status, 0, where(log))
                self.assertNotIn("WARNING", out, where(log))

    def test_a_depinfo_recording_a_refused_name_or_another_value_says_the_workaround_drifted(self) -> None:
        for name, entry in (
            ("refused-name", f"RUSTC_WRAPPER={RECORDED}"),
            ("proxy-name", f"https_proxy={RECORDED}"),
            ("other-value", "linux=-D__CLIPPY_HACKERY__"),
        ):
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
        # The probe's two non-primary crates record CLIPPY_ARGS under two
        # different names (`macos` and `64` on macOS), so a workaround that
        # set one fixed name would leave a crate re-checked: the probe covers
        # the general case, not one platform's usual name. This holds on every
        # target: the name is the sixth string the crate's session interned,
        # rustc interns the `--cfg feature=...` values before the target's cfg
        # values (`parse_cfg` before `build_configuration` in
        # rustc_interface's interface.rs), and the featureless crate's name is
        # a target cfg value (`linux`, `macos`). So probe_feat's two features
        # come before that position and its sixth string is a feature or one
        # interned earlier, never the same string.
        found = re.search(r"\(it set: ([^)]*)\)", out)
        self.assertIsNotNone(found, where(log))
        assert found is not None
        self.assertGreaterEqual(len(set(found.group(1).split())), 2, where(log))

    def test_a_wrong_value_warns_that_the_workaround_drifted(self) -> None:
        wrong = RECORDED.replace("warnings", "warning")
        status, out, log = run_detector("toolchain-wrong-value", "--value", wrong)
        self.assertEqual(status, 0, where(log))
        self.assertIn("no longer matches", out, where(log))
        self.assertRegex(out, re.compile(r"WARNING: a second clippy run .* re-checked crates"), where(log))
        self.assertIn("Checking probe_dep", out, where(log))



class HookEntryTests(EntryFixture):
    """The clippy hook entry passes the derived variables to its cargo clippy, and only to it."""

    def test_the_entry_sets_each_recorded_name_for_cargo_clippy(self) -> None:
        target = self.tmp / "target"
        write_depinfo(target / "debug/deps/a-1.d", f"macos={RECORDED}")
        write_depinfo(target / "debug/deps/b-2.d", f"64={RECORDED}")
        write_depinfo(target / "debug/deps/c-3.d", f"RUSTC_WRAPPER={RECORDED}")
        self.env["CARGO_TARGET_DIR"] = str(target)
        self.env.pop("CARGO_BUILD_TARGET_DIR", None)
        result = self.run_entry({})
        log = LOG_DIR / "hook-entry.log"
        log.write_text(self.output)
        self.assertEqual(result.returncode, 0, where(log))
        _, env = self.clippy_call()
        self.assertEqual(env.get("macos"), RECORDED, where(log))
        self.assertEqual(env.get("64"), RECORDED, where(log))
        self.assertNotIn("RUSTC_WRAPPER", env, where(log))
        self.assertNotIn("linux", env, where(log))
        self.assertIn("may not set RUSTC_WRAPPER", self.output, where(log))
        # Only the lint gets them: the toolchain check's cargo calls do not.
        for argv, other in self.cargo_calls():
            if argv[:2] != ["clippy", "--locked"]:
                self.assertNotIn("macos", other, (argv, where(log)))


if __name__ == "__main__":
    unittest.main()
