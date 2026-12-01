#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:disable
"""Turn the campaign master table into ``[bundles.*]`` config and pack it (M2).

Reads ``../master-table.json`` (built by ``build_master_table.py``) and emits
``[bundles.<name>]`` TOML for ``ah bundle`` (keys ``primer``, ``include``,
``header``, ``format``, ``max-tokens``; see ``specs/Configuration.md``
section "[bundles.<name>] Sections"). Run with the stdlib only, isolated from
the current directory::

    python3 -I gen_bundles.py toml --tier A            # config to stdout
    python3 -I gen_bundles.py pack --cluster NAME --out-dir DIR

Facts about ``ah bundle`` (0.6.17-dev) this script is built around; each was
measured, see ``experiment/pilot-bundles.md``:

* Patterns resolve against the CURRENT DIRECTORY, not ``--repo``. A bundle is
  therefore scoped to one checkout, and is packed with
  ``cd <checkout> && ah --config <toml> bundle <name> --out <file>``. A cluster
  that spans several checkouts yields one bundle per checkout, named
  ``<cluster>--<checkout-basename>``.
* A pattern that matches nothing exits 0 with an empty bundle. The tool will
  not tell us, so this module checks that every listed path exists as a file
  (``check_patterns``) and that the packed output contains a ``## `path```
  heading for every listed path exactly once (``verify_packed``).
* Ledger files (third element ``"L"`` of a file entry) are excluded from
  review bundles (decision D2 in ``decisions.md``). Ledgers are never primer.
* ``include`` entries are globs. A literal path holding ``[ ] * ? { }`` would
  be read as a pattern, so ``glob_escape`` wraps each such character in a
  one-character class (``[[]``); ``toml_string`` then escapes the TOML layer.

The module is also a library: ``plan`` builds ``Bundle`` objects without
touching disk, ``render_toml`` renders them, and the ``make_*`` / ``verify_*``
functions build and check the three delivery shapes (packed file, directory of
files with a ``MANIFEST.md``, zip of that directory).

Flat names (protocol section 2.1). Native upload carries no directories, so the
``files`` directory and the ``zip`` hold FLAT, unique names: the path inside its
checkout with ``/`` replaced by ``__``, prefixed ``<checkout>__`` only when the
cluster spans several checkouts (``flat_names``). The map from flat name to
original path, repository and commit is recorded in ``MANIFEST.md`` (same text
in both shapes). Two files that would share a flat name (four ``README.md`` in
one cluster get four distinct names; ``a/b.md`` against ``a__b.md`` do collide)
make the generator fail instead of overwriting one. The packed shape is
unchanged: it keeps ``## `path` `` headings and no flat names.

Snapshot mode (``pack --snapshot-rev refs.json``). The working-tree mode packs
whatever a checkout holds on disk, which on the operator's machines is often a
feature branch, a detached HEAD or a dirty tree. Snapshot mode packs a REF
instead: ``refs.json`` maps each checkout (as written in the table, e.g.
``"~/m/dev/runquota"``, or its basename) to a git ref such as ``origin/dev``.
Each listed file is read with ``git ls-tree`` / ``git cat-file`` (read-only: no
checkout, no index or working-tree change, no fetch), written into a temporary
tree that keeps the relative paths, and packed by ``ah bundle`` run from that
tree. A path absent at the ref (or not a regular file there) is reported as
``missing-at-ref`` and left out; it is never dropped silently. Every packed
file then starts with a provenance comment block (``provenance_header``:
cluster, repository, ref, commit, commit date, blob SHA prefixes, generator
version), which ``ah bundle`` itself does not record; MANIFEST.md of the files
and zip shapes carries the same block.

Table v2 (``--table master-table-v2.json``, schema ``spec-review-master-table/2``).
The v2 table was re-resolved at the mainline ref of every repository: the paths
in ``files`` / ``primer`` are already those that exist at the ref, and each
cluster carries ``resolved_at`` (``repo``, ``ref``, ``commit``, ``date``),
``status``, ``blocked_reason``, ``unresolved_checkouts`` and ``needs_attention``.
With a v2 table, snapshot mode (a) reads each repository at the COMMIT recorded
in ``resolved_at`` (so a later fetch cannot change a bundle) and records in the
report whether the ref has moved since (``ref_moved_to``), (b) asserts the
listing: a listed path that is absent at the commit is still reported as
``missing-at-ref`` (header, MANIFEST.md, ``report.json``) and the cluster is
flagged ``listing_inconsistent``, never dropped silently, and (c) packs only
clusters ``packable_v2`` accepts: status ``ready`` and no unresolved repository.
``needs_attention`` alone does not skip a cluster (its reasons are about paths
absent at the ref, which the table has already removed from the listing); the
skipped clusters are printed with their reason. ``--tier`` takes a comma list
(``A,B``).
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = HERE.parent
TABLE = DATA / "master-table.json"
HOME = Path(os.environ.get("CAMPAIGN_HOME", str(Path.home())))

# Single-submission budget written to every bundle. A soft cap: `ah bundle`
# warns above it. The figure is a placeholder pending the M3 experiment.
DEFAULT_MAX_TOKENS = 200_000
BYTES_PER_TOKEN = 4  # same estimator as the master table (bytes / 4)
GENERATOR_VERSION = "gen_bundles.py 1.2 (snapshot mode, table v2)"
SHAPES = ("packed", "files", "zip")


class BundleError(Exception):
    """A bundle could not be planned, packed or verified."""


# --------------------------------------------------------------------------
# Escaping
# --------------------------------------------------------------------------
_GLOB_META = "[]*?{}"


def glob_escape(path: str) -> str:
    """Make a literal path safe to use as a glob.

    Each metacharacter becomes a one-character class (``[`` -> ``[[]``,
    ``]`` -> ``[]]``), the portable escape that needs no backslash rules.
    https://docs.rs/globset/latest/globset/#syntax
    """
    return "".join(f"[{ch}]" if ch in _GLOB_META else ch for ch in path)


_TOML_ESC = {'"': '\\"', "\\": "\\\\", "\b": "\\b", "\t": "\\t",
             "\n": "\\n", "\f": "\\f", "\r": "\\r"}


def toml_string(s: str) -> str:
    """Render ``s`` as a TOML basic string (https://toml.io/en/v1.0.0#string).

    Escapes quotes, backslashes and control characters (including DEL);
    non-ASCII text is left as UTF-8, which TOML permits. Lone surrogates
    cannot be encoded and are refused.
    """
    out = ['"']
    for ch in s:
        if ch in _TOML_ESC:
            out.append(_TOML_ESC[ch])
        elif ord(ch) < 0x20 or ord(ch) == 0x7F:
            out.append(f"\\u{ord(ch):04X}")
        elif 0xD800 <= ord(ch) <= 0xDFFF:
            raise BundleError(f"lone surrogate in string {s!r}")
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def toml_array(items: list[str]) -> str:
    if not items:
        return "[]"
    return "[\n" + "".join(f"  {toml_string(i)},\n" for i in items) + "]"


def toml_bare_or_quoted_key(name: str) -> str:
    """A table key: bare when it is ``[A-Za-z0-9_-]+``, else a quoted key."""
    return name if re.fullmatch(r"[A-Za-z0-9_-]+", name) else toml_string(name)


# --------------------------------------------------------------------------
# Planning
# --------------------------------------------------------------------------
@dataclasses.dataclass
class Bundle:
    """One ``[bundles.<name>]`` section: the files of one cluster in one checkout."""

    name: str
    cluster: str
    checkout: str  # as written in the table, e.g. "~/m/dev/runquota"
    checkout_path: Path  # expanded
    primer: list[str]  # literal repo-relative paths
    include: list[str]  # literal repo-relative paths (never ledgers)
    header: str
    fmt: str = "markdown"
    max_tokens: int = DEFAULT_MAX_TOKENS
    ledgers_excluded: list[str] = dataclasses.field(default_factory=list)
    warnings: list[str] = dataclasses.field(default_factory=list)

    @property
    def paths(self) -> list[str]:
        """Packed paths in pack order: primer first, then include."""
        return self.primer + self.include


def expand(checkout: str, home: Path = HOME) -> Path:
    """Expand the table's ``~`` prefix against ``home`` (not the real $HOME)."""
    if checkout == "~":
        return home
    if checkout.startswith("~/"):
        return home / checkout[2:]
    return Path(checkout)


def bundle_names(cluster: str, checkouts: list[str]) -> dict[str, str]:
    """Map checkout -> bundle name: the cluster name, or ``cluster--basename``
    when it spans several checkouts. Refuses basename collisions."""
    if len(checkouts) == 1:
        return {checkouts[0]: cluster}
    names = {co: f"{cluster}--{os.path.basename(co.rstrip('/'))}" for co in checkouts}
    if len(set(names.values())) != len(names):
        raise BundleError(f"cluster {cluster}: checkout basenames collide: {sorted(checkouts)}")
    return names


def _header(cluster: dict, name: str) -> str:
    # `ah bundle` writes the header inside an HTML comment, so a closing
    # `-->` or a newline would break the artifact.
    text = f"{name} - {cluster.get('persona') or 'spec review'}"
    return re.sub(r"\s+", " ", text).replace("-->", "->").strip()


def plan_cluster(cluster: dict, home: Path = HOME,
                 max_tokens: int = DEFAULT_MAX_TOKENS, fmt: str = "markdown") -> list[Bundle]:
    """Bundles for one table cluster, one per checkout, in checkout-name order.

    A path listed both as primer and as body is packed once, as primer (a
    warning is recorded). A checkout holding only primer yields a bundle with
    an empty ``include`` (also warned): ``ah bundle`` accepts that and packs
    just the primer.
    """
    files, primer = cluster.get("files", {}), cluster.get("primer", {})
    checkouts = sorted(set(files) | set(primer))
    if not checkouts:
        raise BundleError(f"cluster {cluster['name']}: no files")
    names = bundle_names(cluster["name"], checkouts)
    out: list[Bundle] = []
    for co in checkouts:
        prim = [e[0] for e in primer.get(co, [])]
        body: list[str] = []
        ledgers: list[str] = []
        warns: list[str] = []
        for e in files.get(co, []):
            flags = e[2] if len(e) > 2 else ""
            if "L" in flags:
                ledgers.append(e[0])
            elif e[0] in prim:
                warns.append(f"{e[0]} is both primer and body; packed once, as primer")
            else:
                body.append(e[0])
        for lst in (prim, body):
            if len(set(lst)) != len(lst):
                raise BundleError(f"cluster {cluster['name']}: duplicate path in {co}")
        if not body:
            warns.append("no body files in this checkout (primer only)")
        out.append(Bundle(name=names[co], cluster=cluster["name"], checkout=co,
                          checkout_path=expand(co, home), primer=prim, include=body,
                          header=_header(cluster, names[co]), fmt=fmt,
                          max_tokens=max_tokens, ledgers_excluded=ledgers, warnings=warns))
    return out


def select_clusters(table: dict, names: list[str] | None = None,
                    tier: str | None = None, include_skipped: bool = False) -> list[dict]:
    """Clusters named in ``names`` (all must exist) or of ``tier``; skipped
    clusters (``status == "skip"``) are left out unless named explicitly."""
    by_name = {c["name"]: c for c in table["clusters"]}
    if names:
        missing = [n for n in names if n not in by_name]
        if missing:
            raise BundleError(f"unknown cluster(s): {', '.join(missing)}")
        return [by_name[n] for n in names]
    return [c for c in table["clusters"]
            if (include_skipped or c.get("status") != "skip")
            and (tier is None or c.get("tier") in tier.split(","))]


def is_v2(table: dict) -> bool:
    """True for a ``spec-review-master-table/2`` table."""
    return str(table.get("schema", "")).endswith("/2")


def packable_v2(cluster: dict, refs: dict[str, str] | None = None) -> str | None:
    """Why a v2 cluster must NOT be packed, or ``None`` when it may be.

    Skipped: status other than ``ready`` (``blocked`` / ``skip``, with the
    table's reason), a repository the table could not resolve
    (``unresolved_checkouts``, or a checkout with no ``resolved_at`` entry), and,
    when ``refs`` is given, a checkout with no ref. ``needs_attention`` alone is
    NOT a reason: its reasons are paths missing at the ref, already removed from
    the listing.
    """
    if cluster.get("status") != "ready":
        why = cluster.get("blocked_reason") or cluster.get("skip_reason") or "no reason recorded"
        return f"status {cluster.get('status')}: {why}"
    if cluster.get("unresolved_checkouts"):
        return "unresolved repository: " + ", ".join(cluster["unresolved_checkouts"])
    have = {r["repo"] for r in cluster.get("resolved_at") or []}
    used = set(cluster.get("files", {})) | set(cluster.get("primer", {}))
    if used - have:
        return "no resolved_at entry for: " + ", ".join(sorted(used - have))
    if refs is not None:
        gone = [co for co in sorted(used) if not any(
            k in refs for k in (co, co.rstrip("/"), os.path.basename(co.rstrip("/"))))]
        if gone:
            return "no ref for: " + ", ".join(gone)
    return None


def pins_v2(cluster: dict) -> dict[str, str]:
    """``checkout -> commit`` from a v2 cluster's ``resolved_at``."""
    return {r["repo"]: r["commit"] for r in cluster.get("resolved_at") or []}


def plan(table: dict, names: list[str] | None = None, tier: str | None = None,
         home: Path = HOME, max_tokens: int = DEFAULT_MAX_TOKENS) -> list[Bundle]:
    bundles: list[Bundle] = []
    for c in select_clusters(table, names, tier):
        bundles.extend(plan_cluster(c, home, max_tokens))
    seen = [b.name for b in bundles]
    if len(set(seen)) != len(seen):
        raise BundleError("duplicate bundle names across clusters")
    return bundles


def render_toml(bundles: list[Bundle]) -> str:
    """The ``[bundles.<name>]`` sections for ``bundles``, TOML-escaped."""
    parts = ["# Generated by gen_bundles.py from master-table.json. Do not edit.\n"
             "# Run `ah bundle` from inside each bundle's checkout (see its comment).\n"]
    for b in bundles:
        lines = [f"# checkout: {b.checkout}",
                 f"[bundles.{toml_bare_or_quoted_key(b.name)}]"]
        if b.primer:
            lines.append(f"primer = {toml_array([glob_escape(p) for p in b.primer])}")
        lines.append(f"include = {toml_array([glob_escape(p) for p in b.include])}")
        lines.append(f"header = {toml_string(b.header)}")
        lines.append(f"format = {toml_string(b.fmt)}")
        lines.append(f"max-tokens = {int(b.max_tokens)}")
        parts.append("\n".join(lines) + "\n")
    return "\n".join(parts)


# --------------------------------------------------------------------------
# Checks
# --------------------------------------------------------------------------
def check_patterns(b: Bundle) -> list[str]:
    """Problems that would make ``ah bundle`` silently pack less than listed.

    Every primer/include path must be an existing regular file inside the
    checkout (no ``..``, no absolute path, no symlink escaping it). ``ah``
    itself exits 0 on a pattern that matches nothing, so this is the only
    guard against an empty bundle.
    """
    problems = []
    root = b.checkout_path.resolve()
    if not root.is_dir():
        return [f"checkout {b.checkout_path} is not a directory"]
    for rel in b.paths:
        p = Path(rel)
        if p.is_absolute() or ".." in p.parts:
            problems.append(f"{rel}: not a repo-relative path")
            continue
        full = root / rel
        if not full.is_file():
            problems.append(f"{rel}: no such file in {b.checkout_path}")
        elif root not in full.resolve().parents:
            problems.append(f"{rel}: resolves outside the checkout")
    return problems


_HEADING = re.compile(r"^## `(.+)`$")


def verify_packed(text: str, b: Bundle) -> dict:
    """Check a packed bundle against its listing.

    ``ah bundle`` starts each file with a ``## `path``` heading. Reports, per
    listed path, how many such headings exist (must be exactly 1), the
    order of the first occurrences against the listing, and any
    path-shaped heading naming an existing file that was not listed (a sign
    of an over-matching glob; a document's own "## `x`" heading naming a real
    file is reported there too, so it is an error to be looked at, not hidden).
    """
    counts = {p: 0 for p in b.paths}
    first: dict[str, int] = {}
    extras = []
    for n, line in enumerate(text.splitlines()):
        m = _HEADING.match(line)
        if not m:
            continue
        path = m.group(1)
        if path in counts:
            counts[path] += 1
            first.setdefault(path, n)
        elif (b.checkout_path / path).is_file():
            extras.append(path)
    missing = [p for p, c in counts.items() if c == 0]
    repeated = {p: c for p, c in counts.items() if c > 1}
    order = [p for p in sorted(first, key=first.get)]
    in_order = order == [p for p in b.paths if p in first]
    return {"ok": not missing and not repeated and not extras,
            "listed": len(b.paths), "found_once": sum(1 for c in counts.values() if c == 1),
            "missing": missing, "repeated": repeated, "unlisted_files": extras,
            "in_listed_order": in_order}


def est_tokens(nbytes: int) -> int:
    return -(-nbytes // BYTES_PER_TOKEN)


# --------------------------------------------------------------------------
# Git facts and the three delivery shapes
# --------------------------------------------------------------------------
def _git(root: Path, *args: str) -> str:
    r = subprocess.run(["git", "-C", str(root), *args], capture_output=True, text=True)
    if r.returncode != 0:
        raise BundleError(f"git {' '.join(args)} failed in {root}: {r.stderr.strip()}")
    return r.stdout


def checkout_state(root: Path, paths: list[str]) -> dict:
    """HEAD, branch and cleanliness of a checkout, and which listed paths are
    modified or untracked (those are packed as they are on disk, not as in HEAD)."""
    head = _git(root, "rev-parse", "HEAD").strip()
    branch = _git(root, "branch", "--show-current").strip() or "(detached)"
    status = _git(root, "status", "--porcelain=v1", "-z", "--untracked-files=all")
    entries = [e for e in status.split("\0") if e]
    dirty_paths = set()
    for e in entries:
        if len(e) > 3:
            dirty_paths.add(e[3:])
    return {"head": head, "branch": branch, "dirty": bool(entries),
            "dirty_entries": len(entries),
            "dirty_packed_files": sorted(p for p in paths if p in dirty_paths)}


def pack_command(b: Bundle, config: Path, out: Path) -> list[str]:
    return ["ah", "--config", str(config), "bundle", b.name, "--out", str(out)]


def run_pack(b: Bundle, config: Path, out: Path, ah: str = "ah") -> dict:
    """Pack one bundle with ``ah`` from inside its checkout. Returns the
    command, exit code, stderr/stdout and the verification of the output."""
    problems = check_patterns(b)
    if problems:
        raise BundleError(f"{b.name}: patterns do not resolve: {problems}")
    out.parent.mkdir(parents=True, exist_ok=True)
    cmd = pack_command(b, config, out)
    cmd[0] = ah
    r = subprocess.run(cmd, cwd=b.checkout_path, capture_output=True, text=True)
    res = {"command": f"cd {b.checkout_path} && {' '.join(cmd)}", "returncode": r.returncode,
           "stdout": r.stdout.strip(), "stderr": r.stderr.strip()}
    if r.returncode != 0 or not out.is_file():
        res["verify"] = {"ok": False, "error": "ah failed or wrote no file"}
        return res
    res["bytes"] = out.stat().st_size
    res["est_tokens"] = est_tokens(res["bytes"])
    res["verify"] = verify_packed(out.read_text(encoding="utf-8"), b)
    return res


MANIFEST_NAME = "MANIFEST.md"
_PATH_SEP = "/"
_FLAT_SEP = "__"


def flat_name(path: str, checkout: str | None = None) -> str:
    """One flat file name: ``/`` in ``path`` becomes ``__``, prefixed
    ``<checkout>__`` when ``checkout`` (a basename) is given."""
    flat = path.replace(_PATH_SEP, _FLAT_SEP)
    return f"{checkout}{_FLAT_SEP}{flat}" if checkout else flat


def flat_names(bundles: list[Bundle]) -> dict[tuple[str, str], str]:
    """``(bundle name, repo-relative path) -> flat name`` for every packed path.

    The checkout prefix is used only in a multi-checkout cluster (protocol
    2.1). Raises ``BundleError`` when two files get the same name, or a name
    that differs only in case (the shapes are uploaded from, and unpacked on,
    case-insensitive file systems too), or when a file would take the name
    ``MANIFEST.md`` that the manifest itself needs. The error lists every
    colliding source so the fix is visible.
    """
    multi = len(bundles) > 1
    owners: dict[str, list[str]] = {MANIFEST_NAME.casefold(): [f"(generated) {MANIFEST_NAME}"]}
    mapping: dict[tuple[str, str], str] = {}
    for b in bundles:
        prefix = os.path.basename(b.checkout.rstrip("/")) if multi else None
        for p in b.paths:
            name = flat_name(p, prefix)
            mapping[(b.name, p)] = name
            owners.setdefault(name.casefold(), []).append(f"{b.checkout}:{p}")
    clashes = {k: v for k, v in owners.items() if len(v) > 1}
    if clashes:
        detail = "; ".join(f"{k!r} <- {', '.join(v)}" for k, v in sorted(clashes.items()))
        raise BundleError(f"flat file names collide: {detail}")
    return mapping


def manifest_text(cluster: dict, bundles: list[Bundle], states: dict[str, dict],
                  preamble: str = "") -> str:
    """MANIFEST.md: cluster, persona, scope, files (flat name, original path,
    repository, commit, size), seams, checkout commit and dirty flag. Same text
    in the files directory and the zip.

    It goes to an external reviewer, so it names checkouts in the table's
    ``~`` form (no user name or home path) and omits the table's ``notes``
    (internal baseline and campaign remarks that would prime the reviewer).
    """
    flat = flat_names(bundles)
    L = ["<!-- cspell:disable -->"] + ([preamble.rstrip("\n")] if preamble else [])
    L += ["", f"# Manifest: {cluster['name']}", "",
         f"- Persona: {cluster.get('persona') or 'n/a'}",
         f"- Review scope: {cluster.get('rationale') or 'n/a'}"]
    L += [f"- Tier: {cluster.get('tier')}   Wave: {cluster.get('wave')}", "",
          "## Checkouts", "",
          "| Checkout | Branch | Commit | Dirty | Packed files modified or untracked |",
          "| --- | --- | --- | --- | --- |"]
    for b in bundles:
        s = states[b.name]
        dp = ", ".join(f"`{p}`" for p in s["dirty_packed_files"]) or "none"
        L.append(f"| `{b.checkout}` | {s['branch']} | `{s['head']}` | "
                 f"{'yes (' + str(s['dirty_entries']) + ' entries)' if s['dirty'] else 'no'} | {dp} |")
    L += ["", "## Files", "",
          "Names are flat: the path inside its repository with `/` replaced by `__`"
          + (", prefixed by the repository name (`<repository>__`)" if len(bundles) > 1 else "")
          + ". Role `primer` frames the topic and is not itself the review target. "
          "Estimated tokens are bytes / 4.", "",
          "| Role | Name | Original path | Repository | Commit | Bytes | Est. tokens |",
          "| --- | --- | --- | --- | --- | ---: | ---: |"]
    tb = 0
    for b in bundles:
        repo, commit = os.path.basename(b.checkout.rstrip("/")), states[b.name]["head"]
        for role, plist in (("primer", b.primer), ("review", b.include)):
            for p in plist:
                n = (b.checkout_path / p).stat().st_size
                tb += n
                L.append(f"| {role} | `{flat[(b.name, p)]}` | `{p}` | {repo} | `{commit}` | "
                         f"{n} | {est_tokens(n)} |")
    L += [f"| total | {sum(len(b.paths) for b in bundles)} files | | | | {tb} | {est_tokens(tb)} |", ""]
    gone = [(b, p) for b in bundles for p in states[b.name].get("missing_at_ref", [])]
    if gone:
        L += ["## Listed but missing at the ref", "",
              "These paths are in the cluster listing but do not exist as regular files "
              "at the snapshot ref, so they are not part of this bundle.", ""]
        L += [f"- `{os.path.basename(b.checkout.rstrip('/'))}`: `{p}`" for b, p in gone]
        L.append("")
    led = [(b, p) for b in bundles for p in b.ledgers_excluded]
    if led:
        L += ["## Excluded ledger files (decision D2)", ""]
        L += [f"- `{os.path.basename(b.checkout)}`: `{p}`" for b, p in led]
        L.append("")
    L += ["## Seams", ""]
    seams = cluster.get("seams") or []
    L += [f"- `{s}` (adjacent cluster, reviewed separately)" for s in seams] or ["- none"]
    for s in cluster.get("seams_external") or []:
        L.append(f"- external: {s}")
    for sh in cluster.get("shared_files") or []:
        L.append(f"- shared with `{sh['with']}`: " + ", ".join(f"`{f}`" for f in sh["files"]))
    L.append("")
    return "\n".join(L)


def make_files_dir(cluster: dict, bundles: list[Bundle], states: dict[str, dict],
                   dest: Path, preamble: str = "") -> list[str]:
    """Copy primer and include files into ``dest`` (recreated) under their FLAT
    names (``flat_names``; fails before touching ``dest`` on a collision), and
    write MANIFEST.md. Returns the file list (MANIFEST.md first, then sorted)."""
    flat = flat_names(bundles)
    manifest = manifest_text(cluster, bundles, states, preamble)
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)
    for b in bundles:
        for p in b.paths:
            shutil.copyfile(b.checkout_path / p, dest / flat[(b.name, p)])
    (dest / MANIFEST_NAME).write_text(manifest, encoding="utf-8")
    return list_dir(dest)


def list_dir(dest: Path) -> list[str]:
    names = sorted(str(p.relative_to(dest)) for p in dest.rglob("*") if p.is_file())
    names.remove(MANIFEST_NAME)
    return [MANIFEST_NAME] + names


_ZIP_EPOCH = (1980, 1, 1, 0, 0, 0)


def make_zip(src: Path, zip_path: Path) -> list[str]:
    """Zip ``src`` deterministically: MANIFEST.md first then sorted paths,
    fixed timestamps and modes, relative names, so equal input gives equal bytes."""
    names = list_dir(src)
    zip_path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for n in names:
            zi = zipfile.ZipInfo(n, _ZIP_EPOCH)
            zi.compress_type = zipfile.ZIP_DEFLATED
            zi.external_attr = 0o644 << 16
            z.writestr(zi, (src / n).read_bytes())
    return names


def verify_zip(zip_path: Path, expected: list[str]) -> dict:
    """The zip must list exactly ``expected`` (no duplicates, no absolute or
    ``..`` names), hold only FLAT names (no directories: protocol 2.1), start
    with MANIFEST.md at the root, and pass ``testzip``."""
    with zipfile.ZipFile(zip_path) as z:
        names = z.namelist()
        bad = z.testzip()
    unsafe = [n for n in names if n.startswith("/") or ".." in Path(n).parts]
    nested = [n for n in names if "/" in n]
    return {"ok": sorted(names) == sorted(expected) and len(set(names)) == len(names)
            and not unsafe and not nested and bad is None and names[:1] == [MANIFEST_NAME],
            "entries": len(names), "missing": sorted(set(expected) - set(names)),
            "unexpected": sorted(set(names) - set(expected)),
            "duplicates": len(names) - len(set(names)), "unsafe": unsafe,
            "nested": nested, "corrupt": bad}


def pack_cluster(cluster: dict, out_dir: Path, home: Path = HOME,
                 max_tokens: int = DEFAULT_MAX_TOKENS, ah: str = "ah") -> dict:
    """All three shapes for one cluster under ``out_dir/<cluster>/``; returns
    the report (also written as ``report.json``)."""
    bundles = plan_cluster(cluster, home, max_tokens)
    base = out_dir / cluster["name"]
    base.mkdir(parents=True, exist_ok=True)
    config = base / "bundles.toml"
    config.write_text(render_toml(bundles), encoding="utf-8")
    states = {b.name: checkout_state(b.checkout_path, b.paths) for b in bundles}
    report: dict = {"cluster": cluster["name"], "persona": cluster.get("persona"),
                    "config": str(config), "checkouts": states, "warnings":
                    {b.name: b.warnings for b in bundles if b.warnings},
                    "packed": {}, "files": {}, "zip": {}}
    for b in bundles:
        report["packed"][b.name] = run_pack(b, config, base / "packed" / f"{b.name}.md", ah)
    fdir = base / "files"
    names = make_files_dir(cluster, bundles, states, fdir)
    nbytes = sum((fdir / n).stat().st_size for n in names)
    flat = flat_names(bundles)
    report["files"] = {"dir": str(fdir), "file_count": len(names), "bytes": nbytes,
                       "name_map": {flat[(b.name, p)]: f"{os.path.basename(b.checkout.rstrip('/'))}:{p}"
                                    for b in bundles for p in b.paths},
                       "est_tokens": est_tokens(nbytes),
                       "command": "python3 -I gen_bundles.py pack --cluster "
                                  f"{cluster['name']} --out-dir {out_dir}"}
    zpath = base / f"{cluster['name']}.zip"
    znames = make_zip(fdir, zpath)
    report["zip"] = {"path": str(zpath), "file_count": len(znames),
                     "bytes": zpath.stat().st_size,
                     "unpacked_bytes": nbytes, "est_tokens_zip": est_tokens(zpath.stat().st_size),
                     "verify": verify_zip(zpath, names)}
    (base / "report.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n",
                                      encoding="utf-8")
    return report


# --------------------------------------------------------------------------
# Snapshot mode: pack a git ref, not a working tree
# --------------------------------------------------------------------------
MISSING_AT_REF = "missing-at-ref"


@dataclasses.dataclass
class Snapshot:
    """What one bundle's snapshot read: the ref, its commit and date, and per
    path either a blob SHA (``files``) or the reason it is absent (``missing``)."""

    bundle: str
    checkout: str
    ref: str
    commit: str
    date: str
    files: dict[str, str] = dataclasses.field(default_factory=dict)  # path -> blob sha
    missing: dict[str, str] = dataclasses.field(default_factory=dict)  # path -> reason
    ref_moved_to: str | None = None  # tip of the ref when a pinned commit was read instead


def load_refs(path: Path) -> dict[str, str]:
    """``refs.json``: ``{checkout-or-basename: git ref}``; all values strings."""
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or not all(
            isinstance(k, str) and isinstance(v, str) and v for k, v in data.items()):
        raise BundleError(f"{path}: expected a JSON object mapping checkout to git ref")
    return data


def ref_for(b: Bundle, refs: dict[str, str]) -> str:
    """The ref for ``b``'s checkout, matched by the table spelling, then by
    basename. A checkout with no entry is an error: the mode must never fall
    back to a working tree."""
    for key in (b.checkout, b.checkout.rstrip("/"), os.path.basename(b.checkout.rstrip("/"))):
        if key in refs:
            return refs[key]
    raise BundleError(f"{b.name}: no ref given for checkout {b.checkout}")


def _tree_index(root: Path, commit: str) -> dict[str, tuple[str, str, str]]:
    """``path -> (mode, type, sha)`` of every entry of ``commit``'s tree, read
    with one ``git ls-tree -r -z`` (literal names: no pathspec or glob rules)."""
    r = subprocess.run(["git", "-C", str(root), "ls-tree", "-r", "-z", "--full-tree", commit],
                       capture_output=True)
    if r.returncode != 0:
        raise BundleError(f"git ls-tree {commit} failed in {root}: "
                          f"{r.stderr.decode('utf-8', 'replace').strip()}")
    index = {}
    for rec in r.stdout.split(b"\0"):
        if not rec:
            continue
        meta, _, name = rec.partition(b"\t")
        mode, typ, sha = meta.decode("ascii").split(" ")
        index[name.decode("utf-8", "surrogateescape")] = (mode, typ, sha)
    return index


def read_snapshot(b: Bundle, ref: str, dest: Path, pin: str | None = None) -> Snapshot:
    """Materialise ``b``'s listed files from ``ref`` into ``dest`` (read-only
    on the checkout). Regular files (modes 100644 / 100755) are written; a
    symlink, submodule or absent path is recorded as ``missing-at-ref``.

    ``pin`` (a commit SHA, from a v2 table's ``resolved_at``) is read instead of
    the ref's current tip; ``Snapshot.ref_moved_to`` then holds the tip when the
    ref no longer points at ``pin`` (informational, nothing is fetched)."""
    root = b.checkout_path

    def resolve(rev: str) -> tuple[str, str]:
        r = subprocess.run(["git", "-C", str(root), "log", "-1", "--format=%H%n%cI", rev, "--"],
                           capture_output=True, text=True)
        if r.returncode != 0 or r.stdout.count("\n") < 2:
            raise BundleError(f"{b.name}: cannot resolve {rev!r} in {root}: {r.stderr.strip()}")
        commit, date = r.stdout.split("\n")[:2]
        return commit, date

    tip, tip_date = resolve(ref)
    commit, date = (tip, tip_date) if pin is None else resolve(pin)
    if pin is not None and commit != pin:
        raise BundleError(f"{b.name}: pinned commit {pin} resolved to {commit}")
    snap = Snapshot(b.name, b.checkout, ref, commit, date,
                    ref_moved_to=tip if tip != commit else None)
    index = _tree_index(root, commit)
    for p in b.paths:
        ent = index.get(p)
        if ent is None:
            snap.missing[p] = f"{MISSING_AT_REF}: no such path"
            continue
        mode, typ, sha = ent
        if typ != "blob" or mode not in ("100644", "100755"):
            snap.missing[p] = f"{MISSING_AT_REF}: not a regular file (mode {mode}, {typ})"
            continue
        data = subprocess.run(["git", "-C", str(root), "cat-file", "blob", sha],
                              capture_output=True)
        if data.returncode != 0:
            raise BundleError(f"{b.name}: git cat-file {sha} failed for {p}")
        full = dest / p
        full.parent.mkdir(parents=True, exist_ok=True)
        full.write_bytes(data.stdout)
        snap.files[p] = sha
    return snap


def _c(s: str) -> str:
    """Make ``s`` safe inside an HTML comment (one line, no ``-->``)."""
    return s.replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "\\r").replace("-->", "-- >")


