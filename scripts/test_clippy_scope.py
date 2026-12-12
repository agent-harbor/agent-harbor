#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the pre-commit clippy hook's package selection.

Two layers. `SelectionTests` pin the rules of scripts/hooks/clippy-scope.py on
fixture `cargo metadata` documents: which packages a staged path selects, when
the whole workspace is selected instead, and what selects nothing.
`NonMemberPathDependencyTests` pin how a source of a crate outside the
workspace selects the members that compile against it, through the working
tree's `Cargo.lock`. `DevDependencyClosureTests` pin that a dev-dependency
selects its user and the closure stops there. `PromotionTests` pin the share of the lintable members at
which a narrow selection becomes the whole workspace. `HookConfigTests` pin
that both clippy hooks see a change under `vendor/`. `LockChangeTests` pin how a staged `Cargo.lock` narrows the selection, on
fixture lock texts and on git fixtures. `ClippyHookTests` run the real `clippy` hook from .pre-commit-config.yaml
through the real prek and clippy in a throwaway three-crate repository, with
an isolated HOME and no TMUX, and prove the two properties the selection must
keep together: a lint in a touched crate, or in a crate that depends on it,
still blocks the commit, and a lint in an unrelated crate does not.

Every fixture carries a few untouched "spare" members. A selection of half the
lintable members or more is promoted to the whole workspace, so without them
a one-crate change in a three-crate fixture would lint everything and the
tests could no longer tell a narrow selection from a full one.
"""

from __future__ import annotations

import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import yaml

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    # Append rather than insert so the repository never shadows a stdlib module.
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

MODULE_PATH = ROOT / "scripts" / "hooks" / "clippy-scope.py"
SPEC = importlib.util.spec_from_file_location("clippy_scope", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
clippy_scope = importlib.util.module_from_spec(SPEC)
# Registered before execution: dataclasses resolve their module through
# sys.modules while the class body is being processed.
sys.modules[SPEC.name] = clippy_scope
SPEC.loader.exec_module(clippy_scope)


#: Members that nothing depends on and no test touches, so that the selections
#: the tests make stay below the promotion share (see the module docstring).
SPARES: dict[str, dict[str, object]] = {f"spare{i}": {"dir": f"crates/spare{i}"} for i in range(1, 5)}


def fixture_metadata(root: Path, packages: dict[str, dict[str, object]]) -> dict[str, object]:
    """A `cargo metadata --no-deps` document for ``packages``.

    Each value has ``dir`` (repository-relative), optional ``deps``,
    ``dev_deps`` and ``build_deps`` (names of other members, depended on by
    path as a normal, dev- or build-dependency), optional ``registry_deps``
    and optional ``targets`` (repository-relative source paths; default
    ``<dir>/src/lib.rs``).
    """

    dirs = {name: str(spec["dir"]) for name, spec in packages.items()}
    entries = []
    for name, spec in packages.items():
        home = root / dirs[name]
        dependencies = [
            {"name": dep, "kind": kind, "path": str(root / dirs[dep])}
            for field, kind in (("deps", None), ("dev_deps", "dev"), ("build_deps", "build"))
            for dep in spec.get(field, [])
        ]
        dependencies += [
            {"name": dep, "kind": None, "source": "registry+https://github.com/rust-lang/crates.io-index"}
            for dep in spec.get("registry_deps", [])
        ]
        targets = spec.get("targets", [f"{dirs[name]}/src/lib.rs"])
        entries.append(
            {
                "name": name,
                "id": f"path+file://{home}#{name}@0.1.0",
                "manifest_path": str(home / "Cargo.toml"),
                "dependencies": dependencies,
                "targets": [{"src_path": str(root / target)} for target in targets],  # type: ignore[union-attr]
            }
        )
    return {
        "workspace_root": str(root),
        "workspace_members": [entry["id"] for entry in entries],
        "packages": entries,
    }


def isolate_from_host_git(test: unittest.TestCase) -> None:
    """Run the selector's in-process git calls against the fixture only.

    `staged_deletions` and `path_includes` inherit os.environ, and under a
    real `git commit` that carries the host's GIT_INDEX_FILE (and may carry
    GIT_DIR), which git believes over `cwd`: the fixture would be read through
    the host's index. `prek run` sets neither, so only a commit exposed it.
    """

    patcher = mock.patch.dict(os.environ, scrubbed_git_env(), clear=True)
    patcher.start()
    test.addCleanup(patcher.stop)


class SelectionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-scope-unit-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        # core <- mid <- app; core <- tool (dev-dependency); leaf alone;
        # outer contains a nested member, inner, that nothing depends on.
        self.metadata = fixture_metadata(
            self.tmp,
            {
                "core": {"dir": "crates/core", "registry_deps": ["serde"]},
                "mid": {"dir": "crates/mid", "deps": ["core"]},
                "app": {"dir": "bins/app", "deps": ["mid"], "targets": ["bins/app/src/main.rs"]},
                "tool": {"dir": "tools/tool", "deps": ["core"]},
                "leaf": {"dir": "crates/leaf"},
                "outer": {"dir": "crates/outer"},
                "inner": {"dir": "crates/outer/inner"},
                "gen": {"dir": "crates/gen", "targets": ["crates/gen/src/lib.rs", "generated/gen/bin.rs"]},
                **SPARES,
            },
        )
        self.packages = clippy_scope.packages_from_metadata(self.metadata)
        # The working tree's lock, which a source of a non-member crate is
        # looked up in; nothing in it reaches `demo`.
        (self.tmp / "Cargo.lock").write_text(
            lock_text([member(p.name) for p in self.packages] + [member("demo-unrelated")])
        )
        # A crate that is not a member of the workspace (cf. PoC/ and
        # [workspace].exclude), present on disk with its own manifest.
        (self.tmp / "PoC" / "demo").mkdir(parents=True)
        (self.tmp / "PoC" / "demo" / "Cargo.toml").write_text("[package]\nname = 'demo'\n")

    def select(self, *paths: str, excludes: tuple[str, ...] = ()):
        return clippy_scope.select(list(paths), self.packages, excludes, self.tmp)

    def assertPackages(self, selection, expected: set[str]) -> None:
        self.assertEqual(selection.mode, "packages", selection)
        self.assertEqual(set(selection.packages), expected, selection)

    def test_a_file_in_a_crate_selects_it_and_its_reverse_dependencies(self) -> None:
        selection = self.select("crates/core/src/model.rs")
        self.assertPackages(selection, {"core", "mid", "app", "tool"})
        self.assertEqual(
            selection.cargo_args([]),
            ["-p", "app", "-p", "core", "-p", "mid", "-p", "tool"],
        )

    def test_a_leaf_crate_selects_only_itself(self) -> None:
        self.assertPackages(self.select("crates/leaf/tests/it.rs"), {"leaf"})

    def test_a_crate_manifest_selects_that_crate(self) -> None:
        self.assertPackages(self.select("crates/mid/Cargo.toml"), {"mid", "app"})

    def test_a_nested_crate_selects_the_deepest_owner(self) -> None:
        self.assertPackages(self.select("crates/outer/inner/src/lib.rs"), {"inner"})
        self.assertPackages(self.select("crates/outer/src/lib.rs"), {"outer"})

    def test_a_target_outside_the_package_directory_maps_to_its_package(self) -> None:
        self.assertPackages(self.select("generated/gen/bin.rs"), {"gen"})

    def test_paths_affecting_every_crate_select_the_whole_workspace(self) -> None:
        for path in (
            "Cargo.toml",
            "Cargo.lock",
            ".cargo/config.toml",
            "clippy.toml",
            "rust-toolchain.toml",
            "scripts/rustc-workspace-wrapper.sh",
            "scripts/hooks/clippy-scope.py",
        ):
            with self.subTest(path=path):
                selection = self.select("crates/leaf/src/lib.rs", path, excludes=("acp",))
                self.assertEqual(selection.mode, "workspace", selection)
                self.assertEqual(selection.cargo_args(["acp"]), ["--workspace", "--exclude", "acp"])

    def test_a_rust_file_owned_by_no_package_selects_the_whole_workspace(self) -> None:
        # It may be compiled through `#[path]` or `include!` from any member.
        self.assertEqual(self.select("src/shared.rs").mode, "workspace")

    def test_a_non_member_crate_selects_nothing(self) -> None:
        selection = self.select("PoC/demo/src/main.rs", "PoC/demo/Cargo.toml")
        self.assertEqual(selection.mode, "none", selection)
        self.assertEqual(selection.cargo_args([]), [])

    def test_a_non_rust_change_selects_nothing(self) -> None:
        selection = self.select("README.md", "crates/core/README.md", "crates/core/data/fixture.json")
        self.assertEqual(selection.mode, "none", selection)

    def test_a_selection_covering_every_member_becomes_the_workspace(self) -> None:
        selection = self.select(
            "crates/core/src/lib.rs", "crates/leaf/src/lib.rs", "crates/outer/src/lib.rs",
            "crates/outer/inner/src/lib.rs", "crates/gen/src/lib.rs",
            *(f"{spec['dir']}/src/lib.rs" for spec in SPARES.values()),
        )
        self.assertEqual(selection.mode, "workspace", selection)

    def test_excluded_packages_leave_the_package_list(self) -> None:
        selection = self.select("crates/core/src/lib.rs", excludes=("tool",))
        self.assertPackages(selection, {"core", "mid", "app"})
        self.assertEqual(self.select("crates/leaf/src/lib.rs", excludes=("leaf",)).mode, "none")

    def test_windows_separators_are_accepted(self) -> None:
        self.assertPackages(self.select("crates\\leaf\\src\\lib.rs"), {"leaf"})

    def test_a_file_compiled_by_another_package_selects_that_package(self) -> None:
        # `leaf` compiles core's test helper through `#[path]` without
        # depending on core, so only the include record can select it.
        includes = [clippy_scope.Include("crates/core/tests/support/helper.rs", False, "leaf")]
        selection = clippy_scope.select(
            ["crates/core/tests/support/helper.rs"], self.packages, (), self.tmp, includes
        )
        self.assertPackages(selection, {"core", "mid", "app", "tool", "leaf"})
        # The record is for that file only, not its neighbours.
        selection = clippy_scope.select(
            ["crates/core/tests/support/other.rs"], self.packages, (), self.tmp, includes
        )
        self.assertNotIn("leaf", selection.packages)

    def test_an_included_directory_covers_its_subtree(self) -> None:
        includes = [clippy_scope.Include("crates/core/tests/support", True, "leaf")]
        selection = clippy_scope.select(
            ["crates/core/tests/support/nested/deep.rs"], self.packages, (), self.tmp, includes
        )
        self.assertIn("leaf", selection.packages)

    def test_an_included_file_no_member_owns_selects_its_includer_only(self) -> None:
        # Without the record this path would select the whole workspace.
        includes = [clippy_scope.Include("shared/common.rs", False, "leaf")]
        selection = clippy_scope.select(["shared/common.rs"], self.packages, (), self.tmp, includes)
        self.assertPackages(selection, {"leaf"})

    def write_cli_fixture(self, metadata: dict[str, object]) -> tuple[Path, Path]:
        metadata_path = self.tmp / "metadata.json"
        metadata_path.write_text(json.dumps(metadata))
        script = self.tmp / "scripts" / "hooks" / "clippy-scope.py"
        script.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(MODULE_PATH, script)
        # The selector reads the include map with `git grep`.
        subprocess.run(["git", "init", "-q"], cwd=self.tmp, env=scrubbed_git_env(), check=True)
        return script, metadata_path

    def test_cli_prints_cargo_arguments(self) -> None:
        script, metadata_path = self.write_cli_fixture(self.metadata)
        result = subprocess.run(
            [sys.executable, str(script), "--metadata-json", str(metadata_path), "--exclude", "tool",
             "--", "crates/mid/src/lib.rs", "README.md"],
            capture_output=True, text=True, env=scrubbed_git_env(), check=True,
        )
        self.assertEqual(result.stdout.strip(), "-p app -p mid")
        self.assertIn("touched: mid", result.stderr)

    def test_cli_selects_nothing_without_reading_metadata_when_no_path_is_a_rust_input(self) -> None:
        # The hook runs on every commit (`always_run`), so a commit with no
        # Rust input must not pay for `cargo metadata`.
        script, _ = self.write_cli_fixture(self.metadata)
        result = subprocess.run(
            [sys.executable, str(script), "--metadata-json", str(self.tmp / "absent.json"),
             "--", "README.md", "docs/notes.md"],
            capture_output=True, text=True, env=scrubbed_git_env(),
        )
        self.assertEqual(result.returncode, 0, result)
        self.assertEqual(result.stdout.strip(), "")

    def test_cli_fails_when_metadata_lists_no_members(self) -> None:
        # Every path would read as a non-member crate and select nothing.
        script, metadata_path = self.write_cli_fixture(
            {"workspace_root": str(self.tmp), "workspace_members": [], "packages": []}
        )
        result = subprocess.run(
            [sys.executable, str(script), "--metadata-json", str(metadata_path), "--", "crates/mid/src/lib.rs"],
            capture_output=True, text=True, env=scrubbed_git_env(),
        )
        self.assertNotEqual(result.returncode, 0, result)
        self.assertEqual(result.stdout.strip(), "")

    def test_cli_fails_outside_a_git_checkout(self) -> None:
        # No include map can be read, so the selection must not be trusted.
        script, metadata_path = self.write_cli_fixture(self.metadata)
        shutil.rmtree(self.tmp / ".git")
        env = scrubbed_git_env() | {"GIT_CEILING_DIRECTORIES": str(self.tmp.parent)}
        result = subprocess.run(
            [sys.executable, str(script), "--metadata-json", str(metadata_path), "--", "crates/leaf/src/lib.rs"],
            capture_output=True, text=True, env=env,
        )
        self.assertNotEqual(result.returncode, 0, result)
        self.assertEqual(result.stdout.strip(), "")


CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def lock_text(entries: list[dict[str, object]], version: int = 4) -> str:
    """A `Cargo.lock` document. Each entry has ``name`` and ``version``, and
    optional ``source``, ``checksum`` and ``dependencies`` (reference strings)."""

    lines = ["# This file is automatically @generated by Cargo.", f"version = {version}", ""]
    for entry in entries:
        lines += ["[[package]]", f'name = "{entry["name"]}"', f'version = "{entry["version"]}"']
        if "source" in entry:
            lines.append(f'source = "{entry["source"]}"')
        if "checksum" in entry:
            lines.append(f'checksum = "{entry["checksum"]}"')
        dependencies = entry.get("dependencies", [])
        if dependencies:
            lines.append("dependencies = [")
            lines += [f' "{reference}",' for reference in dependencies]  # type: ignore[union-attr]
            lines.append("]")
        lines.append("")
    return "\n".join(lines)


def registry(name: str, version: str, checksum: str = "aa", dependencies: tuple[str, ...] = ()) -> dict[str, object]:
    return {"name": name, "version": version, "source": CRATES_IO, "checksum": checksum,
            "dependencies": list(dependencies)}


def member(name: str, *dependencies: str, version: str = "0.1.0") -> dict[str, object]:
    return {"name": name, "version": version, "dependencies": list(dependencies)}


class LockChangeTests(unittest.TestCase):
    """`lock_change`: which members a staged `Cargo.lock` change selects."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-scope-lock-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        # The SelectionTests graph: core <- mid <- app; core <- tool; leaf
        # alone. In the lock, core uses serde (which uses serde_derive), tool
        # uses anyhow as a dev-dependency, leaf uses itoa.
        self.packages = clippy_scope.packages_from_metadata(
            fixture_metadata(
                self.tmp,
                {
                    "core": {"dir": "crates/core", "registry_deps": ["serde"]},
                    "mid": {"dir": "crates/mid", "deps": ["core"]},
                    "app": {"dir": "bins/app", "deps": ["mid"]},
                    "tool": {"dir": "tools/tool", "deps": ["core"]},
                    "leaf": {"dir": "crates/leaf"},
                    **SPARES,
                },
            )
        )
        self.members = [p.name for p in self.packages]

    def lock(self, *, serde: str = "1.0.1", anyhow_checksum: str = "aa", extra: tuple[dict[str, object], ...] = (),
             leaf_deps: tuple[str, ...] = ("itoa",), version: int = 4, leaf_version: str = "0.1.0") -> str:
        return lock_text(
            [
                registry("anyhow", "1.0.0", anyhow_checksum),
                member("app", "mid"),
                member("core", "serde"),
                registry("itoa", "1.0.0"),
                member("leaf", *leaf_deps, version=leaf_version),
                member("mid", "core"),
                registry("serde", serde, dependencies=("serde_derive",)),
                registry("serde_derive", "1.0.0"),
                member("tool", "anyhow", "core"),
                *(member(name) for name in SPARES),
                *extra,
            ],
            version,
        )

    def select_lock(self, old: str | None, new: str | None, *paths: str):
        change = clippy_scope.lock_change(old, new, self.members)
        return clippy_scope.select(["Cargo.lock", *paths], self.packages, (), self.tmp, (), change)

    def assertPackages(self, selection, expected: set[str]) -> None:
        self.assertEqual(selection.mode, "packages", selection)
        self.assertEqual(set(selection.packages), expected, selection)

    def assertWorkspace(self, selection) -> None:
        self.assertEqual(selection.mode, "workspace", selection)

    def test_a_registry_version_change_selects_its_dependents_and_their_rdeps(self) -> None:
        # serde is reached through core only; mid, app and tool are core's rdeps.
        self.assertPackages(self.select_lock(self.lock(), self.lock(serde="1.0.2")), {"core", "mid", "app", "tool"})

    def test_a_dev_dependency_change_selects_only_its_user(self) -> None:
        self.assertPackages(self.select_lock(self.lock(), self.lock(anyhow_checksum="bb")), {"tool"})

    def test_an_added_package_selects_the_member_that_gained_it(self) -> None:
        new = self.lock(leaf_deps=("itoa", "ryu"), extra=(registry("ryu", "1.0.0"),))
        self.assertPackages(self.select_lock(self.lock(), new), {"leaf"})

    def test_a_removed_package_selects_the_member_that_lost_it(self) -> None:
        old = self.lock(leaf_deps=("itoa", "ryu"), extra=(registry("ryu", "1.0.0"),))
        self.assertPackages(self.select_lock(old, self.lock()), {"leaf"})

    def test_a_checksum_only_change_selects_its_dependents(self) -> None:
        old = self.lock()
        new = old.replace('name = "itoa"\nversion = "1.0.0"\nsource = "%s"\nchecksum = "aa"' % CRATES_IO,
                          'name = "itoa"\nversion = "1.0.0"\nsource = "%s"\nchecksum = "cc"' % CRATES_IO)
        self.assertNotEqual(old, new)
        self.assertPackages(self.select_lock(old, new), {"leaf"})

    def test_a_transitive_change_reaches_the_member(self) -> None:
        old = self.lock()
        new = old.replace('name = "serde_derive"\nversion = "1.0.0"\nsource = "%s"\nchecksum = "aa"' % CRATES_IO,
                          'name = "serde_derive"\nversion = "1.0.0"\nsource = "%s"\nchecksum = "dd"' % CRATES_IO)
        self.assertPackages(self.select_lock(old, new), {"core", "mid", "app", "tool"})

    def test_a_member_version_bump_selects_that_member_and_its_rdeps(self) -> None:
        self.assertPackages(self.select_lock(self.lock(), self.lock(leaf_version="0.2.0")), {"leaf"})
        # core's dependents reference it by name alone, so their own entries
        # do not change; the lock graph still reaches them through core.
        old = self.lock()
        new = old.replace('name = "core"\nversion = "0.1.0"', 'name = "core"\nversion = "0.2.0"')
        self.assertNotEqual(old, new)
        self.assertPackages(self.select_lock(old, new), {"core", "mid", "app", "tool"})

    def test_a_change_to_any_other_entry_field_selects_its_dependents(self) -> None:
        # Fields the selector does not model (an older format's `replace`, a
        # future one's additions) still count as a change to the entry.
        old = self.lock(extra=(registry("ryu", "1.0.0"),), leaf_deps=("itoa", "ryu"))
        new = old.replace('name = "ryu"\nversion = "1.0.0"\n', 'name = "ryu"\nversion = "1.0.0"\nreplace = "itoa 1.0.0"\n')
        self.assertNotEqual(old, new)
        self.assertPackages(self.select_lock(old, new), {"leaf"})

    def test_a_rewording_of_a_reference_is_not_a_change(self) -> None:
        old = self.lock()
        new = old.replace(' "itoa",', ' "itoa 1.0.0",')
        self.assertEqual(self.select_lock(old, new).mode, "none")

    def test_an_unchanged_lock_selects_nothing_by_itself(self) -> None:
        self.assertEqual(self.select_lock(self.lock(), self.lock()).mode, "none")
        # ...and leaves the other staged paths to select as usual.
        self.assertPackages(self.select_lock(self.lock(), self.lock(), "crates/leaf/src/lib.rs"), {"leaf"})

    def test_a_lock_change_reaching_half_the_members_selects_the_whole_workspace(self) -> None:
        # serde reaches core, mid, app and tool (4 of 9); itoa adds leaf.
        old = self.lock()
        new = self.lock(serde="1.0.2").replace(
            'name = "itoa"\nversion = "1.0.0"\nsource = "%s"\nchecksum = "aa"' % CRATES_IO,
            'name = "itoa"\nversion = "1.0.0"\nsource = "%s"\nchecksum = "cc"' % CRATES_IO,
        )
        self.assertPackages(self.select_lock(old, self.lock(serde="1.0.2")), {"core", "mid", "app", "tool"})
        self.assertWorkspace(self.select_lock(old, new))

    def test_a_header_version_change_selects_the_whole_workspace(self) -> None:
        self.assertWorkspace(self.select_lock(self.lock(version=3), self.lock(version=4)))

    def test_an_unparsable_lock_selects_the_whole_workspace(self) -> None:
        self.assertWorkspace(self.select_lock(self.lock(), self.lock() + "\n[[package]\nname = \n"))
        self.assertWorkspace(self.select_lock("version = 4\npackage = 3\n", self.lock()))

    def test_an_unresolvable_reference_selects_the_whole_workspace(self) -> None:
        self.assertWorkspace(self.select_lock(self.lock(), self.lock(leaf_deps=("ghost",))))

    def test_a_missing_side_selects_the_whole_workspace(self) -> None:
        self.assertWorkspace(self.select_lock(None, self.lock()))
        self.assertWorkspace(self.select_lock(self.lock(), None))

    def test_a_change_no_member_reaches_selects_the_whole_workspace(self) -> None:
        orphan = registry("orphan", "1.0.0")
        self.assertWorkspace(self.select_lock(self.lock(), self.lock(extra=(orphan,))))

    def test_without_a_computed_change_a_staged_lock_selects_the_whole_workspace(self) -> None:
        self.assertWorkspace(clippy_scope.select(["Cargo.lock"], self.packages, (), self.tmp))

    def git_fixture(self, *, commit: str | None) -> Path:
        repo = self.tmp / "repo"
        repo.mkdir()
        isolate_from_host_git(self)
        env = scrubbed_git_env() | {
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
            "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
        }
        subprocess.run(["git", "init", "-q"], cwd=repo, env=env, check=True)
        if commit is not None:
            (repo / "Cargo.lock").write_text(commit)
            subprocess.run(["git", "add", "Cargo.lock"], cwd=repo, env=env, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "lock"], cwd=repo, env=env, check=True)
        self.git_env = env
        return repo

    def stage(self, repo: Path, text: str) -> None:
        (repo / "Cargo.lock").write_text(text)
        subprocess.run(["git", "add", "Cargo.lock"], cwd=repo, env=self.git_env, check=True)

    def test_staged_lock_reads_head_and_the_index(self) -> None:
        repo = self.git_fixture(commit=self.lock())
        self.stage(repo, self.lock(anyhow_checksum="bb"))
        change = clippy_scope.staged_lock_change(repo, self.members)
        self.assertEqual((change.full, set(change.members)), (False, {"tool"}), change)

    def test_a_working_tree_lock_unlike_the_index_selects_the_whole_workspace(self) -> None:
        # A commit's stash dance makes the two equal. When they differ (a
        # `prek run --files Cargo.lock` outside a commit), clippy compiles
        # the working tree, which the index diff does not describe.
        repo = self.git_fixture(commit=self.lock())
        self.stage(repo, self.lock(anyhow_checksum="bb"))
        (repo / "Cargo.lock").write_text(self.lock(serde="9.9.9"))
        self.assertTrue(clippy_scope.staged_lock_change(repo, self.members).full)
        (repo / "Cargo.lock").unlink()
        self.assertTrue(clippy_scope.staged_lock_change(repo, self.members).full)

    def test_a_lock_the_index_does_not_change_selects_the_whole_workspace(self) -> None:
        # Cargo.lock was passed without being staged (`prek run --files`,
        # `--from-ref`): the HEAD-to-index diff is not the change under check.
        repo = self.git_fixture(commit=self.lock())
        self.assertTrue(clippy_scope.staged_lock_change(repo, self.members).full)
        (repo / "Cargo.lock").write_text(self.lock(serde="9.9.9"))
        self.assertTrue(clippy_scope.staged_lock_change(repo, self.members).full)

    def test_no_head_selects_the_whole_workspace(self) -> None:
        repo = self.git_fixture(commit=None)
        self.stage(repo, self.lock())
        self.assertTrue(clippy_scope.staged_lock_change(repo, self.members).full)

    def test_a_lock_absent_from_head_selects_the_whole_workspace(self) -> None:
        repo = self.git_fixture(commit=None)
        (repo / "README").write_text("x\n")
        subprocess.run(["git", "add", "README"], cwd=repo, env=self.git_env, check=True)
        subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=repo, env=self.git_env, check=True)
        self.stage(repo, self.lock())
        self.assertTrue(clippy_scope.staged_lock_change(repo, self.members).full)

    def test_a_staged_lock_deletion_selects_the_whole_workspace(self) -> None:
        repo = self.git_fixture(commit=self.lock())
        subprocess.run(["git", "rm", "-q", "--cached", "Cargo.lock"], cwd=repo, env=self.git_env, check=True)
        self.assertTrue(clippy_scope.staged_lock_change(repo, self.members).full)


