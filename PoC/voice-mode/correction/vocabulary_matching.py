# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Strategy 1, vocabulary matching (Voice-Transcription.md § Stage 2,
Correction Strategies; milestone VUC-T2; preregistration.md "T2").

Each single token of the transcript is checked against the context
vocabulary (V_ctx: the identifier-like terms of the surface's material):
exact (case-insensitive, left alone), separator-only difference
(`norm`), Levenshtein 1 (both at least 4 characters) or 2 (both at least
6), and Metaphone. The smallest distance wins; when it is shared by more
than one term the strategy abstains, because disambiguation is strategy 2's
job (context_aware.py). Multi-word terms are strategy 3's
(compound_terms.py).
"""

from __future__ import annotations

from common import (CorrectionResult, Edit, Vocabulary, build_result, context_terms, single_candidates, tokens,
                    vocab_confidence)

NAME = "t2"
STRATEGY = "vocabulary matching (strategy 1)"


class VocabularyMatcher:
    """A DomainErrorCorrector (the spec's interface, synchronous here) for one
    context group: the vocabulary is built once, in the constructor."""

    def __init__(self, material: list[str]):
        self.vocab = Vocabulary.build(context_terms(material))

    def correct(self, transcript: str) -> CorrectionResult:
        edits = []
        for tok in tokens(transcript):
            cands = single_candidates(tok.core, self.vocab)
            if not cands:
                continue
            best = cands[0][0]
            top = [c for c in cands if c[0] == best]
            if len({t for _, t, _ in top}) != 1:
                continue  # ambiguous: strategy 2 decides, not strategy 1
            d, term, source = top[0]
            edits.append(Edit(tok.core_start, tok.core_end, term, vocab_confidence(d, term, source), source))
        return build_result(transcript, edits)


def corrector(material: list[str], workspace: list[str] | None = None) -> VocabularyMatcher:
    """The bench's factory (T2 reads no workspace vocabulary)."""
    return VocabularyMatcher(material)
