#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore slugger slugs slug urlsplit unquote unescaped setext cairo
# cspell:ignore recognised milestones nimble refdef dups tdups ections ection ification absf backticked
# cspell:ignore cands gitlinks gitlink surrogateescape unsnapshotted crel nrel newj
"""Deterministic, program-detectable defect checks over specification files.

This is the "a program can detect the defect" kind of check of the spec-review
campaign (``specs/Fleet-Balance/Issue-Hunting-Campaigns.md``). It is NOT a
review: it never judges design, it only reports mechanical inconsistencies
(dangling links, unbalanced fences, ragged tables, ...). Every result is a
CANDIDATE finding with file:line evidence; nothing here files an issue.

Checks (ids are the ``check`` field of a finding):

``link-file`` (HIGH)
    A relative Markdown link ``[t](path)`` / ``[t]: path`` or Org
    ``[[file:path]]`` whose target does not exist. Existence is tested with an
    exact-case directory listing, so a wrong-case link that "works" on a
    case-insensitive macOS file system is still reported (it breaks on Linux
    and on GitHub). Absolute (``/x``) links, URLs, ``mailto:`` and templates
    (``<``, ``{``, ``$``, ``*``) are skipped.
``link-file-external`` (MEDIUM)
    Same as ``link-file`` but the resolved target lies outside the checkout
    (``../sibling-repo/x.md``). Whether it exists depends on which sibling
    repos are cloned next to the checkout, so it is reported apart and lower.
``link-anchor`` (MEDIUM)
    ``[t](file.md#frag)`` or ``[t](#frag)`` where no heading of the target
    produces ``frag``. Slug rules follow GitHub (github-slugger): trim, lower
    case, drop everything except letters, digits, ``_``, ``-`` and spaces,
    spaces become ``-``, and the n-th repeat of a slug gets ``-n``. Explicit
    HTML anchors (``<a id=..>``/``name=``) also count. Line anchors
    (``#L12``) and anchors into non-Markdown targets are not checked. A custom
    heading id ``## Title {#my-id}`` (Pandoc/Kramdown/Docusaurus; GitHub itself
    ignores it) is accepted as an anchor.
``fence`` (MEDIUM)
    A Markdown code fence (CommonMark rules: closing fence of the same
    character and at least the opening length) or Org ``#+begin_X`` block
    that is never closed.
``table`` (MEDIUM)
    A GFM table whose body row has a different cell count from the header, or
    whose header and delimiter row disagree. Pipes are cell separators unless
    escaped (``\\|``), also inside code spans, exactly as GFM specifies.
``org-drawer`` (MEDIUM)
    An Org ``:PROPERTIES:`` drawer that is not closed by ``:END:`` before the
    next heading/drawer, a stray ``:END:``, or a property drawer that does not
    directly follow its heading (Org then ignores it).
``path-ref`` (MEDIUM)
    A backticked (Org: ``=..=``/``~..~``) string that looks like a repo path
    (contains ``/`` and ends in a known extension, or a bare ``*.md``/
    ``*.org`` name) but does not exist. A bare doc name that exists in another
    checkout handed to the run (``Checkout.siblings``) is accepted. A path with a directory part is only
    judged when its parent
    directory exists (a stale or mistyped file name in a directory that is
    there); a path into a directory that is absent points into some other
    repository, and a path starting with ``.`` names a runtime location
    (``.repro/..``, ``.github/..``), so neither can be decided here. Missing:
    relative to the file, to the checkout
    root, to the root's two parent directories (workspace-relative paths), or
    as a suffix of any file of the checkout. Globs and placeholders are
    skipped.
``section-ref`` (HIGH)
    ``§3.2`` / ``Section 4`` that names a numbered section the same document
    (for ``X.milestones.org`` also its companion ``X.md``) does not have. Only
    evaluated for documents with at least 3 numbered headings, and skipped when
    the sentence qualifies the reference as belonging to another document
    (a link, a ``.md``/``.org`` name, ``of <Capitalised>``, ``RFC``, ``X's``,
    a hyphenated or ALL-CAPS word right before it). A document is judged only
    when it resolves at least 3 of its unqualified section references and at
    least half of them (otherwise its "§n" mostly cite other documents). A
    reference whose
    top-level number lies beyond the last top-level section of the document is
    skipped (it names another document far more often than a missing section).
``dup-heading-target`` (MEDIUM)
    A link whose anchor is the *un-suffixed* slug of a heading that occurs more
    than once in the target, so it silently resolves to the first one.
``front-matter-date`` (LOW)
    YAML front matter ``status`` Draft/Approved with ``last_updated`` more than
    30 days away from the file's last git commit date
    (``git log -1 --format=%cs -- file``, read only).
``marker`` (count only, never a finding)
    ``TODO``/``TBD``/``FIXME``/``XXX`` words outside fenced code. Org headline
    state keywords (``* TODO item``) are task states, counted apart.

Status of a check (``Finding.status``, ``CHECK_STATUS``)
    ``candidate``: ``link-file``, ``link-file-external``, ``link-anchor``,
    ``dup-heading-target``, ``table``, ``org-drawer``. The hand-checked samples of
    the first run showed these to be mostly real mismatches; a person still reads
    each one before anything is filed. ``undecidable``: a ``link-file-external``
    whose sibling repository has no snapshot (snapshot mode only).
    ``promotion-lag``: its target is missing at the sibling's mainline snapshot
    but exists at the tip of the sibling's unstable branch (``--unstable agents``).
    ``counts-only``: ``path-ref`` and
    ``section-ref`` (2 of 20 and 1 of 20 true in the first run): reported as
    counts, never as filing candidates. ``informational``: ``fence`` and
    ``front-matter-date`` (zero findings, respectively low value).

Snapshot mode (``--snapshot``, ``run_snapshot``)
    Working trees move (some checkouts sit on feature branches thousands of
    commits behind), so a "broken link" in a working tree may already be fixed at
    the mainline. In snapshot mode no working-tree file is read: every file's
    bytes come from ``git show <commit>:<path>`` of the ``resolved_at`` commit of
    its cluster, existence checks use ``git ls-tree -r`` of that commit, and
    links, anchors and path references are resolved INSIDE THE SAME SNAPSHOT (a
    link to a file that exists at that commit but not in the working tree is
    fine; one to a file missing at that commit is a finding). A link that leaves
    the repository (``../sibling/x.md``) is resolved in the snapshot of the
    sibling repository when the master table resolved it (nested repositories
    such as ``agent-harbor/platform`` and siblings of another workspace by
    directory name); a sibling that has no snapshot cannot be decided and is
    reported as ``link-file-external`` with the marker ``undecidable``. Git dates for the
    front-matter check come from the history of the commit
    (``git log -1 --format=%cs <commit> -- file``). Git is only ever asked to
    read (``show``, ``ls-tree``, ``cat-file``, ``log``).

Library use (no global state, nothing is written)::

    from spec_lint import Checkout, lint_file
    co = Checkout("/path/to/repo")
    result = lint_file(co, "specs/Foo.md")
    for f in result.findings: print(f.check, f.file, f.line, f.quote)

Command line::

    python3 -I spec_lint.py run --master master-table.json --json OUT.json
    python3 -I spec_lint.py run --snapshot --master master-table-v2.json --json OUT.json
    python3 -I spec_lint.py --snapshot --unstable agents --master master-table-v2.json \\
        --check link-file --cluster NAME --repo ~/m/dev/reprobuild   # print matching findings
    python3 -I spec_lint.py file ROOT REL...
    python3 -I spec_lint.py sample --json OUT.json --n 40 --seed 20261126
"""

from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import random
import re
import subprocess
import sys
from collections import Counter, defaultdict
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Callable, Iterable, Optional
from urllib.parse import unquote

SCHEMA = "spec-lint-findings/v2"  # v2: findings carry status and commit

SEVERITY = {
    "link-file": "HIGH",
    "link-file-external": "MEDIUM",
    "section-ref": "HIGH",
    "link-anchor": "MEDIUM",
    "fence": "MEDIUM",
    "table": "MEDIUM",
    "org-drawer": "MEDIUM",
    "path-ref": "MEDIUM",
    "dup-heading-target": "MEDIUM",
    "front-matter-date": "LOW",
}
CHECKS = tuple(SEVERITY)

# What a finding of a check may be used for (see the module docstring).
CANDIDATE, COUNTS_ONLY, INFORMATIONAL = "candidate", "counts-only", "informational"
CHECK_STATUS = {
    "link-file": CANDIDATE,
    "link-file-external": CANDIDATE,
    "link-anchor": CANDIDATE,
    "dup-heading-target": CANDIDATE,
    "table": CANDIDATE,
    "org-drawer": CANDIDATE,
    "fence": INFORMATIONAL,
    "front-matter-date": INFORMATIONAL,
    "path-ref": COUNTS_ONLY,
    "section-ref": COUNTS_ONLY,
}
# Status (and detail marker) of a link-file-external whose sibling repository has no
# snapshot in the run: the target may well exist, nothing can be said.
UNDECIDABLE = "undecidable"
# Status (and detail marker) of a link-file-external whose target is absent at the
# sibling's mainline snapshot but present on its unstable (``agents``) branch: the
# product repository has not promoted it yet. A landing-order effect, not a defect.
PROMOTION_LAG = "promotion-lag"

STALE_DAYS = 30
MIN_NUMBERED_HEADINGS = 3
MIN_RESOLVED_REFS = 3  # section-ref: a document must resolve this many own refs ...
MIN_RESOLVED_SHARE = 0.5  # ... and this share of all its unqualified refs
MARKER_WORDS = ("TODO", "TBD", "FIXME", "XXX")
PATH_EXTS = (
    "md", "org", "json", "toml", "yaml", "yml", "nim", "nims", "py", "rs",
    "nix", "tla", "sh", "ts", "js", "c", "h", "cpp", "go", "lean", "txt",
    "cfg", "rb", "php", "sql", "proto", "html", "css", "tf", "just",
)
ORG_STATES = ("TODO", "DONE", "NEXT", "WAITING", "STARTED", "CANCELLED", "BLOCKED")


