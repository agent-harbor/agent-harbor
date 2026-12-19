# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""verdict_review.py: the engine's side of the verdict review in a call (VCP-M1j).

- specs/Voice-Channel.md § The Inbox Voice Mode, "The verdict, by surface" and
  "Moving between items" (approved 2026-11-30 by ZK, call-surfaces q4);
- specs/Voice-Read-Back.md § What Is Read Back, "A call's verdict";
- the operator's two answers of 2026-12-12: "back" to a confirmed verdict
  reopens it, and a delegated verdict is read back once as "Recorded: …".

Pure functions and a ledger with an injected clock; no doubles.
"""

import re

import pytest

from verdict_review import (
    AUTO_ADVANCE_SECS,
    UNDO_SECS,
    ReviewSettings,
    VerdictLedger,
    parse_inbox_command,
    parse_verdict_answer,
    read_back_text,
)

VERDICT = ("# Verdict\n\n## Question\nShip the recorder switch now or wait for compiler ticks?\n\n"
           "## Decision\nWait for compiler ticks, option B. The switch moves to next week.\n\n"
           "## Reasoning\nThe risk.\n\n"
           "## Conditions and follow-ups\n- Tell the release owner today.\n- Re-check the branch count.\n\n"
           "## Still open\n- Who builds the ticks.\n\n"
           "## Confidence\nHigh: turns 3 and 5.\n")


# -- the settings prepare carries --------------------------------------------------

def test_without_review_the_engine_behaves_as_before():
    s = ReviewSettings.from_prepare(None)
    assert (s.verdict_review, s.read_back, s.advance) == ("at_end", False, "command")


def test_prepare_sets_each_review_setting():
    s = ReviewSettings.from_prepare({"verdict_review": "per_item", "read_back": True, "advance": "both"})
    assert (s.verdict_review, s.read_back, s.advance) == ("per_item", True, "both")


@pytest.mark.parametrize("raw, says", [
    ("yes", "review must be an object"),
    ({"verdict_review": "now"}, "review.verdict_review must be one of per_item, at_end"),
    ({"read_back": "yes"}, "review.read_back must be true or false"),
    ({"advance": "fast"}, "review.advance must be one of auto, command, both"),
])
def test_a_bad_review_setting_is_refused(raw, says):
    with pytest.raises(ValueError, match=says):
        ReviewSettings.from_prepare(raw)


# -- the read-back's words --------------------------------------------------------

def test_the_read_back_is_the_question_the_decision_each_condition_and_open_item_then_the_choice():
    text = read_back_text(VERDICT, confidence={"level": "high", "turns": [3, 5]}, delegated=False)
    assert text == ("On ship the recorder switch now or wait for compiler ticks: "
                    "Wait for compiler ticks, option B. "
                    "Tell the release owner today. Re-check the branch count. "
                    "Still open: who builds the ticks. "
                    "Confirm, change, or discard?")


def test_a_low_confidence_is_said_first():
    text = read_back_text(VERDICT, confidence={"level": "low", "turns": []}, delegated=False)
    assert text.startswith("I'm not sure I understood this one. On ship the recorder")


def test_a_delegated_verdict_is_read_back_as_recorded_with_no_question():
    text = read_back_text(VERDICT, confidence=None, delegated=True)
    assert text.startswith("Recorded: Wait for compiler ticks, option B.")
    assert "Confirm" not in text and text.endswith("Say undo to take it back.")


def test_a_reopened_items_new_verdict_is_read_back_as_a_change_to_the_confirmed_one():
    """Voice-Channel.md § Moving between items (approved 2026-12-12 by ZK): after "back", the
    new verdict is reviewed as a change to the confirmed one."""
    text = read_back_text(VERDICT.replace("Wait for compiler ticks, option B.", "Ship now, option A."),
                          confidence=None, delegated=False, revision=True)
    assert text == "Change the decision to ship now, option A?"


def test_a_revision_with_a_low_confidence_says_so_first():
    """Voice-Read-Back.md: "A low confidence is said first" (fleet-review-2, low 5)."""
    text = read_back_text(VERDICT.replace("Wait for compiler ticks, option B.", "Ship now, option A."),
                          confidence={"level": "low", "turns": []}, delegated=False, revision=True)
    assert text == "I'm not sure I understood this one. Change the decision to ship now, option A?"


def test_a_revision_with_no_decision_is_read_back_in_full():
    """No decision to change to: the short form, not "Change the decision to ?"."""
    no_decision = re.sub(r"## Decision\n[^#]*", "## Decision\n\n", VERDICT)
    text = read_back_text(no_decision, confidence=None, delegated=False, revision=True)
    assert "Change the decision to" not in text and text.endswith("Confirm, change, or discard?")


def test_none_and_nothing_are_not_read_back():
    plain = VERDICT.replace("- Tell the release owner today.\n- Re-check the branch count.", "None.") \
                   .replace("- Who builds the ticks.", "Nothing.")
    text = read_back_text(plain, confidence=None, delegated=False)
    assert text == ("On ship the recorder switch now or wait for compiler ticks: "
                    "Wait for compiler ticks, option B. Confirm, change, or discard?")


# -- answering the read-back -------------------------------------------------------------

@pytest.mark.parametrize("said, action", [
    ("Yes.", "confirm"), ("OK, thanks", "confirm"), ("correct", "confirm"), ("go ahead please", "confirm"),
    ("Discard.", "discard"), ("drop it", "discard"), ("discard it please", "discard"),
    ("later", "later"), ("Ask me later.", "later"), ("not now", "later"),
    ("undo", "undo"), ("Undo that.", "undo"), ("take it back", "undo"),
])
def test_the_answer_words(said, action):
    assert parse_verdict_answer(said).action == action


@pytest.mark.parametrize("said", ["Change it to Friday.", "Not Alice, Bob.", "No, make it option A.",
                                  "It should be the week after."])
def test_a_correction_amends_the_verdict_with_the_users_words(said):
    answer = parse_verdict_answer(said)
    assert (answer.action, answer.text) == ("change", said)


@pytest.mark.parametrize("said", ["yeah", "OK, and add a test", "hmm", "", "discard the second branch",
                                  "I think so"])
def test_doubt_never_confirms_or_discards(said):
    """Voice-Read-Back.md: doubt never confirms and never discards; it is asked about once."""
    assert parse_verdict_answer(said).action == "doubt"


# -- moving between items -------------------------------------------------------------------

@pytest.mark.parametrize("said, command", [
    ("next item", "next"), ("Move on.", "next"), ("next", "next"), ("next please", "next"),
    ("go back", "back"), ("Previous item.", "back"),
    ("skip", "skip"), ("Skip this one.", "skip"),
    ("end", "end"), ("stop the inbox", "end"), ("That's all.", "end"),
    ("wait", "wait"), ("Hold on.", "wait"),
])
def test_the_inbox_commands(said, command):
    assert parse_inbox_command(said) == command


@pytest.mark.parametrize("said", ["next, but tell Alice first", "what happens next?", "skip the tests",
                                  "go back to the old plan", "wait for the vendor", ""])
def test_a_command_counts_only_as_the_whole_utterance(said):
    assert parse_inbox_command(said) is None


def test_the_spec_times():
    assert (UNDO_SECS, AUTO_ADVANCE_SECS) == (10.0, 3.0)


# -- the ledger: each verdict's state, and the frames it sends ----------------------------------

class Clock:
    def __init__(self):
        self.t = 100.0

    def __call__(self):
        return self.t


def test_confirm_then_undo_within_ten_seconds_reverses_it():
    clock = Clock()
    ledger = VerdictLedger(clock)
    ledger.written(1, VERDICT, delegated=False)
    assert ledger.answer(1, "confirm") == [{"type": "verdict_state", "n": 1, "state": "confirmed"}]
    clock.t += UNDO_SECS - 0.1
    assert ledger.answer(1, "undo") == [{"type": "verdict_state", "n": 1, "state": "undone", "text": VERDICT}]
    assert ledger.state(1) == "to_confirm"


def test_undo_after_ten_seconds_changes_nothing():
    clock = Clock()
    ledger = VerdictLedger(clock)
    ledger.written(1, VERDICT, delegated=False)
    ledger.answer(1, "discard")
    clock.t += UNDO_SECS + 0.1
    assert ledger.answer(1, "undo") == []
    assert ledger.state(1) == "discarded"


def test_change_leaves_the_verdict_to_the_callers_amendment():
    """A correction is answered by amending the verdict (amended()); the answer itself sends
    nothing, opens no undo window, and leaves the verdict under review."""
    ledger = VerdictLedger(Clock())
    ledger.written(1, VERDICT, delegated=False)
    assert ledger.answer(1, "change") == []
    assert ledger.state(1) == "to_confirm" and ledger.text(1) == VERDICT
    assert ledger.answer(1, "undo") == []  # nothing to take back


def test_later_leaves_it_to_confirm_and_says_so():
    ledger = VerdictLedger(Clock())
    ledger.written(2, VERDICT, delegated=False)
    assert ledger.answer(2, "later") == [{"type": "verdict_state", "n": 2, "state": "later"}]
    assert ledger.state(2) == "later"


def test_an_amended_verdict_is_sent_with_its_new_text_and_waits_for_a_confirm():
    ledger = VerdictLedger(Clock())
    ledger.written(1, VERDICT, delegated=False)
    new = VERDICT.replace("option B", "option A")
    frames = ledger.amended(1, new, {"confidence": None, "delegated": False})
    assert frames == [{"type": "verdict_state", "n": 1, "state": "amended", "text": new, "confidence": None,
                       "delegated": False}]
    assert ledger.state(1) == "to_confirm" and ledger.text(1) == new


def test_a_delegated_verdict_is_recorded_and_its_undo_makes_it_one_to_confirm():
    clock = Clock()
    ledger = VerdictLedger(clock)
    ledger.written(1, VERDICT, delegated=True)
    assert ledger.state(1) == "delegated"
    clock.t += 2
    assert ledger.answer(1, "undo") == [{"type": "verdict_state", "n": 1, "state": "undone", "text": VERDICT}]
    assert ledger.state(1) == "to_confirm"


def test_back_to_a_confirmed_verdict_keeps_it_until_a_new_one_is_confirmed():
    """The operator, 2026-12-12: "back" reopens the item; the confirmed verdict stands
    until a new one is confirmed."""
    clock = Clock()
    ledger = VerdictLedger(clock)
    ledger.written(1, VERDICT, delegated=False)
    ledger.answer(1, "confirm")
    ledger.reopen(1)
    assert ledger.standing(1) == VERDICT and ledger.state(1) == "confirmed"
    new = VERDICT.replace("option B", "option A")
    assert ledger.written(1, new, delegated=False) == [
        {"type": "verdict_state", "n": 1, "state": "amended", "text": new}]
    assert ledger.state(1) == "to_confirm" and ledger.standing(1) == VERDICT
    clock.t += UNDO_SECS + 1
    ledger.answer(1, "confirm")
    assert ledger.standing(1) == new


def test_a_reopened_verdict_discarded_keeps_the_confirmed_one():
    ledger = VerdictLedger(Clock())
    ledger.written(1, VERDICT, delegated=False)
    ledger.answer(1, "confirm")
    ledger.reopen(1)
    ledger.written(1, VERDICT.replace("option B", "option A"), delegated=False)
    assert ledger.kept(1) == (VERDICT, VERDICT.replace("option B", "option A"))
    # The hub is told the revision is gone and which verdict stands (fleet-review-2, medium 2).
    assert ledger.answer(1, "discard") == [{"type": "verdict_state", "n": 1, "state": "revision_discarded",
                                            "text": VERDICT}]
    assert ledger.standing(1) == VERDICT and ledger.state(1) == "confirmed"
    assert ledger.kept(1) == (VERDICT, None)


def test_undoing_a_discarded_revision_brings_the_revision_back():
    ledger = VerdictLedger(Clock())
    new = VERDICT.replace("option B", "option A")
    ledger.written(1, VERDICT, delegated=False)
    ledger.answer(1, "confirm")
    ledger.reopen(1)
    ledger.written(1, new, delegated=False)
    ledger.answer(1, "discard")
    assert ledger.answer(1, "undo") == [{"type": "verdict_state", "n": 1, "state": "undone", "text": new}]
    assert (ledger.state(1), ledger.text(1), ledger.kept(1)) == ("to_confirm", new, (VERDICT, new))


def test_what_is_kept_is_the_verdict_that_stands_and_any_revision():
    ledger = VerdictLedger(Clock())
    ledger.written(1, VERDICT, delegated=False)
    assert ledger.kept(1) == (VERDICT, None)
    ledger.answer(1, "discard")
    assert ledger.kept(1) == (VERDICT, None)  # a discarded verdict's record is kept


def test_an_answer_for_no_verdict_or_an_unknown_action_is_refused():
    ledger = VerdictLedger(Clock())
    with pytest.raises(KeyError):
        ledger.answer(3, "confirm")
    ledger.written(3, VERDICT, delegated=False)
    with pytest.raises(ValueError, match="action must be one of"):
        ledger.answer(3, "maybe")


def test_a_read_back_is_pending_until_it_is_answered():
    ledger = VerdictLedger(Clock())
    ledger.written(1, VERDICT, delegated=False)
    assert ledger.pending() == 1
    ledger.answer(1, "later")
    assert ledger.pending() is None


def test_a_reopened_delegated_item_is_recorded_again_with_its_undo():
    """Voice-Channel.md § Moving between items: a delegated decision is read back once as
    "Recorded: …" with 10 s to undo, a reopened item's too (fleet-review-2, low 6)."""
    clock = Clock()
    ledger = VerdictLedger(clock)
    new = VERDICT.replace("option B", "option A")
    ledger.written(1, VERDICT, delegated=True)
    clock.t += UNDO_SECS + 1
    ledger.reopen(1)
    assert ledger.written(1, new, delegated=True)[0]["state"] == "amended"
    assert ledger.state(1) == "delegated" and ledger.kept(1) == (new, None)
    assert ledger.answer(1, "undo") == [{"type": "verdict_state", "n": 1, "state": "undone", "text": new}]
    assert ledger.state(1) == "to_confirm" and ledger.revising(1) and ledger.kept(1) == (VERDICT, new)


