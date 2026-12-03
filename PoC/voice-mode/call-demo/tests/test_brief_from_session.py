# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A call brief from a fleet session that waits on a question
(brief_from_session.py; the operator's request of 2026-11-26, item 4).

What it must guarantee:
- the session's question and options are taken as the session asked them
  (from `fleet-campaign harvest`'s report, which reads the session's
  transcript), with the option it recommends, and nothing else of the
  screen (the menu the terminal redraws below it is not a second question);
- the spec and milestone sections that name the question's identifiers come
  from a read-only snapshot of the session's workspace, cited by path and
  heading, within a size budget;
- the situation record the brief writer sees (../brief/writer.py) says
  whose question it is, that the session is waiting, and when the snapshot
  was taken; the session's own recommendation is the brief's.

Doubles, and why: the harvest report is a fixture written like the real
one (its format is fleet-campaign's, read as text); the snapshot is a
temporary directory of files, since what is tested is the selection of
sections, not git. The model is a scripted transport, as in
../brief/tests/test_writer.py, because the writer's handling of given
replies is what is tested; the real model writes the demo's brief.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
DEMO = HERE.parent
sys.path.insert(0, str(DEMO))
sys.path.insert(0, str(DEMO.parent / "brief"))

import brief_from_session as bfs  # noqa: E402

HARVEST = """\
===== home-pc ai:22.0 other@mgr-x [IDLE-QUESTION] cmd=bash cwd=/home/u/other sid=11111111 [mgr=mgr-x]
  ❯
===== host-a ai:23.0 fallback@mgr-y [WAITING-QUESTION] cmd=bash cwd=/home/u/ws sid=463e8810 sock=/run/x.sock [mgr=mgr-y]
  [AskUserQuestion] (Fallback logins) FX-Q1: How should the standby proxy get the rotating logins? A rotating refresh token can have only one holder (Q59), so a copy would break both proxies.
    1. Second login per account (Recommended): The standby holds its own login of the same account. Costs one extra interactive login per account. FX-M0 first checks each provider keeps concurrent logins independent.
    2. Shadow copy, fenced promotion: The primary hands the standby a copy after each refresh. A stale copy can lose the login for everyone.
    3. Non-rotating only: The standby carries API keys only. Most accounts would have nothing to fail over to.
  [AskUserQuestion] (Hub-down mode) FX-Q2: How should the proxy work while the hub is down?
    1. Caches, no hub sync (Recommended): Launches reuse the last registration report.
    2. Two hubs, synchronized vault: Adds a vault replication design.
       account. FX-M0 first checks each provider keeps concurrent logins independent.
    2. Shadow copy, fenced promotion
       The primary hands the standby a copy after each refresh.
    4. Type something.
    5. Chat about this
  Enter to select · Tab/Arrow keys to navigate · Esc to cancel
===== host-b ai:5.0 db@mgr-z [WAITING-QUESTION] cmd=claude cwd=/home/u/db sid=271d3895 [mgr=mgr-z]
  [AskUserQuestion] (Publisher) Which staff role may publish terms?
    1. A new role (Recommended): Give it its own role.
    2. Admin only: Only the admin.
"""


def test_the_waiting_session_and_its_questions_are_read_from_the_harvest_report():
    sessions = bfs.parse_harvest(HARVEST)
    assert [s.window for s in sessions] == ["home-pc:ai:22.0", "host-a:ai:23.0", "host-b:ai:5.0"]
    s = bfs.find_session(sessions, "host-a:ai:23")
    assert (s.name, s.manager, s.state, s.cwd) == ("fallback", "mgr-y", "WAITING-QUESTION", "/home/u/ws")
    # Two questions; the terminal's redrawn menu below them is not a third.
    assert [q.header for q in s.questions] == ["Fallback logins", "Hub-down mode"]
    q = s.questions[0]
    assert q.id == "FX-Q1"
    assert q.text.startswith("How should the standby proxy get the rotating logins?")
    assert [o.label for o in q.options] == ["Second login per account", "Shadow copy, fenced promotion",
                                            "Non-rotating only"]
    assert q.recommended == "Second login per account"
    assert q.options[1].description == ("The primary hands the standby a copy after each refresh. "
                                        "A stale copy can lose the login for everyone.")
    assert [o.label for o in s.questions[1].options] == ["Caches, no hub sync", "Two hubs, synchronized vault"]


def test_a_session_that_is_not_waiting_on_a_question_is_refused():
    sessions = bfs.parse_harvest(HARVEST)
    with pytest.raises(bfs.SessionError, match="not waiting on a question"):
        bfs.find_session(sessions, "home-pc:ai:22")
    with pytest.raises(bfs.SessionError, match="no session"):
        bfs.find_session(sessions, "host-c:ai:1")


def test_the_identifiers_a_question_names():
    q = bfs.find_session(bfs.parse_harvest(HARVEST), "host-a:ai:23").questions[0]
    assert bfs.identifiers(q) == ["FX-Q1", "Q59", "FX-M0"]


def snapshot(tmp_path: Path) -> Path:
    root = tmp_path / "snap"
    (root / "specs").mkdir(parents=True)
    (root / "milestones").mkdir()
    (root / "specs" / "Proxy.md").write_text(
        "# Proxy\n\n## Overview\n\nUnrelated.\n\n## Open Questions\n\n### FX-Q1: standby logins\n\n"
        "A rotating refresh token has one holder (Q59). The standby needs its own login.\n\n"
        "### FX-Q3: decided\n\nSomething else.\n\n## Custody\n\nQ59: one holder per refresh-token family.\n")
    (root / "milestones" / "Fx.milestones.org").write_text(
        "* Fx\n** FX-M0: Approval\n   The operator answers FX-Q1 and FX-Q2.\n** FX-M1: Build\n   Later.\n")
    (root / "specs" / "image.png").write_bytes(b"\x89PNG\x00FX-Q1\x00")
    (root / "specs" / "Other.md").write_text("# Other\n\nNothing here.\n")
    return root


def test_the_sections_naming_the_identifiers_come_from_the_snapshot(tmp_path):
    root = snapshot(tmp_path)
    excerpts = bfs.spec_context(root, ["FX-Q1", "Q59", "FX-M0"], max_chars=10_000)
    where = [(e.path, e.heading) for e in excerpts]
    assert ("specs/Proxy.md", "FX-Q1: standby logins") in where
    assert ("specs/Proxy.md", "Custody") in where
    assert ("milestones/Fx.milestones.org", "FX-M0: Approval") in where
    assert all(e.path != "specs/image.png" for e in excerpts)  # binary files are skipped
    assert all(e.path != "specs/Other.md" for e in excerpts)
    assert ("specs/Proxy.md", "Overview") not in where
    # The section that names the question itself comes first.
    assert (excerpts[0].path, excerpts[0].heading) == ("specs/Proxy.md", "FX-Q1: standby logins")
    assert "needs its own login" in excerpts[0].text and "Something else" not in excerpts[0].text


def test_the_excerpts_stay_within_their_budget(tmp_path):
    root = snapshot(tmp_path)
    excerpts = bfs.spec_context(root, ["FX-Q1", "Q59", "FX-M0"], max_chars=120)
    assert sum(len(e.text) for e in excerpts) <= 120
    assert excerpts and excerpts[0].heading == "FX-Q1: standby logins"


def test_the_situation_record_is_the_sessions_question_with_its_context(tmp_path):
    root = snapshot(tmp_path)
    session = bfs.find_session(bfs.parse_harvest(HARVEST), "host-a:ai:23")
    snap = bfs.Snapshot(root=root, repo="agent-harbor", revision="1541b88988d0", taken_at="2026-11-26T10:30:21Z",
                        workspace="/home/u/ws", branch="llm-ha")
    record = bfs.situation(session, session.questions[0], snap, kind="call_request")
    assert record["kind"] == "call_request" and record["urgency_reason"] is None
    inp = record["input"]
    # The session by its name, not its window id (window 4a: MiniCPM-o read "arch:ai:5.0" out as "archai50").
    assert "fallback" in inp["trigger"] and "mgr-y" in inp["trigger"] and "waiting" in inp["trigger"]
    assert "host-a:ai:23.0" not in inp["trigger"] and "host-a:ai:23.0" not in inp["what_happened"]
    assert [o["id"] for o in inp["options"]] == ["A", "B", "C"]
    assert inp["options"][0]["description"].startswith("Second login per account: The standby holds")
    assert inp["recommendation"]["option"] == "A"
    assert inp["sessions"][0]["state"] == "waiting on question FX-Q1"
    # No window id anywhere the writer sees (4b's briefs still carried "home-pc:ai:7.0" in the
    # session's facts, and the summaries repeated it): the session is named by its name.
    assert "host-a:ai:23" not in json.dumps(record)
    # The branch is given, so the writer never has to guess it (window 3a: it wrote "main").
    assert inp["repos"] == [{"name": "agent-harbor", "branch": "llm-ha", "head": "1541b88988d0",
                             "note": "read-only snapshot of /home/u/ws, taken 2026-11-26T10:30:21Z"}]
    assert any(log["source"] == "specs/Proxy.md, FX-Q1: standby logins" for log in inp["logs"])
    # The session's other questions stay out of the brief: in window 4a MiniCPM-o took one of
    # them ("Premain plan") for the next item. Only that there are others is said.
    written = json.dumps({k: inp[k] for k in ("trigger", "what_happened", "unknowns", "options")})
    assert "FX-Q2" not in written and "Hub-down" not in written  # the specs' own text may still name it
    assert any("other questions" in u for u in inp["unknowns"])
    # It is a writer input: the writer sees exactly these fields.
    import writer
    assert writer.writer_input(record) == {k: record[k] for k in ("id", "kind", "urgency_reason", "input")}
    json.dumps(record)  # serialisable as the writer sends it


def test_the_brief_is_written_with_plain_words_first_and_a_summary_that_leads_with_them(tmp_path):
    """The model step: the brief, its plain words (no identifiers), then the
    talker summary, which leads with the plain words (../brief/plain.py)."""
    from llm import Client

    replies = [
        json.dumps({"title": "Call Brief: Standby logins", "situation": "FX-Q1 asks how the standby proxy gets logins.",
                    "questions": [{"question": "How should the standby get logins?",
                                   "options": [{"label": "A", "description": "Second login per account."},
                                               {"label": "B", "description": "Shadow copy."}],
                                   "recommendation": "A", "reason": "No shared refresh token."}],
                    "expected_questions": [{"question": "What is Q59?", "answer": "One holder per token."}],
                    "facts": {"identifiers": ["FX-Q1", "Q59"], "figures": ["one holder per refresh token"]},
                    "not_known": ["The provider check (FX-M0)."]}),
        json.dumps({"situation": "If the main login proxy stops, the backup needs its own way to stay signed in.",
                    "why_it_matters": "Without it, every agent loses its logins when the main proxy is down.",
                    "options": [{"label": "A", "meaning": "You sign in once more per account for the backup."},
                                {"label": "B", "meaning": "The backup borrows a copy, which can lock everyone out."}],
                    "recommendation": "Sign in once more: nothing is shared, so nothing can break both."}),
        "This call is about the backup login proxy.",
    ]
    sent = []

    def transport(body):
        sent.append(body)
        return {"choices": [{"message": {"content": replies.pop(0)}, "finish_reason": "stop"}], "usage": {}}

    root = snapshot(tmp_path)
    session = bfs.find_session(bfs.parse_harvest(HARVEST), "host-a:ai:23")
    snap = bfs.Snapshot(root=root, repo="agent-harbor", revision="1541b88988d0", taken_at="2026-11-26T10:30:21Z",
                        workspace="/home/u/ws")
    record = bfs.situation(session, session.questions[0], snap)
    written = bfs.write(Client(transport=transport), record, "call_request", count=lambda s: len(s.split()))
    assert len(sent) == 3 and replies == []
    # Window 3a: the model's title began "Call Brief:", and the template adds its own.
    assert written.markdown.startswith("# Call brief: Standby logins\n")
    assert written.markdown.index("## In plain words") < written.markdown.index("## Situation")
    assert written.summary.index("main login proxy") < written.summary.index("This call is about")
    assert written.within_limit


def test_a_question_without_an_id_is_chosen_by_its_header():
    # The inbox experiment's items (2026-11-27): back-office-db's "Withdrawal" and
    # mcr-stege0's "Tick source" are asked with a header and no id.
    s = bfs.find_session(bfs.parse_harvest(HARVEST), "host-b:ai:5")
    assert bfs.pick_question(s, "Publisher").text == "Which staff role may publish terms?"
    assert bfs.pick_question(s, None) is s.questions[0]
    s2 = bfs.find_session(bfs.parse_harvest(HARVEST), "host-a:ai:23")
    assert bfs.pick_question(s2, "FX-Q2").header == "Hub-down mode"
    assert bfs.pick_question(s2, "hub-down mode").id == "FX-Q2"  # headers match regardless of case
    with pytest.raises(bfs.SessionError, match="does not wait on"):
        bfs.pick_question(s2, "Nothing")


def test_a_question_without_ids_is_found_by_its_code_like_terms():
    # "Tick source" and "Withdrawal" (2026-11-27) name no question ids, but they do
    # name a flag, a role and code: those find their spec sections.
    q = bfs.SessionQuestion(header="Tick source", id=None,
                            text="Compiler ticks: `ct record --tick-source compiler` counts branches. What should it do?",
                            options=[bfs.Option("Refuse by name", "The new recorder rejects --tick-source compiler.")])
    terms = bfs.identifiers(q)
    assert "--tick-source" in terms and "ct record --tick-source compiler" in terms
    w = bfs.SessionQuestion(header="Withdrawal", id=None, text="Withdrawing published terms checks no role today.",
                            options=[bfs.Option("Require partner_operator", "Withdrawal cites a partner_operator grant.")])
    assert "partner_operator" in bfs.identifiers(w)


def test_a_flag_finds_its_section(tmp_path):
    root = tmp_path / "s"
    (root / "spec").mkdir(parents=True)
    (root / "spec" / "CLI.md").write_text("# CLI\n\n## Recording\n\n`ct record --tick-source compiler` counts branches.\n"
                                          "\n## Other\n\nNothing.\n")
    excerpts = bfs.spec_context(root, ["--tick-source"], max_chars=1000)
    assert [(e.path, e.heading) for e in excerpts] == [("spec/CLI.md", "Recording")]


def test_when_no_term_is_found_the_headers_words_are_tried(tmp_path):
    # back-office-db's "Withdrawal" (2026-11-27): its one code term, partner_operator, is the
    # session's proposal, not yet in the specs; the specs do describe withdrawing terms.
    root = tmp_path / "s"
    (root / "infra").mkdir(parents=True)
    (root / "infra" / "terms.md").write_text("# Terms\n\n## Withdrawal of terms\n\nPublished terms may be withdrawn.\n")
    session = bfs.Session(window="arch:ai:5.0", name="db", manager="m", state="WAITING-QUESTION", cwd="/w",
                          questions=[bfs.SessionQuestion(header="Withdrawal", id=None,
                                                         text="Withdrawing published terms checks no role today.",
                                                         options=[bfs.Option("Require partner_operator", "A grant.")])])
    snap = bfs.Snapshot(root=root, repo="specs", revision="abc", taken_at="t", workspace="/w")
    record = bfs.situation(session, session.questions[0], snap)
    assert [log["source"] for log in record["input"]["logs"]] == ["infra/terms.md, Withdrawal of terms"]


def test_the_glossary_terms_the_brief_uses_reach_the_plain_words_writer(tmp_path):
    """The operator after window 4b (2026-11-28): the project's own terms are used
    freely. The snapshot's specs/Glossary.md gives them; only those the brief uses
    are offered to the plain-words writer."""
    from llm import Client

    replies = [
        json.dumps({"title": "Standby logins", "situation": "The Manager Agent waits on FX-Q1.",
                    "questions": [{"question": "How should the standby get logins?",
                                   "options": [{"label": "A", "description": "Second login per account."},
                                               {"label": "B", "description": "Shadow copy."}],
                                   "recommendation": "A", "reason": "No shared refresh token."}],
                    "facts": {"identifiers": ["FX-Q1"], "figures": []}}),
        json.dumps({"situation": "The Manager Agent needs a backup way to stay signed in.",
                    "why_it_matters": "Without it, every agent loses its logins.",
                    "options": [{"label": "A", "meaning": "You sign in once more per account."},
                                {"label": "B", "meaning": "The backup borrows a copy."}],
                    "recommendation": "Sign in once more."}),
        "This call is about the backup login proxy.",
    ]
    sent = []

    def transport(body):
        sent.append(body)
        return {"choices": [{"message": {"content": replies.pop(0)}, "finish_reason": "stop"}], "usage": {}}

    root = snapshot(tmp_path)
    (root / "specs").mkdir(exist_ok=True)
    (root / "specs" / "Glossary.md").write_text("# Glossary\n\n**Manager Agent**\n\n- x\n\n**Session Status**\n\n- y\n")
    assert bfs.glossary_terms(root) == ["Manager Agent", "Session Status"]
    session = bfs.find_session(bfs.parse_harvest(HARVEST), "host-a:ai:23")
    snap = bfs.Snapshot(root=root, repo="agent-harbor", revision="1541b88988d0", taken_at="2026-11-26T10:30:21Z",
                        workspace="/home/u/ws")
    written = bfs.write(Client(transport=transport), bfs.situation(session, session.questions[0], snap),
                        "call_request", count=lambda s: len(s.split()), terms=bfs.glossary_terms(root))
    plain_prompt = sent[1]["messages"][0]["content"]
    assert "Manager Agent" in plain_prompt.split("=== CALL BRIEF ===")[0]
    assert "Session Status" not in plain_prompt.split("=== CALL BRIEF ===")[0]  # not in this brief
    assert "Manager Agent" in written.summary
    # The summary writer gets them too (question 17, B): the talker speaks its words.
    assert "Manager Agent" in sent[2]["messages"][0]["content"].split("=== CALL BRIEF ===")[0]
    # The brief's term list (VUC's BG STT prompt, agreed 2026-11-28): the same terms, kept.
    assert written.terms == ["Manager Agent"]


def test_a_written_brief_is_saved_with_its_terms_privately(tmp_path):
    """brief.md, summary.txt and terms.json (the glossary terms the brief uses, for
    the call's Bulgarian STT prompt), each 0600."""
    import stat

    written = bfs.Written(markdown="# Call brief: x\n", summary="This call is about x.", tokens=5,
                          within_limit=True, terms=["Manager Agent", "Session Status"])
    bfs.save(tmp_path, written)
    assert (tmp_path / "brief.md").read_text() == "# Call brief: x\n"
    assert (tmp_path / "summary.txt").read_text() == "This call is about x."
    assert json.loads((tmp_path / "terms.json").read_text()) == ["Manager Agent", "Session Status"]
    for name in ("brief.md", "summary.txt", "terms.json"):
        assert stat.S_IMODE((tmp_path / name).stat().st_mode) == 0o600