# --------------------------------------------------------------------------- #
# data
# --------------------------------------------------------------------------- #


@dataclass
class Finding:
    check: str
    severity: str
    file: str
    line: int
    quote: str
    detail: str
    root: str = ""
    clusters: list = field(default_factory=list)
    id: str = ""
    status: str = ""  # CHECK_STATUS of the check
    commit: str = ""  # snapshot mode: the commit the file was read at

    def __post_init__(self) -> None:
        if not self.status:
            self.status = CHECK_STATUS.get(self.check, INFORMATIONAL)
        if not self.id:
            raw = f"{self.check}|{self.root}|{self.file}|{self.line}|{self.detail}"
            self.id = f"SL-{self.check}-" + hashlib.sha1(raw.encode()).hexdigest()[:8]


@dataclass
class LintResult:
    file: str
    findings: list = field(default_factory=list)
    markers: Counter = field(default_factory=Counter)
    skipped: str = ""


def _quote(line: str, limit: int = 200) -> str:
    s = line.strip()
    return s if len(s) <= limit else s[: limit - 3] + "..."


# --------------------------------------------------------------------------- #
# slugs and headings
# --------------------------------------------------------------------------- #

_INLINE_LINK = re.compile(r"!?\[([^\]]*)\]\([^)]*\)")
_REF_LINK = re.compile(r"!?\[([^\]]*)\]\[[^\]]*\]")
_HTML_TAG = re.compile(r"<[^>]+>")
_ENTITY = re.compile(r"&(?:#\d+|#x[0-9a-fA-F]+|[A-Za-z]+);")
_SLUG_DROP = re.compile(r"[^\w\- ]", re.UNICODE)


def github_slug(heading_text: str) -> str:
    """Base slug of a heading as GitHub computes it (without ``-n`` suffix)."""
    t = heading_text.strip()
    t = _INLINE_LINK.sub(r"\1", t)
    t = _REF_LINK.sub(r"\1", t)
    # HTML tags are dropped, but not inside code spans: "`repro shell <shell>`"
    # keeps the word "shell" in its slug.
    parts = re.split(r"(`+[^`]*`+)", t)
    t = "".join(x if k % 2 else _HTML_TAG.sub("", x) for k, x in enumerate(parts))
    t = _ENTITY.sub("", t)
    t = t.replace("`", "").replace("*", "")
    # underscore emphasis is dropped by the \w rule only if it is not a word char;
    # GitHub keeps underscores, so nothing to do here.
    t = t.lower()
    t = _SLUG_DROP.sub("", t)
    return t.replace(" ", "-")


_NUM = re.compile(
    r"^(?:(?:TODO|DONE|NEXT|WAITING|STARTED|CANCELLED|BLOCKED)\s+)?"
    r"(?:§\s*|[Ss]ection\s+)?(\d+(?:\.\d+)*)\.?(?:[:)]?\s|[:)]?$)"
)


def heading_number(text: str) -> Optional[str]:
    t = text.strip().replace("*", "").replace("`", "").replace("_", "").strip()
    m = _NUM.match(t)
    return m.group(1) if m else None


# --------------------------------------------------------------------------- #
# document model
# --------------------------------------------------------------------------- #

_FENCE_OPEN = re.compile(r"^[ \t>]*(`{3,}|~{3,})(.*)$")
_BACKTICK_RUN = re.compile(r"`+")


def mask_code_spans(line: str) -> tuple[str, list]:
    """Blank inline code spans (equal-length spaces); return spans too.

    A span opens with a run of N backticks and closes with the next run of
    exactly N on the same line (CommonMark). Spans crossing lines are not
    recognised; they are rare and only cost a missed finding.
    """
    runs = [(m.start(), m.end()) for m in _BACKTICK_RUN.finditer(line)]
    spans = []
    i = 0
    while i < len(runs):
        s, e = runs[i]
        n = e - s
        j = i + 1
        while j < len(runs) and runs[j][1] - runs[j][0] != n:
            j += 1
        if j < len(runs):
            spans.append((s, runs[j][1], line[e : runs[j][0]]))
            i = j + 1
        else:
            i += 1
    if not spans:
        return line, []
    out = list(line)
    for s, e, _ in spans:
        for k in range(s, e):
            out[k] = " "
    return "".join(out), spans


_ORG_VERBATIM = re.compile(r"(?<![\w])([=~])(?=\S)([^=~\n]*?\S)\1(?![\w])")


def mask_org_verbatim(line: str) -> tuple[str, list]:
    spans = []
    out = list(line)
    for m in _ORG_VERBATIM.finditer(line):
        spans.append((m.start(), m.end(), m.group(2)))
        for k in range(m.start(), m.end()):
            out[k] = " "
    return ("".join(out), spans) if spans else (line, [])


@dataclass
class Heading:
    line: int  # 1-based
    level: int
    text: str
    slug: str  # unique slug (with -n suffix)
    base: str
    number: Optional[str]


class Doc:
    """Parsed view of one Markdown or Org file (immutable after construction)."""

    def __init__(self, text: str, kind: str):
        self.kind = kind  # "md" | "org"
        self.lines = text.split("\n")
        n = len(self.lines)
        self.in_code = [False] * n  # inside a fenced / src block (incl. fence lines)
        self.prose = [""] * n  # line with inline code spans blanked
        self.spans: list = [[] for _ in range(n)]
        self.unclosed: list = []  # (line_index, text)
        self.fm_end = -1  # last line index of YAML front matter
        self.headings: list = []
        self.html_ids: set = set()
        self._parse()

    # -- parsing ------------------------------------------------------------ #

    def _parse(self) -> None:
        if self.kind == "md":
            self._parse_front_matter()
            self._parse_md_fences()
        else:
            self._parse_org_blocks()
        for i, ln in enumerate(self.lines):
            if self.in_code[i] or i <= self.fm_end:
                self.prose[i] = ""
                continue
            if self.kind == "md":
                self.prose[i], self.spans[i] = mask_code_spans(ln)
            else:
                self.prose[i], self.spans[i] = mask_org_verbatim(ln)
        if self.kind == "md":
            self._mask_html_comments()
            self._parse_md_headings()
            for i, ln in enumerate(self.lines):
                if not self.in_code[i]:
                    for m in re.finditer(r"""<a\s[^>]*?(?:id|name)\s*=\s*["']([^"']+)["']""", ln):
                        self.html_ids.add(m.group(1).lower())
                    for m in re.finditer(r"""\sid\s*=\s*["']([^"']+)["']""", ln):
                        self.html_ids.add(m.group(1).lower())
        else:
            self._parse_org_headings()

    def _parse_front_matter(self) -> None:
        if self.lines and self.lines[0].strip() == "---":
            for i in range(1, min(len(self.lines), 200)):
                if self.lines[i].strip() in ("---", "..."):
                    self.fm_end = i
                    return

    def _parse_md_fences(self) -> None:
        i = self.fm_end + 1
        n = len(self.lines)
        while i < n:
            m = _FENCE_OPEN.match(self.lines[i])
            if m and not (m.group(1)[0] == "`" and "`" in m.group(2)):
                ch, ln = m.group(1)[0], len(m.group(1))
                close = re.compile(r"^[ \t>]*" + re.escape(ch) + "{" + str(ln) + r",}[ \t]*$")
                j = i + 1
                while j < n and not close.match(self.lines[j]):
                    j += 1
                end = j if j < n else n - 1
                if j >= n:
                    self.unclosed.append((i, self.lines[i]))
                for k in range(i, end + 1):
                    self.in_code[k] = True
                i = end + 1
            else:
                i += 1

    def _mask_html_comments(self) -> None:
        inside = False
        for i, ln in enumerate(self.prose):
            if self.in_code[i]:
                continue
            out, pos = [], 0
            while pos < len(ln):
                if inside:
                    k = ln.find("-->", pos)
                    if k < 0:
                        out.append(" " * (len(ln) - pos))
                        pos = len(ln)
                    else:
                        out.append(" " * (k + 3 - pos))
                        pos = k + 3
                        inside = False
                else:
                    k = ln.find("<!--", pos)
                    if k < 0:
                        out.append(ln[pos:])
                        pos = len(ln)
                    else:
                        out.append(ln[pos:k])
                        pos = k
                        inside = True
                        out.append("")  # consumed on next loop iteration
            self.prose[i] = "".join(out)

    def _parse_md_headings(self) -> None:
        counts: Counter = Counter()
        n = len(self.lines)
        for i in range(n):
            if self.in_code[i] or i <= self.fm_end:
                continue
            ln = self.lines[i]
            m = re.match(r"^ {0,3}(#{1,6})(?:[ \t]+(.*?))?(?:[ \t]+#+)?[ \t]*$", ln)
            text = level = None
            if m:
                level, text = len(m.group(1)), (m.group(2) or "")
            elif (
                i + 1 < n
                and not self.in_code[i + 1]
                and re.match(r"^ {0,3}(=+|-{2,})[ \t]*$", self.lines[i + 1])
                and ln.strip()
                and not re.match(r"^\s*([#>|*+-]|\d+[.)]\s|<)", ln)
                and (i == 0 or not self.lines[i - 1].strip() or i - 1 <= self.fm_end)
            ):
                level = 1 if self.lines[i + 1].lstrip().startswith("=") else 2
                text = ln.strip()
            if text is None:
                continue
            base = github_slug(text)
            k = counts[base]
            counts[base] += 1
            slug = base if k == 0 else f"{base}-{k}"
            self.headings.append(Heading(i + 1, level, text, slug, base, heading_number(text)))
            cid = re.search(r"\{#([\w:.-]+)\}\s*$", text)  # Pandoc/Kramdown/Docusaurus custom id
            if cid:
                self.html_ids.add(cid.group(1).lower())

    def _parse_org_blocks(self) -> None:
        stack: list = []
        for i, ln in enumerate(self.lines):
            m = re.match(r"^\s*#\+begin_(\w+)", ln, re.I)
            if m and not stack:
                stack.append((m.group(1).lower(), i))
                self.in_code[i] = True
                continue
            if stack:
                self.in_code[i] = True
                e = re.match(r"^\s*#\+end_(\w+)", ln, re.I)
                if e and e.group(1).lower() == stack[-1][0]:
                    stack.pop()
        if stack:
            name, i = stack[-1]
            self.unclosed.append((i, self.lines[i]))

    def _parse_org_headings(self) -> None:
        counts: Counter = Counter()
        for i, ln in enumerate(self.lines):
            if self.in_code[i]:
                continue
            m = re.match(r"^(\*+)\s+(.*\S)\s*$", ln)
            if m:
                text = m.group(2)
                base = github_slug(text)
                counts[base] += 1
                self.headings.append(Heading(i + 1, len(m.group(1)), text, base, base, heading_number(text)))

    # -- queries ------------------------------------------------------------ #

    def numbers(self) -> set:
        """Section numbers: numbered headings plus bold numbered list items.

        Specs often number paragraphs as ``- **8.4 Resume ...**`` and cite them
        as ``§8.4``; those are sections for the purpose of reference checking.
        """
        nums = {h.number for h in self.headings if h.number}
        for i, ln in enumerate(self.lines):
            if self.in_code[i]:
                continue
            m = re.match(r"^\s*(?:[-*+]\s+|\d+[.)]\s+)?\*\*(?:§\s*)?(\d+(?:\.\d+)+)\.?[\s:)*]", ln)
            if m:
                nums.add(m.group(1))
        return nums

    def slugs(self) -> set:
        return {h.slug.lower() for h in self.headings} | self.html_ids

    def duplicates(self) -> dict:
        d: dict = defaultdict(list)
        for h in self.headings:
            d[h.base].append(h.line)
        return {k: v for k, v in d.items() if len(v) > 1}