def test_a_discarded_revision_restores_the_standing_verdicts_fields():
    """fleet-review-2's re-review: call.json kept the rejected revision's fields."""
    ledger = VerdictLedger(Clock())
    high, low = {"confidence": {"level": "high", "turns": [1]}, "delegated": False}, \
        {"confidence": {"level": "low", "turns": []}, "delegated": False}
    ledger.written(1, VERDICT, delegated=False, fields=high)
    ledger.answer(1, "confirm")
    ledger.reopen(1)
    ledger.written(1, VERDICT.replace("option B", "option A"), delegated=False, fields=low)
    assert ledger.fields(1) == low
    ledger.answer(1, "discard")
    assert ledger.fields(1) == high
    ledger.answer(1, "undo")
    assert ledger.fields(1) == low


HIGH = {"confidence": {"level": "high", "turns": [1]}, "delegated": False}
LOW = {"confidence": {"level": "low", "turns": []}, "delegated": False}


def test_an_undone_confirm_of_a_revision_keeps_the_standing_verdicts_fields():
    """fleet-review-2's re-review, low 8: confirm, undo, discard left the revision's fields."""
    clock = Clock()
    ledger = VerdictLedger(clock)
    revision = VERDICT.replace("option B", "option A")
    ledger.written(1, VERDICT, delegated=False, fields=HIGH)
    ledger.answer(1, "confirm")
    clock.t += UNDO_SECS + 1
    ledger.reopen(1)
    ledger.written(1, revision, delegated=False, fields=LOW)
    ledger.answer(1, "confirm")
    ledger.answer(1, "undo")
    assert ledger.revising(1) and ledger.kept(1) == (VERDICT, revision)
    assert ledger.answer(1, "discard")[0]["state"] == "revision_discarded"
    assert ledger.kept(1) == (VERDICT, None) and ledger.fields(1) == HIGH


