# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Strategy 2, context-aware correction (Voice-Transcription.md § Stage 2,
Correction Strategies; milestone VUC-T3; preregistration.md "T3").

"When vocabulary matching is ambiguous, the corrector uses the Semantic
Index to disambiguate." Measured alone, this strategy corrects only the
ambiguous sites: places where vocabulary matching over the context and
workspace vocabularies (V_ctx ∪ V_ws) finds two or more distinct candidate
terms. Unambiguous sites are left to strategies 1 and 3.

The Semantic Index does not exist in the PoC. The index here is the context
group's material lines (the brief, the screen's OCR lines, the workspace
vocabulary lines), scored with BM25 (Robertson and Zaragoza, "The
Probabilistic Relevance Framework: BM25 and Beyond", 2009; k1 1.2, b 0.75).
A candidate's context score is the best BM25 score of the transcript's other
words against a material line containing the candidate; the highest wins,
then the smaller match distance, else no correction.

Sites: multi-token runs first (compound_sites over V_ctx ∪ V_ws: every term
with the run's normalised form is a candidate), then single tokens not
covered (single_candidates over V_ctx ∪ V_ws: the candidates within one of
the smallest distance).
"""

from __future__ import annotations

import math
from collections import Counter

from common import (CorrectionResult, Edit, Vocabulary, build_result, compound_sites, context_terms,
                    single_candidates, tokens, tokens_words, workspace_terms)

NAME = "t3"
STRATEGY = "context-aware correction (strategy 2)"
K1 = 1.2
B = 0.75


class Bm25:
    """BM25 over a context group's material lines."""

    def __init__(self, lines: list[str]):
        self.lines = list(lines)
        self.docs = [Counter(tokens_words(line)) for line in self.lines]
        self.lens = [sum(d.values()) for d in self.docs]
        self.avgdl = (sum(self.lens) / len(self.lens)) if self.lens else 0.0
        df: Counter = Counter()
        for d in self.docs:
            df.update(d.keys())
        n = len(self.docs)
        self.idf = {w: math.log(1 + (n - f + 0.5) / (f + 0.5)) for w, f in df.items()}

    def score(self, query: list[str], i: int) -> float:
        d, dl = self.docs[i], self.lens[i]
        s = 0.0
        for w in query:
            f = d.get(w, 0)
            if f:
                s += self.idf[w] * f * (K1 + 1) / (f + K1 * (1 - B + B * dl / (self.avgdl or 1)))
        return s


class ContextAwareCorrector:
    """A DomainErrorCorrector for one context group: V_ctx ∪ V_ws and the
    BM25 index of the material are built once, in the constructor."""

    def __init__(self, material: list[str], workspace: list[str]):
        self.vocab = Vocabulary.build(context_terms(material) + list(workspace))
        self.index = Bm25(material)
        self.lower_lines = [line.lower() for line in material]

    def context_score(self, term: str, query: list[str]) -> float:
        tl = term.lower()
        return max((self.index.score(query, i) for i, line in enumerate(self.lower_lines) if tl in line), default=0.0)

    def choose(self, cands: list[tuple[int, str, str]], query: list[str]) -> tuple[int, str, str, float] | None:
        """The winner among a site's candidates (distance, term, source), or
        None on a tie that context and distance cannot break."""
        scored = [(self.context_score(t, query), d, t, s) for d, t, s in cands]
        top = max(c for c, _, _, _ in scored)
        best = [x for x in scored if x[0] == top]
        dmin = min(d for _, d, _, _ in best)
        best = [x for x in best if x[1] == dmin]
        if len({t for _, _, t, _ in best}) != 1:
            return None
        total = sum(c for c, _, _, _ in scored)
        c, d, t, s = best[0]
        return d, t, s, (c / total if total > 0 else 0.5)

    def correct(self, transcript: str) -> CorrectionResult:
        toks = tokens(transcript)
        edits, covered = [], set()

        def query_without(lo: int, hi: int) -> list[str]:
            return tokens_words(" ".join(t.core for k, t in enumerate(toks) if not lo <= k <= hi))

        for i, j, start, end, terms in compound_sites(transcript, self.vocab):
            covered.update(range(i, j + 1))
            distinct = list(dict.fromkeys(terms))
            if len(distinct) < 2:
                continue
            won = self.choose([(0, t, "vocabulary") for t in distinct], query_without(i, j))
            if won:
                edits.append(Edit(start, end, won[1], won[3], won[2]))
        for k, tok in enumerate(toks):
            if k in covered:
                continue
            cands = single_candidates(tok.core, self.vocab)
            if not cands:
                continue
            near = [c for c in cands if c[0] <= cands[0][0] + 1]
            if len({t for _, t, _ in near}) < 2:
                continue  # unambiguous: strategy 1's
            won = self.choose(near, query_without(k, k))
            if won:
                edits.append(Edit(tok.core_start, tok.core_end, won[1], won[3], won[2]))
        return build_result(transcript, edits)


def corrector(material: list[str], workspace: list[str] | None = None) -> ContextAwareCorrector:
    """The bench's factory: T3 reads the workspace vocabulary (V_ws)."""
    return ContextAwareCorrector(material, workspace_terms() if workspace is None else workspace)