# --------------------------------------------------------------------------- #
# checkout (file system view with caches; instance state only)
# --------------------------------------------------------------------------- #


def default_git_date(root: Path, rel: str) -> Optional[_dt.date]:
    """Date (committer, ``%cs``) of the last commit touching ``rel``; read only."""
    try:
        out = subprocess.run(
            ["git", "-C", str(root), "log", "-1", "--format=%cs", "--", rel],
            capture_output=True, text=True, timeout=60, check=False,
        ).stdout.strip()
        return _dt.date.fromisoformat(out) if out else None
    except (OSError, ValueError, subprocess.SubprocessError):
        return None


class Checkout:
    """A checkout root plus caches for directory listings and parsed documents."""

    def __init__(self, root: str | os.PathLike, git_date: Callable = default_git_date):
        self.root = Path(os.path.abspath(os.path.expanduser(str(root))))
        self.git_date = git_date
        self._dirs: dict = {}
        self._docs: dict = {}
        self._suffixes: Optional[set] = None
        self.siblings: list = []  # other Checkouts consulted for bare doc names

    def _listdir(self, d: str) -> set:
        if d not in self._dirs:
            try:
                self._dirs[d] = set(os.listdir(d))
            except OSError:
                self._dirs[d] = set()
        return self._dirs[d]

    def exists_exact(self, path: str | os.PathLike) -> bool:
        """Existence with exact-case matching below the checkout root."""
        p = os.path.normpath(str(path))
        root = str(self.root)
        if p == root:
            return True
        if not (p + os.sep).startswith(root + os.sep):
            return os.path.exists(p)  # outside the checkout: plain test
        cur = root
        for part in p[len(root) :].strip(os.sep).split(os.sep):
            if part not in self._listdir(cur):
                return False
            cur = os.path.join(cur, part)
        return True

    def is_inside(self, path: str | os.PathLike) -> bool:
        return (os.path.normpath(str(path)) + os.sep).startswith(str(self.root) + os.sep)

    def is_file(self, path: str | os.PathLike) -> bool:
        return os.path.isfile(str(path))

    def file_date(self, rel: str) -> Optional[_dt.date]:
        """Date of the last commit touching ``rel`` (front-matter check)."""
        return self.git_date(self.root, rel)

    def outside_note(self, path: str | os.PathLike) -> str:
        """Detail suffix of a ``link-file-external`` finding for ``path``."""
        return " (resolves outside the checkout)"

    def doc(self, abspath: str | os.PathLike) -> Optional[Doc]:
        key = os.path.normpath(str(abspath))
        if key not in self._docs:
            kind = "md" if key.endswith(".md") else "org" if key.endswith(".org") else None
            d = None
            if kind:
                try:
                    with open(key, encoding="utf-8", errors="replace") as fh:
                        d = Doc(fh.read(), kind)
                except OSError:
                    d = None
            self._docs[key] = d
        return self._docs[key]

    def suffix_index(self) -> set:
        """All trailing path-component suffixes of every file in the checkout."""
        if self._suffixes is None:
            s: set = set()
            for dp, dns, fns in os.walk(self.root):
                dns[:] = [x for x in dns if x != ".git"]
                rel_dir = os.path.relpath(dp, self.root)
                for name in fns + dns:
                    rel = name if rel_dir == "." else f"{rel_dir}/{name}"
                    parts = rel.split("/")
                    for k in range(len(parts)):
                        s.add("/".join(parts[k:]))
            self._suffixes = s
        return self._suffixes


# --------------------------------------------------------------------------- #
# snapshot checkout (git object database view of one commit)
# --------------------------------------------------------------------------- #


class GitError(RuntimeError):
    """A read-only git invocation failed (unknown commit, missing path, ...)."""


# Only these git subcommands are ever run: the snapshot mode must never change
# a repository, and the operator's checkouts are read only.
_GIT_READ_ONLY = frozenset({"show", "ls-tree", "cat-file", "log"})
_SYMLINK_MODE = "120000"
_GITLINK_MODE = "160000"
_MAX_SYMLINK_DEPTH = 8


def run_git(root: str | os.PathLike, *args: str, timeout: int = 300, stdin: Optional[bytes] = None) -> bytes:
    """Run a read-only git subcommand in ``root`` and return its stdout bytes."""
    if not args or args[0] not in _GIT_READ_ONLY:
        raise GitError(f"refusing non read-only git subcommand: {args[:1]}")
    env = dict(os.environ, GIT_OPTIONAL_LOCKS="0")
    try:
        r = subprocess.run(["git", "-C", str(root), *args], capture_output=True, input=stdin,
                           timeout=timeout, check=False, env=env)
    except (OSError, subprocess.SubprocessError) as e:
        raise GitError(f"git {' '.join(args)} in {root}: {e}") from e
    if r.returncode != 0:
        raise GitError(f"git {' '.join(args)} in {root}: {r.stderr.decode('utf-8', 'replace').strip()}")
    return r.stdout


# The pm repositories are renames of the former specs repositories (the table of
# metacraft-dev-guidelines/policies/project-management-repositories.md, "rename of").
# The campaign's master table names the old clones, so a link to ``../codetracer-pm/x``
# is resolved in the snapshot of ``codetracer-specs`` when no ``codetracer-pm`` root exists.
REPO_RENAMES = {
    "reprobuild-pm": "reprobuild-specs",
    "codetracer-pm": "codetracer-specs",
    "metacraft-pm": "metacraft-specs",
    "grip-pm": "grip-specs",
    "isonim-pm": "isonim-specs",
    "vivafolio-pm": "vivafolio-specs",
    "turing-db-pm": "turing-db-specs",
}


class SnapshotGroup:
    """The set of repository snapshots of one run: absolute root -> commit.

    Resolves an absolute path to the snapshot that owns it: the deepest known
    root containing the path (so ``agent-harbor/platform`` wins over
    ``agent-harbor``), else, for a path beside the asking checkout
    (``../sibling/x.md``), the root whose directory name is the sibling's name
    (preferring the one sharing the longest path prefix with the asker); a
    renamed repository (``REPO_RENAMES``) is looked up under its old name.
    """

    def __init__(self, commits: dict, git: Callable = run_git, unstable: Optional[dict] = None,
                 renames: Optional[dict] = None):
        self.renames = dict(REPO_RENAMES if renames is None else renames)
        self.commits = {os.path.normpath(r): c for r, c in commits.items()}
        self.git = git
        self.unstable = {os.path.normpath(r): c for r, c in (unstable or {}).items()}
        self._cos: dict = {}
        self._unstable_cos: dict = {}

    def on_unstable(self, owner: "SnapshotCheckout", rel: str) -> bool:
        """True when ``rel`` exists at the tip of ``owner``'s unstable branch."""
        key = str(owner.root)
        if key not in self.unstable:
            return False
        if key not in self._unstable_cos:
            self._unstable_cos[key] = SnapshotCheckout(key, self.unstable[key], self)
        return self._unstable_cos[key]._canon(rel)[0] is not None

    def checkout(self, root: str | os.PathLike) -> "SnapshotCheckout":
        key = os.path.normpath(str(root))
        if key not in self._cos:
            self._cos[key] = SnapshotCheckout(key, self.commits[key], self)
        return self._cos[key]

    def locate(self, path: str | os.PathLike, near: "Optional[SnapshotCheckout]" = None):
        """(owner snapshot, path relative to its root) or ``(None, None)``."""
        p = os.path.normpath(str(path))
        best = None
        for r in self.commits:
            if (p + os.sep).startswith(r + os.sep) and (best is None or len(r) > len(best)):
                best = r
        if best is not None:
            rel = "" if p == best else os.path.relpath(p, best).replace(os.sep, "/")
            return self.checkout(best), rel
        if near is not None:
            parent = str(near.root.parent)
            if (p + os.sep).startswith(parent + os.sep) and p != parent:
                head, _, rest = os.path.relpath(p, parent).partition(os.sep)
                cands = [r for r in self.commits if os.path.basename(r) == head]
                if not cands and head in self.renames:
                    cands = [r for r in self.commits if os.path.basename(r) == self.renames[head]]
                if cands:
                    def shared(r: str) -> int:
                        return len(os.path.commonpath([r, str(near.root)]))
                    r = sorted(cands, key=lambda c: (-shared(c), c))[0]
                    return self.checkout(r), rest.replace(os.sep, "/")
        return None, None


