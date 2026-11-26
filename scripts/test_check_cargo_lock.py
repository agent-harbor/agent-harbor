#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the cross-platform Cargo lock gate.

The fixture cases run a real Cargo against a target-specific dependency graph
that has the same shape as the workspace's pinned ``detours-rs`` dependency.
They exercise both directions of the historical lock ping-pong: an edge left in
the lock after its manifest declaration is removed, and a declaration added
without regenerating the lock. The repository case checks both required real
workspace locks under every supported target family.

The platform snapshot case uses the product's recorded gitlink, so an unrelated
submodule checkout cannot make an inconsistent product lock appear valid. No
Cargo process, dependency manifest, or source file is mocked.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import unittest
from pathlib import Path

import yaml


ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    # The hooks run this as `python3 -m unittest scripts.test_check_cargo_lock`
    # from the repository root, which already puts ROOT on the path; running
    # the file directly puts `scripts/` there instead. Append rather than
    # insert so the repository can never shadow a stdlib module.
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

MODULE_PATH = ROOT / "scripts" / "hooks" / "check-cargo-lock.py"
SPEC = importlib.util.spec_from_file_location("check_cargo_lock", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
check_cargo_lock = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check_cargo_lock)


CARGO = os.environ.get("CARGO") or shutil.which("cargo")
if CARGO is None:
    raise RuntimeError("cargo is required to verify the Cargo.lock gate")

DETOURS_REV = "d2551ceb4dc734f3f4fb36e3e6a0a533cdabd014"
DETOURS_GIT = "https://github.com/blocksense-network/detours-rs.git"
DETOURS_LOCK_SOURCE = f"git+{DETOURS_GIT}?rev={DETOURS_REV}#{DETOURS_REV}"
DETOURS_VERSION = "0.2.0"
WINDOWS_REGISTRY_SOURCE = "registry+https://github.com/rust-lang/crates.io-index"
WINDOWS_VERSION = "0.48.0"
EXPECTED_PORTABILITY_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
)
# Independent acceptance set: deriving this from the gate would let removal
# of platform coverage make both the implementation and its regression green.
EXPECTED_REQUIRED_WORKSPACES = ("Cargo.toml", "platform/Cargo.toml")
# One configuration, every platform. Windows used to run a reduced hook file
# of its own; the Reprobuild dev environment provisions the same tools on all
# three, so there is no second file to keep in step. The loops below still
# iterate, so a second configuration can be added back here alone.
HOOK_CONFIGS = (ROOT / ".pre-commit-config.yaml",)
CARGO_FILES_PATTERN = r"^(?:.*/)?Cargo\.(?:lock|toml)$"
# `scripts/hook_test_env.py` is in this list because these fixtures import the
# `GIT_*` scrub from there: weakening that scrub would otherwise re-expose the
# host repository without re-running the tests that check for it.
GUARD_FILES_PATTERN = (
    r"^(?:\.pre-commit-config\.yaml|scripts/hook_test_env\.py|"
    r"scripts/hooks/check-cargo-lock\.py|"
    r"scripts/test_check_cargo_lock\.py)$"
)

ROOT_MANIFEST = """\
[package]
name = "lock-gate-fixture"
version = "0.1.0"
edition = "2021"

[dependencies]
# Keep cc in the lock independently of detours-rs, matching the real workspace.
cc = { git = "SOURCE_URI", rev = "SOURCE_REV" }

[target.'cfg(windows)'.dependencies]
detours-rs = { git = "SOURCE_URI", rev = "SOURCE_REV" }
"""

DETOURS_MANIFEST = """\
[package]
name = "detours-rs"
version = "0.2.0"
edition = "2021"

[dependencies]
windows = { path = "support/windows", version = "=0.48.0" }

[workspace]
members = ["support/cc", "support/windows"]
resolver = "2"
"""

DETOURS_CC_BUILD_DEPENDENCY = """\

[build-dependencies]
cc = { path = "support/cc", version = "=1.2.63" }
"""

CC_MANIFEST = """\
[package]
name = "cc"
version = "1.2.63"
edition = "2021"
"""

WINDOWS_MANIFEST = """\
[package]
name = "windows"
version = "0.48.0"
edition = "2021"
"""


def _write_crate(directory: Path, manifest: str) -> None:
    """Create a minimal Cargo package."""

    (directory / "src").mkdir(parents=True, exist_ok=True)
    (directory / "src" / "lib.rs").write_text("", encoding="utf-8", newline="\n")
    (directory / "Cargo.toml").write_text(manifest, encoding="utf-8", newline="\n")


def _log_size(log_path: Path) -> int:
    return log_path.stat().st_size if log_path.exists() else 0


def _failure(log_path: Path, message: str) -> AssertionError:
    return AssertionError(f"{message}; log={log_path} ({_log_size(log_path)} bytes)")


