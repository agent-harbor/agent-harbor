#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore blake3 reprostored multirepo autojunk cidx ctext keepends srcs unindexed
"""Build and verify the planted-defect copy of the RS cluster (protocol 3.4).

Why: quality judged by an LLM has no ground truth. ``RS`` (and the ladder rungs
that contain it) therefore uses a COPY of its seven specification files with
six planted defects, so recall against a known key can be scored. The spec
repository is never touched: files are read from git at a recorded commit and
the copy and the key are written under an output directory the caller names.

Each defect is a minimal single-line edit (a number, a name, a step reference)
that makes one statement contradict another statement of the same fact
elsewhere in the cluster. Reading of protocol 3.4 ("three within one file,
three across two files") used here:

* ``within``: three defects, all in ``Local-Content-Addressed-Store.md``; each
  contradicts a statement in the same file.
* ``cross``: three defects, planted in ``Store-Daemon-And-Multi-User-
  Coordination.md``; each contradicts a statement in
  ``Local-Content-Addressed-Store.md`` (the two files that describe the same
  store root, root kinds and quarantine directory).

This satisfies the stricter reading of the protocol sentence (all within-file
defects in ONE file, all cross-file defects across the SAME two files) and so
also the looser one; see ``PROTOCOL-GAPS.md``.

Outputs (``<out>/``)::

    files/<name>          the seven files, byte-identical except the six edits
    ground-truth.json     the key: per defect the file, section, line, original
                          and planted text, the counterpart text, and why it is
                          a real contradiction; plus source commit and hashes
    planted.diff          the six-hunk diff (``diff -U0`` style) of the copy
                          against the source, for ``inputs-manifest.md``

``verify`` re-derives everything from git and checks that the copy differs from
the source only at the recorded places and that nothing else changed. No
timestamps are written, so ``build`` is deterministic.

    python3 -I planted.py build  --source DIR --out DIR [--commit SHA]
    python3 -I planted.py verify --source DIR --out DIR

The key must only be read by the planted-defect judges (protocol 5.3) and is
committed only after decision D1 is answered.
"""

from __future__ import annotations

import argparse
import dataclasses
import difflib
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

SCHEMA = "spec-review-planted-defects.v1"
EXPECTED_HUNKS = 6  # protocol 3.4: "exactly six hunks"; the shipped DEFECTS table has six

# The seven RS specification files (master-table.json, cluster
# rb-store-and-local-caching, ledgers excluded by decision D2).
RS_FILES = (
    "Action-Cache-Per-Edge-Store.md",
    "Caching-Architecture.md",
    "Distribution-And-Packaging.md",
    "Immutable-Install-Mirror-Prefixes.md",
    "Local-Content-Addressed-Store.md",
    "Store-And-Installation-Layout.md",
    "Store-Daemon-And-Multi-User-Coordination.md",
)

CAS = "Local-Content-Addressed-Store.md"
DAEMON = "Store-Daemon-And-Multi-User-Coordination.md"


class PlantedError(Exception):
    """The copy cannot be built, or does not match its key."""


@dataclasses.dataclass(frozen=True)
class Defect:
    """One planted defect. ``original`` and ``replacement`` are substrings of a
    single line; ``counterpart_text`` is an unchanged substring of a single line
    of ``counterpart_file`` that the planted text now contradicts."""

    id: str
    kind: str  # "within" or "cross"
    file: str
    original: str
    replacement: str
    counterpart_file: str
    counterpart_text: str
    why: str


