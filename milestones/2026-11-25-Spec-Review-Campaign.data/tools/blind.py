#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore incognito unzip unzipped unpacked unpack strerror normalise unblind bcouldn ment ments ocation
# cspell:ignore mpath
"""Blind the raw review answers and score the leak test (protocol 5.1, 3.4).

Why a script and not the manager: the judges must not be able to tell which
delivery shape (``P`` packed file, ``F`` separate files, ``Z`` zip) produced an
answer, and the person who knows the cells must not be the one editing the
text. The script makes the edits mechanically, lists every edit, and keeps the
mapping from blind id back to cell in a key file the judges never see.

What ``blind_answer`` does to one raw answer (protocol 5.1 items 1 to 3):

1. Drops everything before the first finding and after the externals section
   ("External dependencies I could not verify"). Finding markers and the end of
   the externals section are recognised by ``find_first_finding`` and
   ``find_externals_end``; an answer with no finding or no externals section
   raises ``BlindError`` (a hard failure decided before blinding, protocol 5.2).
2. Normalises every ``location`` field to ``<path> :: <heading>`` (same
   resolver for all three shapes, via the cell's ``MANIFEST.md``). ``<path>`` is
   the file's original path, prefixed ``<repository>/`` when the manifest spans
   several repositories. The manifest lists files, not headings, so the heading
   is kept as the reviewer wrote it, minus format words. A location that names
   no unique manifest file becomes ``UNRESOLVED :: <text>``.
3. Replaces by ``[X]`` the names of the delivery artefacts (``packed.md``,
   ``archive.zip`` or any ``*.zip``, ``files/``, ``review.md``, ``MANIFEST.md``,
   "Pasted text") and the words zip, archive, unpack, unzip, extract,
   attachment, attached, packed, bundle, member, "I ran", Python, "could not
   open" and a count of files seen. Flat file names (``repo__dir__name.md``,
   which would reveal ``F`` and ``Z``) are first rewritten to the file's
   canonical path.

Every change is listed (line, rule, before, after) in a changes record written
BESIDE THE KEY, not beside the blind file: the list quotes the original text
and would unblind the answer if a judge saw it.

Ids and order. Ids are random six-character strings drawn from
``random.Random(f"{seed}:blind-ids")`` over the sorted cell list; the order in
which judges receive answers is ``random.Random(f"{seed}:judge-order")``
shuffling the ids (the seed rule of protocol 2.4). The seed is the first line
of ``key.tsv``. The same seed and cell set give the same ids.

Leak test (protocol 5.1): 15 readable blind answers drawn at random with a seed
(``draw_leak_sample``), each guessed for its format by two different judges: 30
guesses. Chance is one third. 17 or more correct is declared a leak in advance
(binomial tail p about 0.007; 15 correct would be about 0.04).
``score_leak`` computes the number correct and the exact binomial tail
probability and applies that rule.

Library first; the CLI is a thin wrapper::

    python3 -I blind.py blind --root experiment --seed S      # scored answers and manifests by layout.py
    python3 -I blind.py blind --manifest RQ=path/MANIFEST.md ... --seed S \\
        --out-dir answers/blind --key answers/key.tsv --changes-dir answers/changes raw/RQ-P-CG-r1.md ...
    python3 -I blind.py leak-sample --key answers/key.tsv --seed S
    python3 -I blind.py leak-score --key answers/key.tsv --guesses guesses.tsv

Limits, stated: only the "SEVERITY / location / ..." line form and a
"Location:" label form are parsed; a location in any other form is not
normalised (and its file names are still scrubbed from the text). Only the
first file named in a location is resolved; further files are recorded in the
changes list. A "files seen" count is recognised in common phrasings only.
"""

from __future__ import annotations

import argparse
import dataclasses
import random
import re
import string
import sys
from fractions import Fraction
from math import comb
from pathlib import Path

HERE = Path(__file__).resolve().parent
# `python3 -I` drops the script directory from sys.path; layout.py is a sibling.
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
import layout  # noqa: E402

REPLACEMENT = "[X]"
UNRESOLVED = "UNRESOLVED"
FORMATS = ("P", "F", "Z")
SEVERITIES = ("CRITICAL", "HIGH", "MEDIUM", "LOW")
EXTERNALS_TITLE = re.compile(r"external\s+dependencies\s+i\s+could\s+not\s+verify", re.I)
ID_ALPHABET = string.ascii_lowercase + string.digits
ID_LENGTH = 6