class StagedPathTests(unittest.TestCase):
    """Deletions and renames, which prek does not pass to the hook."""

    def setUp(self) -> None:
        self.repo = Path(tempfile.mkdtemp(prefix="clippy-scope-git-"))
        self.addCleanup(shutil.rmtree, self.repo, ignore_errors=True)
        isolate_from_host_git(self)
        self.env = scrubbed_git_env() | {
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_AUTHOR_NAME": "Fixture",
            "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
            "GIT_COMMITTER_NAME": "Fixture",
            "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
        }
        self.git("init", "-q")
        for path in ("crates/core/src/old.rs", "crates/core/src/moved.rs", "crates/leaf/src/lib.rs"):
            (self.repo / path).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / path).write_text("pub fn f() {}\n")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "init")
        self.packages = clippy_scope.packages_from_metadata(
            fixture_metadata(
                self.repo,
                {
                    "core": {"dir": "crates/core"},
                    "leaf": {"dir": "crates/leaf"},
                    "user": {"dir": "crates/user", "deps": ["core"]},
                    "other": {"dir": "crates/other"},
                    **SPARES,
                },
            )
        )

    def git(self, *args: str) -> None:
        subprocess.run(["git", *args], cwd=self.repo, env=self.env, check=True, capture_output=True)

    def test_a_deleted_file_selects_its_crate(self) -> None:
        self.git("rm", "-q", "crates/core/src/old.rs")
        deleted = clippy_scope.staged_deletions(self.repo)
        self.assertEqual(deleted, ["crates/core/src/old.rs"])
        selection = clippy_scope.select(deleted, self.packages, (), self.repo)
        self.assertEqual(set(selection.packages), {"core", "user"}, selection)

    def test_staged_paths_include_what_prek_hides(self) -> None:
        # The top-level `exclude: ^vendor/` keeps prek from passing these to
        # the hook at all, so the selector reads every staged path from git.
        for path in ("vendor/schema/src/lib.rs", "crates/leaf/src/new.rs"):
            (self.repo / path).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / path).write_text("pub fn g() {}\n")
        self.git("add", "vendor/schema/src/lib.rs", "crates/leaf/src/new.rs")
        self.git("rm", "-q", "crates/core/src/old.rs")
        (self.repo / "crates/leaf/src/lib.rs").write_text("pub fn changed() {}\n")  # not staged
        self.assertEqual(
            sorted(clippy_scope.staged_paths(self.repo)),
            ["crates/core/src/old.rs", "crates/leaf/src/new.rs", "vendor/schema/src/lib.rs"],
        )

    def test_staged_paths_before_the_first_commit_are_every_staged_path(self) -> None:
        # No HEAD to diff against: every path in the index is new.
        fresh = self.repo / "fresh"
        fresh.mkdir()
        subprocess.run(["git", "init", "-q"], cwd=fresh, env=self.env, check=True, capture_output=True)
        for path in ("vendor/schema/src/lib.rs", "crates/leaf/src/lib.rs"):
            (fresh / path).parent.mkdir(parents=True, exist_ok=True)
            (fresh / path).write_text("pub fn g() {}\n")
        subprocess.run(["git", "add", "vendor", "crates"], cwd=fresh, env=self.env, check=True, capture_output=True)
        self.assertEqual(
            sorted(clippy_scope.staged_paths(fresh)), ["crates/leaf/src/lib.rs", "vendor/schema/src/lib.rs"]
        )

    def test_a_rename_across_crates_selects_both_sides(self) -> None:
        self.git("mv", "crates/core/src/moved.rs", "crates/leaf/src/moved.rs")
        # prek passes the new side; the selector adds the old one itself.
        paths = ["crates/leaf/src/moved.rs", *clippy_scope.staged_deletions(self.repo)]
        self.assertIn("crates/core/src/moved.rs", paths)
        selection = clippy_scope.select(paths, self.packages, (), self.repo)
        self.assertEqual(set(selection.packages), {"core", "leaf", "user"}, selection)


