# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The call brief template (specs/Voice-Channel.md, "The call brief").

A call brief is a Markdown document with these sections, in this order:

- **Situation**;
- **Why now**, for urgent calls only: the urgency reason (one of the closed
  list in "Urgent Calls -> What counts as urgent") and the cost of waiting;
- **Questions**, each with options and a recommendation;
- **Expected questions** (optional): what the user is likely to ask, each
  with a short answer drawn from the Facts, or "not known". They prepare
  quick answers and do not bound the call (approved 2026-11-23);
- **Facts**: repositories and branches, files, identifiers, figures, links,
  session and task ids;
- **Not known**.

`Brief` holds the content, `validate()` lists what makes it not a brief,
`render()` writes the Markdown, and `check_markdown()` checks a Markdown
document against the template without the `Brief` it came from (the
coverage checker reads briefs back from an export this way).

Standard library only: check_coverage.py imports this module and, like the
latency checkers, runs on a plain python3.
"""

from __future__ import annotations

import re
from dataclasses import dataclass, field

# specs/Voice-Channel.md, "Urgent Calls -> What counts as urgent": the
# Manager must name one reason from this closed list.
URGENCY_REASONS = (
    "irreversible_soon",
    "security_or_secret",
    "production_impact",
    "spend_running",
    "fleet_blocked",
    "deadline_at_risk",
    "asked_to_be_called",
)

KINDS = ("call_request", "urgent")

SITUATION = "Situation"
WHY_NOW = "Why now"
QUESTIONS = "Questions"
EXPECTED = "Expected questions"
FACTS = "Facts"
NOT_KNOWN = "Not known"
SECTIONS_CALL_REQUEST = (SITUATION, QUESTIONS, FACTS, NOT_KNOWN)
SECTIONS_URGENT = (SITUATION, WHY_NOW, QUESTIONS, FACTS, NOT_KNOWN)
# The answer an expected question gets when the brief does not know it
# (the spec: "a short answer drawn from the Facts, or 'not known'").
NOT_KNOWN_ANSWER = "Not known."

# The Facts section's groups, in the spec's order, with their headings.
FACT_GROUPS = (
    ("repositories", "Repositories and branches"),
    ("sessions", "Sessions and tasks"),
    ("files", "Files"),
    ("identifiers", "Identifiers"),
    ("figures", "Figures"),
    ("links", "Links"),
    ("other", "Other facts"),
)

NOTHING_UNKNOWN = "Nothing recorded as unknown."


def sections_for(kind: str, expected: bool = False) -> tuple[str, ...]:
    """The section headings a brief of this kind has, in order; with
    `expected`, Expected questions follows Questions (the spec's order)."""
    base = SECTIONS_URGENT if kind == "urgent" else SECTIONS_CALL_REQUEST
    if not expected:
        return base
    at = base.index(QUESTIONS) + 1
    return base[:at] + (EXPECTED,) + base[at:]


@dataclass
class Option:
    label: str  # "A", "B", ...
    description: str


@dataclass
class Question:
    question: str
    options: list[Option]
    recommendation: str  # the label of the recommended option
    reason: str  # why that option


@dataclass
class ExpectedQuestion:
    question: str  # what the user is likely to ask
    answer: str  # a short answer from the Facts, or NOT_KNOWN_ANSWER with what the brief says


@dataclass
class WhyNow:
    reason: str  # one of URGENCY_REASONS
    text: str  # the urgency in a sentence or two
    cost_of_waiting: str


@dataclass
class Brief:
    title: str
    kind: str  # one of KINDS
    situation: str
    questions: list[Question]
    facts: dict[str, list[str]] = field(default_factory=dict)  # FACT_GROUPS keys -> items
    not_known: list[str] = field(default_factory=list)
    why_now: WhyNow | None = None
    # Optional: an empty list renders no Expected questions section.
    expected_questions: list[ExpectedQuestion] = field(default_factory=list)


def validate(brief: Brief) -> list[str]:
    """Every way `brief` breaks the template; empty when it is a brief."""
    problems = []
    if brief.kind not in KINDS:
        problems.append(f"kind {brief.kind!r} is not one of {', '.join(KINDS)}")
    if not brief.title.strip():
        problems.append("no title")
    if not brief.situation.strip():
        problems.append("no Situation")
    if brief.kind == "urgent":
        if brief.why_now is None:
            problems.append("an urgent call's brief has no Why now")
        else:
            if brief.why_now.reason not in URGENCY_REASONS:
                problems.append(f"urgency reason {brief.why_now.reason!r} is not in the closed list")
            if not brief.why_now.text.strip():
                problems.append("Why now gives no urgency")
            if not brief.why_now.cost_of_waiting.strip():
                problems.append("Why now gives no cost of waiting")
    elif brief.why_now is not None:
        problems.append("a call request's brief has a Why now (urgent calls only)")
    if not brief.questions:
        problems.append("no Questions")
    for n, q in enumerate(brief.questions, 1):
        if not q.question.strip():
            problems.append(f"question {n} is empty")
        labels = [o.label for o in q.options]
        if len(q.options) < 2:
            problems.append(f"question {n} has fewer than 2 options")
        if len(set(labels)) != len(labels):
            problems.append(f"question {n} repeats an option label")
        if q.recommendation not in labels:
            problems.append(f"question {n} recommends {q.recommendation!r}, which is not one of its options")
        if not q.reason.strip():
            problems.append(f"question {n} gives no reason for its recommendation")
    for n, e in enumerate(brief.expected_questions, 1):
        if not e.question.strip():
            problems.append(f"expected question {n} is empty")
        if not e.answer.strip():
            problems.append(f"expected question {n} has no answer")
    unknown_groups = set(brief.facts) - {key for key, _ in FACT_GROUPS}
    if unknown_groups:
        problems.append(f"unknown fact groups: {', '.join(sorted(unknown_groups))}")
    if not any(items for items in brief.facts.values()):
        problems.append("no Facts")
    return problems


def _one_line(text: str) -> str:
    """Collapse whitespace so an item stays one Markdown list item."""
    return " ".join(text.split())


def render(brief: Brief) -> str:
    """The brief as Markdown. Raises ValueError when `validate` finds problems."""
    problems = validate(brief)
    if problems:
        raise ValueError("not a valid brief: " + "; ".join(problems))
    kind = (f"Urgent call (reason: `{brief.why_now.reason}`)" if brief.kind == "urgent" and brief.why_now
            else "Call request")
    out = [f"# Call brief: {_one_line(brief.title)}", "", f"_{kind}_", "", f"## {SITUATION}", "",
           brief.situation.strip(), ""]
    if brief.kind == "urgent" and brief.why_now:
        out += [f"## {WHY_NOW}", "", f"**Reason:** `{brief.why_now.reason}`. {_one_line(brief.why_now.text)}", "",
                f"**Cost of waiting:** {_one_line(brief.why_now.cost_of_waiting)}", ""]
    out += [f"## {QUESTIONS}", ""]
    for n, q in enumerate(brief.questions, 1):
        out += [f"### {n}. {_one_line(q.question)}", "", "Options:", ""]
        out += [f"- **{o.label}.** {_one_line(o.description)}" for o in q.options]
        out += ["", f"**Recommendation:** {q.recommendation}. {_one_line(q.reason)}", ""]
    expected = [e for e in brief.expected_questions if e.question.strip()]
    if expected:
        out += [f"## {EXPECTED}", ""]
        out += [f"- **{_one_line(e.question)}** {_one_line(e.answer)}" for e in expected]
        out += [""]
    out += [f"## {FACTS}", ""]
    for key, heading in FACT_GROUPS:
        items = [i for i in brief.facts.get(key, []) if i.strip()]
        if items:
            out += [f"### {heading}", ""] + [f"- {_one_line(i)}" for i in items] + [""]
    out += [f"## {NOT_KNOWN}", ""]
    unknown = [i for i in brief.not_known if i.strip()]
    out += [f"- {_one_line(i)}" for i in unknown] if unknown else [f"- {NOTHING_UNKNOWN}"]
    return "\n".join(out) + "\n"


_H2 = re.compile(r"^## (.+?)\s*$", re.MULTILINE)
_H3 = re.compile(r"^### (.+?)\s*$", re.MULTILINE)


def section_titles(markdown: str) -> list[str]:
    """The level-2 headings of a Markdown document, in order."""
    return _H2.findall(markdown)


def section_body(markdown: str, title: str) -> str:
    """The text under the level-2 heading `title`, up to the next one; '' if absent."""
    match = re.search(rf"^## {re.escape(title)}\s*$", markdown, re.MULTILINE)
    if not match:
        return ""
    nxt = _H2.search(markdown, match.end())
    return markdown[match.end():nxt.start() if nxt else len(markdown)].strip()


_EXPECTED_ITEM = re.compile(r"^- \*\*(.+?)\*\* (.+)$", re.MULTILINE)


def expected_questions(markdown: str) -> list[tuple[str, str]]:
    """The (question, answer) pairs of a brief's Expected questions section."""
    return _EXPECTED_ITEM.findall(section_body(markdown, EXPECTED))


# The heading of the talker summary's Expected-questions appendix (C9-4).
TALKER_EXPECTED_HEADING = "Expected questions, with their answers:"


def talker_summary(summary: str, markdown: str) -> str:
    """The talker summary with the brief's Expected questions appended.

    specs/Voice-Channel.md, the delegation item (C9-4, approved 2026-11-24 by
    Zahary Karadjov): "The live responder's prompt carries the brief's
    Expected questions with their answers, within the talker summary's 4000
    tokens." The written summary may paraphrase some of them; the appendix
    carries every one verbatim, so what the talker may answer from an
    Expected question is exactly what the brief prepared. It is plain text,
    one question and its answer per line, because the summary is spoken
    context (no Markdown). A brief without Expected questions leaves the
    summary unchanged."""
    pairs = expected_questions(markdown)
    text = summary.strip()
    if not pairs:
        return text
    lines = [f"{_one_line(q)} {_one_line(a)}" for q, a in pairs]
    return text + "\n\n" + TALKER_EXPECTED_HEADING + "\n" + "\n".join(lines)


def check_markdown(markdown: str, kind: str, expected_questions_required: bool | None = None) -> list[str]:
    """Every way a brief's Markdown breaks the template for a call of `kind`.

    Checks the section headings (exactly the template's, in order: Why now
    present for an urgent call and absent otherwise; Expected questions, if
    present, right after Questions), a non-empty Situation, at least one
    question with options and a recommendation, and a Why now that names a
    reason from the closed list. Expected questions is optional (None);
    True requires it, with at least one question and answer, and False
    refuses it (a brief written before the section existed).
    """
    problems = []
    found = section_titles(markdown)
    has_expected = EXPECTED in found if expected_questions_required is None else expected_questions_required
    expected = list(sections_for(kind, has_expected))
    if found != expected:
        problems.append(f"sections {found} are not the template's {expected}")
    if has_expected and EXPECTED in found:
        body = section_body(markdown, EXPECTED)
        items = [ln for ln in body.splitlines() if ln.strip()]
        if not items:
            problems.append("the Expected questions section is empty")
        for ln in items:
            if not _EXPECTED_ITEM.fullmatch(ln):
                problems.append(f"expected question line {ln[:60]!r} is not '- **question** answer'")
    if not section_body(markdown, SITUATION):
        problems.append("the Situation section is empty")
    questions = section_body(markdown, QUESTIONS)
    asked = _H3.findall(questions)
    if not asked:
        problems.append("the Questions section has no question")
    for block in re.split(r"^### ", questions, flags=re.MULTILINE)[1:]:
        title = block.splitlines()[0]
        if len(re.findall(r"^- \*\*[^*]+\.\*\* ", block, re.MULTILINE)) < 2:
            problems.append(f"question {title!r} has fewer than 2 options")
        if "**Recommendation:**" not in block:
            problems.append(f"question {title!r} has no recommendation")
    if kind == "urgent":
        why = section_body(markdown, WHY_NOW)
        reason = re.search(r"\*\*Reason:\*\* `([a-z_]+)`", why)
        if not reason or reason.group(1) not in URGENCY_REASONS:
            problems.append("Why now names no reason from the closed list")
        if "**Cost of waiting:**" not in why:
            problems.append("Why now gives no cost of waiting")
    if not section_body(markdown, FACTS):
        problems.append("the Facts section is empty")
    if not section_body(markdown, NOT_KNOWN):
        problems.append("the Not known section is empty")
    return problems
