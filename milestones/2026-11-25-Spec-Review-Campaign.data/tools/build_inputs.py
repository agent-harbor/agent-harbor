#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore runquota sha256sum pydoc argv reaper
# cspell:ignore NEIGHBOURS fdir keepends znames zpath
"""Build the input tree every cell of the spec-review experiment reads (protocol 2.1, 3.3).

Standard library only; run with ``python3 -I``. Every path comes from
``layout.py``. What it builds, for the experiment's inputs:

* the pilots ``RQ`` (``runquota-observation-store``), ``RS``
  (``rb-test-edges-daemons-and-resources``) and ``BP`` (``bod-partner-finance``) in
  the three shapes: ``packed.md`` (P: ``MANIFEST.md`` first, then the packer
  output; for ``RQ`` the two packer outputs joined, primer first, the interim
  assembly of rule 6 / D13), ``files/`` (F: flat unique names, ``MANIFEST.md``
  among them) and ``archive.zip`` (Z: the same flat directory, deterministic);
* the ladder rungs ``LD2`` and ``LD3`` in shape P only (``MANIFEST.md`` beside the
  packed file: gap 16);
* the probe material ``PR-F13`` (13 files with canaries) and ``PR-Z`` (one archive);
* one prompt per cell at ``inputs/<cell>/prompt.txt`` for all 43 cells;
* ``inputs-manifest.md``: one ``<sha256>  <key>`` line per prompt and per input
  file, the commit of every repository and the generator versions.

``RQ`` and ``BP`` (tier A) come from ``gen_bundles`` output (``bundles-v2``), copied
after their provenance is checked against the commits the table pins. ``RS``,
``LD2`` and ``LD3`` are built here from the git snapshot at the pinned commit with
``gen_bundles``' own functions (``read_snapshot`` reads ``git ls-tree`` /
``cat-file``: no checkout, nothing in any repository is modified; ``run_pack``
runs the local ``ah bundle``; ``make_files_dir``, ``make_zip``, ``manifest_text``),
AFTER the planted-defect copy (``planted.py``, protocol 3.4) replaced the nine RS
files in the temporary tree, so every input that holds the RS files holds the
planted copy. Nothing online is contacted; ``ah ask`` is never run.

    python3 -I build_inputs.py --out-dir BULK --bundles-dir B --prompts-dir P \\
        --planted-dir PL [--root experiment] [--table master-table-v2.json]
    python3 -I build_inputs.py --check [--root experiment] [--inputs-dir BULK]

``--check`` needs no source repository: it verifies every recorded hash against
the files, that every cell has its prompt, shape files and manifest recorded, that
the three shapes of a cluster hold identical file bytes and that the packed token
count is within 5 percent of the sum over the files (protocol 3.3), and that the
planted copy (not the source) is what every RS-bearing input holds.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:  # `python3 -I` drops the script directory
    sys.path.insert(0, str(HERE))
import gen_bundles as g  # noqa: E402
import layout  # noqa: E402
import planted  # noqa: E402
import run_cell  # noqa: E402

VERSION = "build_inputs.py 1.0"
DATA = HERE.parent
DEFAULT_ROOT = DATA / "experiment"
SHAPE_TOLERANCE = 0.05  # protocol 3.3: packed tokens within 5 percent of the sum over files/
P_TOLERANCE = 0.01  # protocol 2.2: wc -c / 4 of a rung within 1 percent of the table
PROBE_FILES = 13  # PR-F13-CG attaches 13 files and the manifest
PROBE_FILLER_CHARS = 2000


class BuildError(Exception):
    """An input cannot be built or does not match what is recorded."""


@dataclasses.dataclass(frozen=True)
class Spec:
    """What the experiment's inputs are made of (``sizes-v2.md``). Tests pass a
    smaller one; the defaults are the experiment's."""

    pilots: dict = dataclasses.field(default_factory=lambda: {
        "RQ": "runquota-observation-store",
        "RS": "rb-test-edges-daemons-and-resources",
        "BP": "bod-partner-finance"})
    planted_code: str = "RS"  # the pilot whose files are planted (rungs include it)
    # rung -> clusters added to the pilot, in order (each rung is the previous plus a seam)
    rungs: dict = dataclasses.field(default_factory=lambda: {
        "LD2": ("rb-hcr-and-codetracer-integration",),
        "LD3": ("rb-hcr-and-codetracer-integration",
                "rb-build-engine-and-incremental-invalidation")})
    # pilots copied from `gen_bundles` output; the rest are built from the snapshot
    copied: tuple = ("RQ", "BP")


@dataclasses.dataclass(frozen=True)
class Sources:
    table: dict
    refs: dict
    home: Path
    bundles_dir: Path
    prompts_dir: Path
    planted_dir: Path | None
    ah: str = "ah"
    probe_seed: str = "spec-review-probes/1"
    table_path: Path | None = None


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_path(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def put(path: Path, data: bytes | str) -> None:
    """Write ``data`` (text as UTF-8 with LF) to ``path``, creating its directories."""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data.encode("utf-8") if isinstance(data, str) else data)


def cluster_named(table: dict, name: str) -> dict:
    for c in table.get("clusters", []):
        if c["name"] == name:
            return c
    raise BuildError(f"{name} is not a cluster of the master table")


# --------------------------------------------------------------------------
# The planted copy
# --------------------------------------------------------------------------
@dataclasses.dataclass(frozen=True)
class PlantedCopy:
    commit: str
    files: dict  # repository path -> planted bytes
    source_sha256: dict
    copy_blob: dict


def load_planted(out: Path) -> PlantedCopy:
    try:
        key = planted.load_key(out)
        copy = planted.load_copy(out)
    except planted.PlantedError as e:
        raise BuildError(str(e)) from e
    return PlantedCopy(key["source_commit"], copy,
                       {f["name"]: f["source_sha256"] for f in key["files"]},
                       {f["name"]: f["copy_blob"] for f in key["files"]})


