# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_correction_results.py: an export recomputes from T1's transcripts
and the committed code, and every kind of tampering with a copy is caught.

The T2-T4 exports here are real: correction_bench runs the committed
strategy on T1's committed transcripts (local, no endpoint). Bootstrap draws
are reduced (DRAWS) for speed; the same number is passed to build_export and
to the checker's recomputation, as a real run passes the default to both.

Doubles, and why they are justified:
- The T5 export is made with a fake model transport (llm.Client's injectable
  `transport`) whose replies the test writes: the real model's replies come
  from gpu-server-001's shared server and cannot be chosen, and only chosen
  replies can show that the checker re-parses the stored reply and catches
  an addition hidden by an edited count.
- The gpu-server-001 load probe (ssh) is replaced by a function returning a
  recorded "not probed" error: the fake model runs on no server.
- The committed exports (results/) are checked with the real checker at the
  full bootstrap count, without any double, once they exist.
"""

import copy
import json
from pathlib import Path

import check_correction_results as checker
import correction_bench as bench
import llm
import pytest

DRAWS = 200
STEM = "2026-11-23-test"
README = f"see [the run](results/{STEM}.md)"
RESULTS = Path(__file__).resolve().parent.parent / "results"


def no_ssh(host):
    """The T5 run's gpu-server-001 load probe, replaced: the test makes no ssh connection."""
    return {"host": host, "error": "not probed in a test"}


def make_export(name, client=None):
    items = bench.inputs(bench.load_t1())
    mats = bench.materials()
    if name == "t5":
        records, run = bench.correct_all("t5", items, mats, client, server_load=no_ssh)
        runs = [run]
    else:
        records, _ = bench.correct_all(name, items, mats)
        runs = [bench.time_strategy(name, items, mats)]
    return bench.build_export(name, records, runs, {"host": "test"}, DRAWS)


def check(export, md=None, readme=README):
    md = bench.markdown(export, STEM) if md is None else md
    return checker.check(export, bench.load_t1(), md, readme, STEM, DRAWS)


def echo_model():
    """Replies that join 'flush pending'-style pairs nowhere: the transcript
    back with a case change, except one known join, so that corrections exist."""
    def text_for(t):
        if "max replay batch" in t:
            return json.dumps({"corrected": t.replace("max replay batch", "MAX_REPLAY_BATCH"),
                               "corrections": [{"original_text": "max replay batch",
                                                "corrected_text": "MAX_REPLAY_BATCH"}]})
        return json.dumps({"corrected": t.upper(), "corrections": []})

    def transport(body):
        t = body["messages"][1]["content"].rsplit("Transcript: ", 1)[1]
        return {"choices": [{"message": {"content": text_for(t)}, "finish_reason": "stop"}], "usage": {}}

    return llm.Client(transport=transport, retries=0)


@pytest.fixture(scope="module")
def t4_export():
    return make_export("t4")


@pytest.fixture(scope="module")
def t5_export():
    return make_export("t5", echo_model())


def test_a_fresh_t4_export_recomputes(testlog, t4_export):
    problems = check(t4_export)
    testlog(t4_export["verdict"], problems)
    assert problems == []


def test_a_fresh_t2_and_t3_export_recompute(testlog):
    for name in ("t2", "t3"):
        e = make_export(name)
        problems = check(e)
        testlog(name, e["verdict"], problems)
        assert problems == []


def test_a_fake_model_t5_export_recomputes(testlog, t5_export):
    problems = check(t5_export)
    testlog(t5_export["verdict"], problems)
    assert problems == [] and t5_export["verdict"]["additions"] == 0


MUTATIONS = {
    "edited transcript": lambda e: e["records"][0].update(transcript=e["records"][0]["transcript"] + " x"),
    "edited corrected text": lambda e: e["records"][3].update(corrected="something else"),
    "dropped record": lambda e: e["records"].pop(5),
    "duplicated record": lambda e: e["records"].append(copy.deepcopy(e["records"][0])),
    "flipped judgment": lambda e: next(r for r in e["records"] if r["judgments"]).update(
        judgments=["false" if j != "false" else "helpful" for j in next(r for r in e["records"] if r["judgments"])["judgments"]]),
    "moved threshold": lambda e: e["thresholds"].update(delta_recall_min=0.0),
    "edited score": lambda e: e["records"][1]["score_corrected"].update(ids_hit=99),
    "edited summary": lambda e: e["summary"]["own"]["pooled"]["identifier_recall"].update(delta=0.5),
    "edited latency": lambda e: e["latency_runs"][0]["utterances"][0].update(wall_ms=[1e6] * 5),
    "missing load": lambda e: e["latency_runs"][0].pop("load_before"),
    "flipped verdict": lambda e: e["verdict"].update(verdict="KEEP" if e["verdict"]["verdict"] != "KEEP" else "DROP"),
    "other preregistration": lambda e: e.update(preregistration_sha256="0" * 64),
    "other T1 export": lambda e: e["t1_export"].update(sha256="0" * 64),
    "dropped correction": lambda e: next(r for r in e["records"] if r["corrections"])["corrections"].pop(),
}


