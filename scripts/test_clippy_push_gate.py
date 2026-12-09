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
exactly the crates the gate asked clippy to lint, unless a test names a
shared one to show what a warm target directory re-checks. `RetryReachTests` push
the same way in a fixture shaped like the repository where it once defeated
the narrowing (a run-time `..` path, a dev-dependency chain), and
`DecisionReportTests` with the repository's own hook configuration, whose
report shows the gate's decision on a passing push too. `RemoteMovedTests`
pin the hook that fails, before the lint, a push the remote already moved
past.
`CompileTimeReaderTests` pin which `..` literals count as compile-time reads.
A push of a branch registered with the landing queue is not linted (rule 0):
the queue's push of the merged batch to `agents` is where the whole-workspace
lint runs. Every other push is.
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
import time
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
#: The gate's line naming the packages a change reaches, which it no longer
#: lints alone (issue #688: on a warm target directory a `-p` list rebuilds
#: the members outside it, and `--workspace` re-checks only what changed).
REACHES = re.compile(r"reaches \d+ package\(s\): ([\w, -]+?) -> whole workspace")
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
    "scripts/hooks/clippy-lint-args.sh",
    "scripts/check-cargo-subcommand-toolchain.sh",
    "dev-bin/cargo",
    # Rule 0 reads the landing-queue registry through it.
    "scripts/land_queue.py",
    # Rules 0 and 3 read the registry and the push's own change through it.
    "scripts/hooks/push_scope.py",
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