class NonMemberPathDependencyTests(unittest.TestCase):
    """A source of a crate outside the workspace that members compile against.

    `vendor/agent-client-protocol-schema` is such a crate: excluded from the
    members, patched in by path, and compiled by five members. Cargo records
    a path package in the lock as an entry with no `source`, and the lock's
    graph names every package that depends on it, whether by path, through a
    `[patch]`, through another path package or through a registry crate.
    """

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-scope-foreign-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.packages = clippy_scope.packages_from_metadata(
            fixture_metadata(
                self.tmp,
                {
                    "core": {"dir": "crates/core"},
                    "mid": {"dir": "crates/mid", "deps": ["core"]},
                    "app": {"dir": "bins/app", "deps": ["mid"]},
                    "tool": {"dir": "tools/tool", "deps": ["core"]},
                    "leaf": {"dir": "crates/leaf"},
                    **SPARES,
                },
            )
        )
        # core -> schema -> schema-support, both path packages under vendor/;
        # leaf -> regcrate (crates.io) -> patched, a [patch] to vendor/patched;
        # thirdparty exists on disk but the lock takes it from crates.io.
        self.lock_entries = [
            member("app", "mid"),
            member("core", "schema"),
            member("leaf", "regcrate"),
            member("mid", "core"),
            member("tool", "core"),
            *(member(name) for name in SPARES),
            member("schema", "schema-support", version="0.4.0"),
            member("schema-support"),
            member("patched", version="0.2.0"),
            registry("regcrate", "1.0.0", dependencies=("patched",)),
            registry("thirdparty", "1.0.0"),
        ]
        self.write_lock(lock_text(self.lock_entries))
        for directory, name, version in (
            ("vendor/schema", "schema", "0.4.0"),
            ("vendor/schema-support", "schema-support", "0.1.0"),
            ("vendor/patched", "patched", "0.2.0"),
            ("third_party/thirdparty", "thirdparty", "1.0.0"),
            ("PoC/demo", "demo", "0.1.0"),
            # Named like a used path package, at a version nothing locks.
            ("PoC/schema-old", "schema", "0.3.0"),
        ):
            (self.tmp / directory).mkdir(parents=True)
            (self.tmp / directory / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion = "{version}"\n'
            )

    def write_lock(self, text: str) -> None:
        (self.tmp / "Cargo.lock").write_text(text)

    def select(self, *paths: str):
        return clippy_scope.select(list(paths), self.packages, (), self.tmp)

    def assertPackages(self, selection, expected: set[str]) -> None:
        self.assertEqual(selection.mode, "packages", selection)
        self.assertEqual(set(selection.packages), expected, selection)

    def test_a_path_dependency_selects_the_members_compiling_it_and_their_rdeps(self) -> None:
        for path in ("vendor/schema/src/lib.rs", "vendor/schema/Cargo.toml", "vendor/schema/rust/deep/mod.rs"):
            with self.subTest(path=path):
                self.assertPackages(self.select(path), {"core", "mid", "app", "tool"})

    def test_a_path_dependency_of_a_path_dependency_selects_the_members_reaching_it(self) -> None:
        self.assertPackages(self.select("vendor/schema-support/src/lib.rs"), {"core", "mid", "app", "tool"})

    def test_a_patched_crate_reached_through_a_registry_crate_selects_its_users(self) -> None:
        self.assertPackages(self.select("vendor/patched/src/lib.rs"), {"leaf"})

    def test_a_crate_no_member_compiles_selects_nothing(self) -> None:
        for path in (
            "PoC/demo/src/main.rs",
            # Its name is locked only as a crates.io package.
            "third_party/thirdparty/src/lib.rs",
            # Its name is locked as a path package, but at another version.
            "PoC/schema-old/src/lib.rs",
        ):
            with self.subTest(path=path):
                selection = self.select(path)
                self.assertEqual(selection.mode, "none", selection)

    def test_the_reason_names_the_crate_and_its_users(self) -> None:
        reasons = "\n".join(self.select("vendor/patched/src/lib.rs").reasons)
        self.assertIn("vendor/patched", reasons)
        self.assertIn("leaf", reasons)

    def test_an_unreadable_lock_selects_the_whole_workspace(self) -> None:
        # Which members compile the crate is unknown, so it must not narrow.
        for text in (None, "version = 4\n[[package]\n", lock_text(self.lock_entries + [member("core")])):
            with self.subTest(text=text and text[:20]):
                if text is None:
                    (self.tmp / "Cargo.lock").unlink(missing_ok=True)
                else:
                    self.write_lock(text)
                self.assertEqual(self.select("vendor/schema/src/lib.rs").mode, "workspace")
        # A member's own source never needs the lock.
        self.assertPackages(self.select("crates/leaf/src/lib.rs"), {"leaf"})

    def test_an_unparsable_non_member_manifest_selects_the_whole_workspace(self) -> None:
        (self.tmp / "vendor/schema/Cargo.toml").write_text("[package\nname = ")
        self.assertEqual(self.select("vendor/schema/src/lib.rs").mode, "workspace")

    def test_a_manifest_changing_its_version_selects_the_users_of_the_locked_one(self) -> None:
        # A version bump the lock does not follow yet: the crate is still the
        # one the members compile, and `cargo clippy --locked` must get to
        # refuse the stale lock rather than the hook linting nothing.
        (self.tmp / "vendor/schema/Cargo.toml").write_text('[package]\nname = "schema"\nversion = "0.5.0"\n')
        self.assertPackages(self.select("vendor/schema/Cargo.toml"), {"core", "mid", "app", "tool"})
        # A source of the crate still matches by version: the manifest is unchanged.
        self.assertEqual(self.select("PoC/schema-old/src/lib.rs").mode, "none")

    def test_a_virtual_manifest_outside_the_workspace_selects_nothing(self) -> None:
        # A nested workspace's root (no [package]) is no package to depend on.
        (self.tmp / "PoC/nested").mkdir(parents=True)
        (self.tmp / "PoC/nested/Cargo.toml").write_text('[workspace]\nmembers = ["a"]\n')
        self.assertEqual(self.select("PoC/nested/tools/gen.rs").mode, "none")


