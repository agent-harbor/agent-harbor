# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R1's read-back after the STT: correction, composition, the two
renders and the spoken text (specs/Voice-Read-Back.md § What Is Read Back,
§ The ReadBack Record; milestone VUC-R1).

    corrector = r1_readback.corrector(material)            # once per surface (screen read), not timed
    result = corrector.correct(transcript)                  # the "correction" stage (T4 only)
    rb = r1_readback.compose(item_id, context, group, result)   # the "compose" stage
    cli = r1_readback.render_cli(rb); page = r1_readback.render_page(rb, template)   # the "render" stage
    r1_readback.spoken_text(rb)                             # what voice-tts speaks

- Correction is T4 alone (correction/compound_terms.py, compound term
  recognition), the only strategy current evidence keeps live (VUC-T4 KEEP;
  T2, T3 and T5 are not in the pipeline). Its vocabulary is the context
  group's material, as T4 was measured; it is built when the surface's
  material is known, before the utterance, so its build is not part of the
  correction stage.
- The read-back is composed as VUC-R3's code composes one: an
  answers.ReadBack (id, corrected text, every Correction with its span in
  the corrected text, the understood action, anchors, destination), so the
  read-back R1 shows is the record R3's answer parser reads.
- The understood action is a fixed sentence per T1 context, because intent
  parsing (VUC-I1) is not in R1's pipeline: a call's decision, one feedback
  item for a waiting session, a task draft.
- render_cli() is the CLI's text: the action, then the corrected text with
  each correction underlined (ANSI SGR 4/24), then the answer hint.
  render_page() fills the fixture page (fixtures/r1-readback.html) with the
  same read-back as HTML, each correction in a <mark> whose title is what was
  heard.
- spoken_text() is the action, then the corrected text. The spec's TTS
  content adaptation (identifiers spelled or pronounced from the vocabulary,
  Voice-Backend-System.md) has no implementation in the prototypes, so the
  text goes to voice-tts as written.

Standard library only, plus correction/ (itself standard library).
"""

from __future__ import annotations

import html
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
CORRECTION = HERE.parent / "correction"
for _p in (HERE, CORRECTION):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

import answers as A  # noqa: E402
import compound_terms  # noqa: E402

PAGE_TEMPLATE = HERE / "fixtures" / "r1-readback.html"
PAGE_SLOT = "<!-- READBACK -->"
UNDERLINE_ON, UNDERLINE_OFF = "\x1b[4m", "\x1b[24m"  # ECMA-48 SGR 4 / 24 (underline on / off)
CLI_HINT = "Say OK, a correction, or cancel (or edit with the keyboard)."

# The understood action and the destination per T1 context (Voice-Read-Back.md
# § The ReadBack Record): fixed, because intent parsing is VUC-I1's, not R1's.
UNDERSTOOD = {
    "call-brief": ("Decision for the {group} call.", "call_decision"),
    "review-page": ("1 feedback item for the session on {group}.", "session_input"),
    "dictation": ("A new task draft in {group}.", "task_draft"),
}


def corrector(material: list[str]) -> compound_terms.CompoundTermRecognizer:
    """T4's corrector for one context group (its n-gram keys built here, once)."""
    return compound_terms.CompoundTermRecognizer(material)


def compose(item_id: str, context: str, group: str, result) -> A.ReadBack:
    """The ReadBack for one utterance from T4's CorrectionResult (correction/common.py)."""
    if context not in UNDERSTOOD:
        raise ValueError(f"unknown context {context!r}")
    template, destination = UNDERSTOOD[context]
    corrections = tuple(
        A.Correction(c.original_text, c.corrected_text, c.confidence, c.source,
                     tuple(c.original_span), tuple(c.corrected_span))
        for c in result.corrections)
    return A.ReadBack(item_id, result.corrected, corrections, template.format(group=group), (), destination)


def _segments(rb: A.ReadBack):
    """The corrected text cut at the corrections' spans: (text, correction or None)."""
    spans = sorted((c.span, c) for c in rb.corrections if c.span is not None)
    out, pos = [], 0
    for (start, end), c in spans:
        if start < pos or end > len(rb.corrected) or start > end:
            raise ValueError(f"{rb.id}: correction span {(start, end)} overlaps or leaves the text")
        if start > pos:
            out.append((rb.corrected[pos:start], None))
        out.append((rb.corrected[start:end], c))
        pos = end
    if pos < len(rb.corrected):
        out.append((rb.corrected[pos:], None))
    return out


def render_cli(rb: A.ReadBack) -> str:
    """The CLI's read-back: the action, the text with every correction underlined, the hint."""
    text = "".join(f"{UNDERLINE_ON}{s}{UNDERLINE_OFF}" if c else s for s, c in _segments(rb))
    return f"Read-back: {rb.understood}\n  {text}\n  {CLI_HINT}\n"


def render_fragment(rb: A.ReadBack) -> str:
    """The read-back as an HTML fragment (every piece of text escaped)."""
    parts = []
    for s, c in _segments(rb):
        if c is None:
            parts.append(html.escape(s))
        else:
            parts.append(f'<mark class="correction" title="heard: {html.escape(c.original_text, quote=True)}">'
                         f"{html.escape(s)}</mark>")
    return (f'<section class="readback" data-id="{html.escape(rb.id, quote=True)}" '
            f'data-destination="{html.escape(rb.destination, quote=True)}">\n'
            f'  <p class="understood">{html.escape(rb.understood)}</p>\n'
            f'  <p class="text">{"".join(parts)}</p>\n'
            f'  <p class="hint">{html.escape(CLI_HINT)}</p>\n</section>')


def render_page(rb: A.ReadBack, template: str) -> str:
    """The fixture page with the read-back in its slot."""
    if template.count(PAGE_SLOT) != 1:
        raise ValueError(f"the page template must hold {PAGE_SLOT} exactly once")
    return template.replace(PAGE_SLOT, render_fragment(rb))


def spoken_text(rb: A.ReadBack) -> str:
    """What voice-tts speaks: the action, then the corrected text."""
    return f"{rb.understood} {rb.corrected}"
