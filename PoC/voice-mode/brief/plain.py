# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The call brief's plain-language layer (the operator's verdict after the
staged call's window 2, 2026-11-26: "both models are using a bit too much
technical jargon ... PR numbers, etc, are meaningless in this context ...
speak in terms of why the decision at hand matters and what it consists
of").

A brief (template.py) may carry, first, an "In plain words" section: the
situation, why the decision matters to the user, what each option of the
first question means for the user, and the recommendation, all without
identifiers. The voice speaks from it; the identifiers stay in the brief's
Facts, for the page, the notes, and the user's own questions.

It lives beside template.py rather than in it because template.py,
../conductor/talker_prompts.py and ../conductor/notes.py are bound by sha256
to VUC-C9's pre-registration (preregistration/c9_nudging.json): this layer
must not change what those runs measured. `with_plain()` inserts the
section into a rendered brief; `check_markdown()` checks a brief with or
without it; `talker_summary()` leads with the plain words.

Standard library only, as template.py.
"""

from __future__ import annotations

import re
from dataclasses import dataclass

import template as tpl

PLAIN = "In plain words"
TALKER_PLAIN_HEADING = "In plain words (speak from this first; give identifiers only when asked):"


@dataclass
class PlainOption:
    label: str  # the option's label in the brief's first question ("A", "B", ...)
    meaning: str  # what choosing it means for the user, in plain words


@dataclass
class Plain:
    """The brief in plain words, for the ear: no identifiers (identifiers_in)."""

    situation: str  # what this is about
    why_it_matters: str  # why the decision matters to the user
    options: list[PlainOption]  # what each option of the first question means
    recommendation: str  # the recommendation and why, in plain words


# What a voice does not read out unless asked: PR and issue numbers, commit
# hashes, file names and paths, task and question ids, configuration keys,
# host names. Times, counts and durations are plain words.
_IDENTIFIER = re.compile(
    r"\b(?:PR|pull request|issue|ticket)\s+#?\d+\b"  # PR 2492, issue #17
    r"|\b[\w.-]+#\d+\b|(?<![\w#])#\d+\b"  # infra#2492, #17
    r"|\b(?=[0-9a-f]*[a-f])(?=[0-9a-f]*\d)[0-9a-f]{7,40}\b"  # dcdab571c7d
    r"|\b[\w.-]+(?:/[\w.-]+)+\b"  # PoC/voice-mode/talker
    r"|\b[\w-]+\.(?:py|sh|md|rs|ts|tsx|js|json|nix|org|toml|ya?ml|txt|service)\b"  # deploy.sh
    r"|\b[A-Z][A-Z0-9]*-[A-Z]*\d+\b"  # HA-Q1, VUC-C9, RLP-AREQ11
    r"|\b[A-Z]{1,4}\d+\b"  # M12, Q59
    r"|\b[a-z][a-z0-9]*_[a-z0-9_]+\b"  # x_text_decoding
    r"|\b[a-z][a-z0-9]*(?:-[a-z][a-z0-9]*)*-\d+\b"  # gpu-server-002, macbook-2009
)


def identifiers_in(text: str) -> list[str]:
    """The identifiers in `text`, each once, in order; empty for plain words."""
    found: list[str] = []
    for m in _IDENTIFIER.finditer(text or ""):
        if m.group(0) not in found:
            found.append(m.group(0))
    return found


def validate(plain: Plain, brief: tpl.Brief) -> list[str]:
    """Every way `plain` fails as the plain layer of `brief`; empty when it is one."""
    problems = []
    if not plain.situation.strip():
        problems.append("the plain words give no situation")
    if not plain.why_it_matters.strip():
        problems.append("the plain words do not say why it matters")
    if not plain.recommendation.strip():
        problems.append("no plain recommendation")
    labels = [o.label for o in brief.questions[0].options] if brief.questions else []
    meant = {o.label for o in plain.options if o.meaning.strip()}
    problems += [f"no plain meaning for option {label}" for label in labels if label not in meant]
    named = identifiers_in(" ".join([plain.situation, plain.why_it_matters, plain.recommendation]
                                    + [o.meaning for o in plain.options]))
    if named:
        problems.append(f"the plain words name identifiers: {', '.join(named)}")
    return problems


def _one_line(text: str) -> str:
    return " ".join(text.split())


def section(plain: Plain) -> str:
    """The "In plain words" section as Markdown."""
    out = [f"## {PLAIN}", "", _one_line(plain.situation), "",
           f"**Why it matters:** {_one_line(plain.why_it_matters)}", "", "**The choice:**", ""]
    out += [f"- **{o.label}.** {_one_line(o.meaning)}" for o in plain.options if o.meaning.strip()]
    out += ["", f"**Recommended:** {_one_line(plain.recommendation)}", ""]
    return "\n".join(out)


def render(brief: tpl.Brief, plain: Plain | None) -> str:
    """The brief's Markdown (template.render) with the plain section first, when there is one.
    Raises ValueError when the brief or its plain layer is invalid."""
    markdown = tpl.render(brief)
    if plain is None:
        return markdown
    problems = validate(plain, brief)
    if problems:
        raise ValueError("not a valid plain layer: " + "; ".join(problems))
    return with_plain(markdown, plain)


def with_plain(markdown: str, plain: Plain) -> str:
    """`markdown` with the plain section inserted before its first section (replacing one already there)."""
    markdown = without_plain(markdown)
    m = re.search(r"^## ", markdown, re.MULTILINE)
    at = m.start() if m else len(markdown)
    return markdown[:at] + section(plain) + "\n" + markdown[at:]


def without_plain(markdown: str) -> str:
    """`markdown` with no plain section: what template.py's checker reads."""
    m = re.search(rf"^## {re.escape(PLAIN)}\s*$", markdown, re.MULTILINE)
    if not m:
        return markdown
    nxt = re.search(r"^## ", markdown[m.end():], re.MULTILINE)
    end = m.end() + nxt.start() if nxt else len(markdown)
    return markdown[:m.start()] + markdown[end:]


def check_markdown(markdown: str, kind: str, expected_questions_required: bool | None = None) -> list[str]:
    """template.check_markdown, accepting the plain section only first and not empty."""
    problems = []
    titles = tpl.section_titles(markdown)
    if PLAIN in titles:
        if titles.index(PLAIN) != 0:
            problems.append(f"the {PLAIN} section is not first")
        elif not tpl.section_body(markdown, PLAIN):
            problems.append(f"the {PLAIN} section is empty")
    return problems + tpl.check_markdown(without_plain(markdown), kind, expected_questions_required)


def plain_text(markdown: str) -> str:
    """The brief's plain section as spoken text (no Markdown); '' without one."""
    body = tpl.section_body(markdown, PLAIN)
    lines = []
    for line in body.splitlines():
        line = line.strip()
        if not line or line == "**The choice:**":
            continue
        line = re.sub(r"^- \*\*([^*]+?)\.\*\* ", r"Option \1 means: ", line)
        lines.append(line.replace("**", ""))
    return "\n".join(lines)


def talker_summary(summary: str, markdown: str) -> str:
    """template.talker_summary, led by the brief's plain words when it has them."""
    text = tpl.talker_summary(summary, without_plain(markdown))
    spoken = plain_text(markdown)
    return f"{TALKER_PLAIN_HEADING}\n{spoken}\n\n{text}" if spoken else text
