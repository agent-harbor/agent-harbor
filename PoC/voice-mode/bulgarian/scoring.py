# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian fixture's scoring (preregistration.md § Metrics).

Per utterance, from its reference and one transcript:

- `cer`: character edits over the normalised strings, divided by the
  normalised reference's length (spaces count, single). The normaliser is
  the research's (§ 6): lower-case, fold ё → е and ѝ → и, every character
  that is not a letter or a digit becomes a space, runs of spaces collapse.
- `wer`: word edits over the normalised words.
- identifiers: each reference identifier (canonical Latin form) is a hit
  when a transcript token equals it, case-insensitively, after the token's
  edge punctuation and a Bulgarian ending are removed ("MAX_REPLAY_BATCH-а",
  "agents-а", "agentsа" and "agents-a" all give the stem; the token
  itself also counts). A miss is classified by the
  transcript token aligned to the identifier's reference token (word-level
  Levenshtein alignment over edge-stripped tokens): `cyrillic` when it holds
  any Cyrillic letter, `latin` otherwise, `missing` when the identifier was
  deleted.
- inflected words: an English word with a Bulgarian ending ("merge-ни") is
  recovered when a transcript token starts with its Latin stem.

Corpus figures are pooled (sum of edits over sum of reference lengths), and
their 95 % intervals are percentile bootstraps over utterances
(../latency/stt_prompt_bench.bootstrap_ci, imported, not copied), with
SEED and DRAWS below.

Standard library only.
"""

from __future__ import annotations

import re
import sys
import unicodedata
from pathlib import Path

HERE = Path(__file__).resolve().parent
LATENCY = HERE.parent / "latency"
if str(LATENCY) not in sys.path:
    sys.path.insert(0, str(LATENCY))

import stt_prompt_bench as proto  # noqa: E402

SEED = 20261126
DRAWS = 10000
# T1's edge punctuation plus the Bulgarian quotation marks and dashes.
PUNCT = proto.PUNCT + "„“”«»–—…"
CYRILLIC = re.compile(r"[\u0400-\u04ff]")  # the Unicode Cyrillic block
LATIN = re.compile(r"[a-z]", re.I)
# A Bulgarian ending after a Latin stem: hyphenated ("-а", "-ът", "-ни") or attached.
ENDING = re.compile(r"(?:-[\u0400-\u04ff]+|(?<=[a-z0-9_./])[\u0400-\u04ff]+)$", re.I)
# The same endings written in Latin letters after a hyphen (a development
# call on 2026-11-26 gave "VoiceToker-a"): the fixture's article and verb
# endings, transliterated. Hyphenated only, and the token itself also
# counts (forms()), so no canonical form can be cut into a false miss.
LATIN_ENDING = re.compile(r"-(?:a|ya|ia|at|ut|ta|to|te|ni|na|ne|yat|iat)$", re.I)


def normalize(s: str) -> str:
    """The research's normaliser (§ 6), the one CER and WER use."""
    s = unicodedata.normalize("NFC", s).lower().replace("ё", "е").replace("ѝ", "и")
    s = "".join(c if c.isalnum() else " " for c in s)
    return " ".join(s.split())


def lev(a, b) -> int:
    """Levenshtein distance over two sequences (characters or words)."""
    d = list(range(len(b) + 1))
    for i in range(1, len(a) + 1):
        prev, d[0] = d[0], i
        for j in range(1, len(b) + 1):
            cur = min(d[j] + 1, d[j - 1] + 1, prev + (a[i - 1] != b[j - 1]))
            prev, d[j] = d[j], cur
    return d[len(b)]


def align(ref: list[str], hyp: list[str]) -> list[int | None]:
    """For each reference token, the index of the hypothesis token a minimal
    Levenshtein alignment matches or substitutes it with, or None when it is
    deleted. Ties prefer a match/substitution, then a deletion."""
    n, m = len(ref), len(hyp)
    d = [[0] * (m + 1) for _ in range(n + 1)]
    for i in range(n + 1):
        d[i][0] = i
    for j in range(m + 1):
        d[0][j] = j
    for i in range(1, n + 1):
        for j in range(1, m + 1):
            d[i][j] = min(d[i - 1][j] + 1, d[i][j - 1] + 1, d[i - 1][j - 1] + (ref[i - 1] != hyp[j - 1]))
    out: list[int | None] = [None] * n
    i, j = n, m
    while i > 0:
        if j > 0 and d[i][j] == d[i - 1][j - 1] + (ref[i - 1] != hyp[j - 1]):
            out[i - 1] = j - 1
            i, j = i - 1, j - 1
        elif d[i][j] == d[i - 1][j] + 1:
            i -= 1
        else:
            j -= 1
    return out


def raw_tokens(s: str) -> list[str]:
    """Whitespace tokens, edge punctuation stripped, lower-cased (T1's tokens_exact, with PUNCT above)."""
    out = []
    for t in unicodedata.normalize("NFC", s).split():
        t = t.strip(PUNCT)
        if t:
            out.append(t.lower())
    return out