class SnapshotCheckout(Checkout):
    """A :class:`Checkout` whose files are the tree of one git commit.

    ``root`` is only the nominal location (path arithmetic of links is done on
    it); file bytes come from ``git show <commit>:<path>`` and existence from
    ``git ls-tree -r`` of the commit. Nothing in the working tree is read.
    """

    def __init__(self, root: str | os.PathLike, commit: str, group: SnapshotGroup):
        super().__init__(root)
        self.commit = commit
        self.group = group
        self._files: Optional[dict] = None  # rel -> mode (blobs and symlinks)
        self._dirs: set = set()
        self._gitlinks: set = set()
        self._blobs: dict = {}

    # -- tree ---------------------------------------------------------------- #

    def _load(self) -> dict:
        if self._files is None:
            out = self.group.git(self.root, "ls-tree", "-r", "-z", "--full-tree", self.commit)
            files: dict = {}
            dirs: set = set()
            for ent in out.split(b"\0"):
                if not ent:
                    continue
                meta, _, name = ent.partition(b"\t")
                mode = meta.split()[0].decode()
                rel = name.decode("utf-8", "surrogateescape")
                parts = rel.split("/")
                for k in range(1, len(parts)):
                    dirs.add("/".join(parts[:k]))
                if mode == _GITLINK_MODE:
                    self._gitlinks.add(rel)  # a submodule: its content is another repository
                else:
                    files[rel] = mode
            self._files, self._dirs = files, dirs
        return self._files

    @property
    def files(self) -> dict:
        return self._load()

    def blob(self, rel: str) -> bytes:
        """Bytes of ``rel`` at the commit (``git show <commit>:<rel>``)."""
        if rel not in self._blobs:
            self._blobs[rel] = self.group.git(self.root, "show", f"{self.commit}:{rel}")
        return self._blobs[rel]

    def _canon(self, rel: str, depth: int = 0):
        """Resolve symlinks inside the tree. Returns (kind, rel) with kind in
        ``file``/``dir``/``opaque`` (inside an unsnapshotted submodule)/None."""
        files = self.files
        if rel in ("", "."):
            return "dir", ""
        parts = rel.split("/")
        for k in range(1, len(parts) + 1):
            cur = "/".join(parts[:k])
            if cur in self._gitlinks:
                return "opaque", None
            mode = files.get(cur)
            if mode == _SYMLINK_MODE:
                if depth >= _MAX_SYMLINK_DEPTH:
                    return None, None
                tgt = self.blob(cur).decode("utf-8", "replace").strip()
                new = os.path.normpath(os.path.join(os.path.dirname(cur), tgt)).replace(os.sep, "/")
                if tgt.startswith("/") or new.startswith(".."):
                    return None, None  # leaves the repository: not decidable here
                return self._canon("/".join([new] + parts[k:]), depth + 1)
            if mode is not None:
                return ("file", cur) if k == len(parts) else (None, None)
            if cur not in self._dirs:
                return None, None
        return "dir", rel

    # -- Checkout interface ---------------------------------------------------- #

    def _owner(self, path):
        return self.group.locate(path, near=self)

    def exists_exact(self, path) -> bool:
        owner, rel = self._owner(path)
        if owner is None:
            return False
        kind, _ = owner._canon(rel)
        return kind is not None

    def is_inside(self, path) -> bool:
        owner, _ = self._owner(path)
        return owner is self

    def is_file(self, path) -> bool:
        owner, rel = self._owner(path)
        return owner is not None and owner._canon(rel)[0] == "file"

    def outside_note(self, path) -> str:
        owner, _ = self._owner(path)
        if owner is None:
            return f" (resolves outside the checkout; {UNDECIDABLE}: no snapshot of that repository)"
        note = f" (resolves outside the checkout, in the snapshot of {owner.root.name} at {owner.commit[:10]})"
        owner_rel = self._owner(path)[1]
        if self.group.on_unstable(owner, owner_rel):
            note += f"; {PROMOTION_LAG}: the file exists only on its unstable branch"
        return note

    def doc(self, abspath) -> Optional[Doc]:
        owner, rel = self._owner(abspath)
        if owner is None:
            return None
        key = os.path.normpath(str(abspath))
        if key not in self._docs:
            kind = "md" if key.endswith(".md") else "org" if key.endswith(".org") else None
            d = None
            canon_kind, crel = owner._canon(rel)
            if kind and canon_kind == "file":
                try:
                    d = Doc(owner.blob(crel).decode("utf-8", "replace"), kind)
                except GitError:
                    d = None
            self._docs[key] = d
        return self._docs[key]

    def suffix_index(self) -> set:
        if self._suffixes is None:
            s: set = set()
            for rel in list(self.files) + sorted(self._dirs):
                parts = rel.split("/")
                for k in range(len(parts)):
                    s.add("/".join(parts[k:]))
            self._suffixes = s
        return self._suffixes

    def file_date(self, rel: str) -> Optional[_dt.date]:
        """Date (committer, ``%cs``) of the last commit of the ref's history touching ``rel``."""
        try:
            out = self.group.git(self.root, "log", "-1", "--format=%cs", self.commit, "--", rel).decode().strip()
            return _dt.date.fromisoformat(out) if out else None
        except (GitError, ValueError):
            return None


# --------------------------------------------------------------------------- #
# individual checks
# --------------------------------------------------------------------------- #

_INLINE = re.compile(r"!?\[(?P<text>(?:[^\[\]]|\[[^\]]*\])*)\]\((?P<dest>\s*(?:<[^>]*>|(?:[^()\s]|\([^()\s]*\))*)[^)]*)\)")
_REFDEF = re.compile(r"^\s{0,3}\[[^\]]+\]:\s*(?P<dest><[^>]*>|\S+)")
_ORG_LINK = re.compile(r"\[\[(?:file:)?(?P<dest>(?:\./|\.\./|[\w-]+/|file:)[^\]]*?)\](?:\[[^\]]*\])?\]")
_PLACEHOLDER = re.compile(r"[<>{}$*]|^\.\.\.$|^(?:url|link|path|target|file|x|foo)$", re.I)
_SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")


def _link_dest(raw: str) -> str:
    raw = raw.strip()
    if raw.startswith("<"):
        return raw[1 : raw.find(">")] if ">" in raw else raw[1:]
    return raw.split()[0] if raw.split() else ""


def iter_links(doc: Doc) -> Iterable[tuple[int, str, str]]:
    """Yield (line_index, destination, source_line) for each link candidate."""
    for i, pl in enumerate(doc.prose):
        if not pl.strip():
            continue
        if doc.kind == "md":
            for m in _INLINE.finditer(pl):
                yield i, _link_dest(m.group("dest")), doc.lines[i]
            m = _REFDEF.match(pl)
            if m:
                yield i, _link_dest(m.group("dest")), doc.lines[i]
        else:
            for m in _ORG_LINK.finditer(pl):
                d = m.group("dest")
                yield i, d[5:] if d.startswith("file:") else d, doc.lines[i]


def check_links(co: Checkout, rel: str, doc: Doc) -> list:
    out: list = []
    here = (co.root / rel).parent
    dups = doc.duplicates()
    own_slugs = doc.slugs()
    for i, dest, src in iter_links(doc):
        if not dest or _SCHEME.match(dest) or dest.startswith(("//", "~")) or _PLACEHOLDER.search(dest):
            continue
        if dest.startswith("/"):
            continue  # site/repo-absolute: ambiguous, not checked
        path_part, _, frag = dest.partition("#")
        path_part = unquote(path_part.split("?")[0])
        frag = unquote(frag)
        target_doc = doc
        target_abs = co.root / rel
        if path_part:
            target_abs = Path(os.path.normpath(here / path_part))
            if not co.exists_exact(target_abs):
                inside = co.is_inside(target_abs)
                note = "" if inside else co.outside_note(target_abs)
                out.append(Finding(
                    "link-file" if inside else "link-file-external",
                    "HIGH" if inside else "MEDIUM", rel, i + 1, _quote(src),
                    f"link target '{dest}' does not exist" + note,
                    root=str(co.root),
                    status=UNDECIDABLE if UNDECIDABLE in note else PROMOTION_LAG if PROMOTION_LAG in note else ""))
                continue
            if frag and co.is_file(target_abs):
                target_doc = co.doc(target_abs) if str(target_abs).endswith(".md") else None
            else:
                target_doc = None
        if not frag or target_doc is None or target_doc.kind != "md":
            continue
        if re.match(r"^L\d+(C\d+)?(-L\d+(C\d+)?)?$", frag) or frag.startswith(":~:"):
            continue
        slugs = own_slugs if target_doc is doc else target_doc.slugs()
        if frag.lower() not in slugs:
            out.append(Finding(
                "link-anchor", "MEDIUM", rel, i + 1, _quote(src),
                f"anchor '#{frag}' matches no heading of "
                f"{'this document' if target_doc is doc else os.path.relpath(target_abs, co.root)}",
                root=str(co.root)))
            continue
        tdups = dups if target_doc is doc else target_doc.duplicates()
        if frag.lower() in tdups:
            out.append(Finding(
                "dup-heading-target", "MEDIUM", rel, i + 1, _quote(src),
                f"anchor '#{frag}' is shared by headings at lines {tdups[frag.lower()]} of "
                f"{'this document' if target_doc is doc else os.path.relpath(target_abs, co.root)}; "
                "the link resolves to the first",
                root=str(co.root)))
    return out


