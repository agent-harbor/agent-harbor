#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The migration gates of specs/Database-Promotion-Gates.md: the commit hook,
# the range check of the promotion gate, and the release-tag check of the
# push hook.
#
# Why this exists
# ---------------
# The migration runner records a checksum of every migration file when it
# applies it and refuses to open a database whose file no longer matches
# ("was previously applied but has been modified"). Between 2026-02 and
# 2026-09 issued migrations were edited in place five separate times, and
# commit 401c94800 bricked every installation with a comment-only edit. The
# chain was flattened into one genesis migration and the checksum redefined
# over the *normalized* SQL (comments stripped, whitespace canonicalized,
# literals kept byte for byte), so explanatory comments can change without
# touching what any database recorded (docs/Database-Migrations.md).
#
# Which migrations may no longer change is defined by the spec
# (specs/Database-Promotion-Gates.md § Rules, § The freeze set): the
# **freeze set** is the set of migration files at the tip of `origin/dev`.
# Outside it (on branches and on `agents`) migrations change freely; inside
# it, only a registered flatten (§ The flatten) may delete them, and nothing
# may edit them beyond comments.
#
# Modes
# -----
# (no mode)            The `pre-commit` hook `migrations-append-only`. Static
#                      checks only, no network: file naming and up/down
#                      pairing, no duplicate version in the staged tree, both
#                      backends paired, and every file of the LOCALLY KNOWN
#                      freeze set (`--freeze-ref`, default `origin/dev` as
#                      last fetched) unchanged in normalized SQL unless the
#                      change is a registered flatten. A migration added by
#                      the commit whose version is not above the freeze set's
#                      maximum is reported as a warning only. Blocks the
#                      commit; prek honours `SKIP` for it like any local hook.
#
# --range B..H --target REF [--require-in REF]
#                      The range check of the required promotion gate
#                      (.github/workflows/migration-promotion-gate.yml). It
#                      compares TREES, not a staged diff: the tree of H (in CI
#                      the merge commit, so a merge of two checked parents is
#                      evaluated on its result) against REF's tip, the
#                      **frozen tree**. Frozen files and their manifest lines
#                      must be unchanged; added files must be above the frozen
#                      maximum of their root, unique across the roots of a
#                      store, pinned in the manifest and inside the statement
#                      allow-list (rules 1-3). `--require-in origin/dev` (the
#                      gate into `stable`) also requires every migration file
#                      of H to be on that tip, identical in normalized SQL.
#                      The mode never reads `SKIP`: CI calls this script
#                      directly, not through prek, so nothing can disable it.
#
# --release-tags REF [--remote NAME]
#                      The release-tag check (§ Release refs outside the dev
#                      gates). Every release tag (`v*`) that is an ancestor of
#                      REF and holds REF's genesis files is compared with
#                      REF's tree as if it were the frozen tree; each
#                      renumber, edit beyond comments or deletion of a tagged
#                      migration, and each added migration below a tag's
#                      newest version, is REPORTED unless the root is a
#                      registered flatten. With `--remote`, the remote's tags
#                      are fetched first, so stale local tags do not matter.
#                      Warns only: the exit status is 0 whatever it finds.
#
# --pre-push [REMOTE [URL]]
#                      The `pre-push` hook `migrations-release-tags`. For each
#                      pushed ref that is a release ref (release-refs.toml),
#                      runs the release-tag check of the pushed commit against
#                      the remote's tags, counting tags reachable from the
#                      remote's current value of the ref (which git passes the
#                      hook) as well as from the pushed commit. Push updates
#                      come from git's hook stdin (`<local ref> <local sha>
#                      <remote ref> <remote sha>` lines,
#                      https://git-scm.com/docs/githooks#_pre_push) or, under
#                      prek, which consumes that stdin itself, from the
#                      PRE_COMMIT_TO_REF / PRE_COMMIT_FROM_REF /
#                      PRE_COMMIT_REMOTE_BRANCH / PRE_COMMIT_REMOTE_NAME
#                      variables prek derives from it. Never blocks the push.
#
# --checksum FILE...   Prints the normalized SHA-384 of each file in the
#                      format of crates/ah-local-db/tests/fixtures/migration_checksums.sha384.
#
# `normalize_sql` below is a line-for-line port of
# `ah_local_db::migrations::normalize_migration_sql`
# (crates/ah-db-migrations/src/normalize.rs), where the rules are documented.
# Both implementations are run over `tests/fixtures/sql-normalization/` by
# their respective test suites; change them together.

import argparse
import hashlib
import os
import re
import subprocess
import sys
import tomllib
from collections.abc import Iterable
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


@dataclass(frozen=True)
class MigrationRoot:
    """One directory of migration files, as its runner resolves them.

    `store` groups the roots whose migrations land in one database, where no
    version may repeat (rule 2). `flattened` marks the roots a flatten
    replaces (§ The flatten, Scope); only they can be a registered flatten.
    """

    path: str
    # "sqlx": `<version>_<description>.up.sql` + `.down.sql`, as
    # `sqlx::migrate!` resolves them. "sequential": `<NNNN>_<description>.sql`.
    naming: str
    store: str
    backend: str
    flattened: bool


# Repository-relative directories governed by the policy. Keep in sync with
# `PINNED_MIGRATION_ROOTS` in crates/ah-local-db/tests/migration_policy.rs.
# A file belongs to a root only when it sits DIRECTLY in it (sqlx does not
# recurse), so `postgres/` is a root of its own.
ROOTS: tuple[MigrationRoot, ...] = (
    MigrationRoot("crates/ah-local-db/migrations", "sqlx", "local-sqlite", "sqlite", True),
    MigrationRoot("crates/ah-local-db/migrations/postgres", "sqlx", "local-postgres", "postgres", True),
    # Its tables live in daemon.sqlite, so it shares the SQLite store; it has
    # no tracking table and is never flattened.
    MigrationRoot("crates/ah-notification-routing/migrations", "sequential", "local-sqlite", "sqlite", False),
)
ROOTS_BY_PATH = {root.path: root for root in ROOTS}
# Both backends move together (docs/Database-Migrations.md rule 4).
PAIRED_BACKEND_ROOTS = ("crates/ah-local-db/migrations", "crates/ah-local-db/migrations/postgres")

MANIFEST_PATH = "crates/ah-local-db/tests/fixtures/migration_checksums.sha384"
RETIRED_GENESES_PATH = "crates/ah-local-db/tests/fixtures/retired_geneses.toml"
LINEAGE_SNAPSHOT_DIR = "crates/ah-local-db/tests/fixtures/schema"
RELEASE_REFS_PATH = "release-refs.toml"
GENESIS_DESCRIPTION = "genesis"

DEFAULT_FREEZE_REF = "origin/dev"
RELEASE_TAG_GLOB = "v*"
# Where `--remote` fetches the remote's tags and the pushed branch, so the
# user's own tags and remote-tracking branches are never overwritten.
PRIVATE_REF_NAMESPACE = "refs/ah-migration-hooks"
ZERO_OID = re.compile(r"^0+$")

COMMIT_HOOK = "migrations-append-only"
RANGE_CHECK = "migration-promotion-gate"
RELEASE_TAG_CHECK = "migrations-release-tags"

FREEZE_POLICY = (
    "Migrations in the freeze set (the files at the tip of origin/dev) are frozen\n"
    "(specs/Database-Promotion-Gates.md § Rules, docs/Database-Migrations.md rule 6):\n"
    "  * never renumber, rename, delete or edit one beyond its comments and whitespace;\n"
    "    the runner validates the checksum of the NORMALIZED SQL of every applied migration\n"
    "    on each open, so a changed statement makes every released database refuse to start;\n"
    "  * ship schema changes as a NEW migration whose version is above every version in\n"
    "    the freeze set, in both backends, and pin it in\n"
    "    crates/ah-local-db/tests/fixtures/migration_checksums.sha384 (`python3\n"
    "    scripts/hooks/check-migrations-append-only.py --checksum <files>`);\n"
    "  * the one sanctioned rewrite of a frozen migration is a registered flatten\n"
    "    (specs/Database-Promotion-Gates.md § The flatten).\n"
    "Migrations outside the freeze set (only on your branch or on agents) may be rewritten\n"
    "freely; recompute their manifest lines."
)

