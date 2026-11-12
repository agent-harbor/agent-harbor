#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Choose the packages the pre-commit clippy hook lints.

`cargo clippy --workspace` over this workspace's ~280 members took 15-20
minutes per commit on loaded hosts, for commits that touched one crate. A lint
in crate A can only appear in A or in a crate that compiles against A, so the
pre-commit hook lints the packages owning the staged paths plus their
reverse dependencies inside the workspace. The pre-push hook and CI keep
linting the whole workspace; docs/contributors/how-to-fix-pre-commit-issues.md
states the rule.

Input: the paths prek passes (the staged files matching the hook's `files`
pattern), plus, with ``--staged-deletions``, the paths the index deletes,
which prek never passes, or, with ``--staged``, every path the index changes.
The hook uses ``--staged`` and runs on every commit (``always_run``): the
configuration's top-level ``exclude: ^vendor/`` keeps prek from passing any
vendored path to any hook, so a commit to a vendored path dependency would
otherwise never reach the selector. A run whose paths hold no Rust input
selects nothing before reading ``cargo metadata``, so the commits that touch
no Rust input pay one ``git diff``. Output, on stdout, one line of cargo package
arguments:

* ``--workspace --exclude X ...`` when a path can affect every crate (see
  ``GLOBAL_PATHS``), when the staged ``Cargo.lock`` change cannot be narrowed
  (see ``lock_change``), when a Rust source maps to no package but sits inside the
  workspace's own tree (it may be pulled in by ``#[path]`` or ``include!``),
  when the members compiling a non-member crate cannot be read (see
  ``non_member_users``), or when the selection reaches ``PROMOTION_SHARE`` of
  the lintable members;
* ``-p A -p B ...`` for the touched packages and their reverse dependencies
  (a dev-dependency selects its user and goes no further, see
  ``reverse_closure``), minus the excluded ones (``--exclude`` is valid only
  with ``--workspace``);
  a package that compiles a file of another package through ``#[path]`` or
  ``include!`` counts as touched when that file is (see ``path_includes``),
  and a source of a crate outside the workspace (``vendor/``, patched in by
  path) selects the members that compile against it (see
  ``non_member_users``);
* nothing, when no path is a Rust input, or every Rust input belongs to a
  crate outside the workspace that no member compiles, so the hook can skip.

Why each choice was made is printed to stderr.

A failure to compute the selection (cargo metadata, git) exits non-zero, and
the hook fails with it: an unknown selection is never read as "nothing". A
staged ``Cargo.lock`` whose change cannot be read falls back to the whole
workspace instead.