@pytest.mark.parametrize("delegated", [True, False])
def test_a_verdict_never_reopened_is_discarded_not_a_revision(delegated):
    """fleet-review-2's re-review, low 9: a delegated (or confirmed) verdict that "back" never
    reopened has no revision, so a discard after its undo window discards it."""
    clock = Clock()
    ledger = VerdictLedger(clock)
    ledger.written(1, VERDICT, delegated=delegated, fields=HIGH)
    if not delegated:
        ledger.answer(1, "confirm")
    clock.t += UNDO_SECS + 1
    assert ledger.answer(1, "discard") == [{"type": "verdict_state", "n": 1, "state": "discarded"}]
    assert ledger.state(1) == "discarded" and ledger.kept(1) == (VERDICT, None)


@pytest.mark.parametrize("delegated", [True, False])
def test_later_on_a_verdict_never_reopened_keeps_no_revision(delegated):
    """Low 9: "later" on a standing verdict wrote a copy of it as the revision."""
    clock = Clock()
    ledger = VerdictLedger(clock)
    ledger.written(1, VERDICT, delegated=delegated, fields=HIGH)
    if not delegated:
        ledger.answer(1, "confirm")
    clock.t += UNDO_SECS + 1
    ledger.answer(1, "later")
    assert ledger.kept(1) == (VERDICT, None) and not ledger.revising(1)


def test_a_reopened_item_with_no_new_verdict_has_no_revision_to_discard():
    """"Back" alone writes no revision: a discard then discards the verdict itself."""
    clock = Clock()
    ledger = VerdictLedger(clock)
    ledger.written(1, VERDICT, delegated=False)
    ledger.answer(1, "confirm")
    clock.t += UNDO_SECS + 1
    ledger.reopen(1)
    assert ledger.answer(1, "discard")[0]["state"] == "discarded"