# Protocol 5.1 "Leak test", declared in advance.
LEAK_SAMPLE_SIZE = 15
LEAK_JUDGES_PER_ANSWER = 2
LEAK_THRESHOLD = 17
CHANCE = Fraction(1, 3)


class BlindError(Exception):
    """An answer, manifest or guess file cannot be processed as specified."""


# --------------------------------------------------------------------------
# Manifest (the resolver's only source of truth)
# --------------------------------------------------------------------------
@dataclasses.dataclass(frozen=True)
class Entry:
    role: str
    flat: str
    original: str
    repository: str


@dataclasses.dataclass(frozen=True)
class Manifest:
    entries: tuple[Entry, ...]

    @property
    def multi_repo(self) -> bool:
        return len({e.repository for e in self.entries}) > 1

    def canonical(self, e: Entry) -> str:
        """The neutral path form: ``<path>``, or ``<repository>/<path>`` when the
        cluster spans several repositories."""
        return f"{e.repository}/{e.original}" if self.multi_repo else e.original


_ROW_CELLS = 7  # Role | Name | Original path | Repository | Commit | Bytes | Est. tokens


def parse_manifest(text: str) -> Manifest:
    """The file table of a ``MANIFEST.md`` written by ``gen_bundles.py``.

    Rows with role ``primer`` or ``review`` are the files; the header row
    ``| Role | Name | Original path | Repository | Commit |`` must be present
    (an older manifest without per-file paths cannot resolve a location).
    """
    if not re.search(r"\|\s*Role\s*\|\s*Name\s*\|\s*Original path\s*\|\s*Repository\s*\|", text):
        raise BlindError("MANIFEST.md has no 'Role | Name | Original path | Repository' table")
    entries = []
    for line in text.splitlines():
        if not line.startswith("|"):
            continue
        cells = [c.strip().strip("`") for c in line.strip().strip("|").split("|")]
        if len(cells) == _ROW_CELLS and cells[0] in ("primer", "review"):
            entries.append(Entry(cells[0], cells[1], cells[2], cells[3]))
    if not entries:
        raise BlindError("MANIFEST.md lists no files")
    if len({e.flat for e in entries}) != len(entries):
        raise BlindError("MANIFEST.md repeats a flat name")
    return Manifest(tuple(entries))


# --------------------------------------------------------------------------
# Scrubbing (item 3)
# --------------------------------------------------------------------------
_NUMBER_WORDS = ("one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|thirteen|"
                 "fourteen|fifteen|sixteen|seventeen|eighteen|nineteen|twenty")
# Ordered: longer phrases before the words they contain. (rule name, regex)
_SCRUB_RULES: tuple[tuple[str, re.Pattern], ...] = tuple(
    (name, re.compile(rx, re.I if ci else 0)) for name, rx, ci in (
        ("phrase", r"\bI ran\b", False),
        ("phrase", r"\bcould not open\b|\bcouldn['\u2019]t open\b|\bcannot open\b", True),
        ("artefact", r"\bpasted text\b", True),
        ("artefact", r"(?<![\w/.-])(?:packed|review|archive)\.(?:md|zip)\b", True),
        ("artefact", r"(?<![\w.-])[\w.\-]+\.zip\b", True),
        ("artefact", r"(?<![\w.-])MANIFEST\.md\b", False),
        ("artefact", r"(?<![\w/.-])files/", False),
        ("count", rf"\b(?:\d+|{_NUMBER_WORDS})\s+(?:[\w-]+\s+)?(?:files|documents)\b", True),
        ("word", r"\bPython\b", False),
        ("word", r"\b(?:un)?zip(?:s|ped|ping)?\b", True),
        ("word", r"\b(?:un)?packed\b|\bunpack(?:s|ing)?\b|\bpacking\b", True),
        ("word", r"\barchives?d?\b", True),
        ("word", r"\bextract(?:s|ed|ing)?\b", True),
        ("word", r"\battach(?:ment|ments|ed)\b", True),
        ("word", r"\bbundles?d?\b", True),
        ("word", r"\bmembers?\b", True),
    ))
# Artefact names are matched whole (`packed.md`, not `Unpacked-Spec.md`), so a spec
# file whose name merely contains one of these words is not touched.


