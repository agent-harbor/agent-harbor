# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""What the engine reads out of a written verdict for the hub's verdict review.

specs/Voice-Channel.md § The Prepared Call, "How it ends": the thinking
assistant's verdict states "its confidence that it understood the user (high,
medium or low), citing the turns that support it", and where the user has
delegated the decision the assistant "may record the decision as made". The
WebUI's review (WebUI-PRD.md WCALL-AREQ5) shows the confidence with its turns,
a low one first, and a delegated decision as "Recorded as decided".

The verdict is Markdown with the sections ../brain/brain.py's VERDICT_PROMPT
asks for (Question, Decision, Reasoning, Conditions and follow-ups, Still
open, Confidence). The engine sends, beside its text:

    confidence  {"level": "high"|"medium"|"low", "turns": [n, ...]}, or None when
                the verdict names no level (it is then shown without one)
    delegated   True only when the hub said the user delegated the decision
                (prepare's "delegated") and the verdict records one: a delegated
                call that decided nothing is reviewed as any other

The text stays the record; these fields are read from it, never written into it.
"""

from __future__ import annotations

import re

LEVELS = ("high", "medium", "low")
# A cited range wider than this is kept as its two ends: "turns 3-90000" is a
# typo or a misreading, not ninety thousand citations.
MAX_RANGE = 50

_HEADING = re.compile(r"^\s{0,3}#{1,6}\s")
_LEVEL = re.compile(r"\b(high|medium|low)\b", re.IGNORECASE)
# "turn 3", "turns 3 and 5", "turns 2, 6 and 9", "turns 3-5", "turns 3 to 5".
_CITATION = re.compile(r"\bturns?\s+((?:\d+(?:\s*(?:-|–|to)\s*\d+)?(?:\s*(?:,|;|&|and)\s*)?)+)",
                       re.IGNORECASE)
_NUMBER_OR_RANGE = re.compile(r"(\d+)(?:\s*(?:-|–|to)\s*(\d+))?")
_NO_DECISION = re.compile(r"^[\s*_>`-]*no decision\b", re.IGNORECASE)


def section(text: str, name: str) -> str | None:
    """The body of the verdict's section `name` (any heading level, any case),
    with anything after the name on the heading line; None when there is none."""
    lines = (text or "").splitlines()
    head = re.compile(rf"^\s{{0,3}}#{{1,6}}\s*{re.escape(name)}\b(.*)$", re.IGNORECASE)
    for i, line in enumerate(lines):
        m = head.match(line)
        if m:
            body = [m.group(1)]
            for rest in lines[i + 1:]:
                if _HEADING.match(rest):
                    break
                body.append(rest)
            return "\n".join(body).strip()
    return None


def _turns(body: str) -> list[int]:
    turns: set[int] = set()
    for cited in _CITATION.finditer(body):
        for m in _NUMBER_OR_RANGE.finditer(cited.group(1)):
            a = int(m.group(1))
            b = int(m.group(2)) if m.group(2) else a
            if a <= b <= a + MAX_RANGE:
                turns.update(range(a, b + 1))
            else:
                turns.update((a, b))
    return sorted(turns)


def confidence(text: str) -> dict | None:
    """The Confidence section's level (the first one it names) and the turns it
    cites, sorted and each once; None when it names no level."""
    body = section(text, "confidence")
    if not body:
        return None
    level = _LEVEL.search(body)
    if level is None:
        return None
    return {"level": level.group(1).lower(), "turns": _turns(body)}


def decision_reached(text: str) -> bool:
    """Whether the verdict records a decision: a non-empty Decision section that
    does not say "No decision" (the prompt's words for none)."""
    body = section(text, "decision")
    return bool(body) and _NO_DECISION.match(body) is None


def verdict_fields(text: str, delegated: bool) -> dict:
    """The fields the engine's `verdict` frame carries beside the verdict's text."""
    return {"confidence": confidence(text), "delegated": bool(delegated) and decision_reached(text)}