RELEASE_TAG_POLICY = (
    "While agents is a release ref, a change that renumbers, edits beyond comments or deletes\n"
    "a migration a released build contains, or adds one below that build's newest version,\n"
    "strands that build's databases unless the same push is a registered flatten\n"
    "(docs/Database-Migrations.md rule 6; specs/Database-Promotion-Gates.md § Release refs\n"
    "outside the dev gates). Restore the released migrations and renumber your new ones above\n"
    "them, or make this push a registered flatten whose commit message cites the operator's\n"
    "decision of 2026-10-25 and names the affected builds. This check cannot see untagged\n"
    "fleet pins: check those yourself. The push proceeds; this is a warning."
)

# ---------------------------------------------------------------------------
# SQL normalization (port of ah_local_db::migrations::normalize_migration_sql)
# ---------------------------------------------------------------------------

# Whitespace outside literals: space, tab, LF, CR, VT, FF. ASCII only, on
# purpose, so this cannot drift from the Rust implementation.
SQL_WHITESPACE = frozenset(" \t\n\r\x0b\x0c")


def _continues_identifier(ch: str) -> bool:
    """A character that can continue an unquoted identifier: ASCII
    alphanumerics, `_`, `$` and everything non-ASCII."""
    return ch.isascii() and ch.isalnum() or ch == "_" or ch == "$" or ord(ch) >= 0x80


def _end_of_doubled_quote(sql: str, start: int, quote: str) -> int:
    """End (exclusive) of a literal opened by `quote` at `start`, where a
    doubled quote is an escaped one; the end of input when unterminated."""
    n = len(sql)
    j = start + 1
    while j < n:
        if sql[j] == quote:
            if j + 1 < n and sql[j + 1] == quote:
                j += 2
                continue
            return j + 1
        j += 1
    return n


def _end_of_escape_string(sql: str, quote: int) -> int:
    """End (exclusive) of a PostgreSQL `E'...'` string whose quote is at
    `quote`: backslash escapes and doubled quotes."""
    n = len(sql)
    j = quote + 1
    while j < n:
        ch = sql[j]
        if ch == "\\":
            j += 2
        elif ch == "'":
            if j + 1 < n and sql[j + 1] == "'":
                j += 2
                continue
            return j + 1
        else:
            j += 1
    return n


def _dollar_tag_end(sql: str, start: int) -> int | None:
    """End (exclusive) of a `$tag$` opener at `start`, if it is one."""
    n = len(sql)
    j = start + 1
    if j < n and (sql[j].isascii() and sql[j].isalpha() or sql[j] == "_"):
        j += 1
        while j < n and (sql[j].isascii() and sql[j].isalnum() or sql[j] == "_"):
            j += 1
    return j + 1 if j < n and sql[j] == "$" else None


def _literal_end(sql: str, i: int) -> int | None:
    """When a literal or quoted identifier starts at `i`, its end
    (exclusive); otherwise None. Shared by the normalizer and the statement
    splitter so both agree on what is quoted."""
    ch = sql[i]
    n = len(sql)
    nxt = sql[i + 1] if i + 1 < n else None
    after_identifier = i > 0 and _continues_identifier(sql[i - 1])
    if ch in ("'", '"', "`"):
        return _end_of_doubled_quote(sql, i, ch)
    if ch == "[":
        k = sql.find("]", i + 1)
        return n if k < 0 else k + 1
    if ch in ("E", "e") and nxt == "'" and not after_identifier:
        return _end_of_escape_string(sql, i + 1)
    if ch == "$" and not after_identifier:
        tag_end = _dollar_tag_end(sql, i)
        if tag_end is not None:
            tag = sql[i:tag_end]
            k = sql.find(tag, tag_end)
            return n if k < 0 else k + len(tag)
    return None


def normalize_sql(sql: str) -> str:
    """Comments removed, inter-token whitespace collapsed to one space, edges
    trimmed; string literals, E-strings, dollar-quoted strings and quoted
    identifiers (`"`, backtick, `[]`) copied verbatim. Block comments do not
    nest; an unterminated comment or literal runs to the end of the input.
    See `normalize_migration_sql` in crates/ah-db-migrations/src/normalize.rs for
    the rationale behind every rule."""
    n = len(sql)
    out: list[str] = []
    pending_space = False
    i = 0

    def emit(start: int, end: int) -> None:
        nonlocal pending_space
        if pending_space and out:
            out.append(" ")
        pending_space = False
        out.append(sql[start:end])

    while i < n:
        ch = sql[i]
        nxt = sql[i + 1] if i + 1 < n else None
        if ch in SQL_WHITESPACE:
            pending_space = True
            i += 1
        elif ch == "-" and nxt == "-":
            pending_space = True
            k = sql.find("\n", i + 2)
            i = n if k < 0 else k
        elif ch == "/" and nxt == "*":
            pending_space = True
            k = sql.find("*/", i + 2)
            i = n if k < 0 else k + 2
        else:
            end = _literal_end(sql, i)
            if end is None:
                end = i + 1
            emit(i, end)
            i = end
    return "".join(out)


def sql_checksum(sql: str) -> str:
    """Lowercase hex SHA-384 of the normalized SQL, as recorded by the runner
    and pinned in migration_checksums.sha384."""
    return hashlib.sha384(normalize_sql(sql).encode("utf-8")).hexdigest()


# ---------------------------------------------------------------------------
# Migration files and trees
# ---------------------------------------------------------------------------


def root_of(path: str) -> MigrationRoot | None:
    """The root `path` sits directly in, if any."""
    directory, sep, _ = path.rpartition("/")
    return ROOTS_BY_PATH.get(directory) if sep else None


def is_migration_path(path: str) -> bool:
    """A `.sql` file directly in a migration root."""
    return path.endswith(".sql") and root_of(path) is not None


def version_of(path: str) -> int | None:
    """The numeric `<version>_` prefix of a migration file name, if any."""
    name = path.rsplit("/", 1)[-1]
    version, sep, _ = name.partition("_")
    if not sep or not version.isdigit():
        return None
    return int(version)


@dataclass(frozen=True)
class MigrationFile:
    path: str
    root: MigrationRoot
    version: int
    description: str
    # "up", "down" (sqlx roots) or "single" (sequential roots).
    kind: str
    # Normalized checksum; None when the file is not UTF-8.
    checksum: str | None

    @property
    def applies(self) -> bool:
        """Whether the runner applies this file going forward (the statement
        allow-list covers these; down files only revert)."""
        return self.kind != "down"


def parse_migration_name(root: MigrationRoot, path: str) -> tuple[int, str, str] | str:
    """(version, description, kind) of a `.sql` file in `root`, or a problem."""
    name = path.rsplit("/", 1)[-1]
    version, sep, rest = name.partition("_")
    if not sep or not version.isdigit():
        return "file name must be `<version>_<description>`"
    if root.naming == "sqlx":
        for suffix, kind in ((".up.sql", "up"), (".down.sql", "down")):
            if rest.endswith(suffix) and len(rest) > len(suffix):
                return int(version), rest[: -len(suffix)], kind
        return "file name must end in `.up.sql` or `.down.sql`, with a description before it"
    if len(rest) <= len(".sql"):
        return "file name must be `<version>_<description>.sql`"
    return int(version), rest[: -len(".sql")], "single"


class BlobReader:
    """Reads blobs through one `git cat-file --batch` process and caches the
    normalized checksum per blob id, so the many trees of the release-tag
    check, which share most files, read each distinct blob once."""

    def __init__(self) -> None:
        self._process: subprocess.Popen[bytes] | None = None
        self._blobs: dict[str, bytes] = {}
        self._checksums: dict[str, str | None] = {}

    def read(self, oid: str) -> bytes:
        cached = self._blobs.get(oid)
        if cached is not None:
            return cached
        if self._process is None:
            self._process = subprocess.Popen(
                ["git", "cat-file", "--batch"],
                cwd=ROOT,
                env=git_env(),
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
            )
        assert self._process.stdin is not None and self._process.stdout is not None
        self._process.stdin.write(f"{oid}\n".encode())
        self._process.stdin.flush()
        header = self._process.stdout.readline().decode().split()
        if len(header) != 3 or header[1] != "blob":
            raise GitError(f"git cat-file cannot read blob {oid}: {' '.join(header)}")
        data = self._process.stdout.read(int(header[2]))
        self._process.stdout.read(1)
        self._blobs[oid] = data
        return data

    def checksum(self, oid: str) -> str | None:
        if oid not in self._checksums:
            try:
                text = self.read(oid).decode("utf-8")
            except UnicodeDecodeError:
                self._checksums[oid] = None
            else:
                self._checksums[oid] = sql_checksum(text)
        return self._checksums[oid]

    def close(self) -> None:
        if self._process is not None:
            assert self._process.stdin is not None
            self._process.stdin.close()
            self._process.wait()
            self._process = None