def scrub_text(text: str, manifest: Manifest | None = None,
               line_no: int = 0) -> tuple[str, list[tuple[int, str, str, str]]]:
    """Apply the replacement rules to ``text``; return it and the change records
    ``(line_no, rule, before, after)``.

    Flat manifest names go first, rewritten to the file's canonical path, so ``F``
    and ``Z`` do not stand out. Manifest paths are then masked while the word
    rules run, so a spec file whose name contains a listed word (say
    ``Archive-Format.md``) is not damaged.
    """
    changes: list[tuple[int, str, str, str]] = []
    masked: list[str] = []
    if manifest is not None:
        for e in sorted(manifest.entries, key=lambda x: -len(x.flat)):
            canon = manifest.canonical(e)
            if e.flat == canon:
                continue
            pattern = re.compile(r"(?<![\w.\-])(?:files/)?" + re.escape(e.flat) + r"(?![\w\-])")
            text = pattern.sub(lambda m: _note(changes, line_no, "flat-name", m.group(0), canon), text)
        paths = sorted({p for e in manifest.entries for p in (manifest.canonical(e), e.original)},
                       key=lambda p: -len(p))
        for p in paths:
            pattern = re.compile(r"(?<![\w.\-/])" + re.escape(p) + r"(?![\w\-])")

            def mask(m: re.Match) -> str:
                masked.append(m.group(0))
                return f"\ue000{len(masked) - 1}\ue001"
            text = pattern.sub(mask, text)
    for rule, rx in _SCRUB_RULES:
        text = rx.sub(lambda m, r=rule: _note(changes, line_no, r, m.group(0), REPLACEMENT), text)
    text = re.sub("\ue000(\\d+)\ue001", lambda m: masked[int(m.group(1))], text)
    return text, changes


def _note(changes: list, line_no: int, rule: str, before: str, after: str) -> str:
    changes.append((line_no, rule, before, after))
    return after


# --------------------------------------------------------------------------
# Locations (item 2)
# --------------------------------------------------------------------------
_TOKEN_SPLIT = re.compile(r"[\s`'\"(),;<>*|:]+")
_DELIVERY_PREFIX = re.compile(
    r"^(?:\./|(?:inputs|answers|unpacked|unzipped|extracted|archive|attachments?|files|mnt/data|"
    r"[A-Za-z0-9_-]+\.zip)/)+", re.I)
_LEAD_IN = re.compile(r"^[\s\-\u2014\u2013,:>/|\u00a7.]*(?:(?:sections?|heading|under|in|of)\b[\s:.]*)?", re.I)
_TRAIL_OF = re.compile(r"\s*\b(?:of|in|from|at)\s*$", re.I)


def _match_entries(manifest: Manifest, token: str) -> list[Entry]:
    """Entries a path-like token can name: exact flat name, exact canonical or
    original path, or a path suffix of one (``.../files/<flat>``, ``.../<path>``)."""
    tok = _DELIVERY_PREFIX.sub("", token.strip(".,;"))
    if not tok or "." not in tok:
        return []
    for exact in (lambda e: e.flat == tok, lambda e: manifest.canonical(e) == tok,
                  lambda e: e.original == tok):
        hits = [e for e in manifest.entries if exact(e)]
        if hits:
            return hits
    suffix = [e for e in manifest.entries
              if tok.endswith("/" + e.flat) or tok.endswith("/" + manifest.canonical(e))
              or tok.endswith("/" + e.original)]
    if suffix or "/" in tok:
        return suffix
    # a bare file name: the entries whose original basename it is (README.md may be several)
    return [e for e in manifest.entries if e.original.rsplit("/", 1)[-1] == tok]


def _clean_heading(text: str) -> str:
    """Strip markup and quotes from the edges, and one wrapping pair of parentheses."""
    text = text.strip(" `*:-\u2014\"")
    if text.startswith("(") and text.endswith(")") and text.count("(") == 1:
        text = text[1:-1].strip(" `*:-\u2014\"")
    return text