def check_fences(co: Checkout, rel: str, doc: Doc) -> list:
    return [
        Finding("fence", "MEDIUM", rel, i + 1, _quote(t),
                "block opened here is never closed" + (" (Org #+begin without #+end)" if doc.kind == "org" else ""),
                root=str(co.root))
        for i, t in doc.unclosed
    ]


_TABLE_DELIM = re.compile(r"^\s*\|?\s*:?-{1,}:?\s*(\|\s*:?-{1,}:?\s*)*\|?\s*$")


def _cells(line: str) -> int:
    s = re.sub(r"^[ \t>]+", "", line).rstrip()
    if s.startswith("|"):
        s = s[1:]
    if s.endswith("|") and not s.endswith("\\|"):
        s = s[:-1]
    return len(re.split(r"(?<!\\)\|", s))


def check_tables(co: Checkout, rel: str, doc: Doc) -> list:
    if doc.kind != "md":
        return []
    out: list = []
    n = len(doc.lines)
    i = doc.fm_end + 1
    while i < n - 1:
        h, d = doc.lines[i], doc.lines[i + 1]
        if (not doc.in_code[i] and not doc.in_code[i + 1] and "|" in h
                and "|" in d and _TABLE_DELIM.match(re.sub(r"^[ \t>]+", "", d)) and "-" in d):
            hc, dc = _cells(h), _cells(d)
            if hc != dc:
                if h.lstrip(" >\t").startswith("|"):
                    out.append(Finding(
                        "table", "MEDIUM", rel, i + 1, _quote(h),
                        f"header has {hc} cells but delimiter row has {dc}; GFM does not render a table",
                        root=str(co.root)))
                i += 2
                continue
            j = i + 2
            while j < n and not doc.in_code[j] and doc.lines[j].strip() and "|" in doc.lines[j]:
                rc = _cells(doc.lines[j])
                if rc != hc:
                    out.append(Finding(
                        "table", "MEDIUM", rel, j + 1, _quote(doc.lines[j]),
                        f"row has {rc} cells, header (line {i + 1}) has {hc}", root=str(co.root)))
                j += 1
            i = j
        else:
            i += 1
    return out


def check_org_drawers(co: Checkout, rel: str, doc: Doc) -> list:
    if doc.kind != "org":
        return []
    out: list = []
    open_name = None
    open_line = 0
    last_head = -1
    only_planning_since_head = True
    for i, ln in enumerate(doc.lines):
        if doc.in_code[i]:
            continue
        s = ln.strip()
        if re.match(r"^\*+\s", ln):
            if open_name == "PROPERTIES":
                out.append(Finding("org-drawer", "MEDIUM", rel, open_line + 1, _quote(doc.lines[open_line]),
                                   "':PROPERTIES:' drawer not closed by ':END:' before the next heading",
                                   root=str(co.root)))
            open_name = None
            last_head = i
            only_planning_since_head = True
            continue
        if open_name:
            if s.upper() == ":END:":
                open_name = None
            elif s.upper() == ":PROPERTIES:" and open_name == "PROPERTIES":
                out.append(Finding("org-drawer", "MEDIUM", rel, open_line + 1, _quote(doc.lines[open_line]),
                                   f"':PROPERTIES:' drawer not closed by ':END:' before the next drawer at line {i + 1}",
                                   root=str(co.root)))
                open_line = i
            continue
        if s.upper() == ":END:":
            out.append(Finding("org-drawer", "MEDIUM", rel, i + 1, _quote(ln),
                               "':END:' without an open drawer", root=str(co.root)))
            continue
        m = re.match(r"^:([A-Za-z0-9_-]+):$", s)
        if m:
            open_name, open_line = m.group(1).upper(), i
            if open_name == "PROPERTIES" and last_head >= 0 and not only_planning_since_head:
                out.append(Finding("org-drawer", "MEDIUM", rel, i + 1, _quote(ln),
                                   "property drawer does not directly follow its heading (Org ignores it)",
                                   root=str(co.root)))
            continue
        if s and not re.match(r"^(SCHEDULED|DEADLINE|CLOSED):", s):
            only_planning_since_head = False
    if open_name == "PROPERTIES":
        out.append(Finding("org-drawer", "MEDIUM", rel, open_line + 1, _quote(doc.lines[open_line]),
                           "':PROPERTIES:' drawer not closed by ':END:' before end of file", root=str(co.root)))
    return out


_EXT_RE = "|".join(PATH_EXTS)
_PATH_TOKEN = re.compile(r"^[A-Za-z0-9_./@+~-]+$")
_PATH_SKIP = re.compile(r"[*?{}\[\]<>$%|;=,\s]|\.\.\.|://|^[~/$-]|^\.{3}")


def _path_candidate(tok: str) -> Optional[str]:
    t = tok.strip()
    t = re.sub(r"(?::\d+(?:[-:]\d+)*|#L?\d+\S*|#[\w-]+)$", "", t)
    if t.startswith("./"):
        t = t[2:]
    t = t.rstrip("/")
    if not t or _PATH_SKIP.search(t) or not _PATH_TOKEN.match(t):
        return None
    ext = t.rsplit(".", 1)[-1] if "." in t.rsplit("/", 1)[-1] else ""
    if ext not in PATH_EXTS:
        return None
    if "/" not in t and ext not in ("md", "org"):
        return None
    base = t.rsplit("/", 1)[-1]
    stem = base.rsplit(".", 1)[0]
    if base.startswith(".") or (ext == "org" and "/" not in t and base == base.lower() and not re.search(r"[-_]", base)):
        return None  # ".milestones.org" (an extension, not a file) or a host name such as cache.nixos.org
    if re.fullmatch(r"(foo|bar|baz|example|sample|name|file|test|x)(\.\w+)?", stem, re.I) or re.search(r"(^|/)(foo|bar|baz|example)/", t):
        return None  # illustrative names
    if re.search(r"(^|/)(path|dir|foo|bar|baz|name|file|x|example|my[-_]\w+)(/|\.)", t, re.I) and "/" in t and ext in ("md", "org"):
        # generic illustrative names ("path/to/file.md")
        if re.search(r"(^|/)(path/to|foo|bar|baz|example|my[-_]\w+)(/|\.)", t, re.I):
            return None
    return t


def check_path_refs(co: Checkout, rel: str, doc: Doc) -> list:
    out: list = []
    here = (co.root / rel).parent
    bases = [here, co.root, co.root.parent, co.root.parent.parent]
    for i, spans in enumerate(doc.spans):
        for _, _, content in spans:
            t = _path_candidate(content)
            if not t:
                continue
            if any(co.exists_exact(os.path.normpath(b / t)) for b in bases):
                continue
            if t in co.suffix_index():
                continue
            if "/" not in t and any(t in sib.suffix_index() for sib in co.siblings):
                continue  # bare doc name that exists in another checkout of the campaign
            if "/" in t:
                parent = t.rsplit("/", 1)[0]
                if t.startswith(".") or not (
                    parent in co.suffix_index()
                    or any(co.exists_exact(os.path.normpath(b / parent)) for b in bases)
                ):
                    continue  # runtime/dot-dir location, or a directory unknown here: another repository
            out.append(Finding("path-ref", "MEDIUM", rel, i + 1, _quote(doc.lines[i]),
                               f"path '{t}' does not exist in the checkout", root=str(co.root)))
    return out


_SEC_REF = re.compile(r"(?:§§?\s*|\b[Ss]ections?\s+|\b[Ss]ec\.\s*)(\d+(?:\.\d+)*)")
_NOT_DOC_NAMES = {"See", "Per", "In", "Under", "And", "Or", "Of", "The", "Cf", "Also", "Both", "Compare", "Section", "Sections", "Sec", "Note", "Notes", "If", "As", "Then", "Rule", "Rules", "Step", "Phase", "Milestone"}
_SENT_SPLIT = re.compile(r"(?<=[.!?])\s+(?=[A-Z\[`(])")
_OTHER_DOC = re.compile(
    r"\.md\b|\.org\b|\]\(|https?:|\bRFC\b|\bISO\b|\bIEEE\b|\bPOSIX\b|\bNIST\b|\bECMA\b|"
    r"\bEIP\b|\bBIP\b|\bCWE\b|\bOWASP\b|\bGDPR\b|\bPCI\b|\bSOC\s?2\b|\bAnnex\b|\bChapter\b|\bArticle\b")
_AFTER_QUAL = re.compile(r"^[\s\w.,;:()'\"/-]{0,60}?\b(?:of|from|in|within)\s+(?:the\s+)?(?:`|\[|[A-Z][\w.-]*)")