class GitError(Exception):
    """A git command failed or returned something unexpected."""


# The variables through which an inherited environment tells git WHICH
# repository, index or object store to use instead of discovering them from
# the working directory (git(1), "ENVIRONMENT VARIABLES" -> "The Git
# Repository", https://git-scm.com/docs/git#_the_git_repository). The same
# list as `REPOSITORY_LOCATING_GIT_ENV` in crates/ah-repo/src/test_helpers.rs,
# plus `GIT_PREFIX`, which git exports to hooks alongside them and which is
# relative to the committing repository's top level, not to ROOT's.
REPOSITORY_LOCATING_GIT_ENV: tuple[str, ...] = (
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_PREFIX",
)

_git_env_cache: dict[tuple[str, tuple[str | None, ...]], dict[str, str]] = {}


def git_env() -> dict[str, str]:
    """The environment every git process of this hook runs with: ROOT's own
    repository, never one an inherited variable names.

    Git exports `GIT_INDEX_FILE` to a `pre-commit` hook (`.git/index`
    RELATIVE to the committing repository's top level for a plain commit; the
    absolute temporary index `<git dir>/next-index-<pid>.lock` for
    `git commit --only`, `<git dir>/index.lock` for `-a`/`-i`), and also
    `GIT_DIR` when the checkout's `.git` is a file (a submodule or a linked
    worktree). Those name the repository that RAN the hook, which is not
    always ROOT: prek in workspace mode runs a nested project's hooks (the
    `platform` submodule, whose wrapper loads this module and re-roots ROOT
    there) with `cwd` set to that project and the parent's environment
    inherited. `cwd=ROOT` does not undo that, because git believes the
    explicit variables. Observed 2026-12-15: every commit in agent-harbor
    failed in platform's copy of this gate, with `.git/index: index file open
    failed: Not a directory` (the parent's relative `.git/index`, resolved in
    platform, where `.git` is a file) or, for `--only`, with every platform
    migration reported `deleted` (platform's paths looked up in the parent's
    temporary index).

    So every repository-locating variable is removed and git discovers ROOT's
    repository from the working directory, which is exactly what an inherited
    `GIT_DIR` would have said when it was ROOT's own. `GIT_INDEX_FILE` alone
    may be put back, as an absolute path (a relative one resolved against
    ROOT, as a git process started in ROOT would resolve it). The index is
    the one the commit in progress is made from, so when it is ROOT's,
    checking any other index lets the commit through unchecked: `--only`
    commits from a temporary index the real one does not match, and so does
    `GIT_INDEX_FILE=<file> git commit`. The rule (`_inherited_index_of_root`):
      1. A file directly inside ROOT's own git directory (as discovered
         without the inherited variables) is ROOT's: honoured. Every index
         git creates for a commit lives there (`index`, `index.lock`,
         `next-index-<pid>.lock`), in every layout: a `.git` directory, a
         submodule's `.git/modules/<name>`, a linked worktree's
         `.git/worktrees/<name>`, a `--separate-git-dir`.
      2. A path that names no file from ROOT is dropped: git writes the index
         before it runs the hook, so such a path was meant for another top
         level (the parent's relative `.git/index`, resolved where `.git` is
         a file).
      3. A file directly inside ANOTHER repository's git directory is that
         repository's index: dropped. This is the nested case of `--only`
         and of a parent that is a submodule or linked worktree.
      4. Any other existing file is an index the committer placed outside
         every git directory (`GIT_INDEX_FILE=/tmp/idx git commit`, whose
         `-a` lock git puts beside it): honoured. Nothing ties it to ROOT,
         but nothing ties it to another repository either, and the two ways
         of being wrong are not symmetric: honouring a foreign one makes the
         gate refuse loudly (none of ROOT's migrations are in it), while
         dropping ROOT's own would pass a frozen deletion it holds silently.
    """
    inherited = tuple(os.environ.get(name) for name in REPOSITORY_LOCATING_GIT_ENV)
    key = (str(ROOT), inherited)
    cached = _git_env_cache.get(key)
    if cached is not None:
        return dict(cached)
    env = {name: value for name, value in os.environ.items() if name not in REPOSITORY_LOCATING_GIT_ENV}
    index_file = os.environ.get("GIT_INDEX_FILE")
    if index_file:
        index_path = _inherited_index_of_root(index_file, env)
        if index_path is not None:
            env["GIT_INDEX_FILE"] = index_path
    _git_env_cache[key] = env
    return dict(env)