def normalise_location(raw: str, manifest: Manifest, changes: list | None = None,
                       line_no: int = 0) -> tuple[str, bool, list[str]]:
    """``(canonical text, resolved, extra files named)`` for a raw location.

    The first token naming exactly one manifest file decides the file; a token
    naming several (``README.md`` in two repositories) is skipped, so a location
    that only has an ambiguous name is ``UNRESOLVED``. Text before or after the
    file token (minus lead-in words) is the heading. Scrub changes made to the
    heading are appended to ``changes`` when given.
    """
    plain = re.sub(r"\*{2,}", "", raw).strip()
    chosen: tuple[re.Match, Entry] | None = None
    extra: list[str] = []
    for m in re.finditer(r"[^\s`'\"(),;<>*|:]+", plain):
        hits = _match_entries(manifest, m.group(0))
        if len(hits) == 1:
            if chosen is None:
                chosen = (m, hits[0])
            elif hits[0] != chosen[1]:
                extra.append(manifest.canonical(hits[0]))
    if chosen is None:
        text, ch = scrub_text(plain, manifest, line_no)
        if changes is not None:
            changes += ch
        return f"{UNRESOLVED} :: {text}", False, extra
    m, entry = chosen
    after = _clean_heading(_LEAD_IN.sub("", plain[m.end():]))
    before = _clean_heading(_TRAIL_OF.sub("", plain[:m.start()]))
    heading = after or before or "-"
    heading, ch = scrub_text(heading, manifest, line_no)
    if changes is not None:
        changes += ch
    return f"{manifest.canonical(entry)} :: {heading}", True, extra


_SLASH_FORM = re.compile(
    r"^(?P<pre>[\s>*_\-#\d.)]*\**\s*(?:CRITICAL|HIGH|MEDIUM|LOW)\s*\**\s+/\s+)(?P<loc>.+?)"
    r"(?P<post>\s+/\s+.*)?$")
_LABEL_FORM = re.compile(
    r"^(?P<pre>[\s>*_\-#\d.)]*\**\s*[Ll]ocation\b[^:\n]{0,30}:\s*\**\s*)(?P<loc>\S.*?)(?P<post>\**\s*)$")


def split_location_line(line: str) -> tuple[str, str, str] | None:
    """``(before, raw location, after)`` when ``line`` carries a location field."""
    for rx in (_SLASH_FORM, _LABEL_FORM):
        m = rx.match(line)
        if m:
            return m.group("pre"), m.group("loc"), m.group("post") or ""
    return None


# --------------------------------------------------------------------------
# Trimming (item 1)
# --------------------------------------------------------------------------
_MARKUP_PREFIX = re.compile(r"^[\s#>*_\-\[]*(?:\d+[.)]\s*)?[\s*_\[]*(?:finding\s*\d*\s*[:.\u2014\u2013-]?\s*)?"
                            r"(?:severity\s*[:=]?\s*)?[\s*_\[]*", re.I)


def is_finding_line(line: str) -> bool:
    """A line that opens a finding: it starts (after list, heading and bold
    markup, a number, "Finding N", "Severity:") with a severity word."""
    rest = _MARKUP_PREFIX.sub("", line, count=1)
    return any(re.match(rf"{s}\b", rest, re.I) and rest[:len(s)].isupper() for s in SEVERITIES)


def find_first_finding(lines: list[str]) -> int:
    for i, ln in enumerate(lines):
        if is_finding_line(ln):
            return i
    raise BlindError("no finding found (a line starting with CRITICAL, HIGH, MEDIUM or LOW)")


_EXTERNALS_HEADING = re.compile(r"^\s*(?:#+\s*|\d+[.)]\s*)?\W*external\s+dependencies", re.I)


def find_externals_end(lines: list[str]) -> int:
    """Index one past the last line of the externals section.

    The section starts at the line naming "External dependencies I could not
    verify". It runs through its list items and the blank-line-separated blocks
    belonging to them, and ends before (a) a markdown heading of the same or a
    higher level, (b) a horizontal rule, or (c) the first plain-prose paragraph
    that follows at least one list item or table row (closing chatter).
    """
    mentions = [i for i, ln in enumerate(lines) if EXTERNALS_TITLE.search(ln)]
    if not mentions:
        raise BlindError("no 'External dependencies I could not verify' section")
    # The section is the LAST heading-like mention (an earlier finding or a
    # preamble may quote the title in running text).
    headings = [i for i in mentions if _EXTERNALS_HEADING.match(lines[i])]
    start = (headings or mentions)[-1]
    level = len(m.group(0).strip()) if (m := re.match(r"^\s*#+\s", lines[start])) else 1
    seen_list, end, i = False, start + 1, start + 1
    block_start = None
    while i <= len(lines):
        ln = lines[i] if i < len(lines) else None
        if ln is None or not ln.strip():
            if block_start is not None:
                head = lines[block_start]
                is_item = bool(re.match(r"^\s*(?:[-*+]|\d+[.)]|\|)", head)) or head.startswith("  ")
                if not is_item and seen_list:
                    return end  # closing chatter: stop before this paragraph
                seen_list = seen_list or is_item
                end, block_start = i, None
            i += 1
            continue
        hm = re.match(r"^\s*(#+)\s", ln)
        if (hm and len(hm.group(1)) <= level) or re.match(r"^\s*(?:-{3,}|\*{3,}|_{3,})\s*$", ln):
            return end if block_start is None else i
        if block_start is None:
            block_start = i
        i += 1
    return min(end, len(lines))