def _qualified(line: str, start: int, end: int) -> bool:
    """True when the sentence points the section reference at another document."""
    pos = 0
    seg_s, seg_e = 0, len(line)
    for m in _SENT_SPLIT.finditer(line):
        if m.end() <= start:
            seg_s = m.end()
        elif m.start() >= end:
            seg_e = m.start()
            break
    seg = line[seg_s:seg_e]
    if _OTHER_DOC.search(seg) or "`" in seg:
        return True
    before = line[max(seg_s, start - 60) : start]
    if any(w.group(1) not in _NOT_DOC_NAMES for w in re.finditer(r"\S\s+([A-Z][\w-]*)\s+(?:§§?|[Ss]ections?\s)", seg)):
        return True  # another reference of the sentence names its document ("Durable §4")
    m = re.search(r"(\S+)\s+([A-Z][a-z]+)\s*[,(]?\s*$", before)
    if m and m.group(2) not in _NOT_DOC_NAMES:
        return True  # "... Offering §0": a capitalised word mid-sentence names the document
    if re.search(r"(?:[A-Za-z0-9]+-[A-Za-z0-9-]+|\b[A-Z][A-Z0-9]{2,}\w*|\b[A-Z][a-z]+[A-Z]\w*)\s*[,(]?\s*$", before):
        return True  # "Durable-Execution-State-and-HA §9", "REPORT §13.1", "RunQuota §4"
    if re.search(r"(?:'s|’s|\bspec(?:ification)?|\bPRD|\bdocument|\bdoc|\bguide|\bpolicy|\bprotocol|\bstandard|\bmanual|\bADR|\bdesign|\bplan|\bRFC)\s*[,(]?\s*$", before, re.I):
        return True
    after = line[end : end + 80]
    m = re.match(r"^[\s\w.,;:()'\"/-]{0,60}?\b(of|from|in|within)\s+(the\s+)?(\S+)", after)
    if m:
        nxt = m.group(3)
        if m.group(1) in ("of", "from", "within") and nxt.lower().strip("`.,;") not in ("this", "document", "file", "page"):
            return True
        if m.group(1) == "in" and re.match(r"^(`|\[|[A-Z][\w.-]*[a-z])", nxt) and nxt.lower() not in ("this",):
            return True
    return False


def companion_md(co: Checkout, rel: str) -> Optional[Doc]:
    if rel.endswith(".milestones.org"):
        p = co.root / (rel[: -len(".milestones.org")] + ".md")
        if co.is_file(p):
            return co.doc(p)
    return None


def check_section_refs(co: Checkout, rel: str, doc: Doc) -> list:
    numbers = set(doc.numbers())
    comp = companion_md(co, rel)
    if comp:
        numbers |= comp.numbers()
    if len(numbers) < MIN_NUMBERED_HEADINGS:
        return []
    tops = {int(x.split(".")[0]) for x in numbers}
    heading_lines = {h.line - 1 for h in doc.headings}
    out: list = []
    resolved = unresolved = 0
    for i, pl in enumerate(doc.prose):
        if i in heading_lines or not pl.strip():
            continue
        line = doc.lines[i]
        for m in _SEC_REF.finditer(pl):
            ref = m.group(1)
            if m.end() < len(pl) and pl[m.end()] == "-" or (m.start() > 0 and pl[m.start() - 1] == "-"):
                continue
            if re.search(r"\[[^\]]*$", pl[: m.start()]) and re.match(r"^[^\[]*\]\(", pl[m.end():]):
                continue  # inside link text "[... §3 ...](...)"
            if _qualified(line, m.start(), m.end()):
                continue
            if ref in numbers or any(x.startswith(ref + ".") for x in numbers):
                resolved += 1
                continue
            unresolved += 1
            if int(ref.split(".")[0]) not in tops and int(ref.split(".")[0]) > max(tops):
                continue  # beyond the document's last top-level section: other document
            if m.end() < len(pl) and pl[m.end()] == "-" or (m.start() > 0 and pl[m.start() - 1] == "-"):
                continue
            out.append(Finding("section-ref", "HIGH", rel, i + 1, _quote(line),
                               f"'{m.group(0).strip()}' names section {ref}, which this document "
                               + ("(or its companion spec) " if comp else "") + "does not have",
                               root=str(co.root)))
    # A document that cites its own sections resolves most of its section
    # references; where it does not, the "§n" mostly point into other documents.
    if resolved < MIN_RESOLVED_REFS or resolved / (resolved + unresolved) < MIN_RESOLVED_SHARE:
        return []
    return out


def parse_front_matter(doc: Doc) -> dict:
    out: dict = {}
    if doc.fm_end < 0:
        return out
    for ln in doc.lines[1 : doc.fm_end]:
        m = re.match(r"^([A-Za-z_][\w-]*):\s*(.*?)\s*(?:#.*)?$", ln)
        if m:
            out[m.group(1).lower()] = m.group(2).strip().strip("'\"")
    return out


def check_front_matter(co: Checkout, rel: str, doc: Doc) -> list:
    if doc.kind != "md":
        return []
    fm = parse_front_matter(doc)
    status = fm.get("status", "")
    lu = fm.get("last_updated") or fm.get("last-updated")
    if not re.match(r"^(draft|approved)\b", status, re.I) or not lu:
        return []
    try:
        declared = _dt.date.fromisoformat(lu[:10])
    except ValueError:
        return []
    actual = co.file_date(rel)
    if actual is None:
        return []
    delta = (actual - declared).days
    if abs(delta) <= STALE_DAYS:
        return []
    ln = next((i for i, x in enumerate(doc.lines[: doc.fm_end]) if re.match(r"^last[_-]updated:", x)), 0)
    return [Finding(
        "front-matter-date", "LOW", rel, ln + 1, _quote(doc.lines[ln]),
        f"status '{status}', last_updated {declared} but last git commit {actual} "
        f"({abs(delta)} days {'after' if delta > 0 else 'before'})", root=str(co.root))]


_MARKER_RE = re.compile(r"\b(" + "|".join(MARKER_WORDS) + r")\b")


def count_markers(doc: Doc) -> Counter:
    c: Counter = Counter()
    for i, ln in enumerate(doc.lines):
        if doc.in_code[i] or i <= doc.fm_end:
            continue
        if doc.kind == "org":
            m = re.match(r"^\*+\s+(" + "|".join(ORG_STATES) + r")\b(.*)$", ln)
            if m:
                c["org-state:" + m.group(1)] += 1
                ln = m.group(2)
        for m in _MARKER_RE.finditer(ln):
            c[m.group(1)] += 1
    return c


# --------------------------------------------------------------------------- #
# drivers
# --------------------------------------------------------------------------- #


def lint_file(co: Checkout, rel: str) -> LintResult:
    """Run every check on ``rel`` (relative to the checkout root)."""
    res = LintResult(file=rel)
    path = co.root / rel
    doc = co.doc(path)
    if doc is None:
        res.skipped = "not a .md/.org file" if not rel.endswith((".md", ".org")) else "unreadable"
        return res
    res.findings += check_links(co, rel, doc)
    res.findings += check_fences(co, rel, doc)
    res.findings += check_tables(co, rel, doc)
    res.findings += check_org_drawers(co, rel, doc)
    res.findings += check_path_refs(co, rel, doc)
    res.findings += check_section_refs(co, rel, doc)
    res.findings += check_front_matter(co, rel, doc)
    res.markers = count_markers(doc)
    return res


def _expand_root(root: str, home: Optional[str]) -> str:
    r = os.path.expanduser(root) if home is None else root.replace("~", home, 1)
    return os.path.abspath(r)


def _collect_files(master: dict, tiers: str, home: Optional[str], keep: Callable) -> dict:
    """{absolute file: (root, rel, [cluster names])} over the selected clusters.

    ``keep(cluster, root)`` decides whether a cluster's files below ``root`` are
    taken. One physical file listed under two roots keeps the deepest root.
    """
    files: dict = {}  # (root, rel) -> clusters
    for cl in master["clusters"]:
        if cl.get("tier") not in tiers:
            continue
        for root, entries in cl["files"].items():
            if not keep(cl, root):
                continue
            for ent in entries:
                files.setdefault((_expand_root(root, home), ent[0]), []).append(cl["name"])
    by_abs: dict = {}
    for (root, rel), cls in files.items():
        absf = os.path.join(root, rel)
        cur = by_abs.get(absf)
        if cur is None or len(root) > len(cur[0]):
            by_abs[absf] = (root, rel, cls)
        else:
            cur[2].extend(c for c in cls if c not in cur[2])
    return by_abs


def _lint_collected(by_abs: dict, make_checkout: Callable, commit_of: Callable = lambda co: "") -> dict:
    checkouts: dict = {}
    for root in sorted({r for r, _, _ in by_abs.values()}):
        checkouts[root] = make_checkout(root)
    sibling_pool = list(checkouts.values())
    findings: list = []
    markers: Counter = Counter()
    skipped: list = []
    n = 0
    for absf in sorted(by_abs):
        root, rel, cls = by_abs[absf]
        co = checkouts[root]
        if not co.siblings:
            co.siblings = sibling_pool
        res = lint_file(co, rel)
        if res.skipped:
            skipped.append({"file": absf, "reason": res.skipped})
            continue
        n += 1
        for f in res.findings:
            f.clusters = sorted(set(cls))
            f.commit = commit_of(co)
            findings.append(f)
        markers.update(res.markers)
    return {
        "schema": SCHEMA,
        "files_linted": n,
        "files_skipped": skipped,
        "findings": findings,
        "markers": dict(markers),
    }


def run_master(master: dict, tiers: str = "AB", home: Optional[str] = None,
               git_date: Callable = default_git_date) -> dict:
    """Lint every file of the tier-A/B clusters of a master table in the working trees (read only)."""
    by_abs = _collect_files(master, tiers, home, lambda cl, root: True)
    return _lint_collected(by_abs, lambda root: Checkout(root, git_date))


def snapshot_commits(master: dict, home: Optional[str] = None) -> dict:
    """{absolute repository root: commit} of every repository the table resolved."""
    out: dict = {}
    for root, ref in (master.get("refs") or {}).items():
        if ref and ref.get("commit"):
            out[_expand_root(root, home)] = ref["commit"]
    for cl in master["clusters"]:
        for ra in cl.get("resolved_at") or []:
            out.setdefault(_expand_root(ra["repo"], home), ra["commit"])
    return out


def unstable_commits(commits: dict, name: str, git: Callable = run_git) -> dict:
    """{root: commit} of the remote-tracking branch ``origin/<name>`` of each repository that has one
    (no fetch: whatever the local clone already knows)."""
    out: dict = {}
    for root in commits:
        try:
            sha = git(root, "log", "-1", "--format=%H", f"origin/{name}").decode().strip()
        except GitError:
            continue
        if sha:
            out[root] = sha
    return out


