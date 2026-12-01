# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The project's own terms, from its glossary (glossary.py; the operator after
window 4b, 2026-11-28: "I don't want identifiers and the like, but terminology
from the glossary should be freely used").

- A glossary entry is a line that is only a bold term (specs/Glossary.md's
  form); a qualifier in parentheses is not part of the term, and a retired
  term is not offered.
- A term counts for a brief only when the brief uses it, as whole words, in
  any case.
- No glossary term is an identifier (plain.py), so plain words may use them.

No doubles: the glossary is parsed from text, and the repository's own
specs/Glossary.md is read as it is.
"""

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import glossary  # noqa: E402
import plain as pl  # noqa: E402

REPO_GLOSSARY = HERE.parents[3] / "specs" / "Glossary.md"

TEXT = """# Glossary

## Execution & Events

**Session Status**

- **Definition**: The persisted lifecycle value.

**Finished (session status)**

- **Definition**: Ended.

**Initiative** (retired)

- **Definition**: The old name.

**Manager Agent**

Some text with **bold inside** a line.
"""


def test_a_glossary_entry_is_a_bold_line_without_its_qualifier_and_retired_terms_are_left_out():
    assert glossary.terms(TEXT) == ["Session Status", "Finished", "Manager Agent"]


def test_only_the_terms_a_brief_uses_count_for_it():
    terms = ["Session Status", "Manager Agent", "Finished"]
    text = "The manager agent is waiting; the session status is unchanged. Unfinished work."
    assert glossary.used_in(terms, text) == ["Session Status", "Manager Agent"]


def test_the_repository_glossary_is_read_and_no_term_of_it_is_an_identifier():
    terms = glossary.terms(REPO_GLOSSARY.read_text())
    assert "Manager Agent" in terms and "Session Status" in terms and "Initiative" not in terms
    assert len(terms) > 50
    assert [t for t in terms if pl.identifiers_in(t)] == []
