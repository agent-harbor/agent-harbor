# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The project's own terms, from its glossary, for the plain words of a call brief.

The operator after window 4b (2026-11-28): "I don't want identifiers and the
like, but terminology from the glossary should be freely used." The plain
words (plain.py) still name no identifier; the glossary's terms are words the
user knows, and the writer is told which of them the brief uses.

A glossary entry is a line that is only a bold term, as specs/Glossary.md
writes them ("**Session Status**"). A qualifier in parentheses is not part of
the term ("**Finished (session status)**" is "Finished"), and an entry marked
"(retired)" is left out.

Standard library only, as template.py.
"""

from __future__ import annotations

import re

_ENTRY = re.compile(r"^\*\*(?P<term>[^*]+)\*\*\s*(?P<after>\([^)]*\))?\s*$")
_QUALIFIER = re.compile(r"\s*\([^)]*\)")


def terms(text: str) -> list[str]:
    """The glossary's terms, each once, in the glossary's order."""
    out: list[str] = []
    for line in text.splitlines():
        m = _ENTRY.match(line.strip())
        if m is None:
            continue
        if "retired" in (m["after"] or "").lower() or "retired" in m["term"].lower():
            continue
        term = _QUALIFIER.sub("", m["term"]).strip()
        if term and term not in out:
            out.append(term)
    return out


def used_in(candidates: list[str], text: str) -> list[str]:
    """The terms of `candidates` that `text` uses, as whole words in any case, in their order."""
    return [t for t in candidates
            if re.search(r"(?<![\w-])" + re.escape(t) + r"(?![\w-])", text, re.IGNORECASE)]