def _record_result(
    log_path: Path,
    label: str,
    result: subprocess.CompletedProcess,
) -> None:
    with log_path.open("a", encoding="utf-8", newline="\n") as log:
        log.write(
            f"\n[{label}]\ncommand={result.args!r}\nreturncode={result.returncode}\n"
            f"--- stdout ---\n{result.stdout or ''}\n"
            f"--- stderr ---\n{result.stderr or ''}\n"
        )


def _run_fixture_command(
    command: list[str],
    *,
    cwd: Path,
    log_path: Path,
    label: str,
) -> subprocess.CompletedProcess:
    result = subprocess.run(
        command,
        cwd=cwd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
        env=scrubbed_git_env(),
    )
    _record_result(log_path, label, result)
    if result.returncode != 0:
        raise _failure(log_path, f"fixture command failed: {command!r}")
    return result


def _make_workspace(
    directory: Path,
    *,
    log_path: Path,
    with_cc: bool = False,
) -> Path:
    """Build a target-specific consumer of an immutable local Git workspace."""

    source = directory / "source"
    detours_manifest = DETOURS_MANIFEST
    if with_cc:
        detours_manifest += DETOURS_CC_BUILD_DEPENDENCY
    _write_crate(source, detours_manifest)
    _write_crate(source / "support" / "cc", CC_MANIFEST)
    _write_crate(source / "support" / "windows", WINDOWS_MANIFEST)
    for index, command in enumerate(
        (
            ["git", "init", "--quiet"],
            ["git", "config", "user.name", "Cargo lock fixture"],
            ["git", "config", "user.email", "fixture@example.invalid"],
            ["git", "config", "commit.gpgsign", "false"],
            ["git", "config", "core.hooksPath", ".git/no-hooks"],
            ["git", "add", "."],
            ["git", "commit", "--quiet", "-m", "fixture"],
        )
    ):
        _run_fixture_command(
            command,
            cwd=source,
            log_path=log_path,
            label=f"git fixture setup {index + 1}",
        )
    revision = _run_fixture_command(
        ["git", "rev-parse", "HEAD"],
        cwd=source,
        log_path=log_path,
        label="git fixture revision",
    ).stdout.strip()

    consumer = directory / "consumer"
    manifest_text = ROOT_MANIFEST.replace("SOURCE_URI", source.as_uri()).replace(
        "SOURCE_REV", revision
    )
    _write_crate(consumer, manifest_text)
    manifest = consumer / "Cargo.toml"
    _run_fixture_command(
        [CARGO, "generate-lockfile", "--manifest-path", str(manifest)],
        cwd=consumer,
        log_path=log_path,
        label="cargo generate-lockfile",
    )
    return manifest


def _rewrite_locked_dependency(lock: Path, dependency: str, *, present: bool) -> None:
    """Change one dependency in a structurally identified package block.

    Python's standard TOML parser is intentionally read-only. We therefore use
    it to identify and validate the exact generated ``detours-rs`` block, then
    make one line-level change inside that block and parse the result again.
    This avoids relying on package order or a repository-specific lock layout.
    """

    text = lock.read_text(encoding="utf-8")
    lines = text.splitlines(keepends=True)
    starts = [index for index, line in enumerate(lines) if line.strip() == "[[package]]"]
    starts.append(len(lines))
    matching_ranges: list[tuple[int, int]] = []
    for start, end in zip(starts, starts[1:]):
        block = "".join(lines[start:end])
        parsed = tomllib.loads(block).get("package", [{}])[0]
        if parsed.get("name") == "detours-rs":
            matching_ranges.append((start, end))
    if len(matching_ranges) != 1:
        raise AssertionError(
            f"expected one generated detours-rs lock block, found {len(matching_ranges)}"
        )

    start, end = matching_ranges[0]
    dependency_line = f' "{dependency}",\n'
    current = dependency_line in lines[start:end]
    if current == present:
        raise AssertionError(
            f"detours-rs dependency {dependency!r} already has present={present}"
        )
    if present:
        dependencies_start = next(
            index
            for index in range(start, end)
            if lines[index].strip() == "dependencies = ["
        )
        closing = next(
            index
            for index in range(dependencies_start + 1, end)
            if lines[index].strip() == "]"
        )
        insertion = next(
            (
                index
                for index in range(dependencies_start + 1, closing)
                if lines[index].strip().strip('",') > dependency
            ),
            closing,
        )
        lines.insert(insertion, dependency_line)
    else:
        dependency_index = next(
            index for index in range(start, end) if lines[index] == dependency_line
        )
        del lines[dependency_index]
    lock.write_text("".join(lines), encoding="utf-8", newline="\n")

    updated = _locked_package(lock, "detours-rs").get("dependencies", [])
    if (dependency in updated) != present:
        raise AssertionError(f"failed to set detours-rs dependency {dependency!r}")


