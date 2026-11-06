#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Decide what the pre-push `clippy-workspace` hook lints, from past passes.

The pre-push gate lints the whole workspace, which takes up to half an hour on
a loaded host. On a busy branch another session often lands a push while the
gate runs; the remote then rejects ours, the session merges or rebases onto
the new tip, and the retry used to lint the whole workspace again although the
tree it had checked passed and only the incoming change was new. This script
remembers passing runs and uses them to narrow the retry:

1. A push of a tree that already passed with the same lint inputs (``key``)
   lints nothing.
2. A push whose tree is exactly the clean merge of a commit that passed with
   the remote tip being pushed to (``git merge-tree --write-tree <passed>
   <remote>`` yields ``HEAD^{tree}``), which covers a merge and a rebase that
   needed no hand edits, lints the packages the difference from the passed
   tree touches, plus their reverse dependencies: the commit-scoped selection
   of scripts/hooks/clippy-scope.py, with its whole-workspace fallbacks,
   applied to that difference, widened by the packages that compile a changed
   non-Rust file (see ``compile_time_readers``), which that selection, made
   for ``.rs`` and ``Cargo.toml`` paths, never sees.
3. Anything else lints the whole workspace.

Only a push narrows: the hook outside ``git push`` (CI runs it with
``prek run --all-files --hook-stage pre-push``) always lints the whole
workspace, and in CI (``GITHUB_ACTIONS`` set; the dev shell exports ``CI=1``
on every host, so ``CI`` cannot tell) nothing is read or written.

The pushed tree is the one clippy checks only when ``HEAD`` is the pushed
commit and the working tree is clean, with no assume-unchanged or
skip-worktree index entry hiding a difference (the hook lints the working
tree, not the pushed commit); otherwise the whole workspace is linted and nothing is
recorded.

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
another, and the reviewer's or a sibling worktree's pass narrows this one's
retry. Entries are written whole to a temporary file and renamed into place,
so concurrent writers never expose a partial entry. An entry that does not
parse, whose digest or file name does not match its content, or whose key or
format differs is a miss; so is an unreadable directory. Nothing but a
successful lint writes an entry.

Usage, from the hook entry::

    clippy-push-gate.py plan [--features=F] [--exclude P ...] -- MODE [ARGS...]
    clippy-push-gate.py record --token TOKEN [--features=F] [--exclude P ...] -- MODE [ARGS...]

``plan`` prints one line: ``skip``, or a record token (``-`` when the run must
not be recorded) followed by the cargo package arguments. ``record`` stores a
pass after clippy succeeded. Neither ever fails the hook by itself: a plan
that cannot be computed lints the whole workspace, unrecorded, and a record
that cannot be written is reported and dropped.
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
#: The cache keeps the most recent entries only.
MAX_ENTRIES = 64
#: How many passes with the current key are tried as the base of a merge.
MAX_CANDIDATES = 16
CACHE_DIR_NAME = "ah-clippy-push-gate"

#: Tree paths the hook runs that the crate selection does not count as global.
#: Their blobs are part of the key, so a change to one (in the pushed tree or
#: in the incoming change) never reuses a pass.
HOOK_SCRIPTS = (
    "scripts/hooks/clippy-push-gate.py",
    "scripts/check-cargo-subcommand-toolchain.sh",
    "dev-bin/cargo",
)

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


def _log(message: str) -> None:
    print(f"clippy-push-gate: {message}", file=sys.stderr)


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
        stale_parts = [p for p in paths if p.suffix == ".part" and time.time() - p.stat().st_mtime > 3600]
        entries = [p for p in paths if p.suffix == ".json"]
        for path in entries[MAX_ENTRIES:] + stale_parts:
            path.unlink(missing_ok=True)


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