@pytest.mark.parametrize("what", sorted(MUTATIONS))
def test_a_mutated_t4_export_is_caught(testlog, t4_export, what):
    bad = copy.deepcopy(t4_export)
    MUTATIONS[what](bad)
    problems = check(bad, md=bench.markdown(t4_export, STEM))
    testlog(what, problems)
    assert problems


def test_the_markdown_and_readme_are_checked(testlog, t4_export):
    md = bench.markdown(t4_export, STEM)
    assert check(t4_export, md=md.replace(f"**{t4_export['verdict']['verdict']}**", "**KEEP?**"))
    assert check(t4_export, md=md, readme="no link here")
    assert any("missing" in p for p in checker.check(t4_export, bench.load_t1(), None, README, STEM, DRAWS))


def test_a_hidden_t5_addition_is_caught(testlog, t5_export):
    bad = copy.deepcopy(t5_export)
    rec = bad["records"][0]
    rec["t5"]["reply"] = json.dumps({"corrected": rec["transcript"] + " please", "corrections": []})
    rec["corrected"] = rec["transcript"] + " please"
    rec["t5"]["additions"] = []  # the count hidden: the re-parse finds "please"
    problems = check(bad, md=bench.markdown(t5_export, STEM))
    testlog(problems)
    assert any("additions" in p for p in problems)


def test_an_edited_t5_reply_is_caught(testlog, t5_export):
    bad = copy.deepcopy(t5_export)
    rec = next(r for r in bad["records"] if r["corrections"])
    rec["t5"]["reply"] = json.dumps({"corrected": rec["transcript"], "corrections": []})
    assert check(bad, md=bench.markdown(t5_export, STEM))


def test_the_verdict_rules(testlog, t4_export):
    s = copy.deepcopy(t4_export["summary"])
    runs = t4_export["latency_runs"]
    s["own"]["pooled"]["identifier_recall"]["delta"] = 0.05
    s["own"]["pooled"]["false_correction_rate"] = 0.02
    fast = [{**runs[0], "utterances": [{**u, "wall_ms": [1.0] * 5, "cpu_ms": [1.0] * 5} for u in runs[0]["utterances"]]}]
    assert bench.verdict("t4", s, fast, None)["verdict"] == "KEEP"
    s["own"]["pooled"]["false_correction_rate"] = 0.021
    assert bench.verdict("t4", s, fast, None)["verdict"] == "DROP"
    s["own"]["pooled"]["false_correction_rate"] = 0.0
    loaded = [{**fast[0], "load_before": {**fast[0]["load_before"], "loadavg": [100, 100, 100], "ncpu": 16},
               "load_after": {**fast[0]["load_after"], "loadavg": [100, 100, 100], "ncpu": 16},
               "utterances": [{**u, "wall_ms": [500.0] * 5, "cpu_ms": [5.0] * 5} for u in fast[0]["utterances"]]}]
    assert bench.verdict("t4", s, loaded, None)["verdict"] == "NOT DECIDED"
    quiet = [{**fast[0], "load_before": {**fast[0]["load_before"], "loadavg": [10, 10, 10], "ncpu": 16},
              "load_after": {**fast[0]["load_after"], "loadavg": [10, 10, 10], "ncpu": 16}}]
    assert bench.verdict("t4", s, loaded + quiet, None)["decisive_run"] == 1  # the lower-load run decides
    assert bench.verdict("t4", s, loaded + quiet, None)["verdict"] == "KEEP"
    assert bench.verdict("t5", s, fast, 1)["verdict"] == "DROP"  # one addition fails T5


@pytest.mark.parametrize("name", ["t2", "t3", "t4", "t5"])
def test_the_committed_export_recomputes(testlog, name):
    found = sorted(RESULTS.glob(f"*-m4-{name}.json"))
    if not found:
        pytest.skip(f"no committed {name} export yet")
    code = checker.main([str(found[-1])])
    verdict = json.loads(found[-1].read_text())["verdict"]["verdict"]
    testlog(found[-1].name, code, verdict)
    assert code == checker.EXIT[verdict]
