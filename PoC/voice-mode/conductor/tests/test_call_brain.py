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


ITEM2 = "# Call brief: Second item\n\n## Situation\n\nThe second item, id it-0002.\n"


def test_inbox_call_reset_arm_a_fresh_session_per_item_with_its_brief_and_the_history_on_file(tmp_path):
    """The inbox call's reset arm (Voice-Channel.md § The Inbox Voice Mode): each
    item gets a fresh assistant session, primed with that item's brief; the earlier
    items' transcripts are on file for it to read on demand, not in its prompt.
    A session prepared ahead is the one the item switches to; each item's verdict
    is asked in that item's own session."""
    history = tmp_path / "items-so-far.md"
    history.write_text("Item 1 transcript: User: 'Withdraw needs a role.'\n")
    brain = start(tmp_path, [])
    try:
        assert brain.post("/v1/brain/item", {"n": 1, "brief": BRIEF, "fresh": False})["status"] == "completed"
        ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "Hello?"}], "r1")
        prepared = brain.post("/v1/brain/session", {})
        assert prepared["status"] == "completed" and prepared["session"] == "fake-session-2"
        switched = brain.post("/v1/brain/item", {"n": 2, "brief": ITEM2, "fresh": True, "history": str(history)})
        assert switched["session"] == "fake-session-2"
        ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "And this one?"}], "r2")
        prompts = [e for e in brain.agent_events("prompt") if "Ready." not in e["text"]]
        first, second = prompts[0], prompts[1]
        assert first["session"] == "fake-session" and BRIEF.strip() in first["text"]
        assert second["session"] == "fake-session-2"
        assert ITEM2.strip() in second["text"] and BRIEF.strip() not in second["text"]
        assert str(history) in second["text"] and "Withdraw needs a role" not in second["text"]
        brain.post("/v1/brain/verdict", {"item": 1, "transcript": [], "decisions": []})
        brain.post("/v1/brain/verdict", {"item": 2, "transcript": [], "decisions": []})
        verdicts = [e for e in brain.agent_events("prompt") if "final verdict" in e["text"]]
        assert [v["session"] for v in verdicts] == ["fake-session", "fake-session-2"]
        assert "item 2" in verdicts[1]["text"]
    finally:
        brain.stop()


def test_inbox_call_long_arm_one_session_told_of_each_next_item(tmp_path):
    brain = start(tmp_path, [])
    try:
        brain.post("/v1/brain/item", {"n": 1, "brief": BRIEF, "fresh": False})
        ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "Hello?"}], "r1")
        brain.post("/v1/brain/item", {"n": 2, "brief": ITEM2, "fresh": False})
        ask(brain, [{"type": "user", "text": "And this one?"}], "r2")
        ask(brain, [{"type": "user", "text": "Fine."}], "r3")
        prompts = [e for e in brain.agent_events("prompt") if "Ready." not in e["text"]]
        assert {p["session"] for p in prompts} == {"fake-session"}
        assert "moves on to item 2" in prompts[1]["text"] and ITEM2.strip() in prompts[1]["text"]
        assert ITEM2.strip() not in prompts[2]["text"]  # told once
    finally:
        brain.stop()


def test_window_4b_a_calls_first_item_is_a_fresh_session_and_its_verdict_judges_that_item(tmp_path):
    """Window 4b (2026-11-28), calls 2 and 5: one brain served call after call, a
    call's first item went to it as "not fresh", and the previous call had primed
    it, so the new brief waited for an update that never came (no user turn) and
    the verdict judged the previous call's question. A call's first item is fresh."""
    brain = start(tmp_path, [], brief=False)
    try:
        brain.post("/v1/brain/item", {"n": 1, "brief": BRIEF, "fresh": True})
        ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "Hello?"}], "r1")
        brain.post("/v1/brain/verdict", {"item": 1, "transcript": [], "decisions": []})
        # The next call: its first item, and no user turn before its verdict.
        brain.post("/v1/brain/item", {"n": 1, "brief": ITEM2, "fresh": True})
        brain.post("/v1/brain/verdict", {"item": 1, "transcript": [], "decisions": []})
        verdicts = [e for e in brain.agent_events("prompt") if "final verdict" in e["text"]]
        assert len(verdicts) == 2 and verdicts[0]["session"] != verdicts[1]["session"]
        assert ITEM2.strip() in verdicts[1]["text"] and BRIEF.strip() not in verdicts[1]["text"]
    finally:
        brain.stop()


def test_window_4b_a_long_arm_verdict_before_any_update_on_its_item_is_told_of_the_item(tmp_path):
    """The long arm's next item reaches the session with its next update; a verdict
    asked before one (no user turn on that item) carries the switch itself, and only
    for that item."""
    brain = start(tmp_path, [], brief=False)
    try:
        brain.post("/v1/brain/item", {"n": 1, "brief": BRIEF, "fresh": True})
        ask(brain, [{"type": "conversation_start"}, {"type": "user", "text": "Hello?"}], "r1")
        brain.post("/v1/brain/item", {"n": 2, "brief": ITEM2, "fresh": False})
        brain.post("/v1/brain/verdict", {"item": 1, "transcript": [], "decisions": []})
        brain.post("/v1/brain/verdict", {"item": 2, "transcript": [], "decisions": []})
        one, two = [e for e in brain.agent_events("prompt") if "final verdict" in e["text"]]
        assert ITEM2.strip() not in one["text"]  # item 1's verdict is not told of item 2
        assert "moves on to item 2" in two["text"] and ITEM2.strip() in two["text"]
        ask(brain, [{"type": "user", "text": "And now?"}], "r2")
        last = [e for e in brain.agent_events("prompt") if "[voice conversation update]" in e["text"]][-1]
        assert ITEM2.strip() not in last["text"]  # told once
    finally:
        brain.stop()


def test_window_4b_the_thinkers_notes_use_the_projects_own_terms():
    """The operator after window 4b (2026-11-28): glossary terms freely, identifiers not."""
    text = brain_py.CALL_BRIEF  # the prepared call's thinker rules, with the notes' wording
    assert "the project's own terms" in text and "glossary" in text
    assert "Leave out pull request and issue numbers" in text  # unchanged
