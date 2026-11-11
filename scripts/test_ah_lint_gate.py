#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The milestone hooks build `ah` only for a commit that needs it, and only with disk to spare.

A spec-only commit on a fleet manager's Mac ran `milestone-lint`, whose entry
built the whole `ah-cli` graph into a cold target directory, and took the host
from 11G to 1.2G free (issues/2026-11-08-the-milestone-hooks-build-ah-for-a-
docs-only-commit-and-no-hook-checks-free-disk-before-cargo.org). These tests
run the hook entries from .pre-commit-config.yaml, as prek does (the entry's
argv plus the matched files), in a synthetic repository holding the real gate
scripts, and pin three behaviours:

* a commit that stages only docs runs no cargo;
* a commit that stages code still builds `ah` first, and lints with the fresh
  binary;
* a filesystem with less free space than the floor makes the hook refuse
  before cargo starts, with a message that says why and how to move the floor.

No test fills a disk or runs a real build. `cargo` is a stub that records its
argv and "builds" a stub `ah`; `df` is a stub that reports a chosen amount of
free space, which is the one thing the guard asks the platform. Stubbing `df`
is justified because creating the real condition (a nearly full filesystem)
would be the incident being prevented; everything else -- git, the staged
index, the entry text, the scripts -- is real.
"""

from __future__ import annotations

import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

GATE_SCRIPTS = ("ah_lint_gate.py", "cargo_disk_guard.py")
GIB_KB = 1024 * 1024
STATUS_PATH = "milestones/Durable-Execution-State-and-HA.milestones.org"

#: Records every call, and "builds" `ah` by copying the stub `ah` into
#: $CARGO_TARGET_DIR (or ./target) as the real build would.
STUB_CARGO = """#!/usr/bin/env bash
set -euo pipefail
{ printf 'invocation\\n'; for arg in "$@"; do printf '%s\\n' "$arg"; done; } >>"$STUB_CARGO_LOG"
if [ "${STUB_CARGO_STATUS:-0}" -ne 0 ]; then exit "$STUB_CARGO_STATUS"; fi
target_root="${CARGO_TARGET_DIR:-target}"
mkdir -p "$target_root/debug"
cp "$STUB_AH" "$target_root/debug/ah"
"""

STUB_AH = """#!/usr/bin/env bash
set -euo pipefail
{ printf 'invocation\\n'; for arg in "$@"; do printf '%s\\n' "$arg"; done; } >>"$STUB_AH_LOG"
exit "${STUB_AH_STATUS:-0}"
"""

#: `df -Pk <path>` as POSIX prints it, with the available column taken from
#: $STUB_DF_AVAIL_KB, and the operand recorded.
STUB_DF = """#!/usr/bin/env bash
printf '%s\\n' "$*" >>"$STUB_DF_LOG"
echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'
echo "stubfs 999999999 1 ${STUB_DF_AVAIL_KB} 99% /"
"""


def hook_entry(hook_id: str) -> list[str]:
    """The argv prek starts for `hook_id`, before it appends the matched files."""
    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
    for repo in config["repos"]:
        for hook in repo["hooks"]:
            if hook["id"] == hook_id:
                return shlex.split(hook["entry"]) + list(hook.get("args", []))
    raise AssertionError(f"no {hook_id} hook in .pre-commit-config.yaml")


def write_executable(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)


class Scenario:
    """A throwaway repository with the gate scripts, stub tools and a log per tool."""

    def __init__(self, base: Path) -> None:
        self.repo = base / "repo"
        self.bin = base / "stub-bin"
        self.target = base / "cargo-target"
        self.cargo_log = base / "cargo.log"
        self.ah_log = base / "ah.log"
        self.df_log = base / "df.log"
        self.env = {
            **scrubbed_git_env(),
            "PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}",
            "CARGO_TARGET_DIR": str(self.target),
            "STUB_CARGO_LOG": str(self.cargo_log),
            "STUB_AH_LOG": str(self.ah_log),
            "STUB_AH": str(base / "stub-ah"),
            "STUB_DF_LOG": str(self.df_log),
            "STUB_DF_AVAIL_KB": str(500 * GIB_KB),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_SYSTEM": os.devnull,
            # Bytecode written into the repository would be staged by `git add -A`.
            "PYTHONDONTWRITEBYTECODE": "1",
        }
        self.env.pop("AH_HOOK_MIN_FREE_DISK_GB", None)
        write_executable(self.bin / "cargo", STUB_CARGO)
        write_executable(self.bin / "df", STUB_DF)
        write_executable(base / "stub-ah", STUB_AH)

        self.repo.mkdir()
        self.git("init", "-q", "-b", "main")
        for script in GATE_SCRIPTS:
            self.write(f"scripts/hooks/{script}", (ROOT / "scripts/hooks" / script).read_text(encoding="utf-8")) \
                if (ROOT / "scripts/hooks" / script).exists() else None
        self.write("crates/x/src/lib.rs", "pub fn x() {}\n")
        self.write("specs/Spec.md", "# Spec\n")
        self.write(STATUS_PATH, "#+TITLE: m\n")
        self.git("add", "-A")
        self.commit("initial", "2026-01-01T00:00:00Z")

    def write(self, relative: str, content: str) -> None:
        path = self.repo / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def git(self, *args: str) -> str:
        done = subprocess.run(
            ["git", "-c", "commit.gpgsign=false", "-c", "user.name=T", "-c", "user.email=t@example.invalid", *args],
            cwd=self.repo, env=self.env, check=True, text=True, capture_output=True,
        )
        return done.stdout

    def commit(self, message: str, when: str) -> None:
        self.env["GIT_COMMITTER_DATE"] = when
        self.env["GIT_AUTHOR_DATE"] = when
        try:
            self.git("commit", "-q", "--no-verify", "-m", message)
        finally:
            del self.env["GIT_COMMITTER_DATE"], self.env["GIT_AUTHOR_DATE"]

    def stage(self, **files: str) -> None:
        """Stage `path=content` pairs (`__` in a key stands for `/`)."""
        for key, content in files.items():
            self.write(key.replace("__", "/"), content)
        self.git("add", "-A")

    def place_binary(self, mtime: float) -> Path:
        """Put an `ah` into the target directory, as an earlier build left it."""
        binary = self.target / "debug" / "ah"
        write_executable(binary, STUB_AH)
        os.utime(binary, (mtime, mtime))
        return binary

    def run_hook(self, hook_id: str, files: tuple[str, ...], **env: str) -> subprocess.CompletedProcess[str]:
        argv = hook_entry(hook_id) + list(files)
        return subprocess.run(
            argv, cwd=self.repo, env={**self.env, **env}, check=False, text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )

    @staticmethod
    def calls(log: Path) -> list[list[str]]:
        """The recorded invocations, each as its argv."""
        if not log.exists():
            return []
        out: list[list[str]] = []
        for line in log.read_text(encoding="utf-8").splitlines():
            if line == "invocation":
                out.append([])
            else:
                out[-1].append(line)
        return out


class AhLintGateTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ah-lint-gate-")
        self.addCleanup(self._tmp.cleanup)
        self.s = Scenario(Path(self._tmp.name))

    def assertNoCargo(self, result: subprocess.CompletedProcess[str]) -> None:
        self.assertEqual(self.s.calls(self.s.cargo_log), [], result.stderr)

    # -- a docs-only commit builds nothing ---------------------------------

    def test_a_docs_only_commit_runs_no_cargo(self) -> None:
        self.s.stage(milestones__New_milestones_org="#+TITLE: n\n", specs__Spec_md="# Spec\nmore\n")
        result = self.s.run_hook("milestone-lint", ("milestones/New_milestones_org",))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNoCargo(result)
        self.assertEqual(self.s.df_log.exists(), False, "a commit that builds nothing needs no free space")

    def test_every_documentation_path_counts_as_docs(self) -> None:
        for path in ("docs/a/b.txt", "issues/i.org", "specs/s.md", "milestones/m.org", "crates/x/README.md", "notes.org", "deep/dir/page.md"):
            with self.subTest(path=path):
                self.s.stage(**{path.replace("/", "__"): "text\n"})
                result = self.s.run_hook("milestone-lint", ("x.milestones.org",))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertNoCargo(result)
                self.s.git("reset", "-q", "--hard")

    def test_a_docs_only_commit_lints_with_a_binary_built_after_the_last_code_change(self) -> None:
        self.s.place_binary(mtime=1_900_000_000)  # long after the 2026-01-01 initial commit
        self.s.stage(milestones__New_milestones_org="#+TITLE: n\n")
        result = self.s.run_hook("milestone-lint", ("milestones/New_milestones_org",))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNoCargo(result)
        self.assertEqual(self.s.calls(self.s.ah_log), [["lint", "milestones/New_milestones_org"]])

    def test_a_docs_only_commit_does_not_lint_with_a_binary_older_than_the_last_code_change(self) -> None:
        # The stale-binary hazard the always-build entry was written against: a
        # binary that predates the rules must not gate, whatever the commit holds.
        self.s.place_binary(mtime=1_000_000_000)  # 2001, before the initial commit
        self.s.stage(milestones__New_milestones_org="#+TITLE: n\n")
        result = self.s.run_hook("milestone-lint", ("milestones/New_milestones_org",))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNoCargo(result)
        self.assertEqual(self.s.calls(self.s.ah_log), [])
        self.assertIn("deferred", result.stderr)

    def test_a_docs_only_commit_passes_the_lint_status_of_a_fresh_binary_through(self) -> None:
        self.s.place_binary(mtime=1_900_000_000)
        self.s.stage(milestones__New_milestones_org="#+TITLE: n\n")
        result = self.s.run_hook("milestone-lint", ("milestones/New_milestones_org",), STUB_AH_STATUS="37")
        self.assertEqual(result.returncode, 37, result.stderr)

    def test_a_binary_older_than_a_pulled_code_file_is_not_trusted(self) -> None:
        # The commit is dated 2026-01-01, the file landed now (a pull): a
        # binary built in between is newer than the commit and older than the
        # file, so only the file's time tells it is stale.
        lib = self.s.repo / "crates/x/src/lib.rs"
        landed = 1_800_000_000
        os.utime(lib, (landed, landed))
        self.s.place_binary(mtime=landed - 1000)
        self.s.stage(milestones__New_milestones_org="#+TITLE: n\n")
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",))
        self.assertEqual(self.s.calls(self.s.ah_log), [], result.stderr)
        self.assertIn("deferred", result.stderr)
        self.s.place_binary(mtime=landed + 1000)
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",))
        self.assertEqual(self.s.calls(self.s.ah_log), [["lint", "x.milestones.org"]], result.stderr)

    def test_code_renamed_to_a_docs_name_is_not_a_docs_only_commit(self) -> None:
        self.s.git("mv", "crates/x/src/lib.rs", "crates/x/src/lib.md")
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",))
        self.assertEqual(len(self.s.calls(self.s.cargo_log)), 1, result.stderr)

    def test_a_deleted_code_file_is_not_a_docs_only_commit(self) -> None:
        self.s.git("rm", "-q", "crates/x/src/lib.rs")
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",))
        self.assertEqual(len(self.s.calls(self.s.cargo_log)), 1, result.stderr)

    def test_a_code_path_with_a_space_is_code(self) -> None:
        self.s.stage(**{"crates__x__src__my lib_rs": "pub fn y() {}\n"})
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",))
        self.assertEqual(len(self.s.calls(self.s.cargo_log)), 1, result.stderr)

    # -- a code commit still builds ---------------------------------------

    def test_a_code_commit_still_builds_ah_and_lints_with_it(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 1; }\n", milestones__New_milestones_org="#+TITLE: n\n")
        result = self.s.run_hook("milestone-lint", ("milestones/New_milestones_org",))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.s.calls(self.s.cargo_log),
            [["build", "--locked", "-p", "ah-cli", "--bin", "ah"]],
        )
        self.assertEqual(self.s.calls(self.s.ah_log), [["lint", "milestones/New_milestones_org"]])

    def test_a_code_commit_rebuilds_over_a_stale_binary(self) -> None:
        self.s.place_binary(mtime=1_000_000_000)
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 2; }\n")
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.s.calls(self.s.cargo_log)), 1)

    def test_a_failed_build_fails_the_hook_and_lints_nothing(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 3; }\n")
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",), STUB_CARGO_STATUS="73")
        self.assertEqual(result.returncode, 73, result.stderr)
        self.assertEqual(self.s.calls(self.s.ah_log), [])

    def test_a_run_with_nothing_staged_builds(self) -> None:
        # CI runs `prek run --all-files` with a clean index: no commit, so no
        # "docs-only commit", and the gate must not vanish.
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.s.calls(self.s.cargo_log)), 1)
        self.assertEqual(self.s.calls(self.s.ah_log), [["lint", "x.milestones.org"]])

    def test_the_status_gate_builds_for_code_and_defers_for_docs(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 4; }\n")
        result = self.s.run_hook("milestone-status-gate", ())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.s.calls(self.s.cargo_log)), 1)
        self.assertEqual(self.s.calls(self.s.ah_log), [["lint", "--status-gate", STATUS_PATH]])

        self.s.git("reset", "-q", "--hard")
        self.s.cargo_log.unlink()
        self.s.stage(**{STATUS_PATH.replace("/", "__"): "#+TITLE: changed\n"})
        result = self.s.run_hook("milestone-status-gate", ())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNoCargo(result)

    # -- low disk refuses ---------------------------------------------------

    def test_a_low_disk_refuses_the_build_with_the_reason(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 5; }\n")
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",), STUB_DF_AVAIL_KB=str(3 * GIB_KB))
        self.assertEqual(result.returncode, 78, result.stderr)
        self.assertNoCargo(result)
        self.assertEqual(self.s.calls(self.s.ah_log), [])
        for fragment in ("free", "3 GiB", "AH_HOOK_MIN_FREE_DISK_GB", str(self.s.target)):
            self.assertIn(fragment, result.stderr)

    def test_free_space_exactly_at_the_floor_is_enough(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 11; }\n")
        result = self.s.run_hook(
            "milestone-lint", ("x.milestones.org",), AH_HOOK_MIN_FREE_DISK_GB="20", STUB_DF_AVAIL_KB=str(20 * GIB_KB)
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        result = self.s.run_hook(
            "milestone-lint", ("x.milestones.org",), AH_HOOK_MIN_FREE_DISK_GB="20", STUB_DF_AVAIL_KB=str(20 * GIB_KB - 1)
        )
        self.assertEqual(result.returncode, 78, result.stderr)

    def test_the_status_gate_refuses_on_a_low_disk_too(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 6; }\n")
        result = self.s.run_hook("milestone-status-gate", (), STUB_DF_AVAIL_KB=str(1 * GIB_KB))
        self.assertEqual(result.returncode, 78, result.stderr)
        self.assertNoCargo(result)

    def test_the_floor_is_read_from_the_environment(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 7; }\n")
        low = {"STUB_DF_AVAIL_KB": str(40 * GIB_KB)}
        refused = self.s.run_hook("milestone-lint", ("x.milestones.org",), AH_HOOK_MIN_FREE_DISK_GB="50", **low)
        self.assertEqual(refused.returncode, 78, refused.stderr)
        self.assertIn("50 GiB", refused.stderr)
        allowed = self.s.run_hook("milestone-lint", ("x.milestones.org",), AH_HOOK_MIN_FREE_DISK_GB="20", **low)
        self.assertEqual(allowed.returncode, 0, allowed.stderr)
        self.assertEqual(len(self.s.calls(self.s.cargo_log)), 1)

    def test_the_check_can_be_switched_off_and_a_bad_floor_is_refused(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 8; }\n")
        off = self.s.run_hook("milestone-lint", ("x.milestones.org",), AH_HOOK_MIN_FREE_DISK_GB="0", STUB_DF_AVAIL_KB="1")
        self.assertEqual(off.returncode, 0, off.stderr)
        bad = self.s.run_hook("milestone-lint", ("x.milestones.org",), AH_HOOK_MIN_FREE_DISK_GB="plenty")
        self.assertEqual(bad.returncode, 78, bad.stderr)
        self.assertIn("AH_HOOK_MIN_FREE_DISK_GB", bad.stderr)

    def test_free_space_is_measured_where_cargo_writes(self) -> None:
        # The target directory does not exist yet on a cold checkout; df is asked
        # about the nearest existing ancestor, which is on the same filesystem.
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 9; }\n")
        nested = Path(self._tmp.name) / "not" / "yet" / "created"
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",), CARGO_TARGET_DIR=str(nested))
        self.assertEqual(result.returncode, 0, result.stderr)
        asked = self.s.df_log.read_text(encoding="utf-8").split()
        # Both sides resolved: the guard asks df about an existing ancestor it
        # found by walking up, so what it passes is a real path, while
        # `TemporaryDirectory` hands back the unresolved one. On macOS that is
        # the difference between `/private/tmp/...` and `/tmp/...` -- the same
        # symlink that made a Nix GC root under TMPDIR unresolvable to the
        # daemon (issues/2026-11-08-a-gc-root-in-a-private-tmp-is-no-root-at-all.org).
        self.assertEqual(Path(asked[-1]).resolve(), Path(self._tmp.name).resolve())

    def test_an_unreadable_df_warns_and_lets_the_build_run(self) -> None:
        self.s.stage(crates__x__src__lib_rs="pub fn x() { 10; }\n")
        result = self.s.run_hook("milestone-lint", ("x.milestones.org",), STUB_DF_AVAIL_KB="n/a")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("could not", result.stderr)
        self.assertEqual(len(self.s.calls(self.s.cargo_log)), 1)


class DfParsingTests(unittest.TestCase):
    def test_a_filesystem_name_with_a_space_does_not_shift_the_columns(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / "df"
            write_executable(
                stub,
                "#!/usr/bin/env bash\n"
                "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n"
                "echo 'map auto_home 900 100 " + str(7 * GIB_KB) + " 12% /System/Volumes/Data/home dir'\n",
            )
            sys.path.insert(0, str(ROOT / "scripts" / "hooks"))
            try:
                import cargo_disk_guard  # noqa: PLC0415

                old = os.environ["PATH"]
                os.environ["PATH"] = f"{tmp}{os.pathsep}{old}"
                try:
                    self.assertEqual(cargo_disk_guard.free_gib(Path(tmp)), 7.0)
                finally:
                    os.environ["PATH"] = old
            finally:
                sys.path.remove(str(ROOT / "scripts" / "hooks"))


class DiskFloorTests(unittest.TestCase):
    """The default floors, by platform (the CLI only sees the host's)."""

    def setUp(self) -> None:
        sys.path.insert(0, str(ROOT / "scripts" / "hooks"))
        self.addCleanup(sys.path.remove, str(ROOT / "scripts" / "hooks"))
        import cargo_disk_guard  # noqa: PLC0415

        self.guard = cargo_disk_guard

    def test_linux_floor_is_fifteen_gib(self) -> None:
        self.assertEqual(self.guard.default_floor_gib("Linux"), 15)

    def test_macos_floor_is_nix_min_free_plus_the_builds_needs(self) -> None:
        floor = self.guard.default_floor_gib("Darwin")
        self.assertEqual(self.guard.NIX_MIN_FREE_GIB, 32)
        self.assertGreater(floor, 32)
        self.assertEqual(floor, 32 + self.guard.BUILD_HEADROOM_GIB)

    def test_an_unknown_platform_gets_the_linux_floor(self) -> None:
        self.assertEqual(self.guard.default_floor_gib("Windows"), 15)


class ClippyEntryTests(unittest.TestCase):
    def test_the_clippy_entry_checks_disk_before_it_starts_cargo_clippy(self) -> None:
        config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
        entry = next(h["entry"] for r in config["repos"] for h in r["hooks"] if h["id"] == "clippy")
        guard = entry.find("scripts/hooks/cargo_disk_guard.py")
        self.assertGreater(guard, 0, "the clippy entry never calls the disk guard")
        self.assertLess(guard, entry.find("cargo clippy --locked"))
        # Not before the decision that nothing needs linting: a push that lints
        # nothing starts no cargo, so it must not be refused for want of disk.
        self.assertGreater(guard, entry.find('echo "clippy: no workspace package touched'))


if __name__ == "__main__":
    unittest.main()