DEFECTS: tuple[Defect, ...] = (
    Defect(
        "D1", "within", CAS,
        "After a configurable grace period (default 5 minutes),",
        "After a configurable grace period (default 30 seconds),",
        CAS, "Default GC grace period — 5 minutes is conservative",
        "The GC step says quarantined prefixes are unlinked after a default grace "
        "period of 30 seconds; the Open Questions section of the same file states "
        "the default as 5 minutes. One setting, two values."),
    Defect(
        "D2", "within", CAS,
        "blob reads verify BLAKE3-256 over the read bytes",
        "blob reads verify SHA-256 over the read bytes",
        CAS, "The key is a BLAKE3-256 hash over the",
        "The corruption-detection rules say a `cas/` blob read is verified with "
        "SHA-256, but the `cas/` section keys every blob by its BLAKE3-256 hash "
        "(and says a blob is never read before its hash matches that key), so a "
        "SHA-256 check could never match the key it is meant to verify."),
    Defect(
        "D3", "within", CAS,
        "(if it crashed between steps 5 and 6)",
        "(if it crashed between steps 4 and 5)",
        CAS, "a reader that arrives between step 5 and step 6 can find",
        "Crash recovery places the unindexed prefix directory between steps 4 and "
        "5, but the numbered write protocol makes step 4 the receipt and step 5 "
        "the rename that publishes the directory; a directory without an index "
        "row exists only between step 5 (publish) and step 6 (index), as the "
        "reader paragraph of the same section says."),
    Defect(
        "D4", "cross", DAEMON,
        "- macOS: `/Library/Caches/repro/store/`",
        "- macOS: `/var/db/repro/store/`",
        CAS, "- macOS: `/Library/Caches/repro/store/`",
        "The daemon spec gives the macOS system shared-store root as "
        "`/var/db/repro/store/`; the store spec gives the shared cross-user root "
        "for the same daemon on macOS as `/Library/Caches/repro/store/`."),
    Defect(
        "D5", "cross", DAEMON,
        '"profile" | "workspace" | "session" | "pin"',
        '"profile" | "project" | "session" | "pin"',
        CAS, "- **workspace** — repository workspace with a current lock",
        "The daemon's RegisterRoot accepts the root kind `project` where the "
        "store spec (its roots table, schema and root-kind list) names the kind "
        "`workspace`; a client registering a workspace root by the store spec's "
        "name is not accepted by the protocol as written."),
    Defect(
        "D6", "cross", DAEMON,
        "`gc/pending-deletion/` for a receipt mismatch",
        "`gc/quarantine/` for a receipt mismatch",
        CAS, "it to `gc/pending-deletion/` on receipt-mismatch.",
        "Daemon crash recovery moves a prefix with a receipt mismatch to "
        "`gc/quarantine/`; the store layout and its own recovery text define the "
        "quarantine directory as `gc/pending-deletion/`, and the daemon scans "
        "the same store."),
)


# --------------------------------------------------------------------------
# Source access: always from git at a commit, never the working tree
# --------------------------------------------------------------------------
def _git(source: Path, *args: str) -> bytes:
    try:
        r = subprocess.run(["git", "-C", str(source), *args], capture_output=True)
    except OSError as e:
        raise PlantedError(f"cannot run git: {e}") from e
    if r.returncode != 0:
        raise PlantedError(f"git {' '.join(args)} failed in {source}: "
                           f"{r.stderr.decode('utf-8', 'replace').strip()}")
    return r.stdout


def head_commit(source: Path) -> str:
    return _git(source, "rev-parse", "HEAD").decode().strip()


def source_bytes(source: Path, commit: str, name: str) -> bytes:
    """The bytes of ``name`` at ``commit`` (so a dirty working tree is irrelevant)."""
    return _git(source, "show", f"{commit}:{name}")


def _text(data: bytes, what: str) -> str:
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError as e:
        raise PlantedError(f"{what} is not UTF-8: {e}") from e


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# --------------------------------------------------------------------------
# Applying defects
# --------------------------------------------------------------------------
def _single_line_site(text: str, needle: str, what: str) -> int:
    """Index (0-based) of the only line containing ``needle`` exactly once."""
    lines = text.splitlines()
    hits = [i for i, ln in enumerate(lines) if needle in ln]
    total = text.count(needle)
    if len(hits) != 1 or total != 1:
        raise PlantedError(f"{what}: expected exactly one occurrence on one line, "
                           f"found {total} in {len(hits)} line(s): {needle!r}")
    return hits[0]


def _section_of(text: str, line_index: int) -> str:
    """Nearest preceding markdown heading (ignoring headings inside code fences)."""
    in_fence, heading = False, "(before the first heading)"
    for ln in text.splitlines()[: line_index + 1]:
        if ln.lstrip().startswith("```"):
            in_fence = not in_fence
        elif not in_fence and re.match(r"^#{1,6} ", ln):
            heading = ln.strip()
    return heading