def run_snapshot(master: dict, tiers: str = "AB", home: Optional[str] = None,
                 clusters: Optional[Iterable] = None, git: Callable = run_git,
                 unstable: Optional[str] = None) -> dict:
    """Lint the files of the resolved tier-A/B clusters at their ``resolved_at`` commits.

    No working-tree file is read (see "Snapshot mode" in the module docstring).
    A cluster without ``resolved_at`` is skipped and listed under
    ``clusters_skipped``; a cluster that is resolved but lists files that are
    unresolved (``unresolved_checkouts``) is linted without those roots and listed
    under ``clusters_partial``, together with its ``missing_at_ref`` files.
    """
    wanted = set(clusters) if clusters else None
    commits = snapshot_commits(master, home)
    alt = unstable_commits(commits, unstable, git) if unstable else {}
    group = SnapshotGroup(commits, git, alt)
    skipped_cl: list = []
    partial_cl: list = []
    unresolved_roots: dict = {}
    for cl in master["clusters"]:
        if cl.get("tier") not in tiers or (wanted and cl["name"] not in wanted):
            continue
        if not cl.get("resolved_at"):
            skipped_cl.append({"cluster": cl["name"], "reason": "no resolved_at"})
            continue
        bad = {_expand_root(r, home) for r in cl.get("unresolved_checkouts") or []}
        for r in cl["files"]:
            if _expand_root(r, home) not in commits:
                bad.add(_expand_root(r, home))
        unresolved_roots[cl["name"]] = bad
        if bad or cl.get("needs_attention"):
            partial_cl.append({
                "cluster": cl["name"], "reasons": cl.get("attention_reasons") or [],
                "unresolved_roots": sorted(bad),
                "missing_at_ref": [m.get("path") for m in cl.get("missing_at_ref") or []]})
    skipped_names = {x["cluster"] for x in skipped_cl}

    def keep(cl: dict, root: str) -> bool:
        return (cl["name"] not in skipped_names and (not wanted or cl["name"] in wanted)
                and _expand_root(root, home) not in unresolved_roots.get(cl["name"], ()))

    by_abs = _collect_files(master, tiers, home, keep)
    res = _lint_collected(by_abs, lambda root: group.checkout(root), lambda co: co.commit)
    # a file the commit does not have is not "unreadable": say so
    for sk in res["files_skipped"]:
        root, rel, _ = by_abs[sk["file"]]
        if sk["reason"] == "unreadable" and rel not in group.checkout(root).files:
            sk["reason"] = "missing at the commit"
    res["snapshot"] = {r: commits[r] for r in sorted({r for r, _, _ in by_abs.values()})}
    res["unstable"] = alt
    res["clusters_skipped"] = skipped_cl
    res["clusters_partial"] = partial_cl
    return res


def summarize(findings: list) -> dict:
    by_check = Counter(f.check for f in findings)
    by_sev = Counter(f.severity for f in findings)
    per_cluster: dict = defaultdict(Counter)
    for f in findings:
        for c in f.clusters:
            per_cluster[c][f.check] += 1
    return {"by_check": dict(by_check), "by_severity": dict(by_sev),
            "per_cluster": {c: dict(v) for c, v in per_cluster.items()}}


def stratified_sample(findings: list, n: int, seed: int) -> list:
    """Seeded sample spread over checks first, then over clusters within a check.

    Round-robin over checks (sorted by id) and, within a check, over the primary
    cluster of each finding, so no single check or cluster dominates.
    """
    rng = random.Random(seed)
    by_check: dict = defaultdict(lambda: defaultdict(list))
    for f in sorted(findings, key=lambda x: x.id):
        by_check[f.check][(f.clusters or [""])[0]].append(f)
    pools = {}
    for chk, cl in by_check.items():
        names = sorted(cl)
        rng.shuffle(names)
        for nm in names:
            rng.shuffle(cl[nm])
        pools[chk] = (names, cl)
    out: list = []
    cursor = {chk: 0 for chk in pools}
    while len(out) < n and pools:
        progressed = False
        for chk in sorted(pools):
            if len(out) >= n:
                break
            names, cl = pools[chk]
            for _ in range(len(names)):
                nm = names[cursor[chk] % len(names)]
                cursor[chk] += 1
                if cl[nm]:
                    out.append(cl[nm].pop())
                    progressed = True
                    break
        if not progressed:
            break
    return out


# --------------------------------------------------------------------------- #
# comparing two runs (working trees vs mainline snapshots)
# --------------------------------------------------------------------------- #

_FIRST_QUOTED = re.compile(r"'([^']*)'")


def finding_key(f: dict) -> tuple:
    """Identity of a finding across runs: stable under line-number shifts.

    Link checks are identified by the quoted destination of the detail, the
    other checks by the quoted line (``front-matter-date`` by its file only).
    """
    chk = f["check"]
    if chk in ("link-file", "link-file-external", "link-anchor", "dup-heading-target"):
        m = _FIRST_QUOTED.search(f["detail"])
        tok = m.group(1) if m else f["quote"]
    elif chk == "front-matter-date":
        tok = ""
    elif chk == "path-ref":
        m = _FIRST_QUOTED.search(f["detail"])
        tok = m.group(1) if m else f["quote"]
    else:
        tok = f["quote"]
    return (chk, f["root"], f["file"], tok)


def _line_present(quote: str, text: Optional[str]) -> bool:
    """True when the (possibly ``...``-truncated) quoted line occurs in ``text``."""
    if text is None:
        return False
    q = quote[:-3] if quote.endswith("...") else quote
    return q in text


def remap_table(master: dict, home: Optional[str] = None) -> dict:
    """{(absolute root, old relative path): new relative path} from the clusters' ``remapped`` lists."""
    out: dict = {}
    for cl in master["clusters"]:
        for r in cl.get("remapped") or []:
            out[(_expand_root(r["checkout"], home), r["from"])] = r["to"]
    return out


def compare_runs(old: list, new: list, remap: dict, old_files: set, new_files: set,
                 old_text: Callable = lambda root, rel: None,
                 new_text: Callable = lambda root, rel: None) -> dict:
    """Findings that disappeared between two runs, and findings that are new.

    ``old``/``new`` are finding dicts; ``old_files``/``new_files`` are sets of
    ``(root, relative path)`` linted by each run; ``remap`` maps old paths to
    their path at the new ref. A finding that is gone is ``fixed-or-changed``
    when its file was linted again, with the cause ``line changed or removed``
    (its line no longer occurs) or ``resolved differently`` (the same line no
    longer produces it); ``file-not-in-new-run`` otherwise. New findings are
    split the same way (``file-not-in-old-run``, ``line new or changed``,
    ``resolved differently``). Matching is one-to-one per finding key.
    """
    inv = {(r, to): frm for (r, frm), to in remap.items()}
    olds: dict = defaultdict(list)
    for f in old:
        olds[(f["check"], f["root"], remap.get((f["root"], f["file"]), f["file"])) + finding_key(f)[3:]].append(f)
    news: dict = defaultdict(list)
    for f in new:
        news[finding_key(f)].append(f)
    gone: list = []
    still = 0
    for k, fs in olds.items():
        matched = min(len(fs), len(news.get(k, ())))
        still += matched
        for f in fs[matched:]:
            root, nrel = f["root"], remap.get((f["root"], f["file"]), f["file"])
            if (root, nrel) not in new_files:
                cause = "file-not-in-new-run"
            elif _line_present(f["quote"], new_text(root, nrel)):
                cause = "resolved differently (same line still present)"
            else:
                cause = "line changed or removed"
            gone.append({**f, "new_file": nrel, "cause": cause})
    fresh: list = []
    for k, fs in news.items():
        matched = min(len(fs), len(olds.get(k, ())))
        for f in fs[matched:]:
            root = f["root"]
            orel = inv.get((root, f["file"]), f["file"])
            if (root, orel) not in old_files:
                cause = "file-not-in-old-run"
            elif _line_present(f["quote"], old_text(root, orel)):
                cause = "resolved differently (same line existed before)"
            else:
                cause = "line new or changed"
            fresh.append({**f, "old_file": orel, "cause": cause})
    return {"still_present": still, "disappeared": gone, "new": fresh}


def _read_working(root: str, rel: str) -> Optional[str]:
    try:
        with open(os.path.join(root, rel), encoding="utf-8", errors="replace") as fh:
            return fh.read()
    except OSError:
        return None


# --------------------------------------------------------------------------- #
# deduplication against recorded issues
# --------------------------------------------------------------------------- #


@dataclass
class Tracker:
    """The open issues of one tracker folder at one commit: ``{path: lower-cased text}``."""

    name: str
    ref: str
    commit: str
    date: str
    issues: dict


def load_tracker(name: str, repo: str | os.PathLike, ref: str, subdir: str = "issues",
                 git: Callable = run_git) -> Tracker:
    """Read every file below ``subdir`` of ``ref`` (``ls-tree`` plus one ``cat-file --batch``). Read only."""
    commit = git(repo, "log", "-1", "--format=%H %cs", ref).decode().split()
    tree = git(repo, "ls-tree", "-r", "-z", "--full-tree", commit[0], "--", subdir + "/").split(b"\0")
    paths, shas = [], []
    for ent in tree:
        if not ent:
            continue
        meta, _, name_b = ent.partition(b"\t")
        mode, typ, sha = meta.split()
        if typ == b"blob":
            paths.append(name_b.decode("utf-8", "surrogateescape"))
            shas.append(sha)
    issues: dict = {}
    if shas:
        out = git(repo, "cat-file", "--batch", stdin=b"\n".join(shas) + b"\n")
        pos = 0
        for pth in paths:
            nl = out.index(b"\n", pos)
            size = int(out[pos:nl].split()[2])
            issues[pth] = out[nl + 1 : nl + 1 + size].decode("utf-8", "replace").lower()
            pos = nl + 1 + size + 1
    return Tracker(name, ref, commit[0], commit[1], issues)