class PromotionTests(unittest.TestCase):
    """A narrow selection of half the lintable members or more lints them all.

    Narrow runs that large cost more than the whole-workspace run, because
    cargo unifies features over the selected packages only and rebuilds
    dependencies with feature sets the full run does not share. The share is
    of the members the whole-workspace run lints, so the excluded packages
    count on neither side.
    """

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-scope-promote-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        # 10 members: a <- b, and eight leaves.
        specs: dict[str, dict[str, object]] = {"a": {"dir": "crates/a"}, "b": {"dir": "crates/b", "deps": ["a"]}}
        specs.update({f"l{i}": {"dir": f"crates/l{i}"} for i in range(1, 9)})
        self.packages = clippy_scope.packages_from_metadata(fixture_metadata(self.tmp, specs))

    def select(self, *crates: str, excludes: tuple[str, ...] = ()):
        return clippy_scope.select([f"crates/{c}/src/lib.rs" for c in crates], self.packages, excludes, self.tmp)

    def test_just_under_half_stays_narrow(self) -> None:
        selection = self.select("a", "l1", "l2")  # a, b, l1, l2: 4 of 10
        self.assertEqual(selection.mode, "packages", selection)
        self.assertEqual(len(selection.packages), 4)

    def test_half_the_members_selects_the_whole_workspace(self) -> None:
        selection = self.select("a", "l1", "l2", "l3")  # 5 of 10
        self.assertEqual(selection.mode, "workspace", selection)
        self.assertEqual(selection.cargo_args(["x"]), ["--workspace", "--exclude", "x"])
        self.assertTrue(any("whole workspace" in reason for reason in selection.reasons), selection)

    def test_excluded_packages_count_on_neither_side(self) -> None:
        # 4 of the 8 lintable members. Counting the two excluded ones as
        # members would make it 4 of 10 and keep it narrow.
        selection = self.select("a", "l1", "l2", excludes=("l7", "l8"))
        self.assertEqual(selection.mode, "workspace", selection)
        # A selected package that is excluded is not counted either: 3 of 8.
        selection = self.select("a", "l1", "l7", excludes=("l7", "l8"))
        self.assertEqual(selection.mode, "packages", selection)
        self.assertEqual(set(selection.packages), {"a", "b", "l1"})