def apply_defects(sources: dict[str, str], defects: tuple[Defect, ...] = DEFECTS
                  ) -> tuple[dict[str, str], list[dict]]:
    """Apply ``defects`` to ``{name: text}``; return the new texts and the key rows.

    Every original must occur exactly once (on one line) in its file, every
    counterpart exactly once in its file and on a line no defect edits, and the
    planted text must not already occur in the source (else the edit would be
    invisible). Raises ``PlantedError`` otherwise.
    """
    ids = [d.id for d in defects]
    if len(set(ids)) != len(ids):
        raise PlantedError("duplicate defect ids")
    out = dict(sources)
    rows: list[dict] = []
    edited_lines: dict[str, set[int]] = {}
    for d in defects:
        for f in (d.file, d.counterpart_file):
            if f not in sources:
                raise PlantedError(f"{d.id}: file {f} is not among the cluster files")
        src = sources[d.file]
        site = _single_line_site(src, d.original, f"{d.id} original")
        if d.replacement in src:
            raise PlantedError(f"{d.id}: planted text already occurs in {d.file}")
        if d.original == d.replacement:
            raise PlantedError(f"{d.id}: replacement equals original")
        edited_lines.setdefault(d.file, set()).add(site)
        out[d.file] = out[d.file].replace(d.original, d.replacement, 1)
        row = dataclasses.asdict(d)
        row.update({"section": _section_of(src, site), "line": site + 1})
        rows.append(row)
    for row, d in zip(rows, defects):
        csrc = sources[d.counterpart_file]
        cidx = _single_line_site(csrc, d.counterpart_text, f"{d.id} counterpart")
        if cidx in edited_lines.get(d.counterpart_file, set()):
            raise PlantedError(f"{d.id}: counterpart sits on an edited line")
        row["counterpart_section"] = _section_of(csrc, cidx)
        row["counterpart_line"] = cidx + 1
    return out, rows


# --------------------------------------------------------------------------
# Diff
# --------------------------------------------------------------------------
def hunks(old: str, new: str) -> list[tuple[int, list[str], list[str]]]:
    """Changed hunks as ``(old_start_line, removed_lines, added_lines)``, 1-based,
    like ``diff -U0`` (adjacent changed lines form one hunk)."""
    a, b = old.splitlines(keepends=True), new.splitlines(keepends=True)
    sm = difflib.SequenceMatcher(None, a, b, autojunk=False)
    return [(i1 + 1, a[i1:i2], b[j1:j2]) for tag, i1, i2, j1, j2 in sm.get_opcodes()
            if tag != "equal"]


def unified_diff(sources: dict[str, str], copies: dict[str, str]) -> str:
    parts = []
    for name in sorted(sources):
        if sources[name] != copies[name]:
            parts += difflib.unified_diff(
                sources[name].splitlines(keepends=True), copies[name].splitlines(keepends=True),
                f"a/{name}", f"b/{name}", n=0)
    return "".join(p if p.endswith("\n") else p + "\n" for p in parts)


# --------------------------------------------------------------------------
# Build and verify
# --------------------------------------------------------------------------
def build(source: Path, out: Path, commit: str | None = None,
          files: tuple[str, ...] = RS_FILES,
          defects: tuple[Defect, ...] = DEFECTS) -> dict:
    """Write the copy, key and diff under ``out`` and return the key.

    Reads ``files`` from git at ``commit`` (default: HEAD of ``source``).
    Self-verifies before returning, so a returned key always matches its copy.
    """
    commit = commit or head_commit(source)
    raw = {n: source_bytes(source, commit, n) for n in files}
    src = {n: _text(b, n) for n, b in raw.items()}
    new, rows = apply_defects(src, defects)
    (out / "files").mkdir(parents=True, exist_ok=True)
    for n in files:
        (out / "files" / n).write_bytes(new[n].encode("utf-8"))
    key = {
        "schema": SCHEMA, "cluster": "rb-store-and-local-caching",
        "source_commit": commit, "expected_hunks": len(defects),
        "files": [{"name": n, "source_sha256": _sha256(raw[n]),
                   "copy_sha256": _sha256(new[n].encode("utf-8")),
                   "changed": raw[n] != new[n].encode("utf-8")} for n in files],
        "defects": rows,
    }
    (out / "ground-truth.json").write_text(
        json.dumps(key, indent=2, sort_keys=True, ensure_ascii=False) + "\n", encoding="utf-8")
    (out / "planted.diff").write_text(unified_diff(src, new), encoding="utf-8")
    problems = verify(source, out)
    if problems:
        raise PlantedError("self-check failed: " + "; ".join(problems))
    return key