def _locked_package(lock: Path, name: str) -> dict:
    """Return one package from a Cargo lock parsed as TOML."""

    document = tomllib.loads(lock.read_text(encoding="utf-8"))
    matches = [package for package in document.get("package", []) if package.get("name") == name]
    if len(matches) != 1:
        raise AssertionError(f"expected one {name!r} package in {lock}, found {len(matches)}")
    return matches[0]


class LoggedCargoTestCase(unittest.TestCase):
    """Capture complete command output without printing it on success."""

    def setUp(self) -> None:
        log_dir = ROOT / "target" / "test-logs" / "cargo-lock-gate"
        log_dir.mkdir(parents=True, exist_ok=True)
        safe_name = self.id().rsplit(".", 1)[-1]
        self.log_path = log_dir / f"{safe_name}-{os.getpid()}-{time.time_ns()}.log"
        self.log_path.write_text(f"test={self.id()}\n", encoding="utf-8", newline="\n")
        self.addCleanup(self._report_log_on_failure)

    def _report_log_on_failure(self) -> None:
        result = self._outcome.result
        failed_tests = (*result.failures, *result.errors)
        if any(test is self for test, _ in failed_tests):
            print(
                f"log={self.log_path} ({_log_size(self.log_path)} bytes)",
                file=sys.stderr,
            )

    def record(self, label: str, result: subprocess.CompletedProcess) -> None:
        _record_result(self.log_path, label, result)

    def note(self, label: str, value: object) -> None:
        with self.log_path.open("a", encoding="utf-8", newline="\n") as log:
            log.write(f"\n[{label}]\n{value}\n")

    def detail(self, message: str) -> str:
        return f"{message}; log={self.log_path} ({_log_size(self.log_path)} bytes)"