class DevDependencyClosureTests(unittest.TestCase):
    """A dev-dependency selects its user, and the selection stops there.

    A member's tests, examples and benches compile its dev-dependencies; its
    library does not, so a change reaching a member only through one leaves
    the library its own dependents compile unchanged. Following those edges
    on, as the closure once did, tied the repository's core crates into one
    cycle: a change to any of them selected the same 106 of 279 members
    (issue #688).
    """

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-scope-dev-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        # core <- lib <- app; harness dev-depends on lib and is depended on by
        # suite; both depends on core and dev-depends on it; gen build-depends
        # on core and is depended on by uses_gen; cli dev-depends on server,
        # which dev-depends on cli (the shape of ah-cli and ah-rest-server).
        specs: dict[str, dict[str, object]] = {
            "core": {"dir": "crates/core"},
            "lib": {"dir": "crates/lib", "deps": ["core"]},
            "app": {"dir": "crates/app", "deps": ["lib"]},
            "harness": {"dir": "crates/harness", "dev_deps": ["lib"]},
            "suite": {"dir": "crates/suite", "deps": ["harness"]},
            "both": {"dir": "crates/both", "deps": ["core"], "dev_deps": ["core"]},
            "gen": {"dir": "crates/gen", "build_deps": ["core"]},
            "uses_gen": {"dir": "crates/uses_gen", "deps": ["gen"]},
            "cli": {"dir": "crates/cli", "dev_deps": ["server"]},
            "server": {"dir": "crates/server", "dev_deps": ["cli"]},
            "front": {"dir": "crates/front", "deps": ["cli"]},
        }
        specs.update({f"l{i}": {"dir": f"crates/l{i}"} for i in range(1, 13)})
        self.packages = clippy_scope.packages_from_metadata(fixture_metadata(self.tmp, specs))

    def closure(self, *seeds: str) -> set[str]:
        return clippy_scope.reverse_closure(set(seeds), self.packages)

    def test_a_dev_dependency_user_is_selected_and_its_dependents_are_not(self) -> None:
        self.assertEqual(self.closure("lib"), {"lib", "app", "harness"})

    def test_normal_and_build_dependents_propagate_and_dev_users_end_the_chain(self) -> None:
        self.assertEqual(
            self.closure("core"), {"core", "lib", "app", "harness", "both", "gen", "uses_gen"}
        )

    def test_a_dev_dependency_cycle_does_not_reach_the_dependents_of_its_members(self) -> None:
        self.assertEqual(self.closure("server"), {"server", "cli"})
        self.assertEqual(self.closure("cli"), {"cli", "server", "front"})

    def test_the_selection_of_a_changed_source_follows_the_same_closure(self) -> None:
        selection = clippy_scope.select(["crates/lib/src/lib.rs"], self.packages, (), self.tmp)
        self.assertEqual(selection.mode, "packages", selection)
        self.assertEqual(set(selection.packages), {"lib", "app", "harness"})


