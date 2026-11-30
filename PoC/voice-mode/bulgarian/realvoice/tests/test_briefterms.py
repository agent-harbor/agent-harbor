# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brief-terms comparison's briefs, prompts and bars, on the registered data and on
synthetic transcripts. No mocks; the network run is not exercised (it needs gpu-server-002)."""

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import briefterms as bt  # noqa: E402
import realvoice as rv  # noqa: E402

PRE = json.loads(bt.PREREG.read_text(encoding="utf-8"))
S = {s["id"]: s for s in rv.sentences()}
T = rv.terms()
NAMES = [f"Name {i}" for i in range(60)]


def test_on_briefs_hold_the_sentences_terms_and_off_briefs_none_of_them():
    for tid, b in PRE["briefs"].items():
        own = {bt._key(t) for t, _ in T.get(tid, [])}
        assert len(b["on"]) == len(b["off"]) == 12
        assert own <= {bt._key(x) for x in b["on"]}
        assert not own & {bt._key(x) for x in b["off"]}


def test_the_brief_rule_is_deterministic_per_take():
    a = bt.briefs(NAMES, ["s07", "s15"], 1)
    assert a == bt.briefs(NAMES, ["s07", "s15"], 1)
    assert a["s07"] == bt.briefs(NAMES, ["s07"], 1)["s07"]  # a take's brief ignores the others


def test_registered_prompts_follow_the_prompt_rule():
    hint = PRE["glossary_prompt"].split(" Session Status")[0]
    for tid, b in PRE["briefs"].items():
        for sc in ("on", "off"):
            assert PRE["prompts"][tid][f"B-{sc}"] == bt.brief_prompt(hint, b[sc])
            assert PRE["prompts"][tid][f"BG-{sc}"].startswith(PRE["prompts"][tid][f"B-{sc}"])


def test_filled_prompt_skips_brief_terms_and_stops_at_the_limit():
    out = bt.filled_prompt("H", ["Name 1"], ["Name 1", "Name 2", "Name 3"], lambda s: len(s.split()), limit=5)
    assert out == "H Name 1, Name 2"


def raw_with(texts: dict, secs: float = 0.5) -> dict:
    reqs = [{"take": t, "condition": c, "text": texts.get(c, {}).get(t, S[t]["text"]), "secs": secs}
            for t, c in bt.plan(PRE)]
    return {"schema": bt.SCHEMA, "requests": reqs}


def drop(tid):
    text = S[tid]["text"]
    for term, _ in T.get(tid, []):
        text = text.replace(term, "нещо")
    return text


def test_a_brief_prompt_that_wins_on_brief_without_losing_off_brief_passes():
    worse = {t: drop(t) for t in S}
    s = bt.summarize(raw_with({"G": worse}), draws=200)
    v = bt.verdict(PRE, s, draws=200)
    assert v["judged"]["B"]["passes"] and v["winner"] in {"B", "BG"}


def test_losing_off_brief_fails_its_bar():
    worse = {t: drop(t) for t in S}
    v = bt.verdict(PRE, bt.summarize(raw_with({"G": {}, "B-off": worse}), draws=200), draws=200)
    assert not v["judged"]["B"]["checks"]["off_brief_loss"] and v["judged"]["B"]["checks"]["cer"] is False


def test_equal_results_keep_the_glossary_prompt():
    v = bt.verdict(PRE, bt.summarize(raw_with({}), draws=200), draws=200)
    assert v["winner"] is None and v["outcome"].startswith("no change")


def test_render_md_tables_are_lint_clean():
    doc = bt.build_export({**raw_with({}), "prereg_sha256": "x"}, json.dumps(PRE).encode(), "c" * 40, draws=100)
    rows = [ln for ln in bt.render_md(doc).splitlines() if ln.startswith("| ")]
    assert rows and all("|" in r for r in rows)
