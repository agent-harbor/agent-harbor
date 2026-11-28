# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The offline report of one staged call (call_analysis.py; the operator's
request of 2026-11-26, item 3): where each turn's time went, the playback's
underruns, the thinking assistant's work, the facts said against the brief,
the hosts' load, and the verdict against the decisions recorded.

The call record is a fixture written in call_record.py's format, with the
stage names the conductor marks (conductor.py), so a renamed stage fails
here. No double: the analysis reads a file and writes a text.
"""

import json

import call_analysis as ca

T0 = 1_000.0


def mark(stage, rel, turn=None, **data):
    e = {"stage": stage, "t": T0 + rel, "rel": rel, **data}
    if turn is not None:
        e["turn"] = turn
    return e


def record():
    trace = [
        mark("talker_response_created", 0.5, 0, response_id="r0"),
        mark("talker_first_audio_chunk", 1.2, 0, response_id="r0"),
        mark("talker_audible_playback", 1.4, 0, response_id="r0", kind="opening"),
        mark("vad_speech_start", 5.0, 1),
        mark("vad_pause", 6.6, 1, vad_eos=T0 + 6.0),
        mark("smart_turn_submitted", 6.6, 1),
        mark("smart_turn_verdict", 6.7, 1, outcome="complete", secs=0.1),
        mark("turn_complete", 6.6, 1, how="smart turn"),
        mark("commit_sent", 6.62, 1),
        mark("stt_request", 6.63, 1, audio_secs=1.0),
        mark("talker_response_created", 6.7, 1, response_id="r1"),
        mark("stt_result", 7.1, 1, secs=0.47, text="Which job is it on?"),
        mark("brain_sent", 7.2, 1, turns=[1], request="b1"),
        mark("talker_first_audio_chunk", 7.5, 1, response_id="r1"),
        mark("talker_first_audible_audio", 7.55, 1, response_id="r1"),
        mark("playback_start", 7.6, 1, response_id="r1", kind="reply"),
        mark("talker_audible_playback", 7.9, 1, response_id="r1", kind="reply"),
        mark("talker_response_done", 9.0, 1, response_id="r1", text="It is on job 4242, since 23:39."),
        mark("brain_done", 15.2, 1, secs=8.0, note="Merge matrices finished at 00:10.", status="completed"),
        mark("note_injected", 15.3, 1, text="Merge matrices finished at 00:10."),
        mark("brain_sent", 20.0, 2, turns=[2], request="b2"),
        mark("brain_done", 23.0, 2, secs=3.0, note=None, status="completed"),
        mark("call_ended", 30.0, reason="user_requested"),
    ]
    return {
        "call_id": "call-1", "talker": "minicpm", "kind": "urgent", "brief_title": "Fixture",
        "brief": "# Call brief\n\nMerge matrices running since 23:39 on 25 November.\n",
        "clock": {"wall0": T0, "unit": "s"}, "trace": trace, "ended": "user_requested",
        "transcript": [
            {"type": "transcript", "role": "assistant", "turn": 0, "kind": "opening", "text": "Hello."},
            {"type": "transcript", "role": "user", "turn": 1, "text": "Which job is it on?"},
            {"type": "transcript", "role": "assistant", "turn": 1, "kind": "reply",
             "text": "It is on job 4242, since 23:39."},
        ],
        "findings": [{"type": "finding", "turn": 1, "text": "Merge matrices finished at 00:10."}],
        "timings": [{"type": "timing", "turn": 1, "what": "reply", "secs": 1.9}],
        "decisions": [{"type": "decision", "turn": 3, "text": "Wait for the PR."}],
        "audio": {"player": {"underruns": 3, "underrun_secs": 0.21, "context_rate": 48000,
                             "base_latency": 0.01, "samples": [{"rel": 7.7, "buffered_secs": 0.0}]},
                  "talker_chunks": {"count": 40, "bytes": 960000, "gaps_over_100ms": 2, "max_gap_secs": 0.31,
                                    "realtime_ratio": 0.83,
                                    "responses": [{"response_id": "r1", "kind": "reply", "turn": 1, "chunks": 9,
                                                   "audio_secs": 4.3, "realtime_ratio": 0.8, "late_chunks": 2,
                                                   "max_late_secs": 0.31, "stalls": 2, "stall_secs": 0.5}]},
                  "server_player": {"underruns": 2, "underrun_secs": 0.5},
                  "ws": {"rtt_ms": {"median": 2.0, "p90": 4.0, "max": 9.0, "n": 30},
                         "jitter_ms": {"p90": 12.0, "max": 85.0, "n": 900}}},
        "host_load": [{"rel": 0.0, "host": "m1-mini", "load1": 6.5}, {"rel": 15.0, "host": "m1-mini", "load1": 9.1},
                      {"rel": 0.0, "host": "gpu-server-002", "load1": 1.2}],
    }


def test_each_turn_shows_where_its_time_went():
    turns = ca.turn_breakdown(record())
    t1 = next(t for t in turns if t["turn"] == 1)
    assert round(t1["end_of_speech_to_turn_end"], 2) == 0.6
    assert round(t1["turn_end_to_commit"], 2) == 0.02
    assert round(t1["commit_to_response"], 2) == 0.08
    assert round(t1["response_to_first_chunk"], 2) == 0.8
    assert round(t1["first_chunk_to_audible"], 2) == 0.4
    assert round(t1["end_of_speech_to_audible"], 2) == 1.9
    assert round(t1["stt_secs"], 2) == 0.47 and t1["user"] == "Which job is it on?"


def test_the_thinking_assistants_work_per_request():
    brain = ca.brain_report(record())
    assert [(b["turn"], b["outcome"]) for b in brain] == [(1, "finding"), (2, "nothing")]
    assert brain[0]["secs"] == 8.0 and brain[0]["finding"] == "Merge matrices finished at 00:10."
    assert round(brain[0]["finding_to_injection"], 2) == 0.1
    assert brain[1]["finding"] is None and brain[1]["finding_to_injection"] is None


def test_facts_said_that_the_brief_and_findings_do_not_hold_are_flagged():
    flagged = ca.facts_vs_brief(record())
    assert flagged == [{"turn": 1, "fact": "4242", "text": "It is on job 4242, since 23:39."}]


def test_the_report_has_every_part(tmp_path):
    call = tmp_path / "call-1"
    call.mkdir()
    (call / "call.json").write_text(json.dumps(record()))
    (call / "verdict.md").write_text("# Verdict\n\nDecision: Wait for the PR.\n")
    text = ca.report(call)
    for part in ("## Turns", "## Playback", "underruns: 3", "talker pace 0.83x real time",
                 "server player stalls: 2, 0.50 s", "turn 1 reply: 9 chunks, 0.80x, 2 late (max 0.31 s), 2 stalls",
                 "round trip median 2.0 ms, p90 4.0 ms, max 9.0 ms", "frame jitter p90 12.0 ms, max 85.0 ms",
                 "## Thinking assistant", "## Facts against the brief",
                 "4242", "## Hosts", "m1-mini", "## Verdict", "matches a recorded decision"):
        assert part in text, part


def test_a_record_without_the_new_parts_still_reports(tmp_path):
    call = tmp_path / "call-2"
    call.mkdir()
    old = {k: v for k, v in record().items() if k not in ("audio", "host_load", "brief", "trace", "clock")}
    (call / "call.json").write_text(json.dumps(old))
    text = ca.report(call)
    assert "no trace in this record" in text and "## Verdict" in text and "no verdict.md" in text


def test_single_voice_breaks_and_guessed_options_are_flagged():
    # Window 3b, call 2: "The agent notes that ..." (a second agent heard in speech), and
    # "That would mean choosing Option C" to "it should be optional" (it was opt-in within A).
    rec = record()
    rec["transcript"] += [
        {"type": "transcript", "role": "user", "turn": 10, "text": "I like this, but it should be optional"},
        {"type": "transcript", "role": "assistant", "turn": 10, "kind": "reply",
         "text": "That would mean choosing Option C, where the backup only handles static keys."},
        {"type": "transcript", "role": "assistant", "turn": 10, "kind": "note",
         "text": "The agent notes that this can be an opt-in choice per account."},
        {"type": "transcript", "role": "assistant", "turn": 10, "kind": "note",
         "text": "It takes over within ten seconds, so the agent never notices."},
        {"type": "transcript", "role": "user", "turn": 12, "text": "Okay, this makes sense."},
        {"type": "transcript", "role": "assistant", "turn": 12, "kind": "reply", "text": "So: Option A. OK?"},
        {"type": "transcript", "role": "user", "turn": 11, "text": "Explain option A."},
        {"type": "transcript", "role": "assistant", "turn": 11, "kind": "reply", "text": "Option A means a second login."},
    ]
    assert ca.voice_breaks(rec) == [{"turn": 10, "text": "The agent notes that this can be an opt-in choice per account."}]
    assert ca.guessed_options(rec) == [{"turn": 10, "user": "I like this, but it should be optional",
                                        "reply": "That would mean choosing Option C, where the backup only handles "
                                                 "static keys."}]
    import json as _json, tempfile, pathlib
    with tempfile.TemporaryDirectory() as d:
        p = pathlib.Path(d) / "c"
        p.mkdir()
        (p / "call.json").write_text(_json.dumps(rec))
        text = ca.report(p)
    assert "## Single voice" in text and "The agent notes" in text
    assert "named an option the user did not" in text and "Option C" in text


def inbox_record():
    """An inbox call of two items (call_server.py's record): per-item boundaries,
    briefs, and every trace entry and transcript line tagged with its item."""
    rec = record()
    rec.update(arm="reset", order=[1, 0])
    rec["items"] = [
        {"n": 1, "title": "Who may withdraw terms", "started_rel": 0.0, "ended_rel": 10.0, "end_reason": "decided",
         "decisions": ["Require the partner role."], "open": [],
         "brief": "# Call brief: Who may withdraw terms\n\nWithdrawal needs the partner role; 1117 grants exist. "
                  "Today any partner may withdraw, and nobody chooses.\n"},
        {"n": 2, "title": "Compiler ticks", "started_rel": 10.0, "ended_rel": 20.0, "end_reason": "user_next",
         "decisions": [], "open": [],
         "brief": "# Call brief: Compiler ticks\n\nThe recorder counts 2021 branches.\n"},
    ]
    rec["trace"] = [dict(e, item=1) for e in rec["trace"]] + [
        mark("talker_audible_playback", 12.3, 0, response_id="o2", kind="opening", item=2)]
    rec["transcript"] = [dict(e, item=1) for e in rec["transcript"]] + [
        {"type": "transcript", "role": "assistant", "turn": 0, "kind": "opening", "item": 2,
         "text": "Now the recorder: it counts 2021 branches, and like the partner role, 1117 grants. "
                 "Nobody chooses yet."},
    ]
    return rec


def test_each_item_reports_its_seam_and_the_facts_that_leaked_from_another_item():
    rows = ca.items_report(inbox_record())
    assert [r["n"] for r in rows] == [1, 2]
    assert rows[0]["seam"] is None  # the first item follows the answer, not another item
    assert round(rows[1]["seam"], 2) == 2.3  # end of item 1 -> the first audible word of item 2
    leaks = {(leak["fact"], leak["from_item"]) for leak in rows[1]["leaks"]}
    assert ("1117", 1) in leaks and ("partner", 1) in leaks
    assert not any(leak["fact"] in ("2021", "recorder", "branches") for leak in rows[1]["leaks"])
    # A word that appears once in another brief is not evidence (the 4a rerun flagged
    # "choose", "require", "deciding"): it must be in that item's title or repeat there.
    assert not any(leak["fact"] in ("chooses", "nobody") for leak in rows[1]["leaks"])
    assert rows[0]["leaks"] == []


def test_the_report_has_an_items_section_for_an_inbox_call(tmp_path):
    call = tmp_path / "call-3"
    call.mkdir()
    (call / "call.json").write_text(json.dumps(inbox_record()))
    (call / "verdict-1.md").write_text("# Verdict\n\nDecision: Require the partner role.\n")
    text = ca.report(call)
    assert "## Items (reset arm, order [1, 0])" in text
    assert "seam 2.30 s" in text and "leaked from item 1" in text and "1117" in text
    assert "verdict-1.md" in text and "verdict-2.md: none" in text


def test_window_4b_an_inbox_calls_verdict_section_shows_each_items_verdict(tmp_path):
    """Window 4b: an inbox call writes verdict-<n>.md, and the Verdict section said
    "no verdict.md in this record" for every call."""
    call = tmp_path / "call-4"
    call.mkdir()
    rec = inbox_record()
    rec["decisions"] = [{"turn": 2, "text": "Require the partner role", "item": 1}]
    (call / "call.json").write_text(json.dumps(rec))
    (call / "verdict-1.md").write_text("# Verdict\n\nDecision: Require the partner role.\n")
    text = ca.report(call)
    section = text[text.index("## Verdict"):]
    assert "no verdict.md" not in section
    assert "### Item 1: " in section and "Decision: Require the partner role." in section
    assert "### Item 2: " in section and "(no verdict-2.md)" in section
    assert "1 of 1 recorded decisions appear in the verdicts" in section


def test_q17_a_the_report_says_whether_the_opening_was_prepared(tmp_path):
    """The before/after of the prepared opening (question 17, A): each opening's timing
    says whether it was made while the call rang."""
    call = tmp_path / "call-5"
    call.mkdir()
    rec = inbox_record()
    rec["timings"] = [{"type": "timing", "turn": 0, "what": "opening", "secs": 0.4, "prepared": True},
                      {"type": "timing", "turn": 0, "what": "opening", "secs": 3.1, "prepared": False},
                      {"type": "timing", "turn": 1, "what": "reply", "secs": 1.9}]
    (call / "call.json").write_text(json.dumps(rec))
    text = ca.report(call)
    assert "page timing: turn 0 opening 0.40 s (prepared)" in text
    assert "page timing: turn 0 opening 3.10 s (live)" in text
    assert "page timing: turn 1 reply 1.90 s\n" in text