# --------------------------------------------------------------------------
# One answer
# --------------------------------------------------------------------------
@dataclasses.dataclass
class Blinded:
    cell: str
    text: str
    changes: list[tuple[int, str, str, str]]
    locations: list[tuple[str, str, bool]]  # raw, canonical, resolved
    blind_id: str = ""
    position: int = 0


def blind_answer(cell: str, raw: str, manifest: Manifest) -> Blinded:
    """Trim, normalise locations and scrub one raw answer (no ids yet)."""
    lines = raw.replace("\r\n", "\n").split("\n")
    first = find_first_finding(lines)
    end = find_externals_end(lines)
    if end <= first:
        raise BlindError("the externals section comes before the first finding")
    changes: list[tuple[int, str, str, str]] = []
    if first:
        changes.append((1, "trim-before", f"{first} line(s)", ""))
    if end < len(lines) and any(ln.strip() for ln in lines[end:]):
        changes.append((end + 1, "trim-after", f"{sum(1 for ln in lines[end:] if ln.strip())} line(s)", ""))
    out: list[str] = []
    locs: list[tuple[str, str, bool]] = []
    for idx in range(first, end):
        line = lines[idx]
        parts = split_location_line(line)
        if parts is None:
            new, ch = scrub_text(line, manifest, idx + 1)
            changes += ch
            out.append(new)
            continue
        pre, loc, post = parts
        canon, resolved, extra = normalise_location(loc, manifest, changes, idx + 1)
        locs.append((loc, canon, resolved))
        changes.append((idx + 1, "location", loc, canon))
        if extra:
            changes.append((idx + 1, "location-extra-files", ", ".join(extra), ""))
        pre2, c1 = scrub_text(pre, manifest, idx + 1)
        post2, c2 = scrub_text(post, manifest, idx + 1)
        changes += c1 + c2
        out.append(pre2 + canon + post2)
    text = "\n".join(out).rstrip("\n") + "\n"
    return Blinded(cell, text, changes, locs)


# --------------------------------------------------------------------------
# Many answers: ids, order, key
# --------------------------------------------------------------------------
_CELL = re.compile(r"^(?P<cluster>[A-Za-z0-9]+)-(?P<format>[PFZ])-(?P<service>[A-Z]{2})-(?P<rep>r\d+)(?P<attempt>\.a\d+)?$")


def parse_cell(cell: str) -> dict[str, str]:
    m = _CELL.match(cell)
    if not m:
        raise BlindError(f"not a matrix cell id (<cluster>-<P|F|Z>-<service>-<rep>): {cell!r}")
    return {k: v or "" for k, v in m.groupdict().items()}


def assign_ids(cells: list[str], seed: str) -> dict[str, str]:
    """Unique random six-character ids, deterministic in (seed, set of cells)."""
    rng = random.Random(f"{seed}:blind-ids")
    ids: dict[str, str] = {}
    used: set[str] = set()
    for cell in sorted(cells):
        while True:
            cand = "".join(rng.choice(ID_ALPHABET) for _ in range(ID_LENGTH))
            if cand not in used:
                break
        used.add(cand)
        ids[cell] = cand
    return ids


def judge_order(ids: list[str], seed: str) -> list[str]:
    """The seeded shuffle in which judges receive the answers."""
    order = sorted(ids)
    random.Random(f"{seed}:judge-order").shuffle(order)
    return order


