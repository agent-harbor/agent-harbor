#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore blake3 reprostored multirepo autojunk cidx ctext keepends srcs unindexed runnable reaper
# cspell:ignore nics
"""Build and verify the planted-defect copy of the RS cluster (protocol 3.4).

Why: quality judged by an LLM has no ground truth. ``RS`` (and the ladder rungs
that contain it) therefore uses a COPY of its nine specification files with
six planted defects, so recall against a known key can be scored. The spec
repository is never touched: files are read from git at the commit pinned in
``master-table-v2.json`` (``git show <commit>:<path>``, never the working tree)
and the copy and the key are written under an output directory the caller names.

The cluster is ``rb-test-edges-daemons-and-resources`` (``sizes-v2.md``: the pilot
``RS``, nine specification files of ``reprobuild-specs``; the old seven-file
store cluster is gone). Each defect is a minimal single-line edit (a number, a
name, a step reference, an ordering) that makes one statement contradict another
statement of the same fact elsewhere in the cluster. Reading of protocol 3.4
("three within one file, three across two files") used here:

* ``within``: three defects, all in ``spec/Ephemeral-State-Leases.md``; each
  contradicts a statement in the same file (a count, a state directory, a store
  root).
* ``cross``: three defects, planted in ``spec/Named-Runnable-Edges.md``; each
  contradicts a statement in ``spec/Ephemeral-State-Leases.md`` (the two files
  that describe the same lease deadline, the same crash rule and the same reap
  order).

This satisfies the stricter reading of the protocol sentence (all within-file
defects in ONE file, all cross-file defects across the SAME two files) and so
also the looser one; see ``PROTOCOL-GAPS.md``.

Outputs (``<out>/``)::

    files/<repo path>     the nine files, byte-identical except the six edits
    ground-truth.json     the key: per defect the file, section, line, original
                          and planted text, the counterpart text, and why it is
                          a real contradiction; plus source commit and hashes
    planted.diff          the six-hunk diff (``diff -U0`` style) of the copy
                          against the source

``--manifest`` (default ``<root>/inputs/planted-manifest.json`` with ``--root``)
also writes the small, committable record for ``inputs-manifest.md``: commit,
per-file source and copy hashes and git blob ids, hunk count, defect ids and the
sha256 of ``planted.diff`` and ``ground-truth.json``. It carries NO defect text:
the diff and the key reveal the answers and are committed only after decision D1.

``verify`` re-derives everything from git and checks that the copy differs from
the source only at the recorded places and that nothing else changed. No
timestamps are written, so ``build`` is deterministic.

    python3 -I planted.py build  --source DIR --out DIR [--commit SHA] [--table T] [--root EXP]
    python3 -I planted.py verify --source DIR --out DIR [--root EXP]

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

HERE = Path(__file__).resolve().parent
# `python3 -I` drops the script directory from sys.path; layout.py is a sibling.
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
import layout  # noqa: E402

DATA = HERE.parent
SCHEMA = "spec-review-planted-defects.v2"
MANIFEST_SCHEMA = "spec-review-planted-manifest.v1"
EXPECTED_HUNKS = 6  # protocol 3.4: "exactly six hunks"; the shipped DEFECTS table has six
CLUSTER = "rb-test-edges-daemons-and-resources"

# The nine RS specification files, repository-relative (master-table-v2.json,
# cluster ``rb-test-edges-daemons-and-resources``; its eight ledger files are
# excluded by decision D2). The primer files are NOT planted.
RS_FILES = (
    "spec/Daemon-Process-Priority.md",
    "spec/Development-Environments-And-Control-API.md",
    "spec/Ephemeral-State-Leases.md",
    "spec/Local-Daemons-And-Control-Plane.md",
    "spec/Named-Runnable-Edges.md",
    "spec/Resource-Management.md",
    "spec/Resources-And-State.md",
    "spec/Test-Certificates.md",
    "spec/Test-Fixtures-In-Build-Graph.md",
)

ESL = "spec/Ephemeral-State-Leases.md"
NRE = "spec/Named-Runnable-Edges.md"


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
        "D1", "within", ESL,
        "`N = 10`, which is five minutes at the default tick",
        "`N = 5`, which is five minutes at the default tick",
        ESL, "not a log line: ten",
        "Section 4.5 sets the health-finding threshold to N = 5 consecutive "
        "unsuccessful ticks and still calls that five minutes at the default 30 s "
        "tick (five ticks are two and a half minutes); the Decisions section of "
        "the same file says the finding is raised after ten consecutive "
        "unsuccessful ticks. One threshold, two values."),
    Defect(
        "D2", "within", ESL,
        "| Linux   | `${XDG_STATE_HOME:-$HOME/.local/state}/repro/state/` |",
        "| Linux   | `${XDG_STATE_HOME:-$HOME/.local/share}/repro/state/` |",
        ESL, "`${XDG_STATE_HOME:-$HOME/.local/state}/repro/state/` on Linux and the",
        "The table of default store roots gives the Linux per-user lease store "
        "under `.local/share`, falling back from `XDG_STATE_HOME`; the Decisions "
        "section of the same file states the same root as "
        "`${XDG_STATE_HOME:-$HOME/.local/state}/repro/state/`, and the text around "
        "the table requires a state directory, not a data or cache one."),
    Defect(
        "D3", "within", ESL,
        "`/var/lib/repro/state`. Its endpoint and state directory still default to the",
        "`/var/lib/repro/leases`. Its endpoint and state directory still default to the",
        ESL, "`--state-root` | `<systemLeaseStateDir>/state`, by default `/var/lib/repro/state` |",
        "Under `--system` the daemon's own default lease store root is stated as "
        "`/var/lib/repro/leases`, while the table of flags the NixOS unit passes "
        "gives the default `--state-root` as `/var/lib/repro/state`. One default, "
        "two paths."),
    Defect(
        "D4", "cross", NRE,
        "renew again, so the deadline counts from the END of the use",
        "renew again, so the deadline counts from the START of the use",
        ESL, "The deadline that governs reaping is the one stamped at the end, so",
        "The run-edge protocol says the end-of-consume renewal makes the deadline "
        "count from the start of the use; Ephemeral-State-Leases section 2.3, "
        "which the same sentence cites, says the deadline that governs reaping "
        "is the one stamped at the end of the consume."),
    Defect(
        "D5", "cross", NRE,
        "deadline stamped at step 3. That holds even while the command is",
        "deadline stamped at step 5. That holds even while the command is",
        ESL, "lease carries the deadline stamped when the consume started, so an orphaned",
        "For a killed `repro run`, the run-edge protocol says the lease lapses "
        "from the deadline stamped at step 5, which is the end-of-consume "
        "renewal a killed process never reaches; Ephemeral-State-Leases says an "
        "orphaned lease carries the deadline stamped when the consume started "
        "(step 3 of the protocol)."),
    Defect(
        "D6", "cross", NRE,
        "topo order (nics → containers → networks). The L1 store",
        "topo order (networks → containers → nics). The L1 store",
        ESL, "order** (nics → containers → networks), removing the record",
        "The run-edge protocol says the reaper destroys a state group in reverse "
        "topological order and then lists networks first; Ephemeral-State-Leases "
        "gives the reap order as nics, then containers, then networks, "
        "dependents before what they depend on."),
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


def pinned_commit(table_path: Path, cluster: str = CLUSTER) -> str:
    """The commit ``cluster`` was resolved at in a v2 master table (``resolved_at``).
    The planted copy is built from THIS commit, so a later fetch cannot change it."""
    try:
        table = json.loads(table_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise PlantedError(f"cannot read table {table_path}: {e}") from e
    for c in table.get("clusters", []):
        if c.get("name") == cluster:
            pins = {r["commit"] for r in c.get("resolved_at") or []}
            if len(pins) != 1:
                raise PlantedError(f"{cluster}: expected one resolved_at commit, got {sorted(pins)}")
            return pins.pop()
    raise PlantedError(f"{cluster} is not a cluster of {table_path}")


def blob_sha1(data: bytes) -> str:
    """The git blob id of ``data`` (what ``git hash-object`` prints), so a
    provenance header can name the planted blob instead of the source's."""
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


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
          defects: tuple[Defect, ...] = DEFECTS, cluster: str = CLUSTER) -> dict:
    """Write the copy, key and diff under ``out`` and return the key.

    Reads ``files`` from git at ``commit`` (default: HEAD of ``source``; the CLI
    passes the commit pinned in the master table). Self-verifies before
    returning, so a returned key always matches its copy.
    """
    commit = commit or head_commit(source)
    raw = {n: source_bytes(source, commit, n) for n in files}
    src = {n: _text(b, n) for n, b in raw.items()}
    new, rows = apply_defects(src, defects)
    for n in files:
        dest = out / "files" / n
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(new[n].encode("utf-8"))
    key = {
        "schema": SCHEMA, "cluster": cluster,
        "source_commit": commit, "expected_hunks": len(defects),
        "files": [{"name": n, "source_sha256": _sha256(raw[n]),
                   "copy_sha256": _sha256(new[n].encode("utf-8")),
                   "source_blob": blob_sha1(raw[n]), "copy_blob": blob_sha1(new[n].encode("utf-8")),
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


def manifest_of(out: Path) -> dict:
    """The small committable record of a built copy (no defect text: see the module
    docstring). Deterministic: hashes of the key and the diff, the per-file
    hashes and git blob ids, the defect ids and kinds."""
    try:
        key_bytes = (out / "ground-truth.json").read_bytes()
        key = json.loads(key_bytes)
        diff_bytes = (out / "planted.diff").read_bytes()
    except (OSError, ValueError) as e:
        raise PlantedError(f"cannot read the built copy under {out}: {e}") from e
    return {
        "schema": MANIFEST_SCHEMA, "cluster": key["cluster"], "source_commit": key["source_commit"],
        "files": [{k: f[k] for k in ("name", "source_sha256", "copy_sha256", "source_blob",
                                     "copy_blob", "changed")} for f in key["files"]],
        "hunks": key["expected_hunks"],
        "defects": [{"id": d["id"], "kind": d["kind"], "file": d["file"]} for d in key["defects"]],
        "planted_diff_sha256": _sha256(diff_bytes),
        "ground_truth_sha256": _sha256(key_bytes),
        "note": "The key and the diff name the answers; they stay out of the repository until "
                "decision D1 is answered.",
    }


def write_manifest(out: Path, dest: Path) -> dict:
    m = manifest_of(out)
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps(m, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return m


def load_key(out: Path) -> dict:
    """The parsed ``ground-truth.json`` of a built copy (schema-checked)."""
    try:
        key = json.loads((out / "ground-truth.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise PlantedError(f"cannot read the key under {out}: {e}") from e
    if key.get("schema") != SCHEMA:
        raise PlantedError(f"unknown key schema {key.get('schema')!r} under {out}")
    return key


def load_copy(out: Path) -> dict[str, bytes]:
    """``repository path -> planted bytes`` of every file of a built copy (what
    ``build_inputs.py`` puts into the shapes), after ``verify``-independent checks
    that the key lists exactly the files present."""
    try:
        key = json.loads((out / "ground-truth.json").read_text(encoding="utf-8"))
        names = [f["name"] for f in key["files"]]
        return {n: (out / "files" / n).read_bytes() for n in names}
    except (OSError, ValueError, KeyError, TypeError) as e:
        raise PlantedError(f"cannot load the planted copy under {out}: {e}") from e


def verify(source: Path, out: Path, manifest: Path | None = None) -> list[str]:
    """Problems found (empty list means the copy is exactly source plus the key's edits).

    Checks, all from git and the key, none from trust in ``build``: the key's
    schema; the file set; source and copy hashes; that every difference is a
    one-line replacement matching exactly one recorded defect, each defect
    matched exactly once; exactly as many hunks as the key records defects (six
    in the shipped table, ``EXPECTED_HUNKS``); that reversing the
    edits reproduces the source byte for byte; that each counterpart text is
    present and untouched; that ``planted.diff`` is the current diff; and, with
    ``manifest``, that the committable manifest describes this copy.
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
    present = (sorted(p.relative_to(out / "files").as_posix() for p in (out / "files").rglob("*")
                      if p.is_file()) if (out / "files").is_dir() else [])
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
    if manifest is not None:
        try:
            if json.loads(manifest.read_text(encoding="utf-8")) != manifest_of(out):
                bad.append(f"{manifest} does not describe the built copy")
        except (OSError, ValueError) as e:
            bad.append(f"cannot read {manifest}: {e}")
    return bad


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------
def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("build", "verify"):
        p = sub.add_parser(name)
        p.add_argument("--source", type=Path, required=True,
                       help="git checkout of reprobuild-specs (only read through `git show`)")
        p.add_argument("--out", type=Path, required=True, help="directory for the copy and the key")
        p.add_argument("--root", type=Path, help="the experiment/ directory: the manifest goes to "
                       "its inputs/planted-manifest.json (layout.py)")
        p.add_argument("--manifest", type=Path, help="manifest path (overrides --root)")
        if name == "build":
            p.add_argument("--commit", help="source commit (default: the one the table pins)")
            p.add_argument("--table", type=Path, default=DATA / "master-table-v2.json",
                           help="v2 master table that pins the commit")
    args = ap.parse_args(argv)
    manifest = args.manifest or (layout.Layout(args.root, args.root).planted_manifest
                                 if args.root else None)
    try:
        if args.cmd == "build":
            key = build(args.source, args.out, args.commit or pinned_commit(args.table))
            if manifest:
                write_manifest(args.out, manifest)
            print(f"built {len(key['files'])} files, {len(key['defects'])} planted defects "
                  f"at {key['source_commit'][:12]}; self-check ok"
                  + (f"; manifest {manifest}" if manifest else ""))
            return 0
        problems = verify(args.source, args.out, manifest)
    except PlantedError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    for p in problems:
        print(f"PROBLEM {p}")
    print("MISMATCH" if problems else "verify ok: the copy differs from the source only at the recorded hunks")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
