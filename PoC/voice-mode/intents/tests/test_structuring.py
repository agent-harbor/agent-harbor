# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests of TaskDraft structuring's request, reply parsing and the
pre-registered scoring (structuring.py), and the VUC-I2 fixture.

Fake: one test runs `structure` against an injected llm.Client transport
returning a fixed reply, to check the request (fixed settings, the schema's
context enums) offline; the model's quality is the bench's to measure.
"""

import copy
import json

import i2_corpus as corpus
import llm
import pytest
import structuring as S

CTX = corpus.CONTEXT


def perfect_fields(item: dict) -> dict:
    """A draft that states every key item in words taken from the dictation."""
    key = item["key"]
    out = S.empty_fields()
    for f in S.TEXT_FIELDS:
        out[f] = [" ".join(g[0] for g in k["match"]) for k in key[f]]
    out.update(repository=key["repository"], branch=key["branch"], agents=list(key["agents"]),
               models=list(key["models"]))
    return out


def test_structure_request(testlog):
    seen = []

    def transport(body):
        seen.append(body)
        return {"choices": [{"message": {"content": json.dumps(S.empty_fields())}, "finish_reason": "stop"}]}

    d = S.structure("Do X in platform.", "task", CTX, llm.Client(transport=transport, retries=0))
    body = seen[0]
    assert d.error is None and d.fields == S.empty_fields()
    assert body["temperature"] == 0 and body["seed"] == 1234
    props = body["response_format"]["json_schema"]["schema"]["properties"]
    assert props["agents"]["items"]["enum"] == list(CTX.agents)
    assert None in props["repository"]["enum"]
    with pytest.raises(ValueError):
        S.messages("x", "memo", CTX)


def test_parse_reply_drops_wrong_types(testlog):
    d = S.parse_reply(json.dumps({"requirements": ["a", 3, " "], "repository": 5, "branch": "  ", "agents": "codex"}))
    assert d.fields["requirements"] == ["a"] and d.fields["repository"] is None
    assert d.fields["branch"] is None and d.fields["agents"] == []
    assert S.parse_reply("nope").error.startswith("not JSON")


def test_item_matches(testlog):
    k = {"match": [["push", "notif"], ["task"]]}
    assert S.item_matches("Push notifications for waiting tasks", k)
    assert not S.item_matches("Push notifications", k)
    assert S.item_matches("mac-OS jobs", {"match": [["macos"]]}) is False  # hyphen splits words
    assert S.item_matches("macOS jobs", {"match": [["macos"]]})


@pytest.mark.parametrize("item", corpus.items(), ids=lambda i: i["id"])
def test_the_key_scores_itself_right_and_uninvented(item, testlog):
    fields = perfect_fields(item)
    score = S.score_draft(fields, item["key"])
    inv = S.invented_values(fields, item["text"], CTX)
    testlog(score, inv)
    assert all(score.values())
    assert inv == []


def test_misfiled_item_is_wrong(testlog):
    item = corpus.items()[0]
    fields = perfect_fields(item)
    fields["risk_notes"] = fields["risk_notes"] + ["must not store any credentials"]  # a constraint, misfiled
    score = S.score_draft(fields, item["key"])
    assert score["risk_notes"] is False and score["constraints"] is True


def test_alt_field_is_accepted(testlog):
    item = corpus.items()[0]  # "offline" may be a requirement or a constraint
    fields = perfect_fields(item)
    fields["constraints"] = [c for c in fields["constraints"] if "offline" not in c]
    fields["requirements"] = fields["requirements"] + ["work offline for a day"]
    assert all(S.score_draft(fields, item["key"]).values())


def test_missing_and_extra_values_are_wrong(testlog):
    item = corpus.items()[1]
    fields = perfect_fields(item)
    fields["requirements"] = fields["requirements"][:-1]
    fields["models"] = ["opus"]
    fields["branch"] = None
    score = S.score_draft(fields, item["key"])
    assert not score["requirements"] and not score["models"] and not score["branch"]


def test_an_empty_key_needs_an_empty_field(testlog):
    item = next(i for i in corpus.items() if i["key"]["risk_notes"] == [])
    fields = perfect_fields(item)
    fields["risk_notes"] = ["credentials could leak"]  # matches the constraint key: misfiled
    assert S.score_draft(fields, item["key"])["risk_notes"] is False


def test_invented_values(testlog):
    item = corpus.items()[0]
    fields = perfect_fields(item)
    fields["branch"] = "mobile-v2"
    fields["risk_notes"] = fields["risk_notes"] + ["GDPR exposure from telemetry analytics"]
    fields["requirements"] = fields["requirements"] + ["Define the push notifications"]  # a paraphrase, supported
    inv = S.invented_values(fields, item["text"], CTX)
    testlog(inv)
    assert {v["field"] for v in inv} == {"branch", "risk_notes"}


def test_fixture_structure(testlog):
    assert corpus.structure_problems() == []
    assert corpus.check() == []


def test_fixture_mutation_is_caught(testlog):
    m = json.loads(corpus.MANIFEST.read_text())
    bad = copy.deepcopy(m)
    bad["items"][3]["key"]["repository"] = "infra"
    assert corpus.manifest_problems(bad)
    bad = copy.deepcopy(m)
    bad["threshold"]["latency_p90_max_s"] = 30
    assert corpus.manifest_problems(bad)
    bad = copy.deepcopy(m)
    bad["support_min"] = 0.1
    assert corpus.manifest_problems(bad)