def blind_all(answers: dict[str, str], manifests: dict[str, Manifest], seed: str) -> list[Blinded]:
    """Blind every answer (``cell -> raw text``), assign ids and judge positions.

    ``manifests`` is keyed by cluster code (``RQ``, ``RS``, ``BP``, ``LD2``...).
    Returns the results in judge order.
    """
    if not answers:
        raise BlindError("no answers")
    results: dict[str, Blinded] = {}
    for cell, raw in sorted(answers.items()):
        cluster = parse_cell(cell)["cluster"]
        if cluster not in manifests:
            raise BlindError(f"no manifest for cluster {cluster} (cell {cell})")
        try:
            results[cell] = blind_answer(cell, raw, manifests[cluster])
        except BlindError as e:
            raise BlindError(f"{cell}: {e}") from e
    ids = assign_ids(list(results), seed)
    order = judge_order(list(ids.values()), seed)
    by_id = {v: k for k, v in ids.items()}
    for pos, bid in enumerate(order, 1):
        r = results[by_id[bid]]
        r.blind_id, r.position = bid, pos
    return sorted(results.values(), key=lambda r: r.position)


def key_text(results: list[Blinded], seed: str) -> str:
    rows = ["\t".join(("blind_id", "cell", "cluster", "format", "service", "rep", "position"))]
    for r in results:
        c = parse_cell(r.cell)
        rows.append("\t".join((r.blind_id, r.cell, c["cluster"], c["format"], c["service"],
                               c["rep"] + c["attempt"], str(r.position))))
    return f"# seed={seed}\n" + "\n".join(rows) + "\n"


def _tsv_escape(s: str) -> str:
    return s.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n")


def changes_text(r: Blinded) -> str:
    rows = ["line\trule\tbefore\tafter"]
    rows += [f"{n}\t{rule}\t{_tsv_escape(b)}\t{_tsv_escape(a)}" for n, rule, b, a in r.changes]
    return "\n".join(rows) + "\n"


def unresolved_share(results: list[Blinded]) -> dict[str, tuple[int, int]]:
    """Per format: (unresolved locations, all locations). Scoring sheet 3.5: a
    difference between formats is a resolver defect, not a result."""
    out: dict[str, list[int]] = {}
    for r in results:
        fmt = parse_cell(r.cell)["format"]
        acc = out.setdefault(fmt, [0, 0])
        acc[0] += sum(1 for _, _, ok in r.locations if not ok)
        acc[1] += len(r.locations)
    return {k: (v[0], v[1]) for k, v in sorted(out.items())}


def write_outputs(results: list[Blinded], seed: str, out_dir: Path, key_path: Path,
                  changes_dir: Path, force: bool = False) -> None:
    """Write blind copies, the judge-order list, the key and the changes records.

    Refuses to overwrite an existing key or blind file unless ``force``: a second
    run with another seed would silently orphan every judgement made on the first.
    """
    targets = [key_path, out_dir / "order.txt"] + [out_dir / f"{r.blind_id}.md" for r in results]
    clash = [str(t) for t in targets if t.exists()]
    if clash and not force:
        raise BlindError(f"refusing to overwrite: {', '.join(clash[:3])}")
    out_dir.mkdir(parents=True, exist_ok=True)
    changes_dir.mkdir(parents=True, exist_ok=True)
    key_path.parent.mkdir(parents=True, exist_ok=True)
    for r in results:
        (out_dir / f"{r.blind_id}.md").write_text(r.text, encoding="utf-8")
        (changes_dir / f"{r.blind_id}.changes.tsv").write_text(changes_text(r), encoding="utf-8")
    (out_dir / "order.txt").write_text("".join(f"{r.blind_id}\n" for r in results), encoding="utf-8")
    key_path.write_text(key_text(results, seed), encoding="utf-8")


# --------------------------------------------------------------------------
# Leak test
# --------------------------------------------------------------------------
def binomial_tail(n: int, k: int, p: Fraction = CHANCE) -> float:
    """P(X >= k) for X ~ Binomial(n, p), exact in rational arithmetic."""
    if not 0 <= k <= n:
        raise BlindError(f"k={k} outside 0..{n}")
    q = 1 - p
    return float(sum(comb(n, i) * p**i * q ** (n - i) for i in range(k, n + 1)))


def read_key(text: str) -> dict[str, dict[str, str]]:
    """``blind_id -> row`` from ``key.tsv`` text (the ``# seed=`` line is skipped)."""
    lines = [ln for ln in text.splitlines() if ln.strip() and not ln.startswith("#")]
    if not lines:
        raise BlindError("empty key")
    header = lines[0].split("\t")
    rows = {}
    for ln in lines[1:]:
        cells = ln.split("\t")
        if len(cells) != len(header):
            raise BlindError(f"key row has {len(cells)} columns, header {len(header)}: {ln!r}")
        row = dict(zip(header, cells))
        rows[row["blind_id"]] = row
    return rows


