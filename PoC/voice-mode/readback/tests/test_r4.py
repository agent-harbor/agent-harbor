# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R4: the model fallback (fallback.py), its held-out corpus
(r4_corpus.py), the bench's scoring (r4_bench.py) and the checker
(check_r4_results.py), with negative controls: every kind of tampering with
an export fails the checker.

Doubles, and why:
- CannedTransport stands in for gpu-server-001's llama.cpp. The unit tests
  check what the code does with a reply (decoding, the "never a confirm on
  doubt" rule, scoring, re-verification); the model itself is measured by
  the bench's run, never here, and a test must not spend the measured
  endpoint's capacity or depend on it being up.
- `committed_sha` is passed to check_r4_results.problems_of instead of
  running `git show`: the tests run before (and in) the pre-registration
  commit, whose SHA they cannot know. main()'s real git path is covered by
  the committed export's test once that export exists.
"""

import copy
import hashlib
import json
from pathlib import Path

import answers as A
import check_r4_results as check
import fallback as F
import pytest
import r4_bench as bench
import r4_corpus as corpus

RESULTS = Path(__file__).resolve().parent.parent / "results"


class CannedTransport:
    """llm.Client's transport: answers each request from `reply_for(body)`."""

    def __init__(self, reply_for):
        self.reply_for = reply_for
        self.calls = 0

    def __call__(self, body):
        self.calls += 1
        content = self.reply_for(body)
        if isinstance(content, Exception):
            raise content
        return {"choices": [{"message": {"content": content}, "finish_reason": "stop"}], "usage": {}}


def client(reply_for):
    return F.llm.Client(transport=CannedTransport(reply_for), retries=0)


def reply(kind, edits=()):
    return json.dumps({"kind": kind, "edits": [{"old": o, "new": n} for o, n in edits]})


SESSION = corpus.READBACKS["session"]


# -- decode: anything doubtful is "ask", never "confirm" --------------------


@pytest.mark.parametrize("raw,finish,want", [
    (reply("confirm"), "stop", ("confirm", "", "model")),
    (reply("cancel"), "stop", ("cancel", "", "model")),
    (reply("ask"), "stop", ("ask", "", "model")),
    (reply("correction", [("512", "256")]), "stop",
     ("correction", "Raise MAX_REPLAY_BATCH to 256 and rerun test_ledger_replay_after_crash.", "model")),
    (reply("correction", [("and rerun test_ledger_replay_after_crash", "")]), "stop",
     ("correction", "Raise MAX_REPLAY_BATCH to 512.", "model")),
])
def test_decode_reads_each_kind(raw, finish, want):
    assert F.decode(raw, finish, SESSION) == want


@pytest.mark.parametrize("raw,finish", [
    (None, None),
    (reply("confirm"), "length"),
    ("not json", "stop"),
    ('{"kind": "confirm"}', "stop"),
    ('{"kind": "confirm", "edits": [], "extra": 1}', "stop"),
    ('["confirm"]', "stop"),
    ('{"kind": "ok", "edits": []}', "stop"),
    ('{"kind": "confirm", "edits": "none"}', "stop"),
    (reply("correction"), "stop"),
    (reply("correction", [("1024", "256")]), "stop"),  # old not in the read-back
    (reply("correction", [("_", "-")]), "stop"),  # old occurs several times
    (reply("correction", [("", "x")]), "stop"),
    (reply("correction", [("512", "512")]), "stop"),  # changes nothing
    (reply("correction", [(SESSION.corrected, "")]), "stop"),  # deletes everything
    (reply("correction", [("512", "1"), ("1", "2"), ("2", "3"), ("3", "4")]), "stop"),  # too many edits
    ('{"kind": "correction", "edits": [{"old": "512"}]}', "stop"),
])
def test_decode_turns_every_unusable_reply_into_ask(raw, finish):
    kind, text, reason = F.decode(raw, finish, SESSION)
    assert (kind, text) == ("ask", "") and reason != "model"


def test_interpret_turns_an_endpoint_failure_into_ask_and_times_it():
    it = F.interpret("Make that 256.", SESSION, client(lambda body: ConnectionError("down")))
    assert it.kind == "ask" and it.reason.startswith("endpoint:") and it.raw is None and it.secs >= 0


def test_interpret_sends_the_fixed_settings_schema_and_the_answer():
    seen = []

    def reply_for(body):
        seen.append(body)
        return reply("cancel")

    it = F.interpret("  Throw it all away. ", SESSION, client(reply_for))
    assert it.kind == "cancel"
    body = seen[0]
    assert body["temperature"] == 0 and body["seed"] == 1234 and body["max_tokens"] == F.MAX_TOKENS
    assert body["response_format"]["json_schema"]["schema"] == F.SCHEMA
    assert body["messages"][0]["content"] == F.SYSTEM_PROMPT
    assert "ANSWER: Throw it all away\n" in body["messages"][1]["content"]
    assert SESSION.corrected in body["messages"][1]["content"]


def test_answer_asks_the_model_only_when_no_pattern_matches():
    c = client(lambda body: reply("confirm"))
    assert F.answer("OK.", SESSION, A.Config(), c) == ("patterns", A.Confirm())
    assert F.answer("Not 512, 256.", SESSION, A.Config(), c)[0] == "patterns"
    assert c.transport.calls == 0
    assert F.answer("Yep, sounds right.", SESSION, A.Config(), c) == ("model", A.Confirm())
    assert c.transport.calls == 1


def test_apply_a_rewrite_keeps_the_marks_it_keeps():
    rb = corpus.READBACKS["task"]
    new = F.apply(rb, F.Rewrite("Add a FTS5 fallback to the ACP bridge and store vectors in sqlite-vec."))
    assert new.corrected.startswith("Add a FTS5")
    assert [c.corrected_text for c in new.corrections] == ["ACP bridge", "sqlite-vec"]
    assert F.apply(rb, A.Cancel()) == rb


def test_the_prompt_hash_covers_the_prompt():
    assert F.prompt_sha256() == hashlib.sha256(json.dumps(F.prompt_spec(), sort_keys=True).encode()).hexdigest()
    assert F.prompt_spec()["system"] == F.SYSTEM_PROMPT and F.prompt_spec()["settings"]["seed"] == 1234


# -- the corpus --------------------------------------------------------------


def test_the_held_out_set_is_registered_and_unmatched_by_the_patterns():
    assert corpus.structure_problems() == []
    assert corpus.manifest_problems(corpus.load_manifest()) == []
    its = corpus.items()
    assert len(its) == 40
    assert all(isinstance(corpus.r3_parse(i), A.NoMatch) for i in its + corpus.dev_items())
    assert {i["key"]["kind"] for i in its} == {"correction", "confirm", "cancel"}


def test_a_changed_key_is_a_manifest_problem():
    m = corpus.load_manifest()
    m["items"][0]["key"] = {"kind": "cancel"}
    assert corpus.manifest_problems(m)


# -- scoring and the dev budget ---------------------------------------------


def test_scoring_counts_a_confirm_on_a_non_ok_as_a_wrong_commit():
    item = {"key": {"kind": "correction", "texts": ["Raise X to 256."]}}
    assert bench.score_row(item, "confirm", "") == {"right": False, "asked": False, "wrong_commit": True}
    assert bench.score_row(item, "ask", "") == {"right": False, "asked": True, "wrong_commit": False}
    assert bench.score_row(item, "correction", "raise x to 256")["right"]
    assert not bench.score_row(item, "correction", "Raise X to 255.")["right"]
    assert bench.score_row({"key": {"kind": "confirm"}}, "confirm", "")["right"]
    assert not bench.score_row({"key": {"kind": "cancel"}}, "confirm", "")["right"]


def test_dev_budget():
    led = [{"prompt_sha256": "a"}] * 5 + [{"prompt_sha256": "b"}] * 2 + [{"prompt_sha256": "c"}]
    assert bench.dev_budget_problem(led, "a", 1)
    assert bench.dev_budget_problem(led, "b", 3) is None
    assert bench.dev_budget_problem(led, "b", 4)
    assert bench.dev_budget_problem(led, "d", 1)  # a fourth revision


# -- the checker and its negative controls ----------------------------------


def key_reply(item):
    """The reply that answers an item right: its key's kind, and for a
    correction one edit from the read-back to the first accepted text."""
    k = item["key"]
    if k["kind"] != "correction":
        return reply(k["kind"])
    return reply("correction", [(corpus.READBACKS[item["readback"]].corrected, k["texts"][0])])


def synthetic_export(reply_of=key_reply, secs=0.8):
    rows = []
    for item in corpus.items():
        it = F.interpret(item["text"], corpus.READBACKS[item["readback"]], client(lambda body: reply_of(item)))
        it.secs = secs
        it.timings = {"prompt_ms": 200.0, "predicted_ms": 500.0}
        rows.append(bench.row_from_call(item, it))
    meta = {"platform": "test", "server": {}, "started": "2026-11-25T00:00:00+00:00", "ended": "x",
            "m4_load_1_5_15": [], "warm_up": {"kind": "ask", "secs": 1.0}}
    manifest = corpus.load_manifest()
    return {"schema": bench.EXPORT_SCHEMA, "date": "2026-11-25", "host": bench.HOST, "stem": "t",
            "prereg_commit": "c0ffee", "corpus_sha256": manifest["corpus_sha256"],
            "prompt_sha256": manifest["prompt_sha256"], "threshold": corpus.THRESHOLD, "meta": meta,
            "rows": rows, "summary": bench.summarize(rows)}


MANIFEST_SHA = hashlib.sha256(corpus.MANIFEST.read_bytes()).hexdigest()


def problems(export, commit_sha=MANIFEST_SHA):
    return check.problems_of(export, corpus.load_manifest(), MANIFEST_SHA, committed_sha=lambda c: commit_sha)


@pytest.fixture(scope="module")
def good():
    return synthetic_export()


def test_an_honest_export_recomputes_and_passes(good, tmp_path):
    assert problems(good) == []
    assert good["summary"]["meets_threshold"] and good["summary"]["right"] == 40
    p = tmp_path / "e.json"
    p.write_text(json.dumps(good))
    assert check.markdown_problem(p, good) is not None  # no markdown yet
    p.with_suffix(".md").write_text(bench.markdown(good))
    assert check.markdown_problem(p, good) is None


def test_an_honest_export_below_the_threshold_is_valid_and_fails():
    slow = synthetic_export(secs=2.0)
    assert problems(slow) == [] and not slow["summary"]["meets_threshold"]
    asks = synthetic_export(reply_of=lambda item: reply("ask"))
    assert problems(asks) == [] and asks["summary"]["share_asked"] == 1.0


def mutate(good, fn):
    bad = copy.deepcopy(good)
    fn(bad)
    return problems(bad)


@pytest.mark.parametrize("name,fn", [
    ("flipped decision", lambda e: e["rows"][16].update(kind="confirm")),
    ("flipped verdict", lambda e: e["rows"][16].update(right=False)),
    ("hidden wrong commit", lambda e: e["rows"][20].update(
        raw=reply("confirm"), kind="confirm", out="", reason="model")),
    ("edited raw reply", lambda e: e["rows"][20].update(raw=reply("ask"))),
    ("edited corrected text", lambda e: e["rows"][21].update(out="something else")),
    ("reworded answer", lambda e: e["rows"][0].update(answer="Yeah.")),
    ("changed key", lambda e: e["rows"][0].update(key={"kind": "cancel"})),
    ("dropped row", lambda e: e["rows"].pop(3)),
    ("reordered rows", lambda e: e["rows"].reverse()),
    ("faked failure", lambda e: e["rows"][1].update(raw=None)),
    ("faster than the server", lambda e: e["rows"][2].update(secs=0.3)),
    ("negative latency", lambda e: e["rows"][2].update(secs=-1)),
    ("loosened threshold", lambda e: e.update(threshold={**corpus.THRESHOLD, "latency_p90_max_s": 3.0})),
    ("inflated summary", lambda e: e["summary"].update(right=41)),
    ("other corpus hash", lambda e: e.update(corpus_sha256="0" * 64)),
    ("other prompt hash", lambda e: e.update(prompt_sha256="0" * 64)),
    ("other host", lambda e: e.update(host="m1-mini")),
])
def test_each_tampering_fails_the_checker(good, name, fn):
    assert mutate(good, fn), name


def test_a_slow_row_hidden_by_editing_latency_changes_the_summary(good):
    bad = copy.deepcopy(good)
    for r in bad["rows"]:
        r["secs"] = 3.0
    assert problems(bad)  # the stored summary no longer recomputes


def test_another_pre_registration_commit_fails(good):
    assert problems(good, commit_sha="f" * 64)
    assert problems(good, commit_sha=None)


def test_main_exit_codes(good, tmp_path, monkeypatch):
    monkeypatch.setattr(check, "committed_manifest_sha", lambda commit: MANIFEST_SHA)
    p = tmp_path / "e.json"
    p.write_text(json.dumps(good))
    p.with_suffix(".md").write_text(bench.markdown(good))
    assert check.main([str(p)]) == check.PASS
    slow = synthetic_export(secs=2.0)
    p.write_text(json.dumps(slow))
    p.with_suffix(".md").write_text(bench.markdown(slow))
    assert check.main([str(p)]) == check.FAIL
    bad = copy.deepcopy(good)
    bad["summary"]["wrong_commits"] = 0
    bad["rows"][0]["kind"] = "cancel"
    p.write_text(json.dumps(bad))
    assert check.main([str(p)]) == check.INVALID
    assert check.main([]) == check.INVALID


def test_the_committed_export_recomputes():
    exports = sorted(RESULTS.glob("*-m4-r4-fallback.json"))
    if not exports:
        pytest.skip("no measured export committed yet")
    for e in exports:
        assert check.main([str(e)]) in (check.PASS, check.FAIL)
