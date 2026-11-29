# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The real-voice comparison's scoring, plan and bars, on synthetic transcripts.

No mocks: the scoring runs on the real sentence list and terms file; the verdict runs on
summaries built from synthetic transcripts through the same functions the export uses. The
network run itself is not exercised here (it needs gpu-server-002 and the operator's takes).
"""

import json
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import realvoice as rv  # noqa: E402

S = {s["id"]: s for s in rv.sentences()}
T = rv.terms()


def test_every_term_is_in_its_sentence_and_matches_itself():
    assert sum(len(v) for v in T.values()) == 49
    assert sum(g for v in T.values() for _, g in v) == 36
    for tid, s in S.items():
        o = rv.score(s, T.get(tid, []), s["text"])
        assert o["terms_hit"] == o["terms"] and o["char_edits"] == 0 and not o["runaway"]


def test_bg_sentences_have_no_terms_and_mix_sentences_do():
    assert sorted(t for t, s in S.items() if s["kind"] == "bg") == [f"s0{i}" for i in range(1, 7)]
    assert all(T.get(t) for t, s in S.items() if s["kind"] == "mix")


@pytest.mark.parametrize("hyp, want", ids=["space", "joined", "lower", "cyrillic", "latin-miss"], argvalues=[
    ("Read Back-ът трябва да повтори решението, преди да го запишем.", "hit"),  # space for hyphen
    ("ReadBack-ът трябва да повтори решението, преди да го запишем.", "hit"),
    ("readback ът трябва да повтори решението, преди да го запишем.", "hit"),
    ("Рийдбекът трябва да повтори решението, преди да го запишем.", "cyrillic"),
    ("Read the back трябва да повтори решението, преди да го запишем.", "latin"),
])
def test_term_matching_ignores_case_hyphens_spaces_and_endings(hyp, want):
    assert rv.term_outcomes(S["s15"]["text"], hyp, T["s15"])[0]["outcome"] == want


def test_a_longer_term_does_not_also_count_as_its_prefix():
    ref = S["s27"]["text"]
    out = rv.term_outcomes(ref, "Статусът е терминал, но Terminal Outcome-ът още липсва.", T["s27"])
    assert {o["term"]: o["outcome"] for o in out} == {"Terminal": "cyrillic", "Terminal Outcome": "hit"}


def test_a_term_does_not_match_inside_a_longer_token():
    out = rv.term_outcomes(S["s14"]["text"], "CIA-то на pullrequests е червен заради eval-matrix.", T["s14"])
    assert {o["term"]: o["outcome"] for o in out}["CI"] != "hit"


def test_runaway_is_twice_the_reference():
    s = S["s02"]
    assert not rv.score(s, [], s["text"] + " " + s["text"][:10])["runaway"]
    assert rv.score(s, [], " ".join([s["text"]] * 3))["runaway"]


PREREG = {
    "seed": 7, "language": "bg", "baseline": "large-v3|hint",
    "servers": {"voice-stt": "http://a", "candidates": "http://b"},
    "models": {"large-v3": {"id": "L", "server": "voice-stt"}, "ft": {"id": "F", "server": "candidates"}},
    "prompts": {"none": None, "hint": "H"},
    "bars": {"term_recall_gain_min": 0.10, "cer_slack": 0.02, "p50_s_max": 0.8, "p95_s_max": 1.5},
    "takes_sha256": {tid: "0" * 64 for tid in S},
}


def raw_with(texts_by_condition: dict, secs: float = 0.4) -> dict:
    reqs = [{"take": t, "condition": c, "text": texts_by_condition.get(c, {}).get(t, S[t]["text"]), "secs": secs}
            for t, c in rv.plan(PREREG, list(S))]
    return {"schema": rv.SCHEMA, "requests": reqs}


def drop_terms(text: str, tid: str) -> str:
    for term, _ in T.get(tid, []):
        text = text.replace(term, "нещо")
    return text


def test_plan_is_every_take_under_every_condition_once():
    p = rv.plan(PREREG, list(S))
    assert len(p) == 30 * 4 and len(set(p)) == 120


def test_a_condition_with_more_terms_and_no_worse_cer_wins():
    worse = {t: drop_terms(S[t]["text"], t) for t in S}  # the baseline misses every term
    raw = raw_with({"large-v3|hint": worse})
    s = rv.summarize(PREREG, raw, draws=200)
    v = rv.verdict(PREREG, s, draws=200)
    assert s["large-v3|hint"]["term_recall"] == 0.0 and s["ft|hint"]["term_recall"] == 1.0
    assert v["winner"] in {"ft|hint", "ft|none", "large-v3|none"}
    assert v["judged"]["ft|hint"]["passes"]


def test_no_change_when_no_condition_beats_the_baseline():
    v = rv.verdict(PREREG, rv.summarize(PREREG, raw_with({}), draws=200), draws=200)
    assert v["winner"] is None and v["outcome"].startswith("no change")
    assert not v["judged"]["ft|hint"]["checks"]["term_recall_gain"]


def test_slow_or_runaway_conditions_fail_their_bars():
    worse = {t: drop_terms(S[t]["text"], t) for t in S}
    runaway = {t: " ".join([S[t]["text"]] * 3) for t in S}
    raw = raw_with({"large-v3|hint": worse, "ft|none": runaway})
    for r in raw["requests"]:
        if r["condition"] == "ft|hint":
            r["secs"] = 1.0
    v = rv.verdict(PREREG, rv.summarize(PREREG, raw, draws=200), draws=200)
    assert not v["judged"]["ft|hint"]["checks"]["latency"]
    assert not v["judged"]["ft|none"]["checks"]["no_runaway"]


def test_validity_flags_missing_and_failed_requests():
    raw = raw_with({})
    raw["requests"].pop()
    raw["requests"][0]["error"] = "URLError"
    raw["prereg_sha256"] = "x"
    p = rv.validity(raw, PREREG, "x")
    assert any("plan" in x for x in p) and any("failed" in x for x in p)


def test_glossary_prompt_keeps_the_hint_and_whole_names_within_the_limit():
    count = lambda s: len(s.split())  # noqa: E731 - a stand-in tokenizer for the length rule
    out = rv.glossary_prompt("Говорим на български.", ["Session Status", "Terminal Status", "Tool Invocation"], count, limit=6)
    assert out == "Говорим на български. Session Status"


def test_glossary_terms_reads_bold_term_lines(tmp_path):
    g = tmp_path / "Glossary.md"
    g.write_text("# Glossary\n\n**Session Status**\n- x\n**Finished (session status)**\n**Session Status**\n", encoding="utf-8")
    assert rv.glossary_terms(g) == ["Session Status", "Finished"]


def test_render_md_names_the_outcome():
    doc = rv.build_export({**raw_with({}), "prereg_sha256": "x", "started": "a", "finished": "b"},
                          json.dumps(PREREG).encode(), "c" * 40, draws=100)
    assert "**Outcome:**" in rv.render_md(doc)


def test_render_md_tables_keep_their_columns_with_pipes_in_condition_ids():
    doc = rv.build_export({**raw_with({}), "prereg_sha256": "x", "started": "a", "finished": "b"},
                          json.dumps(PREREG).encode(), "c" * 40, draws=100)
    rows = [ln for ln in rv.render_md(doc).splitlines() if ln.startswith("| ")]
    cols = {len(ln.replace("\\|", "").split("|")) for ln in rows}
    assert len(rows) == 2 + 4 and cols == {14}  # 12 columns between 13 bars, plus the two edges
    assert len({len(ln) for ln in rows}) == 1  # padded, as prettier writes tables
