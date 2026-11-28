# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The call brief template (template.py; specs/Voice-Channel.md, "The call brief").

A brief has the spec's sections in order (Situation; Why now, for urgent
calls only; Questions, each with options and a recommendation; Expected
questions, optional, each with a short answer; Facts; Not known). validate() refuses every way a brief can break that; render() writes
it; check_markdown() checks a rendered or hand-edited Markdown document
against the template, which is how check_coverage.py checks the briefs in an
export.

No doubles: the template is pure functions over dataclasses and strings.
"""

import sys
from dataclasses import replace
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import template as tpl  # noqa: E402


def question(rec="A"):
    return tpl.Question("Land vuc-r2 against the pinned revision?",
                        [tpl.Option("A", "Push the sibling commit first."), tpl.Option("B", "Drop the override.")],
                        rec, "Its tests passed against the pinned revision.")


def brief(kind="call_request", why=None):
    return tpl.Brief(title="Landing failure", kind=kind, situation="vuc-r2 failed to land onto agents.",
                     questions=[question()], facts={"repositories": ["agent-harbor vuc-r2 at 9b3f0e1d44"],
                                                    "figures": ["38 minutes queued"]},
                     not_known=["Who asked for the pin."], why_now=why)


WHY = tpl.WhyNow("production_impact", "The API fails 38 % of requests.", "About 100 failed task creations per 10 min.")


def test_call_request_has_the_sections_in_order_and_no_why_now():
    md = tpl.render(brief())
    assert tpl.section_titles(md) == ["Situation", "Questions", "Facts", "Not known"]
    assert "Why now" not in md
    assert tpl.check_markdown(md, "call_request") == []


def test_urgent_call_has_why_now_after_situation():
    md = tpl.render(brief("urgent", WHY))
    assert tpl.section_titles(md) == ["Situation", "Why now", "Questions", "Facts", "Not known"]
    why = tpl.section_body(md, "Why now")
    assert "`production_impact`" in why and "**Cost of waiting:**" in why
    assert tpl.check_markdown(md, "urgent") == []


def test_questions_render_options_and_recommendation():
    md = tpl.render(brief())
    q = tpl.section_body(md, "Questions")
    assert "### 1. Land vuc-r2 against the pinned revision?" in q
    assert "- **A.** Push the sibling commit first." in q and "- **B.** Drop the override." in q
    assert "**Recommendation:** A. Its tests passed" in q


def test_facts_groups_in_spec_order_and_empty_groups_omitted():
    b = replace(brief(), facts={"figures": ["38 minutes"], "repositories": ["agent-harbor"], "links": []})
    facts = tpl.section_body(tpl.render(b), "Facts")
    assert facts.index("### Repositories and branches") < facts.index("### Figures")
    assert "### Links" not in facts


def test_not_known_is_never_empty():
    md = tpl.render(replace(brief(), not_known=[]))
    assert tpl.NOTHING_UNKNOWN in tpl.section_body(md, "Not known")


def test_multiline_items_stay_one_list_item():
    b = replace(brief(), not_known=["first line\n- not a new item"])
    assert "- first line - not a new item" in tpl.render(b)


@pytest.mark.parametrize("b, problem", [
    (brief("urgent"), "has no Why now"),
    (brief("call_request", WHY), "has a Why now"),
    (brief("urgent", replace(WHY, reason="because")), "not in the closed list"),
    (brief("urgent", replace(WHY, cost_of_waiting=" ")), "no cost of waiting"),
    (replace(brief(), questions=[]), "no Questions"),
    (replace(brief(), questions=[question(rec="C")]), "not one of its options"),
    (replace(brief(), questions=[replace(question(), options=[tpl.Option("A", "only")])]), "fewer than 2 options"),
    (replace(brief(), questions=[replace(question(), reason="")]), "no reason"),
    (replace(brief(), situation=""), "no Situation"),
    (replace(brief(), facts={}), "no Facts"),
    (replace(brief(), facts={"gossip": ["x"]}), "unknown fact groups"),
    (replace(brief(), kind="maybe"), "is not one of"),
    (replace(brief(), expected_questions=[tpl.ExpectedQuestion("Which branch?", " ")]), "has no answer"),
])
def test_validate_refuses(b, problem):
    problems = tpl.validate(b)
    assert any(problem in p for p in problems), problems
    with pytest.raises(ValueError):
        tpl.render(b)


def test_every_spec_urgency_reason_is_accepted():
    for reason in tpl.URGENCY_REASONS:
        assert tpl.validate(brief("urgent", replace(WHY, reason=reason))) == []


def test_check_markdown_catches_why_now_on_a_call_request():
    md = tpl.render(brief("urgent", WHY))
    assert any("not the template's" in p for p in tpl.check_markdown(md, "call_request"))


def test_check_markdown_catches_a_missing_why_now_on_an_urgent_call():
    md = tpl.render(brief())
    problems = tpl.check_markdown(md, "urgent")
    assert any("not the template's" in p for p in problems)
    assert any("closed list" in p for p in problems)


def test_check_markdown_catches_missing_and_reordered_sections():
    md = tpl.render(brief())
    no_facts = md.replace("## Facts", "## Details")
    assert any("not the template's" in p for p in tpl.check_markdown(no_facts, "call_request"))
    situation = "## Situation\n\n" + tpl.section_body(md, "Situation") + "\n\n"
    reordered = md.replace(situation, "") + "\n" + situation
    assert any("not the template's" in p for p in tpl.check_markdown(reordered, "call_request"))


def test_check_markdown_catches_a_question_without_options_or_recommendation():
    md = tpl.render(brief())
    stripped = md.replace("- **B.** Drop the override.\n", "").replace("**Recommendation:**", "We suggest:")
    problems = tpl.check_markdown(stripped, "call_request")
    assert any("fewer than 2 options" in p for p in problems)
    assert any("no recommendation" in p for p in problems)


# --------------------------------------------------------------------------
# Expected questions (VUC-C9; the spec's optional section, after Questions)
# --------------------------------------------------------------------------

EXPECTED = [tpl.ExpectedQuestion("How long has the queue waited?", "38 minutes."),
            tpl.ExpectedQuestion("Who asked for the adapter pin?", "Not known. Nobody recorded it.")]


@pytest.mark.parametrize("kind, why", [("call_request", None), ("urgent", WHY)])
def test_expected_questions_follow_questions(kind, why):
    md = tpl.render(replace(brief(kind, why), expected_questions=EXPECTED))
    titles = tpl.section_titles(md)
    assert titles[titles.index("Questions") + 1] == "Expected questions"
    assert titles == list(tpl.sections_for(kind, expected=True))
    assert tpl.expected_questions(md) == [("How long has the queue waited?", "38 minutes."),
                                          ("Who asked for the adapter pin?", "Not known. Nobody recorded it.")]
    assert tpl.check_markdown(md, kind) == []
    assert tpl.check_markdown(md, kind, expected_questions_required=True) == []


def test_without_expected_questions_the_section_is_absent_and_optional():
    md = tpl.render(brief())
    assert "Expected questions" not in md
    assert tpl.check_markdown(md, "call_request") == []
    assert any("not the template's" in p for p in tpl.check_markdown(md, "call_request", True))


def test_check_markdown_refuses_misplaced_or_malformed_expected_questions():
    md = tpl.render(replace(brief(), expected_questions=EXPECTED))
    block = "## Expected questions\n\n" + tpl.section_body(md, "Expected questions") + "\n\n"
    moved = md.replace(block, "") + "\n" + block
    assert any("not the template's" in p for p in tpl.check_markdown(moved, "call_request"))
    broken = md.replace("- **How long has the queue waited?** 38 minutes.", "- How long? 38 minutes.")
    assert any("is not '- **question** answer'" in p for p in tpl.check_markdown(broken, "call_request"))
    assert any("not the template's" in p for p in tpl.check_markdown(md, "call_request", False))