class HookConfigTests(unittest.TestCase):
    """Both clippy hooks see a change to a vendored path dependency."""

    def test_both_clippy_hooks_run_on_a_vendored_change(self) -> None:
        # A hook runs on a commit or push of vendored files only if prek hands
        # it one of them (its `files`, its own `exclude` and the top-level
        # `exclude` all let it through) or it is `always_run`; an
        # `always_run` hook then reads the change from git itself.
        config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
        hooks = {
            hook["id"]: hook for repo in config["repos"] for hook in repo.get("hooks", [])
            if hook.get("id") in ("clippy", "clippy-workspace")
        }
        self.assertEqual(set(hooks), {"clippy", "clippy-workspace"})
        for hook_id, hook in hooks.items():
            for path in (
                "vendor/agent-client-protocol-schema/rust/acp.rs",
                "vendor/agent-client-protocol-schema/Cargo.toml",
            ):
                with self.subTest(hook=hook_id, path=path):
                    if hook.get("always_run"):
                        continue
                    self.assertRegex(path, hook.get("files", ""))
                    for exclude in (hook.get("exclude"), config.get("exclude")):
                        if exclude:
                            self.assertNotRegex(path, exclude)


class IncludeScanTests(unittest.TestCase):
    """`path_includes` on a git fixture: which cross-package includes it records."""

    def setUp(self) -> None:
        self.repo = Path(tempfile.mkdtemp(prefix="clippy-scope-inc-"))
        self.addCleanup(shutil.rmtree, self.repo, ignore_errors=True)
        isolate_from_host_git(self)
        self.env = scrubbed_git_env() | {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}
        self.packages = clippy_scope.packages_from_metadata(
            fixture_metadata(
                self.repo,
                {name: {"dir": f"crates/{name}"} for name in ("core", "user", "gen", "chain", "own")},
            )
        )

    def scan(self, files: dict[str, str]) -> set[tuple[str, bool, str]]:
        for relative, text in files.items():
            (self.repo / relative).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / relative).write_text(text)
        subprocess.run(["git", "init", "-q"], cwd=self.repo, env=self.env, check=True)
        subprocess.run(["git", "add", "-A"], cwd=self.repo, env=self.env, check=True)
        return {
            (include.target, include.is_dir, include.package)
            for include in clippy_scope.path_includes(self.repo, self.packages)
        }

    def test_cross_package_includes_are_recorded(self) -> None:
        found = self.scan(
            {
                "crates/core/tests/support/helper.rs": "pub fn helper() {}\n",
                "crates/core/tests/support/tree/mod.rs": "mod leafmod;\n",
                "crates/core/tests/support/tree/leafmod.rs": "\n",
                "crates/core/src/data.rs": "pub const X: u8 = 1;\n",
                "crates/user/tests/it.rs": (
                    '#[path = "../../core/tests/support/helper.rs"]\nmod helper;\n'
                    '#[path = "../../core/tests/support/tree/mod.rs"]\nmod tree;\n'
                    "// #[path = \"../../core/src/lib.rs\"] is only a comment\n"
                ),
                "crates/gen/build.rs": 'include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../core/src/data.rs"));\n',
                "crates/own/src/lib.rs": '#[path = "../tests/local.rs"]\nmod local;\n',
                "crates/own/tests/local.rs": "\n",
            }
        )
        self.assertEqual(
            found,
            {
                ("crates/core/tests/support/helper.rs", False, "user"),
                # It declares an out-of-line module, which resolves beside it.
                ("crates/core/tests/support/tree", True, "user"),
                ("crates/core/src/data.rs", False, "gen"),
            },
        )

    def test_an_include_of_an_included_file_reaches_the_outer_includer(self) -> None:
        found = self.scan(
            {
                "crates/core/tests/common/outer.rs": 'include!("../../../chain/tests/inner.rs");\n',
                "crates/chain/tests/inner.rs": "pub fn inner() {}\n",
                "crates/user/tests/it.rs": '#[path = "../../core/tests/common/outer.rs"]\nmod outer;\n',
            }
        )
        self.assertIn(("crates/chain/tests/inner.rs", False, "user"), found)
        self.assertIn(("crates/chain/tests/inner.rs", False, "core"), found)