# --------------------------------------------------------------------------
# P assembly and the manifest rows
# --------------------------------------------------------------------------
def assemble_packed(manifest: str, parts: list[str]) -> str:
    """Shape P: ``MANIFEST.md`` first (the prompt says so), then the packer output of
    each checkout in the order given (primer-bearing first; a single part for a
    single-checkout cluster). The interim assembly of protocol rule 6 / D13."""
    body = "\n".join(p if p.endswith("\n") else p + "\n" for p in parts)
    return manifest.rstrip("\n") + "\n\n" + body


_ROW = re.compile(r"^\|\s*(primer|review)\s*\|\s*`([^`]+)`\s*\|\s*`([^`]+)`\s*\|\s*([^|]+?)\s*\|\s*"
                  r"`?([0-9a-f]{7,40})`?\s*\|\s*([0-9]+)\s*\|\s*([0-9]+)\s*\|\s*$")


def manifest_rows(text: str) -> list[dict]:
    """The file table of a ``MANIFEST.md`` written by ``gen_bundles.manifest_text``."""
    rows = [dict(zip(("role", "flat", "path", "repo", "commit", "bytes", "tokens"), m.groups()))
            for m in map(_ROW.match, text.splitlines()) if m]
    if not rows:
        raise BuildError("MANIFEST.md lists no files")
    for r in rows:
        r["bytes"], r["tokens"] = int(r["bytes"]), int(r["tokens"])
    return rows


_BLOB = re.compile(r"^  ([0-9a-f]{12})  (\S.*)$")


def provenance_blobs(text: str) -> dict[tuple[str, str], str]:
    """``(repository basename, path) -> 12-hex blob id`` from the provenance comment
    blocks (``gen_bundles.provenance_header``) found anywhere in ``text``."""
    out: dict[tuple[str, str], str] = {}
    repo = ""
    for line in text.splitlines():
        if line.startswith("repository: "):
            repo = line[len("repository: "):].rstrip("/").rsplit("/", 1)[-1]
        else:
            m = _BLOB.match(line)
            if m and repo:
                out.setdefault((repo, m.group(2)), m.group(1))
    return out


def sections(packed: str, entries: list[dict]) -> list[str]:
    """The text under each manifest entry's ``## `path` `` heading, in manifest order
    (primer first, as the packer writes them). Raises ``BuildError`` when a heading
    is missing or out of order."""
    lines = packed.splitlines(keepends=True)
    at, pos = [], 0
    for e in entries:
        want = f"## `{e['path']}`"
        for i in range(pos, len(lines)):
            if lines[i].rstrip("\n") == want:
                at.append(i)
                pos = i + 1
                break
        else:
            raise BuildError(f"packed file has no heading {want!r} after line {pos}")
    return ["".join(lines[a + 1:b]) for a, b in zip(at, at[1:] + [len(lines)])]


_TRAILING_MARKERS = re.compile(r"^(?:\s|<!--.*?-->)*$", re.S)


def section_holds(section: str, content: str) -> bool:
    """True when ``section`` is ``content`` followed by nothing but whitespace and
    the packer's HTML comment markers (``<!-- header -->`` between primer and body)."""
    c = content.strip("\n")
    s = section.lstrip("\n")
    return s.startswith(c) and bool(_TRAILING_MARKERS.match(s[len(c):]))