class CompileTimeReaderTests(unittest.TestCase):
    """Which `..` literals in a member's sources count as reads at compile time.

    A literal counts when it is an argument of a macro that may read a file,
    or of an attribute. One that only builds a path at run time does not: the
    repository's `Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")` once
    made 13 members, ah-cli among them, read every file under `crates/`, so
    every incoming Rust change selected them all (issue #688).
    """

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-push-gate-readers-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        patcher = mock.patch.dict(os.environ, scrubbed_git_env(), clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.gate = load_gate()
        self.scope = self.gate._load_scope()
        # The gate runs git in its own checkout; here that is the fixture.
        root_patch = mock.patch.object(self.gate, "ROOT", self.tmp)
        root_patch.start()
        self.addCleanup(root_patch.stop)
        from scripts.test_clippy_scope import fixture_metadata

        self.metadata = fixture_metadata(self.tmp, {"user": {"dir": "crates/user"}})
        self.packages = self.scope.packages_from_metadata(self.metadata)

    def reads(self, line: str) -> set[str]:
        """What `user` reads at compile time when its source holds ``line``."""

        source = self.tmp / "crates" / "user" / "src" / "lib.rs"
        source.parent.mkdir(parents=True, exist_ok=True)
        source.write_text(f"pub fn f() {{\n    {line}\n}}\n")
        git = ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"]
        subprocess.run([*git, "init", "-q"], cwd=self.tmp, check=True)
        subprocess.run([*git, "add", "-A"], cwd=self.tmp, check=True)
        subprocess.run([*git, "commit", "-q", "-m", "fixture"], cwd=self.tmp, check=True)
        tree = subprocess.run(
            ["git", "rev-parse", "HEAD^{tree}"], cwd=self.tmp, check=True, capture_output=True, text=True
        ).stdout.strip()
        readers = self.gate.compile_time_readers(self.tmp, self.metadata, self.packages, tree)
        return {target for reader in readers if reader.package == "user" for target in reader.targets}

    def test_a_path_built_at_run_time_next_to_env_is_not_a_read(self) -> None:
        self.assertEqual(self.reads('let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");'), set())

    def test_a_dotdot_in_a_printed_message_is_not_a_read(self) -> None:
        self.assertEqual(self.reads('println!("Test 2: \\".\\" and \\"..\\" resolve correctly");'), set())

    def test_a_dotdot_in_an_assertion_is_not_a_read(self) -> None:
        self.assertEqual(self.reads('assert_eq!(sanitize("../.."), "buffer");'), set())

    def test_a_dotdot_in_a_trailing_comment_is_not_a_read(self) -> None:
        self.assertEqual(self.reads('let x = 1; // include_str!("../../shared/x.txt")'), set())

    def test_an_include_through_concat_and_env_is_still_a_read(self) -> None:
        line = 'let _ = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../shared/x.txt"));'
        self.assertIn("crates/shared/x.txt", self.reads(line))

    def test_a_macro_not_known_to_only_format_is_still_a_read(self) -> None:
        self.assertIn("assets", self.reads('let _ = embed_dir!("../../../assets");'))

    def test_an_attribute_is_still_a_read(self) -> None:
        self.assertIn("web/dist", self.reads('#[folder = "../../../web/dist"] struct Assets;'))

    def test_an_include_split_over_lines_is_a_read(self) -> None:
        # rustfmt puts a long path on its own line; a line-by-line scan, which
        # wanted a macro on the literal's line, never saw these reads.
        self.assertIn("crates/shared/multi.txt", self.reads('let _ = include_str!(\n        "../../shared/multi.txt"\n    );'))
        line = 'let _ = include_str!(\n        concat!(env!("CARGO_MANIFEST_DIR"), "/../shared/y.json"));'
        self.assertIn("crates/shared/y.json", self.reads(line))

    def test_a_path_built_at_run_time_over_lines_is_not_a_read(self) -> None:
        self.assertEqual(self.reads('let root = Path::new(env!("CARGO_MANIFEST_DIR"))\n        .join("../..");'), set())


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


class PushGateFixture:
    """The real pre-push hook, through `git push`, in a seven-crate workspace.

    A mixin: each test class built on it adds its tests, and may change the
    seeded files (``seed_overrides``) and the hook configuration
    (``hook_config``).
    """

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-push-gate-e2e-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        home = self.tmp / "home"
        home.mkdir()
        env = scrubbed_git_env()
        for name in ("TMUX", "TMUX_PANE", "RUSTC_WORKSPACE_WRAPPER", "GITHUB_ACTIONS", "RUSTFLAGS", "AH_LANDING_STORE"):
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
            **self.seed_overrides(),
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

    def seed_overrides(self) -> dict[str, str]:
        """Seeded files that replace or add to the default fixture's."""

        return {}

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

    def push(
        self,
        *,
        lose_race: bool = False,
        extra_env: dict[str, str] | None = None,
        target: Path | None = None,
        args: tuple[str, ...] = ("origin", "HEAD:refs/heads/agents"),
        cwd: Path | None = None,
    ) -> tuple[int, str, set[str]]:
        """`git push` from our clone (or ``cwd``); returns its status, output and the crates clippy checked.

        Each push compiles into a fresh target directory unless ``target`` names one.
        """

        if lose_race:
            (self.remote / "reject-next").write_text("")
        self.pushes += 1
        target = target or self.tmp / f"target-{self.pushes}"
        env = {**self.env, "CARGO_TARGET_DIR": str(target), **(extra_env or {})}
        result = self.sh(cwd or self.us, "git", "push", *args, check=False, env=env)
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

    def assertReaches(self, output: str, packages: set[str]) -> None:
        """The gate read the change as reaching exactly ``packages``, and linted the whole workspace."""

        reached = REACHES.findall(output)
        self.assertEqual(len(reached), 1, output)
        self.assertEqual(set(reached[0].split(", ")), packages, output)

    def cache_dir(self) -> Path:
        common = self.git(self.us, "rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip()
        return Path(common) / "ah-clippy-push-gate"

    def register_with_the_queue(self, branch: str, state: str = "active") -> None:
        """A record store above our clone holding a registration of ``branch`` (rule 0)."""

        store = self.tmp / ".repro" / "records"
        entry = store / "landing" / "agent-harbor" / "branches" / f"{branch}.toml"
        entry.parent.mkdir(parents=True, exist_ok=True)
        if not (store / ".git").exists():
            self.git(store, "init", "-q", "-b", "latest")
        entry.write_text(
            f'schema = "agent-harbor.landing.branch.v1"\nrepo = "agent-harbor"\nbranch = "{branch}"\n'
            f'session = "host:window@manager"\ntarget = "agents"\nstate = "{state}"\n'
        )


class PushGateTests(PushGateFixture, unittest.TestCase):
    """The gate's rules, through `git push`, in the default fixture."""

    # -- the gate ----------------------------------------------------------

    def test_only_a_push_of_a_registered_branch_skips_the_lint(self) -> None:
        # Rule 0: a session pushes its registered branch with the changed-file
        # checks only; the landing queue's push of the merged batch to agents
        # runs the whole-workspace lint. Every other push stays gated.
        self.commit(self.us, {"crates/alpha/src/lib.rs": NEEDLESS_RETURN}, "a lint, pushed to a topic branch")
        status, output, linted = self.push(args=("origin", "HEAD:refs/heads/topic"))
        self.assertNotEqual(status, 0, output)  # unregistered: gated, and the lint blocks it
        self.assertIn("alpha", linted, output)
        self.register_with_the_queue("topic", state="closed")
        status, output, linted = self.push(args=("origin", "HEAD:refs/heads/topic"))
        self.assertNotEqual(status, 0, output)  # a closed registration is not one
        self.register_with_the_queue("topic")
        status, output, linted = self.push(args=("origin", "HEAD:refs/heads/topic"))
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("registered with the landing queue", output)
        # The push's decision report (report-<commit>.log) is not a pass.
        entries = [p for p in self.cache_dir().glob("*") if not p.name.startswith("report-")] if self.cache_dir().exists() else []
        self.assertEqual(entries, [], "nothing recorded")
        # The same commit pushed directly to agents is linted, and the lint blocks it.
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertIn("alpha", linted, output)  # cargo stops at alpha's error
        self.assertRegex(output, LINT)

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

    def test_a_rebase_onto_an_unrelated_change_reaches_only_that_crate_and_lints_the_workspace(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertReaches(output, {"beta"})
        self.assertEqual(linted, ALL, output)

    def warm_retry(self, update: str) -> set[str]:
        """The crates a whole-workspace retry re-checks in the target directory the lost lint left."""

        target = self.tmp / "target-warm"
        self.commit(self.us, {"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"}, "our change")
        status, output, linted = self.push(lose_race=True, target=target)
        self.assertNotEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        if update == "merge":
            self.git(self.us, "pull", "-q", "--no-rebase", "--no-edit")
        else:
            self.rebase_onto_remote()
        status, output, linted = self.push(target=target)
        self.assertEqual(status, 0, output)
        self.assertIn("clippy passed on the whole workspace", output)
        self.assertReaches(output, {"beta"})
        return linted

    def test_a_merge_retry_on_the_warm_target_directory_rechecks_only_the_incoming_crate(self) -> None:
        # Why the retry lints the whole workspace rather than a `-p` list:
        # cargo re-checks only the crates whose files changed on disk.
        self.assertEqual(self.warm_retry("merge"), {"beta"})

    def test_a_rebase_retry_on_the_warm_target_directory_rechecks_our_crates_too(self) -> None:
        # A rebase writes our changed files again, and cargo goes by their
        # modification time, so our crate and its dependents are re-checked.
        self.assertEqual(self.warm_retry("rebase"), {"alpha", "beta", "gamma"})

    def test_a_retry_pass_is_recorded_for_the_next_retry(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.rebase_onto_remote()
        status, output, linted = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertReaches(output, {"beta"})
        self.assertEqual(linted, ALL, output)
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
        self.assertReaches(output, {"beta"})

    def test_a_merge_of_an_unrelated_change_reaches_only_that_crate_and_lints_the_workspace(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.git(self.us, "pull", "-q", "--no-rebase", "--no-edit")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertReaches(output, {"beta"})
        self.assertEqual(linted, ALL, output)

    def test_a_lint_the_incoming_change_puts_in_a_dependent_crate_blocks(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/gamma/src/lib.rs": GAMMA_LINT})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("crates/gamma/src/lib.rs", output)
        self.assertIn("gamma", linted, output)
        self.assertReaches(output, {"gamma"})

    def test_an_incoming_change_to_our_crate_reaches_it_and_its_dependents(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/alpha/src/extra.rs": CLEAN, "crates/alpha/Cargo.toml": (
            '[package]\nname = "alpha"\nversion = "0.1.0"\nedition = "2021"\n\n[features]\nextra = []\n'
        )})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertReaches(output, {"alpha", "gamma"})
        self.assertEqual(linted, ALL, output)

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

    def test_an_incoming_change_to_a_file_a_crate_includes_reaches_that_crate(self) -> None:
        # Not a `.rs` path, so the commit-scoped selection alone sees nothing.
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/body.in": NEEDLESS_RETURN})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertReaches(output, {"beta"})

    def test_an_incoming_change_to_a_file_outside_every_crate_reaches_its_includer(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"shared/extra.in": EXTRA_LINT})
        self.rebase_onto_remote()
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("shared/extra.in", output)
        self.assertReaches(output, {"beta"})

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
        self.assertReaches(output, {"alpha", "beta", "gamma"})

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

    def test_a_push_changing_only_a_file_a_crate_includes_reaches_only_that_crate(self) -> None:
        # Not a `.rs` path: prek's `files` pattern once skipped the hook here.
        self.commit(self.us, {"crates/beta/src/body.in": self.BODY}, "body")
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertReaches(output, {"beta"})
        self.assertEqual(linted, ALL, output)

    def test_a_lint_in_a_pushed_file_a_crate_includes_blocks(self) -> None:
        self.commit(self.us, {"crates/beta/src/body.in": NEEDLESS_RETURN}, "a lint")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertReaches(output, {"beta"})

    def test_a_lint_in_a_pushed_file_outside_every_crate_blocks(self) -> None:
        self.commit(self.us, {"shared/extra.in": EXTRA_LINT}, "a lint")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertRegex(output, LINT)
        self.assertIn("shared/extra.in", output)
        self.assertReaches(output, {"beta"})

    def test_a_lint_already_on_the_remote_blocks_a_push_that_does_not_reach_it(self) -> None:
        # The cost of linting the whole workspace: a crate the push does not
        # reach is checked too, as on any push that touches a Rust path.
        self.other_pushes({"crates/gamma/src/lib.rs": GAMMA_LINT})
        self.git(self.us, "pull", "-q", "--rebase")
        self.commit(self.us, {"crates/beta/src/body.in": self.BODY}, "body")
        status, output, linted = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertReaches(output, {"beta"})
        self.assertRegex(output, LINT)
        self.assertIn("crates/gamma/src/lib.rs", output)

    def test_a_push_touching_a_rust_path_too_lints_the_whole_workspace(self) -> None:
        self.commit(
            self.us,
            {"crates/beta/src/body.in": self.BODY, "crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"},
            "both",
        )
        status, output, linted = self.push()
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

    def test_a_push_reaching_some_crates_is_recorded_whatever_the_remote_tip(self) -> None:
        # Its lint covers the whole tree, so the remote tip's tree need not
        # be a recorded pass.
        self.commit(self.us, {"crates/beta/src/body.in": self.BODY}, "body")
        status, output, linted = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertReaches(output, {"beta"})
        self.assertEqual(linted, ALL, output)
        self.assertNotIn("not recorded", output)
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
        # Nothing was checked, so nothing is recorded as passed (the push's
        # report, which this fixture has no hook to print, is not a pass).
        cache = self.cache_dir()
        self.assertEqual(sorted(cache.glob("*.json")) if cache.exists() else [], [], output)

    def test_a_push_carrying_only_merged_agents_changes_lints_nothing(self) -> None:
        # specs/Agents-Branch-Gates.md AGG-AREQ2: after a landing a branch
        # merges `origin/agents` (rule R2), so its next push's range holds
        # every change that landed meanwhile. Those were linted when they
        # landed; a push whose own change is docs lints nothing.
        self.git(self.us, "checkout", "-q", "-b", "topic")
        self.commit(self.us, {"docs/notes.md": "first\n"}, "docs")
        status, output, linted = self.push(args=("origin", "HEAD:refs/heads/topic"))
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.other_pushes({"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.git(self.us, "fetch", "-q", "origin")
        self.git(self.us, "merge", "-q", "--no-edit", "origin/agents")
        self.commit(self.us, {"docs/notes.md": "second\n"}, "more docs")
        status, output, linted = self.push(args=("origin", "HEAD:refs/heads/topic"))
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("nothing to lint", output)
        # Negative control: our own change to a crate after the merge is linted.
        self.commit(self.us, {"crates/beta/src/body.in": self.BODY}, "body")
        status, output, linted = self.push(args=("origin", "HEAD:refs/heads/topic"))
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, ALL, output)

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
        # A beta change too, so a run reaching only {beta} would say so.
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


#: The id of the pre-push hook that runs the gate's stale-submodule check.
STALE_HOOK_ID = "submodule-checkout-current"
STALE_FIX = "git submodule update --init platform"
OPT_IN_DOC = ROOT / "docs" / "contributors" / "how-to-fix-pre-commit-issues.md"


def documented_opt_in() -> str:
    """The `sh` block of the contributor docs that opts in to `submodule.recurse`."""

    blocks = re.findall(r"^```sh\n(.*?)^```$", OPT_IN_DOC.read_text(encoding="utf-8"), re.M | re.S)
    found = [block for block in blocks if "submodule.recurse true" in block]
    if len(found) != 1:
        raise AssertionError(f"exactly one `sh` block of {OPT_IN_DOC.name} is expected to opt in, found {len(found)}")
    return found[0]


def repository_hook(config_text: str, hook_id: str) -> dict:
    config = yaml.safe_load(config_text)
    hooks = [hook for repo in config["repos"] for hook in repo.get("hooks", []) if hook.get("id") == hook_id]
    if len(hooks) != 1:
        raise AssertionError(f"exactly one `{hook_id}` hook is expected, found {len(hooks)}")
    return hooks[0]


#: A member that builds a path at run time next to a macro, as dozens of the
#: repository's sources do: not a compile-time read of anything.
RUNTIME_PATH = (
    "pub fn repository() -> std::path::PathBuf {\n"
    '    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")\n'
    "}\n"
)


class RetryReachTests(PushGateFixture, unittest.TestCase):
    """A retry after a clean rebase or merge reaches only the incoming change, in the repository's shape.

    The default fixture lacks two things the repository has, and each made
    every retry lint about as much as the whole workspace (issue #688):
    `epsilon` builds a path at run time with a `..` literal next to `env!`,
    which was read as compiling every file under `crates/`, and `zeta`
    dev-depends on `beta` while `eta` depends on `zeta`, an edge the closure
    followed on to `eta`. An incoming change to `beta` selects `beta` and
    `zeta`, whose tests compile it; it selected four of the seven members,
    which the promotion share turns into the whole workspace. (The retry
    then lints the whole workspace anyway, which on the warm target
    directory re-checks only what the change reaches; what these pin is
    that the change is read as reaching only those.)
    """

    def seed_overrides(self) -> dict[str, str]:
        return {
            "crates/epsilon/src/lib.rs": RUNTIME_PATH,
            "crates/zeta/Cargo.toml": (
                '[package]\nname = "zeta"\nversion = "0.1.0"\nedition = "2021"\n\n'
                '[dev-dependencies]\nbeta = { path = "../beta" }\n'
            ),
            "crates/eta/Cargo.toml": (
                '[package]\nname = "eta"\nversion = "0.1.0"\nedition = "2021"\n\n'
                '[dependencies]\nzeta = { path = "../zeta" }\n'
            ),
        }

    INCOMING = {"crates/beta/src/body.in": "pub fn value() -> i32 {\n    3\n}\n"}

    def test_a_clean_rebase_retry_reaches_only_the_incoming_crate_and_its_test_users(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes(self.INCOMING)
        self.rebase_onto_remote()
        status, output, _ = self.push()
        self.assertEqual(status, 0, output)
        self.assertReaches(output, {"beta", "zeta"})

    def test_a_clean_merge_retry_reaches_only_the_incoming_crate_and_its_test_users(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes(self.INCOMING)
        self.git(self.us, "pull", "-q", "--no-rebase", "--no-edit")
        status, output, _ = self.push()
        self.assertEqual(status, 0, output)
        self.assertReaches(output, {"beta", "zeta"})

    def test_a_merge_retry_is_read_when_the_remote_moved_again_before_the_push(self) -> None:
        # The remote's new tip is not in our clone, so prek reports the base
        # of our oldest commit not yet pushed as the remote side, not the tip we
        # merged; the merge's own parent still is that tip.
        self.change_ours_and_lose_the_race()
        self.other_pushes(self.INCOMING)
        self.git(self.us, "pull", "-q", "--no-rebase", "--no-edit")
        self.other_pushes({"docs/notes.md": "Another session's notes.\n"})
        status, output, _ = self.push()
        self.assertNotEqual(status, 0, "the remote moved, so git rejects the push after the hook")
        self.assertReaches(output, {"beta", "zeta"})
        self.assertIn("clean merge of", output)


class DecisionReportTests(PushGateFixture, unittest.TestCase):
    """Every push shows what the gate decided, with the repository's own hook configuration.

    prek shows a hook's output only when the hook fails or is `verbose`, and
    `clippy-workspace` is not (a passing lint would print every crate cargo
    checked), so a push whose lint passed and that the remote then rejected
    showed no decision at all (issue #688). The `clippy-push-gate-report`
    hook, verbose, prints the decision and how long clippy took.
    """

    def hook_config(self) -> str:
        config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
        wanted = ("clippy-workspace", "clippy-push-gate-report")
        hooks = [hook for repo in config["repos"] for hook in repo.get("hooks", []) if hook.get("id") in wanted]
        self.assertEqual([hook["id"] for hook in hooks], list(wanted), "the report must run after the lint")
        return yaml.safe_dump({"repos": [{"repo": "local", "hooks": hooks}]}, sort_keys=False)

    def test_a_passing_lint_of_a_rejected_push_shows_the_decision_and_the_time(self) -> None:
        self.commit(self.us, {"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"}, "our change")
        status, output, _ = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertIn("-> whole workspace", output)
        self.assertRegex(output, r"clippy-push-gate: clippy passed on the whole workspace in \d+ s")

    def test_a_retry_shows_why_and_what_the_change_reaches(self) -> None:
        self.change_ours_and_lose_the_race()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.rebase_onto_remote()
        status, output, _ = self.push()
        self.assertEqual(status, 0, output)
        self.assertIn("is the clean merge of", output)
        self.assertReaches(output, {"beta"})
        self.assertRegex(output, r"clippy-push-gate: clippy passed on the whole workspace in \d+ s")

    def test_a_skipped_retry_shows_why(self) -> None:
        self.change_ours_and_lose_the_race()
        status, output, _ = self.push()
        self.assertEqual(status, 0, output)
        self.assertIn("already passed with these lint inputs", output)

    def change_ours_and_lose_the_race(self) -> None:
        # The repository's `clippy-workspace` is not verbose, so a passing
        # lint names no crate here; that it ran is in the report.
        self.commit(self.us, {"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"}, "our change")
        status, output, _ = self.push(lose_race=True)
        self.assertNotEqual(status, 0, output)
        self.assertIn("cannot lock ref", output)


#: The pre-push hook that fails a push the remote has already moved past.
REMOTE_TIP_HOOK_ID = "remote-tip-current"


class RemoteMovedTests(PushGateFixture, unittest.TestCase):
    """A push the remote will reject fails in seconds, before the lint, with the repository's hooks.

    git runs the pre-push hook before it sends anything, also when the remote
    branch moved since our fetch; the lint then ran to completion and the
    remote rejected the push anyway (issue #688, attempt 1). The
    `remote-tip-current` hook reads the remote's tip and fails the push when
    it is not the one git read, and its `fail_fast` stops the hooks after it.
    """

    def hook_config(self) -> str:
        config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
        hooks = [hook for repo in config["repos"] for hook in repo.get("hooks", [])]
        pre_push = [hook["id"] for hook in hooks if "pre-push" in hook.get("stages", config.get("default_stages", []))]
        self.assertEqual(pre_push[0], REMOTE_TIP_HOOK_ID, "it must run before every other pre-push hook")
        wanted = (REMOTE_TIP_HOOK_ID, "clippy-workspace", "clippy-push-gate-report")
        hooks = [hook for hook in hooks if hook.get("id") in wanted]
        self.assertEqual([hook["id"] for hook in hooks], list(wanted))
        self.assertIs(hooks[0].get("fail_fast"), True)
        return yaml.safe_dump({"repos": [{"repo": "local", "hooks": hooks}]}, sort_keys=False)

    def commit_ours(self) -> None:
        self.commit(self.us, {"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    2\n}\n"}, "our change")

    def assertNotLinted(self, output: str) -> None:
        self.assertFalse((self.tmp / f"target-{self.pushes}").exists(), output)

    # -- the record store rule 0 reads (land_queue.find_store) -----------------

    def outside_worktree(self, branch: str) -> Path:
        """A `git worktree add` of our clone on ``branch``, in a directory with no record store above it."""

        outside = Path(tempfile.mkdtemp(prefix="clippy-push-gate-worktree-"))
        self.addCleanup(shutil.rmtree, outside, ignore_errors=True)
        worktree = outside / "wt"
        self.git(self.us, "worktree", "add", "-q", "-b", branch, str(worktree))
        self.addCleanup(self.git, self.us, "worktree", "prune")
        return worktree

    def test_a_push_with_no_record_store_stops_before_the_lint_and_says_how_to_name_it(self) -> None:
        # Seen from hub-perf-fanout: a worktree with no .repro/records above it
        # read no registration, and its push linted the whole workspace.
        self.commit(self.us, {"crates/alpha/src/lib.rs": NEEDLESS_RETURN}, "a lint, pushed to a topic branch")
        status, output, linted = self.push(args=("origin", "HEAD:refs/heads/topic"))
        self.assertNotEqual(status, 0, output)
        self.assertIn("No record store (.repro/records)", output)
        self.assertIn("AH_LANDING_STORE=none", output)
        self.assertEqual(linted, set(), output)
        status, output, linted = self.push(
            args=("origin", "HEAD:refs/heads/topic"), extra_env={"AH_LANDING_STORE": str(self.tmp / "nowhere")}
        )
        self.assertNotEqual(status, 0, output)
        self.assertIn("is not a checkout of the record store", output)
        self.assertEqual(linted, set(), output)
        # agents is linted with or without a store, so its push is not stopped.
        status, output, linted = self.push()
        self.assertNotIn("No record store", output)
        self.assertIn("alpha", linted, output)

    def test_a_linked_worktree_finds_the_store_above_its_main_checkout(self) -> None:
        self.register_with_the_queue("topic")
        worktree = self.outside_worktree("topic")
        self.commit(worktree, {"crates/alpha/src/lib.rs": NEEDLESS_RETURN}, "a lint, pushed from a worktree")
        status, output, linted = self.push(args=("origin", "HEAD:refs/heads/topic"), cwd=worktree)
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("registered with the landing queue", output)

    def test_the_store_can_be_named_for_a_checkout_with_none_above_it(self) -> None:
        self.register_with_the_queue("topic")
        store = self.tmp / ".repro" / "records"
        moved = self.tmp / "store-elsewhere"
        store.rename(moved)
        self.commit(self.us, {"crates/alpha/src/lib.rs": NEEDLESS_RETURN}, "a lint, pushed to a topic branch")
        status, output, linted = self.push(
            args=("origin", "HEAD:refs/heads/topic"), extra_env={"AH_LANDING_STORE": str(moved)}
        )
        self.assertEqual(status, 0, output)
        self.assertEqual(linted, set(), output)
        self.assertIn("registered with the landing queue", output)
        self.assertNotIn("clippy passed", output)

    def test_a_push_the_remote_moved_past_since_the_fetch_fails_before_the_lint(self) -> None:
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.commit_ours()
        remote_tip = self.git(self.other, "rev-parse", "HEAD").stdout.strip()
        status, output, _ = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertIn(f"refs/heads/agents is at {remote_tip[:12]}", output)
        self.assertIn("git fetch", output)
        self.assertNotLinted(output)

    def test_after_fetching_and_rebasing_the_push_lints_and_lands(self) -> None:
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.commit_ours()
        self.assertNotEqual(self.push()[0], 0)
        self.rebase_onto_remote()
        status, output, _ = self.push()
        self.assertEqual(status, 0, output)
        self.assertIn("clippy passed", output)

    def test_a_remote_that_moves_after_git_read_it_fails_the_check(self) -> None:
        # git read the old tip (prek's PRE_COMMIT_FROM_REF), then another
        # push landed; the remote refuses ours ("cannot lock ref"). The new
        # tip is in our clone, as a fetch by a sibling workspace sharing the
        # object store leaves it.
        old_tip = self.git(self.us, "rev-parse", "HEAD").stdout.strip()
        self.commit_ours()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.git(self.us, "fetch", "-q", "origin")
        status, output = self.check(PRE_COMMIT_FROM_REF=old_tip)
        self.assertEqual(status, 1, output)
        self.assertIn("since git read it", output)
        status, output = self.check(PRE_COMMIT_FROM_REF=self.git(self.us, "rev-parse", "origin/agents").stdout.strip())
        self.assertEqual(status, 0, output)

    def check(self, **environ: str) -> tuple[int, str]:
        """The hook's check alone, with prek's pre-push variables for a push of HEAD to `agents`."""

        env = {
            **self.env,
            "PRE_COMMIT_TO_REF": self.git(self.us, "rev-parse", "HEAD").stdout.strip(),
            "PRE_COMMIT_REMOTE_NAME": "origin",
            "PRE_COMMIT_REMOTE_URL": str(self.remote),
            "PRE_COMMIT_REMOTE_BRANCH": "refs/heads/agents",
            **environ,
        }
        gate = self.us / "scripts" / "hooks" / "clippy-push-gate.py"
        result = self.sh(self.us, sys.executable, str(gate), "remote-tip", check=False, env=env)
        return result.returncode, result.stdout + result.stderr

    def test_a_tip_fetched_only_by_the_check_for_it_still_fails(self) -> None:
        # In a partial clone, prek's `git cat-file -e <tip>` fetches the tip
        # from the promisor remote (the workspace's repro-pool) and reports
        # it as PRE_COMMIT_FROM_REF, yet git saw it missing and rejects the
        # push. Here a fetch into another ref stands in for that, by path:
        # a fetch from `origin` would move origin/agents too.
        self.commit_ours()
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.git(self.us, "fetch", "-q", str(self.remote), "agents:refs/pool/agents")
        tip = self.git(self.us, "rev-parse", "refs/pool/agents").stdout.strip()
        status, output = self.check(PRE_COMMIT_FROM_REF=tip)
        self.assertEqual(status, 1, output)
        self.assertIn(f"is at {tip[:12]}, a commit this clone had not fetched", output)

    # -- the landing queue's hold (agents-landing-queue.md §3.9) ---------------

    def hold(self, started: float, expires: float, instance: str = "gate-host") -> str:
        """Puts a landing-queue hold on the remote, as the queue does, and returns its ref."""

        ref = f"refs/landing/hold/{instance}/{int(started)}-{int(expires)}"
        self.git(self.remote, "update-ref", ref, "refs/heads/agents")
        return ref

    def test_a_live_hold_fails_a_direct_push_to_agents_before_the_lint(self) -> None:
        now = time.time()
        self.hold(now - 60, now + 120)
        self.commit_ours()
        status, output, _ = self.push()
        self.assertNotEqual(status, 0, output)
        self.assertIn("the landing queue is landing on agents; retry in 29 min", output)
        self.assertNotLinted(output)

    def test_an_expired_hold_or_one_past_its_cap_does_not_stop_a_push(self) -> None:
        now = time.time()
        self.hold(now - 600, now - 300, instance="dead")  # no heartbeat for 5 min: the queue died
        self.hold(now - 31 * 60, now + 120, instance="capped")  # renewed, but past 30 min
        self.commit_ours()
        status, output, _ = self.push()
        self.assertEqual(status, 0, output)
        self.assertIn("clippy passed", output)

    def test_a_hold_stops_only_pushes_to_agents_and_never_its_holder(self) -> None:
        now = time.time()
        self.hold(now - 60, now + 120, instance="gate-host")
        self.commit_ours()
        status, output, _ = self.push(extra_env={"AH_LANDING_HOLD_INSTANCE": "gate-host"})
        self.assertEqual(status, 0, output)
        self.assertIn("clippy passed", output)
        self.commit(self.us, {"crates/alpha/src/lib.rs": "pub fn value() -> i32 {\n    5\n}\n"}, "more")
        status, output, _ = self.push(
            args=("origin", "HEAD:refs/heads/topic"), extra_env={"AH_LANDING_STORE": "none"}
        )
        self.assertEqual(status, 0, output)

    def test_an_unreachable_remote_does_not_fail_the_push(self) -> None:
        self.commit_ours()
        status, output = self.check(PRE_COMMIT_REMOTE_URL=str(self.tmp / "missing.git"))
        self.assertEqual(status, 0, output)
        self.assertIn("cannot read", output)

    def test_a_fast_forward_push_and_a_new_branch_go_through(self) -> None:
        self.commit_ours()
        status, output, _ = self.push()
        self.assertEqual(status, 0, output)
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        status, output, _ = self.push(args=("origin", "HEAD:refs/heads/topic"))
        self.assertEqual(status, 0, output)

    def test_a_force_push_over_a_tip_we_pushed_goes_through(self) -> None:
        unregistered = {"AH_LANDING_STORE": "none"}  # this clone has no record store
        self.commit_ours()
        self.assertEqual(self.push(args=("origin", "HEAD:refs/heads/topic"), extra_env=unregistered)[0], 0)
        self.git(self.us, "commit", "-q", "--amend", "-m", "our change, reworded")
        status, output, _ = self.push(args=("--force", "origin", "HEAD:refs/heads/topic"), extra_env=unregistered)
        self.assertEqual(status, 0, output)

    def test_a_deliberate_force_push_over_an_unfetched_tip_skips_the_check_by_name(self) -> None:
        self.other_pushes({"crates/beta/src/lib.rs": "pub fn value() -> i32 {\n    3\n}\n"})
        self.commit_ours()
        status, output, _ = self.push(args=("--force", "origin", "HEAD:refs/heads/agents"))
        self.assertNotEqual(status, 0, output)
        self.assertIn(f"SKIP={REMOTE_TIP_HOOK_ID}", output)
        status, output, _ = self.push(
            args=("--force", "origin", "HEAD:refs/heads/agents"), extra_env={"SKIP": REMOTE_TIP_HOOK_ID}
        )
        self.assertEqual(status, 0, output)


class StalePlatformCheckoutTests(unittest.TestCase):
    """A rebase that moves the `platform` pin, then a push, through the real hooks.

    `git rebase` and `git pull --rebase` leave a submodule's checkout where it
    was unless `submodule.recurse` is set, so after a rebase onto a commit that
    moves the pin the working tree differs from HEAD at `platform`. The
    clippy gate then lints the whole workspace against the old sources and
    records nothing; prek shows a passing hook's output only on failure, so
    the gate's own lines say so to nobody. The repository's
    `submodule-checkout-current` hook (verbose, so prek prints it on a pass)
    says it, and names the command; the push still goes through.

    No cargo is involved: the fixture's `.pre-commit-config.yaml` holds only
    that hook, and the gate's plan is run directly.
    """

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-push-gate-submodule-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        home = self.tmp / "home"
        home.mkdir()
        global_config = self.tmp / "gitconfig"
        # Submodules are cloned from local paths, which git refuses by default.
        global_config.write_text('[protocol "file"]\n\tallow = always\n', encoding="utf-8")
        env = scrubbed_git_env()
        env.pop("GITHUB_ACTIONS", None)
        env.update(
            {
                "HOME": str(home),
                "XDG_CACHE_HOME": str(home / ".cache"),
                "NO_COLOR": "1",
                "GIT_CONFIG_GLOBAL": str(global_config),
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

        # The platform repository and the superproject's remote.
        self.platform_remote = self.tmp / "platform.git"
        self.git(self.tmp, "init", "-q", "--bare", "-b", "main", str(self.platform_remote))
        self.platform_dev = self.tmp / "platform-dev"
        self.git(self.tmp, "clone", "-q", str(self.platform_remote), str(self.platform_dev))
        self.write(self.platform_dev, "README", "platform one\n")
        self.git(self.platform_dev, "add", "-A")
        self.git(self.platform_dev, "commit", "-q", "-m", "platform one")
        self.git(self.platform_dev, "push", "-q", "origin", "HEAD:refs/heads/main")

        self.remote = self.tmp / "remote.git"
        self.git(self.tmp, "init", "-q", "--bare", "-b", "agents", str(self.remote))
        seed = self.tmp / "seed"
        self.git(self.tmp, "init", "-q", "-b", "agents", str(seed))
        # The repository's hook as it is configured. A checkout without it
        # (the tests' red run) gets a hook that does nothing, so its pushes
        # still go through and the missing warning is what fails.
        config_text = (ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8")
        if f"id: {STALE_HOOK_ID}\n" in config_text:
            hooks = [repository_hook(config_text, STALE_HOOK_ID)]
        else:
            hooks = [{"id": "nothing", "name": "nothing", "entry": "true", "language": "system",
                      "always_run": True, "pass_filenames": False, "stages": ["pre-push"]}]
        self.write(seed, ".pre-commit-config.yaml", yaml.safe_dump({"repos": [{"repo": "local", "hooks": hooks}]}, sort_keys=False))
        for relative in HOOK_SCRIPTS:
            if (ROOT / relative).exists():
                (seed / relative).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / relative, seed / relative)
        self.write(seed, "notes.txt", "one\n")
        self.git(seed, "submodule", "add", "-q", str(self.platform_remote), "platform")
        self.git(seed, "add", "-A")
        self.git(seed, "commit", "-q", "-m", "fixture")
        self.git(seed, "push", "-q", "--no-verify", str(self.remote), "agents")

        self.us = self.clone("us")
        self.sh(self.us, self.prek, "install", "--hook-type", "pre-push")
        self.other = self.clone("other")

    # -- helpers -----------------------------------------------------------

    @staticmethod
    def write(repo: Path, relative: str, text: str) -> None:
        path = repo / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def sh(self, cwd: Path, *argv: str, check: bool = True, env: dict[str, str] | None = None):
        result = subprocess.run(list(argv), cwd=cwd, env=env or self.env, capture_output=True, text=True, timeout=300)
        if check and result.returncode != 0:
            self.fail(f"{argv} failed ({result.returncode}):\n{result.stdout}\n{result.stderr}")
        return result

    def git(self, cwd: Path, *args: str, check: bool = True):
        return self.sh(cwd, "git", *args, check=check)

    def clone(self, name: str) -> Path:
        path = self.tmp / name
        self.git(self.tmp, "clone", "-q", "-b", "agents", str(self.remote), str(path))
        self.git(path, "submodule", "update", "-q", "--init", "platform")
        return path

    def head(self, repo: Path) -> str:
        return self.git(repo, "rev-parse", "HEAD").stdout.strip()

    def other_moves_the_pin(self) -> str:
        """Platform gets a new commit and another session pushes a pin to it; returns it."""

        self.write(self.platform_dev, "README", "platform two\n")
        self.git(self.platform_dev, "commit", "-q", "-am", "platform two")
        self.git(self.platform_dev, "push", "-q", "origin", "HEAD:refs/heads/main")
        new_pin = self.head(self.platform_dev)
        platform = self.other / "platform"
        self.git(platform, "fetch", "-q", "origin")
        self.git(platform, "checkout", "-q", new_pin)
        self.git(self.other, "add", "platform")
        self.git(self.other, "commit", "-q", "-m", "move the platform pin")
        self.git(self.other, "push", "-q", "--no-verify", "origin", "agents")
        return new_pin

    def our_change_rebased_onto_the_new_pin(self) -> tuple[str, str]:
        """Our commit, then `git pull --rebase` onto the moved pin; returns (old, new) pins."""

        old_pin = self.head(self.us / "platform")
        new_pin = self.other_moves_the_pin()
        self.write(self.us, "notes.txt", "ours\n")
        self.git(self.us, "commit", "-q", "-am", "our change")
        self.git(self.us, "pull", "-q", "--rebase", "origin", "agents")
        return old_pin, new_pin

    def push(self) -> tuple[int, str]:
        result = self.sh(self.us, "git", "push", "origin", "HEAD:refs/heads/agents", check=False)
        return result.returncode, result.stdout + result.stderr

    def plan(self) -> subprocess.CompletedProcess[str]:
        env = {**self.env, "PRE_COMMIT_FROM_REF": "origin/agents", "PRE_COMMIT_TO_REF": "HEAD"}
        return self.sh(
            self.us, sys.executable, "scripts/hooks/clippy-push-gate.py", "plan", "--", "workspace", env=env
        )

    # -- tests ---------------------------------------------------------------

    def test_the_repository_runs_the_check_on_every_push_and_shows_its_output(self) -> None:
        hook = repository_hook((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"), STALE_HOOK_ID)
        self.assertIn("scripts/hooks/clippy-push-gate.py", hook["entry"])
        self.assertEqual(hook.get("stages"), ["pre-push"])
        self.assertTrue(hook.get("always_run"))
        # prek prints a passing hook's output only when the hook is verbose.
        self.assertTrue(hook.get("verbose"))

    def test_control_a_rebase_leaves_platform_at_the_old_pin(self) -> None:
        old_pin, new_pin = self.our_change_rebased_onto_the_new_pin()
        self.assertNotEqual(old_pin, new_pin)
        self.assertEqual(self.head(self.us / "platform"), old_pin)
        self.assertEqual(self.git(self.us, "rev-parse", "HEAD:platform").stdout.strip(), new_pin)
        self.assertEqual(self.git(self.us, "status", "--porcelain").stdout, " M platform\n")

    def test_the_push_warns_visibly_and_still_goes_through(self) -> None:
        old_pin, new_pin = self.our_change_rebased_onto_the_new_pin()
        status, output = self.push()
        self.assertEqual(status, 0, output)
        self.assertIn("WARNING", output)
        self.assertIn(STALE_FIX, output)
        self.assertIn(f"platform is checked out at {old_pin[:12]}", output)
        self.assertIn(f"HEAD pins {new_pin[:12]}", output)
        self.assertEqual(self.git(self.remote, "rev-parse", "agents").stdout.strip(), self.head(self.us))

    def test_the_named_command_clears_the_warning(self) -> None:
        self.our_change_rebased_onto_the_new_pin()
        self.git(self.us, *STALE_FIX.split()[1:])
        self.assertEqual(self.git(self.us, "status", "--porcelain").stdout, "")
        status, output = self.push()
        self.assertEqual(status, 0, output)
        self.assertNotIn(STALE_FIX, output)
        self.assertNotIn("WARNING", output)

    def opt_in(self, *, earlier_push_section: bool = False, cwd: Path | None = None) -> None:
        """The opt-in docs/contributors/how-to-fix-pre-commit-issues.md gives, run as written.

        The installer sets neither key (scripts/test_install_git_hooks.py,
        `SubmoduleRecurseConfigTests`). With `earlier_push_section`, the
        repository's `.git/config` already has a `[push]` section, where a
        plain `git config push.recurseSubmodules no` would land: ahead of the
        new `[submodule]` section, so git would read submodule.recurse last.
        It runs under `sh -eu`, as a script that copies it would: a step that
        stops it after `submodule.recurse` leaves every push pushing
        `platform`. ``cwd`` is where it runs (the checkout by default).
        """

        if earlier_push_section:
            self.git(self.us, "config", "--local", "push.followTags", "false")
        self.sh(cwd or self.us, "sh", "-euc", documented_opt_in())
        # git reads both keys, and the later one decides the push.
        order = self.git(self.us, "config", "--get-regexp", r"^(submodule\.recurse|push\.recursesubmodules)$").stdout
        self.assertEqual(order.splitlines()[-1:], ["push.recursesubmodules no"], order)

    def pushes_an_unpushed_platform_pin(self) -> tuple[int, str, bool]:
        """Pin a platform commit its remote lacks and push; returns (status, output, platform remote moved)."""

        platform = self.us / "platform"
        self.git(platform, "commit", "-q", "--allow-empty", "-m", "not for the platform remote")
        self.git(self.us, "add", "platform")
        self.git(self.us, "commit", "-q", "-m", "pin an unpushed platform commit")
        before = self.git(self.platform_remote, "for-each-ref").stdout
        status, output = self.push()
        return status, output, self.git(self.platform_remote, "for-each-ref").stdout != before

    def test_with_the_opt_in_the_rebase_moves_platform_and_nothing_warns(self) -> None:
        self.opt_in()
        _, new_pin = self.our_change_rebased_onto_the_new_pin()
        self.assertEqual(self.head(self.us / "platform"), new_pin)
        self.assertEqual(self.git(self.us, "status", "--porcelain").stdout, "")
        status, output = self.push()
        self.assertEqual(status, 0, output)
        self.assertNotIn("WARNING", output)

    def test_with_the_opt_in_a_push_does_not_push_platform(self) -> None:
        # submodule.recurse alone makes `git push` push the commits the pin
        # needs, from platform's detached HEAD to its remote's branch.
        self.opt_in()
        status, output, moved = self.pushes_an_unpushed_platform_pin()
        self.assertEqual(status, 0, output)
        self.assertNotIn("Pushing submodule", output)
        self.assertFalse(moved, output)

    def test_with_the_opt_in_and_an_earlier_push_section_a_push_does_not_push_platform(self) -> None:
        self.opt_in(earlier_push_section=True)
        status, output, moved = self.pushes_an_unpushed_platform_pin()
        self.assertEqual(status, 0, output)
        self.assertNotIn("Pushing submodule", output)
        self.assertFalse(moved, output)

    def test_the_opt_in_from_a_linked_worktree_subdirectory_keeps_the_push(self) -> None:
        # The repository's local configuration is the one its linked
        # worktrees share; the opt-in has to write that one from anywhere.
        worktree = self.tmp / "linked"
        self.git(self.us, "worktree", "add", "-q", "-b", "linked", str(worktree))
        (worktree / "sub").mkdir()
        self.opt_in(earlier_push_section=True, cwd=worktree / "sub")
        self.assertEqual(self.git(self.us, "config", "--local", "--get", "submodule.recurse").stdout.strip(), "true")
        status, output, moved = self.pushes_an_unpushed_platform_pin()
        self.assertEqual(status, 0, output)
        self.assertNotIn("Pushing submodule", output)
        self.assertFalse(moved, output)

    def test_control_two_plain_settings_after_a_push_section_recurse_the_push(self) -> None:
        # Why the documented opt-in does not simply run `git config` twice:
        # push.recurseSubmodules goes into the existing [push] section, the new
        # [submodule] section follows it, and git reads submodule.recurse last.
        # Setting push.recurseSubmodules=no ahead of a later opt-in, as an
        # installer could, ends the same way.
        self.git(self.us, "config", "--local", "push.followTags", "false")
        self.git(self.us, "config", "--local", "push.recurseSubmodules", "no")
        self.git(self.us, "config", "--local", "submodule.recurse", "true")
        status, output, moved = self.pushes_an_unpushed_platform_pin()
        self.assertTrue(status != 0 or moved or "Pushing submodule" in output, output)
        self.assertIn("platform", output)

    def test_an_uninitialised_submodule_is_not_reported_as_stale(self) -> None:
        # A fresh clone that never ran `git submodule update --init` has an
        # empty `platform` directory: absent, not at the wrong commit, and
        # nothing the push lints reads from it.
        fresh = self.tmp / "fresh"
        self.git(self.tmp, "clone", "-q", "-b", "agents", str(self.remote), str(fresh))
        self.sh(fresh, self.prek, "install", "--hook-type", "pre-push")
        self.other_moves_the_pin()
        self.write(fresh, "notes.txt", "fresh\n")
        self.git(fresh, "commit", "-q", "-am", "a change from a fresh clone")
        self.git(fresh, "pull", "-q", "--rebase", "origin", "agents")
        self.assertEqual(list((fresh / "platform").iterdir()), [])
        result = self.sh(fresh, "git", "push", "origin", "HEAD:refs/heads/agents", check=False)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertIn("Passed", output)
        self.assertNotIn("WARNING", output)
        self.assertNotIn(STALE_FIX, output)

    def test_a_repository_without_submodules_or_commits_gets_no_warning(self) -> None:
        bare = self.tmp / "plain"
        self.git(self.tmp, "init", "-q", "-b", "agents", str(bare))
        for relative in HOOK_SCRIPTS:
            (bare / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, bare / relative)
        check = [sys.executable, "scripts/hooks/clippy-push-gate.py", "warn-stale-submodules"]
        # An unborn HEAD, then a commit with no gitlink and no .gitmodules.
        for _ in range(2):
            result = self.sh(bare, *check)
            self.assertEqual((result.stdout, result.stderr), ("", ""))
            self.git(bare, "add", "-A")
            self.git(bare, "commit", "-q", "--allow-empty", "-m", "no submodules")

    def test_an_ordinary_edit_is_not_reported_as_a_stale_submodule(self) -> None:
        self.write(self.us, "notes.txt", "committed\n")
        self.git(self.us, "commit", "-q", "-am", "our change")
        self.write(self.us, "notes.txt", "edited, not committed\n")
        status, output = self.push()
        self.assertEqual(status, 0, output)
        self.assertNotIn("WARNING", output)
        self.assertNotIn(STALE_FIX, output)

    def test_the_gate_names_the_stale_submodule_and_keeps_its_plan(self) -> None:
        old_pin, new_pin = self.our_change_rebased_onto_the_new_pin()
        result = self.plan()
        # The plan is what it was: the whole workspace, not recorded.
        self.assertEqual(result.stdout.strip(), "- --workspace", result.stderr)
        self.assertIn(f"platform is checked out at {old_pin[:12]}", result.stderr)
        self.assertIn(STALE_FIX, result.stderr)
        self.assertIn("the working tree differs from HEAD -> whole workspace, not recorded", result.stderr)


if __name__ == "__main__":
    unittest.main()