NEEDLESS_RETURN = "pub fn value() -> i32 {\n    return 1;\n}\n"
CLEAN = "pub fn value() -> i32 {\n    1\n}\n"
LINT = re.compile(r"needless[-_]return")


def _tool(name: str) -> str:
    path = shutil.which(name)
    if path is None:
        raise RuntimeError(f"{name} is required to run the clippy hook end to end; use the dev shell")
    return path


#: Untouched members of the end-to-end fixture (see the module docstring).
E2E_SPARES = ("delta", "epsilon", "zeta", "eta")


class ClippyHookTests(unittest.TestCase):
    """The real clippy hooks, through prek, in a seven-crate repository.

    `alpha` is the crate a commit touches, `gamma` depends on it, and `beta`
    is unrelated; `E2E_SPARES` are further unrelated crates. Each test commits
    lints into some of them, stages a change, and runs `prek run clippy` on
    the staged files.
    """

    def make_repo(self, committed: dict[str, str], vendored: bool = False, path_vendored: bool = False) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-hook-e2e-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.repo = self.tmp / "repo"
        home = self.tmp / "home"
        home.mkdir()
        env = scrubbed_git_env()
        env.pop("TMUX", None)
        env.pop("TMUX_PANE", None)
        env.pop("RUSTC_WORKSPACE_WRAPPER", None)
        env.update(
            {
                "HOME": str(home),
                "XDG_CACHE_HOME": str(home / ".cache"),
                "CARGO_HOME": str(self.tmp / "cargo-home"),
                "CARGO_TARGET_DIR": str(self.tmp / "target"),
                "NO_COLOR": "1",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_AUTHOR_NAME": "Fixture",
                "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
                "GIT_COMMITTER_NAME": "Fixture",
                "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
            }
        )
        self.env = env
        self.prek = _tool("prek")
        _tool("cargo-clippy")

        files = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/*"]\nresolver = "2"\n',
            "crates/alpha/Cargo.toml": '[package]\nname = "alpha"\nversion = "0.1.0"\nedition = "2021"\n',
            "crates/beta/Cargo.toml": '[package]\nname = "beta"\nversion = "0.1.0"\nedition = "2021"\n',
            "crates/gamma/Cargo.toml": (
                '[package]\nname = "gamma"\nversion = "0.1.0"\nedition = "2021"\n\n'
                '[dependencies]\nalpha = { path = "../alpha" }\n'
            ),
            "crates/alpha/src/lib.rs": CLEAN,
            "crates/beta/src/lib.rs": CLEAN,
            "crates/gamma/src/lib.rs": "pub fn twice() -> i32 {\n    alpha::value() * 2\n}\n",
            **{
                path: text
                for name in E2E_SPARES
                for path, text in (
                    (f"crates/{name}/Cargo.toml", f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'),
                    (f"crates/{name}/src/lib.rs", CLEAN),
                )
            },
            **(self.vendored_registry() if vendored else {}),
            **(self.vendored_path_dependency() if path_vendored else {}),
            **committed,
        }
        for relative, text in files.items():
            path = self.repo / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        for relative in (
            "scripts/hooks/clippy-scope.py",
            "scripts/hooks/cargo_disk_guard.py",
            "scripts/hooks/clippy-lint-args.sh",
            "scripts/check-cargo-subcommand-toolchain.sh",
        ):
            (self.repo / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, self.repo / relative)
        (self.repo / ".pre-commit-config.yaml").write_text(self.clippy_config())

        self.run_in_repo("git", "init", "-q")
        self.run_in_repo("cargo", "generate-lockfile", "--offline")
        self.run_in_repo("git", "add", "-A")
        self.run_in_repo("git", "commit", "-q", "-m", "fixture")

    @staticmethod
    def vendored_registry() -> dict[str, str]:
        """crates.io replaced by a directory source holding `dep` 1.0.0.

        `alpha` depends on `dep`, so a lock change to it reaches alpha and
        gamma (which depends on alpha) and not beta. No network is needed.
        """

        files = {
            ".cargo/config.toml": (
                '[source.crates-io]\nreplace-with = "vendored"\n\n'
                '[source.vendored]\ndirectory = "vendor"\n'
            ),
            "crates/alpha/Cargo.toml": (
                '[package]\nname = "alpha"\nversion = "0.1.0"\nedition = "2021"\n\n'
                '[dependencies]\ndep = "1"\n'
            ),
        }
        files.update(ClippyHookTests.vendored_dep("1.0.0", "1" * 64))
        return files

    @staticmethod
    def vendored_path_dependency() -> dict[str, str]:
        """`schema` under vendor/, patched in by path as the workspace does it.

        As with `agent-client-protocol-schema`, `schema` is excluded from the
        members and replaces the crates.io package through `[patch]`, and it
        depends on a second non-member, `schema-support`, by path. `alpha`
        depends on `schema`, so gamma compiles against both; beta does not.
        """

        return {
            "Cargo.toml": (
                '[workspace]\nmembers = ["crates/*"]\nexclude = ["vendor"]\nresolver = "2"\n\n'
                '[patch.crates-io]\nschema = { path = "vendor/schema" }\n'
            ),
            "crates/alpha/Cargo.toml": (
                '[package]\nname = "alpha"\nversion = "0.1.0"\nedition = "2021"\n\n'
                '[dependencies]\nschema = "0.4"\n'
            ),
            "vendor/schema/Cargo.toml": (
                '[package]\nname = "schema"\nversion = "0.4.0"\nedition = "2021"\n\n'
                '[dependencies]\nschema-support = { path = "../schema-support" }\n'
            ),
            "vendor/schema/src/lib.rs": "pub use schema_support::id;\n",
            "vendor/schema-support/Cargo.toml": (
                '[package]\nname = "schema-support"\nversion = "0.1.0"\nedition = "2021"\n'
            ),
            "vendor/schema-support/src/lib.rs": "pub fn id(x: i32) -> i32 {\n    x\n}\n",
        }

    def commit_vendored_change(self, hook: str = "clippy") -> subprocess.CompletedProcess[str]:
        """Stage a change to `vendor/schema-support` only and run ``hook`` on it."""

        relative = "vendor/schema-support/src/lib.rs"
        (self.repo / relative).write_text("pub fn id(x: i32) -> i32 {\n    x\n}\n\npub fn two() -> i32 {\n    2\n}\n")
        self.run_in_repo("git", "add", relative)
        staged = self.run_in_repo("git", "diff", "--cached", "--name-only").stdout.split()
        self.assertEqual(staged, [relative])
        stage = ["--hook-stage", "pre-push"] if hook == "clippy-workspace" else []
        # --verbose keeps a passing hook's output, which names what it linted.
        return self.run_in_repo(self.prek, "run", hook, *stage, "--verbose", "--color", "never", check=False)

    @staticmethod
    def vendored_dep(version: str, checksum: str) -> dict[str, str]:
        base = f"vendor/dep-{version}"
        return {
            f"{base}/Cargo.toml": f'[package]\nname = "dep"\nversion = "{version}"\nedition = "2021"\n',
            f"{base}/src/lib.rs": "pub fn one() -> i32 {\n    1\n}\n",
            f"{base}/.cargo-checksum.json": json.dumps({"files": {}, "package": checksum}),
        }

    def run_scope_failure(self) -> subprocess.CompletedProcess[str]:
        """Stage a change while `cargo metadata` cannot load the workspace."""

        # A member that is not in the repository, as the `platform/` crates
        # are when the submodule is not checked out.
        (self.repo / ".gitignore").write_text("/extern/\n")
        (self.repo / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/*", "extern/sub"]\nresolver = "2"\n'
        )
        self.run_in_repo("git", "commit", "-q", "-am", "add an external member")
        return self.commit_hook({"crates/alpha/src/lib.rs": NEEDLESS_RETURN})

    def clippy_config(self) -> str:
        """The repository's two clippy hooks, alone, exactly as they are configured.

        The top-level ``exclude`` is kept: it applies to every hook, and the
        one this repository sets (``^vendor/``) hides exactly the paths a
        vendored path dependency changes.
        """

        config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
        hooks = [
            hook for repo in config["repos"] for hook in repo.get("hooks", [])
            if hook.get("id") in ("clippy", "clippy-workspace")
        ]
        self.assertEqual([hook["id"] for hook in hooks], ["clippy", "clippy-workspace"])
        document: dict[str, object] = {"repos": [{"repo": "local", "hooks": hooks}]}
        if "exclude" in config:
            document = {"exclude": config["exclude"], **document}
        return yaml.safe_dump(document, sort_keys=False)

    def run_in_repo(self, *argv: str, check: bool = True) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(
            list(argv), cwd=self.repo, env=self.env, capture_output=True, text=True, timeout=900
        )
        if check and result.returncode != 0:
            self.fail(f"{argv} failed ({result.returncode}):\n{result.stdout}\n{result.stderr}")
        return result

    def commit_hook(self, staged: dict[str, str]) -> subprocess.CompletedProcess[str]:
        for relative, text in staged.items():
            (self.repo / relative).write_text(text)
            self.run_in_repo("git", "add", relative)
        return self.run_in_repo(self.prek, "run", "clippy", "--color", "never", check=False)

    def test_a_lint_in_the_touched_crate_blocks_the_commit(self) -> None:
        self.make_repo({})
        result = self.commit_hook({"crates/alpha/src/lib.rs": NEEDLESS_RETURN})
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("crates/alpha/src/lib.rs", output)

    def test_a_lint_in_a_dependent_crate_blocks_the_commit(self) -> None:
        self.make_repo({"crates/gamma/src/lib.rs": "pub fn twice() -> i32 {\n    return alpha::value() * 2;\n}\n"})
        result = self.commit_hook({"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"})
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("crates/gamma/src/lib.rs", output)

    def test_a_lint_in_an_unrelated_crate_does_not_block_the_commit(self) -> None:
        self.make_repo({"crates/beta/src/lib.rs": NEEDLESS_RETURN})
        result = self.commit_hook({"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"})
        output = result.stdout + result.stderr
        self.assertNotIn("crates/beta/src/lib.rs", output)
        self.assertEqual(result.returncode, 0, output)


    def test_a_lint_in_a_file_another_crate_includes_blocks_the_commit(self) -> None:
        # beta does not depend on alpha; it compiles alpha's test helper
        # through `#[path]`, and alpha itself never compiles that file.
        self.make_repo(
            {
                "crates/alpha/tests/support/shared.rs": CLEAN,
                "crates/beta/tests/uses_shared.rs": (
                    '#[path = "../../alpha/tests/support/shared.rs"]\nmod shared;\n\n'
                    "#[test]\nfn uses() {\n    assert_eq!(shared::value(), 1);\n}\n"
                ),
            }
        )
        result = self.commit_hook({"crates/alpha/tests/support/shared.rs": NEEDLESS_RETURN})
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("crates/alpha/tests/support/shared.rs", output)

    def commit_lock_update(self) -> subprocess.CompletedProcess[str]:
        """Vendor `dep` 1.0.1 and stage the lock update to it.

        The vendored registry sources prek also passes belong to no member
        and no path package, so nothing but the lock diff can select a
        package.
        """

        for relative, text in self.vendored_dep("1.0.1", "2" * 64).items():
            (self.repo / relative).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / relative).write_text(text)
        self.run_in_repo("cargo", "update", "--offline", "-p", "dep")
        self.run_in_repo("git", "add", "-A")
        staged = self.run_in_repo("git", "diff", "--cached", "--name-only").stdout.split()
        self.assertEqual([path for path in staged if not path.startswith("vendor/")], ["Cargo.lock"])
        self.assertIn('version = "1.0.1"', self.run_in_repo("git", "show", ":Cargo.lock").stdout)
        # --verbose keeps a passing hook's output, which names what it linted.
        return self.run_in_repo(self.prek, "run", "clippy", "--verbose", "--color", "never", check=False)

    def test_a_lock_change_does_not_lint_an_unrelated_crate(self) -> None:
        self.make_repo({"crates/beta/src/lib.rs": NEEDLESS_RETURN}, vendored=True)
        result = self.commit_lock_update()
        output = result.stdout + result.stderr
        self.assertNotIn("crates/beta/src/lib.rs", output)
        self.assertEqual(result.returncode, 0, output)
        # The lock change still lints the crates that use `dep`.
        self.assertIn("members depending on them: alpha", output)
        self.assertRegex(output, r"Checking alpha v0\.1\.0")
        self.assertRegex(output, r"Checking gamma v0\.1\.0")

    def test_a_lint_in_a_crate_using_the_changed_dependency_blocks_the_commit(self) -> None:
        self.make_repo({"crates/alpha/src/lib.rs": NEEDLESS_RETURN}, vendored=True)
        result = self.commit_lock_update()
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("crates/alpha/src/lib.rs", output)

    def test_a_lint_in_an_rdep_of_the_dependency_user_blocks_the_commit(self) -> None:
        self.make_repo(
            {"crates/gamma/src/lib.rs": "pub fn twice() -> i32 {\n    return alpha::value() * 2;\n}\n"},
            vendored=True,
        )
        result = self.commit_lock_update()
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertIn("crates/gamma/src/lib.rs", output)

    def test_a_lint_in_a_crate_compiling_a_changed_vendored_path_dependency_blocks_the_commit(self) -> None:
        # gamma compiles schema-support through alpha and schema.
        self.make_repo(
            {"crates/gamma/src/lib.rs": "pub fn twice() -> i32 {\n    return alpha::value() * 2;\n}\n"},
            path_vendored=True,
        )
        result = self.commit_vendored_change()
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("crates/gamma/src/lib.rs", output)

    def test_a_vendored_path_dependency_change_does_not_lint_an_unrelated_crate(self) -> None:
        self.make_repo({"crates/beta/src/lib.rs": NEEDLESS_RETURN}, path_vendored=True)
        result = self.commit_vendored_change()
        output = result.stdout + result.stderr
        self.assertNotIn("crates/beta/src/lib.rs", output)
        self.assertEqual(result.returncode, 0, output)
        self.assertRegex(output, r"Checking alpha v0\.1\.0")
        self.assertRegex(output, r"Checking gamma v0\.1\.0")

    def test_the_pre_push_hook_runs_on_a_vendored_path_dependency_change(self) -> None:
        self.make_repo({"crates/beta/src/lib.rs": NEEDLESS_RETURN}, path_vendored=True)
        result = self.commit_vendored_change("clippy-workspace")
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertIn("crates/beta/src/lib.rs", output)

    def test_a_selection_of_half_the_members_lints_the_whole_workspace(self) -> None:
        # alpha, gamma, beta and delta are 4 of 7; the lint is in epsilon.
        self.make_repo({"crates/epsilon/src/lib.rs": NEEDLESS_RETURN})
        result = self.commit_hook(
            {
                "crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n",
                "crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n",
                "crates/delta/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n",
            }
        )
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertIn("crates/epsilon/src/lib.rs", output)
        self.assertIn("whole workspace", output)

    def test_the_hook_fails_when_the_selection_cannot_be_computed(self) -> None:
        self.make_repo({})
        result = self.run_scope_failure()
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertIn("extern/sub", output)
        self.assertNotIn("nothing to lint", output)


if __name__ == "__main__":
    unittest.main()