class CargoLockGateTests(LoggedCargoTestCase):
    def assert_locked_status(
        self,
        manifest: Path,
        *,
        target: str | None,
        success: bool,
    ) -> None:
        result = check_cargo_lock.check_locked(
            manifest,
            cargo=CARGO,
            filter_platform=target,
        )
        self.record(target or "complete graph", result)
        self.assertEqual(
            result.returncode == 0,
            success,
            self.detail(
                f"expected target {target or 'complete graph'} to "
                f"{'accept' if success else 'reject'} the lock"
            ),
        )

    def test_a_consistent_target_specific_lock_passes_every_target(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            manifest = _make_workspace(Path(raw), log_path=self.log_path)
            for target in (None, *check_cargo_lock.PORTABILITY_TARGETS):
                self.assert_locked_status(manifest, target=target, success=True)

    def test_a_stale_dependency_edge_is_rejected_for_every_target_filter(
        self,
    ) -> None:
        """An undeclared cc edge left in the lock is rejected."""

        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            manifest = _make_workspace(root, log_path=self.log_path)
            lock = manifest.parent / "Cargo.lock"
            before = _locked_package(lock, "detours-rs")
            self.assertNotIn(
                "cc",
                before.get("dependencies", []),
                self.detail("fresh fixture unexpectedly contains the stale edge"),
            )
            _rewrite_locked_dependency(lock, "cc", present=True)

            for target in (None, *check_cargo_lock.PORTABILITY_TARGETS):
                self.assert_locked_status(manifest, target=target, success=False)

    def test_a_missing_dependency_edge_is_rejected_for_every_target_filter(
        self,
    ) -> None:
        """A declared cc edge missing from the lock is rejected."""

        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            manifest = _make_workspace(root, log_path=self.log_path, with_cc=True)
            lock = manifest.parent / "Cargo.lock"
            before = _locked_package(lock, "detours-rs")
            self.assertIn(
                "cc",
                before.get("dependencies", []),
                self.detail("fresh fixture is missing its declared cc edge"),
            )
            _rewrite_locked_dependency(lock, "cc", present=False)

            for target in (None, *check_cargo_lock.PORTABILITY_TARGETS):
                self.assert_locked_status(manifest, target=target, success=False)

    def test_failure_diagnostic_preserves_the_rejected_lock(self) -> None:
        """The CLI explains exact resolver drift without repairing it in place."""

        with tempfile.TemporaryDirectory() as raw:
            manifest = _make_workspace(Path(raw), log_path=self.log_path)
            lock = manifest.parent / "Cargo.lock"
            _rewrite_locked_dependency(lock, "cc", present=True)
            rejected = lock.read_bytes()

            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                status = check_cargo_lock.main([str(manifest), "--cargo", CARGO])
            result = subprocess.CompletedProcess(
                args=["check-cargo-lock", str(manifest)],
                returncode=status,
                stdout=stdout.getvalue(),
                stderr=stderr.getvalue(),
            )
            self.record("rejected lock diagnostic", result)

            self.assertEqual(status, 1, self.detail("stale lock must fail the CLI"))
            self.assertIn(
                "complete graph",
                result.stderr,
                self.detail("the failing graph was not identified"),
            )
            self.assertIn(
                "Cargo resolves a different lock",
                result.stderr,
                self.detail("the resolver drift was not explained"),
            )
            self.assertIn(
                '- "cc",',
                result.stderr,
                self.detail("the stale detours-rs edge was not identified"),
            )
            self.assertEqual(
                lock.read_bytes(),
                rejected,
                self.detail("the diagnostic modified the rejected lock"),
            )

    def test_a_missing_manifest_fails_closed(self) -> None:
        """Every configured workspace must be present for verification."""

        with tempfile.TemporaryDirectory() as raw:
            absent = Path(raw) / "nowhere" / "Cargo.toml"
            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                status = check_cargo_lock.main([str(absent), "--cargo", CARGO])
            result = subprocess.CompletedProcess(
                args=["check-cargo-lock", str(absent)],
                returncode=status,
                stdout=stdout.getvalue(),
                stderr=stderr.getvalue(),
            )
            self.record("missing manifest", result)
            self.assertEqual(status, 1, self.detail("missing manifest must fail closed"))
            self.assertIn(
                "not present",
                result.stderr,
                self.detail("missing workspace must be diagnosed explicitly"),
            )
            self.assertEqual(
                result.stdout,
                "",
                self.detail("missing workspace failure must not be reported as success"),
            )


    def test_an_unresolvable_cargo_fails_closed_and_names_the_tool(self) -> None:
        """A gate that cannot find cargo must say so, not die in a traceback.

        ``subprocess.run`` raises ``FileNotFoundError`` for a binary that is not
        on PATH. That exits 1 having printed no ``ok:`` line -- the same shape a
        genuinely unsatisfiable lock in the FIRST workspace produces, because
        ``check_portable`` returns only the complete-graph result when that
        result fails. The two were indistinguishable to a caller keeping just
        the exit code, and two gate runs on 2026-11-22 were read as a lock
        failure for three days: ``nix develop`` had been invoked from the
        WORKSPACE ROOT, whose dev shell carries python3 but no Rust toolchain.

        Deliberately no fixture lock and no cargo: the refusal must hold where
        there is no toolchain at all, which is the case it exists for.
        """

        absent = "cargo-this-test-requires-to-be-absent"
        self.assertIsNone(
            shutil.which(absent),
            self.detail(f"the control requires {absent!r} to be absent from PATH"),
        )
        with tempfile.TemporaryDirectory() as raw:
            crate = Path(raw) / "crate"
            _write_crate(
                crate,
                '[package]\nname = "lock-gate-probe"\nversion = "0.0.0"\n'
                'edition = "2021"\n\n[dependencies]\n',
            )
            manifest = crate / "Cargo.toml"
            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                status = check_cargo_lock.main([str(manifest), "--cargo", absent])
            result = subprocess.CompletedProcess(
                args=["check-cargo-lock", str(manifest), "--cargo", absent],
                returncode=status,
                stdout=stdout.getvalue(),
                stderr=stderr.getvalue(),
            )
            self.record("unresolvable cargo", result)
            self.assertEqual(
                status, 1, self.detail("an unresolvable cargo must fail closed")
            )
            self.assertIn(
                absent,
                result.stderr,
                self.detail("the refusal must name the tool it could not resolve"),
            )
            self.assertNotIn(
                "ok:",
                result.stdout + result.stderr,
                self.detail("no check may be reported when none could run"),
            )
            self.assertNotIn(
                "FAIL: cargo metadata --locked",
                result.stderr,
                self.detail("no lock verdict may be reported when cargo never ran"),
            )

    def test_a_resolvable_cargo_still_reaches_the_real_check(self) -> None:
        """The missing-tool refusal must not swallow a genuine lock failure.

        A guard that fired on a cargo that merely FAILS would turn every real
        refusal into "tool not found", so this asserts the other direction with
        a stub cargo: resolvable, and failing on purpose, so no toolchain work
        happens here either.
        """

        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            manifest = _make_workspace(root / "workspace", log_path=self.log_path)
            lock = manifest.parent / "Cargo.lock"
            before = lock.read_bytes()
            stub = root / "bin" / "cargo"
            stub.parent.mkdir(parents=True, exist_ok=True)
            stub.write_text(
                "#!/bin/sh\necho 'stub cargo: refusing on purpose' >&2\nexit 101\n",
                encoding="utf-8",
                newline="\n",
            )
            stub.chmod(0o755)
            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                status = check_cargo_lock.main([str(manifest), "--cargo", str(stub)])
            result = subprocess.CompletedProcess(
                args=["check-cargo-lock", str(manifest), "--cargo", str(stub)],
                returncode=status,
                stdout=stdout.getvalue(),
                stderr=stderr.getvalue(),
            )
            self.record("resolvable but failing cargo", result)
            self.assertEqual(
                status, 1, self.detail("a failing cargo must still fail closed")
            )
            self.assertNotIn(
                "is not on",
                result.stderr,
                self.detail("a resolvable cargo must not be reported as missing"),
            )
            self.assertIn(
                "FAIL: cargo metadata --locked",
                result.stderr,
                self.detail("the gate must report the check it actually ran"),
            )
            self.assertEqual(
                lock.read_bytes(),
                before,
                self.detail("the diagnostic must restore the lock byte-for-byte"),
            )


class ThisRepositoryTests(LoggedCargoTestCase):
    def test_the_hook_config_enforces_the_lock_contract(self) -> None:
        expected = {
            "cargo-lock-is-locked": {
                "entry": "python3 scripts/hooks/check-cargo-lock.py",
                "language": "system",
                "files": CARGO_FILES_PATTERN,
                "pass_filenames": False,
            },
            "verify-cargo-lock-guard": {
                "entry": "python3 -m unittest scripts.test_check_cargo_lock",
                "language": "system",
                "files": GUARD_FILES_PATTERN,
                "pass_filenames": False,
            },
        }
        for config_path in HOOK_CONFIGS:
            document = yaml.safe_load(config_path.read_text(encoding="utf-8"))
            self.note(str(config_path.relative_to(ROOT)), document)
            local_repositories = [
                repository
                for repository in document.get("repos", [])
                if repository.get("repo") == "local"
            ]
            self.assertEqual(
                len(local_repositories),
                1,
                self.detail(f"expected one local hook repository in {config_path}"),
            )
            hooks = {
                hook.get("id"): hook for hook in local_repositories[0].get("hooks", [])
            }
            for hook_id, fields in expected.items():
                self.assertIn(
                    hook_id,
                    hooks,
                    self.detail(f"{config_path} does not enforce {hook_id}"),
                )
                for field, value in fields.items():
                    self.assertEqual(
                        hooks[hook_id].get(field),
                        value,
                        self.detail(f"{config_path}: {hook_id}.{field} drifted"),
                    )

        cargo_files = re.compile(CARGO_FILES_PATTERN)
        for candidate in ("Cargo.toml", "Cargo.lock", "platform/Cargo.toml", "x/Cargo.lock"):
            self.assertIsNotNone(
                cargo_files.search(candidate),
                self.detail(f"Cargo hook does not match {candidate}"),
            )
        for candidate in ("Cargo.toml.bak", "Cargo.lock.txt", "x/not-Cargo.toml"):
            self.assertIsNone(
                cargo_files.search(candidate),
                self.detail(f"Cargo hook unexpectedly matches {candidate}"),
            )

        guard_files = re.compile(GUARD_FILES_PATTERN)
        for config_path in HOOK_CONFIGS:
            # `as_posix()`, not `str()`: the patterns these are checked against
            # are pre-commit `files:` regexes, and pre-commit always presents
            # repository-relative paths with forward slashes on every platform
            # (it feeds them straight from `git diff --name-only`). `str()` on
            # a `PurePath` yields the *native* separator, so on Windows this
            # produced `scripts\windows-devenv\pre-commit-config.yaml` and no
            # forward-slash pattern could ever match it -- failing the guard
            # for a path the real hook matches correctly.
            candidate = config_path.relative_to(ROOT).as_posix()
            self.assertIsNotNone(
                guard_files.search(candidate),
                self.detail(f"guard hook does not match {candidate}"),
            )
        for candidate in (
            "scripts/hooks/check-cargo-lock.py",
            "scripts/test_check_cargo_lock.py",
            # The shared `GIT_*` scrub these fixtures depend on.
            "scripts/hook_test_env.py",
        ):
            self.assertIsNotNone(
                guard_files.search(candidate),
                self.detail(f"guard hook does not match {candidate}"),
            )

    def test_the_pinned_detours_manifest_and_lock_graph_agree(self) -> None:
        root_manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        detours_patch = root_manifest["patch"]["crates-io"]["detours-rs"]
        self.note("detours patch", detours_patch)
        self.assertEqual(
            detours_patch.get("git"),
            DETOURS_GIT,
            self.detail("detours-rs Git source changed"),
        )
        self.assertEqual(
            detours_patch.get("rev"),
            DETOURS_REV,
            self.detail("detours-rs revision changed"),
        )

        metadata_result = check_cargo_lock.check_locked(
            ROOT / "Cargo.toml",
            cargo=CARGO,
            filter_platform="x86_64-pc-windows-msvc",
        )
        self.record("pinned detours Windows metadata", metadata_result)
        self.assertEqual(
            metadata_result.returncode,
            0,
            self.detail("Cargo rejected the lock before its graph could be verified"),
        )
        metadata = json.loads(metadata_result.stdout)
        metadata_packages = [
            package
            for package in metadata["packages"]
            if package["name"] == "detours-rs"
            and package["version"] == DETOURS_VERSION
            and package["source"] == DETOURS_LOCK_SOURCE
        ]
        self.assertEqual(
            len(metadata_packages),
            1,
            self.detail("Windows metadata did not contain the exact pinned detours-rs"),
        )
        metadata_package = metadata_packages[0]
        declared_dependencies = [
            (
                dependency["name"],
                dependency["source"],
                dependency["req"],
                dependency["kind"],
                dependency["target"],
                dependency["rename"],
                dependency["optional"],
                dependency["uses_default_features"],
                frozenset(dependency["features"]),
            )
            for dependency in metadata_package["dependencies"]
        ]
        self.assertEqual(
            declared_dependencies,
            [
                (
                    "windows",
                    WINDOWS_REGISTRY_SOURCE,
                    "^0.48",
                    None,
                    None,
                    None,
                    False,
                    True,
                    frozenset(
                        {
                            "Data_Xml_Dom",
                            "Win32_Foundation",
                            "Win32_Security",
                            "Win32_System_Threading",
                            "Win32_UI_WindowsAndMessaging",
                        }
                    ),
                )
            ],
            self.detail("the pinned manifest dependency metadata changed"),
        )

        resolved_nodes = [
            node
            for node in metadata["resolve"]["nodes"]
            if node["id"] == metadata_package["id"]
        ]
        self.assertEqual(
            len(resolved_nodes),
            1,
            self.detail("the pinned detours-rs did not resolve exactly once"),
        )
        packages_by_id = {package["id"]: package for package in metadata["packages"]}
        resolved_dependencies = [
            (
                dependency["name"],
                packages_by_id[dependency["pkg"]]["name"],
                packages_by_id[dependency["pkg"]]["version"],
                packages_by_id[dependency["pkg"]]["source"],
                [
                    (kind["kind"], kind["target"])
                    for kind in dependency["dep_kinds"]
                ],
            )
            for dependency in resolved_nodes[0]["deps"]
        ]
        self.assertEqual(
            resolved_dependencies,
            [
                (
                    "windows",
                    "windows",
                    WINDOWS_VERSION,
                    WINDOWS_REGISTRY_SOURCE,
                    [(None, None)],
                )
            ],
            self.detail("Cargo resolved an unexpected direct detours-rs dependency"),
        )

        detours = _locked_package(ROOT / "Cargo.lock", "detours-rs")
        self.note("detours lock package", detours)
        self.assertEqual(
            detours.get("version"),
            DETOURS_VERSION,
            self.detail("detours-rs lock version changed"),
        )
        self.assertEqual(
            detours.get("source"),
            DETOURS_LOCK_SOURCE,
            self.detail("detours-rs lock source changed"),
        )

    def test_portability_matrix_covers_every_production_target(self) -> None:
        self.note("actual targets", check_cargo_lock.PORTABILITY_TARGETS)
        self.assertEqual(
            check_cargo_lock.PORTABILITY_TARGETS,
            EXPECTED_PORTABILITY_TARGETS,
            self.detail("Cargo metadata portability matrix drifted"),
        )

    def test_the_committed_platform_dependency_requires_its_lock_edge(self) -> None:
        """Resolve real sources with the product gitlink, then remove one edge.

        Use the index's gitlink so a deliberately staged platform upgrade is
        checked before commit too. Never use platform/HEAD or its working files:
        those may belong to unrelated work. Root manifests and Rust target files
        are copied from the working tree; metadata needs no compiled artifacts.
        """

        def git(repo: Path, *args: str) -> str:
            return _run_fixture_command(
                ["git", *args], cwd=repo, log_path=self.log_path, label="snapshot git"
            ).stdout

        entry = git(ROOT, "ls-files", "--stage", "--", "platform").split()
        self.assertEqual(len(entry), 4, self.detail("platform must have one gitlink"))
        mode, revision, stage, name = entry
        self.assertEqual(
            (mode, stage, name), ("160000", "0", "platform"),
            self.detail("invalid platform gitlink"),
        )
        original_lock = (ROOT / "Cargo.lock").read_bytes()
        with tempfile.TemporaryDirectory(prefix="cargo-platform-lock-") as raw:
            snapshot = Path(raw) / "product"
            snapshot.mkdir()
            # Copy actual tracked Cargo inputs, including target sources Cargo
            # discovers by convention. Do not copy build outputs or Git state.
            for relative in git(ROOT, "ls-files", "-z").split("\0"):
                source = ROOT / relative
                if not relative or not source.is_file():
                    continue
                if (
                    source.name not in ("Cargo.toml", "Cargo.lock")
                    and source.suffix != ".rs"
                    and not relative.startswith(".cargo/")
                ):
                    continue
                destination = snapshot / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source, destination)
            archive = Path(raw) / "platform.tar"
            git(ROOT / "platform", "archive", "--format=tar", f"--output={archive}", revision)
            with tarfile.open(archive) as contents:
                contents.extractall(snapshot / "platform", filter="data")

            api_manifest = snapshot / "platform/crates/ah-platform-api/Cargo.toml"
            api = tomllib.loads(api_manifest.read_text(encoding="utf-8"))
            # The regression is consistency with the recorded revision, not an
            # everlasting requirement for a particular dependency. Prefer the
            # edge 1d726becb7 wrongly removed from a drifted checkout, while it
            # exists; later pins may replace it.
            parent_dependencies = {
                name: (api_manifest.parent / declaration["path"]).resolve()
                for name, declaration in api["dependencies"].items()
                if isinstance(declaration, dict)
                and declaration.get("path", "").startswith("../../../crates/")
            }
            self.assertTrue(
                parent_dependencies, self.detail("no parent dependency to exercise"),
            )
            dependency = (
                "ah-third-party-sinks" if "ah-third-party-sinks" in parent_dependencies
                else sorted(parent_dependencies)[0]
            )
            self.note("gitlink and selected dependency", (revision, dependency))
            manifest = snapshot / "Cargo.toml"
            result = check_cargo_lock.check_locked(manifest, cargo=CARGO)
            self.record("recorded platform gitlink: positive", result)
            self.assertEqual(
                result.returncode, 0,
                self.detail("recorded platform gitlink rejects the root lock"),
            )
            metadata = json.loads(result.stdout)
            by_manifest = {
                Path(package["manifest_path"]).resolve(): package["id"]
                for package in metadata["packages"]
            }
            api_id = by_manifest[api_manifest.resolve()]
            dependency_id = by_manifest[parent_dependencies[dependency] / "Cargo.toml"]
            node = next(node for node in metadata["resolve"]["nodes"] if node["id"] == api_id)
            self.assertIn(
                dependency_id, node["dependencies"],
                self.detail("Cargo did not resolve the declared parent edge"),
            )
            lock = snapshot / "Cargo.lock"
            self.assertEqual(
                lock.read_bytes(), original_lock, self.detail("positive check changed the lock"),
            )

            # Remove the edge only within the resolved package's stanza. Keep
            # its package node and every other dependency byte-for-byte intact.
            stanzas = original_lock.decode("utf-8").split("[[package]]")
            package_name = api["package"]["name"]
            matches = [
                index for index, stanza in enumerate(stanzas)
                if stanza.startswith(f'\nname = "{package_name}"\n')
            ]
            self.assertEqual(
                len(matches), 1, self.detail("expected exactly one platform API lock stanza"),
            )
            index = matches[0]
            edge = f' "{dependency}",\n'
            self.assertEqual(
                stanzas[index].count(edge), 1, self.detail("declared edge missing from lock"),
            )
            stanzas[index] = stanzas[index].replace(edge, "", 1)
            mutated = "[[package]]".join(stanzas).encode("utf-8")
            lock.write_bytes(mutated)
            result = check_cargo_lock.check_locked(manifest, cargo=CARGO)
            self.record("recorded platform gitlink: missing-edge mutation", result)
            self.assertNotEqual(
                result.returncode, 0, self.detail("Cargo accepted a missing required edge"),
            )
            self.assertIn(
                "--locked was passed", result.stderr,
                self.detail("mutation failed for an unrelated reason"),
            )
            self.assertEqual(
                lock.read_bytes(), mutated, self.detail("rejected check rewrote the lock"),
            )
        self.assertEqual(
            (ROOT / "Cargo.lock").read_bytes(), original_lock,
            self.detail("snapshot changed the live lock"),
        )

    def test_the_workspace_lock_satisfies_every_supported_target(self) -> None:
        """Root metadata cannot prove an external path dependency's platform lock.

        Exercise real Cargo for each independent workspace, and verify the
        returned workspace identity so accidentally querying root twice cannot
        stand in for platform coverage. Even a rejected lock must stay unchanged.
        """

        self.assertEqual(
            check_cargo_lock.DEFAULT_WORKSPACES,
            EXPECTED_REQUIRED_WORKSPACES,
            self.detail("required workspace coverage drifted"),
        )
        manifests = [ROOT / relative for relative in EXPECTED_REQUIRED_WORKSPACES]
        for manifest in manifests:
            self.assertTrue(
                manifest.is_file(),
                self.detail(f"required workspace is missing: {manifest}"),
            )
            self.assertTrue(
                manifest.with_name("Cargo.lock").is_file(),
                self.detail(f"required workspace lock is missing: {manifest}"),
            )
        before = {
            manifest.with_name("Cargo.lock"): manifest.with_name("Cargo.lock").read_bytes()
            for manifest in manifests
        }
        try:
            for manifest in manifests:
                workspace = manifest.relative_to(ROOT).as_posix()
                checks = check_cargo_lock.check_portable(manifest, cargo=CARGO)
                for target, result in checks:
                    label = f"{workspace}: {target or 'complete graph'}"
                    self.record(label, result)
                    self.assertEqual(
                        result.returncode,
                        0,
                        self.detail(f"{label} does not satisfy --locked"),
                    )
                    metadata = json.loads(result.stdout)
                    self.assertEqual(
                        Path(metadata["workspace_root"]).resolve(),
                        manifest.parent.resolve(),
                        self.detail(f"{label} checked the wrong workspace"),
                    )
                    self.assertTrue(
                        metadata["workspace_members"],
                        self.detail(f"{label} resolved an empty workspace"),
                    )
                self.assertEqual(
                    tuple(target for target, _ in checks),
                    (None, *EXPECTED_PORTABILITY_TARGETS),
                    self.detail(f"{workspace} did not check every required graph"),
                )
        finally:
            for lock, original_bytes in before.items():
                self.assertEqual(
                    lock.read_bytes(),
                    original_bytes,
                    self.detail(f"the read-only lock gate modified {lock}"),
                )