def draw_leak_sample(blind_ids: list[str], seed: str, k: int = LEAK_SAMPLE_SIZE) -> list[str]:
    """``k`` blind ids drawn at random, seeded (``{seed}:leak-sample``). Pass only
    READABLE answers (those that passed the hard checks)."""
    ids = sorted(set(blind_ids))
    if len(ids) < k:
        raise BlindError(f"only {len(ids)} readable answers, the leak test needs {k}")
    return sorted(random.Random(f"{seed}:leak-sample").sample(ids, k))


@dataclasses.dataclass(frozen=True)
class Guess:
    blind_id: str
    judge: str
    guess: str


@dataclasses.dataclass
class LeakResult:
    correct: int
    total: int
    p_value: float  # P(at least this many correct by chance), chance = 1/3
    leak: bool
    threshold: int
    by_judge: dict[str, tuple[int, int]]
    confusion: dict[tuple[str, str], int]  # (actual, guessed) -> count


def read_guesses(text: str) -> list[Guess]:
    """Tab-separated ``blind_id judge guess`` rows (an optional header is skipped)."""
    out = []
    for ln in text.splitlines():
        if not ln.strip() or ln.startswith("#"):
            continue
        cells = [c.strip() for c in ln.split("\t")]
        if cells[0] == "blind_id":
            continue
        if len(cells) != 3:
            raise BlindError(f"guess row needs blind_id, judge, guess: {ln!r}")
        out.append(Guess(cells[0], cells[1], cells[2].upper()))
    return out


def score_leak(guesses: list[Guess], key: dict[str, dict[str, str]],
               answers: int = LEAK_SAMPLE_SIZE, judges: int = LEAK_JUDGES_PER_ANSWER,
               threshold: int = LEAK_THRESHOLD) -> LeakResult:
    """Score the leak test: how many of ``answers * judges`` format guesses are
    right, the binomial tail probability under chance 1/3, and the declared rule.

    Raises ``BlindError`` unless the guesses are exactly ``answers`` distinct
    known answers, each guessed once by each of ``judges`` different judges, and
    every guess is ``P``, ``F`` or ``Z``. The declared threshold (17 of 30) is
    only meaningful for that design.
    """
    seen: dict[str, list[str]] = {}
    for g in guesses:
        if g.guess not in FORMATS:
            raise BlindError(f"guess {g.guess!r} for {g.blind_id} is not P, F or Z")
        if g.blind_id not in key:
            raise BlindError(f"blind id {g.blind_id!r} is not in the key")
        seen.setdefault(g.blind_id, []).append(g.judge)
    if len(seen) != answers:
        raise BlindError(f"guesses cover {len(seen)} answers, expected {answers}")
    for bid, js in seen.items():
        if len(js) != judges or len(set(js)) != judges:
            raise BlindError(f"{bid} was guessed by {js}, expected {judges} different judges once each")
    correct, by_judge = 0, {}
    confusion: dict[tuple[str, str], int] = {}
    for g in guesses:
        actual = key[g.blind_id]["format"]
        hit = actual == g.guess
        correct += hit
        n, c = by_judge.get(g.judge, (0, 0))
        by_judge[g.judge] = (n + 1, c + hit)
        confusion[(actual, g.guess)] = confusion.get((actual, g.guess), 0) + 1
    total = len(guesses)
    return LeakResult(correct, total, binomial_tail(total, correct), correct >= threshold,
                      threshold, {j: (c, n) for j, (n, c) in sorted(by_judge.items())}, confusion)


