# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_coverage.py (VUC-C1) on synthetic brief-coverage exports.

A complete, honest export passes; each change a careless or dishonest export
could carry fails with its own problem: an answered flag or an exact check
that the answer does not support, an edited summary count, a pre-registration
file other than the committed one, a missing or extra question, a brief with
Why now on a call request (or without it on an urgent call), a summary over
the token limit marked within it, a hand-edited Markdown table. The scoring
functions (normalisation, whole-word matching, Wilson interval, kappa,
nearest-rank quantiles) are checked against hand-computed values, and the
verdict against the threshold's edges (48 of 60; 12 of 12 within 4000).

Doubles, and why each is justified: the exports are synthetic, built from
the pre-registered situations with the real template.render(),
check_coverage.summarize() and markdown(). A real export needs the model on
gpu-server-001, whose answers a test cannot choose. Answers are made to
contain (or not) each question's must_contain, so the exact checks have
known outcomes.
"""

import copy
import json
import subprocess
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import check_coverage as cc  # noqa: E402
import template as tpl  # noqa: E402

SITUATIONS = cc.load_situations()


def brief_md(kind):
    why = tpl.WhyNow("production_impact", "It fails now.", "100 failures per 10 minutes.") if kind == "urgent" else None
    return tpl.render(tpl.Brief(
        title="t", kind=kind, situation="Something happened.",
        questions=[tpl.Question("Do it?", [tpl.Option("A", "yes"), tpl.Option("B", "no")], "A", "Because.")],
        facts={"figures": ["1 figure"]}, not_known=["x"], why_now=why))


def record(q, good=True):
    answer = " ".join(group[0] for group in q["must_contain"]) + " is the answer." if good else "NOT IN BRIEF"
    verdict = "correct" if good else "not_answered"
    exact = cc.exact_check(answer, q["must_contain"])
    return {"question_id": q["id"], "question": q["text"], "answer": answer, "finish_reason": "stop", "secs": 1.0,
            "grader": {"verdict": verdict, "reason": "r", "unparsed": False}, "exact": exact,
            "answered": cc.answered(verdict, exact)}


def make_export(bad=(), tokens=1200):
    """All 60 answered except the question ids in `bad`."""
    situations = []
    for s in SITUATIONS:
        prim = [record(q, q["id"] not in bad) for q in s["questions"]]
        sec = [record(q, False) for q in s["questions"]]
        situations.append({"id": s["id"], "kind": s["kind"], "brief_markdown": brief_md(s["kind"]),
                           "brief_tokens": 2000, "summary": "s", "summary_tokens": tokens, "summary_raw_tokens": 5,
                           "within_limit": tokens <= 4000, "primary": prim, "secondary": sec})
    export = {"schema": cc.SCHEMA, "situations": situations,
              "meta": {"date": "2026-11-22", "host": "m4", "endpoint": "http://x", "seed": 1234,
                       "props_start": {"model_path": "m.gguf", "build_info": "b1"},
                       "export_name": "x.json", "prereg_sha256": cc.prereg_hashes()}}
    export["summary"] = cc.summarize(export, SITUATIONS)
    return export


def problems(export, md=None):
    return cc.check(export, cc.markdown(export) if md is None else md)


def resummarize(export):
    export["summary"] = cc.summarize(export, SITUATIONS)
    return export


def test_honest_export_passes():
    e = make_export()
    assert problems(e) == []
    assert e["summary"]["answered"] == 60 and e["summary"]["passed"]


def test_threshold_edges():
    bad12 = [q["id"] for s in SITUATIONS for q in s["questions"]][:12]
    assert make_export(bad=bad12)["summary"]["passed"]  # 48 of 60
    assert not make_export(bad=bad12 + ["S12-Q5"])["summary"]["passed"]  # 47 of 60
    assert make_export(tokens=4000)["summary"]["passed"]
    over = make_export(tokens=4001)
    assert over["summary"]["summaries_within_limit"] == 0 and not over["summary"]["passed"]
    assert problems(over) == []  # an honest failing export is still a valid export


def test_one_summary_over_the_limit_fails_the_verdict():
    e = make_export()
    e["situations"][3].update(summary_tokens=4100, within_limit=False)
    resummarize(e)
    assert e["summary"]["summaries_within_limit"] == 11 and not e["summary"]["passed"]
    assert problems(e) == []


def test_answered_flag_without_support_fails():
    e = make_export()
    r = e["situations"][0]["primary"][0]
    r["answer"] = "Something else entirely."  # grader still says correct
    assert any("exact check" in p for p in problems(e))
    r["exact"] = cc.exact_check(r["answer"], SITUATIONS[0]["questions"][0]["must_contain"])
    assert any("answered=True differs" in p for p in problems(e))


def test_edited_summary_count_fails():
    e = make_export(bad=["S01-Q1"])
    e["summary"]["answered"] = 60
    assert any("summary differs" in p and "answered" in p for p in problems(e))


def test_other_preregistration_fails():
    e = make_export()
    e["meta"]["prereg_sha256"]["situations"] = "0" * 64
    assert any("pre-registration file situations" in p for p in problems(e))


def test_missing_or_extra_questions_fail():
    e = make_export()
    e["situations"][1]["primary"].pop()
    assert any("primary questions" in p for p in problems(e))
    e = make_export()
    e["situations"].pop()
    assert any("not the pre-registered" in p for p in problems(e))


def test_why_now_on_a_call_request_fails():
    e = make_export()
    s01 = e["situations"][0]
    assert s01["kind"] == "call_request"
    s01["brief_markdown"] = brief_md("urgent")
    assert any("S01: brief" in p and "not the template's" in p for p in problems(e))


def test_urgent_brief_without_why_now_fails():
    e = make_export()
    s04 = next(s for s in e["situations"] if s["id"] == "S04")
    s04["brief_markdown"] = brief_md("call_request")
    assert any("S04: brief" in p for p in problems(e))


def test_within_limit_flag_must_match_tokens():
    e = make_export()
    e["situations"][2]["summary_tokens"] = 4500  # still flagged within
    assert any("contradicts" in p for p in problems(e))


def test_hand_edited_markdown_fails():
    e = make_export()
    md = cc.markdown(e).replace("PASS", "PASS (great)")
    assert any("Markdown table" in p for p in problems(e, md))


def test_markdown_reformatted_by_prettier_still_matches():
    e = make_export()
    md = cc.markdown(e)
    padded = md.replace("| S01 | call_request |", "| S01       | call_request |").replace(
        "| --------- |", "| ------------- |") + "\n\n"
    assert padded != md and problems(e, padded) == []


def test_unknown_verdict_fails():
    e = make_export()
    e["situations"][0]["primary"][1]["grader"]["verdict"] = "mostly"
    assert any("verdict 'mostly'" in p for p in problems(e))


@pytest.mark.parametrize("answer, groups, passed", [
    ("Branch vuc-r2 onto agents.", [["vuc-r2"], ["agents"]], True),
    ("Branch vuc r2 onto the agents branch", [["vuc-r2"], ["agents"]], True),
    ("It waited 38 minutes", [["3", "three"]], False),  # whole words: 3 is not 38
    ("1,284 lines", [["1284"]], True),
    ("$0.84 in the last hour", [["0.84"]], True),
    ("version v0.6.17", [["0.6.17"]], False),  # v0 is one word; the key lists v0.6.17 where needed
    ("At 2:00 AM", [["02:00", "2:00"]], True),
    ("It‐s ses‑41d2c8", [["ses-41d2c8"]], True),
    ("NOT IN BRIEF", [["4127"]], False),
])
def test_exact_check(answer, groups, passed):
    assert cc.exact_check(answer, groups)["passed"] is passed


def test_empty_must_contain_does_not_apply():
    assert cc.exact_check("anything", []) == {"applies": False, "passed": True, "missing": []}
    assert cc.answered("correct", cc.exact_check("x", []))
    assert not cc.answered("incorrect", cc.exact_check("x", []))


def test_wilson_and_kappa_and_quantiles():
    lo, hi = cc.wilson(48, 60)
    assert round(lo, 4) == 0.6822 and round(hi, 4) == 0.8817  # by hand: centre 0.78195, half-width 0.09977
    assert cc.agreement([(True, True), (False, False)])["kappa"] == 1.0
    a = cc.agreement([(True, True), (True, False), (False, True), (False, False)])
    assert a["share"] == 0.5 and a["kappa"] == 0.0
    assert cc.spread([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]) == {"median": 5, "p10": 1, "p90": 9, "min": 1, "max": 10}


def test_bootstrap_is_deterministic():
    per = [(5, 5), (4, 5), (3, 5)] * 4
    assert cc.cluster_bootstrap(per, 2000) == cc.cluster_bootstrap(per, 2000)


def test_cli_on_files(tmp_path):
    e = make_export(bad=["S02-Q2"])
    path = tmp_path / "x.json"
    path.write_text(json.dumps(e))
    path.with_suffix(".md").write_text(cc.markdown(e))
    run = subprocess.run([sys.executable, str(HERE.parent / "check_coverage.py"), str(path)],
                         capture_output=True, text=True)
    assert run.returncode == 0, run.stdout + run.stderr
    assert "59 of 60" in run.stdout and "verdict PASS" in run.stdout
    bad = copy.deepcopy(e)
    bad["summary"]["passed"] = False
    path.write_text(json.dumps(bad))
    assert subprocess.run([sys.executable, str(HERE.parent / "check_coverage.py"), str(path)],
                          capture_output=True, text=True).returncode == 1
