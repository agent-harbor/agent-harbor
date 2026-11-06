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
which prek never passes. Output, on stdout, one line of cargo package
arguments:

* ``--workspace --exclude X ...`` when a path can affect every crate (see
  ``GLOBAL_PATHS``), when a Rust source maps to no package but sits inside the
  workspace's own tree (it may be pulled in by ``#[path]`` or ``include!``),
  or when the selection already covers every member;
* ``-p A -p B ...`` for the touched packages and their reverse dependencies,
  minus the excluded ones (``--exclude`` is valid only with ``--workspace``);
  a package that compiles a file of another package through ``#[path]`` or
  ``include!`` counts as touched when that file is (see ``path_includes``);
* nothing, when no path is a Rust input, so the hook can skip.

Why each choice was made is printed to stderr.

A failure to compute the selection (cargo metadata, git) exits non-zero, and
the hook fails with it: an unknown selection is never read as "nothing".

Package ownership and dependency edges come from
``cargo metadata --no-deps``: every member's manifest directory, its targets'
source directories, and its path dependencies. ``--no-deps`` reads manifests
only; it does not resolve the registry graph, so it neither touches the
network nor rewrites Cargo.lock. ``--locked`` is passed anyway because
scripts/check_rust_gates_locked.py requires it on every cargo call a hook
reaches.
"""

from __future__ import annotations

import argparse
import json
import posixpath
import re
import subprocess
import sys
from collections import deque
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath


ROOT = Path(__file__).resolve().parents[2]

#: Repository-relative paths whose change can alter the lint result of every
#: crate, so any of them selects the whole workspace.
GLOBAL_PATHS = frozenset(
    {
        # Members, [workspace.lints], [workspace.dependencies], [patch] and
        # profiles all live here.
        "Cargo.toml",
        # A version change in a shared dependency can surface a lint anywhere.
        "Cargo.lock",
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
    #: Names of the workspace members this package depends on by path, of any
    #: dependency kind (normal, dev or build) and on any target.
    depends_on: frozenset[str] = field(default_factory=frozenset)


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
        for dependency in package.get("dependencies", []):
            path = dependency.get("path")
            if not path:
                continue
            owner = by_dir.get(_relative(str(path).replace("\\", "/"), root))
            if owner is not None and owner != package["name"]:
                depends_on.add(owner)
        result.append(Package(package["name"], tuple(roots), frozenset(depends_on)))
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

    output = subprocess.run(
        ["git", "grep", "--recurse-submodules", "-I", "-z", "-n",
         "-E", r"#\[\s*path\s*=|include!\(", "--", "*.rs"],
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
    """``seeds`` plus every member that depends on one of them, transitively."""

    dependents: dict[str, set[str]] = {p.name: set() for p in packages}
    for package in packages:
        for dependency in package.depends_on:
            dependents.setdefault(dependency, set()).add(package.name)
    selected = set(seeds)
    queue = deque(seeds)
    while queue:
        for dependent in dependents.get(queue.popleft(), ()):
            if dependent not in selected:
                selected.add(dependent)
                queue.append(dependent)
    return selected


def _is_rust_input(path: str) -> bool:
    return path.endswith(".rs") or posixpath.basename(path) == "Cargo.toml"


def _in_foreign_package(path: str, root: Path) -> str | None:
    """The nearest enclosing non-root ``Cargo.toml`` directory, if any.

    A source under such a directory belongs to a crate that is not a member of
    this workspace (the ``PoC/`` crates, ones listed in ``[workspace].exclude``,
    an orphaned crate). No clippy run of this workspace lints it, so it selects
    nothing rather than everything.
    """

    current = posixpath.dirname(path)
    while current:
        if (root / current / "Cargo.toml").is_file():
            return current
        current = posixpath.dirname(current)
    return None


def select(
    paths: list[str],
    packages: list[Package],
    excludes: list[str] | tuple[str, ...] = (),
    root: Path = ROOT,
    includes: list[Include] | tuple[Include, ...] = (),
) -> Selection:
    """Decide what the pre-commit clippy run covers for ``paths``."""

    reasons: list[str] = []
    seeds: set[str] = set()
    full = False
    for raw in paths:
        path = PurePosixPath(raw.replace("\\", "/")).as_posix()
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
            reasons.append(f"{path}: in {foreign}, which is not a workspace member -> not linted")
            continue
        reasons.append(f"{path}: belongs to no package -> whole workspace")
        full = True

    member_names = {p.name for p in packages}
    lintable = member_names - set(excludes)
    if full:
        return Selection("workspace", reasons=tuple(reasons))
    if not seeds:
        return Selection("none", reasons=tuple(reasons))
    selected = reverse_closure(seeds, packages)
    reasons.append(
        "touched: " + ", ".join(sorted(seeds))
        + f"; with reverse dependencies: {len(selected)} of {len(member_names)} members"
    )
    if lintable and lintable <= selected:
        reasons.append("the selection covers every member -> whole workspace")
        return Selection("workspace", reasons=tuple(reasons))
    chosen = tuple(sorted(selected & lintable))
    if not chosen:
        reasons.append("every selected package is excluded")
        return Selection("none", reasons=tuple(reasons))
    return Selection("packages", chosen, tuple(reasons))


def staged_deletions(root: Path) -> list[str]:
    """Paths the index deletes; renames count as a deletion plus an addition."""

    output = subprocess.run(
        ["git", "diff", "--cached", "--name-only", "--no-renames", "--diff-filter=D", "-z"],
        cwd=root,
        check=True,
        capture_output=True,
    ).stdout.decode("utf-8", "surrogateescape")
    return [path for path in output.split("\0") if path]


def cargo_metadata(root: Path) -> dict[str, object]:
    output = subprocess.run(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        cwd=root,
        check=True,
        stdout=subprocess.PIPE,
    ).stdout
    return json.loads(output)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exclude", action="append", default=[], metavar="PACKAGE")
    parser.add_argument(
        "--staged-deletions",
        action="store_true",
        help="also consider the paths the index deletes (prek never passes them)",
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
    if args.metadata_json is not None:
        metadata = json.loads(args.metadata_json.read_text(encoding="utf-8"))
    else:
        metadata = cargo_metadata(ROOT)
    packages = packages_from_metadata(metadata)
    if not packages:
        # Every path would read as foreign and the hook would lint nothing.
        print("clippy-scope: cargo metadata lists no workspace members", file=sys.stderr)
        return 1
    includes = path_includes(ROOT, packages)
    selection = select(paths, packages, args.exclude, ROOT, includes)
    for reason in selection.reasons:
        print(f"clippy-scope: {reason}", file=sys.stderr)
    if selection.mode == "packages":
        print(f"clippy-scope: linting {len(selection.packages)} package(s)", file=sys.stderr)
    print(" ".join(selection.cargo_args(args.exclude)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