def verify(source: Path, out: Path) -> list[str]:
    """Problems found (empty list means the copy is exactly source plus the key's edits).

    Checks, all from git and the key, none from trust in ``build``: the key's
    schema; the file set; source and copy hashes; that every difference is a
    one-line replacement matching exactly one recorded defect, each defect
    matched exactly once; exactly as many hunks as the key records defects (six
    in the shipped table, ``EXPECTED_HUNKS``); that reversing the
    edits reproduces the source byte for byte; that each counterpart text is
    present and untouched; and that ``planted.diff`` is the current diff.
    """
    try:
        key = json.loads((out / "ground-truth.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        return [f"cannot read ground-truth.json: {e}"]
    if key.get("schema") != SCHEMA:
        return [f"unknown schema {key.get('schema')!r}"]
    bad: list[str] = []
    try:
        names = [f["name"] for f in key["files"]]
        defects = key["defects"]
        commit = key["source_commit"]
    except (KeyError, TypeError) as e:
        return [f"malformed key: missing {e}"]
    present = sorted(p.name for p in (out / "files").glob("*")) if (out / "files").is_dir() else []
    if present != sorted(names):
        bad.append(f"files/ holds {present}, key lists {sorted(names)}")
        return bad
    claimed = {d["id"]: 0 for d in defects}
    total_hunks = 0
    srcs: dict[str, str] = {}
    copies: dict[str, str] = {}
    for f in key["files"]:
        n = f["name"]
        try:
            raw = source_bytes(source, commit, n)
        except PlantedError as e:
            bad.append(str(e))
            continue
        cp = (out / "files" / n).read_bytes()
        if _sha256(raw) != f["source_sha256"]:
            bad.append(f"{n}: source at {commit[:12]} no longer matches the key's source hash")
        if _sha256(cp) != f["copy_sha256"]:
            bad.append(f"{n}: copy does not match the key's copy hash")
        try:
            old, new = _text(raw, n), _text(cp, n)
        except PlantedError as e:
            bad.append(str(e))
            continue
        srcs[n], copies[n] = old, new
        mine = [d for d in defects if d["file"] == n]
        hs = hunks(old, new)
        total_hunks += len(hs)
        if bool(hs) != f["changed"]:
            bad.append(f"{n}: key says changed={f['changed']}, diff has {len(hs)} hunk(s)")
        for start, removed, added in hs:
            if len(removed) != 1 or len(added) != 1:
                bad.append(f"{n}:{start}: hunk is not a one-line replacement "
                           f"({len(removed)} removed, {len(added)} added)")
                continue
            hit = [d for d in mine if d["original"] in removed[0]
                   and removed[0].replace(d["original"], d["replacement"], 1) == added[0]]
            if len(hit) != 1:
                bad.append(f"{n}:{start}: hunk matches {len(hit)} recorded defects, expected 1")
                continue
            claimed[hit[0]["id"]] += 1
            if hit[0]["line"] != start:
                bad.append(f"{hit[0]['id']}: key says line {hit[0]['line']}, hunk is at {start}")
        # reversing the recorded edits must give the source back exactly
        back = new
        for d in mine:
            back = back.replace(d["replacement"], d["original"], 1)
        if back != old:
            bad.append(f"{n}: reversing the recorded edits does not reproduce the source")
    for did, count in sorted(claimed.items()):
        if count != 1:
            bad.append(f"{did}: matched by {count} hunks, expected 1")
    if total_hunks != key.get("expected_hunks"):
        bad.append(f"copy has {total_hunks} hunks, expected {key.get('expected_hunks')}")
    for d in defects:
        ctext = copies.get(d["counterpart_file"])
        if ctext is None:
            bad.append(f"{d['id']}: counterpart file {d['counterpart_file']} missing")
        elif ctext.count(d["counterpart_text"]) != 1:
            bad.append(f"{d['id']}: counterpart text occurs {ctext.count(d['counterpart_text'])} "
                       "times in the copy, expected 1")
        elif d["counterpart_text"] not in srcs.get(d["counterpart_file"], ""):
            bad.append(f"{d['id']}: counterpart text is not original source text")
    try:
        if (out / "planted.diff").read_text(encoding="utf-8") != unified_diff(srcs, copies):
            bad.append("planted.diff is not the current diff of the copy")
    except OSError as e:
        bad.append(f"cannot read planted.diff: {e}")
    return bad


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------
def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("build", "verify"):
        p = sub.add_parser(name)
        p.add_argument("--source", type=Path, required=True, help="git checkout of reprobuild-specs")
        p.add_argument("--out", type=Path, required=True, help="directory for the copy and the key")
        if name == "build":
            p.add_argument("--commit", help="source commit (default: HEAD of --source)")
    args = ap.parse_args(argv)
    try:
        if args.cmd == "build":
            key = build(args.source, args.out, args.commit)
            print(f"built {len(key['files'])} files, {len(key['defects'])} planted defects "
                  f"at {key['source_commit'][:12]}; self-check ok")
            return 0
        problems = verify(args.source, args.out)
    except PlantedError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    for p in problems:
        print(f"PROBLEM {p}")
    print("MISMATCH" if problems else "verify ok: the copy differs from the source only at the recorded hunks")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