def _is_git_directory(path: str, env: dict[str, str]) -> bool:
    """Whether git accepts `path` itself as a repository's git directory
    (a `.git` directory, a bare repository, `.git/modules/<name>`,
    `.git/worktrees/<name>`), asked of git rather than guessed from its
    contents."""
    result = subprocess.run(
        ["git", f"--git-dir={path}", "rev-parse", "--absolute-git-dir"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    return result.returncode == 0


def _same_directory(a: str, b: str) -> bool:
    """Whether two paths name the same directory, by inode rather than by
    spelling (symbolic links, and the case-insensitive file systems of macOS
    and Windows, give one directory many spellings)."""
    try:
        return os.path.samefile(a, b)
    except OSError:
        return False


def _inherited_index_of_root(index_file: str, env: dict[str, str]) -> str | None:
    """The absolute path of an inherited `GIT_INDEX_FILE` when it is ROOT's
    index, else None; `env` is the environment without the inherited
    repository-locating variables. The rule is documented on `git_env`."""
    result = subprocess.run(
        ["git", "rev-parse", "--absolute-git-dir"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise GitError(f"git rev-parse --absolute-git-dir failed in {ROOT}: {result.stderr.strip()}")
    own_git_dir = result.stdout.strip()
    index_path = os.path.abspath(os.path.join(ROOT, index_file))
    index_dir = os.path.dirname(index_path)
    if _same_directory(index_dir, own_git_dir):
        return index_path
    if not os.path.isfile(index_path):
        return None
    if _is_git_directory(index_dir, env):
        return None
    return index_path


def git(*args: str, check: bool = True) -> str:
    result = subprocess.run(
        ["git", *args], cwd=ROOT, env=git_env(), capture_output=True, text=True, check=False
    )
    if check and result.returncode != 0:
        raise GitError(f"git {' '.join(args)} failed: {result.stderr.strip()}")
    return result.stdout


def resolve_commit(rev: str) -> str | None:
    out = git("rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}", check=False).strip()
    return out or None


# The paths a tree is listed for: the roots, the manifest, the retired-genesis
# list and the snapshot directory. Nothing else is read.
TREE_PATHS: tuple[str, ...] = (
    *(f"{root.path}/" for root in ROOTS),
    MANIFEST_PATH,
    RETIRED_GENESES_PATH,
    f"{LINEAGE_SNAPSHOT_DIR}/",
)


@dataclass
class Tree:
    """The migration-relevant files of one tree: a commit or the index."""

    label: str
    # path -> (mode, blob id)
    entries: dict[str, tuple[str, str]]
    reader: BlobReader
    # Index entries in a conflicted state (stage != 0).
    unmerged: list[str] = field(default_factory=list)
    _files: dict[str, dict[str, MigrationFile]] = field(default_factory=dict)

    @classmethod
    def of_commit(cls, rev: str, reader: BlobReader, label: str | None = None) -> "Tree":
        listing = git("ls-tree", "-r", "-z", "--full-tree", rev, "--", *TREE_PATHS)
        entries: dict[str, tuple[str, str]] = {}
        for record in listing.split("\0"):
            if not record:
                continue
            meta, _, path = record.partition("\t")
            mode, kind, oid = meta.split()
            if kind == "blob":
                entries[path] = (mode, oid)
        return cls(label or rev, entries, reader)

    @classmethod
    def of_index(cls, reader: BlobReader) -> "Tree":
        listing = git("ls-files", "-s", "-z", "--", *TREE_PATHS)
        entries: dict[str, tuple[str, str]] = {}
        unmerged: list[str] = []
        for record in listing.split("\0"):
            if not record:
                continue
            meta, _, path = record.partition("\t")
            mode, oid, stage = meta.split()
            if stage != "0":
                unmerged.append(path)
                continue
            entries[path] = (mode, oid)
        return cls("the staged index", entries, reader, unmerged=sorted(set(unmerged)))

    def blob(self, path: str) -> bytes | None:
        entry = self.entries.get(path)
        return None if entry is None else self.reader.read(entry[1])

    def has(self, path: str) -> bool:
        return path in self.entries

    def files(self, root: MigrationRoot) -> dict[str, MigrationFile]:
        """Every well-named `.sql` file directly in `root`."""
        if root.path not in self._files:
            found: dict[str, MigrationFile] = {}
            for path, (_, oid) in self.entries.items():
                if root_of(path) is not root or not path.endswith(".sql"):
                    continue
                parsed = parse_migration_name(root, path)
                if isinstance(parsed, str):
                    continue
                version, description, kind = parsed
                found[path] = MigrationFile(path, root, version, description, kind, self.reader.checksum(oid))
            self._files[root.path] = found
        return self._files[root.path]

    def versions(self, root: MigrationRoot) -> set[int]:
        return {f.version for f in self.files(root).values()}

    def genesis(self, root: MigrationRoot) -> MigrationFile | None:
        """The lowest-version file that applies (the genesis of a flattened
        root), or None for an empty root."""
        applying = [f for f in self.files(root).values() if f.applies]
        return min(applying, key=lambda f: f.version) if applying else None

    def manifest(self) -> dict[str, str]:
        """path -> pinned checksum, from the checksum manifest."""
        data = self.blob(MANIFEST_PATH)
        if data is None:
            return {}
        pinned: dict[str, str] = {}
        for line in data.decode("utf-8", errors="replace").splitlines():
            if not line.strip() or line.startswith("#"):
                continue
            checksum, sep, path = line.partition("  ")
            if sep:
                pinned[path] = checksum
        return pinned


# ---------------------------------------------------------------------------
# Static checks of one tree
# ---------------------------------------------------------------------------


def tree_problems(tree: Tree) -> list[str]:
    """Problems that make a tree self-inconsistent, whatever its history:
    naming and up/down pairing, duplicate versions in a root or across the
    roots of a store, both backends paired, non-UTF-8 and symbolic links."""
    problems = [f"unmerged {path} (resolve the conflict first)" for path in tree.unmerged]
    for path, (mode, _) in sorted(tree.entries.items()):
        root = root_of(path)
        if root is None or not path.endswith(".sql"):
            continue
        if mode == "120000":
            problems.append(f"symlink  {path} (commit the migration file itself)")
            continue
        parsed = parse_migration_name(root, path)
        if isinstance(parsed, str):
            problems.append(f"misnamed {path} ({parsed})")
    store_versions: dict[str, dict[int, str]] = {}
    for root in ROOTS:
        files = tree.files(root)
        for f in sorted(files.values(), key=lambda f: f.path):
            if f.checksum is None:
                problems.append(f"invalid  {f.path} (not valid UTF-8)")
        descriptions: dict[int, set[str]] = {}
        kinds: dict[tuple[int, str], set[str]] = {}
        for f in files.values():
            descriptions.setdefault(f.version, set()).add(f.description)
            kinds.setdefault((f.version, f.description), set()).add(f.kind)
        for version, names in sorted(descriptions.items()):
            if len(names) > 1:
                problems.append(
                    f"duplicate version {version} in {root.path}: {', '.join(sorted(names))}"
                )
        if root.naming == "sqlx":
            for (version, description), present in sorted(kinds.items()):
                missing = {"up", "down"} - present
                for kind in sorted(missing):
                    problems.append(
                        f"unpaired {root.path}/{version}_{description}: no `.{kind}.sql` file"
                    )
        seen = store_versions.setdefault(root.store, {})
        for version in sorted(descriptions):
            other = seen.get(version)
            if other is not None and other != root.path:
                problems.append(
                    f"duplicate version {version} in {other} and {root.path}, which share a database"
                )
            seen.setdefault(version, root.path)
    first, second = (ROOTS_BY_PATH[path] for path in PAIRED_BACKEND_ROOTS)
    pairs = [
        {(f.version, f.description) for f in tree.files(root).values()} for root in (first, second)
    ]
    for (version, description) in sorted(pairs[0] - pairs[1]):
        problems.append(f"unpaired backend: {first.path}/{version}_{description} has no {second.backend} twin in {second.path}")
    for (version, description) in sorted(pairs[1] - pairs[0]):
        problems.append(f"unpaired backend: {second.path}/{version}_{description} has no {first.backend} twin in {first.path}")
    return problems


# ---------------------------------------------------------------------------
# Flatten registration (specs/Database-Promotion-Gates.md § The flatten)
# ---------------------------------------------------------------------------

CHECKSUM_RE = re.compile(r"^[0-9a-f]{96}$")


@dataclass(frozen=True)
class RetiredGenesis:
    """One entry of retired_geneses.toml: a retired genesis of one root."""

    root: str
    version: int
    normalized_checksums: tuple[str, ...]
    raw_checksums: tuple[str, ...]


def parse_retired_geneses(data: bytes | None) -> list[RetiredGenesis]:
    """Parse retired_geneses.toml strictly; raise ValueError on anything the
    format (specs/Database-Promotion-Gates.md § The flatten, item 3) does not
    allow, so a malformed list can never register a flatten."""
    if data is None:
        return []
    try:
        document = tomllib.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise ValueError(f"{RETIRED_GENESES_PATH} is not valid TOML: {error}") from error
    unknown = set(document) - {"retired"}
    if unknown:
        raise ValueError(f"{RETIRED_GENESES_PATH}: unknown top-level keys {sorted(unknown)}")
    entries = document.get("retired", [])
    if not isinstance(entries, list):
        raise ValueError(f"{RETIRED_GENESES_PATH}: `retired` must be an array of tables")
    parsed: list[RetiredGenesis] = []
    for index, entry in enumerate(entries):
        where = f"{RETIRED_GENESES_PATH}: [[retired]] #{index + 1}"
        if not isinstance(entry, dict):
            raise ValueError(f"{where} is not a table")
        unknown = set(entry) - {"root", "version", "normalized_checksums", "raw_checksums"}
        if unknown:
            raise ValueError(f"{where}: unknown keys {sorted(unknown)}")
        root = entry.get("root")
        if root not in ROOTS_BY_PATH or not ROOTS_BY_PATH[root].flattened:
            raise ValueError(f"{where}: `root` must name a flattened migration root, got {root!r}")
        version = entry.get("version")
        if not isinstance(version, int) or isinstance(version, bool) or version <= 0:
            raise ValueError(f"{where}: `version` must be a positive integer")
        lists: dict[str, tuple[str, ...]] = {}
        for key, required in (("normalized_checksums", True), ("raw_checksums", False)):
            values = entry.get(key, [])
            if not isinstance(values, list) or not all(
                isinstance(v, str) and CHECKSUM_RE.match(v) for v in values
            ):
                raise ValueError(f"{where}: `{key}` must be a list of 96-digit lowercase hex SHA-384s")
            if required and not values:
                raise ValueError(f"{where}: `{key}` must not be empty")
            lists[key] = tuple(values)
        parsed.append(RetiredGenesis(root, version, lists["normalized_checksums"], lists["raw_checksums"]))
    return parsed


def lineage_snapshot_path(version: int, backend: str) -> str:
    """The lineage snapshot a flatten keeps for the retired genesis `version`:
    the normalized catalog the retired chain produced on `backend`."""
    return f"{LINEAGE_SNAPSHOT_DIR}/lineage-{version}-{backend}.snapshot"


@dataclass
class FlattenStatus:
    # The head removed frozen files of the root (a flatten was attempted).
    attempted: bool
    # Every registration condition holds.
    registered: bool
    # Why an attempted flatten is not registered.
    missing: list[str]


def flatten_status(frozen: Tree, head: Tree, root: MigrationRoot) -> FlattenStatus:
    """Whether `head` is a registered flatten of `root` relative to `frozen`.

    Registered when, for that root: the head holds exactly one genesis (a
    `<V>_genesis` migration), it is the lowest version and above every version
    of the frozen tree; retired_geneses.toml at the head lists the frozen
    genesis version with the normalized checksum of the frozen genesis file;
    and the lineage snapshot of the frozen genesis is present.
    """
    frozen_files = frozen.files(root)
    head_files = head.files(root)
    attempted = any(path not in head_files for path in frozen_files)
    if not attempted or not root.flattened:
        return FlattenStatus(attempted, False, [] if not attempted else ["this root is never flattened"])
    missing: list[str] = []
    frozen_genesis = frozen.genesis(root)
    geneses = sorted({f.version for f in head_files.values() if f.description == GENESIS_DESCRIPTION})
    head_genesis = head.genesis(root)
    if len(geneses) != 1:
        missing.append(f"the head must hold exactly one genesis migration, it holds {len(geneses)}")
    elif head_genesis is None or head_genesis.version != geneses[0]:
        missing.append("the new genesis must be the lowest version of the root")
    elif frozen_files and geneses[0] <= max(f.version for f in frozen_files.values()):
        missing.append(
            f"the new genesis {geneses[0]} must be above every version at the target "
            f"({max(f.version for f in frozen_files.values())})"
        )
    if frozen_genesis is None:
        missing.append("the target has no genesis to retire")
    else:
        try:
            retired = parse_retired_geneses(head.blob(RETIRED_GENESES_PATH))
        except ValueError as error:
            missing.append(str(error))
        else:
            listed = [r for r in retired if r.root == root.path and r.version == frozen_genesis.version]
            if not listed:
                missing.append(
                    f"{RETIRED_GENESES_PATH} must list version {frozen_genesis.version} of {root.path}"
                )
            elif not any(frozen_genesis.checksum in r.normalized_checksums for r in listed):
                missing.append(
                    f"{RETIRED_GENESES_PATH} must list the normalized checksum "
                    f"{frozen_genesis.checksum} of {frozen_genesis.path}"
                )
        snapshot = lineage_snapshot_path(frozen_genesis.version, root.backend)
        if not head.has(snapshot):
            missing.append(f"the lineage snapshot {snapshot} must be present")
    return FlattenStatus(True, not missing, missing)


# ---------------------------------------------------------------------------
# Tree comparison
# ---------------------------------------------------------------------------


def frozen_file_findings(frozen: Tree, head: Tree, flattened: set[str]) -> list[str]:
    """Each frozen file the head renumbers, deletes or edits beyond comments.
    Deletions in a root whose flatten is registered are allowed; edits never
    are."""
    findings: list[str] = []
    for root in ROOTS:
        frozen_files = frozen.files(root)
        head_files = head.files(root)
        added = {path: f for path, f in head_files.items() if path not in frozen_files}
        for path, original in sorted(frozen_files.items()):
            current = head_files.get(path)
            if current is None:
                if root.path in flattened:
                    continue
                twins = sorted(
                    p for p, f in added.items() if f.kind == original.kind and f.checksum == original.checksum
                )
                if twins:
                    findings.append(f"renumbered {path} -> {twins[0]}")
                else:
                    findings.append(f"deleted  {path}")
            elif current.checksum != original.checksum:
                findings.append(f"modified {path} (the change is not limited to comments or whitespace)")
    return findings


def added_files(frozen: Tree, head: Tree, root: MigrationRoot) -> list[MigrationFile]:
    frozen_files = frozen.files(root)
    return sorted(
        (f for path, f in head.files(root).items() if path not in frozen_files),
        key=lambda f: (f.version, f.path),
    )


def backdated_findings(frozen: Tree, head: Tree, *, strictly_below: bool) -> list[str]:
    """Added files whose version is not above (`strictly_below=False`, rule 2)
    or is below (`True`, the release-tag check) the frozen maximum of their
    root."""
    findings: list[str] = []
    for root in ROOTS:
        versions = frozen.versions(root)
        if not versions:
            continue
        highest = max(versions)
        for f in added_files(frozen, head, root):
            if f.version < highest or (not strictly_below and f.version == highest):
                relation = "below" if f.version < highest else "not above"
                findings.append(
                    f"back-dated {f.path} (version {f.version} is {relation} {highest}, the newest "
                    f"version of {root.path} in {frozen.label})"
                )
    return findings


def manifest_findings(frozen: Tree, head: Tree, flattened: set[str]) -> list[str]:
    """Frozen files' manifest lines must be unchanged at the head (recomputing
    them does not help); added files must be pinned with their checksum."""
    findings: list[str] = []
    frozen_manifest = frozen.manifest()
    head_manifest = head.manifest()
    for root in ROOTS:
        head_files = head.files(root)
        for path in sorted(frozen.files(root)):
            if path not in frozen_manifest:
                continue
            if path not in head_files and root.path in flattened:
                continue
            if head_manifest.get(path) != frozen_manifest[path]:
                findings.append(
                    f"manifest {path} (its line in {MANIFEST_PATH} must stay as it is in {frozen.label})"
                )
        for f in added_files(frozen, head, root):
            pinned = head_manifest.get(f.path)
            if pinned is None:
                findings.append(f"unpinned {f.path} (add its line to {MANIFEST_PATH})")
            elif pinned != f.checksum:
                findings.append(
                    f"manifest {f.path} (pinned as {pinned[:16]}..., its normalized checksum is "
                    f"{(f.checksum or 'not UTF-8')[:16]}...)"
                )
    return findings


def require_in_findings(head: Tree, other: Tree) -> list[str]:
    """Every migration file of the head must be in `other`, identical in
    normalized SQL (rule 1: migrations reach stable only through dev)."""
    findings: list[str] = []
    for root in ROOTS:
        other_files = other.files(root)
        for path, f in sorted(head.files(root).items()):
            twin = other_files.get(path)
            if twin is None:
                findings.append(f"not on {other.label}: {path} (land it on dev first)")
            elif twin.checksum != f.checksum:
                findings.append(f"differs from {other.label}: {path} (normalized SQL differs)")
    return findings


# ---------------------------------------------------------------------------
# The statement allow-list (rule 3)
# ---------------------------------------------------------------------------
#
# A migration that enters the freeze set may only add tables, add columns that
# are nullable or have a default, add indexes on new tables or non-unique
# indexes on existing ones, add views and triggers that do not reject writes
# valid under the previous schema, and insert seed rows. The check works on
# the normalized SQL, statement by statement. Objects the added migrations
# create themselves ("new" objects, which no earlier release knows) may be
# altered, indexed, filled, triggered and dropped freely. A PostgreSQL trigger
# runs a function, so `CREATE FUNCTION` of a new function is allowed; a
# trigger (or the function it executes) whose body contains `RAISE` is not.

_WORD_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_$]*")
_IDENT = r'(?:"(?:[^"]|"")*"|`[^`]*`|\[[^\]]*\]|[A-Za-z_][A-Za-z0-9_$]*)'
_QUALIFIED = rf"{_IDENT}(?:\s*\.\s*{_IDENT})?"


def split_statements(normalized: str) -> list[str]:
    """Split normalized SQL at top-level `;`. Literals are skipped; inside a
    SQLite `CREATE TRIGGER`, `BEGIN`/`CASE` ... `END` nest so the body's own
    semicolons do not split it."""
    statements: list[str] = []
    start = 0
    depth = 0
    i = 0
    n = len(normalized)
    is_trigger = False
    while i < n:
        end = _literal_end(normalized, i)
        if end is not None:
            i = end
            continue
        ch = normalized[i]
        if ch.isalpha() or ch == "_":
            match = _WORD_RE.match(normalized, i)
            assert match is not None
            word = match.group(0).upper()
            if i == start or normalized[start:i].strip() == "":
                head = normalized[i : i + 200].upper()
                is_trigger = bool(re.match(r"CREATE\s+(TEMP\s+|TEMPORARY\s+)?TRIGGER\b", head))
            if is_trigger:
                if word in ("BEGIN", "CASE"):
                    depth += 1
                elif word == "END" and depth > 0:
                    depth -= 1
            i = match.end()
            continue
        if ch == ";" and depth == 0:
            statement = normalized[start:i].strip()
            if statement:
                statements.append(statement)
            start = i + 1
            is_trigger = False
        i += 1
    tail = normalized[start:].strip()
    if tail:
        statements.append(tail)
    return statements


def _mask_literals(statement: str) -> str:
    """The statement with every string literal replaced by `?` and every
    quoted identifier unquoted, upper-cased: what keyword patterns match."""
    out: list[str] = []
    i = 0
    while i < len(statement):
        end = _literal_end(statement, i)
        if end is None:
            out.append(statement[i])
            i += 1
            continue
        token = statement[i:end]
        if token[0] in ('"', "`", "["):
            out.append(token[1:-1].replace('""', '"'))
        else:
            out.append("?")
        i = end
    return "".join(out).upper()


def _object_name(qualified: str) -> str:
    """The unqualified, unquoted, lower-cased name of `schema.name`."""
    last = re.split(r"\s*\.\s*", qualified.strip())[-1]
    if last[:1] in ('"', "`", "["):
        last = last[1:-1]
    return last.lower()


def _top_level_split(text: str, separator: str = ",") -> list[str]:
    parts: list[str] = []
    depth = 0
    current: list[str] = []
    for ch in text:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        if ch == separator and depth == 0:
            parts.append("".join(current).strip())
            current = []
        else:
            current.append(ch)
    parts.append("".join(current).strip())
    return [p for p in parts if p]


def _contains_raise(statement: str) -> bool:
    # Searched in the raw statement, literals included: a PostgreSQL function
    # body is a dollar-quoted literal.
    return re.search(r"\bRAISE\b", statement, re.IGNORECASE) is not None


class AllowList:
    """Statement checker for the added migrations of one root, applied in
    version order so that objects created earlier in the range count as new
    for the later ones."""

    def __init__(self, existing: set[str]):
        self.existing = existing
        self.new: set[str] = set()
        self.raising_functions: set[str] = set()

    def _is_new(self, name: str) -> bool:
        return name in self.new

    def _create(self, name: str) -> None:
        if name not in self.existing:
            self.new.add(name)

    def check(self, statement: str) -> str | None:
        """None when the statement is inside the allow-list, else why not."""
        k = _mask_literals(statement)

        m = re.match(rf"CREATE\s+TABLE\s+(IF\s+NOT\s+EXISTS\s+)?({_QUALIFIED})", k)
        if m:
            name = _object_name(m.group(2))
            if name in self.existing and not m.group(1):
                return f"CREATE TABLE {name}: the table already exists in the frozen schema"
            self._create(name)
            return None

        m = re.match(rf"ALTER\s+TABLE\s+(IF\s+EXISTS\s+)?(ONLY\s+)?({_QUALIFIED})\s+(.*)$", k, re.S)
        if m:
            name = _object_name(m.group(3))
            if self._is_new(name):
                renamed = re.match(rf"RENAME\s+TO\s+({_QUALIFIED})\s*$", m.group(4))
                if renamed:
                    # A new table keeps being new under its new name (the
                    # SQLite rebuild idiom renames before it copies).
                    self._create(_object_name(renamed.group(1)))
                return None
            for clause in _top_level_split(m.group(4)):
                c = re.match(r"ADD\s+(COLUMN\s+)?(IF\s+NOT\s+EXISTS\s+)?(.*)$", clause, re.S)
                if not c or re.match(r"(CONSTRAINT|PRIMARY|UNIQUE|CHECK|FOREIGN|EXCLUDE)\b", c.group(3)):
                    return f"ALTER TABLE {name}: only ADD COLUMN is allowed on an existing table"
                definition = c.group(3)
                if re.search(r"\bNOT\s+NULL\b", definition) and not re.search(r"\bDEFAULT\b", definition):
                    return f"ALTER TABLE {name}: an added column must be nullable or have a default"
                if re.search(r"\b(PRIMARY\s+KEY|UNIQUE)\b", definition):
                    return f"ALTER TABLE {name}: an added column must not be PRIMARY KEY or UNIQUE"
            return None

        m = re.match(
            rf"CREATE\s+(UNIQUE\s+)?INDEX\s+(CONCURRENTLY\s+)?(IF\s+NOT\s+EXISTS\s+)?({_QUALIFIED}\s+)?ON\s+(ONLY\s+)?({_QUALIFIED})",
            k,
        )
        if m:
            table = _object_name(m.group(6))
            if m.group(1) and not self._is_new(table):
                return f"CREATE UNIQUE INDEX on the existing table {table}"
            if m.group(4):
                self._create(_object_name(m.group(4)))
            return None

        m = re.match(rf"CREATE\s+(OR\s+REPLACE\s+)?(TEMP\s+|TEMPORARY\s+)?VIEW\s+(IF\s+NOT\s+EXISTS\s+)?({_QUALIFIED})", k)
        if m:
            name = _object_name(m.group(4))
            if m.group(1) and not self._is_new(name):
                return f"CREATE OR REPLACE VIEW {name}: replaces an existing view"
            if name in self.existing and not m.group(3):
                return f"CREATE VIEW {name}: the view already exists in the frozen schema"
            self._create(name)
            return None

        m = re.match(rf"CREATE\s+(OR\s+REPLACE\s+)?FUNCTION\s+({_QUALIFIED})", k)
        if m:
            name = _object_name(m.group(2))
            if (m.group(1) or name in self.existing) and not self._is_new(name):
                return f"CREATE OR REPLACE FUNCTION {name}: replaces an existing function"
            self._create(name)
            if _contains_raise(statement):
                self.raising_functions.add(name)
            return None

        m = re.match(
            rf"CREATE\s+(OR\s+REPLACE\s+)?(CONSTRAINT\s+)?(TEMP\s+|TEMPORARY\s+)?TRIGGER\s+(IF\s+NOT\s+EXISTS\s+)?({_QUALIFIED})\s+(.*?)\bON\s+({_QUALIFIED})",
            k,
            re.S,
        )
        if m:
            name = _object_name(m.group(5))
            table = _object_name(m.group(7))
            self._create(name)
            if self._is_new(table):
                return None
            if m.group(1) or m.group(2):
                return f"CREATE OR REPLACE / CONSTRAINT TRIGGER {name} on the existing table {table}"
            if _contains_raise(statement):
                return f"CREATE TRIGGER {name} on the existing table {table}: its body contains RAISE"
            f = re.search(rf"EXECUTE\s+(FUNCTION|PROCEDURE)\s+({_QUALIFIED})", k)
            if f and _object_name(f.group(2)) in self.raising_functions:
                return (
                    f"CREATE TRIGGER {name} on the existing table {table}: the function "
                    f"{_object_name(f.group(2))} it executes contains RAISE"
                )
            if f and _object_name(f.group(2)) not in self.new:
                return (
                    f"CREATE TRIGGER {name} on the existing table {table}: it executes "
                    f"{_object_name(f.group(2))}, which the added migrations do not create"
                )
            return None

        m = re.match(rf"INSERT\s+(OR\s+(\w+)\s+)?INTO\s+({_QUALIFIED})", k)
        if m:
            table = _object_name(m.group(3))
            if self._is_new(table):
                return None
            if m.group(2) and m.group(2) not in ("IGNORE", "ABORT", "FAIL", "ROLLBACK"):
                return f"INSERT OR {m.group(2)} INTO the existing table {table} rewrites rows"
            if re.search(r"\bON\s+CONFLICT\b.*\bDO\s+UPDATE\b", k, re.S):
                return f"INSERT ... ON CONFLICT DO UPDATE on the existing table {table} rewrites rows"
            return None

        m = re.match(rf"(UPDATE|DELETE\s+FROM)\s+(ONLY\s+)?({_QUALIFIED})", k)
        if m and self._is_new(_object_name(m.group(3))):
            return None

        m = re.match(rf"DROP\s+(TABLE|INDEX|VIEW|TRIGGER|FUNCTION)\s+(IF\s+EXISTS\s+)?({_QUALIFIED})", k)
        if m and self._is_new(_object_name(m.group(3))):
            return None

        words = " ".join(k.split()[:3])
        return f"`{words} ...` is outside the allow-list"


_RENAME_RE = re.compile(
    rf"ALTER\s+(?:TABLE|VIEW|INDEX)\s+(?:IF\s+EXISTS\s+)?(?:ONLY\s+)?{_QUALIFIED}\s+RENAME\s+TO\s+({_QUALIFIED})\s*$"
)


def created_objects(tree: Tree, root: MigrationRoot) -> set[str]:
    """Names of the tables, views, functions, triggers and indexes the tree's applied
    migrations of `root` create: the frozen schema's objects."""
    names: set[str] = set()
    pattern = re.compile(
        rf"CREATE\s+(?:OR\s+REPLACE\s+)?(?:UNIQUE\s+)?(?:TEMP\s+|TEMPORARY\s+)?"
        rf"(?:TABLE|VIEW|FUNCTION|TRIGGER|INDEX\s+(?:CONCURRENTLY\s+)?)\s*(?:IF\s+NOT\s+EXISTS\s+)?({_QUALIFIED})"
    )
    for f in tree.files(root).values():
        data = tree.blob(f.path)
        if not f.applies or data is None:
            continue
        try:
            normalized = normalize_sql(data.decode("utf-8"))
        except UnicodeDecodeError:
            continue
        for statement in split_statements(normalized):
            masked = _mask_literals(statement)
            m = pattern.match(masked)
            if m:
                names.add(_object_name(m.group(1)))
            # A table can also come into being under a name no CREATE used
            # (the SQLite rebuild idiom renames `x_new` to `x`).
            renamed = _RENAME_RE.match(masked)
            if renamed:
                names.add(_object_name(renamed.group(1)))
    return names


def allow_list_findings(frozen: Tree, head: Tree, flattened: set[str]) -> list[str]:
    findings: list[str] = []
    for root in ROOTS:
        added = [f for f in added_files(frozen, head, root) if f.applies]
        if not added:
            continue
        # The frozen schema is the store's, not the root's: the
        # notification-routing tables live in the same SQLite database as the
        # ah-local-db ones, so an object any root of the store created is
        # existing, and `CREATE TABLE IF NOT EXISTS` of it does not make it new.
        existing: set[str] = set()
        for other in ROOTS:
            if other.store == root.store:
                existing |= created_objects(frozen, other)
        checker = AllowList(existing)
        for f in added:
            if root.path in flattened and f.description == GENESIS_DESCRIPTION:
                # A registered flatten's new genesis is the one sanctioned
                # schema rewrite (rule 3: "Anything else needs a flatten").
                continue
            data = head.blob(f.path)
            if data is None:
                continue
            try:
                statements = split_statements(normalize_sql(data.decode("utf-8")))
            except UnicodeDecodeError:
                continue  # Reported by tree_problems.
            for statement in statements:
                why = checker.check(statement)
                if why is not None:
                    findings.append(f"not backward compatible {f.path}: {why}")
    return findings


# ---------------------------------------------------------------------------
# Mode: the commit hook
# ---------------------------------------------------------------------------


def commit_check(freeze_ref: str) -> int:
    reader = BlobReader()
    try:
        index = Tree.of_index(reader)
        problems = tree_problems(index)
        warnings: list[str] = []
        freeze_commit = resolve_commit(freeze_ref)
        if freeze_commit is not None:
            frozen = Tree.of_commit(freeze_commit, reader, label=f"the freeze set ({freeze_ref})")
            flattened = {
                root.path for root in ROOTS if flatten_status(frozen, index, root).registered
            }
            for root in ROOTS:
                status = flatten_status(frozen, index, root)
                if status.attempted and not status.registered and root.flattened:
                    problems.append(
                        f"unregistered flatten of {root.path}: " + "; ".join(status.missing)
                    )
            problems.extend(frozen_file_findings(frozen, index, flattened))
            head_commit = resolve_commit("HEAD")
            previous = Tree.of_commit(head_commit, reader, "HEAD") if head_commit else None
            for root in ROOTS:
                highest = max(frozen.versions(root), default=None)
                if highest is None or root.path in flattened:
                    continue
                for f in added_files(frozen, index, root):
                    newly_added = previous is None or f.path not in previous.files(root)
                    if newly_added and f.version <= highest:
                        warnings.append(
                            f"{f.path}: version {f.version} is not above {highest}, the newest "
                            f"version of {root.path} in the freeze set ({freeze_ref}); renumber it "
                            "before it goes to dev (rule 2), or the promotion gate refuses it"
                        )
    except GitError as error:
        print(f"{COMMIT_HOOK}: {error}", file=sys.stderr)
        return 2
    finally:
        reader.close()
    for warning in warnings:
        print(f"{COMMIT_HOOK}: warning: {warning}", file=sys.stderr)
    if not problems:
        return 0
    print(f"{COMMIT_HOOK}: refusing the staged migration changes:", file=sys.stderr)
    for problem in problems:
        print(f"  {problem}", file=sys.stderr)
    print(FREEZE_POLICY, file=sys.stderr)
    return 1


# ---------------------------------------------------------------------------
# Mode: the range check
# ---------------------------------------------------------------------------


def range_findings(frozen: Tree, head: Tree, require_in: Tree | None) -> list[str]:
    """Everything the promotion gate refuses for `head` against `frozen`."""
    findings = tree_problems(head)
    flattened: set[str] = set()
    for root in ROOTS:
        status = flatten_status(frozen, head, root)
        if status.registered:
            flattened.add(root.path)
        elif status.attempted and root.flattened:
            findings.append(f"unregistered flatten of {root.path}: " + "; ".join(status.missing))
    findings.extend(frozen_file_findings(frozen, head, flattened))
    findings.extend(manifest_findings(frozen, head, flattened))
    findings.extend(backdated_findings(frozen, head, strictly_below=False))
    findings.extend(allow_list_findings(frozen, head, flattened))
    if require_in is not None:
        findings.extend(require_in_findings(head, require_in))
    return findings


def range_check(range_spec: str, target: str, require_in: str | None) -> int:
    base, sep, head_rev = range_spec.partition("..")
    if not sep or not base or not head_rev or head_rev.startswith("."):
        print(f"{RANGE_CHECK}: --range must be `<base>..<head>`, got {range_spec!r}", file=sys.stderr)
        return 2
    # Every endpoint must resolve: missing history fails closed, it never
    # reads as "nothing to check".
    resolved: dict[str, str] = {}
    for label, rev in (("base", base), ("head", head_rev), ("target", target), ("--require-in", require_in)):
        if rev is None:
            continue
        commit = resolve_commit(rev)
        if commit is None:
            print(
                f"{RANGE_CHECK}: cannot resolve {label} {rev!r}; check out with full history "
                "(actions/checkout `fetch-depth: 0`) and fetch the target branch",
                file=sys.stderr,
            )
            return 2
        resolved[label] = commit
    reader = BlobReader()
    try:
        frozen = Tree.of_commit(resolved["target"], reader, label=f"{target} ({resolved['target'][:12]})")
        head = Tree.of_commit(resolved["head"], reader, label=f"{head_rev} ({resolved['head'][:12]})")
        other = (
            Tree.of_commit(resolved["--require-in"], reader, label=f"{require_in}")
            if require_in is not None
            else None
        )
        findings = range_findings(frozen, head, other)
    except GitError as error:
        print(f"{RANGE_CHECK}: {error}", file=sys.stderr)
        return 2
    finally:
        reader.close()
    if not findings:
        print(f"{RANGE_CHECK}: {head.label} passes the range check against {frozen.label}")
        return 0
    print(f"{RANGE_CHECK}: refusing {head.label} against the frozen tree of {frozen.label}:", file=sys.stderr)
    for finding in findings:
        print(f"  {finding}", file=sys.stderr)
    print(FREEZE_POLICY, file=sys.stderr)
    return 1


# ---------------------------------------------------------------------------
# Mode: the release-tag check
# ---------------------------------------------------------------------------


def _safe_ref_component(name: str) -> str:
    return re.sub(r"[^A-Za-z0-9._-]", "_", name) or "_"


def fetch_remote_tags(remote: str, branch: str | None) -> str | None:
    """Fetch the remote's release tags (and `branch`, so the remote's value of
    it is present locally) into a private namespace, pruning tags the remote
    no longer has. Returns the namespace, or None when the fetch failed."""
    namespace = f"{PRIVATE_REF_NAMESPACE}/{_safe_ref_component(remote)}"
    refspecs = [f"+refs/tags/{RELEASE_TAG_GLOB}:{namespace}/tags/{RELEASE_TAG_GLOB}"]
    if branch:
        refspecs.append(f"+refs/heads/{branch}:{namespace}/heads/{branch}")
    # `--refmap=` (empty): without it git also updates the remote-tracking
    # branch the remote's configured fetch refspec maps `branch` to (the
    # "opportunistic" update of `refs/remotes/<remote>/<branch>`,
    # https://git-scm.com/docs/git-fetch#_configured_remote_tracking_branches),
    # which this hook promises never to touch. `--no-tags` keeps git from
    # following tags into refs/tags.
    result = subprocess.run(
        ["git", "fetch", "--quiet", "--no-tags", "--prune", "--no-write-fetch-head", "--refmap=", remote, *refspecs],
        cwd=ROOT,
        env=git_env(),
        capture_output=True,
        text=True,
        check=False,
        timeout=300,
    )
    if result.returncode != 0:
        print(
            f"{RELEASE_TAG_CHECK}: warning: cannot fetch the tags of {remote} "
            f"({result.stderr.strip()}); checking the local tags instead",
            file=sys.stderr,
        )
        return None
    return f"{namespace}/tags"


def release_tags(tag_namespace: str, reachable_from: Iterable[str]) -> dict[str, str]:
    """name -> commit of every release tag in `tag_namespace` that is an
    ancestor of one of `reachable_from`."""
    tags: dict[str, str] = {}
    for commit in reachable_from:
        listing = git(
            "for-each-ref",
            f"--merged={commit}",
            "--format=%(refname)%00%(objectname)%00%(*objectname)",
            f"{tag_namespace}/{RELEASE_TAG_GLOB}",
        )
        for line in listing.splitlines():
            refname, target, peeled = line.split("\0")
            name = refname[len(tag_namespace) + 1 :]
            tags[name] = peeled or target
    return tags


def release_tag_findings(ref_commit: str, tags: dict[str, str], reader: BlobReader) -> tuple[list[str], list[str]]:
    """(qualifying tag names, findings) for the tree of `ref_commit`."""
    head = Tree.of_commit(ref_commit, reader, label=ref_commit[:12])
    geneses = [head.genesis(root) for root in ROOTS if root.flattened]
    genesis_paths = [g.path for g in geneses if g is not None]
    qualifying: list[str] = []
    findings: list[str] = []
    if not genesis_paths:
        return qualifying, findings
    for name, commit in sorted(tags.items()):
        tagged = Tree.of_commit(commit, reader, label=name)
        # A tag of a retired genesis does not hold the ref's genesis files:
        # its databases are reset by the flatten, so it is not compared.
        if not all(tagged.has(path) for path in genesis_paths):
            continue
        qualifying.append(name)
        flattened = {root.path for root in ROOTS if flatten_status(tagged, head, root).registered}
        for finding in frozen_file_findings(tagged, head, flattened) + backdated_findings(
            tagged, head, strictly_below=True
        ):
            findings.append(f"{name}: {finding}")
    return qualifying, findings


def report_release_tags(ref_label: str, qualifying: list[str], findings: list[str]) -> None:
    if findings:
        print(
            f"{RELEASE_TAG_CHECK}: WARNING: {ref_label} rewrites migrations of released builds "
            "without a registered flatten:",
            file=sys.stderr,
        )
        for finding in findings:
            print(f"  {finding}", file=sys.stderr)
        print(RELEASE_TAG_POLICY, file=sys.stderr)
    print(
        f"{RELEASE_TAG_CHECK}: checked {len(qualifying)} release tag(s) of this lineage against "
        f"{ref_label}: {len(findings)} finding(s)",
        file=sys.stderr,
    )


def release_tag_check(ref: str, remote: str | None, also_reachable_from: str | None = None, branch: str | None = None) -> int:
    """Warn-only: always returns 0 once the arguments are valid."""
    try:
        commit = resolve_commit(ref)
        if commit is None:
            print(f"{RELEASE_TAG_CHECK}: warning: cannot resolve {ref!r}; nothing checked", file=sys.stderr)
            return 0
        namespace = fetch_remote_tags(remote, branch) if remote else None
        sources = [commit]
        if also_reachable_from and resolve_commit(also_reachable_from):
            sources.append(also_reachable_from)
        tags = release_tags(namespace or "refs/tags", sources)
        reader = BlobReader()
        try:
            qualifying, findings = release_tag_findings(commit, tags, reader)
        finally:
            reader.close()
        report_release_tags(f"{ref} ({commit[:12]})", qualifying, findings)
    except (GitError, OSError, ValueError, subprocess.TimeoutExpired) as error:
        # OSError: git cannot be started; ValueError: output it did not expect.
        print(f"{RELEASE_TAG_CHECK}: warning: the check could not run: {error}", file=sys.stderr)
    return 0


def read_release_refs() -> list[str]:
    """The release refs of release-refs.toml at the repository root (see
    scripts/check-release-ref-ancestry.sh for the format); [] when absent."""
    path = ROOT / RELEASE_REFS_PATH
    if not path.exists():
        return []
    try:
        document = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise ValueError(f"{RELEASE_REFS_PATH} is unreadable: {error}") from error
    refs = document.get("refs")
    if set(document) != {"refs"} or not isinstance(refs, list) or not all(isinstance(r, str) and r for r in refs):
        raise ValueError(f"{RELEASE_REFS_PATH} must hold exactly one `refs` array of branch names")
    return list(refs)


@dataclass(frozen=True)
class PushUpdate:
    local_sha: str
    remote_ref: str
    remote_sha: str | None


def push_updates(stdin_text: str, environ: dict[str, str]) -> list[PushUpdate]:
    """The pushed ref updates: git's pre-push stdin lines when present, else
    the variables prek derives from them (prek reads the stdin itself)."""
    updates: list[PushUpdate] = []
    for line in stdin_text.splitlines():
        fields = line.split()
        if len(fields) != 4:
            continue
        _, local_sha, remote_ref, remote_sha = fields
        updates.append(PushUpdate(local_sha, remote_ref, None if ZERO_OID.match(remote_sha) else remote_sha))
    if updates:
        return updates
    to_ref = environ.get("PRE_COMMIT_TO_REF")
    remote_ref = environ.get("PRE_COMMIT_REMOTE_BRANCH")
    if to_ref and remote_ref:
        from_ref = environ.get("PRE_COMMIT_FROM_REF")
        updates.append(PushUpdate(to_ref, remote_ref, from_ref if from_ref and not ZERO_OID.match(from_ref) else None))
    return updates


def pre_push(remote_args: list[str]) -> int:
    """Warn-only: always returns 0, whatever goes wrong. The spec promises
    that this hook never blocks a push, so an unexpected failure (a bug here,
    a git that prints something unforeseen) is reported and swallowed rather
    than turned into a non-zero exit that git would treat as a refusal."""
    try:
        return _pre_push(remote_args)
    except Exception as error:  # noqa: BLE001 - see the docstring
        print(f"{RELEASE_TAG_CHECK}: warning: the check could not run: {error!r}", file=sys.stderr)
        return 0


def _pre_push(remote_args: list[str]) -> int:
    stdin_text = "" if sys.stdin is None or sys.stdin.isatty() else sys.stdin.read()
    remote = (remote_args[0] if remote_args else None) or os.environ.get("PRE_COMMIT_REMOTE_NAME")
    try:
        release_refs = read_release_refs()
    except ValueError as error:
        print(f"{RELEASE_TAG_CHECK}: warning: {error}; nothing checked", file=sys.stderr)
        return 0
    for update in push_updates(stdin_text, dict(os.environ)):
        if ZERO_OID.match(update.local_sha) or not update.remote_ref.startswith("refs/heads/"):
            continue
        branch = update.remote_ref[len("refs/heads/") :]
        if branch not in release_refs:
            continue
        release_tag_check(update.local_sha, remote, update.remote_sha, branch)
    return 0


# ---------------------------------------------------------------------------
# Entry point
# ---------------------------------------------------------------------------


def print_checksums(paths: list[str]) -> int:
    for path in paths:
        text = Path(path).read_bytes().decode("utf-8")
        try:
            relative = Path(path).resolve().relative_to(ROOT).as_posix()
        except ValueError:
            relative = path
        print(f"{sql_checksum(text)}  {relative}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="The migration gates of specs/Database-Promotion-Gates.md (see the header).",
        # `@listfile` reads one argument per line from `listfile`: the
        # `--checksum` caller's own file list can run past Windows'
        # ~32,767-character CreateProcess command-line limit (the pinned
        # migration roots alone are already ~36 KB of relative paths), which
        # `std::process::Command` on Windows surfaces as `ERROR_FILENAME_EXCED_RANGE`.
        # No existing caller passes an argument starting with `@` (git
        # refspecs and migration paths never do), so this is additive.
        fromfile_prefix_chars="@",
    )
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--range", metavar="BASE..HEAD", help="compare HEAD's tree with --target's frozen tree")
    modes.add_argument("--release-tags", metavar="REF", help="report rewrites of release-tagged migrations (warns only)")
    modes.add_argument("--pre-push", action="store_true", help="the pre-push hook: --release-tags for pushes to release refs")
    modes.add_argument("--checksum", action="store_true", help="print the normalized SHA-384 of each given file")
    parser.add_argument("--target", metavar="REF", help="--range: the target branch tip (the frozen tree)")
    parser.add_argument("--require-in", metavar="REF", help="--range: every migration file must also be on REF (stable: origin/dev)")
    parser.add_argument("--remote", help="--release-tags: fetch this remote's tags first")
    parser.add_argument("--freeze-ref", default=DEFAULT_FREEZE_REF, help="commit hook: the locally known freeze set (default: %(default)s)")
    parser.add_argument("paths", nargs="*", help="--checksum: files; --pre-push: the remote name and URL git passes")
    arguments = parser.parse_args(argv)
    if arguments.checksum:
        return print_checksums(arguments.paths)
    if arguments.range is not None:
        if not arguments.target:
            parser.error("--range needs --target")
        return range_check(arguments.range, arguments.target, arguments.require_in)
    if arguments.target or arguments.require_in:
        parser.error("--target and --require-in belong to --range")
    if arguments.release_tags is not None:
        return release_tag_check(arguments.release_tags, arguments.remote)
    if arguments.pre_push:
        return pre_push(arguments.paths)
    return commit_check(arguments.freeze_ref)


if __name__ == "__main__":
    sys.exit(main())
