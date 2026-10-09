#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the two-workspace Cargo lockfile refresher.

These reproduce the 0.4.0 -> 0.5.0 defect (commit e214be408) in miniature: a
root workspace whose `[workspace.package] version` is bumped, and a nested
second workspace that consumes the root crate by relative path and therefore
pins that version in its OWN lockfile. The interesting assertion is not that
the root lock moved -- `cargo update -w` already did that, and the bug shipped
anyway -- but that the SECOND lock moved with it and still satisfies
`cargo metadata --locked`.

Everything runs against a throwaway fixture tree; the repository's real
lockfiles and the `platform/` submodule are never written to.
"""

from __future__ import annotations

import hashlib
import importlib.util
import ntpath
import os
import posixpath
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from pathlib import Path
from unittest import mock

import yaml


ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    # The hooks run this as `python3 -m unittest scripts.test_refresh_cargo_locks`
    # from the repository root, which already puts ROOT on the path; running the
    # file directly puts `scripts/` there instead. Append rather than insert so
    # the repository can never shadow a stdlib module.
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

MODULE_PATH = ROOT / "scripts" / "refresh-cargo-locks.py"
SPEC = importlib.util.spec_from_file_location("refresh_cargo_locks", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
refresh_cargo_locks = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(refresh_cargo_locks)

check_cargo_lock = refresh_cargo_locks.check_cargo_lock

CARGO = os.environ.get("CARGO") or shutil.which("cargo")
if CARGO is None:
    raise RuntimeError("cargo is required to verify the Cargo lockfile refresher")

# One configuration, every platform. Windows used to run a reduced hook file
# of its own; the Reprobuild dev environment provisions the same tools on all
# three, so there is no second file to keep in step. The loops below still
# iterate, so a second configuration can be added back here alone.
HOOK_CONFIGS = (ROOT / ".pre-commit-config.yaml",)
# `scripts/hooks/check-cargo-lock.py` is in this list because the refresher
# imports DEFAULT_WORKSPACES from it: editing the workspace list there changes
# what `refresh-cargo-locks.py` regenerates without touching the refresher at
# all, so it is precisely the edit that must re-run these tests.
# `scripts/hook_test_env.py` is in it because this suite imports the `GIT_*`
# scrub from there: weakening the scrub would otherwise re-expose the host
# repository without re-running the test that checks for it.
REFRESHER_FILES_PATTERN = (
    r"^(?:\.pre-commit-config\.yaml|Justfile|scripts/hook_test_env\.py|"
    r"scripts/hooks/check-cargo-lock\.py|"
    r"scripts/refresh-cargo-locks\.py|"
    r"scripts/test_refresh_cargo_locks\.py|scripts/bump-version\.sh)$"
)

INITIAL_VERSION = "0.4.0"
BUMPED_VERSION = "0.5.0"

#: How the fixture spells `bump-version.sh` when it hands it to bash, relative to
#: the fixture root (which is always the spawned process's cwd).
#:
#: Relative on purpose, and load-bearing on Windows. The fixture root comes from
#: `tempfile.mkdtemp()`, and under the native CPython of `scripts/windows-devenv/`
#: that is `C:\Users\...\Temp\cargo-lock-refresh-xxxx`. Handing that absolute
#: path to bash breaks the script's own root resolution: `dirname` understands
#: only `/`, so `dirname 'C:\...\scripts\bump-version.sh'` is `.` (verified),
#: `SCRIPT_DIR` collapses to the cwd and `PROJECT_ROOT` to the cwd's parent --
#: the bump then aborts on a nonexistent `%TEMP%\Cargo.toml`. A path relative to
#: cwd sidesteps the question entirely: bash resolves it against the working
#: directory the OS gave the process, so it is correct for Git Bash, MSYS and
#: WSL alike without any path translation. It is also how every real caller
#: spells it (`./scripts/bump-version.sh` in the Justfile's bump recipes).
BUMP_SCRIPT = "scripts/bump-version.sh"

# The fixture mirrors the real topology: a root workspace whose members inherit
# `version.workspace = true`, a nested workspace that is NOT a member of it, and
# a relative path dependency crossing from the nested workspace back into the
# root one. `third-party-stand-in` models a dependency whose version the bump
# must NOT touch; it is a local path crate so the fixture needs no network.
ROOT_MANIFEST = f"""\
[workspace]
members = ["crates/shared", "crates/third-party-stand-in"]
resolver = "2"

[workspace.package]
version = "{INITIAL_VERSION}"
edition = "2021"
"""

SHARED_MANIFEST = """\
[package]
name = "shared"
version.workspace = true
edition.workspace = true

[dependencies]
third-party-stand-in = { path = "../third-party-stand-in" }
"""

THIRD_PARTY_MANIFEST = """\
[package]
name = "third-party-stand-in"
version = "1.2.3"
edition = "2021"
"""

PLATFORM_MANIFEST = """\
[workspace]
members = ["crates/downstream"]
resolver = "2"
"""

DOWNSTREAM_MANIFEST = """\
[package]
name = "downstream"
version = "0.0.1"
edition = "2021"