def stem(token: str) -> str:
    """A token without a Bulgarian ending (Cyrillic, or hyphenated Latin) after a Latin stem."""
    if LATIN.search(token):
        return LATIN_ENDING.sub("", ENDING.sub("", token))
    return token


def forms(token: str) -> set[str]:
    """The forms in which a token may equal an identifier: itself and its stem."""
    return {token, stem(token)}


def identifier_outcomes(ref: str, hyp: str, identifiers: list[str]) -> list[dict]:
    """One outcome per reference identifier: hit, cyrillic, latin or missing."""
    rt, ht = raw_tokens(ref), raw_tokens(hyp)
    hyp_stems = {f for t in ht for f in forms(t)}
    al = align(rt, ht)
    used: set[int] = set()
    out = []
    for ident in identifiers:
        canon = ident.lower()
        pos = next((k for k, t in enumerate(rt) if k not in used and canon in forms(t)), None)
        if pos is None:
            raise ValueError(f"identifier {ident!r} is not a token of the reference {ref!r}")
        used.add(pos)
        if canon in hyp_stems:
            kind, got = "hit", canon
        elif al[pos] is None:
            kind, got = "missing", None
        else:
            got = ht[al[pos]]
            kind = "cyrillic" if CYRILLIC.search(got) else "latin"
        out.append({"identifier": ident, "outcome": kind, "aligned": got})
    return out


def inflected_hits(hyp: str, inflected: list[str]) -> list[bool]:
    ht = raw_tokens(hyp)
    out = []
    for w in inflected:
        st = w.rsplit("-", 1)[0].lower()
        out.append(any(t.startswith(st) for t in ht))
    return out


def score(item: dict, hyp: str) -> dict:
    """One utterance's figures (the item is a fixture item: ref, identifiers, inflected)."""
    rn, hn = normalize(item["ref"]), normalize(hyp)
    ids = identifier_outcomes(item["ref"], hyp, item.get("identifiers") or [])
    infl = inflected_hits(hyp, item.get("inflected") or [])
    return {"ref_chars": len(rn), "char_edits": lev(rn, hn), "ref_words": len(rn.split()),
            "word_edits": lev(rn.split(), hn.split()), "ids": len(ids),
            "ids_hit": sum(1 for x in ids if x["outcome"] == "hit"),
            "ids_cyrillic": sum(1 for x in ids if x["outcome"] == "cyrillic"),
            "ids_latin_miss": sum(1 for x in ids if x["outcome"] == "latin"),
            "ids_missing": sum(1 for x in ids if x["outcome"] == "missing"),
            "inflected": len(infl), "inflected_hit": sum(infl), "id_outcomes": ids}


def ratio(scores: list[dict], num: str, den: str, idx=None) -> float | None:
    idx = range(len(scores)) if idx is None else idx
    d = sum(scores[i][den] for i in idx)
    return sum(scores[i][num] for i in idx) / d if d else None


def ci(scores: list[dict], num: str, den: str, draws: int = DRAWS, seed: int = SEED) -> list[float] | None:
    if not scores or not sum(s[den] for s in scores):
        return None
    return proto.bootstrap_ci(len(scores), lambda idx: ratio(scores, num, den, idx) or 0.0, draws, seed)


def paired_ci(a: list[dict], b: list[dict], num: str, den: str, draws: int = DRAWS, seed: int = SEED) -> list[float]:
    """95 % bootstrap interval of ratio(a) − ratio(b) over the same utterances."""
    return proto.bootstrap_ci(len(a), lambda idx: (ratio(a, num, den, idx) or 0.0) - (ratio(b, num, den, idx) or 0.0),
                              draws, seed)


# (name, numerator, denominator): the figures summarize() reports per set.
METRICS = (("cer", "char_edits", "ref_chars"), ("wer", "word_edits", "ref_words"),
           ("identifier_recall", "ids_hit", "ids"), ("identifier_cyrillic_share", "ids_cyrillic", "ids"),
           ("inflected_stem_recall", "inflected_hit", "inflected"))


def summarize(scores: list[dict], draws: int = DRAWS) -> dict:
    """Pooled figures with 95 % intervals over a list of utterance scores."""
    out: dict = {"utterances": len(scores)}
    for name, num, den in METRICS:
        v = ratio(scores, num, den)
        if v is None:
            continue
        out[name] = round(v, 4)
        out[f"{name}_ci95"] = ci(scores, num, den, draws)
    out["identifiers"] = sum(s["ids"] for s in scores)
    out["id_outcomes"] = {k: sum(s[f"ids_{k}"] for s in scores) for k in ("hit", "cyrillic", "latin_miss", "missing")}
    return out


def pct(vals: list[float], q: float) -> float | None:
    """Linear-interpolated percentile (q in [0, 1])."""
    if not vals:
        return None
    v = sorted(vals)
    k = (len(v) - 1) * q
    lo = int(k)
    hi = min(lo + 1, len(v) - 1)
    return round(v[lo] + (v[hi] - v[lo]) * (k - lo), 4)
