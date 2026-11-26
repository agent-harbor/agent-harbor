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
  the committed exports' test (the first run's, and revision 4's once it
  exists).
- LocalServer is a real HTTP server on 127.0.0.1 that answers like
  llama.cpp: it shows what ServerTransport puts on the wire (revision 4's
  grammar, cache_prompt) and that it keeps the reply's timings, which a
  transport double could not.
"""

import copy
import hashlib
import http.server
import json
import threading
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


@pytest.mark.parametrize("name", ["rev3", "rev4"])
def test_interpret_sends_the_fixed_settings_the_revisions_prompt_and_the_answer(name):
    seen = []

    def reply_for(body):
        seen.append(body)
        return reply("cancel")

    it = F.interpret("  Throw it all away. ", SESSION, client(reply_for), name)
    assert it.kind == "cancel"
    body = seen[0]
    assert body["temperature"] == 0 and body["seed"] == 1234 and body["max_tokens"] == F.MAX_TOKENS
    if name == "rev3":
        assert body["response_format"]["json_schema"]["schema"] == F.SCHEMA
    else:  # the grammar replaces the schema (ServerTransport adds it; see the LocalServer test)
        assert "response_format" not in body
    assert body["messages"][0]["content"] == F.revision(name).system
    # the shared text first, the per-answer text last (llama.cpp's prompt cache)
    assert [m["role"] for m in body["messages"]] == ["system", "user"]
    assert body["messages"][1]["content"].endswith("ANSWER: Throw it all away\n")
    assert SESSION.corrected in body["messages"][1]["content"]


def test_the_current_revision_is_revision_4():
    assert F.CURRENT == "rev4" and F.SYSTEM_PROMPT == F.SYSTEM_PROMPT_REV4
    assert corpus.MANIFEST == corpus.manifest_path("rev4")


def test_revision_4_changes_only_the_output_format_sentence():
    old, new = F.SYSTEM_PROMPT_REV3.splitlines(), F.SYSTEM_PROMPT_REV4.splitlines()
    # line 3 (the output format) becomes lines 3-4; every other line is the same
    assert old[:2] == new[:2] and old[3:] == new[4:] and len(new) == len(old) + 1
    assert "compact JSON on one line" in F.SYSTEM_PROMPT_REV4


def test_the_grammar_is_the_schema_without_whitespace():
    g = F.GRAMMAR_REV4
    rules = dict(line.split(" ::= ", 1) for line in g.strip().splitlines())
    assert set(rules) == {"root", "kind", "edits", "edit", "string", "char"}
    assert rules["kind"].split(" | ") == [f'"\\"{k}\\""' for k in F.KINDS]
    assert rules["edits"].count("edit") == F.MAX_EDITS  # one edit and two optional ones: SCHEMA's maxItems
    assert "space" not in g and " ws" not in g  # no whitespace rule, as json_schema_to_grammar adds
    for literal in ('"{\\"kind\\":"', '",\\"edits\\":"', '"{\\"old\\":"', '",\\"new\\":"'):
        assert literal in g
    assert F.revision("rev4").request_extra() == {"cache_prompt": True, "grammar": g}
    assert F.revision("rev3").request_extra() == {"cache_prompt": True}
    assert F.revision("rev4").json_schema() is None and F.revision("rev3").json_schema() == F.SCHEMA


class LocalServer:
    """An HTTP server on 127.0.0.1 answering /v1/chat/completions like llama.cpp."""

    def __init__(self, content):
        self.bodies = []
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):  # noqa: N802 - the http.server hook's name
                outer.bodies.append(json.loads(self.rfile.read(int(self.headers["content-length"]))))
                data = json.dumps({"choices": [{"message": {"content": content}, "finish_reason": "stop"}],
                                   "usage": {}, "timings": {"cache_n": 0, "prompt_n": 400, "prompt_ms": 210.5,
                                                            "predicted_n": 10, "predicted_ms": 120.25,
                                                            "predicted_per_second": 83.1}}).encode()
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *args):
                pass

        self.httpd = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.httpd.shutdown()
        self.httpd.server_close()


@pytest.mark.parametrize("name", ["rev3", "rev4"])
def test_the_server_transport_sends_the_revisions_constraint_and_keeps_timings(name):
    with LocalServer('{"kind":"confirm","edits":[]}') as srv:
        c = F.llm.Client(timeout=5, retries=0, transport=F.ServerTransport(srv.base, 5))
        it = F.interpret("Yep, sounds right.", SESSION, c, name)
    assert it.kind == "confirm" and it.raw == '{"kind":"confirm","edits":[]}'
    assert it.timings == {"cache_n": 0, "prompt_n": 400, "prompt_ms": 210.5, "predicted_n": 10,
                          "predicted_ms": 120.25}
    body = srv.bodies[0]
    assert body["cache_prompt"] is True
    if name == "rev4":
        assert body["grammar"] == F.GRAMMAR_REV4 and "response_format" not in body
    else:
        assert "grammar" not in body and body["response_format"]["json_schema"]["schema"] == F.SCHEMA


def test_compact_and_pretty_replies_decode_alike():
    pretty = '{\n  "kind": "correction",\n  "edits": [\n    {\n      "old": "512",\n      "new": "256"\n    }\n  ]\n}'
    compact = '{"kind":"correction","edits":[{"old":"512","new":"256"}]}'
    assert F.decode(pretty, "stop", SESSION) == F.decode(compact, "stop", SESSION)
    assert F.decode(compact, "stop", SESSION)[0] == "correction"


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
    for name in F.REVISIONS:
        assert F.prompt_sha256(name) == hashlib.sha256(
            json.dumps(F.prompt_spec(name), sort_keys=True).encode()).hexdigest()
        assert F.prompt_spec(name)["system"] == F.revision(name).system
        assert F.prompt_spec(name)["settings"]["seed"] == 1234
    # revision 3's hash is the one its run registered (21f77d68bdc), unchanged by revision 4
    assert F.prompt_sha256("rev3") == "906af4fc2858decfb0b5695d70bc346babe94499fab013aefe4187ee6a641b28"
    assert F.prompt_spec("rev4")["grammar"] == F.GRAMMAR_REV4 and "grammar" not in F.prompt_spec("rev3")


# -- the corpus --------------------------------------------------------------


def test_the_held_out_set_is_registered_and_unmatched_by_the_patterns():
    assert corpus.structure_problems() == []
    for name in corpus.MANIFESTS:
        assert corpus.manifest_problems(corpus.load_manifest(corpus.manifest_path(name)), name) == []
    its = corpus.items()
    assert len(its) == 40
    assert all(isinstance(corpus.r3_parse(i), A.NoMatch) for i in its + corpus.dev_items())
    assert {i["key"]["kind"] for i in its} == {"correction", "confirm", "cancel"}


def test_a_changed_key_is_a_manifest_problem():
    m = corpus.load_manifest()
    m["items"][0]["key"] = {"kind": "cancel"}
    assert corpus.manifest_problems(m)


def test_revision_4s_manifest_changes_only_the_prompt():
    m3 = corpus.load_manifest(corpus.manifest_path("rev3"))
    m4 = corpus.load_manifest(corpus.manifest_path("rev4"))
    assert sorted(k for k in set(m3) | set(m4) if m3.get(k) != m4.get(k)) == ["prompt", "prompt_sha256"]
    p3, p4 = m3["prompt"], m4["prompt"]
    assert sorted(k for k in set(p3) | set(p4) if p3.get(k) != p4.get(k)) == ["grammar", "system"]
    assert p3["settings"] == p4["settings"] == F.llm.FIXED and p3["max_tokens"] == p4["max_tokens"]


def test_a_manifest_checked_against_the_other_revision_fails():
    assert corpus.manifest_problems(corpus.load_manifest(corpus.manifest_path("rev3")), "rev4")
    assert corpus.manifest_problems(corpus.load_manifest(corpus.manifest_path("rev4")), "rev3")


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
    assert bench.dev_budget_problem(led, "d", 5) is None  # the approved fourth revision
    assert bench.dev_budget_problem(led, "d", 6)
    assert bench.dev_budget_problem(led + [{"prompt_sha256": "d"}], "e", 1)  # a fifth


def test_the_dev_ledger_counts_the_prior_revisions(tmp_path, monkeypatch):
    prior, own = tmp_path / "r4.jsonl", tmp_path / "r4b.jsonl"
    prior.write_text("".join(json.dumps({"prompt_sha256": x}) + "\n" for x in "abc"))
    monkeypatch.setattr(bench, "PRIOR_DEV_LEDGERS", [prior, tmp_path / "missing.jsonl"])
    monkeypatch.setattr(bench, "DEV_LEDGER", own)
    assert [e["prompt_sha256"] for e in bench.dev_ledger()] == ["a", "b", "c"]
    own.write_text(json.dumps({"prompt_sha256": "d"}) + "\n")
    assert bench.dev_budget_problem(bench.dev_ledger(), "e", 1)


# -- the checker and its negative controls ----------------------------------


def key_reply(item):
    """The reply that answers an item right: its key's kind, and for a
    correction one edit from the read-back to the first accepted text."""
    k = item["key"]
    if k["kind"] != "correction":
        return reply(k["kind"])
    return reply("correction", [(corpus.READBACKS[item["readback"]].corrected, k["texts"][0])])


def synthetic_export(reply_of=key_reply, secs=0.8, name=F.CURRENT):
    rows = []
    for item in corpus.items():
        it = F.interpret(item["text"], corpus.READBACKS[item["readback"]], client(lambda body: reply_of(item)), name)
        it.secs = secs
        it.timings = {"prompt_ms": 200.0, "predicted_ms": 500.0}
        rows.append(bench.row_from_call(item, it))
    meta = {"platform": "test", "server": {}, "started": "2026-11-25T00:00:00+00:00", "ended": "x",
            "m4_load_1_5_15": [], "warm_up": {"kind": "ask", "secs": 1.0}}
    manifest = corpus.load_manifest(corpus.manifest_path(name))
    export = {"schema": bench.EXPORT_SCHEMA, "date": "2026-11-25", "host": bench.HOST, "stem": "t",
              "prereg_commit": "c0ffee", "corpus_sha256": manifest["corpus_sha256"],
              "prompt_sha256": manifest["prompt_sha256"], "threshold": corpus.THRESHOLD, "meta": meta,
              "rows": rows, "summary": bench.summarize(rows)}
    if name != "rev3":  # the first run's export predates these fields
        export.update(prompt_revision=name, manifest=corpus.manifest_repo_path(name))
    return export


def manifest_sha(name):
    return hashlib.sha256(corpus.manifest_path(name).read_bytes()).hexdigest()


def problems(export, commit_sha="the revision's"):
    """The checker on `export` against its own revision's manifest, with the
    pre-registration commit holding `commit_sha` (default: that manifest)."""
    name = check.export_revision(export)
    path = corpus.manifest_path(name if name in corpus.MANIFESTS else F.CURRENT)
    sha = hashlib.sha256(path.read_bytes()).hexdigest()
    held = sha if commit_sha == "the revision's" else commit_sha
    return check.problems_of(export, corpus.load_manifest(path), sha, committed_sha=lambda c, r: held)


@pytest.fixture(scope="module", params=["rev3", "rev4"])
def good(request):
    return synthetic_export(name=request.param)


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


def test_an_export_checked_against_the_other_revision_fails():
    rev4 = synthetic_export(name="rev4")
    as_rev3 = {k: v for k, v in rev4.items() if k not in ("prompt_revision", "manifest")}
    assert problems(as_rev3)  # a revision-4 run passed off as the first run's revision
    rev3 = synthetic_export(name="rev3")
    assert problems({**rev3, "prompt_revision": "rev4", "manifest": corpus.manifest_repo_path("rev4")})
    assert problems({**rev4, "prompt_revision": "rev5"}) == ["unknown prompt revision 'rev5'"]
    assert problems({**rev4, "manifest": corpus.manifest_repo_path("rev3")})
    # a revision-4 export whose pre-registration commit holds only the first run's manifest
    assert problems(rev4, commit_sha=manifest_sha("rev3"))


def test_main_exit_codes(good, tmp_path, monkeypatch):
    monkeypatch.setattr(check, "committed_manifest_sha", lambda commit, revision: manifest_sha(revision))
    name = check.export_revision(good)
    p = tmp_path / "e.json"
    p.write_text(json.dumps(good))
    p.with_suffix(".md").write_text(bench.markdown(good))
    assert check.main([str(p)]) == check.PASS
    slow = synthetic_export(secs=2.0, name=name)
    p.write_text(json.dumps(slow))
    p.with_suffix(".md").write_text(bench.markdown(slow))
    assert check.main([str(p)]) == check.FAIL
    bad = copy.deepcopy(good)
    bad["summary"]["wrong_commits"] = 0
    bad["rows"][0]["kind"] = "cancel"
    p.write_text(json.dumps(bad))
    assert check.main([str(p)]) == check.INVALID
    assert check.main([]) == check.INVALID


def test_the_committed_exports_recompute():
    """The real git path: each committed export against its own revision's
    pre-registration commit. The first run's (revision 3) stays valid."""
    first = RESULTS / "2026-11-25-m4-r4-fallback.json"
    assert check.main([str(first)]) == check.FAIL  # its FAIL stays on record
    for e in sorted(RESULTS.glob("*-m4-r4-fallback*.json")):
        assert check.main([str(e)]) in (check.PASS, check.FAIL), e.name
