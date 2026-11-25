# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The four correction strategies (VUC-T2..T5) and their shared primitives,
against the rules in ../preregistration.md.

The local strategies (T2-T4) are tested with no doubles, on short material
and transcripts written here (not the corpus's, so that no test encodes an
expected corpus result) and, for the no-leakage rule, on T1's real inputs.

Doubles, and why they are justified:
- T5's model is replaced by a transport that returns a reply the test
  writes (llm.Client's injectable `transport`, the hook C1's tests use).
  The real endpoint is gpu-server-001's shared llama.cpp server: its replies
  are not ours to choose, and only chosen replies can show that a reply
  adding a word, a correction of text the transcript lacks, or a reply that
  is not JSON is handled as pre-registered.
"""

import json

import common
import compound_terms as t4
import context_aware as t3
import contextual_pass as t5
import correction_bench as bench
import llm
import pytest
import vocabulary_matching as t2

MATERIAL = [
    "class FrameCache:  # holds frame_buffer_size frames",
    "def flush_pending(self) -> None: self.request('flush')",
    "file: render/frame_cache.py  branch: fix/frame-cache-race",
    "MAX_FRAME_COUNT = 64",
]


def check_spans(res):
    for c in res.corrections:
        a, b = c.original_span
        x, y = c.corrected_span
        assert res.original[a:b] == c.original_text
        assert res.corrected[x:y] == c.corrected_text


# ---------------------------------------------------------------- primitives


def test_tokens_keep_offsets_and_strip_punctuation(testlog):
    text = 'Open "frame_cache.py", then run.'
    toks = common.tokens(text)
    testlog(toks)
    assert [t.core for t in toks] == ["Open", "frame_cache.py", "then", "run"]
    t = toks[1]
    assert text[t.core_start:t.core_end] == "frame_cache.py" and t.leading_punct and t.trailing_punct


def test_norm_and_levenshtein(testlog):
    assert common.norm("Voice-Read_Back.md") == "voicereadbackmd"
    assert common.lev("kitten", "sitting") == 3
    assert common.lev("kitten", "sitting", 2) == 3  # above the limit: limit + 1
    assert common.lev("abc", "abd", 2) == 1


def test_metaphone_follows_the_published_rules(testlog):
    m = common.metaphone
    testlog(m("cashstore"), m("cachestore"), m("scream"), m("screen"))
    assert m("cashstore") == m("cachestore")  # SH and CH both X
    assert m("Smith") == m("Smyth")
    assert m("phone") == "FN" and m("knee") == "N" and m("wright") == "RT"
    assert m("scream") != m("screen")
    assert m("") == "" and m("2024") == ""


def test_context_terms_are_identifier_like_with_path_components(testlog):
    terms = common.context_terms(MATERIAL)
    testlog(terms)
    assert "FrameCache" in terms and "frame_buffer_size" in terms and "MAX_FRAME_COUNT" in terms
    assert "render/frame_cache.py" in terms and "frame_cache.py" in terms and "render" in terms
    assert "holds" not in terms  # an ordinary word is not a term


def test_build_result_drops_case_only_edits_and_rejects_overlaps(testlog):
    r = common.build_result("open frame cache", [common.Edit(0, 4, "Open", 1, "vocabulary")])
    assert r.corrections == [] and r.corrected == "open frame cache"
    with pytest.raises(ValueError):
        common.build_result("abcdef", [common.Edit(0, 3, "x", 1, "vocabulary"), common.Edit(2, 4, "y", 1, "vocabulary")])


# ---------------------------------------------------------------- T2


def test_t2_fixes_separators_edit_distance_and_sound(testlog):
    k = t2.corrector(MATERIAL)
    res = k.correct("Does FrameCash read frame-buffer-size in framecache.py?")
    testlog(res.as_dict())
    got = {c.original_text: (c.corrected_text, c.source) for c in res.corrections}
    assert got["FrameCash"] == ("FrameCache", "vocabulary")  # Levenshtein 1
    assert got["frame-buffer-size"] == ("frame_buffer_size", "vocabulary")  # separators only
    assert got["framecache.py"] == ("frame_cache.py", "vocabulary")
    assert res.corrected.endswith("frame_cache.py?")  # the punctuation is kept
    check_spans(res)


def test_t2_phonetic_match(testlog):
    res = t2.corrector(["class CacheStore: ..."]).correct("the kashstoor is full")
    testlog(res.as_dict())
    assert [(c.corrected_text, c.source) for c in res.corrections] == [("CacheStore", "phonetic")]


def test_t2_leaves_exact_short_and_common_words_alone(testlog):
    k = t2.corrector(MATERIAL + ["self.render_count"])
    for text in ("framecache is FRAMECACHE", "the self file", "run it now"):
        res = k.correct(text)
        testlog(text, res.as_dict())
    assert k.correct("FRAMECACHE").corrections == []  # case only: not emitted
    assert k.correct("open the file").corrections == []


def test_t2_abstains_when_two_terms_tie(testlog):
    k = t2.corrector(["frame_cash frame_cast"])
    res = k.correct("frame-cass")  # Levenshtein 1 from both after the separator: ambiguous
    testlog(res.as_dict())
    assert res.corrections == []


# ---------------------------------------------------------------- T4


def test_t4_joins_spoken_compounds(testlog):
    res = t4.corrector(MATERIAL).correct("Set max frame count, then call flush pending on frame cache dot py.")
    testlog(res.as_dict())
    assert [c.corrected_text for c in res.corrections] == ["MAX_FRAME_COUNT", "flush_pending", "frame_cache.py"]
    assert res.corrected == "Set MAX_FRAME_COUNT, then call flush_pending on frame_cache.py."
    check_spans(res)


def test_t4_does_not_join_across_punctuation_or_ambiguity(testlog):
    k = t4.corrector(MATERIAL + ["CappedItem capped_item"])
    assert k.correct("flush, pending").corrections == []
    assert k.correct("open capped item").corrections == []  # two terms with that form: strategy 2's
    assert k.correct("dot frame cache").corrections[0].original_text == "frame cache"


def test_t4_prefers_the_longest_span(testlog):
    k = t4.corrector(["fix/frame-cache-race FrameCache"])
    res = k.correct("push fix slash frame cache race")
    testlog(res.as_dict())
    assert [c.corrected_text for c in res.corrections] == ["fix/frame-cache-race"]


# ---------------------------------------------------------------- T3


def test_t3_acts_only_on_ambiguous_sites_and_uses_the_context(testlog):
    material = ["def capped_item(snap, limit): return items under the limit", "class CappedItem: a rendered row"]
    k = t3.corrector(material, [])
    res = k.correct("does capped item check the limit")
    testlog(res.as_dict())
    assert [c.corrected_text for c in res.corrections] == ["capped_item"]  # "limit" is on capped_item's line
    res = k.correct("is the capped item rendered")
    assert [c.corrected_text for c in res.corrections] == ["CappedItem"]
    assert k.correct("where is capped item").corrections == []  # no context word: a tie, no correction
    assert t3.corrector(MATERIAL, []).correct("call flush pending").corrections == []  # unambiguous: not T3's


def test_t3_uses_the_workspace_vocabulary_as_candidates(testlog):
    k = t3.corrector(["crate: ah-rest-client", "the client sends the readback id"], ["ah-rest-client", "ah_rest_client"])
    assert len(k.vocab.terms) == 2


# ---------------------------------------------------------------- T5


def reply(obj):
    return json.dumps(obj)


def fake_client(text_for):
    def transport(body):
        transcript = body["messages"][1]["content"].rsplit("Transcript: ", 1)[1]
        return {"choices": [{"message": {"content": text_for(transcript)}, "finish_reason": "stop"}], "usage": {}}
    return llm.Client(transport=transport, retries=0)


def test_t5_request_has_the_preregistered_settings(testlog):
    seen = {}

    def transport(body):
        seen.update(body)
        return {"choices": [{"message": {"content": reply({"corrected": "x", "corrections": []})}}]}

    t5.corrector(MATERIAL, client=llm.Client(transport=transport, retries=0)).correct("x")
    testlog(json.dumps(seen)[:2000])
    assert seen["temperature"] == 0 and seen["seed"] == llm.SEED and seen["max_tokens"] == t5.MAX_TOKENS
    assert seen["chat_template_kwargs"] == {"enable_thinking": False}
    assert seen["response_format"]["json_schema"]["schema"] == t5.SCHEMA
    assert seen["messages"][0]["content"] == t5.PROMPT.read_text().strip()
    assert "Candidate identifiers: FrameCache" in seen["messages"][1]["content"]


def test_t5_parses_corrections_and_spans(testlog):
    out = {"corrected": "does FrameCache flush", "corrections": [{"original_text": "frame cache",
                                                                  "corrected_text": "FrameCache"}]}
    p = t5.parse_reply("does frame cache flush", reply(out))
    testlog(p)
    assert p.error is None and p.invalid == [] and t5.additions(p.result) == []
    assert p.result.corrections[0].source == "context"
    check_spans(p.result)


def test_t5_counts_an_added_word_and_an_invalid_correction(testlog):
    out = {"corrected": "does FrameCache flush now", "corrections": [
        {"original_text": "frame cache", "corrected_text": "FrameCache"},
        {"original_text": "not there", "corrected_text": "now"}]}
    p = t5.parse_reply("does frame cache flush", reply(out))
    testlog(p)
    assert p.invalid == [{"original_text": "not there", "corrected_text": "now"}]
    assert t5.additions(p.result) == ["now"]  # an invalid correction allows nothing
    assert t5.unrecorded_changes(p.result) == 1


def test_t5_casing_and_punctuation_are_free(testlog):
    p = t5.parse_reply("does frame cache flush", reply({"corrected": "Does frame cache flush?", "corrections": []}))
    assert t5.additions(p.result) == [] and t5.unrecorded_changes(p.result) == 0


def test_t5_unusable_reply_keeps_the_transcript(testlog):
    for text, err in (("not json", None), (reply({"corrected": 3, "corrections": []}), None), (None, "LlmError: x")):
        p = t5.parse_reply("frame cache", text, err)
        testlog(text, p)
        assert p.result.corrected == "frame cache" and p.result.corrections == [] and p.error


def test_t5_word_growth_is_listed(testlog):
    out = {"corrected": "the frame cache size", "corrections": [{"original_text": "frame", "corrected_text": "frame cache"}]}
    p = t5.parse_reply("the frame size", reply(out))
    assert t5.word_growth(p.result) == [{"original_text": "frame", "corrected_text": "frame cache"}]
    assert t5.additions(p.result) == []  # allowed by the decisive rule, listed for review


def test_t5_end_to_end_with_the_fake_model(testlog):
    k = t5.corrector(MATERIAL, client=fake_client(lambda t: reply({"corrected": t.replace("flush pending", "flush_pending"),
                                                                   "corrections": [{"original_text": "flush pending",
                                                                                    "corrected_text": "flush_pending"}]})))
    res = k.correct("call flush pending now")
    assert res.corrected == "call flush_pending now" and k.last["error"] is None


# ---------------------------------------------------------------- no leakage


@pytest.mark.parametrize("name", ["t2", "t3", "t4"])
def test_a_strategy_never_reads_the_reference(testlog, name):
    items = bench.inputs(bench.load_t1())
    mats = bench.materials()
    a, _ = bench.correct_all(name, items, mats)
    scrambled = [{**i, "ref": "nothing like it at all"} for i in items]
    b, _ = bench.correct_all(name, scrambled, mats)
    testlog(name, sum(len(r["corrections"]) for r in a), "corrections")
    assert [(r["corrected"], r["corrections"]) for r in a] == [(r["corrected"], r["corrections"]) for r in b]
    for r in a:
        check_spans(common.CorrectionResult(r["transcript"], r["corrected"],
                                            [common.Correction(**c) for c in r["corrections"]]))