# --------------------------------------------------------------------------
# The experiment layout (layout.py)
# --------------------------------------------------------------------------
def answers_from_layout(root: Path, inputs_dir: Path | str | None = None
                        ) -> tuple[dict[str, str], dict[str, Manifest]]:
    """``(cell -> raw answer text, cluster -> Manifest)`` for every SCORED attempt
    under ``root`` (``layout.Layout.scored``: the last attempt whose saved check says
    ``ok`` and ``is_answer``). A retry is named ``<cell>.a<N>``, which ``parse_cell``
    already accepts, so the key records it. Needs each cluster's ``MANIFEST.md``."""
    try:
        L = layout.Layout.resolve(root, inputs_dir)
        scored = L.scored()
    except layout.LayoutError as e:
        raise BlindError(str(e)) from e
    if not scored:
        raise BlindError(f"no scored answer under {L.answers}: run `run_cell.py check` on "
                         "the attempts first")
    answers = {layout.blind_name(cell, n): _read(path) for cell, (n, path) in scored.items()}
    manifests: dict[str, Manifest] = {}
    for cell in answers:
        cluster = parse_cell(cell)["cluster"]
        if cluster in manifests:
            continue
        mpath = L.manifest(cluster)
        if mpath is None:
            raise BlindError(f"no MANIFEST.md for cluster {cluster} under {L.cluster_dir(cluster)}")
        manifests[cluster] = parse_manifest(_read(mpath))
    return answers, manifests


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------
def _read(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except OSError as e:
        raise BlindError(f"cannot read {path}: {e.strerror or e}") from e


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("blind")
    b.add_argument("--manifest", action="append", default=[], metavar="CLUSTER=PATH")
    b.add_argument("--root", type=Path, help="the experiment/ directory: take every scored "
                   "answer and its MANIFEST.md from layout.py (output defaults under answers/)")
    b.add_argument("--inputs-dir", type=Path, help="with --root: the bulk inputs directory")
    b.add_argument("--seed", required=True)
    b.add_argument("--out-dir", type=Path)
    b.add_argument("--key", type=Path)
    b.add_argument("--changes-dir", type=Path)
    b.add_argument("--force", action="store_true")
    b.add_argument("answers", nargs="*", type=Path, help="raw answers named <cell>.md "
                   "(not with --root)")
    s = sub.add_parser("leak-sample")
    s.add_argument("--key", type=Path, required=True)
    s.add_argument("--seed", required=True)
    s.add_argument("--readable", type=Path, help="file listing the readable blind ids")
    sc = sub.add_parser("leak-score")
    sc.add_argument("--key", type=Path, required=True)
    sc.add_argument("--guesses", type=Path, required=True)
    args = ap.parse_args(argv)
    try:
        if args.cmd == "blind":
            if args.root:
                if args.answers or args.manifest:
                    raise BlindError("--root takes the answers and manifests from layout.py; "
                                     "do not also name them")
                answers, manifests = answers_from_layout(args.root, args.inputs_dir)
                base = args.root / "answers"
                out_dir = args.out_dir or base / "blind"
                key = args.key or base / "key.tsv"
                changes_dir = args.changes_dir or base / "changes"
            else:
                if not (args.answers and args.manifest and args.out_dir and args.key
                        and args.changes_dir):
                    raise BlindError("without --root give --manifest, --out-dir, --key, "
                                     "--changes-dir and the answer files")
                manifests = {}
                for spec in args.manifest:
                    name, _, path = spec.partition("=")
                    if not path:
                        raise BlindError(f"--manifest needs CLUSTER=PATH, got {spec!r}")
                    manifests[name] = parse_manifest(_read(Path(path)))
                answers = {p.name[:-3] if p.name.endswith(".md") else p.name: _read(p)
                           for p in args.answers}
                out_dir, key, changes_dir = args.out_dir, args.key, args.changes_dir
            results = blind_all(answers, manifests, args.seed)
            write_outputs(results, args.seed, out_dir, key, changes_dir, args.force)
            shares = unresolved_share(results)
            print(f"blinded {len(results)} answers, seed {args.seed}; unresolved locations "
                  + ", ".join(f"{f}: {u}/{n}" for f, (u, n) in shares.items()))
            return 0
        key = read_key(_read(args.key))
        if args.cmd == "leak-sample":
            ids = list(key)
            if args.readable:
                ids = [x.strip() for x in _read(args.readable).splitlines() if x.strip()]
                unknown = [x for x in ids if x not in key]
                if unknown:
                    raise BlindError(f"readable ids not in the key: {unknown[:3]}")
            print("\n".join(draw_leak_sample(ids, args.seed)))
            return 0
        res = score_leak(read_guesses(_read(args.guesses)), key)
        print(f"correct {res.correct} of {res.total}, p = {res.p_value:.4f} by chance (1/3); "
              f"rule: {res.threshold} or more is a leak")
        for j, (c, n) in res.by_judge.items():
            print(f"  judge {j}: {c} of {n}")
        print("LEAK" if res.leak else "no leak")
        return 1 if res.leak else 0
    except BlindError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
