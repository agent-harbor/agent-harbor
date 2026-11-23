# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Strategy 3, compound term recognition (Voice-Transcription.md § Stage 2,
Correction Strategies; milestone VUC-T4; preregistration.md "T4").

n-gram patterns from the context vocabulary (V_ctx): a run of 2-6
transcript tokens whose cores, joined and normalised (lower case, no
separators; the spoken words dot, slash, underscore, dash and hyphen inside
the run skipped), equal a vocabulary term's normalised form is replaced by
the term as written: "max replay batch" → MAX_REPLAY_BATCH, "copy on write"
→ Copy-on-Write, "Voice Read Back dot md" → Voice-Read-Back.md. Left to
right, longest run first. Several distinct terms with that form (say
capped_item and CappedItem): no correction, since that is strategy 2's
ambiguity.
"""

from __future__ import annotations

from common import CorrectionResult, Edit, Vocabulary, build_result, compound_sites, context_terms

NAME = "t4"
STRATEGY = "compound term recognition (strategy 3)"


class CompoundTermRecognizer:
    """A DomainErrorCorrector for one context group; the n-gram keys are the
    vocabulary's normalised forms, built once in the constructor."""

    def __init__(self, material: list[str]):
        self.vocab = Vocabulary.build(context_terms(material))

    def correct(self, transcript: str) -> CorrectionResult:
        edits = []
        for _i, _j, start, end, terms in compound_sites(transcript, self.vocab):
            if len(set(terms)) == 1:
                edits.append(Edit(start, end, terms[0], 1.0, "vocabulary"))
        return build_result(transcript, edits)


def corrector(material: list[str], workspace: list[str] | None = None) -> CompoundTermRecognizer:
    """The bench's factory (T4 reads no workspace vocabulary)."""
    return CompoundTermRecognizer(material)
