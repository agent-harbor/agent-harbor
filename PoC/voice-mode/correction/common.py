# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""What the four correction strategies share (Voice-Transcription.md § Stage 2;
milestones VUC-T2 to VUC-T5, preregistration.md in this directory).

- `Correction` and `CorrectionResult`: the spec's records ("How It Works"),
  with `corrected_span`, the corrected text's position in
  `CorrectionResult.corrected`. Spans are half-open character offsets.
- `tokens()`: whitespace tokens with their offsets and their core (the token
  without leading and trailing stt_prompt_bench.PUNCT), which is what a
  correction replaces, so the surrounding punctuation is kept.
- `norm()`, `lev()`, `metaphone()`: the matching primitives the
  pre-registration names.
- `Vocabulary`: the pre-registered vocabularies (V_ctx from a context
  group's material, V_ws from vocab/workspace-vocabulary.json) with the
  lookups a strategy needs built once (the spec's "Building the Domain
  Dictionary": phonetic codes and n-gram keys, cached for fast lookup).
- `build_result()`: turns a strategy's non-overlapping edits into a
  CorrectionResult with both spans.

Nothing here reads a reference, a spoken form or the expected identifiers:
a strategy sees only the transcript, its group's material and, where the
pre-registration allows it, the workspace vocabulary.
"""

from __future__ import annotations

import json
import re
import sys
from dataclasses import asdict, dataclass, field
from functools import lru_cache
from pathlib import Path

HERE = Path(__file__).resolve().parent
LATENCY = HERE.parent / "latency"
for _p in (LATENCY, HERE.parent / "conductor"):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

# The identifier definition and punctuation set of T1's scoring, and the
# conductor's identifier extraction: named by the pre-registration so the
# vocabulary is the one the surface's STT prompt is built from. Only these
# helpers are used; no score is computed here.
from screen import STOP, identifiers  # noqa: E402
from stt_prompt_bench import PUNCT, is_identifier, tokens_words  # noqa: E402

WORKSPACE_VOCAB = HERE / "vocab" / "workspace-vocabulary.json"
SEPARATORS = re.compile(r"[-_./:\s]")
# Spoken separator words that T4 (and T3's multi-token sites) skip inside a span.
SPOKEN_SEPARATORS = frozenset({"dot", "slash", "underscore", "dash", "hyphen"})
SOURCES = ("vocabulary", "phonetic", "context")


@dataclass
class Correction:
    """Voice-Transcription.md § Stage 2, `Correction`."""

    original_span: tuple[int, int]
    corrected_span: tuple[int, int]
    original_text: str
    corrected_text: str
    confidence: float
    source: str

    def as_dict(self) -> dict:
        d = asdict(self)
        d["original_span"] = list(self.original_span)
        d["corrected_span"] = list(self.corrected_span)
        return d


@dataclass
class CorrectionResult:
    """Voice-Transcription.md § Stage 2, `CorrectionResult`."""

    original: str
    corrected: str
    corrections: list[Correction] = field(default_factory=list)

    def as_dict(self) -> dict:
        return {"original": self.original, "corrected": self.corrected,
                "corrections": [c.as_dict() for c in self.corrections]}


@dataclass(frozen=True)
class Token:
    start: int  # the whole token's offsets in the transcript
    end: int
    core_start: int  # the core's (the token without leading/trailing PUNCT)
    core_end: int
    core: str

    @property
    def leading_punct(self) -> bool:
        return self.core_start > self.start

    @property
    def trailing_punct(self) -> bool:
        return self.core_end < self.end


def tokens(text: str) -> list[Token]:
    """Whitespace tokens of `text` with offsets; tokens that are all
    punctuation (empty core) are kept with core '' so they break spans."""
    out = []
    for m in re.finditer(r"\S+", text):
        raw = m.group()
        lead = len(raw) - len(raw.lstrip(PUNCT))
        core = raw.strip(PUNCT)
        cs = m.start() + lead if core else m.start()
        out.append(Token(m.start(), m.end(), cs, cs + len(core), core))
    return out


def norm(s: str) -> str:
    """Lower case without - _ . / : and whitespace (the pre-registration's norm)."""
    return SEPARATORS.sub("", s.lower())


def lev(a: str, b: str, limit: int | None = None) -> int:
    """Levenshtein distance over characters. With `limit`, any distance above
    it is returned as limit + 1 (a banded computation, so the large T3
    vocabulary stays cheap)."""
    if limit is not None and abs(len(a) - len(b)) > limit:
        return limit + 1
    prev = list(range(len(b) + 1))
    for i in range(1, len(a) + 1):
        cur = [i] + [0] * len(b)
        best = cur[0]
        for j in range(1, len(b) + 1):
            cur[j] = min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (a[i - 1] != b[j - 1]))
            best = min(best, cur[j])
        if limit is not None and best > limit:
            return limit + 1
        prev = cur
    d = prev[len(b)]
    return d if limit is None or d <= limit else limit + 1


VOWELS = frozenset("AEIOU")


@lru_cache(maxsize=65536)
def metaphone(word: str) -> str:
    """The original Metaphone (Lawrence Philips, "Hanging on the Metaphone",
    Computer Language 7(12), 1990), from its published rules as listed in
    https://en.wikipedia.org/wiki/Metaphone#Procedure. Letters only (digits and
    separators are dropped first). Standard library only."""
    w = re.sub(r"[^A-Z]", "", word.upper())
    if not w:
        return ""
    # 1. drop duplicate adjacent letters, except C
    w = "".join(ch for i, ch in enumerate(w) if i == 0 or ch != w[i - 1] or ch == "C")
    # 2. initial KN GN PN AE WR drop the first letter
    if w[:2] in ("KN", "GN", "PN", "AE", "WR"):
        w = w[1:]
    # 3. final MB drops the B
    if w.endswith("MB"):
        w = w[:-1]
    out = []
    n = len(w)

    def at(i: int) -> str:
        return w[i] if 0 <= i < n else ""

    i = 0
    while i < n:
        c = w[i]
        nxt, nxt2 = at(i + 1), w[i + 1:i + 3]
        if c in VOWELS:
            if i == 0:  # 19. vowels only at the beginning
                out.append(c)
        elif c == "B":
            out.append("B")
        elif c == "C":  # 4.
            if nxt == "I" and at(i + 2) == "A":
                out.append("X")
            elif nxt == "H":
                out.append("K" if at(i - 1) == "S" else "X")
                i += 1
            elif nxt in ("I", "E", "Y"):
                if at(i - 1) != "S":  # SCI/SCE/SCY: the C is silent
                    out.append("S")
            elif nxt == "K":  # 9. CK -> K
                out.append("K")
                i += 1
            else:
                out.append("K")
        elif c == "D":  # 5.
            if nxt == "G" and at(i + 2) in ("E", "Y", "I"):
                out.append("J")
                i += 1
            else:
                out.append("T")
        elif c == "G":  # 6., 7.
            if nxt == "H" and not (i + 2 >= n or at(i + 2) in VOWELS):
                pass  # dropped: GH not at the end and not before a vowel
            elif nxt == "N" and (i + 2 == n or w[i + 1:] == "NED"):
                pass  # dropped: final GN / GNED
            elif nxt in ("I", "E", "Y") and at(i - 1) != "G":
                out.append("J")
            else:
                out.append("K")
        elif c == "H":  # 8.
            if not (at(i - 1) in VOWELS and nxt not in VOWELS) and at(i - 1) not in ("C", "S", "P", "T", "G"):
                out.append("H")
        elif c == "K":
            if at(i - 1) != "C":
                out.append("K")
        elif c == "P":  # 10.
            if nxt == "H":
                out.append("F")
                i += 1
            else:
                out.append("P")
        elif c == "Q":  # 11.
            out.append("K")
        elif c == "S":  # 12.
            if nxt == "H":
                out.append("X")
                i += 1
            elif nxt2 in ("IO", "IA"):
                out.append("X")
            else:
                out.append("S")
        elif c == "T":  # 13.
            if nxt2 in ("IA", "IO"):
                out.append("X")
            elif nxt == "H":
                out.append("0")
                i += 1
            elif nxt2 == "CH":
                pass
            else:
                out.append("T")
        elif c == "V":  # 14.
            out.append("F")
        elif c == "W":  # 15.
            if i == 0 and nxt == "H":
                out.append("W")
                i += 1
            elif nxt in VOWELS:
                out.append("W")
        elif c == "X":  # 16.
            out.append("S" if i == 0 else "KS")
        elif c == "Y":  # 17.
            if nxt in VOWELS:
                out.append("Y")
        elif c == "Z":  # 18.
            out.append("S")
        else:  # F J L M N R
            out.append(c)
        i += 1
    return "".join(out)


# --------------------------------------------------------------------------
# vocabularies
# --------------------------------------------------------------------------


def context_terms(material: list[str]) -> list[str]:
    """V_ctx: the identifier-like terms of screen.identifiers(material) in
    their rank order, then each '/'-separated component and suffix path of a
    term with '/' that is identifier-like or at least 4 characters."""
    base = [t for t in identifiers(material) if is_identifier(t)]
    out: list[str] = list(base)
    seen = {t for t in out}
    for t in base:
        if "/" not in t:
            continue
        parts = t.split("/")
        extra = ["/".join(parts[k:]) for k in range(1, len(parts))] + parts
        for e in extra:
            if e and e not in seen and (is_identifier(e) or len(e) >= 4):
                out.append(e)
                seen.add(e)
    return out


def workspace_terms(path: Path = WORKSPACE_VOCAB) -> list[str]:
    """V_ws: the frozen crate and spec file names, crates first."""
    data = json.loads(path.read_text())
    return list(data["crates"]) + list(data["specs"])


@dataclass
class Vocabulary:
    """A strategy's vocabulary with its lookups built once (and timed by the
    bench as the dictionary build, not as correction latency)."""

    terms: list[str]
    lower: dict[str, list[str]] = field(default_factory=dict)  # lower(term) -> terms
    by_norm: dict[str, list[str]] = field(default_factory=dict)  # norm(term) -> terms
    by_code: dict[str, list[str]] = field(default_factory=dict)  # metaphone(norm(term)) -> terms
    rank: dict[str, int] = field(default_factory=dict)

    @classmethod
    def build(cls, terms: list[str]) -> Vocabulary:
        v = cls(terms=[])
        for t in terms:
            if t in v.rank:
                continue
            v.rank[t] = len(v.terms)
            v.terms.append(t)
            v.lower.setdefault(t.lower(), []).append(t)
            v.by_norm.setdefault(norm(t), []).append(t)
            code = metaphone(norm(t))
            if len(code) >= 3:
                v.by_code.setdefault(code, []).append(t)
        return v


# --------------------------------------------------------------------------
# results
# --------------------------------------------------------------------------


@dataclass(frozen=True)
class Edit:
    """A strategy's replacement of original[start:end] by `text`."""

    start: int
    end: int
    text: str
    confidence: float
    source: str


def build_result(original: str, edits: list[Edit]) -> CorrectionResult:
    """Apply non-overlapping edits (any order) and record both spans.
    Case-only edits are dropped (the pre-registration: none is emitted)."""
    kept = sorted((e for e in edits if e.text.lower() != original[e.start:e.end].lower()), key=lambda e: e.start)
    for a, b in zip(kept, kept[1:]):
        if b.start < a.end:
            raise ValueError(f"overlapping edits {a} and {b}")
    out, corrections, pos = [], [], 0
    size = 0
    for e in kept:
        out.append(original[pos:e.start])
        size += e.start - pos
        corrections.append(Correction((e.start, e.end), (size, size + len(e.text)), original[e.start:e.end], e.text,
                                      round(e.confidence, 4), e.source))
        out.append(e.text)
        size += len(e.text)
        pos = e.end
    out.append(original[pos:])
    return CorrectionResult(original, "".join(out), corrections)


def apply_one(original: str, span: tuple[int, int] | list[int], text: str) -> str:
    """The transcript with one correction applied alone (the false-correction test)."""
    return original[:span[0]] + text + original[span[1]:]


def eligible_single(core: str) -> bool:
    """A single token T2/T3 may correct: at least 4 characters, not all
    digits, not one of screen.STOP's common words."""
    return len(core) >= 4 and not core.isdigit() and core.lower() not in STOP


def single_candidates(core: str, vocab: Vocabulary) -> list[tuple[int, str, str]]:
    """T2's matcher (also T3's candidate generator): every term a single token
    matches, as (distance, term, source). [] when the token equals a term
    ignoring case (it is left alone) or is not eligible."""
    if not eligible_single(core):
        return []
    low = core.lower()
    if low in vocab.lower:
        return []
    found: dict[str, tuple[int, str]] = {}

    def add(d: int, t: str, src: str) -> None:
        if t not in found or d < found[t][0]:
            found[t] = (d, src)

    nc = norm(core)
    for t in vocab.by_norm.get(nc, ()):
        add(0, t, "vocabulary")
    for t in vocab.terms:
        tl = t.lower()
        short = min(len(low), len(tl))
        if short < 4:
            continue
        d = lev(low, tl, 2)
        if d == 1 or (d == 2 and short >= 6):
            add(d, t, "vocabulary")
    code = metaphone(nc)
    if len(code) >= 3:
        for t in vocab.by_code.get(code, ()):
            if abs(len(norm(t)) - len(nc)) <= 3:
                add(3, t, "phonetic")
    return sorted(((d, t, s) for t, (d, s) in found.items()), key=lambda x: (x[0], vocab.rank[x[1]]))


def vocab_confidence(d: int, term: str, source: str) -> float:
    return 0.5 if source == "phonetic" else 1 - d / max(len(norm(term)), 1)


def span_key(toks: list[Token]) -> str | None:
    """A multi-token span's key for compound terms: the norms of its cores
    joined, spoken separator words inside the span skipped; None when the
    span is not eligible (punctuation inside it, an empty core, a separator
    word first or last, fewer than 2 content tokens)."""
    if len(toks) < 2:
        return None
    for k, t in enumerate(toks):
        if not t.core:
            return None
        if k < len(toks) - 1 and t.trailing_punct:
            return None
        if k > 0 and t.leading_punct:
            return None
    words = [t.core.lower() for t in toks]
    if words[0] in SPOKEN_SEPARATORS or words[-1] in SPOKEN_SEPARATORS:
        return None
    content = [t for t in toks if t.core.lower() not in SPOKEN_SEPARATORS]
    if len(content) < 2:
        return None
    return "".join(norm(t.core) for t in content)


MAX_SPAN = 6
MIN_COMPOUND_NORM = 5


def compound_sites(text: str, vocab: Vocabulary):
    """Multi-token sites, left to right, longest span first: yields
    (first token index, last token index, start, end, [terms with that norm])
    and skips past each site found. Used by T4 and by T3's multi-token sites."""
    toks = tokens(text)
    i = 0
    while i < len(toks):
        hit = None
        for j in range(min(len(toks), i + MAX_SPAN) - 1, i, -1):
            key = span_key(toks[i:j + 1])
            if key and len(key) >= MIN_COMPOUND_NORM and key in vocab.by_norm:
                hit = (i, j, toks[i].core_start, toks[j].core_end, list(vocab.by_norm[key]))
                break
        if hit:
            yield hit
            i = hit[1] + 1
        else:
            i += 1