A staged root ``Cargo.lock`` selects the members whose resolved dependency
graph reaches a ``[[package]]`` entry the commit adds, removes, or changes
(version, source, checksum, dependencies or any other field), see
``lock_change``. Both sides are read from git (``HEAD:Cargo.lock`` and the
index's ``:Cargo.lock``), and the graph is the one the locks themselves
record. A lock the index does not change, or one the working tree (which
clippy compiles) holds differently from the index, selects the whole
workspace, see ``staged_lock_change``.

Package ownership and dependency edges come from
``cargo metadata --no-deps``: every member's manifest directory, its targets'
source directories, and its path dependencies. ``--no-deps`` reads manifests
only; it does not resolve the registry graph, so it neither touches the
network nor rewrites Cargo.lock. ``--locked`` is passed anyway because
scripts/check_rust_gates_locked.py requires it on every cargo call a hook
reaches.

A source of a crate that is not a member is looked up in the working tree's
``Cargo.lock`` instead (see ``non_member_users``), read as a file: metadata
without ``--no-deps`` would resolve the whole graph, and the lock already
records it.
"""

from __future__ import annotations

import argparse
import json
import os
import posixpath
import re
import shlex
import subprocess
import sys
import tomllib
from collections import deque
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath


ROOT = Path(__file__).resolve().parents[2]

#: A narrow selection holding at least this share of the lintable members (the
#: members minus the ``--exclude`` ones) lints the whole workspace instead.
#: Cargo unifies features over the selected packages only, so a narrow run
#: that large rebuilds dependencies with feature sets the whole-workspace run
#: does not share, and costs more than it: measured warm on 3833a27ae9, 769 s
#: narrow against 719 s for the whole workspace. The excluded packages count on
#: neither side, because neither run lints them.
PROMOTION_SHARE = 0.5

#: Repository-relative paths whose change can alter the lint result of every
#: crate, so any of them selects the whole workspace.
GLOBAL_PATHS = frozenset(
    {
        # Members, [workspace.lints], [workspace.dependencies], [patch] and
        # profiles all live here.
        "Cargo.toml",
        ".cargo/config",
        ".cargo/config.toml",
        "clippy.toml",
        ".clippy.toml",
        "rust-toolchain",
        "rust-toolchain.toml",
        # Wraps rustc for every workspace member (nix/devshell.nix), so it
        # can change what every member compiles to.
        "scripts/rustc-workspace-wrapper.sh",
        # This selector. A change to it must not get to approve itself by
        # selecting too little.
        "scripts/hooks/clippy-scope.py",
    }
)


@dataclass(frozen=True)
class Package:
    """One workspace member as the selection sees it."""

    name: str
    #: Repository-relative POSIX directories whose files belong to the package:
    #: the manifest directory, plus any target source directory outside it.
    roots: tuple[str, ...]
    #: Names of the workspace members this package's library or build script
    #: compiles against: path dependencies of the normal or build kind, on any
    #: target.
    depends_on: frozenset[str] = field(default_factory=frozenset)
    #: Names of the workspace members only its tests, examples and benches
    #: compile against (path dev-dependencies that are not also in
    #: ``depends_on``). A change reaching one leaves this package's library,
    #: which its own dependents compile, unchanged.
    dev_depends_on: frozenset[str] = field(default_factory=frozenset)


@dataclass(frozen=True)
class Include:
    """A member that compiles a file outside its own roots.

    ``#[path = "../../other/tests/support/mod.rs"] mod support;`` makes the
    including package compile that file, so a lint in it can surface there
    (an item it leaves unused is `dead_code` in this compilation only) even
    though another package owns the file and the includer need not depend on
    that package.
    """

    #: Repository-relative path of the included file, or of the directory
    #: whose whole subtree counts when the file declares out-of-line modules
    #: (they resolve beside it).
    target: str
    is_dir: bool
    package: str


@dataclass(frozen=True)
class Selection:
    """What to lint: nothing, the whole workspace, or the listed packages."""

    mode: str  # "none" | "workspace" | "packages"
    packages: tuple[str, ...] = ()
    reasons: tuple[str, ...] = ()

    def cargo_args(self, excludes: list[str]) -> list[str]:
        if self.mode == "workspace":
            args = ["--workspace"]
            for name in excludes:
                args += ["--exclude", name]
            return args
        args: list[str] = []
        for name in self.packages:
            args += ["-p", name]
        return args


def _relative(path: str, root: str) -> str:
    """Normalise an absolute path under ``root`` to a repository-relative one."""

    rel = posixpath.relpath(PurePosixPath(path).as_posix(), PurePosixPath(root).as_posix())
    return "" if rel == "." else rel


def packages_from_metadata(metadata: dict[str, object]) -> list[Package]:
    """Build the member list from ``cargo metadata --no-deps`` output."""

    root = str(metadata["workspace_root"]).replace("\\", "/")
    members = set(metadata["workspace_members"])  # type: ignore[arg-type]
    raw = [p for p in metadata["packages"] if p["id"] in members]  # type: ignore[union-attr]

    by_dir: dict[str, str] = {}
    for package in raw:
        manifest = str(package["manifest_path"]).replace("\\", "/")
        by_dir[_relative(posixpath.dirname(manifest), root)] = package["name"]

    result: list[Package] = []
    for package in raw:
        manifest = str(package["manifest_path"]).replace("\\", "/")
        home = _relative(posixpath.dirname(manifest), root)
        roots = [home]
        for target in package.get("targets", []):
            source_dir = _relative(posixpath.dirname(str(target["src_path"]).replace("\\", "/")), root)
            if not _within(source_dir, home) and not any(_within(source_dir, r) for r in roots):
                roots.append(source_dir)
        depends_on = set()
        dev_depends_on = set()
        for dependency in package.get("dependencies", []):
            path = dependency.get("path")
            if not path:
                continue
            owner = by_dir.get(_relative(str(path).replace("\\", "/"), root))
            if owner is not None and owner != package["name"]:
                (dev_depends_on if dependency.get("kind") == "dev" else depends_on).add(owner)
        result.append(
            Package(package["name"], tuple(roots), frozenset(depends_on), frozenset(dev_depends_on - depends_on))
        )
    return result


def _within(path: str, directory: str) -> bool:
    """Whether repository-relative ``path`` is ``directory`` or lies under it."""

    if directory == "":
        return True
    return path == directory or path.startswith(directory + "/")


#: ``#[path = "..."]`` and ``include!("...")`` with a literal path, relative to
#: the directory of the file that holds them.
_RELATIVE_INCLUDE = re.compile(r'#\[\s*path\s*=\s*"([^"]+)"\s*\]|\binclude!\(\s*"([^"]+)"\s*\)')
#: ``include!(concat!(env!("CARGO_MANIFEST_DIR"), "/..."))``, relative to the
#: including package's manifest directory. ``OUT_DIR`` includes are generated
#: by the package's own build script and need nothing here.
_MANIFEST_INCLUDE = re.compile(
    r'\binclude!\(\s*concat!\(\s*env!\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*,\s*"([^"]+)"\s*\)\s*\)'
)
#: An out-of-line module declaration, which resolves next to the declaring file.
_OUT_OF_LINE_MOD = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*;", re.M)


def path_includes(root: Path, packages: list[Package]) -> list[Include]:
    """Every cross-package ``#[path]``/``include!`` among the tracked sources.

    Read with ``git grep`` over the working tree (which prek has made equal to
    the index), recursing into submodules, so it costs one pass over the
    tracked ``.rs`` files rather than a parse of each. Any git failure raises:
    an unreadable include map must fail the hook, never narrow it.
    """

    # `[[:space:]]`, not `\s`: this is `git grep -E`, so the pattern goes to the
    # platform's POSIX ERE engine, where `\s` is not an escape. glibc accepts it
    # as an extension and macOS reads it as a literal `s`, which turns the first
    # alternative into `#\[s*paths*=` and matches nothing -- while `include!\(`
    # keeps working, so the scan half-succeeds silently. The effect on a Mac was
    # that no cross-package `#[path]` include was ever found, and a lint in a
    # file another crate includes was not selected for at commit time.
    output = subprocess.run(
        ["git", "grep", "--recurse-submodules", "-I", "-z", "-n",
         "-E", r"#\[[[:space:]]*path[[:space:]]*=|include!\(", "--", "*.rs"],
        cwd=root, check=False, capture_output=True,
    )
    # `git grep` exits 1 when nothing matches, which is not a failure.
    if output.returncode not in (0, 1):
        raise subprocess.CalledProcessError(output.returncode, output.args, output.stdout, output.stderr)
    homes = {p.name: p.roots[0] for p in packages}
    # (including file, its owner, included target, target is a directory)
    edges: dict[tuple[str, str, str, bool], None] = {}
    for record in output.stdout.decode("utf-8", "surrogateescape").split("\n"):
        fields = record.split("\0")
        if len(fields) < 3:
            continue
        source, text = fields[0], "\0".join(fields[2:])
        if text.lstrip().startswith("//"):
            continue
        owner = owning_package(source, packages)
        literals = [(posixpath.dirname(source), m.group(1) or m.group(2)) for m in _RELATIVE_INCLUDE.finditer(text)]
        if owner is not None:
            literals += [(homes[owner], m.group(1).lstrip("/")) for m in _MANIFEST_INCLUDE.finditer(text)]
        for base, literal in literals:
            target = posixpath.normpath(posixpath.join(base, literal))
            if target.startswith("../") or target == ".." or posixpath.isabs(target):
                continue
            try:
                body = (root / target).read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            if _OUT_OF_LINE_MOD.search(body):
                edges[(source, owner or "", posixpath.dirname(target), True)] = None
            else:
                edges[(source, owner or "", target, False)] = None

    # A file that is itself included can include further files, which its
    # includers then compile too: propagate to a fixed point.
    compilers: dict[str, set[str]] = {}
    for source, owner, _, _ in edges:
        compilers.setdefault(source, {owner} if owner else set())
    changed = True
    while changed:
        changed = False
        for source in compilers:
            for other, _, target, is_dir in edges:
                if (is_dir and _within(source, target)) or source == target:
                    extra = compilers[other] - compilers[source]
                    if extra:
                        compilers[source] |= extra
                        changed = True

    found: dict[tuple[str, bool, str], None] = {}
    for source, _, target, is_dir in edges:
        native = owning_package(target, packages)
        for package in sorted(compilers[source]):
            if package != native:
                found[(target, is_dir, package)] = None
    return [Include(target, is_dir, package) for target, is_dir, package in found]


def _includers(path: str, includes: list[Include] | tuple[Include, ...]) -> set[str]:
    """The members that compile ``path`` through a cross-package include."""

    return {
        include.package
        for include in includes
        if (include.is_dir and _within(path, include.target)) or path == include.target
    }


def owning_package(path: str, packages: list[Package]) -> str | None:
    """The member whose deepest root contains ``path``, if any."""

    best: tuple[int, str] | None = None
    for package in packages:
        for root in package.roots:
            if root and _within(path, root):
                depth = root.count("/") + 1
                if best is None or depth > best[0]:
                    best = (depth, package.name)
    return best[1] if best else None


def reverse_closure(seeds: set[str], packages: list[Package]) -> set[str]:
    """``seeds`` plus every member that depends on one of them, transitively.

    The closure follows normal and build dependencies, and ends at a
    dev-dependency: the member using one is selected, since its tests compile
    the changed library, but its own library is unchanged, so its dependents
    are not. Following dev edges on tied this workspace's core crates into one
    cycle, and a change to any of them selected the same 106 of its 279
    members (issue #688).
    """

    dependents: dict[str, set[str]] = {p.name: set() for p in packages}
    test_users: dict[str, set[str]] = {p.name: set() for p in packages}
    for package in packages:
        for dependency in package.depends_on:
            dependents.setdefault(dependency, set()).add(package.name)
        for dependency in package.dev_depends_on:
            test_users.setdefault(dependency, set()).add(package.name)
    selected = set(seeds)
    queue = deque(seeds)
    while queue:
        for dependent in dependents.get(queue.popleft(), ()):
            if dependent not in selected:
                selected.add(dependent)
                queue.append(dependent)
    return selected | {user for name in selected for user in test_users.get(name, ())}


def _is_rust_input(path: str) -> bool:
    return path.endswith(".rs") or posixpath.basename(path) == "Cargo.toml"


def _in_foreign_package(path: str, root: Path) -> str | None:
    """The nearest enclosing non-root ``Cargo.toml`` directory, if any.

    A source under such a directory belongs to a crate that is not a member of
    this workspace (the ``PoC/`` crates, ones listed in ``[workspace].exclude``,
    the ``vendor/`` crates, an orphaned crate). No clippy run of this
    workspace lints it, but members can compile against it, see
    ``non_member_users``.
    """

    current = posixpath.dirname(path)
    while current:
        if (root / current / "Cargo.toml").is_file():
            return current
        current = posixpath.dirname(current)
    return None


@dataclass(frozen=True)
class NonMemberUse:
    """Which members compile a crate that is not a workspace member."""

    #: Who compiles it cannot be read: lint the whole workspace.
    full: bool
    members: frozenset[str] = frozenset()
    reason: str = ""


def working_lock_graph(
    root: Path, members: Iterable[str]
) -> _LockGraph:
    """The resolved graph of the working tree's ``Cargo.lock``.

    The working tree's lock is the one clippy compiles against; during a
    commit prek has made it equal to the index's. Raises ``LockDiffError``
    when it cannot be read or does not parse.
    """

    try:
        text = (root / LOCK_PATH).read_bytes().decode("utf-8")
    except (OSError, UnicodeDecodeError) as error:
        raise LockDiffError(f"cannot read {LOCK_PATH}: {error}") from error
    _, entries = _parse_lock(text)
    return _lock_graph(entries, frozenset(members))


def non_member_users(
    directory: str,
    root: Path,
    members: Iterable[str],
    graph: Callable[[], _LockGraph],
    manifest_changed: bool = False,
) -> NonMemberUse:
    """The members that compile the non-member crate whose manifest is in ``directory``.

    ``cargo metadata --no-deps`` lists members only, and a member reaches a
    non-member through a path dependency, a ``[patch]`` (a dependency that
    names a version, as every user of ``agent-client-protocol-schema`` does),
    another non-member or a registry crate that the patch redirects; only the
    lock records all of these. Cargo writes a path package to the lock as an
    entry with no ``source``, so the crate is found there by its manifest's
    name and version, and the members are those whose locked graph reaches it.
    A crate absent from the lock is one no member compiles (``PoC/``, crates
    in ``[workspace].exclude`` that nothing patches in), and selects nothing.

    When the path is the crate's own ``Cargo.toml`` (``manifest_changed``),
    any locked version matches: a version bump the lock does not follow yet
    still names the crate members compile, and their ``cargo clippy --locked``
    then refuses the stale lock instead of the hook linting nothing.

    ``graph`` returns ``working_lock_graph``, so the lock is parsed only when a
    non-member source is staged. A manifest or lock that cannot be read leaves
    the users unknown, which selects the whole workspace rather than nothing.
    """

    try:
        manifest = tomllib.loads((root / directory / "Cargo.toml").read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        return NonMemberUse(True, reason=f"cannot read {directory}/Cargo.toml ({error}) -> whole workspace")
    package = manifest.get("package")
    if package is None:
        # A nested workspace's root: no package any member can depend on.
        return NonMemberUse(False, reason=f"in {directory}, a virtual manifest outside the workspace -> not linted")
    name = package.get("name") if isinstance(package, dict) else None
    if not isinstance(name, str):
        return NonMemberUse(True, reason=f"{directory}/Cargo.toml names no package -> whole workspace")
    # An inherited (`version.workspace = true`) or absent version matches any
    # locked one, which can only widen the selection.
    version = package.get("version")
    version = version if isinstance(version, str) and not manifest_changed else None
    try:
        locked = graph()
    except LockDiffError as error:
        return NonMemberUse(True, reason=f"in {directory}, not a member; {error} -> whole workspace")
    targets = {
        key for key in locked
        if key[0] == name and len(key) == 3 and key[2] == "" and (version is None or key[1] == version)
    }
    users = frozenset(set().union(*_members_reaching(targets, locked).values()) & set(members))
    label = f"{name} {version}" if version else name
    if not users:
        return NonMemberUse(
            False, reason=f"in {directory} ({label}), which is not a workspace member and no member compiles -> not linted"
        )
    shown = sorted(users)
    listed = ", ".join(shown[:8]) + (f" and {len(shown) - 8} more" if len(shown) > 8 else "")
    return NonMemberUse(
        False, users, f"in {directory} ({label}), not a workspace member; compiled by {listed} (per {LOCK_PATH})"
    )


def select(
    paths: list[str],
    packages: list[Package],
    excludes: list[str] | tuple[str, ...] = (),
    root: Path = ROOT,
    includes: list[Include] | tuple[Include, ...] = (),
    lock: LockChange | None = None,
) -> Selection:
    """Decide what the pre-commit clippy run covers for ``paths``.

    ``lock`` is what the staged root ``Cargo.lock`` changes (``lock_change``);
    without it a staged ``Cargo.lock`` selects the whole workspace.
    """

    reasons: list[str] = []
    seeds: set[str] = set()
    full = False
    member_names = {p.name for p in packages}
    # Parsed once, and only when a non-member source needs it.
    graph_cache: list[_LockGraph] = []

    def graph() -> _LockGraph:
        if not graph_cache:
            graph_cache.append(working_lock_graph(root, member_names))
        return graph_cache[0]

    for raw in paths:
        path = _normalise(raw)
        if path == LOCK_PATH:
            if lock is None:
                reasons.append(f"{path}: change not computed -> whole workspace")
                full = True
            else:
                reasons.extend(f"{path}: {reason}" for reason in lock.reasons)
                full = full or lock.full
                seeds |= lock.members
            continue
        if path in GLOBAL_PATHS:
            reasons.append(f"{path}: affects every crate -> whole workspace")
            full = True
            continue
        if not _is_rust_input(path):
            continue
        includers = _includers(path, includes)
        if includers:
            reasons.append(f"{path}: compiled by {', '.join(sorted(includers))} through #[path]/include!")
            seeds |= includers
        owner = owning_package(path, packages)
        if owner is not None:
            seeds.add(owner)
            continue
        if includers:
            continue
        foreign = _in_foreign_package(path, root)
        if foreign is not None:
            use = non_member_users(foreign, root, member_names, graph, path == f"{foreign}/Cargo.toml")
            reasons.append(f"{path}: {use.reason}")
            full = full or use.full
            seeds |= use.members
            continue
        reasons.append(f"{path}: belongs to no package -> whole workspace")
        full = True

    if full:
        return Selection("workspace", reasons=tuple(reasons))
    if not seeds:
        return Selection("none", reasons=tuple(reasons))
    selected = reverse_closure(seeds, packages)
    reasons.append(
        "touched: " + ", ".join(sorted(seeds))
        + f"; with reverse dependencies: {len(selected)} of {len(member_names)} members"
    )
    return narrowed(selected, packages, excludes, reasons)


def narrowed(
    selected: set[str], packages: list[Package], excludes: Iterable[str], reasons: Iterable[str] = ()
) -> Selection:
    """The selection for the member set ``selected``, already closed over reverse dependencies.

    Drops the excluded packages (``-p`` takes no ``--exclude``), selects
    nothing when none is left, and promotes a set holding ``PROMOTION_SHARE``
    of the lintable members or more to the whole workspace. Shared with
    scripts/hooks/clippy-push-gate.py, which widens a selection before
    finishing it, so both apply the same promotion.
    """

    notes = list(reasons)
    lintable = {p.name for p in packages} - set(excludes)
    chosen = tuple(sorted(selected & lintable))
    if not chosen:
        notes.append("every selected package is excluded")
        return Selection("none", reasons=tuple(notes))
    if len(chosen) >= PROMOTION_SHARE * len(lintable):
        notes.append(
            f"the selection is {len(chosen)} of {len(lintable)} lintable members"
            f" (at least {PROMOTION_SHARE:.0%}) -> whole workspace"
        )
        return Selection("workspace", reasons=tuple(notes))
    return Selection("packages", chosen, tuple(notes))


def _normalise(path: str) -> str:
    return PurePosixPath(path.replace("\\", "/")).as_posix()


#: The workspace's lock file. Nested ``Cargo.lock`` files belong to crates
#: outside this workspace and are not hook inputs.
LOCK_PATH = "Cargo.lock"


@dataclass(frozen=True)
class LockChange:
    """What a staged ``Cargo.lock`` change selects."""

    #: The change could not be narrowed: lint the whole workspace.
    full: bool
    #: Workspace members whose resolved graph reaches a changed entry.
    members: frozenset[str] = frozenset()
    reasons: tuple[str, ...] = ()


class LockDiffError(Exception):
    """The lock change cannot be computed, so it must not narrow anything."""


#: A lock entry's identity. Workspace members are keyed by name alone, so a
#: member's own version bump reads as a change to that member rather than as
#: one package removed and another added.
_LockKey = tuple[str, ...]
#: Each lock entry's key mapped to its fingerprint and its resolved dependencies.
_LockGraph = dict[_LockKey, tuple[tuple[str, ...], frozenset[_LockKey]]]


@dataclass(frozen=True)
class _LockEntry:
    name: str
    version: str
    source: str
    checksum: str
    references: tuple[str, ...]
    #: Every other field, so a change to one the selector does not model
    #: still reads as a change to the entry.
    other: str


_MODELLED_FIELDS = frozenset({"name", "version", "source", "checksum", "dependencies"})


def _parse_lock(text: str) -> tuple[dict[str, object], list[_LockEntry]]:
    """The non-package top-level tables and the ``[[package]]`` entries."""

    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise LockDiffError(f"cannot parse: {error}") from error
    raw = data.get("package", [])
    if not isinstance(raw, list):
        raise LockDiffError("`package` is not an array of tables")
    entries = []
    for item in raw:
        if not isinstance(item, dict):
            raise LockDiffError("a `[[package]]` entry is not a table")
        name, version = item.get("name"), item.get("version")
        source, checksum = item.get("source", ""), item.get("checksum", "")
        references = item.get("dependencies", [])
        if not all(isinstance(v, str) for v in (name, version, source, checksum)) or not (
            isinstance(references, list) and all(isinstance(r, str) for r in references)
        ):
            raise LockDiffError(f"malformed `[[package]]` entry {item.get('name')!r}")
        other = repr(sorted((k, repr(v)) for k, v in item.items() if k not in _MODELLED_FIELDS))
        entries.append(_LockEntry(name, version, source, checksum, tuple(references), other))
    header = {key: value for key, value in data.items() if key != "package"}
    return header, entries


def _lock_graph(
    entries: list[_LockEntry], members: frozenset[str]
) -> _LockGraph:
    """Each entry's key mapped to its fingerprint and its resolved dependencies.

    A dependency reference is ``name``, ``name version`` or
    ``name version (source)``, as precise as the lock needs to make it
    unambiguous. Resolving it to a key means rewording a reference (``serde``
    becoming ``serde 1.0.1`` when a second ``serde`` appears) is not a change.
    """

    def key(entry: _LockEntry) -> _LockKey:
        if not entry.source and entry.name in members:
            return ("member", entry.name)
        return (entry.name, entry.version, entry.source)

    by_name: dict[str, list[_LockEntry]] = {}
    keys: set[_LockKey] = set()
    for entry in entries:
        if key(entry) in keys:
            raise LockDiffError(f"duplicate entry {entry.name} {entry.version}")
        keys.add(key(entry))
        by_name.setdefault(entry.name, []).append(entry)

    def resolve(reference: str) -> _LockKey:
        name, _, rest = reference.partition(" ")
        version, _, source = rest.partition(" ")
        candidates = [
            entry
            for entry in by_name.get(name, [])
            if (not version or entry.version == version)
            and (not source or f"({entry.source})" == source)
        ]
        if len(candidates) != 1:
            raise LockDiffError(f"dependency reference {reference!r} matches {len(candidates)} entries")
        return key(candidates[0])

    return {
        key(entry): (
            (entry.version, entry.source, entry.checksum, entry.other),
            frozenset(resolve(reference) for reference in entry.references),
        )
        for entry in entries
    }


def _members_reaching(
    targets: set[_LockKey], graph: _LockGraph
) -> dict[_LockKey, set[str]]:
    """For each target in ``graph``, the members whose dependency graph contains it."""

    dependents: dict[_LockKey, set[_LockKey]] = {}
    for node, (_, dependencies) in graph.items():
        for dependency in dependencies:
            dependents.setdefault(dependency, set()).add(node)
    found: dict[_LockKey, set[str]] = {}
    for target in targets & graph.keys():
        seen = {target}
        queue = deque([target])
        while queue:
            for dependent in dependents.get(queue.popleft(), ()):
                if dependent not in seen:
                    seen.add(dependent)
                    queue.append(dependent)
        found[target] = {node[1] for node in seen if node[0] == "member"}
    return found


def _describe(key: _LockKey) -> str:
    return key[1] if key[0] == "member" else f"{key[0]} {key[1]}"


def lock_change(old: str | None, new: str | None, members: Iterable[str]) -> LockChange:
    """What the change from lock text ``old`` to lock text ``new`` selects.

    ``old`` is None when HEAD has no lock (an initial commit, or HEAD has no
    ``Cargo.lock``), ``new`` is None when the index has none; either selects
    the whole workspace, as do text that does not parse and a change to
    anything outside the ``[[package]]`` entries (the lock ``version``, a
    ``[metadata]`` or ``[[patch.unused]]`` table).

    Otherwise the selection is every member whose resolved graph, in the old
    lock or the new one, contains an entry the change adds, removes, or
    changes in version, source, checksum, any other field or resolved
    dependencies, the member
    itself included. The lock records the graph of every target, feature and
    dependency kind (normal, build and dev), so it is never narrower than the
    graph one clippy run compiles. A changed entry no member reaches selects
    the whole workspace: a real dependency change never lints nothing.
    """

    names = frozenset(members)
    if old is None or new is None:
        side = "HEAD" if old is None else "the index"
        return LockChange(True, reasons=(f"{side} has no lock to compare -> whole workspace",))
    try:
        old_header, old_entries = _parse_lock(old)
        new_header, new_entries = _parse_lock(new)
        if old_header != new_header:
            changed_keys = sorted(k for k in old_header.keys() | new_header.keys()
                                  if old_header.get(k) != new_header.get(k))
            raise LockDiffError(f"lock {', '.join(changed_keys)} changed")
        old_graph = _lock_graph(old_entries, names)
        new_graph = _lock_graph(new_entries, names)
    except LockDiffError as error:
        return LockChange(True, reasons=(f"{error} -> whole workspace",))

    changed = {
        key for key in old_graph.keys() | new_graph.keys() if old_graph.get(key) != new_graph.get(key)
    }
    if not changed:
        return LockChange(False, reasons=("no [[package]] entry changed",))
    reach: dict[_LockKey, set[str]] = {key: set() for key in changed}
    for graph in (old_graph, new_graph):
        for key, found in _members_reaching(changed, graph).items():
            reach[key] |= found & names
    unreached = sorted(_describe(key) for key, found in reach.items() if not found)
    described = sorted(_describe(key) for key in changed)
    summary = ", ".join(described[:8]) + (f" and {len(described) - 8} more" if len(described) > 8 else "")
    if unreached:
        return LockChange(
            True,
            reasons=(f"changed {summary}; no member depends on {', '.join(unreached)} -> whole workspace",),
        )
    selected = frozenset().union(*reach.values())
    shown = sorted(selected)
    users = ", ".join(shown[:8]) + (f" and {len(shown) - 8} more" if len(shown) > 8 else "")
    return LockChange(False, selected, (f"changed {summary}; members depending on them: {users}",))


def _git_blob(root: Path, spec: str) -> str | None:
    """The UTF-8 text of blob ``spec`` (``HEAD:path``, ``:path``), or None."""

    result = subprocess.run(["git", "cat-file", "blob", spec], cwd=root, capture_output=True, check=False)
    if result.returncode != 0:
        return None
    try:
        return result.stdout.decode("utf-8")
    except UnicodeDecodeError:
        return None


def staged_lock_change(root: Path, members: Iterable[str]) -> LockChange:
    """``lock_change`` from ``HEAD:Cargo.lock`` to the index's ``Cargo.lock``.

    Both sides come from git, so the result is the commit's own. It is the
    change clippy checks only when the index changes the lock and the working
    tree holds the index's lock, as a commit's stash dance arranges; outside
    a commit (``prek run --files Cargo.lock``, ``--from-ref``) either can
    fail, and the whole workspace is selected. Any git failure reads as a
    missing side, which selects the whole workspace too.
    """

    head = subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        cwd=root, capture_output=True, check=False,
    )
    if head.returncode != 0:
        return LockChange(True, reasons=("no HEAD commit to compare -> whole workspace",))
    old, new = _git_blob(root, f"HEAD:{LOCK_PATH}"), _git_blob(root, f":{LOCK_PATH}")
    if old is not None and old == new:
        return LockChange(True, reasons=("the index does not change it -> whole workspace",))
    try:
        working = (root / LOCK_PATH).read_bytes().decode("utf-8")
    except (OSError, UnicodeDecodeError):
        working = None
    # A checkout with `core.autocrlf` holds the same lock with CRLF endings.
    if new is not None and (working is None or working.replace("\r\n", "\n") != new.replace("\r\n", "\n")):
        return LockChange(True, reasons=("the working tree's differs from the index's -> whole workspace",))
    return lock_change(old, new, members)


def staged_paths(root: Path) -> list[str]:
    """Every path the index changes against ``HEAD`` (added, modified or
    deleted; a rename counts as both sides), whatever prek's patterns hide.

    Before the first commit there is no ``HEAD``, and every staged path is new.
    """

    head = subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", "HEAD^{commit}"], cwd=root, capture_output=True, check=False
    )
    if head.returncode == 0:
        argv = ["git", "diff", "--cached", "--name-only", "--no-renames", "-z", "HEAD"]
    else:
        argv = ["git", "ls-files", "-z", "--cached"]
    output = subprocess.run(argv, cwd=root, check=True, capture_output=True).stdout.decode("utf-8", "surrogateescape")
    return [path for path in output.split("\0") if path]


def _needs_selection(path: str) -> bool:
    """Whether ``path`` can select anything (see ``select``); others are skipped."""

    path = _normalise(path)
    return path == LOCK_PATH or path in GLOBAL_PATHS or _is_rust_input(path)


def staged_deletions(root: Path) -> list[str]:
    """Paths the index deletes; renames count as a deletion plus an addition."""

    output = subprocess.run(
        ["git", "diff", "--cached", "--name-only", "--no-renames", "--diff-filter=D", "-z"],
        cwd=root,
        check=True,
        capture_output=True,
    ).stdout.decode("utf-8", "surrogateescape")
    return [path for path in output.split("\0") if path]


class MetadataError(RuntimeError):
    """`cargo metadata` failed; ``hint`` says what to do about it in one line."""

    def __init__(self, returncode: int, stderr: str, hint: str) -> None:
        super().__init__(f"cargo metadata exited with {returncode}: {hint}")
        self.returncode = returncode
        self.stderr = stderr
        self.hint = hint


def _gitlinks(root: Path) -> list[tuple[str, str]]:
    """The index's submodules as (path, recorded commit), or none when git cannot list them."""

    result = subprocess.run(["git", "ls-files", "--stage", "-z"], cwd=root, capture_output=True, check=False)
    if result.returncode != 0:
        return []
    links = []
    for record in result.stdout.decode("utf-8", "surrogateescape").split("\0"):
        if record.startswith("160000 "):
            header, _, path = record.partition("\t")
            links.append((path, header.split(" ")[1]))
    return links


def _submodule_in_sync(root: Path, path: str, commit: str) -> bool:
    """Whether the submodule at ``path`` is checked out at its recorded ``commit``."""

    directory = root / path
    if not (directory / ".git").exists():
        return False
    # Without GIT_DIR and the like, which a hook inherits and which name the
    # superproject whatever `-C` says.
    env = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
    result = subprocess.run(
        ["git", "-C", str(directory), "rev-parse", "--verify", "--quiet", "HEAD"],
        capture_output=True,
        check=False,
        env=env,
    )
    return result.returncode == 0 and result.stdout.decode().strip() == commit


def _relative_to_root(root: Path, path: str) -> str:
    """``path`` as cargo printed it, relative to the checkout when it lies inside.

    Compared canonically: cargo prints paths below its working directory,
    which may name the checkout through another spelling than ``root``.
    """

    path = path.replace("\\", "/")
    for base, candidate in ((str(root), path), (os.path.realpath(root), os.path.realpath(path))):
        base = base.replace("\\", "/").rstrip("/") + "/"
        candidate = candidate.replace("\\", "/")
        if candidate.startswith(base):
            return candidate[len(base):]
    return path


def metadata_failure_hint(root: Path, stderr: str) -> str:
    """One actionable line for a failed `cargo metadata`, from its stderr.

    The common cause in this repository is a checkout without the `platform`
    submodule: the root manifest lists members inside it, so cargo cannot
    read their manifests. A submodule is named when cargo's error quotes a
    path inside it that is missing (its directory is empty, or its checkout
    lacks the manifest cargo needs) and the submodule is not checked out at
    the commit the index records; the hint is then the command that checks
    it out. Any other failure, a path missing from a submodule that is
    checked out as recorded among them, is described by cargo's first error
    line.
    """

    quoted = [
        _relative_to_root(root, path)
        for path in re.findall(r"`([^`\n]+)`", stderr)
        # A glob (`referenced via `platform/crates/*``) is no path to test.
        if not any(c in path for c in "*?[")
    ]
    missing = [path for path in quoted if not posixpath.isabs(path) and not (root / path).exists()]
    blamed = [
        link
        for link, commit in _gitlinks(root)
        if any(path == link or path.startswith(link + "/") for path in missing)
        and not _submodule_in_sync(root, link, commit)
    ]
    if blamed:
        noun = "submodule" if len(blamed) == 1 else "submodules"
        command = " ".join(shlex.quote(link) for link in blamed)
        return f"initialise the {', '.join(blamed)} {noun}: git submodule update --init {command}"
    lines = [line.strip() for line in stderr.splitlines() if line.strip()]
    first = next((line for line in lines if line.startswith("error")), lines[0] if lines else None)
    return f"cargo metadata failed: {first}" if first else "cargo metadata failed with no error output"


def cargo_metadata(root: Path) -> dict[str, object]:
    """``cargo metadata --no-deps`` for ``root``; raises ``MetadataError`` with a hint on failure."""

    result = subprocess.run(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        cwd=root,
        check=False,
        capture_output=True,
    )
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", "replace")
        raise MetadataError(result.returncode, stderr, metadata_failure_hint(root, stderr))
    return json.loads(result.stdout)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exclude", action="append", default=[], metavar="PACKAGE")
    parser.add_argument(
        "--staged-deletions",
        action="store_true",
        help="also consider the paths the index deletes (prek never passes them)",
    )
    parser.add_argument(
        "--staged",
        action="store_true",
        help="also consider every path the index changes, including those prek's exclude patterns hide",
    )
    parser.add_argument(
        "--metadata-json",
        type=Path,
        help="read `cargo metadata --no-deps` output from this file instead of running cargo",
    )
    parser.add_argument("paths", nargs="*")
    args = parser.parse_args(argv)

    paths = list(args.paths)
    if args.staged_deletions:
        paths += staged_deletions(ROOT)
    if args.staged:
        paths += staged_paths(ROOT)
    # Order kept for the reasons printed; a path passed twice selects once.
    paths = list(dict.fromkeys(paths))
    if not any(_needs_selection(path) for path in paths):
        print("clippy-scope: no path is a Rust input -> nothing to lint", file=sys.stderr)
        print("")
        return 0
    if args.metadata_json is not None:
        metadata = json.loads(args.metadata_json.read_text(encoding="utf-8"))
    else:
        try:
            metadata = cargo_metadata(ROOT)
        except MetadataError as error:
            sys.stderr.write(error.stderr)
            print(f"clippy-scope: {error.hint}", file=sys.stderr)
            return 1
    packages = packages_from_metadata(metadata)
    if not packages:
        # Every path would read as foreign and the hook would lint nothing.
        print("clippy-scope: cargo metadata lists no workspace members", file=sys.stderr)
        return 1
    includes = path_includes(ROOT, packages)
    lock = None
    if LOCK_PATH in {_normalise(path) for path in paths}:
        lock = staged_lock_change(ROOT, (p.name for p in packages))
    selection = select(paths, packages, args.exclude, ROOT, includes, lock)
    for reason in selection.reasons:
        print(f"clippy-scope: {reason}", file=sys.stderr)
    if selection.mode == "packages":
        print(f"clippy-scope: linting {len(selection.packages)} package(s)", file=sys.stderr)
    print(" ".join(selection.cargo_args(args.exclude)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
