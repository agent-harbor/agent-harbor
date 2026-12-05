# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""verdict_fields.py: the verdict's confidence and whether it records a
delegated decision, read from the verdict the thinking assistant wrote
(specs/Voice-Channel.md § The Prepared Call, "How it ends"; the sections are
the ones ../brain/brain.py's VERDICT_PROMPT asks for). The engine sends them
in its `verdict` frame for the hub's verdict review (WebUI-PRD.md
WCALL-AREQ5: "the assistant's confidence with the turns it cites", and
"Recorded as decided" for a delegated decision).

Pure functions on strings; no doubles.
"""

import pytest

from verdict_fields import confidence, decision_reached, verdict_fields


def verdict(decision="Wait for the vendor's fix, option B.", conf="High: the user said so at turns 3 and 5."):
    return ("# Verdict\n\n## Question\nShip now or wait?\n\n"
            f"## Decision\n{decision}\n\n## Reasoning\nThe risk.\n\n"
            "## Conditions and follow-ups\nNone.\n\n## Still open\nNothing.\n\n"
            f"## Confidence\n{conf}\n")


# -- confidence ------------------------------------------------------------------

@pytest.mark.parametrize("conf, expected", [
    ("High: the user said so at turns 3 and 5.", {"level": "high", "turns": [3, 5]}),
    ("**Medium** (turn 4; turn 7 hedged)", {"level": "medium", "turns": [4, 7]}),
    ("low - turns 2, 6, 6 and 9 conflict", {"level": "low", "turns": [2, 6, 9]}),
    ("High. Turns 3-5 settle it.", {"level": "high", "turns": [3, 4, 5]}),
    ("High, from turns 3 to 5 and turn 8.", {"level": "high", "turns": [3, 4, 5, 8]}),
    ("Medium; no turn is decisive.", {"level": "medium", "turns": []}),
])
def test_the_confidence_is_its_level_and_the_turns_it_cites(conf, expected):
    assert confidence(verdict(conf=conf)) == expected


def test_the_level_is_the_first_one_named():
    """'High, not low' is high: the assistant states its level first."""
    assert confidence(verdict(conf="High, not low: turn 3."))["level"] == "high"


@pytest.mark.parametrize("text", [
    "# Verdict\n\n## Decision\nB.\n",  # no Confidence section
    verdict(conf="Fairly sure, turn 3."),  # no level named
    verdict(conf=""),
    "",
])
def test_a_verdict_without_a_stated_level_has_no_confidence(text):
    assert confidence(text) is None


def test_numbers_outside_the_confidence_section_are_not_turns():
    text = verdict(conf="High (turn 2).").replace("The risk.", "The risk, raised at turn 9.")
    assert confidence(text) == {"level": "high", "turns": [2]}


def test_an_absurd_range_is_not_expanded():
    assert confidence(verdict(conf="Low, turns 3-90000."))["turns"] == [3, 90000]


def test_the_section_heading_may_vary_in_level_and_case():
    text = "# Verdict\n\n### confidence\nMEDIUM — turn 6\n\n## Next\nturn 99\n"
    assert confidence(text) == {"level": "medium", "turns": [6]}


# -- the decision ------------------------------------------------------------------

@pytest.mark.parametrize("decision, reached", [
    ("Wait for the vendor's fix, option B.", True),
    ("No decision: the user wants to ask the team first.", False),
    ("**No decision** - the call was cut off.", False),
    ("no decision.", False),
    ("", False),
])
def test_a_decision_is_reached_unless_the_verdict_says_no_decision(decision, reached):
    assert decision_reached(verdict(decision=decision)) is reached


def test_a_verdict_without_a_decision_section_reaches_none():
    assert decision_reached("# Verdict\n\nWait.\n") is False


# -- the frame's fields ------------------------------------------------------------------

def test_a_delegated_call_whose_verdict_decides_is_recorded_as_decided():
    assert verdict_fields(verdict(), delegated=True) == {
        "confidence": {"level": "high", "turns": [3, 5]}, "delegated": True}


def test_a_delegated_call_that_decided_nothing_is_for_the_user_to_review():
    """Nothing was decided, so nothing is recorded as decided: the verdict is reviewed as usual."""
    assert verdict_fields(verdict(decision="No decision."), delegated=True)["delegated"] is False


def test_a_call_not_delegated_is_never_recorded_as_decided():
    assert verdict_fields(verdict(), delegated=False)["delegated"] is False
