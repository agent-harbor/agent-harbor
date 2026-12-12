#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Decide what the pre-push `clippy-workspace` hook lints, from past passes.

The pre-push gate lints the whole workspace, which takes up to half an hour on
a loaded host. On a busy branch another session often lands a push while the
gate runs; the remote then rejects ours, the session merges or rebases onto
the new tip, and the retry used to lint the whole workspace again although the
tree it had checked passed and only the incoming change was new. This script
remembers passing runs, uses them to skip what needs no lint, and says what a
push reaches:

1. A push of a tree that already passed with the same lint inputs (``key``)
   lints nothing.
2. A push whose tree is exactly the clean merge of a commit that passed with
   the remote tip being pushed to, or with a parent of the pushed commit
   (``git merge-tree --write-tree <passed> <remote>`` yields
   ``HEAD^{tree}``), which covers a merge and a rebase that needed no hand
   edits, also when the remote moved again after the fetch (prek then
   reports an older base as the remote tip), lints nothing when the
   difference from the passed tree reaches no package, and otherwise the
   whole workspace, after naming the packages it reaches: those it touches
   plus their reverse dependencies, the commit-scoped selection of
   scripts/hooks/clippy-scope.py, with its whole-workspace fallbacks,
   applied to that difference, widened by the packages that compile a
   changed non-Rust file (see ``compile_time_readers``), which that
   selection, made for ``.rs`` and ``Cargo.toml`` paths, never sees.
   Linting those packages alone (``-p`` each) was slower (issue #688): with
   ``--no-deps``, cargo builds the members outside the list as plain
   dependencies, with features unified over the list, which the whole
   workspace runs never left in the target directory. A retry reaching 35
   members took 1233 s and 1960 s that way on a warm target directory, where
   ``--workspace`` re-checked the same 35 in 582 s. ``--workspace`` re-checks
   the crates whose files changed on disk: after a merge, those the incoming
   change reaches; after a rebase, which writes our changed files again,
   ours and their dependents too.
3. Anything else lints the whole workspace, unless the push changes no file
   a workspace member compiles: the difference between the remote tip prek
   reports (``PRE_COMMIT_FROM_REF``) and the pushed commit, read the same way
   as the incoming change in 2, selects nothing. Such a push lints nothing
   and records nothing, since no lint ran. This is decided before anything
   else (whatever the working tree holds), because the hook runs on every
   push (``always_run``): the ``files`` pattern it once had saw only ``.rs``
   and Cargo paths, so a push that changed only a file a crate compiles
   (``include_str!``, a build script's input) or only deleted a source was
   never linted. A push whose change does reach a member lints the whole
   workspace, naming the members it reaches. A change to the hook
   configuration or to a script the hook entry runs (``HOOK_INPUTS``)
   selects the whole workspace wherever a change is read (here and in 2):
   no crate compiles those files, yet they decide what clippy checks and
   how.

When ``cargo metadata`` fails, the plan is the whole workspace, unrecorded,
and the gate prints one line saying what to do: the command that checks out
the submodule cargo could not read (``git submodule update --init
platform``), or cargo's first error line.

0. A push of a branch registered with the landing queue (an active entry
   in the record store's ``landing/agent-harbor/branches/``) lints nothing.
   The queue lands it on ``agents`` with its own push of the merged batch,
   and that push runs the whole-workspace lint once (scripts/land_queue.py,
   metacraft-dev-guidelines ``policies/agents-landing-queue.md`` §1). Every
   other push is gated as below: a direct push to ``agents``, and a push of
   any unregistered branch. Without a readable store nothing is registered,
   so the push is gated (fail closed). The store is the one above the
   checkout, or above its main checkout for a linked worktree, or the one
   ``$AH_LANDING_STORE`` names. When there is none, a push of a branch other
   than ``agents`` stops before the lint (``remote-tip``) and says how to
   name it, rather than lint the whole workspace in silence;
   ``AH_LANDING_STORE=none`` declares the branch unregistered and lints it.

Only a push skips: the hook outside ``git push`` (CI runs it with
``prek run --all-files --hook-stage pre-push``) always lints the whole
workspace, and in CI (``GITHUB_ACTIONS`` set; the dev shell exports ``CI=1``
on every host, so ``CI`` cannot tell) nothing is read or written.

The pushed tree is the one clippy checks only when ``HEAD`` is the pushed
commit and the working tree is clean, with no assume-unchanged or
skip-worktree index entry hiding a difference (the hook lints the working
tree, not the pushed commit); otherwise the whole workspace is linted and nothing is
recorded.

The commonest way to get there is a rebase or pull that moves the
``platform`` pin: without ``submodule.recurse`` (an opt-in, see
docs/contributors/how-to-fix-pre-commit-issues.md) git moves the gitlink but
leaves the checkout at the old commit, so clippy reads the old platform
sources. The plan
names each such submodule and ``git submodule update --init <path>``. prek
hides a passing hook's output, so the ``submodule-checkout-current`` pre-push
hook, which is verbose, runs ``warn-stale-submodules`` to print the same
warning on every push that has it; it never fails the push.

The key holds every lint input that is not in the tree: the platform, the
hook entry's text and arguments, the features and excluded packages, the
identity of rustc, cargo, cargo-clippy and clippy-driver (resolved path and
version output), the ``CARGO_*``/``RUST*`` environment, the Nix store paths on
``PATH`` (the dev shell's tools, which build scripts may run), the cargo
configuration files outside the checkout, and the blobs of the scripts the
hook runs that the crate selection does not treat as global. The tree itself
covers everything else, and on the merge path the selection reads any change
to a global input (root ``Cargo.toml``, ``clippy.toml``, ``rust-toolchain``,
...) as the whole workspace.

The cache lives in the repository's common git directory
(``$(git rev-parse --git-common-dir)/ah-clippy-push-gate``), shared by every
worktree: an entry is addressed by its full key plus tree, with the checkout
path normalised out, so a pass recorded in one worktree is equally valid in
another, and the reviewer's or a sibling worktree's pass lets this one's
retry skip. Entries are written whole to a temporary file and renamed into place,
so concurrent writers never expose a partial entry. An entry that does not
parse, whose digest or file name does not match its content, or whose key or
format differs is a miss; so is an unreadable directory. Nothing but a
successful lint writes an entry. An entry older than ``MAX_AGE_SECONDS``
(by the time it records) is a miss and is pruned, and at most
``MAX_ENTRIES`` are kept, the oldest dropped first.

A push the remote has moved past is refused before any of this: the
`remote-tip-current` hook, the first pre-push hook, runs ``remote-tip``
(see ``remote_moved``).

Usage, from the hook entries::

    clippy-push-gate.py remote-tip
    clippy-push-gate.py plan [--features=F] [--exclude P ...] -- MODE [ARGS...]
    clippy-push-gate.py record --token TOKEN [--features=F] [--exclude P ...] -- MODE [ARGS...]
    clippy-push-gate.py outcome --status S --seconds T -- CARGO_PACKAGE_ARGS...
    clippy-push-gate.py report
    clippy-push-gate.py warn-stale-submodules

``plan`` prints one line: ``skip``, or a record token (``-`` when the run must
not be recorded) followed by the cargo package arguments. ``record`` stores a
pass after clippy succeeded. Neither ever fails the hook by itself: a plan
that cannot be computed lints the whole workspace, unrecorded, and a record
that cannot be written is reported and dropped. ``outcome`` says how the
clippy run ended and how long it took. Every line the gate prints during a
push also goes to the push's report, which ``report`` (the verbose
`clippy-push-gate-report` hook) prints and removes, since prek hides the
output of a passing `clippy-workspace` (see ``_start_report``).
``warn-stale-submodules`` prints the stale-submodule warning, or nothing, and
always exits 0. ``remote-tip`` exits 1, saying why, when the push will be
rejected because the remote branch moved, and 0 otherwise.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import platform
import posixpath
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]

#: Bumped whenever the entry layout or the meaning of a key field changes, so
#: entries written by an older gate are misses.
FORMAT = 1
#: The cache keeps the most recent entries only, per repository (the cache
#: is shared by its worktrees).
MAX_ENTRIES = 200
#: A pass older than this is not reused: the inputs the key cannot see (a
#: dependency's sources in a cache, the host) are trusted for a bounded time.
MAX_AGE_SECONDS = 14 * 24 * 3600
#: Clock skew tolerated for an entry stored "in the future".
_FUTURE_SLACK_SECONDS = 3600
#: How many passes with the current key are tried as the base of a merge.
MAX_CANDIDATES = 16
CACHE_DIR_NAME = "ah-clippy-push-gate"
#: Always gated, registered or not: the queue's own push lands here (rule 0),
#: and the other protected branches no registration may name
#: (land_queue.PROTECTED_BRANCHES and PROTECTED_PREFIXES, #506).
GATED_DESTINATIONS = frozenset(f"refs/heads/{b}" for b in ("agents", "dev", "main", "master", "stable", "live"))
GATED_PREFIXES = ("refs/heads/release/",)


def gated(destination: str) -> bool:
    """Whether a push to ``destination`` is gated whatever the record store says (#506)."""

    folded = "refs/heads/" + destination.removeprefix("refs/heads/").lower()  # Dev is dev on a case-folding remote
    return folded in GATED_DESTINATIONS or folded.startswith(GATED_PREFIXES)


def _land_queue():
    """scripts/land_queue.py, loaded from this checkout (it is not a package)."""

    spec = importlib.util.spec_from_file_location("land_queue", ROOT / "scripts" / "land_queue.py")
    land_queue = importlib.util.module_from_spec(spec)
    sys.modules.setdefault("land_queue", land_queue)  # its dataclasses resolve their module
    spec.loader.exec_module(land_queue)
    return land_queue


def store_missing() -> str | None:
    """Why a push must stop before the lint because no record store says what is registered, or None.

    A checkout with no record store above it (a ``git worktree add`` outside
    the workspace, a fresh clone) sees no registration, so rule 0 would lint
    the whole workspace for a push the queue gates anyway, and say nothing of
    why. Pushes to ``agents`` are linted either way and are not stopped, nor is
    a deletion, nor CI. ``$AH_LANDING_STORE`` names the store, or ``none``.
    """

    destination = os.environ.get("PRE_COMMIT_REMOTE_BRANCH", "")
    pushed = os.environ.get("PRE_COMMIT_TO_REF", "")
    if (
        os.environ.get("GITHUB_ACTIONS")
        or not destination.startswith("refs/heads/")
        or gated(destination)
        or not pushed
        or _ZERO_OID.match(pushed)
    ):
        return None
    return _land_queue().missing_store(Path.cwd())


_PUSH_SCOPE = None


def _push_scope():
    """scripts/hooks/push_scope.py, which reads what a push changes on its own; loaded once."""

    global _PUSH_SCOPE
    if _PUSH_SCOPE is None:
        # No `__pycache__/` beside it: the working tree would read as dirty
        # (see _load_scope).
        sys.dont_write_bytecode = True
        spec = importlib.util.spec_from_file_location("push_scope", ROOT / "scripts" / "hooks" / "push_scope.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        _PUSH_SCOPE = module
    return _PUSH_SCOPE


def registered_with_the_queue(destination: str) -> bool:
    """Whether ``destination`` (``refs/heads/<branch>``) is an active landing-queue registration.

    Read from the workspace's local record-store checkout, without a fetch: a
    session registers its branch through that checkout. Anything unreadable
    (no store, no scripts/land_queue.py, a malformed entry) answers False, so
    the push is gated. The reading is push_scope.py's, shared with the
    `sandbox-crates-musl` hook.
    """

    try:
        return _push_scope().registered_with_the_queue(destination)
    except Exception:  # noqa: BLE001 - any failure means "not registered": gate the push
        return False

#: Tree paths the hook runs that the crate selection does not count as global.
#: Their blobs are part of the key, so a change to one (in the pushed tree or
#: in the incoming change) never reuses a pass.
HOOK_SCRIPTS = (
    "scripts/hooks/clippy-push-gate.py",
    "scripts/hooks/cargo_disk_guard.py",
    # The clippy arguments and the dep-info workaround the entry sources.
    "scripts/hooks/clippy-lint-args.sh",
    "scripts/check-cargo-subcommand-toolchain.sh",
    "dev-bin/cargo",
    # Rule 0 reads the landing-queue registry through it, so it decides
    # which pushes are linted at all.
    "scripts/land_queue.py",
    # Rule 3 reads the push's own change through it, and rule 0 the registry.
    "scripts/hooks/push_scope.py",
)
#: Lint inputs that no crate compiles: the hook configuration (the entry, its
#: arguments, features and excluded crates) and every script the entry runs
#: (``HOOK_SCRIPTS`` and the selector, scripts/hooks/clippy-scope.py, which
#: is also one of its own global paths, so is not in the key). A change to
#: one lints the whole workspace, since the crate selection would read it as
#: reaching no crate. scripts/test_clippy_push_gate.py derives the scripts
#: from the entry and checks that each is here or global.
HOOK_INPUTS = (".pre-commit-config.yaml", "scripts/hooks/clippy-scope.py", *HOOK_SCRIPTS)
#: The selection reason a changed ``HOOK_INPUTS`` path gets, after the path.
HOOK_INPUT_REASON = "the clippy hook's configuration or a script it runs -> whole workspace"

#: ``CARGO_*``/``RUST*`` variables that cannot change a lint result: output
#: locations and parallelism, terminal and logging, network and credentials
#: (whose values must not be stored either).
_IGNORED_ENV = re.compile(
    r"^(?:CARGO_TARGET_DIR|CARGO_BUILD_TARGET_DIR|CARGO_BUILD_JOBS|CARGO_INCREMENTAL|CARGO_MAKEFLAGS"
    r"|CARGO_TERM_.*|CARGO_LOG.*|CARGO_HTTP_.*|CARGO_NET_.*|CARGO_REGISTRIES_.*|CARGO_REGISTRY_.*"
    r"|RUST_LOG.*|RUST_BACKTRACE|RUST_LIB_BACKTRACE)$"
)
_KEY_ENV = re.compile(r"^(?:CARGO_|RUST)")
_HEX = re.compile(r"^[0-9a-f]{40}(?:[0-9a-f]{24})?$")


#: This push's report, which every ``_log`` line is copied to (see ``_start_report``).
_REPORT: Path | None = None
#: A report the `clippy-push-gate-report` hook never printed (an interrupted
#: push) is removed after this long.
_REPORT_MAX_AGE_SECONDS = 24 * 3600


def _log(message: str) -> None:
    line = f"clippy-push-gate: {message}"
    print(line, file=sys.stderr)
    if _REPORT is not None:
        try:
            with _REPORT.open("a", encoding="utf-8") as stream:
                stream.write(line + "\n")
        except OSError:
            pass


def _report_path() -> Path | None:
    """Where this push's report lives: in the cache directory, named by the pushed commit."""

    pushed = os.environ.get("PRE_COMMIT_TO_REF")
    commit = _commit(pushed) if pushed else None
    return None if commit is None else cache_directory() / f"report-{commit}.log"


def _start_report(fresh: bool) -> None:
    """Copy what ``_log`` says from here on into this push's report.

    prek shows a hook's output only when it fails or is `verbose`, and the
    `clippy-workspace` hook is neither on a passing push (a verbose one would
    print every crate cargo checks), so a push whose lint passed and that the
    remote then rejected showed no decision (issue #688). The verbose
    `clippy-push-gate-report` hook, which runs after it, prints the report
    (``print_report``). ``plan`` starts it ``fresh``; the later actions of the
    same push add to it. Nothing outside a push, and nothing in CI, has one.
    """

    global _REPORT
    if os.environ.get("GITHUB_ACTIONS"):
        return
    try:
        path = _report_path()
        if path is None:
            return
        path.parent.mkdir(parents=True, exist_ok=True)
        if fresh:
            path.write_text("", encoding="utf-8")
        elif not path.exists():
            return
    except (OSError, subprocess.CalledProcessError):
        return
    _REPORT = path


def print_report() -> None:
    """The `clippy-push-gate-report` hook: print this push's report, then remove it."""

    path = _report_path()
    if path is not None and path.exists():
        print(path.read_text(encoding="utf-8"), end="")
        path.unlink(missing_ok=True)
    now = time.time()
    for stale in cache_directory().glob("report-*.log"):
        try:
            if now - stale.stat().st_mtime > _REPORT_MAX_AGE_SECONDS:
                stale.unlink(missing_ok=True)
        except OSError:
            continue


def outcome(status: int, seconds: int, scope_args: list[str]) -> None:
    """Say how the clippy run of a push ended and how long it took."""

    what = "the whole workspace" if "--workspace" in scope_args else f"{scope_args.count('-p')} package(s)"
    if status == 0:
        _log(f"clippy passed on {what} in {seconds} s")
    else:
        _log(f"clippy failed (exit {status}) on {what} after {seconds} s")


def _git(*args: str, check: bool = True) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, check=check)


def _git_out(*args: str) -> str:
    return _git(*args).stdout.decode("utf-8", "surrogateescape").strip()


def _digest(text: str | bytes) -> str:
    data = text.encode("utf-8", "surrogateescape") if isinstance(text, str) else text
    return hashlib.sha256(data).hexdigest()


def _canonical(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"))


# -- the cache ----------------------------------------------------------------


class CacheError(Exception):
    """An entry that cannot be trusted."""


@dataclass(frozen=True)
class Entry:
    tree: str
    commit: str
    path: Path


class Cache:
    """Passing runs, one file per (key, tree)."""

    def __init__(self, directory: Path) -> None:
        self.directory = directory

    @staticmethod
    def name(key: dict[str, Any], tree: str) -> str:
        return _digest(_canonical({"key": key, "tree": tree})) + ".json"

    def _read(self, path: Path, key: dict[str, Any]) -> Entry:
        try:
            data = json.loads(path.read_bytes().decode("utf-8"))
        except (OSError, UnicodeDecodeError, ValueError) as error:
            raise CacheError(f"{path.name}: unreadable ({error})") from error
        if not isinstance(data, dict) or data.get("format") != FORMAT:
            raise CacheError(f"{path.name}: unknown format")
        body = {k: v for k, v in data.items() if k != "digest"}
        if data.get("digest") != _digest(_canonical(body)):
            raise CacheError(f"{path.name}: digest does not match its content")
        tree, commit = data.get("tree"), data.get("commit")
        if not (isinstance(tree, str) and _HEX.match(tree) and isinstance(commit, str) and _HEX.match(commit)):
            raise CacheError(f"{path.name}: malformed tree or commit")
        if data.get("key") != key:
            raise CacheError(f"{path.name}: recorded with other lint inputs")
        stored = data.get("stored")
        if not isinstance(stored, int) or isinstance(stored, bool):
            raise CacheError(f"{path.name}: no storage time")
        age = time.time() - stored
        if age > MAX_AGE_SECONDS or age < -_FUTURE_SLACK_SECONDS:
            raise CacheError(f"{path.name}: expired (stored {int(age) // 86400} days ago)")
        if path.name != self.name(key, tree):
            raise CacheError(f"{path.name}: file name does not match its content")
        return Entry(tree, commit, path)

    def lookup(self, key: dict[str, Any], tree: str) -> Entry | None:
        path = self.directory / self.name(key, tree)
        try:
            entry = self._read(path, key)
        except CacheError as error:
            if path.exists():
                _log(f"ignoring cache entry {error}")
            return None
        return entry if entry.tree == tree else None

    def candidates(self, key: dict[str, Any]) -> list[Entry]:
        """Passes recorded with ``key``, newest first."""

        try:
            paths = [p for p in self.directory.iterdir() if p.suffix == ".json"]
            paths.sort(key=lambda p: p.stat().st_mtime, reverse=True)
        except OSError:
            return []
        found = []
        for path in paths:
            try:
                found.append(self._read(path, key))
            except CacheError:
                continue
            if len(found) >= MAX_CANDIDATES:
                break
        return found

    def store(self, key: dict[str, Any], tree: str, commit: str) -> None:
        self.directory.mkdir(parents=True, exist_ok=True)
        body = {"format": FORMAT, "key": key, "tree": tree, "commit": commit, "stored": int(time.time())}
        data = {**body, "digest": _digest(_canonical(body))}
        handle, temporary = tempfile.mkstemp(dir=self.directory, prefix=".tmp-", suffix=".part")
        try:
            with os.fdopen(handle, "w", encoding="utf-8") as stream:
                stream.write(json.dumps(data, sort_keys=True, indent=1))
            os.replace(temporary, self.directory / self.name(key, tree))
        except BaseException:
            Path(temporary).unlink(missing_ok=True)
            raise
        self._prune()

    def _prune(self) -> None:
        try:
            paths = sorted(
                (p for p in self.directory.iterdir() if p.suffix in (".json", ".part")),
                key=lambda p: p.stat().st_mtime,
                reverse=True,
            )
        except OSError:
            return
        now = time.time()
        stale_parts = [p for p in paths if p.suffix == ".part" and now - p.stat().st_mtime > 3600]
        entries = [p for p in paths if p.suffix == ".json"]
        expired = [p for p in entries[:MAX_ENTRIES] if self._expired(p, now)]
        for path in entries[MAX_ENTRIES:] + expired + stale_parts:
            path.unlink(missing_ok=True)

    @staticmethod
    def _expired(path: Path, now: float) -> bool:
        """Whether the entry at ``path`` records a storage time past the expiry.

        Read from the content, not the mtime, which a copy or a checkout tool
        can refresh. An entry that cannot be read is left to the reader, which
        ignores it, and to the cap.
        """

        try:
            stored = json.loads(path.read_bytes().decode("utf-8")).get("stored")
        except (OSError, UnicodeDecodeError, ValueError, AttributeError):
            return False
        return isinstance(stored, int) and now - stored > MAX_AGE_SECONDS


def cache_directory() -> Path:
    common = _git_out("rev-parse", "--path-format=absolute", "--git-common-dir")
    return Path(common) / CACHE_DIR_NAME


# -- the key ------------------------------------------------------------------


def _normalise(value: str) -> str:
    """Drop the checkout's own path, so worktrees of one repository share entries."""

    return value.replace(str(ROOT), "<checkout>")


def _tool(name: str, *args: str) -> dict[str, str]:
    path = shutil.which(name)
    if path is None:
        return {"path": "<absent>"}
    output = subprocess.run([path, *args], cwd=ROOT, capture_output=True, check=False)
    return {
        "path": _normalise(os.path.realpath(path)),
        "version": output.stdout.decode("utf-8", "replace") + f"exit {output.returncode}",
    }


def _cargo_configs_outside_checkout() -> dict[str, str]:
    """Cargo reads configuration from every parent directory and CARGO_HOME."""

    found: dict[str, str] = {}
    directories = list(ROOT.parents)
    cargo_home = os.environ.get("CARGO_HOME")
    homes = [Path(cargo_home)] if cargo_home else [Path.home() / ".cargo"]
    candidates = [d / ".cargo" / n for d in directories for n in ("config", "config.toml")]
    candidates += [h / n for h in homes for n in ("config", "config.toml")]
    for path in candidates:
        try:
            found[str(path)] = _digest(path.read_bytes())
        except FileNotFoundError:
            continue
        except OSError as error:
            raise RuntimeError(f"cannot read {path}: {error}") from error
    return found


def _tree_blob(tree: str, path: str) -> str:
    result = _git("rev-parse", "--verify", "--quiet", f"{tree}:{path}", check=False)
    return result.stdout.decode().strip() if result.returncode == 0 else "<absent>"


def lint_key(tree: str, mode_args: list[str], features: str, excludes: list[str]) -> dict[str, Any]:
    entry = os.environ.get("CLIPPY_HOOK_ENTRY")
    if not entry:
        raise RuntimeError("CLIPPY_HOOK_ENTRY (the hook entry's text) is not set")
    env = {
        name: _digest(_normalise(value))
        for name, value in sorted(os.environ.items())
        if _KEY_ENV.match(name) and not _IGNORED_ENV.match(name)
    }
    store_paths = [p for p in os.environ.get("PATH", "").split(os.pathsep) if p.startswith("/nix/store/")]
    return {
        "platform": f"{platform.system()} {platform.machine()}",
        "hook": {"entry": _digest(entry), "args": mode_args, "features": features, "excluded": excludes},
        "tools": {
            "rustc": _tool("rustc", "-vV"),
            "cargo": _tool("cargo", "-vV"),
            "cargo-clippy": _tool("cargo-clippy", "--version"),
            "clippy-driver": _tool("clippy-driver", "-vV"),
        },
        "env": env,
        "path_store_entries": _digest("\n".join(store_paths)),
        "cargo_config": _cargo_configs_outside_checkout(),
        "scripts": {path: _tree_blob(tree, path) for path in HOOK_SCRIPTS},
    }


# -- the plan -----------------------------------------------------------------


_SCOPE: Any = None


def _load_scope():
    """scripts/hooks/clippy-scope.py, loaded once, so its exception types stay the same objects."""

    global _SCOPE
    if _SCOPE is not None:
        return _SCOPE
    # A `__pycache__/` beside the selector would make the working tree read as
    # dirty to `record`, in a checkout that does not ignore it.
    sys.dont_write_bytecode = True
    path = ROOT / "scripts" / "hooks" / "clippy-scope.py"
    spec = importlib.util.spec_from_file_location("clippy_scope", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    _SCOPE = module
    return module


def _workspace_args(excludes: list[str]) -> str:
    return " ".join(["--workspace", *[f"--exclude {name}" for name in excludes]])


def _clean_working_tree() -> bool:
    status = _git("status", "--porcelain=v1", "-z", "--untracked-files=normal", "--ignore-submodules=none")
    if status.stdout != b"":
        return False
    # `git status` does not compare an assume-unchanged (lower-case tag) or a
    # skip-worktree (`S`) entry with its file, so clippy may read content the
    # tree does not hold.
    for record in _git("ls-files", "-v", "-z").stdout.split(b"\0"):
        if record and (record[:1].islower() or record[:1] == b"S"):
            return False
    return True


@dataclass(frozen=True)
class StaleSubmodule:
    path: str
    pinned: str
    checked_out: str


def stale_submodules() -> list[StaleSubmodule]:
    """Every submodule checked out at a commit other than the one HEAD pins.

    `git rebase` and `git pull --rebase` move the gitlink but not the
    checkout unless `submodule.recurse` is set, so after a rebase onto a
    commit that moves the `platform` pin the working tree differs from HEAD
    there: clippy then reads the old platform sources, and the gate lints
    the whole workspace and records nothing. A submodule that is not checked
    out (no `.git`) is not stale, only absent.
    """

    if _commit("HEAD") is None:
        return []
    # The superproject's repository variables (GIT_DIR and the rest, which git
    # exports to a hook) must not reach a command run in the submodule, as
    # git-submodule itself clears them.
    local = set(_git_out("rev-parse", "--local-env-vars").split())
    env = {name: value for name, value in os.environ.items() if name not in local}
    stale = []
    for record in _git("ls-tree", "-r", "-z", "--full-tree", "HEAD").stdout.decode("utf-8", "surrogateescape").split("\0"):
        if not record.startswith("160000 "):
            continue
        meta, _, path = record.partition("\t")
        pinned = meta.split()[2]
        checkout = ROOT / path
        if not (checkout / ".git").exists():
            continue
        result = subprocess.run(
            ["git", "-C", str(checkout), "rev-parse", "--verify", "--quiet", "HEAD"], env=env, capture_output=True, check=False
        )
        checked_out = result.stdout.decode().strip()
        if result.returncode == 0 and checked_out != pinned:
            stale.append(StaleSubmodule(path, pinned, checked_out))
    return stale


def stale_submodule_lines(stale: list[StaleSubmodule]) -> list[str]:
    """What to tell the user about ``stale``: what differs, what it costs, the command."""

    lines = [f"{s.path} is checked out at {s.checked_out[:12]}, but HEAD pins {s.pinned[:12]}" for s in stale]
    lines.append(
        "a rebase or pull moves a submodule's pin but not its checkout unless submodule.recurse is set; "
        "clippy lints the checked-out sources, not the pushed ones, and with the working tree differing "
        "from HEAD it lints the whole workspace and records no pass"
    )
    lines.append(f"to check out what HEAD pins: git submodule update --init {' '.join(s.path for s in stale)}")
    # The opt-in that makes rebase and pull do it is documented with its costs
    # (it also makes `git reset --hard` discard edits inside a submodule), so
    # the warning points there rather than naming the setting as the fix.
    lines.append(
        "to make rebase and pull move submodule checkouts themselves, see \"Opting in to `submodule.recurse`\" in "
        "docs/contributors/how-to-fix-pre-commit-issues.md"
    )
    return lines


def warn_stale_submodules() -> None:
    """The `submodule-checkout-current` pre-push hook: warn, never fail.

    prek prints a passing hook's output only when the hook is `verbose`, so
    this runs as a hook of its own, verbose, rather than inside the clippy
    entry, whose output (cargo's included) a passing push hides.
    """

    stale = stale_submodules()
    if not stale:
        return
    print("clippy-push-gate: WARNING: the push is not linted against the submodules it pins")
    for line in stale_submodule_lines(stale):
        print(f"clippy-push-gate: {line}")


def _commit(ref: str) -> str | None:
    result = _git("rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}", check=False)
    return result.stdout.decode().strip() if result.returncode == 0 else None


def _merged_tree(base: str, remote: str) -> str | None:
    """The tree of a conflict-free merge of ``base`` and ``remote``, or None."""

    result = _git("merge-tree", "--write-tree", "--no-messages", base, remote, check=False)
    if result.returncode != 0:
        return None
    lines = result.stdout.decode().split("\n")
    return lines[0].strip() or None


#: A gitlink's mode in a raw diff: a submodule, whose sources the tree does not hold.
_GITLINK = "160000"


def _changed_paths(old_tree: str, new_tree: str) -> tuple[list[str], list[str]]:
    """The paths that differ between two trees, and which of them are submodules."""

    output = _git("diff-tree", "-r", "-z", "--raw", "--no-renames", old_tree, new_tree).stdout
    fields = output.decode("utf-8", "surrogateescape").split("\0")
    paths: list[str] = []
    gitlinks: list[str] = []
    # Raw records are `:<old mode> <new mode> <old sha> <new sha> <status>` NUL `<path>` NUL.
    for header, path in zip(fields[0::2], fields[1::2]):
        if not header.startswith(":"):
            continue
        old_mode, new_mode = header[1:].split(" ")[:2]
        paths.append(path)
        if _GITLINK in (old_mode, new_mode):
            gitlinks.append(path)
    return paths, gitlinks


def _blob_text(tree: str, path: str) -> str | None:
    result = _git("cat-file", "blob", f"{tree}:{path}", check=False)
    if result.returncode != 0:
        return None
    try:
        return result.stdout.decode("utf-8")
    except UnicodeDecodeError:
        return None


#: A string literal holding a parent-directory step: the only way a member's
#: compile-time read (``include_str!``, ``#[folder = ...]``, a build script)
#: reaches a file outside its own directories by a literal path.
_PARENT_LITERAL = re.compile(r'"([^"\\\n]*\.\.[/\\][^"\\\n]*|[^"\\\n]*[/\\]\.\.)"')
_ANY_LITERAL = re.compile(r'"([^"\\\n]+)"')
#: Macros that never read a file. A literal that only these enclose is not a
#: compile-time read: `Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")`
#: builds a path at run time, and once made 13 members, ah-cli among them,
#: read every file under `crates/` (issue #688). Any other macro may read one
#: (`include_str!`, `sqlx::migrate!`, a crate's own embedding macro), so a
#: literal inside one counts, also through these
#: (`include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../x"))`).
_NON_READING_MACROS = frozenset(
    {
        "env", "option_env", "concat", "stringify", "line", "column", "file", "module_path",
        "format", "format_args", "print", "println", "eprint", "eprintln", "write", "writeln", "dbg",
        "panic", "assert", "assert_eq", "assert_ne", "debug_assert", "debug_assert_eq", "debug_assert_ne",
        "unreachable", "todo", "unimplemented", "matches", "vec", "cfg",
        "trace", "debug", "info", "warn", "error", "anyhow", "bail", "ensure", "json",
    }
)
#: The tokens of a Rust source that matter for finding compile-time reads:
#: comments and literals (skipped, or the literal kept), and the brackets
#: that open a macro call, an attribute or neither, and close one. Each match
#: first skips, without backtracking, the words and other characters that
#: are none of those (a word stops the skip when a `!` and a bracket, or a
#: raw string's quote, follows it), so that only those tokens reach Python.
_SOURCE_TOKEN = re.compile(
    r"""
    (?:
        [A-Za-z0-9_]++(?!\s*!\s*[(\[{]|\#*")
        | [^A-Za-z0-9_"'/(\[{)\]}\#]++
        | /(?![/*])
        | \#(?!!?\s*\[)
        | '(?!\\|[^'\\\n]')
    )*+
    (?:
        (?P<comment>//[^\n]*|/\*.*?\*/)
        | b?r(?P<hashes>\#*)"(?P<raw>.*?)"(?P=hashes)
        | b?"(?P<string>(?:\\.|[^"\\])*)"
        | '(?:\\[^']+|[^'\\\n])'
        | (?P<macro>[A-Za-z_][A-Za-z0-9_]*)\s*!\s*[(\[{]
        | (?P<attribute>\#!?\s*\[)
        | (?P<open>[(\[{])
        | (?P<close>[)\]}])
    )
    """,
    re.S | re.X,
)


def _compile_time_literals(source: str) -> list[str]:
    """The contents of the string literals in the Rust ``source`` that may be read at compile time.

    A literal counts when one of the brackets around it opens an attribute or
    a call of a macro other than ``_NON_READING_MACROS``, wherever the call
    began: rustfmt puts a long path on a line of its own, below the
    `include_str!(` that reads it. A literal in a comment does not count.
    """

    found: list[str] = []
    #: One entry per open bracket: whether it may read.
    frames: list[bool] = []
    for token in _SOURCE_TOKEN.finditer(source):
        kind = token.lastgroup
        if kind == "comment":
            continue
        if kind == "macro":
            frames.append(token.group("macro") not in _NON_READING_MACROS)
        elif kind == "attribute":
            frames.append(True)
        elif kind == "open":
            frames.append(False)
        elif kind == "close":
            if frames:
                frames.pop()
        elif any(frames):
            literal = token.group("raw") if token.group("raw") is not None else token.group("string")
            if literal is not None:
                found.append(literal)
    return found


#: A build script that climbs out of its package by API rather than by literal.
_CLIMBS = re.compile(r"\.parent\(\)|\.ancestors\(\)|\.\.[/\\]|[/\\]\.\.")


@dataclass(frozen=True)
class Reader:
    """A member that may read a non-Rust path outside its own roots while compiling."""

    package: str
    #: Repository-relative paths it reads, each a file or a directory subtree.
    targets: frozenset[str]
    #: Literals a build script that leaves its directory uses, matched against
    #: a changed path's name or trailing components (it joins them at run time).
    names: frozenset[str] = frozenset()
    #: A build script that reaches the repository root reads anything.
    everything: bool = False


def _resolve(base: str, literal: str) -> str | None:
    target = posixpath.normpath(posixpath.join(base, literal.replace("\\", "/")))
    if target.startswith("../") or target == ".." or posixpath.isabs(target):
        return None
    return "" if target == "." else target


def _literal_targets(source: str, home: str, literal: str) -> set[str | None]:
    """Where ``literal`` resolves from the file's directory and from its package's (cargo's cwd)."""

    tails = {literal}
    marker = literal.replace("\\", "/").find("../")
    if marker > 0:
        # `format!("{}/../../x", dir)`, `concat!(env!("CARGO_MANIFEST_DIR"), "/../x")`.
        tails.add(literal[marker:])
    found: set[str | None] = set()
    for tail in tails:
        for base in (posixpath.dirname(source), home):
            found.add(_resolve(base, tail.lstrip("/") if tail.startswith("/..") else tail))
    return found


def _symlinks(tree: str) -> list[tuple[str, str | None]]:
    """Every symlink in ``tree``: its path and the repository path it names (None: outside, "": the root)."""

    found = []
    records = _git("ls-tree", "-r", "-z", "--full-tree", tree).stdout.decode("utf-8", "surrogateescape")
    for record in records.split("\0"):
        header, _, path = record.partition("\t")
        fields = header.split(" ")
        if len(fields) != 3 or fields[0] != "120000":
            continue
        link = _git("cat-file", "blob", fields[2]).stdout.decode("utf-8", "surrogateescape")
        found.append((path, _resolve(posixpath.dirname(path), link)))
    return found


#: ``compile_time_readers`` results by checkout and tree: a plan reads the
#: same tree's readers for the pushed change and again for a retry.
_READERS: dict[tuple[str, str], list[Reader]] = {}


def compile_time_readers(root: Path, metadata: dict[str, Any], packages: list, tree: str) -> list[Reader]:
    """Members that may compile a non-Rust file outside their own roots.

    The crate selection counts ``.rs`` and ``Cargo.toml`` paths only, which is
    right for the pre-commit hook (whose ``files`` pattern passes nothing
    else) but not for a diff: ``include_str!``, ``include_bytes!``,
    ``include!`` of a non-``.rs`` file, ``#[folder = ...]`` embeds and build
    scripts read other files, and a change to one of them can break the
    member. A file inside a member's roots counts for that member (see
    ``incoming_selection``); this finds the readers of everything else:

    * a literal with a ``..`` step inside an attribute or a call of a macro
      that may read a file (any but ``_NON_READING_MACROS``, see
      ``_compile_time_literals``), in any tracked source of a member, resolved
      from that file's directory and from its package directory;
    * every literal in a build script, the same way, and, when the script
      leaves its directory (a ``..`` step, ``.parent()``, ``.ancestors()``),
      its other literals as names to match against a changed path; one that
      reaches the repository root reads everything;
    * a symlink in ``tree`` inside a member, whose target it reads.

    Sources and build scripts are read from the working tree, which the
    caller has checked holds the Rust sources and manifests of ``tree``.
    """

    known = _READERS.get((str(root), tree))
    if known is not None:
        return known
    scope = _load_scope()
    homes = {p.name: p.roots[0] for p in packages}
    workspace_root = str(metadata["workspace_root"]).replace("\\", "/")
    members = set(metadata["workspace_members"])
    build_scripts: dict[str, str] = {}
    for package in metadata["packages"]:
        if package["id"] not in members:
            continue
        for target in package.get("targets", []):
            if "custom-build" in target.get("kind", []):
                path = posixpath.relpath(str(target["src_path"]).replace("\\", "/"), workspace_root)
                build_scripts[path] = package["name"]

    targets: dict[str, set[str]] = {}
    names: dict[str, set[str]] = {}
    everything: set[str] = set()

    # Only the files holding a `..` literal can read through one; each is
    # scanned whole, since a call can span lines.
    output = subprocess.run(
        ["git", "grep", "--recurse-submodules", "-I", "-z", "-l", "-E", r'"[^"]*\.\.', "--", "*.rs"],
        cwd=root, check=False, capture_output=True,
    )
    # `git grep` exits 1 when nothing matches, which is not a failure.
    if output.returncode not in (0, 1):
        raise RuntimeError(f"git grep failed: {output.stderr.decode('utf-8', 'replace').strip()}")
    for source in output.stdout.decode("utf-8", "surrogateescape").split("\0"):
        if not source or source in build_scripts:
            continue
        owner = scope.owning_package(source, packages)
        if owner is None:
            continue
        try:
            text = (root / source).read_text(encoding="utf-8", errors="replace")
        except OSError as error:
            raise RuntimeError(f"cannot read {source}: {error}") from error
        for literal in _compile_time_literals(text):
            if not _PARENT_LITERAL.fullmatch(f'"{literal}"'):
                continue
            for target in _literal_targets(source, homes[owner], literal):
                # A macro does not read the repository root as a file.
                if target:
                    targets.setdefault(owner, set()).add(target)

    for source, owner in build_scripts.items():
        try:
            text = (root / source).read_text(encoding="utf-8", errors="replace")
        except OSError as error:
            raise RuntimeError(f"cannot read the build script {source}: {error}") from error
        climbs = bool(_CLIMBS.search(text))
        for match in _ANY_LITERAL.finditer(text):
            literal = match.group(1)
            for target in _literal_targets(source, homes[owner], literal):
                if target == "":
                    everything.add(owner)
                elif target is not None and ".." in literal:
                    targets.setdefault(owner, set()).add(target)
            if climbs and " " not in literal and literal.strip("/") not in ("", ".", ".."):
                names.setdefault(owner, set()).add(literal.strip("/"))

    for path, target in _symlinks(tree):
        owner = scope.owning_package(path, packages)
        if owner is None:
            continue
        if target is None or target == "":
            everything.add(owner)
        else:
            targets.setdefault(owner, set()).add(target)

    readers = set(targets) | set(names) | everything
    found = [
        Reader(name, frozenset(targets.get(name, ())), frozenset(names.get(name, ())), name in everything)
        for name in sorted(readers)
    ]
    _READERS[(str(root), tree)] = found
    return found


def _reads(reader: Reader, path: str) -> bool:
    if reader.everything:
        return True
    if any(path == t or path.startswith(t + "/") for t in reader.targets):
        return True
    parts = path.split("/")
    suffixes = {"/".join(parts[i:]) for i in range(len(parts))}
    return any(name in suffixes for name in reader.names)


#: Clippy reads the nearest of these at or above a crate's manifest directory.
_CLIPPY_CONFIGS = ("clippy.toml", ".clippy.toml")


def _compile_input_seeds(
    scope, paths: list[str], packages: list, readers: list[Reader], links: list[tuple[str, str | None]]
) -> tuple[set[str], list[str]]:
    """The members a changed path can break that the crate selection misses.

    Those are the readers of any path (``include_bytes!("../../other/src/x.rs")``
    reads a source of a member it need not depend on, and fails to compile
    once that file moves), the owner of a non-Rust path, which compiles it
    through a literal relative to itself, and every member below a
    ``clippy.toml``. A path under a symlink's target is also read under the
    symlink's name (``links``), which is the name a literal uses.
    """

    seeds: set[str] = set()
    reasons: list[str] = []
    for path in paths:
        if path == scope.LOCK_PATH or path in scope.GLOBAL_PATHS:
            continue
        names = {path} | {
            link + path[len(target):]
            for link, target in links
            if target and (path == target or path.startswith(target + "/"))
        }
        found = {r.package for r in readers for name in names if _reads(r, name)}
        if not scope._is_rust_input(path):
            for name in names:
                owner = scope.owning_package(name, packages)
                if owner is not None:
                    found.add(owner)
        if posixpath.basename(path) in _CLIPPY_CONFIGS:
            directory = posixpath.dirname(path)
            found |= {p.name for p in packages if scope._within(p.roots[0], directory)}
        if found:
            reasons.append(f"{path}: a compile input of {', '.join(sorted(found))}")
            seeds |= found
    return seeds, reasons


def incoming_selection(passed_tree: str, tree: str, excludes: list[str]):
    """The commit-scoped selection applied to the change from ``passed_tree`` to ``tree``.

    Widened by the members a changed file can break through a compile-time
    read (see ``compile_time_readers`` and ``_compile_input_seeds``), which the
    commit-scoped selection never sees.
    """

    scope = _load_scope()
    paths, gitlinks = _changed_paths(passed_tree, tree)
    hook_inputs = [path for path in paths if path in HOOK_INPUTS]
    if hook_inputs:
        return paths, scope.Selection(
            "workspace",
            reasons=tuple(f"{path}: {HOOK_INPUT_REASON}" for path in hook_inputs),
        )
    if gitlinks:
        # A submodule bump changes the member crates inside it (`platform/`),
        # and the selection never sees their sources as paths.
        return paths, scope.Selection(
            "workspace", reasons=tuple(f"{path}: submodule changed -> whole workspace" for path in gitlinks)
        )
    metadata = scope.cargo_metadata(ROOT)
    packages = scope.packages_from_metadata(metadata)
    if not packages:
        raise RuntimeError("cargo metadata lists no workspace members")
    includes = scope.path_includes(ROOT, packages)
    lock = None
    if scope.LOCK_PATH in paths:
        lock = scope.lock_change(
            _blob_text(passed_tree, scope.LOCK_PATH), _blob_text(tree, scope.LOCK_PATH), (p.name for p in packages)
        )
    selection = scope.select(paths, packages, excludes, ROOT, includes, lock)
    if selection.mode == "workspace":
        return paths, selection
    links = _symlinks(tree)
    extra, extra_reasons = _compile_input_seeds(
        scope, paths, packages, compile_time_readers(ROOT, metadata, packages, tree), links
    )
    if not extra:
        return paths, selection
    # `narrowed` applies the selector's own exclusion and promotion rules, so a
    # widened selection reaching half the lintable members lints them all too.
    widened = scope.reverse_closure(set(selection.packages) | extra, packages)
    return paths, scope.narrowed(widened, packages, excludes, (*selection.reasons, *extra_reasons))


@dataclass(frozen=True)
class PushedChange:
    """What the push changes: from the remote tip prek reports to the pushed commit."""

    remote_tree: str
    paths: list[str]
    selection: Any


def pushed_change(excludes: list[str]) -> PushedChange | None:
    """The push's change, read as ``incoming_selection`` reads an incoming change.

    None when it is not a push or either commit is unknown here, so the
    caller lints the whole workspace. None too when the checkout's Rust
    sources, manifests or submodules differ from the pushed commit's (a push
    of another branch, or staged edits): the crate graph and the compile-time
    readers are read from the checkout, so they would describe other crates.
    """

    pushed, remote = os.environ.get("PRE_COMMIT_TO_REF"), os.environ.get("PRE_COMMIT_FROM_REF")
    pushed_commit = _commit(pushed) if pushed else None
    remote_commit = _commit(remote) if remote else None
    if pushed_commit is None or remote_commit is None:
        return None
    gitlinks = [
        record.partition("\t")[2]
        for record in _git("ls-tree", "-r", "-z", "--full-tree", pushed_commit).stdout.decode("utf-8", "surrogateescape").split("\0")
        if record.startswith("160000 ")
    ]
    crate_graph = [":(glob)**/*.rs", ":(glob)**/Cargo.toml", *(f":(literal){path}" for path in gitlinks)]
    if _git("diff", "--quiet", "--ignore-submodules=untracked", pushed_commit, "--", *crate_graph, check=False).returncode != 0:
        _log(
            "the checkout's Rust sources, manifests or submodules are not the pushed commit's "
            "-> the push's reach is not read from them"
        )
        return None
    # The push's own change (specs/Agents-Branch-Gates.md AGG-AREQ2): when the
    # push carries `agents` commits the remote branch did not have (a merge
    # of `agents` after a landing, rule R2), read it from the merge base with
    # `agents`; those commits were linted when they landed.
    try:
        base = _push_scope().own_change_base(pushed_commit, remote_commit, os.environ.get("PRE_COMMIT_REMOTE_NAME"))
    except Exception:  # noqa: BLE001 - unreadable: read the whole pushed range
        base = None
    if base is not None and base != remote_commit:
        _log(f"the push merged {_push_scope().TARGET} commits: its own change is read from the merge base {base[:12]}")
        remote_commit = base
    remote_tree = _git_out("rev-parse", f"{remote_commit}^{{tree}}")
    paths, selection = incoming_selection(remote_tree, _git_out("rev-parse", f"{pushed_commit}^{{tree}}"), excludes)
    return PushedChange(remote_tree, paths, selection)


def plan(mode_args: list[str], features: str, excludes: list[str]) -> str:
    whole = _workspace_args(excludes)
    # GITHUB_ACTIONS, not CI: a setup hook in the dev shell exports CI=1 on
    # every host (nix/devshell.nix), so CI says nothing about where this runs.
    if os.environ.get("GITHUB_ACTIONS"):
        _log("CI (GITHUB_ACTIONS): whole workspace, no cache")
        return f"- {whole}"
    destination = os.environ.get("PRE_COMMIT_REMOTE_BRANCH")
    if destination and not gated(destination) and registered_with_the_queue(destination):
        _log(
            f"{destination} is registered with the landing queue, which lints the merged batch "
            "in its own push to agents -> nothing to lint, not recorded"
        )
        return "skip"
    change = pushed_change(excludes)
    if change is not None and change.selection.mode == "none":
        for reason in change.selection.reasons:
            _log(f"clippy-scope: {reason}")
        _log(
            f"the push ({len(change.paths)} path(s)) changes no file a workspace member compiles "
            "-> nothing to lint, not recorded"
        )
        return "skip"
    if change is not None and change.selection.mode == "workspace":
        # Said before any reuse of a pass, so a push that changes the hook
        # and lints everything says why.
        for reason in change.selection.reasons:
            if reason.endswith(HOOK_INPUT_REASON):
                _log(f"clippy-scope: {reason}")
    head = _commit("HEAD")
    if head is None:
        _log("no HEAD commit -> whole workspace, not recorded")
        return f"- {whole}"
    tree = _git_out("rev-parse", "HEAD^{tree}")
    if not _clean_working_tree():
        # Said here too, where a failing push shows it; a passing push shows
        # only the `submodule-checkout-current` hook's copy.
        stale = stale_submodules()
        if stale:
            for line in stale_submodule_lines(stale):
                _log(line)
        _log("the working tree differs from HEAD -> whole workspace, not recorded")
        return f"- {whole}"
    key = lint_key(tree, mode_args, features, excludes)
    token = f"{tree}:{head}:{_digest(_canonical(key))}"

    pushed = os.environ.get("PRE_COMMIT_TO_REF")
    if not pushed:
        _log("not run by a push -> whole workspace")
        return f"{token} {whole}"
    pushed_commit = _commit(pushed)
    if pushed_commit is None or _git_out("rev-parse", f"{pushed_commit}^{{tree}}") != tree:
        _log("the pushed commit's tree is not HEAD's, which is what clippy checks -> whole workspace")
        return f"{token} {whole}"

    cache = Cache(cache_directory())
    hit = cache.lookup(key, tree)
    if hit is not None:
        _log(f"tree {tree[:12]} already passed with these lint inputs (as {hit.commit[:12]}) -> nothing to lint")
        return "skip"

    remote = os.environ.get("PRE_COMMIT_FROM_REF")
    remote_commit = _commit(remote) if remote else None
    # prek reports the remote's tip only when this clone has it. When the
    # remote moved again after the fetch, it reports the base of the oldest
    # commit no remote-tracking ref holds, which for a merge is the old base,
    # not the tip that was merged; that tip is then a parent of the merge.
    # The narrowing reads the difference from the passed tree, whichever
    # commit it was merged with.
    sides = [remote_commit] if remote_commit is not None else []
    sides += [p for p in _git_out("rev-list", "--parents", "-n", "1", head).split()[1:] if p not in sides]
    if not sides:
        _log("no known remote tip or parent to merge with -> whole workspace")
        return f"{token} {whole}"
    for candidate in cache.candidates(key):
        if _commit(candidate.commit) is None:
            continue
        side = next((s for s in sides if s != candidate.commit and _merged_tree(candidate.commit, s) == tree), None)
        if side is None:
            continue
        _log(
            f"tree {tree[:12]} is the clean merge of {candidate.commit[:12]}, which passed, with "
            + (f"the remote tip {side[:12]}" if side == remote_commit else f"{side[:12]}, a parent of the pushed commit")
            + ": linting what the merge changed"
        )
        _, selection = incoming_selection(candidate.tree, tree, excludes)
        for reason in selection.reasons:
            _log(f"clippy-scope: {reason}")
        if selection.mode == "none":
            _log("the incoming change touches no lint input -> nothing to lint")
            cache.store(key, tree, head)
            return "skip"
        if selection.mode == "packages":
            _log_reach("the merge's change", selection.packages)
        return f"{token} {whole}"
    _log("no passing commit merges cleanly with the remote tip or a parent into this tree -> whole workspace")
    if change is not None and change.selection.mode == "packages":
        for reason in change.selection.reasons:
            _log(f"clippy-scope: {reason}")
        _log_reach("the push", change.selection.packages)
    return f"{token} {whole}"


#: How many of the packages a change reaches ``_log_reach`` names.
_REACH_NAMED = 12


def _log_reach(what: str, packages: tuple[str, ...]) -> None:
    """Says which packages ``what`` reaches, which the whole workspace lint re-checks.

    The lint is not narrowed to them (see rule 2 of the module docstring):
    on the target directory a whole workspace run left, cargo re-checks
    only the members whose files changed on disk.
    """

    names = sorted(packages)
    listed = ", ".join(names[:_REACH_NAMED]) + (", ..." if len(names) > _REACH_NAMED else "")
    _log(f"{what} reaches {len(names)} package(s): {listed} -> whole workspace")


#: How long ``remote_moved`` waits for the remote to list its branch.
_LS_REMOTE_TIMEOUT_SECONDS = 60
_ZERO_OID = re.compile(r"^0+$")


#: The landing queue's holds (metacraft-dev-guidelines
#: policies/agents-landing-queue.md §3.9): refs named
#: ``<prefix><instance>/<started>-<expires>`` in Unix seconds.
HOLD_PREFIX = "refs/landing/hold/"
#: A hold counts for at most this long after it started, however often it is renewed.
HOLD_CAP_SECONDS = 30 * 60
#: The branch the landing queue holds.
HELD_BRANCH = "refs/heads/agents"


def queue_hold(now: float | None = None) -> str | None:
    """Why a direct push to ``agents`` must wait for the landing queue, or None.

    While the queue gates, it keeps a hold ref on the remote, renewed every
    minute and lapsing three minutes after its last renewal, so a queue that
    died blocks no one; and a hold counts for at most ``HOLD_CAP_SECONDS``.
    A live hold fails the push before anything is linted, instead of letting
    it race the queue's gate. Only pushes to ``agents`` are held, and never
    the holder's own (``AH_LANDING_HOLD_INSTANCE``). A remote that cannot be
    read, or a hold ref that does not parse, holds nothing.
    """

    branch = os.environ.get("PRE_COMMIT_REMOTE_BRANCH")
    remote = os.environ.get("PRE_COMMIT_REMOTE_URL") or os.environ.get("PRE_COMMIT_REMOTE_NAME")
    if branch != HELD_BRANCH or not remote:
        return None
    try:
        listed = subprocess.run(
            ["git", "ls-remote", "--", remote, f"{HOLD_PREFIX}*"],
            capture_output=True,
            timeout=_LS_REMOTE_TIMEOUT_SECONDS,
            check=False,
        )
    except subprocess.TimeoutExpired:
        _log(f"cannot read the landing queue's holds on {remote} -> not held")
        return None
    if listed.returncode != 0:
        return None
    now = time.time() if now is None else now
    own = os.environ.get("AH_LANDING_HOLD_INSTANCE")
    live: list[tuple[float, str]] = []
    for line in listed.stdout.decode("utf-8", "replace").splitlines():
        name = line.partition("\t")[2]
        if not name.startswith(HOLD_PREFIX):
            continue
        instance, _, stamps = name.removeprefix(HOLD_PREFIX).rpartition("/")
        stamp = re.fullmatch(r"([0-9]{1,12})-([0-9]{1,12})", stamps)
        if stamp is None or instance == own:
            continue
        started, expires = stamp.groups()
        cap = int(started) + HOLD_CAP_SECONDS
        if now < int(expires) and now < cap:
            live.append((cap, instance))
    if not live:
        return None
    until, instance = max(live)
    minutes = max(1, int(-(-(until - now) // 60)))
    return (
        f"the landing queue is landing on agents; retry in {minutes} min "
        f"(by {time.strftime('%H:%M %Z', time.localtime(until))} at the latest).\n"
        f"Its hold ({instance}) is released as soon as its push finishes. Nothing was linted.\n"
        "Or push your branch to land through the queue, if it is registered."
    )


def remote_moved() -> str | None:
    """Why the remote will reject this push whatever the hooks find, or None.

    git runs the pre-push hook before it sends anything, also for a branch the
    remote moved since our last fetch: the remote's tip is then not in this
    clone and git, unforced, rejects the push ("fetch first") only after the
    hooks ran, the whole workspace lint among them (issue #688). prek then
    reports the base of our oldest commit no remote-tracking branch holds as
    ``PRE_COMMIT_FROM_REF``, never the remote's tip, which it reports only
    when this clone has it. A branch that moves after git read it rejects the
    push as well (the remote's "cannot lock ref").

    So the push will be rejected when the remote's tip, listed now, is not
    ``PRE_COMMIT_FROM_REF``. Nor when it is, but only because prek's own
    check for the tip (``git cat-file -e``) fetched it: in a partial clone
    whose promisor remote (the workspace's `repro-pool`) has the commit,
    that check fetches it, and git, which looked before, still rejects the
    push. So the tip must also be in the pushed commit's history, or be our
    remote-tracking branch for it, which only a fetch or a push moves. A
    forced push over a tip we fetched or pushed therefore goes through; one
    over a tip this clone never fetched does not, and skips the hook by
    name (``SKIP``). A new branch, or a remote that cannot be read, is let
    through: the push itself then says what is wrong. prek runs the hooks
    for the first ref of a push only, so another ref of the same push is
    not checked.
    """

    pushed = os.environ.get("PRE_COMMIT_TO_REF")
    branch = os.environ.get("PRE_COMMIT_REMOTE_BRANCH")
    # The URL is the one the push uses (a remote's `pushurl`, if it has one).
    remote = os.environ.get("PRE_COMMIT_REMOTE_URL") or os.environ.get("PRE_COMMIT_REMOTE_NAME")
    if not pushed or _ZERO_OID.match(pushed) or not branch or not remote:
        return None
    try:
        listed = subprocess.run(
            ["git", "ls-remote", "--", remote, branch],
            capture_output=True,
            timeout=_LS_REMOTE_TIMEOUT_SECONDS,
            check=False,
        )
    except subprocess.TimeoutExpired:
        _log(f"cannot read {branch} on {remote} within {_LS_REMOTE_TIMEOUT_SECONDS} s -> not checked")
        return None
    if listed.returncode != 0:
        error = listed.stderr.decode("utf-8", "replace").strip().splitlines()
        _log(f"cannot read {branch} on {remote} ({error[-1] if error else f'exit {listed.returncode}'}) -> not checked")
        return None
    # A pattern matches a ref whose name ends with it; only the branch itself counts.
    tips = [
        sha
        for sha, _, name in (line.partition("\t") for line in listed.stdout.decode("utf-8", "replace").splitlines())
        if name == branch
    ]
    if not tips:
        return None
    tip = tips[0]
    remote_name = os.environ.get("PRE_COMMIT_REMOTE_NAME") or remote
    short = branch.removeprefix("refs/heads/")
    tracking = _commit(f"refs/remotes/{remote_name}/{short}") if branch.startswith("refs/heads/") else None
    if tip == os.environ.get("PRE_COMMIT_FROM_REF"):
        if tip == tracking or _git("merge-base", "--is-ancestor", tip, pushed, check=False).returncode == 0:
            return None
        moved = "a commit this clone had not fetched (it moved since your last fetch)"
    elif _commit(tip) is None:
        moved = "a commit this clone has not fetched (it moved since your last fetch)"
    else:
        moved = "not the commit git read when this push started (it moved since git read it)"
    advice = (
        f"    git fetch {remote_name} && git rebase {remote_name}/{short}"
        if tracking is not None
        else f"    git fetch {remote_name} {branch} && git rebase FETCH_HEAD"
    )
    return (
        f"{remote_name} {branch} is at {tip[:12]}, {moved}, so the remote will reject this push.\n"
        "Nothing was linted. Fetch, then rebase or merge, and push again:\n"
        f"{advice}\n"
        "To force-push over that commit on purpose: SKIP=remote-tip-current git push --force ..."
    )


def record(token: str, mode_args: list[str], features: str, excludes: list[str]) -> None:
    tree, head, digest = token.split(":")
    if _git_out("rev-parse", "HEAD^{tree}") != tree:
        _log("HEAD moved while clippy ran -> not recorded")
        return
    if not _clean_working_tree():
        status = _git("status", "--porcelain=v1", "--untracked-files=normal", "--ignore-submodules=none")
        _log("the working tree changed while clippy ran -> not recorded:\n" + status.stdout.decode("utf-8", "replace"))
        return
    key = lint_key(tree, mode_args, features, excludes)
    if _digest(_canonical(key)) != digest:
        _log("the lint inputs changed while clippy ran -> not recorded")
        return
    Cache(cache_directory()).store(key, tree, head)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "action", choices=("remote-tip", "plan", "record", "outcome", "report", "warn-stale-submodules")
    )
    parser.add_argument("--token", help="record: the token `plan` printed")
    parser.add_argument("--status", type=int, default=0, help="outcome: clippy's exit status")
    parser.add_argument("--seconds", type=int, default=0, help="outcome: how long clippy ran")
    parser.add_argument("--features", default="")
    parser.add_argument("--exclude", action="append", default=[], metavar="PACKAGE")
    parser.add_argument(
        "mode_args", nargs="*", help="the hook's own arguments, after -- (outcome: the cargo package arguments)"
    )
    args = parser.parse_args(argv)
    if args.action == "warn-stale-submodules":
        try:
            warn_stale_submodules()
        except Exception as error:  # noqa: BLE001 - a warning must never stop a push
            _log(f"cannot compare the submodule checkouts with HEAD ({type(error).__name__}: {error})")
        return 0
    if args.action == "remote-tip":
        try:
            reason = queue_hold()
        except Exception as error:  # noqa: BLE001 - a hold that cannot be read holds nothing
            _log(f"cannot read the landing queue's holds ({type(error).__name__}: {error}) -> not held")
            reason = None
        try:
            reason = reason or store_missing()
        except Exception as error:  # noqa: BLE001 - rule 0 then gates the push, as before
            _log(f"cannot look for the record store ({type(error).__name__}: {error})")
        try:
            reason = reason or remote_moved()
        except Exception as error:  # noqa: BLE001 - only a push known to be lost is stopped
            _log(f"cannot compare the remote's tip with the pushed range ({type(error).__name__}: {error})")
            return 0
        if reason is None:
            return 0
        for line in reason.splitlines():
            _log(line)
        return 1
    if args.action == "report":
        try:
            print_report()
        except Exception as error:  # noqa: BLE001 - a report must never stop a push
            _log(f"cannot show the gate's report ({type(error).__name__}: {error})")
        return 0
    _start_report(fresh=args.action == "plan")
    if args.action == "outcome":
        outcome(args.status, args.seconds, args.mode_args)
        return 0
    if args.action == "plan":
        try:
            print(plan(args.mode_args, args.features, args.exclude))
        except Exception as error:  # noqa: BLE001 - any failure must lint everything
            if _SCOPE is not None and isinstance(error, _SCOPE.MetadataError):
                # The clippy run that follows fails the same way, with cargo's
                # whole error; this says what to do about it.
                _log("`cargo metadata` failed, so what the push reaches is unknown -> whole workspace, not recorded")
                _log(error.hint)
                print(f"- {_workspace_args(args.exclude)}")
                return 0
            _log(f"cannot use the cache ({type(error).__name__}: {error}) -> whole workspace, not recorded")
            print(f"- {_workspace_args(args.exclude)}")
        return 0
    try:
        if not args.token:
            raise RuntimeError("record needs --token")
        record(args.token, args.mode_args, args.features, args.exclude)
    except Exception as error:  # noqa: BLE001 - the lint passed; only the record is lost
        _log(f"cannot record the pass ({type(error).__name__}: {error})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