def finding_tokens(f: dict) -> list:
    """Groups of lower-cased alternatives an issue must each match to be about this finding.

    Besides the source file's name (checked by :func:`dedup_findings`): the
    missing link target's file name, the missing anchor, or a word of the kind
    of construct (a table's ``cells``/``columns``/``delimiter``, an Org
    ``drawer``/``:END:``). Words alone never make a strict match for a link.
    """
    chk, detail = f["check"], f["detail"]
    groups: list = []
    if chk in ("link-file", "link-file-external"):
        m = _FIRST_QUOTED.search(detail)
        if m:
            groups.append([os.path.basename(m.group(1).split("#")[0].rstrip("/"))])
    elif chk in ("link-anchor", "dup-heading-target"):
        m = _FIRST_QUOTED.search(detail)
        if m:
            groups.append([m.group(1).lstrip("#")])
    elif chk == "table":
        groups.append(["cells", "columns", "delimiter", "ragged", "unescaped pipe", "pipe in a code span"])
    elif chk == "org-drawer":
        groups.append(["drawer", ":end:"])
    return [[a.lower() for a in g if a] for g in groups if any(g)]


def dedup_findings(findings: list, trackers_of: Callable) -> list:
    """For each finding dict: issues that mention it (``strict``) or only its file (``loose``).

    ``trackers_of(finding)`` returns the :class:`Tracker` list governing the
    finding's repository. ``strict`` = the issue names the source file (full
    relative path or base name) and every token of :func:`finding_tokens`;
    ``loose`` = it names the source file only.
    """
    out = []
    for f in findings:
        base = os.path.basename(f["file"]).lower()
        groups = finding_tokens(f)
        strict, loose = [], []
        for tr in trackers_of(f):
            for pth, text in tr.issues.items():
                if base not in text:
                    continue
                hit = all(any(a in text for a in g) for g in groups)
                (strict if hit else loose).append(f"{tr.name}:{pth}")
        out.append({"id": f["id"], "strict": sorted(strict), "loose": sorted(loose)})
    return out


def _to_json(result: dict) -> dict:
    d = dict(result)
    d["findings"] = [asdict(f) for f in result["findings"]]
    d["summary"] = summarize(result["findings"])
    return d


def format_finding(f: Finding) -> str:
    where = f"{f.root}/{f.file}:{f.line}" + (f" @{f.commit[:10]}" if f.commit else "")
    return f"{f.severity} {f.check} [{f.status}] {where}: {f.detail} | {f.quote}"


def main(argv: Optional[list] = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0].startswith("-") and argv[0] not in ("-h", "--help"):
        argv.insert(0, "run")  # `spec_lint.py --snapshot --master ...` is `spec_lint.py run ...`
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run", help="lint all tier A/B clusters of a master table")
    r.add_argument("--master", required=True)
    r.add_argument("--json", help="output findings JSON (default: print the findings)")
    r.add_argument("--tiers", default="AB")
    r.add_argument("--snapshot", action="store_true",
                   help="read every file from the git commit of its cluster's resolved_at, not the working tree")
    r.add_argument("--unstable", default="", metavar="BRANCH",
                   help="snapshot mode: a link-file-external whose target exists on origin/BRANCH of the sibling "
                        "(e.g. agents) is promotion-lag, not a candidate")
    r.add_argument("--check", default="", help="comma list: only report these checks")
    r.add_argument("--cluster", action="append", default=[], help="only lint this cluster (repeatable)")
    r.add_argument("--repo", action="append", default=[], metavar="ROOT",
                   help="only report findings of files of this checkout root, e.g. ~/m/dev/reprobuild (repeatable)")
    r.add_argument("--status", default="", help="comma list: only report findings of these statuses (e.g. candidate)")
    f = sub.add_parser("file", help="lint files below one checkout root")
    f.add_argument("root")
    f.add_argument("files", nargs="+")
    c = sub.add_parser("compare", help="what disappeared / is new between a working-tree run and a snapshot run")
    c.add_argument("--old", required=True, help="findings JSON of the working-tree run")
    c.add_argument("--old-master", required=True)
    c.add_argument("--new", required=True, help="findings JSON of the snapshot run")
    c.add_argument("--new-master", required=True)
    c.add_argument("--json", required=True)
    c.add_argument("--tiers", default="AB")
    d = sub.add_parser("dedup", help="which findings an open issue of the governing tracker already mentions")
    d.add_argument("--json", required=True, help="findings JSON")
    d.add_argument("--tracker", action="append", default=[], metavar="NAME=REPO@REF[:DIR]",
                   help="an issue folder: git repository, ref and directory (default issues)")
    d.add_argument("--map", action="append", default=[], metavar="ROOT=NAME[,NAME]",
                   help="findings below checkout ROOT (e.g. ~/m/dev/reprobuild) are governed by these trackers")
    d.add_argument("--out", required=True)
    s = sub.add_parser("sample", help="print a seeded stratified sample of a findings JSON")
    s.add_argument("--json", required=True)
    s.add_argument("--n", type=int, default=40)
    s.add_argument("--seed", type=int, required=True)
    s.add_argument("--checks", default="", help="comma list: only sample these checks")
    s.add_argument("--all", action="store_true",
                   help="also sample counts-only, informational and undecidable findings (default: candidates only)")
    a = ap.parse_args(argv)
    if a.cmd == "run":
        with open(a.master, encoding="utf-8") as fh:
            master = json.load(fh)
        try:
            res = (run_snapshot(master, a.tiers, clusters=a.cluster, unstable=a.unstable or None) if a.snapshot
                   else run_master(master, a.tiers))
        except GitError as e:
            print(f"error: {e}", file=sys.stderr)
            return 2
        only = {c for c in a.check.split(",") if c}
        if a.cluster and not a.snapshot:
            res["findings"] = [x for x in res["findings"] if set(x.clusters) & set(a.cluster)]
        if only:
            res["findings"] = [x for x in res["findings"] if x.check in only]
        if a.repo:
            roots = {_expand_root(r, None) for r in a.repo}
            res["findings"] = [x for x in res["findings"] if x.root in roots]
        if a.status:
            res["findings"] = [x for x in res["findings"] if x.status in set(a.status.split(","))]
        if a.json:
            with open(a.json, "w", encoding="utf-8") as fh:
                json.dump(_to_json(res), fh, indent=1, sort_keys=True)
                fh.write("\n")
            sm = summarize(res["findings"])
            print(f"files linted {res['files_linted']}, findings {len(res['findings'])}")
            for k, v in sorted(sm["by_check"].items()):
                print(f"  {k:20s} {v}")
        else:
            for x in res["findings"]:
                print(format_finding(x))
        return 0
    if a.cmd == "compare":
        with open(a.old, encoding="utf-8") as fh:
            old = json.load(fh)["findings"]
        with open(a.new, encoding="utf-8") as fh:
            newj = json.load(fh)
        with open(a.old_master, encoding="utf-8") as fh:
            om = json.load(fh)
        with open(a.new_master, encoding="utf-8") as fh:
            nm = json.load(fh)
        files_of = lambda m: {(r, rel) for r, rel, _ in _collect_files(m, a.tiers, None, lambda cl, root: True).values()}  # noqa: E731
        group = SnapshotGroup(snapshot_commits(nm), run_git)

        def new_text(root: str, rel: str) -> Optional[str]:
            d = group.checkout(root).doc(os.path.join(root, rel)) if root in group.commits else None
            return "\n".join(d.lines) if d else None

        res = compare_runs(old, newj["findings"], remap_table(nm), files_of(om), files_of(nm),
                           _read_working, new_text)
        with open(a.json, "w", encoding="utf-8") as fh:
            json.dump(res, fh, indent=1, sort_keys=True)
            fh.write("\n")
        print(f"still present {res['still_present']}, disappeared {len(res['disappeared'])}, new {len(res['new'])}")
        return 0
    if a.cmd == "dedup":
        trackers: dict = {}
        for spec in a.tracker:
            name, _, rest = spec.partition("=")
            repo_ref, _, sub_dir = rest.partition(":")
            repo, _, ref = repo_ref.rpartition("@")
            trackers[name] = load_tracker(name, os.path.expanduser(repo), ref, sub_dir or "issues")
        gov = {_expand_root(k, None): v.split(",") for k, _, v in (m.partition("=") for m in a.map)}
        with open(a.json, encoding="utf-8") as fh:
            fs = json.load(fh)["findings"]
        fs = [x for x in fs if x["status"] == CANDIDATE]
        res = dedup_findings(fs, lambda f: [trackers[n] for n in gov.get(f["root"], [])])
        out = {"trackers": {n: {"ref": t.ref, "commit": t.commit, "date": t.date, "issues": len(t.issues)}
                            for n, t in trackers.items()},
               "governed_by": gov, "findings": res}
        with open(a.out, "w", encoding="utf-8") as fh:
            json.dump(out, fh, indent=1, sort_keys=True)
            fh.write("\n")
        print(f"findings {len(res)}, with a strict match {sum(1 for r in res if r['strict'])}, "
              f"with a loose match {sum(1 for r in res if r['loose'] and not r['strict'])}")
        return 0
    if a.cmd == "file":
        co = Checkout(a.root)
        for rel in a.files:
            for x in lint_file(co, rel).findings:
                print(f"{x.severity} {x.check} {x.file}:{x.line}: {x.detail} | {x.quote}")
        return 0
    with open(a.json, encoding="utf-8") as fh:
        data = json.load(fh)
    only = {c for c in a.checks.split(",") if c}
    fs = [Finding(**x) for x in data["findings"] if not only or x["check"] in only]
    if not a.all:
        fs = [x for x in fs if x.status == CANDIDATE]
    for x in stratified_sample(fs, a.n, a.seed):
        print(json.dumps(asdict(x)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
