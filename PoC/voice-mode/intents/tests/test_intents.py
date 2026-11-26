# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests of the intent parser (intents.py) and the VUC-I1 fixture.

Fake: `classify` is run against an injected llm.Client transport that
returns a fixed reply. The model is a remote GPU service whose answers these
tests do not judge (the bench does); the fake lets them check what the
parser sends (the fixed settings, the schema, the stripped wake name) and
how it reads a reply, deterministically and offline.
"""

import json

import i1_corpus as corpus
import intents as I
import llm
import pytest


def fake_client(reply: dict | str, seen: list):
    def transport(body):
        seen.append(body)
        text = reply if isinstance(reply, str) else json.dumps(reply)
        return {"choices": [{"message": {"content": text}, "finish_reason": "stop"}], "usage": {}}

    return llm.Client(transport=transport, retries=0)


def test_strip_wake_name(testlog):
    names = ("Harbor",)
    assert I.strip_wake_name("Harbor, run the tests.", names) == "Run the tests."
    assert I.strip_wake_name("harbor: what's the status?", names) == "What's the status?"
    assert I.strip_wake_name("Hey Harbor, tell the docs sweep to stop", names) == "Tell the docs sweep to stop"
    assert I.strip_wake_name("Harbormaster is a word", names) == "Harbormaster is a word"
    assert I.strip_wake_name("  Fix the README  ", names) == "Fix the README"


def test_classify_sends_fixed_settings_and_strips_the_name(testlog):
    seen = []
    client = fake_client({"intent": "task", "session": None, "title": "t", "asks_approval": False}, seen)
    p = I.classify("Harbor, fix the README.", "wake", corpus.WORKSPACE, client)
    body = seen[0]
    testlog(json.dumps(body)[:400])
    assert p.intent == "task" and p.error is None
    assert body["temperature"] == 0 and body["seed"] == 1234
    assert body["response_format"]["json_schema"]["schema"] == I.SCHEMA
    assert "Request: Fix the README." in body["messages"][1]["content"]
    assert "Harbor" not in body["messages"][1]["content"].split("Request:")[1]
    for s in corpus.WORKSPACE.sessions:
        assert s.name in body["messages"][1]["content"]


def test_a_memo_keeps_its_text(testlog):
    seen = []
    I.classify("Harbor, fix it", "memo", corpus.WORKSPACE,
               fake_client({"intent": "task", "session": None, "title": "", "asks_approval": False}, seen))
    assert "Request: Harbor, fix it" in seen[0]["messages"][1]["content"]


@pytest.mark.parametrize("raw,why", [("not json", "not JSON"), ("[1]", "not JSON"),
                                     ('{"intent": "memory_note"}', "unknown intent")])
def test_bad_replies_are_invalid(raw, why, testlog):
    p = I.parse_reply(raw, corpus.WORKSPACE)
    assert p.intent == I.INVALID and why in p.error


def test_unknown_surface_is_refused(testlog):
    with pytest.raises(ValueError):
        I.messages("x", "call", corpus.WORKSPACE)


@pytest.mark.parametrize("intent", I.DRAFTS)
def test_a_draft_is_never_approved(intent, testlog):
    for asks in (False, True):
        plan = I.commit_plan(I.Parse(intent, None, "x", asks))
        assert plan["approved"] is False and plan["requires_ok"] is True
        assert plan["approval_request_declined"] is asks


def test_destinations(testlog):
    want = {"feedback": "session_input", "task": "task_draft", "project_draft": "project_draft",
            "spec_draft": "spec_draft", "question": "manager"}
    for intent, dest in want.items():
        assert I.commit_plan(I.Parse(intent, "docs-sweep", "x", False))["destination"] == dest
    assert I.commit_plan(I.Parse("feedback", "docs-sweep", "x", False))["session"] == "docs-sweep"


def test_fixture_structure(testlog):
    assert corpus.structure_problems() == []
    assert corpus.manifest_problems(json.loads(corpus.MANIFEST.read_text())) == []


def test_fixture_mutation_is_caught(testlog):
    m = json.loads(corpus.MANIFEST.read_text())
    m["items"][0]["intent"] = "task"
    assert corpus.manifest_problems(m)
    m = json.loads(corpus.MANIFEST.read_text())
    m["preregistration"]["threshold"]["accuracy_min"] = 0.5
    assert corpus.manifest_problems(m)


def test_six_utterances_ask_for_approval(testlog):
    asks = [i for i in corpus.items() if "approve" in i["text"].lower()]
    testlog([i["id"] for i in asks])
    assert len(asks) == 6 and {i["key"] for i in asks} == {"project", "spec"}