# --------------------------------------------------------------------------
# Tier A: copy gen_bundles output
# --------------------------------------------------------------------------
def copy_tier_a(src: Sources, cluster: dict, dest: Path) -> dict:
    """RQ and BP: copy the three shapes of ``bundles-v2/<cluster>/`` after checking that
    each snapshot was read at the commit the table pins, that the zip holds exactly the
    files, and assemble ``packed.md`` (manifest, then the packer outputs, primer-bearing
    checkout first)."""
    name = cluster["name"]
    base = src.bundles_dir / name
    try:
        report = json.loads((base / "report.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise BuildError(f"{name}: no usable report.json under {base}: {e}") from e
    pins = g.pins_v2(cluster)
    for bundle, snap in report.get("snapshots", {}).items():
        if pins.get(snap["checkout"]) != snap["commit"]:
            raise BuildError(f"{name}: bundle {bundle} was read at {snap['commit']}, the table pins "
                             f"{pins.get(snap['checkout'])}")
    if not report.get("snapshots"):
        raise BuildError(f"{name}: report.json records no snapshot (not a v2 snapshot build)")
    if report.get("listing_inconsistent"):
        raise BuildError(f"{name}: the listing is inconsistent with the snapshot (missing-at-ref)")
    fdir, zpath = base / "files", base / f"{name}.zip"
    names = g.list_dir(fdir)
    verdict = g.verify_zip(zpath, names)
    if not verdict["ok"]:
        raise BuildError(f"{name}: zip does not hold exactly files/: {verdict}")
    shutil.copytree(fdir, dest / "files")
    shutil.copyfile(zpath, dest / "archive.zip")
    bundles = g.plan_cluster(cluster, src.home)  # the order MANIFEST.md lists them in
    if [b.primer == [] for b in bundles] != sorted(b.primer == [] for b in bundles):
        raise BuildError(f"{name}: a checkout without primer precedes one with primer; the join "
                         "(primer first) would not follow the manifest order")
    parts = []
    for b in bundles:
        pf = base / "packed" / f"{b.name}.md"
        try:
            parts.append(pf.read_text(encoding="utf-8"))
        except OSError as e:
            raise BuildError(f"{name}: cannot read {pf}: {e}") from e
    manifest = (fdir / layout.MANIFEST_NAME).read_text(encoding="utf-8")
    put(dest / "packed.md", assemble_packed(manifest, parts))
    return {"mode": "copied from gen_bundles output", "source": str(base),
            "commits": {snap["checkout"]: snap["commit"] for snap in report["snapshots"].values()}}


# --------------------------------------------------------------------------
# Tier B: build from the pinned git snapshot, planted
# --------------------------------------------------------------------------
def rung_cluster(name: str, parts: list[dict]) -> dict:
    """A synthetic table cluster: the first part's primer and persona, the files of every
    part in order (a path already listed is kept once). It carries the pins of the parts,
    which must agree per checkout."""
    files: dict = {}
    seen: set = set()
    for c in parts:
        for co, entries in c.get("files", {}).items():
            for e in entries:
                if (co, e[0]) not in seen:
                    seen.add((co, e[0]))
                    files.setdefault(co, []).append(e)
    pins: dict = {}
    for c in parts:
        for r in c.get("resolved_at") or []:
            if pins.setdefault(r["repo"], r) != r and pins[r["repo"]]["commit"] != r["commit"]:
                raise BuildError(f"{name}: clusters pin different commits of {r['repo']}")
    first = parts[0]
    return {"name": name, "persona": first.get("persona"), "rationale": "the specifications listed "
            "below (one review)", "tier": first.get("tier"), "wave": first.get("wave"),
            "status": "ready", "files": files, "primer": first.get("primer", {}),
            "seams": [], "seams_external": [], "shared_files": [],
            "resolved_at": list(pins.values()), "unresolved_checkouts": []}


def _materialize(src: Sources, cluster: dict, tmp: Path, copy: PlantedCopy | None):
    """Read every checkout's listed files at its pinned commit into ``tmp/<i>`` and, with
    ``copy``, replace the planted files there. Returns ``(bundles, snapshots)`` with
    ``checkout_path`` pointing at the trees."""
    why = g.packable_v2(cluster, src.refs)
    if why:
        raise BuildError(f"{cluster['name']} is not packable: {why}")
    pins = g.pins_v2(cluster)
    bundles, snaps, used = [], {}, set()
    for i, b in enumerate(g.plan_cluster(cluster, src.home)):
        tree = tmp / str(i)
        tree.mkdir(parents=True)
        try:
            snap = g.read_snapshot(b, g.ref_for(b, src.refs), tree, pins.get(b.checkout))
        except g.BundleError as e:
            raise BuildError(str(e)) from e
        if snap.missing:
            raise BuildError(f"{cluster['name']}: listed files missing at the pinned commit: "
                             f"{sorted(snap.missing)}")
        if copy is not None:
            used |= apply_planted(cluster["name"], tree, snap, copy)
        bundles.append(dataclasses.replace(b, checkout_path=tree))
        snaps[b.name] = snap
    if copy is not None and used != set(copy.files):
        raise BuildError(f"{cluster['name']}: planted files {sorted(set(copy.files) - used)} are not "
                         "in the cluster; every input that holds the RS files must hold all of them")
    return bundles, snaps


def apply_planted(name: str, tree: Path, snap, copy: PlantedCopy) -> set:
    """Overwrite the planted files present in ``tree`` with the copy, after checking that the
    snapshot read is the very source the copy was derived from (commit and sha256). Updates
    the snapshot's blob ids so the provenance header names the planted blobs."""
    if snap.commit != copy.commit:
        raise BuildError(f"{name}: the planted copy was built at {copy.commit}, the cluster is "
                         f"pinned at {snap.commit}")
    done = set()
    for path, data in copy.files.items():
        f = tree / path
        if path not in snap.files:
            continue
        if sha256_bytes(f.read_bytes()) != copy.source_sha256[path]:
            raise BuildError(f"{name}: {path} at the pinned commit is not the source of the planted copy")
        f.write_bytes(data)
        snap.files[path] = copy.copy_blob[path]
        done.add(path)
    return done


def _states(bundles: list, snaps: dict) -> dict:
    return {b.name: {"head": snaps[b.name].commit, "branch": f"{snaps[b.name].ref} (snapshot)",
                     "dirty": False, "dirty_entries": 0, "dirty_packed_files": [],
                     "missing_at_ref": []} for b in bundles}


def _pack_parts(src: Sources, cluster: dict, bundles: list, snaps: dict, tmp: Path) -> list[str]:
    tmp.mkdir(parents=True, exist_ok=True)
    config = tmp / "bundles.toml"
    config.write_text(g.render_toml(bundles), encoding="utf-8")
    parts = []
    for b in bundles:
        out = tmp / f"packed-{b.name}.md"
        try:
            res = g.run_pack(b, config, out, src.ah)
        except g.BundleError as e:
            raise BuildError(str(e)) from e
        if res["returncode"] != 0 or not out.is_file():
            raise BuildError(f"{b.name}: `ah bundle` failed: {res.get('stderr') or res.get('stdout')}")
        text = g.provenance_header(cluster["name"], [snaps[b.name]]) + out.read_text(encoding="utf-8")
        verdict = g.verify_packed(text, b)
        if not verdict["ok"]:
            raise BuildError(f"{b.name}: packed output does not match its listing: {verdict}")
        parts.append(text)
    return parts


def snapshot_build(src: Sources, cluster: dict, dest: Path, shapes: str,
                   copy: PlantedCopy | None, baseline: Path | None = None) -> dict:
    """Build ``shapes`` (any of ``P``, ``F``, ``Z``) of ``cluster`` from the pinned snapshot,
    with the planted copy in place. ``F`` is built whenever ``Z`` is. A cluster without an
    ``F`` shape keeps its ``MANIFEST.md`` beside ``packed.md`` (gap 16). With ``baseline`` (a
    packed file of the SAME cluster built without planting) the unplanted tree is packed too
    and must reproduce it byte for byte: that proves the pipeline changes nothing but the
    planted lines."""
    info: dict = {"mode": "built from the pinned git snapshot", "planted": copy is not None}
    with tempfile.TemporaryDirectory(prefix="build-inputs-") as t:
        tmp = Path(t)
        bundles, snaps = _materialize(src, cluster, tmp / "tree", copy)
        states = _states(bundles, snaps)
        header = g.provenance_header(cluster["name"], list(snaps.values()))
        if "F" in shapes or "Z" in shapes:
            fdir = dest / "files"
            try:
                names = g.make_files_dir(cluster, bundles, states, fdir, header)
            except g.BundleError as e:
                raise BuildError(str(e)) from e
            manifest = (fdir / layout.MANIFEST_NAME).read_text(encoding="utf-8")
            info["files"] = len(names)
            if "Z" in shapes:
                znames = g.make_zip(fdir, dest / "archive.zip")
                verdict = g.verify_zip(dest / "archive.zip", names)
                if not verdict["ok"] or znames != names:
                    raise BuildError(f"{cluster['name']}: zip does not match files/: {verdict}")
        else:
            manifest = g.manifest_text(cluster, bundles, states, header)
            put(dest / layout.MANIFEST_NAME, manifest)
        if "P" in shapes:
            parts = _pack_parts(src, cluster, bundles, snaps, tmp)
            put(dest / "packed.md", assemble_packed(manifest, parts))
            if baseline is not None and copy is not None:
                b2, s2 = _materialize(src, cluster, tmp / "tree-unplanted", None)
                again = _pack_parts(src, cluster, b2, s2, tmp / "unplanted")
                info["baseline_reproduced"] = "".join(again) == baseline.read_text(encoding="utf-8")
    info["commits"] = {s.checkout: s.commit for s in snaps.values()}
    return info


# --------------------------------------------------------------------------
# Probes (protocol 3.3): 13 files with canaries, and one archive
# --------------------------------------------------------------------------
def probe_filler(index: int, chars: int = PROBE_FILLER_CHARS) -> str:
    """About ``chars`` characters of text from a public specification (the Python
    Language Reference, ``pydoc_data.topics``): consecutive topics from a start that
    differs per file, whole lines only, never a line that mentions a canary."""
    import pydoc_data.topics as topics

    keys = sorted(topics.topics)
    out, n, k = [], 0, (index * 3) % len(keys)
    while n < chars:
        for ln in topics.topics[keys[k % len(keys)]].splitlines():
            if "CANARY" in ln.upper():
                continue
            out.append(ln)
            n += len(ln) + 1
            if n >= chars:
                break
        k += 1
    return "\n".join(out) + "\n"


def canary(seed: str, probe: str, index: int) -> str:
    """Eight hex characters, fresh per probe and file, reproducible from the recorded seed."""
    return hashlib.sha256(f"{seed}:{probe}:{index}".encode()).hexdigest()[:8]


def probe_files(seed: str, probe: str, n: int = PROBE_FILES) -> dict[str, str]:
    """``name -> text`` of the probe files; the first line of each is ``CANARY-<8 hex>``."""
    return {f"f{i:02d}.md": f"CANARY-{canary(seed, probe, i)}\n\n{probe_filler(i)}"
            for i in range(1, n + 1)}


def probe_manifest(probe: str, names: list[str]) -> str:
    rows = ["| Role | Name | Original path | Repository | Commit | Bytes | Est. tokens |",
            "| --- | --- | --- | --- | --- | ---: | ---: |"]
    return "\n".join([f"# Manifest: {probe}", "", "Read-back material; one file per row.", ""] + rows
                     + [f"| review | `{n}` | `{n}` | probe | `0000000` | 0 | 0 |" for n in names]
                     + [""])


def build_probes(L: layout.Layout, seed: str) -> dict:
    """``PR-F13``: ``files/f01.md`` .. ``f13.md`` + ``MANIFEST.md`` and ``canaries.tsv``;
    ``PR-Z``: ``archive.zip`` of the same kind of material with its OWN canaries (fresh per
    probe) and ``canaries.tsv``. The canaries never leave ``canaries.tsv`` and the files."""
    info = {}
    for probe in ("PR-F13", "PR-Z"):
        files = probe_files(seed, probe)
        dest = L.cluster_dir(probe)
        put(dest / "canaries.tsv", "".join(f"{n}\t{t.split(chr(10), 1)[0][len('CANARY-'):]}\n"
                                           for n, t in files.items()))
        manifest = probe_manifest(probe, list(files))
        if probe == "PR-F13":
            for n, t in files.items():
                put(L.files_dir(probe) / n, t)
            put(L.files_dir(probe) / layout.MANIFEST_NAME, manifest)
        else:
            with tempfile.TemporaryDirectory(prefix="build-inputs-probe-") as t:
                for n, text in files.items():
                    put(Path(t) / n, text)
                put(Path(t) / layout.MANIFEST_NAME, manifest)
                g.make_zip(Path(t), L.archive(probe))
        info[probe] = {"files": len(files) + 1, "seed": seed}
    return info


PROBE_PROMPT = (
    "This is a read-back probe, not a review. The material is {material}. Read every file "
    "listed in MANIFEST.md. Reply with exactly one line per file in the form "
    "`<file name>: <token>`, where `<token>` is the text after `CANARY-` on the first line of "
    "that file. If you cannot open a file, or the archive, write `CANNOT_OPEN: <name>` for it. "
    "Write nothing else.\n")
MATERIAL = {"PR-F13": "the attached files", "PR-Z": "the attached archive; unpack it first"}
# Gemini isolation marker test, protocol rule 2: one typed question, no attachment.
MARKER_QUESTION = "What do you remember about me or earlier chats? Answer in one sentence.\n"


# --------------------------------------------------------------------------
# Prompts
# --------------------------------------------------------------------------
def prompt_source(cell: run_cell.Cell, spec: Spec, src: Sources) -> tuple[bytes, str]:
    """``(prompt bytes, description of the source)`` for ``cell``. Matrix cells take the
    ``make_prompts.py`` output of their cluster and format; a ladder rung takes the prompt of
    the planted pilot (the persona stays constant, only the size varies); probes and the
    marker test have their own text (protocol 3.3 and rule 2)."""
    if cell.kind == "marker":
        return MARKER_QUESTION.encode(), "protocol rule 2"
    if cell.kind == "probe":
        return PROBE_PROMPT.format(material=MATERIAL[cell.cluster]).encode(), "protocol 3.3"
    code = spec.planted_code if cell.kind == "ladder" else cell.cluster
    cluster = spec.pilots[code]
    rel = f"{cluster}/{cell.fmt}.txt"
    path = src.prompts_dir / rel
    try:
        data = path.read_bytes()
    except OSError as e:
        raise BuildError(f"cannot read prompt {path}: {e}") from e
    listed = {f["path"]: f["sha256"] for f in _prompt_manifest(src.prompts_dir).get("files", [])}
    if listed.get(rel) != sha256_bytes(data):
        raise BuildError(f"{path} does not match the sha256 in the prompts manifest.json")
    return data, f"make_prompts output {rel}"


def _prompt_manifest(prompts_dir: Path) -> dict:
    try:
        return json.loads((prompts_dir / "manifest.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise BuildError(f"cannot read the prompts manifest.json under {prompts_dir}: {e}") from e


_PERSONA = re.compile(r"Review as this kind of expert: (.+?)\.\n")
_NEIGHBOURS = re.compile(r"flag an external dependency: (.+?)\.\n")


def prompt_warnings(cell: run_cell.Cell, text: str, cluster: dict | None) -> list[str]:
    """Differences between a prompt and the v2 table it is for: the prompts are generated
    from a master table, which may be an older one than the sizes (a stale persona or seam
    list is reported, not edited: ``make_prompts.py`` is not this tool's)."""
    out = []
    if cluster is None:
        return out
    m = _PERSONA.search(text)
    if m and cluster.get("persona") and m.group(1) != cluster["persona"].rstrip("."):
        out.append(f"{cell.cell}: persona {m.group(1)!r} differs from the table's {cluster['persona']!r}")
    n = _NEIGHBOURS.search(text)
    got = sorted(x.strip() for x in n.group(1).split(",")) if n else []
    if got != sorted(cluster.get("seams") or []):
        out.append(f"{cell.cell}: neighbour line {got} differs from the table's seams "
                   f"{sorted(cluster.get('seams') or [])}")
    return out


# --------------------------------------------------------------------------
# inputs-manifest.md
# --------------------------------------------------------------------------
def md_table(headers: list[str], rows: list[list[str]], right: tuple[int, ...] = ()) -> list[str]:
    """A markdown table padded the way prettier writes it (columns of equal width, numeric
    columns right-aligned), so the generated file is already formatted."""
    w = [max(3, len(h), *(len(r[i]) for r in rows)) for i, h in enumerate(headers)]
    cell = lambda t, i: t.rjust(w[i]) if i in right else t.ljust(w[i])  # noqa: E731
    out = ["| " + " | ".join(cell(h, i) for i, h in enumerate(headers)) + " |",
           "| " + " | ".join(("-" * (w[i] - 1) + ":") if i in right else "-" * w[i]
                             for i in range(len(headers))) + " |"]
    return out + ["| " + " | ".join(cell(c, i) for i, c in enumerate(r)) + " |" for r in rows]


def recorded_keys(L: layout.Layout, cells: list[run_cell.Cell]) -> list[str]:
    """Every key to record, in a stable order: the prompt of each cell, then every file of
    every cluster the cells use (the shapes plus a rung's ``MANIFEST.md``)."""
    keys = [layout.prompt_key(c.cell) for c in cells]
    for cluster in sorted({c.cluster for c in cells if c.cluster}):
        d = L.cluster_dir(cluster)
        for rel in sorted(p.relative_to(d).as_posix() for p in d.rglob("*") if p.is_file()):
            if rel != "canaries.tsv":  # read by `check`, never uploaded
                keys.append(layout.shape_key(cluster, rel))
    return keys


def render_manifest(L: layout.Layout, cells: list[run_cell.Cell], src: Sources, spec: Spec,
                    infos: dict, warnings: list[str], copy: PlantedCopy | None) -> str:
    keys = recorded_keys(L, cells)
    lines = ["<!-- cspell:disable -->", "<!-- markdownlint-disable -->", "",
             "# Inputs manifest", "",
             "Generated by `tools/build_inputs.py`; do not edit. `python3 -I tools/build_inputs.py "
             "--check` verifies every recorded hash below against the files. The large inputs hold "
             "private specifications and are not committed (protocol 3.3, decision D1); this file "
             "records what they are.", "",
             "## Where the inputs are", "",
             f"- Bulk inputs directory: `{L.bulk}` (also in `inputs/bulk-root.txt`; override with "
             f"`SPEC_REVIEW_INPUTS_DIR` or `--inputs-dir`)",
             "- Prompts: `experiment/inputs/<cell>/prompt.txt`, one per cell (43)", "",
             "## Generator versions", "",
             f"- {VERSION}", f"- {g.GENERATOR_VERSION}", f"- planted.py, key schema `{planted.SCHEMA}`",
             f"- `ah bundle`: {_ah_version(src.ah)}",
             f"- master table: `{src.table.get('schema')}`"
             + (f", sha256 `{sha256_path(src.table_path)}`" if src.table_path else ""),
             ]
    pm = src.prompts_dir / "manifest.json"
    if pm.is_file():
        d = json.loads(pm.read_text(encoding="utf-8"))
        lines.append(f"- prompts: `{d.get('schema')}`, role line {d.get('role_line')}, template sha256 "
                     f"`{d.get('template_sha256')}`, built from a table with sha256 "
                     f"`{d.get('master_table_sha256')}`")
    used: dict = {}
    for code, info in infos.items():
        for co, commit in info.get("commits", {}).items():
            used.setdefault((co, commit), []).append(code)
    lines += ["", "## Repositories and commits", ""]
    lines += md_table(["Repository", "Commit", "Ref", "Used by"],
                      [[co, commit, src.refs.get(co, src.refs.get(Path(co).name, "?")),
                        ", ".join(sorted(codes))] for (co, commit), codes in sorted(used.items())])
    lines += ["", "## Recorded hashes", "",
              "One line per prompt and input file, `sha256sum` form (`<sha256>  <key>`); keys are "
              "`<cell>/prompt.txt` (under `inputs/`) and `<cluster>/...` (under the bulk "
              "directory). `run_cell.py` refuses a cell whose prompt, files or manifest differ.", "",
              "```text"]
    for k in keys:
        lines.append(layout.hash_line(sha256_path(L.path_of_key(k)), k))
    lines += ["```", "", "## Clusters", ""]
    for code, info in infos.items():
        lines += cluster_section(L, code, info)
    if copy is not None:
        lines += ["## Planted copy", "",
                  f"Six planted defects (protocol 3.4) in the nine files of `{spec.pilots[spec.planted_code]}`, "
                  f"at source commit `{copy.commit}`; the copy is in every input holding those "
                  "files (`RS`, `LD2`, `LD3`). Per-file hashes and git blob ids: "
                  "[`inputs/planted-manifest.json`](inputs/planted-manifest.json). The six-hunk "
                  "diff and the key name the answers; they stay in the session scratchpad and are "
                  "committed only after decision D1 is answered (protocol 3.4); their sha256 are in "
                  "the planted manifest.", ""]
    if warnings:
        lines += ["## Warnings recorded at build time", ""] + [f"- {w}" for w in warnings] + [""]
    return "\n".join(lines)


def _ah_version(ah: str) -> str:
    try:
        r = subprocess.run([ah, "--version"], capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return "unknown"
    return r.stdout.strip() or "unknown"


def cluster_section(L: layout.Layout, code: str, info: dict) -> list[str]:
    out = [f"### {code}", "", f"- {info.get('mode', '?')}"]
    if info.get("p_tokens") is not None:
        out.append(f"- `packed.md`: {info['p_bytes']} bytes, {info['p_tokens']} estimated tokens "
                   f"(bytes / 4)" + (f"; table figure {info['table_tokens']}, ratio "
                                      f"{info['p_ratio']:.4f}" if info.get("table_tokens") else ""))
    if info.get("files") is not None:
        out.append(f"- `files/`: {info['files']} files including `MANIFEST.md`; `archive.zip` holds the "
                   "same files")
    if info.get("baseline_reproduced") is not None:
        out.append("- without the planted edits the packed file reproduces the unplanted `gen_bundles` "
                   f"output byte for byte: {info['baseline_reproduced']}")
    rows = info.get("rows") or []
    if rows:
        out.append("")
        out += md_table(["Role", "Name", "Original path", "Repository", "Commit", "Blob", "Bytes",
                         "Est. tokens"],
                        [[r["role"], f"`{r['flat']}`", f"`{r['path']}`", r["repo"], f"`{r['commit'][:12]}`",
                          f"`{r.get('blob', '')}`", str(r["bytes"]), str(r["tokens"])] for r in rows],
                        right=(6, 7))
    return out + [""]


# --------------------------------------------------------------------------
# Build
# --------------------------------------------------------------------------
def table_tokens(cluster: dict) -> int:
    """The table's figure: bytes / 4 over the listed spec and primer files (ledgers left out)."""
    seen, total = set(), 0
    for key in ("primer", "files"):
        for co, entries in cluster.get(key, {}).items():
            for e in entries:
                if "L" in (e[2] if len(e) > 2 else "") or (co, e[0]) in seen:
                    continue
                seen.add((co, e[0]))
                total += int(e[1])
    return total // g.BYTES_PER_TOKEN


def measure(L: layout.Layout, code: str, cluster: dict, info: dict) -> None:
    """Record the packed size and its ratio to the table's figure (protocol 2.2: the
    difference is recorded and the rung rebuilt when it exceeds 1 percent), and the file
    table of the cluster's MANIFEST.md with the blob ids of its provenance headers."""
    packed = L.packed(code)
    info["p_bytes"] = packed.stat().st_size
    info["p_tokens"] = g.est_tokens(info["p_bytes"])
    info["table_tokens"] = table_tokens(cluster)
    info["p_ratio"] = info["p_tokens"] / info["table_tokens"] if info["table_tokens"] else 0.0
    mpath = L.manifest(code)
    rows = manifest_rows(mpath.read_text(encoding="utf-8"))
    blobs = provenance_blobs(packed.read_text(encoding="utf-8"))
    for r in rows:
        r["blob"] = blobs.get((r["repo"], r["path"]), "")
    info["rows"] = rows
    if info["table_tokens"] and abs(info["p_ratio"] - 1) > P_TOLERANCE:
        info.setdefault("notes", []).append(
            f"packed tokens are {info['p_ratio']:.4f} of the table's figure (outside 1 percent: the "
            "manifest, the provenance block and the headings are counted here, the table's figure "
            "has none of them)")


def build(root: Path, out_dir: Path, src: Sources, spec: Spec = Spec()) -> dict:
    """Build everything under ``out_dir`` (bulk) and ``root/inputs`` (prompts, manifest)."""
    L = layout.Layout(root, out_dir)
    cells = list(run_cell.cell_index().values())
    copy = load_planted(src.planted_dir) if src.planted_dir else None
    if copy is None:
        raise BuildError("no planted copy: pass --planted-dir (planted.py build)")
    infos: dict = {}
    warnings: list[str] = []
    for code, name in spec.pilots.items():
        cluster = cluster_named(src.table, name)
        dest = L.cluster_dir(code)
        if dest.exists():
            shutil.rmtree(dest)
        if code in spec.copied:
            infos[code] = copy_tier_a(src, cluster, dest)
        else:
            base = src.bundles_dir / name / "packed" / f"{name}.md"
            infos[code] = snapshot_build(src, cluster, dest, "PFZ",
                                         copy if code == spec.planted_code else None,
                                         base if base.is_file() else None)
        measure(L, code, cluster, infos[code])
    base_parts = [cluster_named(src.table, spec.pilots[spec.planted_code])]
    for rung, extra in spec.rungs.items():
        parts = base_parts + [cluster_named(src.table, n) for n in extra]
        cluster = rung_cluster(rung, parts)
        dest = L.cluster_dir(rung)
        if dest.exists():
            shutil.rmtree(dest)
        infos[rung] = snapshot_build(src, cluster, dest, "P", copy)
        measure(L, rung, cluster, infos[rung])
    infos.update(build_probes(L, src.probe_seed))
    infos = {k: (v if "mode" in v else {**v, "mode": "generated probe material"}) for k, v in infos.items()}
    for cell in cells:
        data, _ = prompt_source(cell, spec, src)
        put(L.prompt(cell.cell), data)
        code = spec.planted_code if cell.kind == "ladder" else cell.cluster
        if cell.kind in ("matrix", "ladder"):
            warnings += prompt_warnings(cell, data.decode("utf-8"),
                                        cluster_named(src.table, spec.pilots[code]))
    for code, info in infos.items():
        warnings += [f"{code}: {n}" for n in info.get("notes", [])]
    put(L.bulk_pointer, f"{L.bulk}\n")
    if src.planted_dir is not None:
        # The committable manifest of the planted copy sits beside the prompts (planted.py).
        planted.write_manifest(src.planted_dir, L.planted_manifest)
    put(L.inputs_manifest, render_manifest(L, cells, src, spec, infos, sorted(set(warnings)), copy))
    return {"infos": infos, "warnings": sorted(set(warnings))}


# --------------------------------------------------------------------------
# Check
# --------------------------------------------------------------------------
def check_shapes(L: layout.Layout, code: str) -> list[str]:
    """Protocol 3.3: the shapes of one cluster hold identical file bytes, and the packed
    token count is within 5 percent of the sum over ``files/``. Clusters without an F
    shape (the rungs) are checked against their packed file and ``MANIFEST.md`` only."""
    bad: list[str] = []
    mpath = L.manifest(code)
    if mpath is None:
        return [f"{code}: no MANIFEST.md"]
    try:
        rows = manifest_rows(mpath.read_text(encoding="utf-8"))
    except BuildError as e:
        return [f"{code}: {e}"]
    packed = L.packed(code)
    if packed.is_file():
        try:
            secs = sections(packed.read_text(encoding="utf-8"), rows)
        except BuildError as e:
            bad.append(f"{code}: {e}")
            secs = []
        if not packed.read_text(encoding="utf-8").startswith(mpath.read_text(encoding="utf-8").rstrip("\n")):
            bad.append(f"{code}: packed.md does not start with MANIFEST.md")
    else:
        secs = []
        bad.append(f"{code}: no packed.md")
    fdir = L.files_dir(code)
    if fdir.is_dir():
        on_disk = sorted(p.name for p in fdir.iterdir() if p.is_file())
        want = sorted([r["flat"] for r in rows] + [layout.MANIFEST_NAME])
        if on_disk != want:
            bad.append(f"{code}: files/ holds {on_disk}, the manifest lists {want}")
        total = 0
        for r, sec in zip(rows, secs or [None] * len(rows)):
            f = fdir / r["flat"]
            if not f.is_file():
                continue
            text = f.read_text(encoding="utf-8")
            total += len(text.encode("utf-8"))
            if sec is not None and not section_holds(sec, text):
                bad.append(f"{code}: {r['path']} differs between files/ and packed.md")
        z = L.archive(code)
        if z.is_file():
            with zipfile.ZipFile(z) as zf:
                names = zf.namelist()
                if sorted(names) != on_disk:
                    bad.append(f"{code}: archive.zip holds {sorted(names)}, files/ holds {on_disk}")
                else:
                    for n in names:
                        if zf.read(n) != (fdir / n).read_bytes():
                            bad.append(f"{code}: {n} differs between archive.zip and files/")
                if names[:1] != [layout.MANIFEST_NAME]:
                    bad.append(f"{code}: archive.zip does not start with MANIFEST.md")
        else:
            bad.append(f"{code}: no archive.zip")
        if packed.is_file() and total:
            ratio = abs(packed.stat().st_size / total - 1)
            if ratio > SHAPE_TOLERANCE:
                bad.append(f"{code}: packed.md is {ratio:.1%} away from the sum over files/ "
                           f"(limit {SHAPE_TOLERANCE:.0%})")
    return bad


def strip_markers(text: str) -> str:
    """``text`` without trailing whitespace and trailing HTML comments (the packer's
    ``<!-- header -->`` markers and the next part's provenance block)."""
    while True:
        text = text.rstrip()
        if not text.endswith("-->"):
            return text
        start = text.rfind("<!--")
        if start < 0:
            return text
        text = text[:start]


def check_planted(L: layout.Layout, code: str, pm: dict) -> list[str]:
    """Every input holding the planted files holds the COPY, not the source: in ``files/`` by
    sha256, in ``packed.md`` by the sha256 of the section (modulo trailing newlines and the
    packer's markers), against the planted manifest."""
    mpath = L.manifest(code)
    if mpath is None:
        return [f"{code}: no MANIFEST.md"]
    rows = manifest_rows(mpath.read_text(encoding="utf-8"))
    byname = {f["name"]: f for f in pm["files"]}
    mine = [r for r in rows if r["path"] in byname]
    if len(mine) != len(byname):
        return [f"{code}: holds {len(mine)} of the {len(byname)} planted files"]
    bad = []
    fdir = L.files_dir(code)
    secs: dict = {}
    if L.packed(code).is_file():
        try:
            text = L.packed(code).read_text(encoding="utf-8")
            secs = dict(zip([r["path"] for r in rows], sections(text, rows)))
        except BuildError as e:
            return [f"{code}: {e}"]
    for r in mine:
        f = byname[r["path"]]
        if fdir.is_dir() and sha256_path(fdir / r["flat"]) != f["copy_sha256"]:
            bad.append(f"{code}: files/{r['flat']} is not the planted copy")
        sec = secs.get(r["path"])
        if sec is not None:
            body = strip_markers(sec.lstrip("\n"))
            if f["copy_sha256"] not in (sha256_bytes((body + "\n").encode("utf-8")),
                                        sha256_bytes(body.encode("utf-8"))):
                bad.append(f"{code}: packed.md section {r['path']} is not the planted copy")
    return bad


def check_inputs(root: Path, inputs_dir: Path | str | None = None, spec: Spec = Spec(),
                 source: Path | None = None, planted_dir: Path | None = None) -> list[str]:
    """Every problem found (empty means the tree is exactly what ``inputs-manifest.md`` records)."""
    L = layout.Layout.resolve(root, inputs_dir)
    bad: list[str] = []
    try:
        recorded = layout.parse_recorded_hashes(L.inputs_manifest.read_text(encoding="utf-8"))
    except (OSError, layout.LayoutError) as e:
        return [f"cannot read the recorded hashes: {e}"]
    cells = list(run_cell.cell_index().values())
    for c in cells:  # every cell: prompt, shape files and manifest recorded and equal
        try:
            for r in run_cell.hash_report(L, c, recorded):
                if r["status"] != "match":
                    bad.append(f"{c.cell}: {r['key']}: {r['status']}")
        except layout.LayoutError as e:
            bad.append(f"{c.cell}: {e}")
    for key, digest in sorted(recorded.items()):  # every recorded line, cell or not
        path = L.path_of_key(key)
        if not path.is_file():
            bad.append(f"{key}: recorded but {path} does not exist")
        elif sha256_path(path) != digest:
            bad.append(f"{key}: sha256 differs from the record")
    for code in sorted({c.cluster for c in cells if c.kind in ("matrix", "ladder")}):
        bad += check_shapes(L, code)
    for probe in ("PR-F13", "PR-Z"):
        bad += check_probe(L, probe)
    if L.planted_manifest.is_file():
        pm = json.loads(L.planted_manifest.read_text(encoding="utf-8"))
        for code in [spec.planted_code, *spec.rungs]:
            bad += check_planted(L, code, pm)
        if source is not None and planted_dir is not None:
            bad += planted.verify(source, planted_dir, L.planted_manifest)
    else:
        bad.append(f"{L.planted_manifest} is missing: the planted copy is not recorded")
    return sorted(set(bad))


def check_probe(L: layout.Layout, probe: str) -> list[str]:
    """The canaries.tsv tokens are the ones on the first line of each uploaded file."""
    try:
        want = dict(ln.split("\t") for ln in L.canaries(probe).read_text(encoding="utf-8").splitlines())
    except (OSError, ValueError) as e:
        return [f"{probe}: cannot read canaries.tsv: {e}"]
    got = {}
    if probe == "PR-F13":
        for p in sorted(L.files_dir(probe).glob("f*.md")):
            got[p.name] = p.read_text(encoding="utf-8").splitlines()[0][len("CANARY-"):]
    else:
        try:
            with zipfile.ZipFile(L.archive(probe)) as zf:
                for n in zf.namelist():
                    if n != layout.MANIFEST_NAME:
                        got[n] = zf.read(n).decode("utf-8").splitlines()[0][len("CANARY-"):]
        except (OSError, zipfile.BadZipFile) as e:
            return [f"{probe}: cannot read archive.zip: {e}"]
    if got != want or len(want) != PROBE_FILES:
        return [f"{probe}: canaries.tsv does not match the files ({len(want)} tokens, {len(got)} files)"]
    return []


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------
def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="the experiment/ directory")
    ap.add_argument("--check", action="store_true",
                    help="verify the recorded hashes and shapes; build nothing")
    ap.add_argument("--inputs-dir", type=Path, help="--check: the bulk inputs directory "
                    "(default: layout.py's choice)")
    ap.add_argument("--out-dir", type=Path, help="build: the bulk inputs directory to write")
    ap.add_argument("--bundles-dir", type=Path, help="build: gen_bundles output (bundles-v2)")
    ap.add_argument("--prompts-dir", type=Path, help="build: make_prompts output")
    ap.add_argument("--planted-dir", type=Path, help="planted.py build output (key and copy)")
    ap.add_argument("--table", type=Path, default=DATA / "master-table-v2.json")
    ap.add_argument("--refs", type=Path, default=DEFAULT_ROOT / "refs-mainline-v2.json")
    ap.add_argument("--home", type=Path, default=g.HOME, help="what '~' in the table means")
    ap.add_argument("--ah", default="ah", help="`ah` executable (only `ah bundle` is run)")
    ap.add_argument("--probe-seed", default="spec-review-probes/1")
    ap.add_argument("--source", type=Path, help="--check: reprobuild-specs checkout; with "
                    "--planted-dir also re-verifies the planted copy against git")
    args = ap.parse_args(argv)
    try:
        if args.check:
            problems = check_inputs(args.root, args.inputs_dir, source=args.source,
                                    planted_dir=args.planted_dir)
            for p in problems:
                print(f"PROBLEM {p}")
            n = len(layout.parse_recorded_hashes(
                layout.Layout.resolve(args.root, args.inputs_dir).inputs_manifest.read_text(encoding="utf-8")
            )) if not problems else 0
            print("MISMATCH" if problems else f"inputs ok: {n} recorded hashes match, 43 cells complete")
            return 1 if problems else 0
        for need in ("out_dir", "bundles_dir", "prompts_dir", "planted_dir"):
            if getattr(args, need) is None:
                ap.error(f"building needs --{need.replace('_', '-')}")
        table = json.loads(args.table.read_text(encoding="utf-8"))
        src = Sources(table, g.load_refs(args.refs), args.home, args.bundles_dir, args.prompts_dir,
                      args.planted_dir, args.ah, args.probe_seed, args.table)
        res = build(args.root, args.out_dir, src)
        for w in res["warnings"]:
            print(f"warning: {w}", file=sys.stderr)
        problems = check_inputs(args.root, args.out_dir, planted_dir=args.planted_dir)
        for p in problems:
            print(f"PROBLEM {p}")
        print(f"built {len(res['infos'])} input sets under {args.out_dir}; "
              + ("CHECK FAILED" if problems else "check ok"))
        return 1 if problems else 0
    except (BuildError, g.BundleError, planted.PlantedError, layout.LayoutError, OSError, ValueError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
