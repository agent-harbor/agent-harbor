# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The corpus and the STT prompt, on the real committed files. No stubs."""

import json
import unicodedata

import pytest

import bench
import corpus
import fixture
import realvoice


def test_sets_counts_and_order():
    ts = corpus.texts()
    assert [t["set"] for t in ts] == [s for s in corpus.SETS for _ in range(corpus.COUNTS[s])]
    assert len(ts) == 100 and len({t["id"] for t in ts}) == 100
    assert corpus.problems() == []
    assert sum(1 for t in ts if t["set"] in corpus.NON_STRESS) == 80


def test_texts_are_the_sources_as_written():
    ts = {t["id"]: t for t in corpus.texts()}
    mono = [it for it in fixture.items() if it["set"] == "mono"]
    assert [ts[it["id"]]["text"] for it in mono] == [it["ref"] for it in mono]
    sents = {s["id"]: s for s in realvoice.sentences()}
    assert [t["id"] for t in ts.values() if t["set"] == "everyday"] == [f"s0{i}" for i in range(1, 7)]
    for t in ts.values():
        if t["set"] in ("everyday", "mixed"):
            assert t["text"] == sents[t["id"]]["text"]
        if t["set"] == "mixed":
            assert [tuple(x) for x in t["terms"]] == realvoice.terms()[t["id"]]
    assert ts["e01"]["feeling"] == "joy" and ts["q01"]["intent"] == "when"
    assert ts["p01-0"]["text"] == "Голяма вълна заля брега."
    assert ts["p01-1"]["stress_key"] == {"pair": "p01", "reading": 1, "word": "вълна", "stress": "вълна́",
                                         "meaning": "wool"}


def test_no_text_carries_marks_or_tags():
    for t in corpus.texts():
        assert corpus.ACUTE not in t["text"] and "<|" not in t["text"]


def test_stress_marked_texts():
    sec = corpus.secondary_texts()
    assert len(sec) == 20 and all(s["set"] == corpus.SECONDARY_SET for s in sec)
    for s in sec:
        assert s["text"].count(corpus.ACUTE) == 1
        assert s["text"].replace(corpus.ACUTE, "") == s["ref"]
        i = s["text"].index(corpus.ACUTE)
        assert s["text"][i - 1] in "аеиоуъюя"
        assert unicodedata.normalize("NFC", s["text"]) == s["text"]
    assert sec[0]["text"] == "Голяма въ́лна заля брега."
    assert sec[3]["text"] == "Нямам нито пара́ в джоба си."


@pytest.mark.parametrize("word, accented, sentence", [
    ("пара", "па́ра́", "Нямам пара."),        # two marks
    ("пара", "п́ара", "Нямам пара."),          # the mark after a consonant
    ("пара", "па́ра", "Пара и пара."),         # twice in the sentence (case-sensitive: once) -> ok below
    ("пара", "ко́ли", "Нямам пара."),          # another word
])
def test_mark_stress_refuses_what_is_not_one_mark_on_one_word(word, accented, sentence):
    if sentence == "Пара и пара.":
        assert corpus.mark_stress(sentence, word, accented) == "Пара и па́ра."
        with pytest.raises(ValueError):
            corpus.mark_stress("пара и пара.", word, accented)
        return
    with pytest.raises(ValueError):
        corpus.mark_stress(sentence, word, accented)


def test_jobs_add_the_secondary_set_only_for_omni_bg():
    assert len(corpus.jobs("omni-bg")) == 120 and len(corpus.jobs("zonos")) == 100
    assert corpus.jobs("omni-bg")[100]["id"] == "p01-0-marked"


def test_glossary_prompt_is_the_adopted_one():
    prereg = json.loads((corpus.VOICE / "bulgarian" / "realvoice" / "prereg.json").read_text())
    assert bench.glossary_prompt() == prereg["prompts"]["glossary"]