def provenance_header(cluster_name: str, snaps: list[Snapshot]) -> str:
    """The comment block prepended to snapshot output: cluster, repository,
    ref, commit, commit date, per-file blob SHA prefixes (12 characters), the
    generator version, and the statement that this is a snapshot of a ref.
    ``ah bundle`` records none of this. Repositories are named by the table's
    ``~`` spelling (no user name or home path)."""
    L = ["<!-- SNAPSHOT PROVENANCE (added by the bundle generator; `ah bundle` records none)",
         f"cluster: {_c(cluster_name)}",
         f"generator: {GENERATOR_VERSION}",
         "This is a snapshot of a ref, not a working tree: file contents are the git blobs "
         "at the commit below, read without checking anything out."]
    for s in snaps:
        L += ["", f"repository: {_c(s.checkout)}", f"ref: {_c(s.ref)}", f"commit: {s.commit}",
              f"commit date: {s.date}", "files (git blob sha, first 12 characters):"]
        L += [f"  {sha[:12]}  {_c(p)}" for p, sha in s.files.items()]
        L += [f"  {MISSING_AT_REF}  {_c(p)}" for p in s.missing]
    L.append("-->")
    return "\n".join(L) + "\n"


def pack_cluster_snapshot(cluster: dict, out_dir: Path, refs: dict[str, str],
                          home: Path = HOME, max_tokens: int = DEFAULT_MAX_TOKENS,
                          ah: str = "ah", shapes: tuple[str, ...] = SHAPES,
                          tmp_parent: Path | None = None, v2: bool = False) -> dict:
    """Snapshot counterpart of ``pack_cluster``: reads each checkout's listed
    files at its ref into a temporary tree, packs from there (``ah bundle``
    resolves patterns against the current directory), prepends the provenance
    header to each packed file and puts it in MANIFEST.md of the files and zip
    shapes. The tree is removed on return. The report records, per bundle, the
    ref, commit and the ``missing-at-ref`` paths."""
    bad = [s for s in shapes if s not in SHAPES]
    if bad:
        raise BundleError(f"unknown shape(s): {bad}")
    planned = plan_cluster(cluster, home, max_tokens)
    pins = pins_v2(cluster) if v2 else {}
    if v2:
        why = packable_v2(cluster, refs)
        if why:
            raise BundleError(f"{cluster['name']}: not packable: {why}")
    base = out_dir / cluster["name"]
    base.mkdir(parents=True, exist_ok=True)
    report: dict = {"cluster": cluster["name"], "persona": cluster.get("persona"),
                    "mode": "snapshot-v2" if v2 else "snapshot", "generator": GENERATOR_VERSION, "snapshots": {},
                    "warnings": {b.name: b.warnings for b in planned if b.warnings},
                    "packed": {}, "files": {}, "zip": {}}
    with tempfile.TemporaryDirectory(prefix="genb-snap-", dir=tmp_parent) as tmp:
        bundles, snaps = [], {}
        for i, b in enumerate(planned):
            tree = Path(tmp) / str(i)
            tree.mkdir()
            snap = read_snapshot(b, ref_for(b, refs), tree, pins.get(b.checkout))
            snaps[b.name] = snap
            bundles.append(dataclasses.replace(
                b, checkout_path=tree, primer=[p for p in b.primer if p in snap.files],
                include=[p for p in b.include if p in snap.files]))
            report["snapshots"][b.name] = {
                "checkout": b.checkout, "ref": snap.ref, "commit": snap.commit,
                "commit_date": snap.date, "files": len(snap.files),
                "ref_moved_to": snap.ref_moved_to,
                "missing_at_ref": snap.missing, "blobs": {p: s[:12] for p, s in snap.files.items()}}
        report["listing_inconsistent"] = bool(v2 and any(
            s["missing_at_ref"] for s in report["snapshots"].values()))
        config = base / "bundles.toml"
        config.write_text(render_toml(bundles), encoding="utf-8")
        report["config"] = str(config)
        if "packed" in shapes:
            for b in bundles:
                out = base / "packed" / f"{b.name}.md"
                if not b.paths:
                    report["packed"][b.name] = {"verify": {"ok": False, "error": "no listed file exists at the ref"}}
                    continue
                res = run_pack(b, config, out, ah)
                if out.is_file() and res["returncode"] == 0:
                    head = provenance_header(cluster["name"], [snaps[b.name]])
                    out.write_text(head + out.read_text(encoding="utf-8"), encoding="utf-8")
                    res["header_bytes"] = len(head.encode("utf-8"))
                    res["bytes"] = out.stat().st_size
                    res["est_tokens"] = est_tokens(res["bytes"])
                    res["verify"] = verify_packed(out.read_text(encoding="utf-8"), b)
                report["packed"][b.name] = res
        if "files" in shapes or "zip" in shapes:
            states = {b.name: {"head": snaps[b.name].commit, "branch": f"{snaps[b.name].ref} (snapshot)",
                               "dirty": False, "dirty_entries": 0, "dirty_packed_files": [],
                               "missing_at_ref": list(snaps[b.name].missing)} for b in bundles}
            fdir = base / "files"
            names = make_files_dir(cluster, bundles, states, fdir,
                                   provenance_header(cluster["name"], list(snaps.values())))
            nbytes = sum((fdir / n).stat().st_size for n in names)
            flat = flat_names(bundles)
            report["files"] = {"dir": str(fdir), "file_count": len(names), "bytes": nbytes,
                               "est_tokens": est_tokens(nbytes),
                               "name_map": {flat[(b.name, p)]: f"{os.path.basename(b.checkout.rstrip('/'))}:{p}"
                                            for b in bundles for p in b.paths}}
            if "zip" in shapes:
                zpath = base / f"{cluster['name']}.zip"
                znames = make_zip(fdir, zpath)
                report["zip"] = {"path": str(zpath), "file_count": len(znames),
                                 "bytes": zpath.stat().st_size, "unpacked_bytes": nbytes,
                                 "verify": verify_zip(zpath, names)}
    (base / "report.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n",
                                      encoding="utf-8")
    return report


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------
def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--table", type=Path, default=TABLE)
    ap.add_argument("--home", type=Path, default=HOME, help="what '~' in the table means")
    ap.add_argument("--max-tokens", type=int, default=DEFAULT_MAX_TOKENS)
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("toml", "pack", "check"):
        p = sub.add_parser(name)
        p.add_argument("--cluster", action="append", help="cluster name (repeatable)")
        p.add_argument("--tier", help="all ready clusters of these tiers (A, B, C, S; comma list)")
        if name == "toml":
            p.add_argument("--out", type=Path, help="write here instead of stdout")
        if name == "pack":
            p.add_argument("--out-dir", type=Path, required=True)
            p.add_argument("--ah", default="ah")
            p.add_argument("--snapshot-rev", type=Path, metavar="REFS.json",
                           help="pack git refs instead of working trees: JSON object "
                                "checkout -> ref (e.g. origin/dev); see the module docstring")
            p.add_argument("--shapes", default=",".join(SHAPES),
                           help="snapshot mode only: comma list of packed,files,zip")
            p.add_argument("--tmp-dir", type=Path, help="snapshot mode: where temp trees go")
    args = ap.parse_args(argv)
    table = json.loads(args.table.read_text(encoding="utf-8"))
    try:
        if args.cmd == "pack":
            rc = 0
            refs = load_refs(args.snapshot_rev) if args.snapshot_rev else None
            v2 = is_v2(table)
            if v2 and refs is None:
                raise BundleError("a v2 table is packed from refs: pass --snapshot-rev")
            for c in select_clusters(table, args.cluster, args.tier):
                why = packable_v2(c, refs) if v2 else None
                if why:
                    print(f"{c['name']}: SKIPPED ({why})")
                    continue
                if refs is None:
                    rep = pack_cluster(c, args.out_dir, args.home, args.max_tokens, args.ah)
                else:
                    rep = pack_cluster_snapshot(
                        c, args.out_dir, refs, args.home, args.max_tokens, args.ah,
                        tuple(s for s in args.shapes.split(",") if s), args.tmp_dir, v2)
                ok = (all(v["verify"]["ok"] for v in rep["packed"].values())
                      and (not rep["zip"] or rep["zip"]["verify"]["ok"]))
                gone = sum(len(v["missing_at_ref"]) for v in rep.get("snapshots", {}).values())
                print(f"{c['name']}: {'ok' if ok else 'MISMATCH'}"
                      + (f" ({gone} missing-at-ref)" if gone else "")
                      + (" LISTING-INCONSISTENT" if rep.get("listing_inconsistent") else ""))
                rc |= 0 if ok else 1
            return rc
        bundles = plan(table, args.cluster, args.tier, args.home, args.max_tokens)
        if args.cmd == "check":
            bad = 0
            for b in bundles:
                for prob in check_patterns(b):
                    print(f"{b.name}: {prob}", file=sys.stderr)
                    bad += 1
            print(f"{len(bundles)} bundles, {bad} problems")
            return 1 if bad else 0
        text = render_toml(bundles)
        if args.out:
            args.out.write_text(text, encoding="utf-8")
        else:
            sys.stdout.write(text)
        return 0
    except BundleError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
