#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the pre-push clippy gate's result cache.

`CacheTests` pin how scripts/hooks/clippy-push-gate.py stores a passing result
and how it refuses one it cannot trust: a corrupted, renamed or foreign entry
is a miss, never a pass.

`PushGateTests` run the real `clippy-workspace` hook from
.pre-commit-config.yaml through a real `git push` (prek installed as the
pre-push hook) against a bare "remote", in a three-crate workspace: `alpha` is
the crate our change touches, `gamma` depends on it, `beta` is unrelated. The
remote rejects a push on demand, which stands in for losing the race to
another pusher; a second clone plays that other pusher. Every push compiles
into a fresh target directory, so cargo's `Checking <crate>` lines name
exactly the crates the gate asked clippy to lint.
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

GATE_PATH = ROOT / "scripts" / "hooks" / "clippy-push-gate.py"

NEEDLESS_RETURN = "pub fn value() -> i32 {\n    return 1;\n}\n"
CLEAN = "pub fn value() -> i32 {\n    1\n}\n"
GAMMA = "pub fn twice() -> i32 {\n    alpha::value() * 2\n}\n"
GAMMA_LINT = "pub fn twice() -> i32 {\n    return alpha::value() * 2;\n}\n"
#: `beta` compiles two non-Rust files, one inside it and one outside every
#: crate, and reads a source file of `alpha`, which it does not depend on.
BETA = (
    'include!("body.in");\ninclude!("../../../shared/extra.in");\n'
    'pub const NOTES: &[u8] = include_bytes!("../../alpha/src/notes.rs");\n'
)
EXTRA = "pub fn extra() -> i32 {\n    2\n}\n"
EXTRA_LINT = "pub fn extra() -> i32 {\n    return 2;\n}\n"
LINT = re.compile(r"needless[-_]return")
CHECKING = re.compile(r"Checking (\w+) v0\.1\.0")
#: Untouched crates. A selection of half the lintable members or more lints
#: the whole workspace (scripts/hooks/clippy-scope.py, PROMOTION_SHARE), so
#: without them alpha and its dependent gamma (2 of 3) would lint everything
#: and a narrowed run could not be told from a full one.
SPARES = ("delta", "epsilon", "zeta", "eta")
ALL = {"alpha", "beta", "gamma", *SPARES}

#: The scripts the hook entry runs, copied into the fixture from this checkout.
#: `dev-bin/cargo` is not on the fixture's PATH; it is there so that a push
#: changing it can be seen to lint the whole workspace.
HOOK_SCRIPTS = (
    "scripts/hooks/clippy-scope.py",
    "scripts/hooks/clippy-push-gate.py",
    "scripts/hooks/cargo_disk_guard.py",
    "scripts/check-cargo-subcommand-toolchain.sh",
    "dev-bin/cargo",
)


def clippy_workspace_hook(config_text: str) -> dict:
    config = yaml.safe_load(config_text)
    hooks = [
        hook
        for repo in config["repos"]
        for hook in repo.get("hooks", [])
        if hook.get("id") == "clippy-workspace"
    ]
    if len(hooks) != 1:
        raise AssertionError("exactly one `clippy-workspace` hook is expected")
    return hooks[0]


#: A repository-relative path written in the entry's code (a command or an argument).
_PATH_TOKEN = re.compile(r"[\w.-]+(?:/[\w.-]+)+")
#: A path a Python script builds from the checkout root (`ROOT / "a" / "b.py"`).
_ROOT_JOIN = re.compile(r'ROOT((?:\s*/\s*"[^"]+")+)')


def _code_lines(text: str) -> str:
    """``text`` without its comment lines, which name files the code does not run."""

    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def _wrapped_commands(code: str) -> set[str]:
    """The `dev-bin/` wrappers of the commands ``code`` names (the dev shell puts `dev-bin/` first on PATH)."""

    wrappers = {p.name for p in (ROOT / "dev-bin").iterdir() if p.is_file() and not p.suffix}
    return {
        f"dev-bin/{name}" for name in wrappers if re.search(rf"(?<![\w/.$-]){re.escape(name)}(?![\w/.-])", code)
    }


def files_the_entry_runs(entry: str) -> set[str]:
    """The checkout's files the hook entry runs, followed through what those run.

    The entry runs every checkout file its code lines name by path, and the
    `dev-bin/` wrapper of every command it names. A shell script it runs runs
    the wrappers of the commands its own code names, but not a path it only
    names (`dev-bin/cargo` advises scripts/run-test-suite.sh) nor a command
    in a message it prints. A Python script runs the files it builds from its
    checkout root. (cargo also runs scripts/rustc-workspace-wrapper.sh, named
    by the dev shell's environment rather than by the entry; the selection
    already counts it as global.)
    """

    code = _code_lines(entry)
    found = {t for t in _PATH_TOKEN.findall(code) if (ROOT / t).is_file()} | _wrapped_commands(code)
    pending = sorted(found)
    while pending:
        path = pending.pop()
        text = _code_lines((ROOT / path).read_text(encoding="utf-8", errors="replace"))
        if path.endswith(".py"):
            named = {
                "/".join(re.findall(r'"([^"]+)"', join.group(1))) for join in _ROOT_JOIN.finditer(text)
            }
            named = {n for n in named if (ROOT / n).is_file()}
        else:
            # A message it prints names commands it does not run.
            named = _wrapped_commands(
                "\n".join(line for line in text.splitlines() if not re.match(r"\s*(?:echo|printf)\b", line))
            )
        for name in sorted(named - found):
            found.add(name)
            pending.append(name)
    return found


