# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-D1.3: the thinking assistant on a prepared call.

Voice-Channel.md, Manager Thinking Assistant Contract: "Each assistant's
first prompt carries the call brief in full". Live Responder Prompt
Contract, the decision contract: a decision is recorded only after the
user's OK to its read-back; the brain reports it as `DECISION:`, and the
conductor's call mode turns it into a page event.

brain.py runs as its own process, as in test_brain_amend.py, driving
fake_acp_agent.py (justified there: the same ACP over stdio, so brain.py's
real AcpAgent drives it; the scripted replies stand in for Claude Code's
judgement, which is not under test). What is asserted is what the agent
was prompted with and what the brain reported, read from the agent's own
log and the brain's HTTP stream.
"""

import json
import urllib.request

from test_brain_amend import BrainProcess  # noqa: I001 - puts ../brain on sys.path first

import brain as brain_py  # noqa: E402

BRIEF = "# Call brief: Fixture title\n\n_Urgent call_\n\n## Situation\n\nFixture situation, id fx-0001.\n"


def ask(brain, events, rid):
    """One /v1/brain/events request; its streamed events."""
    body = json.dumps({"id": rid, "name": "Harbor", "events": events, "stream": True}).encode()
    req = urllib.request.Request(brain.url + "/v1/brain/events", data=body,
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return [json.loads(line) for line in r.read().decode().splitlines() if line.strip()]


def start(tmp_path, rules, brief=True):
    extra = []
    if brief:
        path = tmp_path / "brief.md"
        path.write_text(BRIEF)
        extra = ["--brief", str(path)]
    return BrainProcess(tmp_path, rules, extra_args=extra)


def test_vuc_d1_the_brief_is_the_thinkers_first_prompt(tmp_path):
    brain = start(tmp_path, [])
    try:
        ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "Hello?"}], "r1")
        ask(brain, [{"type": "user", "text": "And now?"}], "r2")
        first, second = brain.thinker_prompts()
        assert first.startswith(brain_py.THINKER_INSTRUCTIONS.format(name="Harbor"))
        # The whole brief, before the first update, once.
        assert BRIEF.strip() in first
        assert first.index(BRIEF.strip()) < first.index("[voice conversation update]")
        assert "DECISION:" in first
        assert BRIEF.strip() not in second and "fx-0001" not in second
    finally:
        brain.stop()


def test_vuc_d1_without_a_brief_the_prompt_is_unchanged(tmp_path):
    brain = start(tmp_path, [], brief=False)
    try:
        ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "Hello?"}], "r1")
        (first,) = brain.thinker_prompts()
        assert "call brief" not in first.lower() and "DECISION:" not in first
    finally:
        brain.stop()


def test_vuc_d1_a_confirmed_decision_is_reported_apart_from_the_note(tmp_path):
    brain = start(tmp_path, [
        {"match": "okay", "reply": "DECISION: Cut rc1 at 18:00 without retry-budget.\nNOTE: Noted, I'll tell the team."},
        {"match": "yes", "reply": "DECISION: Move the cut to tomorrow."},
    ])
    try:
        events = ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "okay"}], "r1")
        done = events[-1]
        assert done["event"] == "done"
        assert done["decision"] == "Cut rc1 at 18:00 without retry-budget."
        assert done["note"] == "Noted, I'll tell the team."
        assert {"event": "decision", "decision": "Cut rc1 at 18:00 without retry-budget."}.items() <= \
            next(e for e in events if e["event"] == "decision").items()
        # A decision alone is not a note to speak.
        done = ask(brain, [{"type": "user", "text": "yes"}], "r2")[-1]
        assert done["decision"] == "Move the cut to tomorrow." and done["note"] is None
    finally:
        brain.stop()


def test_vuc_d1_parse_decision_and_note():
    assert brain_py.parse_decision("NOTHING") is None
    assert brain_py.parse_decision("decision:   A.  \nNOTHING") == "A."
    assert brain_py.parse_decision("DECISION:\nNOTE: x") is None
    assert brain_py.parse_note(brain_py.strip_decision("DECISION: A.\nNOTHING")) is None
    assert brain_py.parse_note(brain_py.strip_decision("NOTE: found it.\nDECISION: A.")) == "found it."


def test_vuc_d1_findings_on_a_prepared_call_are_phrased_for_the_ear():
    """Window 2's verdict (2026-11-26): findings in plain words, no identifiers
    unless the user asked for one; and no promise of a lookup it cannot make."""
    text = brain_py.CALL_BRIEF
    assert "plain words" in text and "why it matters" in text
    for kind in ("pull request", "commit hashes", "file names", "ids"):
        assert kind in text, kind
    assert "unless the user asked" in text


VERDICT = ("# Verdict\n\n## Question\n\nHow should M12 get its talker?\n\n## Decision\n\nWait for the PR "
           "(option A).\n")


def test_vuc_d1_the_verdict_prompt_asks_for_every_part():
    prompt = brain_py.verdict_prompt(
        [{"role": "assistant", "turn": 0, "text": "Shall we wait?"}, {"role": "user", "turn": 1, "text": "Yes, wait."}],
        [{"turn": 2, "text": "Wait for the PR."}])
    for part in ("## Question", "## Decision", "## Reasoning", "## Conditions and follow-ups", "## Still open",
                 "## Confidence"):
        assert part in prompt, part
    assert 'User (turn 1): "Yes, wait."' in prompt and "Wait for the PR." in prompt
    assert "exact option" in prompt and "plain words" in prompt
    # It writes nothing itself: the reply is the verdict, the call server keeps it.
    assert "Do not write" in prompt and "files" in prompt


def test_vuc_d1_the_brain_answers_the_verdict_and_writes_nothing(tmp_path):
    brain = start(tmp_path, [{"match": "yes, wait", "reply": VERDICT}])
    try:
        ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "Hello?"}], "r1")
        reply = brain.post("/v1/brain/verdict", {
            "transcript": [{"role": "assistant", "turn": 0, "text": "Shall we wait?"},
                           {"role": "user", "turn": 1, "text": "Yes, wait."}],
            "decisions": [{"turn": 2, "text": "Wait for the PR."}]})
        assert reply["status"] == "completed" and reply["verdict"] == VERDICT.strip()
        assert reply["elapsed"] >= 0
        prompts = brain.thinker_prompts()
        assert "final verdict" in prompts[-1] and "Wait for the PR." in prompts[-1]
        # The workspace it reads is untouched: the brain writes no file.
        assert list((tmp_path / "workspace").iterdir()) == []
    finally:
        brain.stop()


def test_vuc_d1_a_verdict_before_any_update_still_carries_the_brief(tmp_path):
    brain = start(tmp_path, [{"match": "yes, wait", "reply": VERDICT}])
    try:
        brain.post("/v1/brain/verdict", {"transcript": [{"role": "user", "turn": 1, "text": "Yes, wait."}],
                                         "decisions": []})
        (prompt,) = brain.thinker_prompts()
        assert BRIEF.strip() in prompt and prompt.index(BRIEF.strip()) < prompt.index("final verdict")
    finally:
        brain.stop()


def test_vuc_d1_the_brain_keeps_the_voices_promise_and_the_verdict_lists_what_stayed_open():
    """Question 5, S3 (ii) (the operator, 2026-11-26): a "let me check" is a
    promise the thinking assistant keeps; what it could not find is open."""
    assert "Let me check" in brain_py.CALL_BRIEF and "must answer" in brain_py.CALL_BRIEF
    prompt = brain_py.verdict_prompt([{"role": "user", "turn": 1, "text": "Has it merged?"}], [],
                                     [{"turn": 1, "question": "Has it merged?"}])
    assert "Promised on the call and not answered" in prompt and "turn 1: Has it merged?" in prompt
    # Without open items the prompt says so.
    assert "(none)" in brain_py.verdict_prompt([], [], [])