[dependencies]
shared = { path = "../../../crates/shared" }
"""

#: A workspace that has nothing to do with this repository, used as the bystander
#: in `test_a_bump_beneath_a_foreign_cargo_workspace_refuses_to_run`.
#:
#: The version is deliberately far from any this repository has ever carried, so
#: a stray rewrite is unmistakable in a diff rather than plausible noise.
VICTIM_VERSION = "9.9.9"

VICTIM_MANIFEST = f"""\
[workspace]
members = []
resolver = "2"

[workspace.package]
version = "{VICTIM_VERSION}"
edition = "2021"
"""

#: Any entry of `bump-version.sh`'s `PACKAGE_JSON_FILES` would do; this one is
#: first in the list, so it is the first non-Cargo file a runaway bump reaches.
VICTIM_PACKAGE_JSON_RELATIVE = "electron-app/package.json"

VICTIM_PACKAGE_JSON = f"""\
{{
  "name": "someone-elses-project",
  "version": "{VICTIM_VERSION}"
}}
"""


def _log_size(log_path: Path) -> int:
    return log_path.stat().st_size if log_path.exists() else 0


def _write_crate(directory: Path, manifest: str) -> None:
    (directory / "src").mkdir(parents=True, exist_ok=True)
    (directory / "src" / "lib.rs").write_text("", encoding="utf-8", newline="\n")
    (directory / "Cargo.toml").write_text(manifest, encoding="utf-8", newline="\n")


def _locked_version(lock: Path, name: str) -> str:
    """Return the single locked version of ``name`` in ``lock``."""

    document = tomllib.loads(lock.read_text(encoding="utf-8"))
    matches = [
        package for package in document.get("package", []) if package.get("name") == name
    ]
    if len(matches) != 1:
        raise AssertionError(f"expected one {name!r} package in {lock}, found {len(matches)}")
    return matches[0]["version"]


def _locked_versions(lock: Path) -> dict[str, str]:
    document = tomllib.loads(lock.read_text(encoding="utf-8"))
    return {package["name"]: package["version"] for package in document.get("package", [])}


class LoggedRefresherTestCase(unittest.TestCase):
    """Capture complete command output without printing it on success."""

    def setUp(self) -> None:
        log_dir = ROOT / "target" / "test-logs" / "cargo-lock-refresh"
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
        with self.log_path.open("a", encoding="utf-8", newline="\n") as log:
            log.write(
                f"\n[{label}]\ncommand={result.args!r}\nreturncode={result.returncode}\n"
                f"--- stdout ---\n{result.stdout or ''}\n"
                f"--- stderr ---\n{result.stderr or ''}\n"
            )

    def note(self, label: str, value: object) -> None:
        with self.log_path.open("a", encoding="utf-8", newline="\n") as log:
            log.write(f"\n[{label}]\n{value}\n")

    def detail(self, message: str) -> str:
        return f"{message}; log={self.log_path} ({_log_size(self.log_path)} bytes)"


class TwoWorkspaceFixture:
    """A miniature of this repository: two workspaces, one path dependency.

    ``scripts/`` is copied in wholesale for the scripts under test, so the
    refresher's `ROOT = parents[1]` and the gate's `ROOT = parents[2]` both
    resolve to the fixture rather than to this repository. That is what keeps
    the tests from touching the real lockfiles.
    """

    def __init__(self, directory: Path) -> None:
        self.root = directory
        (self.root / "scripts" / "hooks").mkdir(parents=True, exist_ok=True)
        for relative in (
            "scripts/refresh-cargo-locks.py",
            "scripts/hooks/check-cargo-lock.py",
            "scripts/bump-version.sh",
        ):
            shutil.copy2(ROOT / relative, self.root / relative)
        # A `.gitmodules` naming `platform` is what turns "manifest missing"
        # into the actionable `git submodule update --init platform` message.
        (self.root / ".gitmodules").write_text(
            '[submodule "platform"]\n\tpath = platform\n\turl = https://example.invalid/p.git\n',
            encoding="utf-8",
            newline="\n",
        )

        (self.root / "Cargo.toml").write_text(ROOT_MANIFEST, encoding="utf-8", newline="\n")
        _write_crate(self.root / "crates" / "shared", SHARED_MANIFEST)
        _write_crate(self.root / "crates" / "third-party-stand-in", THIRD_PARTY_MANIFEST)

        platform = self.root / "platform"
        platform.mkdir(parents=True, exist_ok=True)
        (platform / "Cargo.toml").write_text(PLATFORM_MANIFEST, encoding="utf-8", newline="\n")
        _write_crate(platform / "crates" / "downstream", DOWNSTREAM_MANIFEST)

    @property
    def root_manifest(self) -> Path:
        return self.root / "Cargo.toml"

    @property
    def platform_manifest(self) -> Path:
        return self.root / "platform" / "Cargo.toml"

    @property
    def root_lock(self) -> Path:
        return self.root / "Cargo.lock"

    @property
    def platform_lock(self) -> Path:
        return self.root / "platform" / "Cargo.lock"

    def set_workspace_version(self, version: str) -> None:
        manifest = self.root_manifest
        text = manifest.read_text(encoding="utf-8")
        updated, count = re.subn(
            r'(?m)^version = "[^"]*"$', f'version = "{version}"', text, count=1
        )
        if count != 1:
            raise AssertionError("fixture root manifest has no workspace version line")
        manifest.write_text(updated, encoding="utf-8", newline="\n")

    def run_refresher(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [
                sys.executable,
                str(self.root / "scripts" / "refresh-cargo-locks.py"),
                "--cargo",
                CARGO,
                *args,
            ],
            cwd=self.root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
            # Load-bearing, not hygiene: see `scripts/hook_test_env.py`. This
            # suite runs as the `verify-cargo-lock-refresher` hook, so without
            # the scrub the refresher — and anything it or a future edit to it
            # shells out to — would see a `GIT_DIR` naming the HOST repository
            # while `cwd` points at the fixture.
            env=scrubbed_git_env(),
        )

    def seed_locks(self) -> list[subprocess.CompletedProcess]:
        """Generate both lockfiles with cargo directly, not via the refresher.

        Fixture setup must not depend on the code under test: if the refresher
        is the thing that is broken, seeding through it turns every targeted
        assertion below into an unrelated setup error.
        """

        return [
            subprocess.run(
                [
                    CARGO,
                    "metadata",
                    "--offline",
                    "--format-version",
                    "1",
                    "--manifest-path",
                    str(manifest),
                ],
                cwd=manifest.parent,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                check=False,
                # See `scripts/hook_test_env.py`: cargo consults git for
                # git-sourced dependencies, and an inherited `GIT_DIR` would
                # point it at the HOST repository instead of the fixture.
                env=scrubbed_git_env(),
            )
            for manifest in (self.root_manifest, self.platform_manifest)
        ]

    def run_bump(self, *args: str) -> subprocess.CompletedProcess:
        # `BUMP_SCRIPT` is relative to `cwd`; see the constant for why an
        # absolute path would break this call on Windows.
        return subprocess.run(
            ["bash", BUMP_SCRIPT, *args],
            cwd=self.root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
            # The most exposed of the three sites: `bump-version.sh` is a
            # release script, exactly the kind that grows a `git tag` or `git
            # commit`. `{**os.environ, ...}` used to pass `GIT_DIR` straight
            # through, which would have aimed any such call at the HOST
            # repository. See `scripts/hook_test_env.py`.
            env={**scrubbed_git_env(), "NO_COLOR": "1"},
        )


class RefreshCargoLocksTests(LoggedRefresherTestCase):
    def _fixture(self) -> TwoWorkspaceFixture:
        directory = Path(tempfile.mkdtemp(prefix="cargo-lock-refresh-"))
        self.addCleanup(shutil.rmtree, directory, ignore_errors=True)
        fixture = TwoWorkspaceFixture(directory)
        # Seed both locks at the pre-bump version — the state a release starts
        # from, with the two workspaces in agreement.
        for index, seeded in enumerate(fixture.seed_locks()):
            self.record(f"seed lockfile {index + 1}", seeded)
            self.assertEqual(
                seeded.returncode, 0, self.detail("could not seed the fixture lockfiles")
            )
        for lock in (fixture.root_lock, fixture.platform_lock):
            self.assertTrue(lock.exists(), self.detail(f"fixture {lock} was never generated"))
            self.assertEqual(
                _locked_version(lock, "shared"),
                INITIAL_VERSION,
                self.detail(f"fixture {lock} did not start at {INITIAL_VERSION}"),
            )
        return fixture

    def assert_both_locked(self, fixture: TwoWorkspaceFixture) -> None:
        """Both workspaces must satisfy the real gate, not just look right."""

        for manifest in (fixture.root_manifest, fixture.platform_manifest):
            result = check_cargo_lock.check_locked(manifest, cargo=CARGO)
            self.record(f"cargo metadata --locked {manifest}", result)
            self.assertEqual(
                result.returncode,
                0,
                self.detail(f"{manifest} does not satisfy --locked after the refresh"),
            )

    def test_a_workspace_version_bump_refreshes_both_lockfiles(self) -> None:
        """The defect this recipe exists to prevent, in miniature."""

        fixture = self._fixture()
        fixture.set_workspace_version(BUMPED_VERSION)

        result = fixture.run_refresher()
        self.record("refresh after bump", result)
        self.assertEqual(result.returncode, 0, self.detail("refresher failed after a bump"))

        # The root lock moving is the easy half; the platform lock is the half
        # that was missed at 0.5.0 and held the lock gate red.
        self.assertEqual(
            _locked_version(fixture.root_lock, "shared"),
            BUMPED_VERSION,
            self.detail("root lock still pins the pre-bump version"),
        )
        self.assertEqual(
            _locked_version(fixture.platform_lock, "shared"),
            BUMPED_VERSION,
            self.detail(
                "platform/Cargo.lock still pins the pre-bump version — the two "
                "workspaces have drifted apart again"
            ),
        )
        self.assert_both_locked(fixture)

    def test_the_refresh_leaves_unrelated_pins_alone(self) -> None:
        """Narrow by construction: only what the manifests invalidated moves."""

        fixture = self._fixture()
        before = {
            "root": _locked_versions(fixture.root_lock),
            "platform": _locked_versions(fixture.platform_lock),
        }
        fixture.set_workspace_version(BUMPED_VERSION)
        result = fixture.run_refresher()
        self.record("refresh after bump", result)
        self.assertEqual(result.returncode, 0, self.detail("refresher failed after a bump"))

        after = {
            "root": _locked_versions(fixture.root_lock),
            "platform": _locked_versions(fixture.platform_lock),
        }
        self.note("locked versions before", before)
        self.note("locked versions after", after)
        for workspace in ("root", "platform"):
            moved = {
                name
                for name, version in after[workspace].items()
                if before[workspace].get(name) != version
            }
            self.assertEqual(
                moved,
                {"shared"},
                self.detail(f"{workspace} lock moved pins other than the bumped crate"),
            )

        # And the mechanism behind that guarantee, asserted directly: an
        # offline cargo cannot learn that a newer third-party release exists.
        command = refresh_cargo_locks.refresh_command(
            fixture.root_manifest, cargo=CARGO, offline=True
        )
        self.note("refresh command", command)
        self.assertIn("--offline", command, self.detail("the refresh dropped --offline"))
        self.assertNotIn(
            "--locked", command, self.detail("--locked would forbid the rewrite entirely")
        )

    def test_a_missing_platform_workspace_fails_loudly(self) -> None:
        """A submodule that is not checked out must stop the refresh."""

        fixture = self._fixture()
        fixture.set_workspace_version(BUMPED_VERSION)
        shutil.rmtree(fixture.root / "platform")

        result = fixture.run_refresher()
        self.record("refresh without the submodule", result)
        self.assertNotEqual(
            result.returncode,
            0,
            self.detail("a missing platform workspace was skipped instead of refused"),
        )
        self.assertIn(
            "git submodule update --init platform",
            result.stderr,
            self.detail("the failure does not say how to fix it"),
        )
        # Refusing means refusing the whole operation: a root lock quietly
        # rewritten here is the drifted pair the gate would later reject.
        self.assertEqual(
            _locked_version(fixture.root_lock, "shared"),
            INITIAL_VERSION,
            self.detail("the root lock was rewritten despite the refusal"),
        )

    def test_refreshing_an_already_synchronized_pair_is_a_no_op(self) -> None:
        fixture = self._fixture()
        before = (fixture.root_lock.read_bytes(), fixture.platform_lock.read_bytes())

        result = fixture.run_refresher()
        self.record("refresh with nothing to do", result)
        self.assertEqual(result.returncode, 0, self.detail("no-op refresh failed"))
        self.assertEqual(
            (fixture.root_lock.read_bytes(), fixture.platform_lock.read_bytes()),
            before,
            self.detail("refreshing synchronized locks produced a diff"),
        )

    def test_the_version_bump_script_refreshes_both_lockfiles(self) -> None:
        """The coupling at the documented entry point, end to end.

        `just bump-minor` and friends all funnel through this script, so a bump
        run here must leave both locks consistent without a separate command.
        """

        fixture = self._fixture()
        result = fixture.run_bump("minor")
        self.record("bump-version.sh minor", result)
        self.assertEqual(result.returncode, 0, self.detail("the version bump failed"))
        self.assertIn(
            f'version = "{BUMPED_VERSION}"',
            fixture.root_manifest.read_text(encoding="utf-8"),
            self.detail("the bump did not rewrite the workspace version"),
        )
        for lock in (fixture.root_lock, fixture.platform_lock):
            self.assertEqual(
                _locked_version(lock, "shared"),
                BUMPED_VERSION,
                self.detail(f"{lock} was not refreshed by the version bump"),
            )
        self.assert_both_locked(fixture)

    @unittest.skipIf(os.name == "nt", "POSIX permission bits are not modelled on Windows")
    def test_the_version_bump_preserves_package_json_modes(self) -> None:
        """Rewriting a package.json must not change its permission bits.

        `update_package_json` rewrites each manifest through `jq` into a
        `mktemp` file. `mktemp` creates that file 0600, so moving it over the
        manifest (what the script used to do) left every bumped package.json
        readable only by its owner. The fixture modes are deliberately unusual
        (0640 and 0755): a result that merely matches the umask default, or
        mktemp's 0600, cannot pass by accident.
        """

        # Only the jq branch replaces the file; the sed fallback edits in place.
        # Without jq this test would exercise the branch that was never broken.
        self.assertIsNotNone(
            shutil.which("jq"),
            self.detail("jq is required to exercise update_package_json's rewrite path"),
        )
        fixture = self._fixture()
        modes = {
            "electron-app/package.json": 0o640,
            "webui/app/package.json": 0o755,
        }
        for relative, mode in modes.items():
            path = fixture.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(
                '{\n  "name": "fixture",\n  "version": "%s"\n}\n' % INITIAL_VERSION,
                encoding="utf-8",
                newline="\n",
            )
            path.chmod(mode)

        result = fixture.run_bump("minor")
        self.record("bump-version.sh minor with package.json files", result)
        self.assertEqual(result.returncode, 0, self.detail("the version bump failed"))
        for relative, mode in modes.items():
            path = fixture.root / relative
            self.assertIn(
                f'"version": "{BUMPED_VERSION}"',
                path.read_text(encoding="utf-8"),
                self.detail(f"{relative} was not bumped"),
            )
            actual = path.stat().st_mode & 0o777
            self.assertEqual(
                actual,
                mode,
                self.detail(
                    f"{relative} mode changed from {mode:o} to {actual:o} by the version bump"
                ),
            )

    def test_a_failed_refresh_fails_the_version_bump(self) -> None:
        """A bump that cannot refresh every lock must not report success.

        The assertions pin the *reason* for the failure, not merely its exit
        code. A bare `assertNotEqual(returncode, 0)` passes for any breakage at
        all -- including one that aborts before the refresher is ever reached --
        which is how this test stayed green on Windows while the thing it exists
        to cover was never exercised (the fixture's absolute
        `C:\\...\\bump-version.sh` defeated the script's own root resolution, so
        the bump died in `get_current_version`). Requiring the refresher's own
        diagnostic *and* a rewritten workspace version proves the run got all
        the way to the lockfile step and failed there.
        """

        fixture = self._fixture()
        shutil.rmtree(fixture.root / "platform")

        result = fixture.run_bump("minor")
        self.record("bump-version.sh minor without the submodule", result)
        self.assertNotEqual(
            result.returncode,
            0,
            self.detail("a half-completed version bump was reported as successful"),
        )
        self.assertIn(
            f'version = "{BUMPED_VERSION}"',
            fixture.root_manifest.read_text(encoding="utf-8"),
            self.detail(
                "the bump never reached the lockfile refresh -- it failed earlier, "
                "so this test is not covering what it claims to cover"
            ),
        )
        self.assertIn(
            "git submodule update --init platform",
            result.stderr,
            self.detail("the failure is not the refuser's: the refresher never ran"),
        )
        self.assertIn(
            "Cargo lockfile refresh failed",
            result.stderr,
            self.detail("the bump did not report the lockfile refresh as the cause"),
        )
        self.assertNotIn(
            "Next steps",
            result.stdout,
            self.detail("the bump printed its success epilogue after failing"),
        )

    def test_a_failed_openapi_regeneration_fails_the_version_bump(self) -> None:
        """A bump that cannot regenerate the published contract must not succeed.

        `public-repo/api/openapi.json` carries the workspace version in
        `info.version` and is compared verbatim by the contract golden tests, so
        the bump regenerates it. The fixture has the golden file but not the
        `ah-rest-api-contract` crate that generates it, which makes the
        regeneration fail after both locks were refreshed. The bump must report
        that, and must leave the committed contract intact rather than truncate
        it with the failed build's empty output.
        """

        fixture = self._fixture()
        golden = fixture.root / "public-repo" / "api" / "openapi.json"
        golden.parent.mkdir(parents=True)
        original = '{"info": {"version": "%s"}}\n' % INITIAL_VERSION
        golden.write_text(original, encoding="utf-8", newline="\n")

        result = fixture.run_bump("minor")
        self.record("bump-version.sh minor without the contract crate", result)
        self.assertNotEqual(
            result.returncode,
            0,
            self.detail("a bump that left the OpenAPI contract stale reported success"),
        )
        for lock in (fixture.root_lock, fixture.platform_lock):
            self.assertEqual(
                _locked_version(lock, "shared"),
                BUMPED_VERSION,
                self.detail("the bump failed before the lockfile refresh, not at the OpenAPI step"),
            )
        self.assertIn(
            "OpenAPI regeneration failed",
            result.stderr,
            self.detail("the bump did not report the OpenAPI regeneration as the cause"),
        )
        self.assertEqual(
            golden.read_text(encoding="utf-8"),
            original,
            self.detail("the failed regeneration overwrote the committed contract"),
        )
        self.assertNotIn(
            "Next steps",
            result.stdout,
            self.detail("the bump printed its success epilogue after failing"),
        )

    def test_the_bump_is_spawned_by_a_path_bash_resolves_on_every_platform(self) -> None:
        r"""The fixture must not hand bash a host-native absolute path.

        This is a Windows defect asserted from a POSIX host, so be precise about
        what it does and does not prove. It proves the *shape* of the argv: that
        the script is named relative to the spawned process's cwd, which bash
        resolves against the working directory the OS gave it on every platform.
        It does NOT prove anything about a Windows bash, which cannot be run
        here. The failure it prevents is concrete: under the native CPython of
        `scripts/windows-devenv/`, `str(mkdtemp()/...)` is
        `C:\Users\...\scripts\bump-version.sh`, and `dirname` -- which knows only
        `/` -- returns `.` for it, so `bump-version.sh` resolves SCRIPT_DIR to
        the cwd and PROJECT_ROOT to the cwd's parent.

        The complementary half, that a degenerate root resolution is refused
        rather than acted on, is covered by
        `test_a_bump_that_cannot_find_the_project_root_refuses_to_run`, which
        reproduces the resulting state on this host.
        """

        directory = Path(tempfile.mkdtemp(prefix="cargo-lock-refresh-argv-"))
        self.addCleanup(shutil.rmtree, directory, ignore_errors=True)
        fixture = TwoWorkspaceFixture(directory)

        captured: list[tuple[list[str], object]] = []

        def capture(command, **kwargs):  # type: ignore[no-untyped-def]
            captured.append((command, kwargs.get("cwd")))
            return subprocess.CompletedProcess(command, 0, "", "")

        with mock.patch.object(subprocess, "run", capture):
            fixture.run_bump("minor")

        (argv, cwd), = captured
        self.note("bump argv", argv)
        self.assertEqual(argv[0], "bash", self.detail("the bump is no longer spawned via bash"))
        script = argv[1]
        self.assertFalse(
            ntpath.isabs(script) or posixpath.isabs(script),
            self.detail(
                f"the bump script is spawned by an absolute path ({script!r}); on "
                "Windows that path is backslash-separated and defeats the "
                "script's own `dirname`-based root resolution"
            ),
        )
        self.assertNotIn(
            "\\",
            script,
            self.detail(f"the bump script path {script!r} carries a Windows separator"),
        )
        # A relative path is only correct if the cwd is the fixture root, and
        # only useful if it actually names the copied script.
        self.assertEqual(cwd, fixture.root, self.detail("the bump no longer runs from the root"))
        self.assertTrue(
            (fixture.root / script).is_file(),
            self.detail(f"{script!r} does not name the fixture's copy of the bump script"),
        )

    def test_a_bump_that_cannot_find_the_project_root_refuses_to_run(self) -> None:
        r"""The Windows root-resolution failure, reproduced on this host.

        `dirname 'C:\...\scripts\bump-version.sh'` is `.`, so on Windows the
        script runs with SCRIPT_DIR = cwd and PROJECT_ROOT = cwd's parent. That
        state is reachable on any platform -- invoke the script by a bare name
        from a directory that is not `<root>/scripts` and `dirname` returns `.`
        for the same reason -- so this drives the identical code path with the
        identical values. What it does not reproduce is Windows itself; it
        reproduces the state Windows put the script into.

        Without the guard the script would go on to rewrite whatever happens to
        live in that parent directory -- on Windows, the system temporary
        directory.
        """

        # The fixture gets a PRIVATE enclosing directory rather than sitting
        # directly under the system temporary root. The assertion below lists
        # that enclosure to prove nothing above the checkout was written, and
        # `mkdtemp`'s parent is shared with every other process on the machine --
        # listing it would make this test fail whenever an unrelated process
        # happened to create a temporary file during the run.
        enclosure = Path(tempfile.mkdtemp(prefix="cargo-lock-refresh-enclosure-"))
        self.addCleanup(shutil.rmtree, enclosure, ignore_errors=True)
        checkout = enclosure / "checkout"
        checkout.mkdir()
        fixture = TwoWorkspaceFixture(checkout)
        shutil.copy2(fixture.root / BUMP_SCRIPT, fixture.root / "bump-version.sh")
        before = sorted(entry.name for entry in enclosure.iterdir())

        result = subprocess.run(
            # `bash bump-version.sh` from the fixture root: `dirname` yields `.`,
            # exactly as it does for a Windows absolute path.
            ["bash", "bump-version.sh", "minor"],
            cwd=fixture.root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
            env={**scrubbed_git_env(), "NO_COLOR": "1"},
        )
        self.record("bump-version.sh with a degenerate SCRIPT_DIR", result)
        self.assertNotEqual(
            result.returncode,
            0,
            self.detail("a bump that could not locate the repository root ran anyway"),
        )
        self.assertIn(
            "Could not locate the Agent Harbor repository root",
            result.stderr,
            self.detail("the refusal does not say what went wrong"),
        )
        # Nothing outside the fixture may have been touched, and the fixture's
        # own version must be untouched too: this is a refusal, not a partial run.
        self.assertEqual(
            sorted(entry.name for entry in enclosure.iterdir()),
            before,
            self.detail("the bump wrote into the directory above the fixture"),
        )
        self.assertIn(
            f'version = "{INITIAL_VERSION}"',
            fixture.root_manifest.read_text(encoding="utf-8"),
            self.detail("the refused bump still rewrote the workspace version"),
        )

    def test_a_bump_beneath_a_foreign_cargo_workspace_refuses_to_run(self) -> None:
        r"""The degenerate root resolution must not edit a BYSTANDER workspace.

        The sharper half of the case above. There the parent directory held no
        `Cargo.toml` at all, so the original `[workspace.package]` probe caught
        it. Here the parent IS a Cargo workspace -- a checkout of something
        else, or on Windows a `%TEMP%` that happens to contain one -- and the
        probe is satisfied by a manifest that has nothing to do with this
        repository. Exercised against that guard alone, the bump read the
        stranger's version, rewrote its `Cargo.toml` and its `package.json`, and
        only then died in the lockfile refresh, leaving the damage behind.

        The assertion is byte equality rather than a version grep: what is at
        stake is that the files were never opened for writing, and a grep for
        the old version would also pass if the bump had rewritten the file with
        different quoting, ordering or a normalizing `jq` pass.
        """

        enclosure = Path(tempfile.mkdtemp(prefix="cargo-lock-refresh-victim-"))
        self.addCleanup(shutil.rmtree, enclosure, ignore_errors=True)

        # The enclosure plays the part of the directory the Windows `dirname`
        # collapse lands PROJECT_ROOT in, and it is a perfectly ordinary Cargo
        # workspace belonging to somebody else.
        victim_manifest = enclosure / "Cargo.toml"
        victim_manifest.write_text(VICTIM_MANIFEST, encoding="utf-8", newline="\n")
        victim_package_json = enclosure / VICTIM_PACKAGE_JSON_RELATIVE
        victim_package_json.parent.mkdir(parents=True, exist_ok=True)
        victim_package_json.write_text(VICTIM_PACKAGE_JSON, encoding="utf-8", newline="\n")

        victim_files = (victim_manifest, victim_package_json)
        before_bytes = {path: path.read_bytes() for path in victim_files}
        before_digests = {
            path: hashlib.sha256(content).hexdigest()
            for path, content in before_bytes.items()
        }
        self.note("victim digests before", before_digests)
        before_entries = sorted(entry.name for entry in enclosure.iterdir())

        checkout = enclosure / "checkout"
        checkout.mkdir()
        fixture = TwoWorkspaceFixture(checkout)
        shutil.copy2(fixture.root / BUMP_SCRIPT, fixture.root / "bump-version.sh")

        result = subprocess.run(
            # `bash bump-version.sh` from the fixture root: `dirname` yields `.`,
            # so SCRIPT_DIR is the checkout and PROJECT_ROOT is the enclosure --
            # the stranger's workspace -- exactly as on Windows.
            ["bash", "bump-version.sh", "minor"],
            cwd=fixture.root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
            # See `scripts/hook_test_env.py`: this suite runs as a pre-commit
            # hook, and the release script must not be handed a `GIT_DIR` that
            # names the host repository.
            env={**scrubbed_git_env(), "NO_COLOR": "1"},
        )
        self.record("bump-version.sh beneath a foreign Cargo workspace", result)

        after_digests = {
            path: hashlib.sha256(path.read_bytes()).hexdigest() for path in victim_files
        }
        self.note("victim digests after", after_digests)
        for path in victim_files:
            self.assertEqual(
                path.read_bytes(),
                before_bytes[path],
                self.detail(
                    f"the bump rewrote a bystander workspace's {path.name} "
                    f"({before_digests[path]} -> {after_digests[path]}); the root "
                    "guard is satisfied by ANY Cargo workspace, so it did not stop "
                    "the script from editing a tree it has nothing to do with"
                ),
            )

        self.assertNotEqual(
            result.returncode,
            0,
            self.detail("a bump whose PROJECT_ROOT was a stranger's workspace ran anyway"),
        )
        self.assertIn(
            "Could not locate the Agent Harbor repository root",
            result.stderr,
            self.detail("the refusal does not say what went wrong"),
        )
        # The refusal has to name the condition that failed, otherwise a reader
        # facing a directory that satisfies the `[workspace.package]` probe is
        # told only that the root "is missing or carries no [workspace.package]"
        # -- a sentence contradicted by the file in front of them.
        self.assertIn(
            "scripts/refresh-cargo-locks.py",
            result.stderr,
            self.detail(
                "the refusal does not name the probe that failed, so it misdescribes "
                "a PROJECT_ROOT whose Cargo.toml does carry [workspace.package]"
            ),
        )
        # Nothing may have been created alongside the stranger's files either,
        # and the checkout's own version must be untouched: this is a refusal.
        self.assertEqual(
            sorted(entry.name for entry in enclosure.iterdir()),
            sorted([*before_entries, "checkout"]),
            self.detail("the bump created or removed entries in the bystander workspace"),
        )
        self.assertIn(
            f'version = "{INITIAL_VERSION}"',
            fixture.root_manifest.read_text(encoding="utf-8"),
            self.detail("the refused bump still rewrote the checkout's workspace version"),
        )


class GitEnvironmentIsolationTests(LoggedRefresherTestCase):
    """No fixture subprocess may inherit the host repository's `GIT_*` pointers.

    This suite runs as the `verify-cargo-lock-refresher` pre-commit hook, and
    git exports `GIT_DIR`/`GIT_INDEX_FILE`/`GIT_PREFIX` to its hooks. `cwd` does
    not undo that — see `scripts/hook_test_env.py` for the two incidents the
    sibling suites caused before they scrubbed. The assertion is made on the
    environment mapping actually handed to `subprocess.run`, so it fails the
    moment a site drops the scrub, whether or not the command it spawns happens
    to call git today.
    """

    # A hook-shaped environment. The paths are deliberately nonexistent: if a
    # variable leaks through, the assertion below catches it before anything
    # can act on it.
    DECOY_GIT_ENV = {
        "GIT_DIR": "/nonexistent/decoy.git",
        "GIT_INDEX_FILE": "/nonexistent/decoy.git/index",
        "GIT_WORK_TREE": "/nonexistent/decoy",
        "GIT_PREFIX": "scripts/",
        "GIT_OBJECT_DIRECTORY": "/nonexistent/decoy.git/objects",
    }

    # `run_refresher`, both halves of `seed_locks`, and `run_bump`.
    EXPECTED_SITES = 4

    def test_no_fixture_subprocess_inherits_a_git_variable(self) -> None:
        directory = Path(tempfile.mkdtemp(prefix="cargo-lock-refresh-env-"))
        self.addCleanup(shutil.rmtree, directory, ignore_errors=True)
        fixture = TwoWorkspaceFixture(directory)

        captured: list[tuple[object, object]] = []

        def capture(command, **kwargs):  # type: ignore[no-untyped-def]
            # Record the environment as passed; a missing `env=` and an explicit
            # `env=None` both mean "inherit everything", which is the defect.
            captured.append((command, kwargs.get("env")))
            return subprocess.CompletedProcess(command, 0, "", "")

        with (
            mock.patch.dict(os.environ, self.DECOY_GIT_ENV),
            mock.patch.object(subprocess, "run", capture),
        ):
            fixture.run_refresher()
            fixture.seed_locks()
            fixture.run_bump("minor")

        self.note("captured fixture commands", [command for command, _ in captured])
        self.assertEqual(
            len(captured),
            self.EXPECTED_SITES,
            self.detail(
                "the fixture's subprocess sites changed; confirm each new one "
                "passes env=scrubbed_git_env() and update EXPECTED_SITES"
            ),
        )
        for command, env in captured:
            self.assertIsNotNone(
                env,
                self.detail(
                    f"{command!r} was spawned without an explicit env, so it "
                    "inherits the host repository's GIT_* pointers"
                ),
            )
            leaked = sorted(key for key in env if key.startswith("GIT_"))
            self.assertEqual(
                leaked,
                [],
                self.detail(f"{command!r} was handed host GIT_* variables: {leaked}"),
            )
            self.assertIn(
                "PATH",
                env,
                self.detail(f"{command!r} lost the rest of the environment along with GIT_*"),
            )

        # Scrubbing must not cost the bump its color suppression: the logged
        # output stays plain, which is what makes failures readable.
        _, bump_env = captured[-1]
        self.assertEqual(
            bump_env.get("NO_COLOR"),
            "1",
            self.detail("the version bump lost NO_COLOR=1 when its environment was scrubbed"),
        )


class ThisRepositoryTests(LoggedRefresherTestCase):
    def test_the_refresher_covers_exactly_the_workspaces_the_gate_checks(self) -> None:
        """One list, two consumers: the gate's. They cannot drift apart."""

        self.note("workspaces", refresh_cargo_locks.WORKSPACES)
        self.assertEqual(
            refresh_cargo_locks.WORKSPACES,
            check_cargo_lock.DEFAULT_WORKSPACES,
            self.detail("the refresher and the lock gate disagree on the workspace set"),
        )
        self.assertIn(
            "platform/Cargo.toml",
            refresh_cargo_locks.WORKSPACES,
            self.detail("the commercial platform workspace is not being refreshed"),
        )
        for relative in refresh_cargo_locks.WORKSPACES:
            self.assertTrue(
                (ROOT / relative).exists(),
                self.detail(f"{relative} is not present in this checkout"),
            )

    def test_the_version_bump_script_invokes_the_refresher(self) -> None:
        text = (ROOT / "scripts" / "bump-version.sh").read_text(encoding="utf-8")
        invocations = [
            line.strip()
            for line in text.splitlines()
            if "refresh-cargo-locks.py" in line and not line.strip().startswith("#")
        ]
        self.note("bump-version.sh invocations", invocations)
        self.assertTrue(
            invocations,
            self.detail("scripts/bump-version.sh no longer refreshes the lockfiles"),
        )

    def test_the_justfile_exposes_the_refresh_recipe(self) -> None:
        text = (ROOT / "Justfile").read_text(encoding="utf-8")
        self.assertRegex(
            text,
            r"(?m)^refresh-cargo-locks[ *]",
            self.detail("the Justfile no longer defines refresh-cargo-locks"),
        )
        self.assertRegex(
            text,
            r"(?m)^\s+python3 .*scripts/refresh-cargo-locks\.py",
            self.detail("the refresh-cargo-locks recipe no longer runs the refresher"),
        )

    def test_the_hook_config_verifies_the_refresher(self) -> None:
        expected = {
            "entry": "python3 -m unittest scripts.test_refresh_cargo_locks",
            "language": "system",
            "files": REFRESHER_FILES_PATTERN,
            "pass_filenames": False,
        }
        for config_path in HOOK_CONFIGS:
            document = yaml.safe_load(config_path.read_text(encoding="utf-8"))
            hooks = {
                hook.get("id"): hook
                for repository in document.get("repos", [])
                if repository.get("repo") == "local"
                for hook in repository.get("hooks", [])
            }
            self.assertIn(
                "verify-cargo-lock-refresher",
                hooks,
                self.detail(f"{config_path} does not verify the lockfile refresher"),
            )
            for field, value in expected.items():
                self.assertEqual(
                    hooks["verify-cargo-lock-refresher"].get(field),
                    value,
                    self.detail(f"{config_path}: verify-cargo-lock-refresher.{field} drifted"),
                )

        pattern = re.compile(REFRESHER_FILES_PATTERN)
        for candidate in (
            "Justfile",
            "scripts/refresh-cargo-locks.py",
            "scripts/test_refresh_cargo_locks.py",
            "scripts/bump-version.sh",
            # The gate owns DEFAULT_WORKSPACES, which the refresher imports; an
            # edit there must re-run these tests. See REFRESHER_FILES_PATTERN.
            "scripts/hooks/check-cargo-lock.py",
            # The shared `GIT_*` scrub this suite's fixture depends on.
            "scripts/hook_test_env.py",
            ".pre-commit-config.yaml",
        ):
            self.assertIsNotNone(
                pattern.search(candidate),
                self.detail(f"the refresher hook does not match {candidate}"),
            )
        for candidate in (
            "scripts/bump-image-version.sh",
            "x/Justfile",
            "Justfile.bak",
            # The gate alternative is anchored at `scripts/`, not floating.
            "hooks/check-cargo-lock.py",
            "scripts/hooks/check-cargo-lock.py.bak",
        ):
            self.assertIsNone(
                pattern.search(candidate),
                self.detail(f"the refresher hook unexpectedly matches {candidate}"),
            )


if __name__ == "__main__":
    unittest.main()