def _load_scope():
    # A `__pycache__/` beside the selector would make the working tree read as
    # dirty to `record`, in a checkout that does not ignore it.
    sys.dont_write_bytecode = True
    path = ROOT / "scripts" / "hooks" / "clippy-scope.py"
    spec = importlib.util.spec_from_file_location("clippy_scope", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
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
#: A macro invocation or an attribute: where a literal is read at compile time.
_COMPILE_TIME_USE = re.compile(r"[A-Za-z_]\s*!\s*[(\[{]|#!?\[")
_ANY_LITERAL = re.compile(r'"([^"\\\n]+)"')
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


def compile_time_readers(root: Path, metadata: dict[str, Any], packages: list) -> list[Reader]:
    """Members that may compile a non-Rust file outside their own roots.

    The crate selection counts ``.rs`` and ``Cargo.toml`` paths only, which is
    right for the pre-commit hook (whose ``files`` pattern passes nothing
    else) but not for a diff: ``include_str!``, ``include_bytes!``,
    ``include!`` of a non-``.rs`` file, ``#[folder = ...]`` embeds and build
    scripts read other files, and a change to one of them can break the
    member. A file inside a member's roots counts for that member (see
    ``incoming_selection``); this finds the readers of everything else:

    * a literal with a ``..`` step inside a macro call or an attribute, in any
      tracked source of a member, resolved from that file's directory and from
      its package directory;
    * every literal in a build script, the same way, and, when the script
      leaves its directory (a ``..`` step, ``.parent()``, ``.ancestors()``),
      its other literals as names to match against a changed path; one that
      reaches the repository root reads everything;
    * a tracked symlink inside a member, whose target it reads.
    """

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

    output = subprocess.run(
        ["git", "grep", "--recurse-submodules", "-I", "-z", "-n", "-E", r'"[^"]*\.\.', "--", "*.rs"],
        cwd=root, check=False, capture_output=True,
    )
    # `git grep` exits 1 when nothing matches, which is not a failure.
    if output.returncode not in (0, 1):
        raise RuntimeError(f"git grep failed: {output.stderr.decode('utf-8', 'replace').strip()}")
    for record in output.stdout.decode("utf-8", "surrogateescape").split("\n"):
        fields = record.split("\0")
        if len(fields) < 3 or fields[0] in build_scripts:
            continue
        source, text = fields[0], "\0".join(fields[2:])
        if text.lstrip().startswith("//") or not _COMPILE_TIME_USE.search(text):
            continue
        owner = scope.owning_package(source, packages)
        if owner is None:
            continue
        for match in _PARENT_LITERAL.finditer(text):
            for target in _literal_targets(source, homes[owner], match.group(1)):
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

    links = _git("ls-files", "-s", "-z").stdout.decode("utf-8", "surrogateescape").split("\0")
    for record in links:
        header, _, path = record.partition("\t")
        if not header.startswith("120000 "):
            continue
        owner = scope.owning_package(path, packages)
        if owner is None:
            continue
        link = _git("cat-file", "blob", header.split(" ")[1]).stdout.decode("utf-8", "surrogateescape")
        target = _resolve(posixpath.dirname(path), link)
        if target is None or target == "":
            everything.add(owner)
        else:
            targets.setdefault(owner, set()).add(target)

    readers = set(targets) | set(names) | everything
    return [
        Reader(name, frozenset(targets.get(name, ())), frozenset(names.get(name, ())), name in everything)
        for name in sorted(readers)
    ]


def _reads(reader: Reader, path: str) -> bool:
    if reader.everything:
        return True
    if any(path == t or path.startswith(t + "/") for t in reader.targets):
        return True
    parts = path.split("/")
    suffixes = {"/".join(parts[i:]) for i in range(len(parts))}
    return any(name in suffixes for name in reader.names)


def _compile_input_seeds(scope, paths: list[str], packages: list, readers: list[Reader]) -> tuple[set[str], list[str]]:
    """The members a changed path can break that the crate selection misses.

    Those are the readers of any path (``include_bytes!("../../other/src/x.rs")``
    reads a source of a member it need not depend on, and fails to compile
    once that file moves) and the owner of a non-Rust path, which compiles it
    through a literal relative to itself.
    """

    seeds: set[str] = set()
    reasons: list[str] = []
    for path in paths:
        if path == scope.LOCK_PATH or path in scope.GLOBAL_PATHS:
            continue
        found = {r.package for r in readers if _reads(r, path)}
        if not scope._is_rust_input(path):
            owner = scope.owning_package(path, packages)
            if owner is not None:
                found.add(owner)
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
    extra, extra_reasons = _compile_input_seeds(scope, paths, packages, compile_time_readers(ROOT, metadata, packages))
    if not extra:
        return paths, selection
    reasons = (*selection.reasons, *extra_reasons)
    lintable = {p.name for p in packages} - set(excludes)
    chosen = scope.reverse_closure(set(selection.packages) | extra, packages) & lintable
    if lintable and lintable <= chosen:
        return paths, scope.Selection("workspace", reasons=(*reasons, "the selection covers every member -> whole workspace"))
    if not chosen:
        return paths, scope.Selection("none", reasons=(*reasons, "every selected package is excluded"))
    return paths, scope.Selection("packages", tuple(sorted(chosen)), reasons)


def plan(mode_args: list[str], features: str, excludes: list[str]) -> str:
    whole = _workspace_args(excludes)
    # GITHUB_ACTIONS, not CI: a setup hook in the dev shell exports CI=1 on
    # every host (nix/devshell.nix), so CI says nothing about where this runs.
    if os.environ.get("GITHUB_ACTIONS"):
        _log("CI (GITHUB_ACTIONS): whole workspace, no cache")
        return f"- {whole}"
    head = _commit("HEAD")
    if head is None:
        _log("no HEAD commit -> whole workspace, not recorded")
        return f"- {whole}"
    tree = _git_out("rev-parse", "HEAD^{tree}")
    if not _clean_working_tree():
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
    if remote_commit is None:
        _log("no known remote tip to merge with -> whole workspace")
        return f"{token} {whole}"
    for candidate in cache.candidates(key):
        if _commit(candidate.commit) is None or _merged_tree(candidate.commit, remote_commit) != tree:
            continue
        _log(
            f"tree {tree[:12]} is the clean merge of {candidate.commit[:12]}, which passed, "
            f"with the remote tip {remote_commit[:12]}: linting what the merge changed"
        )
        _, selection = incoming_selection(candidate.tree, tree, excludes)
        for reason in selection.reasons:
            _log(f"clippy-scope: {reason}")
        if selection.mode == "none":
            _log("the incoming change touches no lint input -> nothing to lint")
            cache.store(key, tree, head)
            return "skip"
        if selection.mode == "packages":
            _log(f"linting {len(selection.packages)} package(s)")
            return f"{token} {' '.join(selection.cargo_args(excludes))}"
        return f"{token} {whole}"
    _log("no passing commit merges cleanly with the remote tip into this tree -> whole workspace")
    return f"{token} {whole}"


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
    parser.add_argument("action", choices=("plan", "record"))
    parser.add_argument("--token", help="record: the token `plan` printed")
    parser.add_argument("--features", default="")
    parser.add_argument("--exclude", action="append", default=[], metavar="PACKAGE")
    parser.add_argument("mode_args", nargs="*", help="the hook's own arguments, after --")
    args = parser.parse_args(argv)
    if args.action == "plan":
        try:
            print(plan(args.mode_args, args.features, args.exclude))
        except Exception as error:  # noqa: BLE001 - any failure must lint everything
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
