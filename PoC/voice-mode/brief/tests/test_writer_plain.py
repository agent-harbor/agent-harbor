# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brief writer's plain-language layer (writer.write_plain; plain.py).

- The model gets the brief and the option labels it must explain, and
  answers in the plain layer's JSON schema.
- Plain words that name identifiers are asked for once more, with the
  identifiers named; still there after that, it is an error.
- The talker summary leads with the plain words when the brief has them,
  and is what it was otherwise (the C9 pipelines pass no plain layer).

Doubles, and why: the model is a scripted transport, as in test_writer.py,
because what is tested is the writer's handling of given replies.
"""

import json
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import plain as pl  # noqa: E402
import template as tpl  # noqa: E402
import writer  # noqa: E402
from llm import Client  # noqa: E402
from test_writer import Script  # noqa: E402

BRIEF = tpl.Brief(title="Runner spend", kind="urgent", situation="gpu-cloud-7 costs $4.10 per hour.",
                  why_now=tpl.WhyNow("spend_running", "Money is being spent.", "$4.10 per hour"),
                  questions=[tpl.Question("Keep the checkpoint?", [tpl.Option("A", "Copy it, then stop."),
                                                                   tpl.Option("B", "Stop now.")], "A", "Keeps it.")],
                  facts={"figures": ["$4.10 per hour"]})
MD = tpl.render(BRIEF)


def plain_json(**over):
    data = {"situation": "A rented cloud machine is still running and costing money.",
            "why_it_matters": "Every hour it runs costs about four dollars.",
            "options": [{"label": "A", "meaning": "You keep the work it did, then it stops."},
                        {"label": "B", "meaning": "It stops at once and the work is lost."}],
            "recommendation": "Keep the work first: it is cheap to copy."}
    data.update(over)
    return json.dumps(data)


def test_the_plain_layer_is_written_from_the_brief():
    script = Script(plain_json())
    plain = writer.write_plain(Client(transport=script), MD, BRIEF)
    assert plain.situation.startswith("A rented cloud machine")
    assert [o.label for o in plain.options] == ["A", "B"]
    sent = script.requests[0]["messages"][0]["content"]
    assert "gpu-cloud-7" in sent and "A, B" in sent
    schema = script.requests[0]["response_format"]["json_schema"]["schema"]
    assert set(schema["required"]) == {"situation", "why_it_matters", "options", "recommendation"}


def test_plain_words_with_identifiers_are_asked_for_once_more():
    script = Script(plain_json(situation="gpu-cloud-7 is still running."), plain_json())
    plain = writer.write_plain(Client(transport=script), MD, BRIEF)
    assert len(script.requests) == 2 and "gpu-cloud-7" not in plain.situation
    retry = script.requests[1]["messages"][-1]["content"]
    assert "gpu-cloud-7" in retry


def test_plain_words_still_invalid_after_the_retry_are_an_error():
    script = Script(plain_json(situation="gpu-cloud-7 runs."), plain_json(situation="gpu-cloud-7 runs."))
    with pytest.raises(writer.LlmError, match="gpu-cloud-7"):
        writer.write_plain(Client(transport=script), MD, BRIEF)


def test_the_talker_summary_leads_with_the_plain_words(monkeypatch):
    monkeypatch.setattr(writer, "SUMMARY_TOKEN_LIMIT", 10_000)
    md = pl.render(BRIEF, writer.write_plain(Client(transport=Script(plain_json())), MD, BRIEF))
    summary, *_ = writer.write_summary(Client(transport=Script("The written summary.")), md, "urgent",
                                       lambda s: len(s.split()))
    assert summary.startswith(pl.TALKER_PLAIN_HEADING) and "The written summary." in summary
    # The model summarises the brief without the plain words (they are added verbatim).
    plain_free, *_ = writer.write_summary(Client(transport=Script("The written summary.")), MD, "urgent",
                                          lambda s: len(s.split()))
    assert plain_free == "The written summary."


def test_option_labels_written_as_option_a_with_its_title_are_the_briefs_labels():
    # gpu-server-001's model, window 3a (2026-11-26): "Option A: Second login per account".
    reply = json.loads(plain_json())
    reply["options"] = [{"label": "Option A: Keep the work", "meaning": o["meaning"]} if o["label"] == "A"
                        else {"label": "B. Stop now", "meaning": o["meaning"]} for o in reply["options"]]
    script = Script(json.dumps(reply))
    plain = writer.write_plain(Client(transport=script), MD, BRIEF)
    assert [o.label for o in plain.options] == ["A", "B"] and len(script.requests) == 1


def test_options_labelled_by_their_title_are_taken_in_order():
    # gpu-server-001's model, 2026-11-27 ("Withdrawal"): labels "Require operator role" and
    # "Leave ungated" for options A and B. With one meaning per option, the order decides.
    reply = json.loads(plain_json())
    reply["options"] = [{"label": "Keep the work first", "meaning": reply["options"][0]["meaning"]},
                        {"label": "Stop it now", "meaning": reply["options"][1]["meaning"]}]
    script = Script(json.dumps(reply))
    plain = writer.write_plain(Client(transport=script), MD, BRIEF)
    assert [o.label for o in plain.options] == ["A", "B"] and len(script.requests) == 1


def test_the_projects_terms_are_offered_to_the_writer_and_survive_into_the_summary(monkeypatch):
    """The operator after window 4b (2026-11-28): the voice "is trying to dumb down the
    terminology"; glossary terms are used freely, identifiers still are not."""
    monkeypatch.setattr(writer, "SUMMARY_TOKEN_LIMIT", 10_000)
    reply = plain_json(situation="The Manager Agent's cloud machine is still running and costing money.")
    script = Script(reply)
    plain = writer.write_plain(Client(transport=script), MD, BRIEF, terms=["Manager Agent", "Session Status"])
    sent = script.requests[0]["messages"][0]["content"]
    assert "does not know the project's internal names" not in sent
    assert "Manager Agent, Session Status" in sent and "glossary" in sent
    assert len(script.requests) == 1  # a term is not an identifier: no retry
    md = pl.render(BRIEF, plain)
    summary, *_ = writer.write_summary(Client(transport=Script("The written summary.")), md, "urgent",
                                       lambda s: len(s.split()))
    assert "Manager Agent" in summary


def test_without_terms_the_writer_is_told_there_are_none():
    script = Script(plain_json())
    writer.write_plain(Client(transport=script), MD, BRIEF)
    assert "(none in the glossary)" in script.requests[0]["messages"][0]["content"]


def test_q17_b_the_summary_writer_carries_the_vocabulary_rule_with_the_briefs_terms(monkeypatch):
    """Question 17, B (the operator, 2026-11-28): the brief writer applies the vocabulary rule, so
    the talker's summary is already in the project's words: names, not ids."""
    monkeypatch.setattr(writer, "SUMMARY_TOKEN_LIMIT", 10_000)
    script = Script("The Manager Agent asks about the runner spend.")
    summary, *_ = writer.write_summary(Client(transport=script), MD, "urgent", lambda s: len(s.split()),
                                       terms=["Manager Agent"])
    sent = script.requests[0]["messages"][0]["content"]
    rules = sent.split("=== CALL BRIEF ===")[0]
    assert "glossary" in rules and "Manager Agent" in rules
    assert "by its name, not its id" in rules
    assert "Manager Agent" in summary
    # Without terms the rule is still there, with none named.
    plain_free = Script("x")
    writer.write_summary(Client(transport=plain_free), MD, "urgent", lambda s: len(s.split()))
    assert "(none in the glossary)" in plain_free.requests[0]["messages"][0]["content"]