class GitEnvironmentIsolationTests(unittest.TestCase):
    """The fixtures must not reach the repository git points them at.

    These tests run as the `verify-cargo-lock-guard` pre-commit hook, and git
    exports `GIT_DIR`/`GIT_INDEX_FILE` to its hooks. Before `scrubbed_git_env`
    the fixtures' `git config` calls wrote into the HOST repository's shared
    config — disabling GPG signing, pointing `core.hooksPath` at a directory
    that does not exist, and replacing the committer identity, so subsequent
    real commits were misattributed and skipped every hook.
    """

    def test_fixture_git_commands_do_not_write_through_an_inherited_git_dir(self) -> None:
        """A hook-shaped environment must leave the pointed-at repo's config alone."""

        with tempfile.TemporaryDirectory() as raw:
            decoy = Path(raw) / "decoy"
            decoy.mkdir()
            fixture = Path(raw) / "fixture"
            fixture.mkdir()
            log_path = Path(raw) / "probe.log"

            subprocess.run(
                ["git", "init", "--quiet"],
                cwd=decoy,
                check=True,
                capture_output=True,
                env=scrubbed_git_env(),
            )
            config_path = decoy / ".git" / "config"
            config_before = config_path.read_bytes()

            preserved = {k: v for k, v in os.environ.items() if k.startswith("GIT_")}
            os.environ["GIT_DIR"] = str(decoy / ".git")
            try:
                # Exactly the calls the fixtures make, in a DIFFERENT directory.
                for command in (
                    ["git", "init", "--quiet"],
                    ["git", "config", "user.name", "Cargo lock fixture"],
                    ["git", "config", "user.email", "fixture@example.invalid"],
                    ["git", "config", "commit.gpgsign", "false"],
                    ["git", "config", "core.hooksPath", ".git/no-hooks"],
                ):
                    _run_fixture_command(
                        command, cwd=fixture, log_path=log_path, label="probe"
                    )
            finally:
                os.environ.pop("GIT_DIR", None)
                os.environ.update(preserved)

            self.assertEqual(
                config_path.read_bytes(),
                config_before,
                "fixture git config wrote through an inherited GIT_DIR into "
                "another repository's config",
            )

    def test_scrubbed_env_drops_every_git_variable(self) -> None:
        """The scrub covers the namespace, not a hand-list of two names."""

        preserved = {k: v for k, v in os.environ.items() if k.startswith("GIT_")}
        os.environ["GIT_DIR"] = "/nonexistent/decoy.git"
        os.environ["GIT_WORK_TREE"] = "/nonexistent/worktree"
        try:
            scrubbed = scrubbed_git_env()
            leaked = sorted(k for k in scrubbed if k.startswith("GIT_"))
            self.assertEqual(leaked, [], f"GIT_* variables survived the scrub: {leaked}")
            self.assertIn("PATH", scrubbed, "the scrub must preserve the rest of the env")
        finally:
            for name in ("GIT_DIR", "GIT_WORK_TREE"):
                os.environ.pop(name, None)
            os.environ.update(preserved)


if __name__ == "__main__":
    unittest.main()