def load_gate():
    spec = importlib.util.spec_from_file_location("clippy_push_gate", GATE_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _tool(name: str) -> str:
    path = shutil.which(name)
    if path is None:
        raise RuntimeError(f"{name} is required to run the clippy hook end to end; use the dev shell")
    return path


class CacheTests(unittest.TestCase):
    """The cache's storage rules, on a plain directory."""

    def setUp(self) -> None:
        self.gate = load_gate()
        self.dir = Path(tempfile.mkdtemp(prefix="clippy-push-gate-cache-"))
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        self.cache = self.gate.Cache(self.dir)
        self.key = {"toolchain": "rustc 1.94.1", "entry": "abc", "features": "--all-features"}
        self.tree = "1" * 40
        self.commit = "2" * 40

    def entries(self) -> list[Path]:
        return sorted(p for p in self.dir.iterdir() if p.suffix == ".json")

    def test_a_stored_pass_is_found_for_the_same_tree_and_key(self) -> None:
        self.cache.store(self.key, self.tree, self.commit)
        entry = self.cache.lookup(self.key, self.tree)
        self.assertIsNotNone(entry)
        self.assertEqual(entry.commit, self.commit)

    def test_another_tree_or_key_is_a_miss(self) -> None:
        self.cache.store(self.key, self.tree, self.commit)
        self.assertIsNone(self.cache.lookup(self.key, "3" * 40))
        self.assertIsNone(self.cache.lookup({**self.key, "features": ""}, self.tree))

    def test_candidates_are_the_passes_with_the_same_key(self) -> None:
        self.cache.store(self.key, self.tree, self.commit)
        self.cache.store({**self.key, "entry": "other"}, "4" * 40, "5" * 40)
        self.assertEqual([e.commit for e in self.cache.candidates(self.key)], [self.commit])

    def test_garbage_in_an_entry_is_a_miss(self) -> None:
        self.cache.store(self.key, self.tree, self.commit)
        for path in self.entries():
            path.write_bytes(b"\x00not json")
        self.assertIsNone(self.cache.lookup(self.key, self.tree))
        self.assertEqual(self.cache.candidates(self.key), [])

    def test_an_edited_entry_is_a_miss(self) -> None:
        self.cache.store(self.key, self.tree, self.commit)
        for path in self.entries():
            data = json.loads(path.read_text())
            data["commit"] = "6" * 40
            path.write_text(json.dumps(data))
        self.assertIsNone(self.cache.lookup(self.key, self.tree))
        self.assertEqual(self.cache.candidates(self.key), [])

    def test_an_entry_under_another_name_is_a_miss(self) -> None:
        # The other tree's entry copied over this tree's file name.
        self.cache.store(self.key, self.tree, self.commit)
        (wanted,) = self.entries()
        wanted.unlink()
        self.cache.store(self.key, "7" * 40, self.commit)
        (other,) = self.entries()
        other.rename(wanted)
        self.assertIsNone(self.cache.lookup(self.key, self.tree))

    def test_an_unknown_format_version_is_a_miss(self) -> None:
        self.cache.store(self.key, self.tree, self.commit)
        for path in self.entries():
            data = json.loads(path.read_text())
            data["format"] = 999
            path.write_text(json.dumps(data))
        self.assertIsNone(self.cache.lookup(self.key, self.tree))

    def test_a_missing_directory_is_a_miss(self) -> None:
        cache = self.gate.Cache(self.dir / "absent")
        self.assertIsNone(cache.lookup(self.key, self.tree))
        self.assertEqual(cache.candidates(self.key), [])

    def test_the_cache_keeps_about_200_entries_dropping_the_oldest_first(self) -> None:
        self.assertEqual(self.gate.MAX_ENTRIES, 200)
        names = []
        for index in range(self.gate.MAX_ENTRIES + 5):
            tree = f"{index:040x}"
            self.cache.store(self.key, tree, self.commit)
            name = self.dir / self.gate.Cache.name(self.key, tree)
            # One second apart, oldest first, so the order does not rest on
            # the file system's timestamp resolution.
            os.utime(name, (1_000_000 + index, 1_000_000 + index))
            names.append(name.name)
        kept = {p.name for p in self.entries()}
        self.assertEqual(len(kept), self.gate.MAX_ENTRIES)
        self.assertEqual(kept, set(names[-self.gate.MAX_ENTRIES:]))

    def test_an_entry_older_than_14_days_is_a_miss_and_is_pruned(self) -> None:
        self.assertEqual(self.gate.MAX_AGE_SECONDS, 14 * 24 * 3600)
        now = 2_000_000_000
        with mock.patch.object(self.gate.time, "time", return_value=now - self.gate.MAX_AGE_SECONDS - 60):
            self.cache.store(self.key, self.tree, self.commit)
        with mock.patch.object(self.gate.time, "time", return_value=now - 3600):
            self.cache.store(self.key, "8" * 40, "9" * 40)
        with mock.patch.object(self.gate.time, "time", return_value=now):
            self.assertIsNone(self.cache.lookup(self.key, self.tree))
            self.assertEqual([e.commit for e in self.cache.candidates(self.key)], ["9" * 40])
            self.assertIsNotNone(self.cache.lookup(self.key, "8" * 40))
            self.cache.store(self.key, "a" * 40, self.commit)
        self.assertNotIn(self.gate.Cache.name(self.key, self.tree), {p.name for p in self.entries()})

    def test_an_entry_without_a_storage_time_is_a_miss(self) -> None:
        self.cache.store(self.key, self.tree, self.commit)
        for path in self.entries():
            data = json.loads(path.read_text())
            del data["stored"], data["digest"]
            path.write_text(json.dumps({**data, "digest": self.gate._digest(self.gate._canonical(data))}))
        self.assertIsNone(self.cache.lookup(self.key, self.tree))


class HookInputTests(unittest.TestCase):
    """A change to the hook's own configuration or scripts lints the whole workspace."""

    def test_every_file_the_entry_runs_is_a_hook_input(self) -> None:
        gate = load_gate()
        scope = gate._load_scope()
        entry = clippy_workspace_hook((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))["entry"]
        runs = files_the_entry_runs(entry)
        # The derivation must at least find what the entry visibly runs.
        self.assertLessEqual(
            {"scripts/hooks/clippy-push-gate.py", "scripts/check-cargo-subcommand-toolchain.sh", "dev-bin/cargo"},
            runs,
        )
        covered = set(gate.HOOK_INPUTS) | set(scope.GLOBAL_PATHS)
        self.assertEqual(runs - covered, set(), f"the entry runs these, and a change to one would lint nothing: {sorted(runs)}")
        self.assertIn(".pre-commit-config.yaml", gate.HOOK_INPUTS)


class MetadataFailureTests(unittest.TestCase):
    """What the gate tells the user when `cargo metadata` fails."""

    def setUp(self) -> None:
        self.scope = load_gate()._load_scope()
        self.repo = Path(tempfile.mkdtemp(prefix="clippy-push-gate-metadata-"))
        self.addCleanup(shutil.rmtree, self.repo, ignore_errors=True)
        env = scrubbed_git_env()
        # The hint reads the fixture's index with git: run as a hook, an
        # inherited GIT_DIR would point it at this repository's instead.
        patcher = mock.patch.dict(os.environ, env, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.env = env
        subprocess.run(["git", "init", "-q", str(self.repo)], check=True, env=env)
        blob = "1" * 40
        for path in ("platform", "vendor/other"):
            subprocess.run(
                ["git", "update-index", "--add", "--cacheinfo", f"160000,{blob},{path}"],
                cwd=self.repo, check=True, env=env,
            )
        (self.repo / "platform").mkdir()
        (self.repo / "vendor" / "other").mkdir(parents=True)
        (self.repo / "vendor" / "other" / "README").write_text("checked out\n")

    def hint(self, stderr: str) -> str:
        return self.scope.metadata_failure_hint(self.repo, stderr)

    def test_an_uninitialised_submodule_cargo_needs_is_named_with_the_command(self) -> None:
        stderr = (
            f"error: failed to load manifest for workspace member `{self.repo}/platform/crates/ah-auth`\n"
            f"referenced via `platform/crates/*` by workspace at `{self.repo}/Cargo.toml`\n\n"
            f"Caused by:\n  failed to read `{self.repo}/platform/crates/ah-auth/Cargo.toml`\n"
        )
        self.assertEqual(self.hint(stderr), "initialise the platform submodule: git submodule update --init platform")

    def test_a_submodule_directory_with_files_but_no_checkout_is_named_too(self) -> None:
        stderr = f"error: failed to read `{self.repo}/vendor/other/Cargo.toml`\n"
        self.assertEqual(
            self.hint(stderr), "initialise the vendor/other submodule: git submodule update --init vendor/other"
        )

    def checked_out_submodule(self, path: str, *, at_recorded_commit: bool) -> None:
        """A real checkout at ``path`` whose gitlink records its HEAD, or another commit."""

        directory = self.repo / path
        git = ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-C", str(directory)]
        subprocess.run(["git", "init", "-q", str(directory)], check=True, env=self.env)
        (directory / "README").write_text("checked out\n")
        subprocess.run([*git, "add", "README"], check=True, env=self.env)
        subprocess.run([*git, "commit", "-q", "-m", "one"], check=True, env=self.env)
        recorded = subprocess.run(
            [*git, "rev-parse", "HEAD"], check=True, env=self.env, capture_output=True, text=True
        ).stdout.strip()
        if not at_recorded_commit:
            subprocess.run([*git, "commit", "-q", "--allow-empty", "-m", "two"], check=True, env=self.env)
        subprocess.run(
            ["git", "update-index", "--add", "--cacheinfo", f"160000,{recorded},{path}"],
            cwd=self.repo, check=True, env=self.env,
        )

    def test_a_submodule_checked_out_at_another_commit_is_named(self) -> None:
        self.checked_out_submodule("vendor/stale", at_recorded_commit=False)
        stderr = f"error: failed to read `{self.repo}/vendor/stale/Cargo.toml`\n"
        self.assertEqual(
            self.hint(stderr), "initialise the vendor/stale submodule: git submodule update --init vendor/stale"
        )

    def test_a_path_missing_from_a_submodule_checked_out_as_recorded_is_not_blamed_on_it(self) -> None:
        # Checking it out again would change nothing: the manifest names a
        # path the submodule's commit does not have.
        self.checked_out_submodule("vendor/synced", at_recorded_commit=True)
        stderr = f"error: failed to read `{self.repo}/vendor/synced/crates/gone/Cargo.toml`\n"
        self.assertEqual(
            self.hint(stderr), f"cargo metadata failed: error: failed to read `{self.repo}/vendor/synced/crates/gone/Cargo.toml`"
        )

    def test_a_checkout_reached_through_a_symlink_is_matched_canonically(self) -> None:
        # cargo prints the canonical path of its working directory.
        link = Path(tempfile.mkdtemp(prefix="clippy-push-gate-metadata-link-")) / "checkout"
        self.addCleanup(shutil.rmtree, link.parent, ignore_errors=True)
        link.symlink_to(self.repo)
        stderr = f"error: failed to read `{os.path.realpath(self.repo)}/platform/crates/ah-auth/Cargo.toml`\n"
        self.assertEqual(
            self.scope.metadata_failure_hint(link, stderr),
            "initialise the platform submodule: git submodule update --init platform",
        )

    def test_an_empty_submodule_cargo_does_not_mention_is_not_blamed(self) -> None:
        stderr = "warning: something\nerror: the lock file needs to be updated but --locked was passed\n"
        self.assertEqual(
            self.hint(stderr), "cargo metadata failed: error: the lock file needs to be updated but --locked was passed"
        )

    def test_another_failure_shows_cargos_first_error_line(self) -> None:
        stderr = (
            f"error: failed to parse manifest at `{self.repo}/Cargo.toml`\n\nCaused by:\n  TOML parse error\n"
        )
        self.assertEqual(self.hint(stderr), f"cargo metadata failed: error: failed to parse manifest at `{self.repo}/Cargo.toml`")

    def test_a_failure_without_output_says_so(self) -> None:
        self.assertEqual(self.hint(""), "cargo metadata failed with no error output")


class PushGateTests(unittest.TestCase):
    """The real pre-push hook, through `git push`, in a seven-crate workspace."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-push-gate-e2e-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        home = self.tmp / "home"
        home.mkdir()
        env = scrubbed_git_env()
        for name in ("TMUX", "TMUX_PANE", "RUSTC_WORKSPACE_WRAPPER", "GITHUB_ACTIONS", "RUSTFLAGS"):
            env.pop(name, None)
        # As in the dev shell, where a package setup hook exports CI=1 on
        # every host: the gate must not read it as "running in CI".
        env["CI"] = "1"
        env.update(
            {
                "HOME": str(home),
                "XDG_CACHE_HOME": str(home / ".cache"),
                "CARGO_HOME": str(self.tmp / "cargo-home"),
                "NO_COLOR": "1",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_AUTHOR_NAME": "Fixture",
                "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
                "GIT_COMMITTER_NAME": "Fixture",
                "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
                "GIT_EDITOR": "true",
            }
        )
        self.env = env
        self.prek = _tool("prek")
        _tool("cargo-clippy")
        self.pushes = 0

        self.remote = self.tmp / "remote.git"
        self.git(self.tmp, "init", "-q", "--bare", "-b", "agents", str(self.remote))
        # Rejects the next push once when `reject-next` exists: losing the race.
        hook = self.remote / "hooks" / "pre-receive"
        hook.write_text(
            '#!/bin/sh\nif [ -e "$GIT_DIR/reject-next" ]; then\n'
            '  rm -f "$GIT_DIR/reject-next"\n'
            "  echo \"error: cannot lock ref 'refs/heads/agents'\" >&2\n  exit 1\nfi\n"
        )
        hook.chmod(0o755)

        seed = self.tmp / "seed"
        seed.mkdir()
        files = {
            # `schema` is a non-member under vendor/, patched in by path as the
            # workspace patches agent-client-protocol-schema; delta compiles
            # it. `unused` is a non-member no member compiles.
            "Cargo.toml": (
                '[workspace]\nmembers = ["crates/*"]\nexclude = ["vendor"]\nresolver = "2"\n\n'
                '[patch.crates-io]\nschema = { path = "vendor/schema" }\n'
            ),
            "vendor/schema/Cargo.toml": '[package]\nname = "schema"\nversion = "0.4.0"\nedition = "2021"\n',
            "vendor/schema/src/lib.rs": CLEAN,
            "vendor/unused/Cargo.toml": '[package]\nname = "unused"\nversion = "0.1.0"\nedition = "2021"\n',
            "vendor/unused/src/lib.rs": CLEAN,
            "crates/alpha/Cargo.toml": '[package]\nname = "alpha"\nversion = "0.1.0"\nedition = "2021"\n',
            "crates/beta/Cargo.toml": '[package]\nname = "beta"\nversion = "0.1.0"\nedition = "2021"\n',
            "crates/gamma/Cargo.toml": (
                '[package]\nname = "gamma"\nversion = "0.1.0"\nedition = "2021"\n\n'
                '[dependencies]\nalpha = { path = "../alpha" }\n'
            ),
            "crates/alpha/src/lib.rs": CLEAN,
            "crates/beta/src/lib.rs": BETA,
            "crates/beta/src/body.in": CLEAN,
            "shared/extra.in": EXTRA,
            "crates/alpha/src/notes.rs": "// Not a module of alpha.\n",
            "crates/gamma/src/lib.rs": GAMMA,
            **{
                path: text
                for name in SPARES
                for path, text in (
                    (
                        f"crates/{name}/Cargo.toml",
                        f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
                        + ('\n[dependencies]\nschema = "0.4"\n' if name == "delta" else ""),
                    ),
                    (f"crates/{name}/src/lib.rs", CLEAN),
                )
            },
            ".gitignore": "/target/\n",
            ".pre-commit-config.yaml": self.hook_config(),
        }
        for relative, text in files.items():
            self.write(seed, relative, text)
        for relative in HOOK_SCRIPTS:
            if (ROOT / relative).exists():
                (seed / relative).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / relative, seed / relative)
        self.git(seed, "init", "-q", "-b", "agents")
        self.sh(seed, "cargo", "generate-lockfile", "--offline")
        self.git(seed, "add", "-A")
        self.git(seed, "commit", "-q", "-m", "fixture")
        self.git(seed, "push", "-q", "--no-verify", str(self.remote), "agents")

        self.us = self.clone("us")
        self.sh(self.us, self.prek, "install", "--hook-type", "pre-push")
        self.other = self.clone("other")

    # -- fixture helpers ---------------------------------------------------

    def hook_config(self) -> str:
        """The repository's `clippy-workspace` hook, alone, verbose so a pass shows its output."""

        hook = clippy_workspace_hook((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
        hook["verbose"] = True
        return yaml.safe_dump({"repos": [{"repo": "local", "hooks": [hook]}]}, sort_keys=False)

    def clone(self, name: str) -> Path:
        path = self.tmp / name
        self.git(self.tmp, "clone", "-q", "-b", "agents", str(self.remote), str(path))
        return path

    @staticmethod
    def write(repo: Path, relative: str, text: str) -> None:
        path = repo / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def sh(self, cwd: Path, *argv: str, check: bool = True, env: dict[str, str] | None = None):
        result = subprocess.run(
            list(argv), cwd=cwd, env=env or self.env, capture_output=True, text=True, timeout=900
        )
        if check and result.returncode != 0:
            self.fail(f"{argv} failed ({result.returncode}):\n{result.stdout}\n{result.stderr}")
        return result

    def git(self, cwd: Path, *args: str, check: bool = True):
        return self.sh(cwd, "git", *args, check=check)

    def commit(self, repo: Path, files: dict[str, str], message: str) -> None:
        for relative, text in files.items():
            self.write(repo, relative, text)
        self.git(repo, "add", "-A")
        self.git(repo, "commit", "-q", "-m", message)

    def other_pushes(self, files: dict[str, str]) -> None:
        """Another session lands a change on the remote (its own gate is not under test)."""

        self.git(self.other, "pull", "-q", "--rebase")
        self.commit(self.other, files, "incoming change")
        self.git(self.other, "push", "-q", "--no-verify", "origin", "agents")

    def push(self, *, lose_race: bool = False, extra_env: dict[str, str] | None = None) -> tuple[int, str, set[str]]:
        """`git push` from our clone; returns its status, output and the crates clippy checked."""

        if lose_race:
            (self.remote / "reject-next").write_text("")
        self.pushes += 1
        env = {**self.env, "CARGO_TARGET_DIR": str(self.tmp / f"target-{self.pushes}"), **(extra_env or {})}
        result = self.sh(self.us, "git", "push", "origin", "HEAD:refs/heads/agents", check=False, env=env)
        output = result.stdout + result.stderr
        return result.returncode, output, set(CHECKING.findall(output))

    def change_ours_and_lose_the_race(self) -> None:
        """Our change to `alpha` passes the whole lint, and the push is rejected anyway."""

        self.commit(self.us, {"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"}, "our change")
        status, output, linted = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertIn("cannot lock ref", output)
        self.assertEqual(linted, ALL, output)

    def rebase_onto_remote(self) -> None:
        self.git(self.us, "fetch", "-q", "origin")
        self.git(self.us, "rebase", "-q", "origin/agents")

    def cache_dir(self) -> Path:
        common = self.git(self.us, "rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip()
        return Path(common) / "ah-clippy-push-gate"

    # -- the gate ----------------------------------------------------------

    def test_a_first_push_lints_the_whole_workspace(self) -> None:
        self.commit(self.us, {"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"}, "our change")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_a_retry_of_the_same_tree_skips_the_lint(self) -> None:
        self.change_ours_and_lose_the_race()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("already passed", output)

    def test_a_rebase_onto_an_unrelated_change_lints_only_that_crate(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, {"beta"}, output)

    def test_a_narrowed_pass_is_recorded_for_the_next_retry(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.rebase_onto_remote()
        status, output, linted = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertEqual(linted, {"beta"}, output)
        self.assertNotIn("not recorded", output)
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("already passed", output)

    def test_a_lint_in_the_incoming_unrelated_crate_still_blocks(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": NEEDLESS_RETURN})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("crates/beta/src/lib.rs", output)
        self.assertEqual(linted, {"beta"}, output)

    def test_a_merge_of_an_unrelated_change_lints_only_that_crate(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.git(self.us, "pull", "-q", "--no-rebase", "--no-edit")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, {"beta"}, output)

    def test_a_lint_the_incoming_change_puts_in_a_dependent_crate_blocks(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/gamma/src/lib.rs": GAMMA_LINT})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("crates/gamma/src/lib.rs", output)
        self.assertIn("gamma", linted, output)

    def test_an_incoming_change_to_our_crate_lints_it_and_its_dependents(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/alpha/src/extra.rs": CLEAN, "crates/alpha/Cargo.toml": (
            '[package]\nname = "alpha"\nversion = "0.1.0"\nedition = "2021"\n\n[features]\nextra = []\n'
        )})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, {"alpha", "gamma"}, output)

    def test_a_widened_selection_of_half_the_members_lints_the_whole_workspace(self) -> None:
        # The crate selection takes alpha, gamma and delta (3 of 7); beta's
        # compile-time read of body.in widens it to 4 of 7.
        self.change_ours_and_lose_the_race()
        self.other_pushes(
            {
                "crates/alpha/src/extra.rs": CLEAN,
                "crates/delta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n",
                "crates/beta/src/body.in": "pub fn value() -> i32 {\n    3\n}\n",
            }
        )
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertIn("whole workspace", output)
        self.assertEqual(linted, ALL, output)

    def test_a_conflict_resolved_by_hand_lints_the_whole_workspace(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.git(self.us, "fetch", "-q", "origin")
        rebase = self.git(self.us, "rebase", "-q", "origin/agents", check=False)
        self.assertNotEqual(rebase.returncode, 0, "the fixture expects a conflict")
        self.write(self.us, "crates/alpha/src/lib.rs", "pub fn value() -> i32 {\n    4\n}\n")
        self.git(self.us, "add", "crates/alpha/src/lib.rs")
        self.git(self.us, "rebase", "--continue")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_a_hand_edit_after_a_clean_rebase_lints_the_whole_workspace(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.rebase_onto_remote()
        self.write(self.us, "crates/gamma/src/lib.rs", "pub fn twice() -> i32 {\n    alpha::value() * 3\n}\n")
        self.git(self.us, "commit", "-q", "-a", "--amend", "--no-edit")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_an_incoming_change_to_a_file_a_crate_includes_lints_that_crate(self) -> None:
        # Not a `.rs` path, so the commit-scoped selection alone sees nothing.
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/body.in": NEEDLESS_RETURN})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertEqual(linted, {"beta"}, output)

    def test_an_incoming_change_to_a_file_outside_every_crate_lints_its_includer(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"shared/extra.in": EXTRA_LINT})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("shared/extra.in", output)
        self.assertEqual(linted, {"beta"}, output)

    def test_an_incoming_removal_of_a_source_another_crate_includes_lints_that_crate(self) -> None:
        # `beta` is not a reverse dependency of `alpha`, so the crate
        # selection alone lints `alpha` and `gamma`, which still compile.
        self.change_ours_and_lose_the_race()
        self.git(self.other, "pull", "-q", "--rebase")
        self.git(self.other, "rm", "-q", "crates/alpha/src/notes.rs")
        self.git(self.other, "commit", "-q", "-m", "drop the notes")
        self.git(self.other, "push", "-q", "--no-verify", "origin", "agents")
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertIn("notes.rs", output)
        self.assertIn("beta", linted, output)

    def test_an_incoming_file_no_crate_compiles_lints_nothing(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"docs/notes.md": "notes\n"})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("nothing to lint", output)

    def test_content_hidden_from_git_status_is_not_recorded(self) -> None:
        # An assume-unchanged file clippy reads differs from the tree: the
        # pass is of the file, not of the tree, and must not be reused. The
        # push changes only that non-Rust file, which a crate compiles.
        self.commit(self.us, {"crates/beta/src/body.in": NEEDLESS_RETURN}, "a lint")
        self.git(self.us, "update-index", "--assume-unchanged", "crates/beta/src/body.in")
        self.write(self.us, "crates/beta/src/body.in", CLEAN)
        status, output, linted = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertIn("cannot lock ref", output)
        self.assertEqual(linted, ALL, output)
        self.git(self.us, "update-index", "--no-assume-unchanged", "crates/beta/src/body.in")
        self.git(self.us, "checkout", "--", "crates/beta/src/body.in")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertNotIn("already passed", output)

    # -- a push of a new tree, by what it changes ---------------------------

    BODY = "pub fn value() -> i32 {\n    5\n}\n"

    def test_a_push_changing_only_a_file_a_crate_includes_lints_only_that_crate(self) -> None:
        # Not a `.rs` path: prek's `files` pattern once skipped the hook here.
        self.commit(self.us, {"crates/beta/src/body.in": self.BODY}, "body")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, {"beta"}, output)

    def test_a_lint_in_a_pushed_file_a_crate_includes_blocks(self) -> None:
        self.commit(self.us, {"crates/beta/src/body.in": NEEDLESS_RETURN}, "a lint")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertEqual(linted, {"beta"}, output)

    def test_a_lint_in_a_pushed_file_outside_every_crate_blocks(self) -> None:
        self.commit(self.us, {"shared/extra.in": EXTRA_LINT}, "a lint")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("shared/extra.in", output)
        self.assertEqual(linted, {"beta"}, output)

    def test_a_narrowed_push_does_not_lint_an_unrelated_crate(self) -> None:
        # A lint already on the remote, in a crate the push does not reach.
        self.other_pushes({"crates/gamma/src/lib.rs": GAMMA_LINT})
        self.git(self.us, "pull", "-q", "--rebase")
        self.commit(self.us, {"crates/beta/src/body.in": self.BODY}, "body")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, {"beta"}, output)
        self.assertNotRegex(output, LINT)

    def test_a_push_touching_a_rust_path_too_lints_the_whole_workspace(self) -> None:
        self.commit(
            self.us,
            {"crates/beta/src/body.in": self.BODY, "crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"},
            "both",
        )
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_a_narrowed_push_from_an_unrecorded_tip_is_not_recorded(self) -> None:
        self.commit(self.us, {"crates/beta/src/body.in": self.BODY}, "body")
        status, output, linted = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertEqual(linted, {"beta"}, output)
        self.assertIn("not recorded", output)
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertNotIn("already passed", output)
        self.assertEqual(linted, {"beta"}, output)

    def test_a_narrowed_push_from_a_recorded_tip_is_recorded(self) -> None:
        # Our first push passes the whole lint and lands: the remote tip's
        # tree is then a recorded pass.
        self.commit(self.us, {"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"}, "our change")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)
        self.git(self.us, "fetch", "-q", "origin")
        self.commit(self.us, {"crates/beta/src/body.in": self.BODY}, "body")
        status, output, linted = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertEqual(linted, {"beta"}, output)
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("already passed", output)

    def test_a_push_removing_only_a_source_another_crate_includes_blocks(self) -> None:
        # prek passes no deleted path to a hook, so a pattern on file names
        # alone never sees this push.
        self.git(self.us, "rm", "-q", "crates/alpha/src/notes.rs")
        self.git(self.us, "commit", "-q", "-m", "drop the notes")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertIn("notes.rs", output)
        self.assertIn("beta", linted, output)

    def test_a_push_changing_only_a_vendored_path_dependency_lints(self) -> None:
        # delta compiles vendor/schema through the [patch]. The push touches
        # a `.rs` path, so it lints the whole workspace.
        self.commit(self.us, {"vendor/schema/src/lib.rs": "pub fn value() -> i32 {\n    7\n}\n"}, "vendored fix")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_a_push_changing_only_a_crate_no_member_compiles_lints_nothing(self) -> None:
        self.commit(self.us, {"vendor/unused/src/lib.rs": NEEDLESS_RETURN}, "unused crate")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("nothing to lint", output)

    def test_a_push_changing_no_file_a_crate_compiles_lints_nothing(self) -> None:
        self.commit(self.us, {"docs/notes.md": "notes\n"}, "docs")
        # The working tree is not what is pushed; that does not matter when
        # the push itself changes nothing clippy reads.
        self.write(self.us, "crates/gamma/src/lib.rs", GAMMA_LINT)
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("nothing to lint", output)
        # Nothing was checked, so nothing is recorded as passed.
        cache = self.cache_dir()
        self.assertEqual(sorted(cache.iterdir()) if cache.exists() else [], [], output)

    def test_a_push_of_a_ref_other_than_head_is_not_read_as_reaching_nothing(self) -> None:
        # The pushed `beta` includes shared/extra.in; the checked-out one does
        # not, so the working tree's crates cannot say what the push reaches,
        # and the push must not be read as reaching nothing. (The hook lints
        # the working tree, so the lint itself shows only from a checkout of
        # the pushed commit.)
        self.git(self.us, "branch", "elsewhere", "origin/agents")
        self.commit(self.us, {"shared/extra.in": EXTRA_LINT}, "a lint")
        self.git(self.us, "checkout", "-q", "elsewhere")
        self.commit(self.us, {"crates/beta/src/lib.rs": 'include!("body.in");\n'}, "no extra")
        self.pushes += 1
        env = {**self.env, "CARGO_TARGET_DIR": str(self.tmp / f"target-{self.pushes}")}
        result = self.sh(self.us, "git", "push", "origin", "agents:refs/heads/agents", check=False, env=env)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertNotIn("nothing to lint", output)
        self.assertIn("are not the pushed commit's", output)
        self.assertEqual(set(CHECKING.findall(output)), ALL, output)

    def test_a_clippy_toml_above_the_crates_lints_the_crates_below_it(self) -> None:
        # Clippy reads the nearest clippy.toml at or above a crate's manifest.
        self.commit(self.us, {"crates/clippy.toml": "not-a-clippy-option = 1\n"}, "a broken configuration")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertIn("crates/clippy.toml", output)
        self.assertNotIn("nothing to lint", output)

    def test_a_change_to_a_file_a_crate_includes_through_a_symlink_lints_it(self) -> None:
        os.remove(self.us / "shared/extra.in")
        self.write(self.us, "shared/data/real.in", EXTRA)
        os.symlink("data/real.in", self.us / "shared/extra.in")
        self.git(self.us, "add", "-A")
        self.git(self.us, "commit", "-q", "-m", "a link")
        self.git(self.us, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/agents")
        self.commit(self.us, {"shared/data/real.in": EXTRA_LINT}, "a lint behind the link")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("beta", linted, output)

    def test_an_incoming_clippy_toml_lints_the_whole_workspace(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"clippy.toml": "too-many-arguments-threshold = 10\n"})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_an_incoming_change_to_the_hook_entry_lints_the_whole_workspace(self) -> None:
        self.change_ours_and_lose_the_race()
        config = yaml.safe_load((self.other / ".pre-commit-config.yaml").read_text())
        hook = config["repos"][0]["hooks"][0]
        hook["entry"] = hook["entry"].replace("bash -c '\n", "bash -c '\n# an edited entry\n", 1)
        self.assertIn("an edited entry", hook["entry"])
        # A beta change too, so a narrowed run would be visible as {beta}.
        self.other_pushes(
            {
                ".pre-commit-config.yaml": yaml.safe_dump(config, sort_keys=False),
                "crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n",
            }
        )
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_a_push_changing_only_a_hook_input_lints_the_whole_workspace(self) -> None:
        # The hook configuration and the scripts the entry runs are lint
        # inputs no crate compiles. Each push lands, so the next one starts
        # from a recorded pass and still lints everything.
        for relative in (
            ".pre-commit-config.yaml",
            "scripts/hooks/clippy-push-gate.py",
            "scripts/hooks/cargo_disk_guard.py",
            "scripts/hooks/clippy-scope.py",
            "scripts/check-cargo-subcommand-toolchain.sh",
            "dev-bin/cargo",
        ):
            with self.subTest(relative):
                text = (self.us / relative).read_text()
                self.commit(self.us, {relative: text + "\n# an edit\n"}, f"edit {relative}")
                status, output, linted = self.push()
                self.assertEqual(status, 0, output)
                self.assertNotIn("nothing to lint", output)
                self.assertIn(f"{relative}: the clippy hook's configuration or a script it runs -> whole workspace", output)
                self.assertEqual(linted, ALL, output)

    def commit_an_uninitialised_submodule_the_workspace_needs(self) -> None:
        """A `sub` gitlink the root manifest lists as a member, with no checkout behind it."""

        head = self.git(self.us, "rev-parse", "HEAD").stdout.strip()
        self.git(self.us, "update-index", "--add", "--cacheinfo", f"160000,{head},sub")
        (self.us / "sub").mkdir()
        self.commit(
            self.us, {"Cargo.toml": '[workspace]\nmembers = ["crates/*", "sub"]\nresolver = "2"\n'}, "add sub"
        )
        self.git(self.us, "push", "-q", "--no-verify", "origin", "HEAD:refs/heads/agents")

    def test_a_push_from_a_checkout_without_a_needed_submodule_names_the_fix(self) -> None:
        self.commit_an_uninitialised_submodule_the_workspace_needs()
        self.commit(self.us, {"docs/notes.md": "notes\n"}, "docs")
        status, output, _ = self.push()
        # Still the whole workspace, which cannot build without the submodule.
        self.assertNotEqual(status, 0, output)
        self.assertNotIn("nothing to lint", output)
        self.assertIn("-> whole workspace, not recorded", output)
        self.assertIn("clippy-push-gate: initialise the sub submodule: git submodule update --init sub", output)

    def test_another_metadata_failure_shows_cargos_first_error_line(self) -> None:
        self.commit(self.us, {"crates/beta/Cargo.toml": '[package]\nname = "beta"\nversion = \n'}, "broken")
        direct = self.sh(self.us, "cargo", "metadata", "--locked", "--no-deps", "--format-version", "1", check=False)
        self.assertNotEqual(direct.returncode, 0, direct.stdout)
        first = next(line for line in direct.stderr.splitlines() if line.startswith("error"))
        status, output, _ = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertIn(f"clippy-push-gate: cargo metadata failed: {first}", output)
        self.assertIn("-> whole workspace, not recorded", output)

    def test_an_incoming_submodule_bump_lints_the_whole_workspace(self) -> None:
        # The `platform/` crates are members whose sources sit behind a
        # gitlink: the diff shows the gitlink, never their `.rs` paths.
        self.change_ours_and_lose_the_race()
        self.git(self.other, "pull", "-q", "--rebase")
        head = self.git(self.other, "rev-parse", "HEAD").stdout.strip()
        self.git(self.other, "update-index", "--add", "--cacheinfo", f"160000,{head},sub")
        # An empty directory is an uninitialised submodule, which `add -A` keeps.
        (self.other / "sub").mkdir()
        self.commit(self.other, {"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"}, "bump sub")
        self.git(self.other, "push", "-q", "--no-verify", "origin", "agents")
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertIn("submodule changed", output)
        self.assertEqual(linted, ALL, output)

    def test_an_incoming_change_to_the_hook_config_lints_the_whole_workspace(self) -> None:
        # The merge path reads the incoming change too: one that touches only
        # the hook configuration reaches no crate, yet must not reuse the pass.
        self.change_ours_and_lose_the_race()
        config = (self.other / ".pre-commit-config.yaml").read_text()
        self.other_pushes({".pre-commit-config.yaml": config + "\n# an edit\n"})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertIn("clean merge", output)
        self.assertNotIn("nothing to lint", output)
        self.assertIn(".pre-commit-config.yaml: the clippy hook's configuration or a script it runs -> whole workspace", output)
        self.assertEqual(linted, ALL, output)

    def test_a_changed_rustflags_lints_the_whole_workspace(self) -> None:
        self.change_ours_and_lose_the_race()
        status, output, linted = self.push(extra_env={"RUSTFLAGS": "--cfg fixture_flag"})
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_a_corrupted_cache_lints_the_whole_workspace(self) -> None:
        self.change_ours_and_lose_the_race()
        entries = [p for p in self.cache_dir().iterdir() if p.is_file()]
        self.assertTrue(entries, "a passing run must have written the cache")
        for path in entries:
            path.write_bytes(b"\x00corrupt")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_a_failing_run_writes_no_cache(self) -> None:
        self.commit(self.us, {"crates/beta/src/lib.rs": NEEDLESS_RETURN}, "a lint")
        status, output, _ = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        # cargo stops at the first failing crate, so which others it reached
        # varies; the lint is found again rather than skipped.
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("beta", linted, output)
        self.assertNotIn("already passed", output)

    def test_ci_neither_reads_nor_writes_the_cache(self) -> None:
        self.change_ours_and_lose_the_race()
        status, output, linted = self.push(lose_race=True, extra_env={"GITHUB_ACTIONS": "true"})
        self.assertNotEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)
        before = sorted(p.name for p in self.cache_dir().iterdir())
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.rebase_onto_remote()
        status, output, linted = self.push(extra_env={"GITHUB_ACTIONS": "true"})
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)
        self.assertEqual(sorted(p.name for p in self.cache_dir().iterdir()), before)

    def test_a_run_outside_a_push_never_skips(self) -> None:
        # CI runs the hook with `prek run --all-files --hook-stage pre-push`;
        # so does a developer by hand.
        self.change_ours_and_lose_the_race()
        env = {**self.env, "CARGO_TARGET_DIR": str(self.tmp / "target-manual")}
        result = self.sh(
            self.us, self.prek, "run", "--all-files", "--hook-stage", "pre-push", "clippy-workspace",
            "--color", "never", check=False, env=env,
        )
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertEqual(set(CHECKING.findall(output)), ALL, output)


if __name__ == "__main__":
    unittest.main()
