# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""scoring.py and fixture.py: the normaliser, CER/WER, the identifier
outcomes, the inflected-stem rule, the bootstrap, and the fixture's
pre-registered shape against its committed manifest. No doubles: every input
is a fixture item or a literal transcript."""

import fixture
import scoring


def item(uid):
    return next(i for i in fixture.items() if i["id"] == uid)


def test_normalize_folds_and_strips(testlog):
    assert scoring.normalize("Ёлха, ѝ „давай“! MAX_REPLAY_BATCH-а") == "елха и давай max replay batch а"
    testlog("normaliser ok")


def test_reference_scores_perfect(testlog):
    for it in fixture.items():
        s = scoring.score(it, it["ref"])
        assert s["char_edits"] == 0 and s["word_edits"] == 0
        assert s["ids_hit"] == s["ids"] and s["inflected_hit"] == s["inflected"]
    testlog("all", len(fixture.items()), "references score perfect")


def test_cer_counts_characters():
    s = scoring.score(item("bm14"), "Намали контекста и опитай пак")  # punctuation only: no edit
    assert s["char_edits"] == 0
    s = scoring.score(item("bm14"), "Намали контекста и опитай")
    assert s["char_edits"] == 4 and s["word_edits"] == 1
    assert s["ref_chars"] == len("намали контекста и опитай пак")


def test_identifier_outcomes_classify_misses():
    it = item("mx05")  # PLAYWRIGHT_RETRIES, waitForReadBack
    out = scoring.identifier_outcomes(it["ref"], "Не добавяй плейрайт ретрайс, оправи waitForReadBack.", it["identifiers"])
    assert [o["outcome"] for o in out] == ["cyrillic", "hit"]
    out = scoring.identifier_outcomes(it["ref"], "Не добавяй playwright retries, оправи wait for read back.", it["identifiers"])
    assert [o["outcome"] for o in out] == ["latin", "latin"]
    out = scoring.identifier_outcomes(it["ref"], "Не добавяй", it["identifiers"])
    assert [o["outcome"] for o in out] == ["missing", "missing"]


def test_bulgarian_ending_is_stripped_for_recall():
    it = item("mx03")
    for hyp in ("Не вдигай MAX_REPLAY_BATCH-а още.", "Не вдигай max_replay_batchа още", "max_replay_batch"):
        assert scoring.score(it, hyp)["ids_hit"] == 1, hyp
    assert scoring.score(it, "Не вдигай MAX_REPLAY_BATCHES още")["ids_hit"] == 0
    # The ending written in Latin after a hyphen also counts; a canonical form is never cut.
    assert scoring.score(item("mx20"), "Не рестартирай voice-talker-a, докато")["ids_hit"] == 1
    assert scoring.stem("ah-cli") == "ah-cli" and "ah-cli" in scoring.forms("ah-cli")
    # A Cyrillic-only token is never stemmed (it has no Latin stem).
    assert scoring.stem("бач-а") == "бач-а"


def test_inflected_stem_recall():
    it = item("mx15")  # Merge-ни
    assert scoring.score(it, "Merge-ни dev в клона")["inflected_hit"] == 1
    assert scoring.score(it, "мърджни dev в клона")["inflected_hit"] == 0


def test_bootstrap_ci_brackets_the_estimate(testlog):
    its = [i for i in fixture.items() if i["set"] == "mono"]
    sc = [scoring.score(i, i["ref"][: len(i["ref"]) // 2]) for i in its]
    v = scoring.ratio(sc, "char_edits", "ref_chars")
    lo, hi = scoring.ci(sc, "char_edits", "ref_chars", draws=500)
    assert lo <= v <= hi
    testlog("cer", v, "ci", lo, hi)


def test_fixture_matches_committed_manifest(testlog):
    manifest = fixture.cm.load_manifest(fixture.MANIFEST)
    assert fixture.structure_problems(fixture.items()) == []
    assert fixture.cm.text_problems(manifest, fixture.items(), fixture.SCHEMA) == []
    assert manifest["groups"] == fixture.prompt_table()
    testlog("manifest", manifest["corpus_sha256"])


def test_structure_check_catches_a_bad_fixture():
    its = fixture.items()
    bad = [dict(i) for i in its]
    bad[0]["ref"] = bad[0]["spoken"] = "Пусни test отново."  # Latin in B-mono
    bad = [i for i in bad if i["id"] != "mx03"]  # one B-mix and one inflected fewer
    p = fixture.structure_problems(bad)
    assert any("Latin" in x for x in p) and any("mix: 39" in x for x in p) and any("ending" in x for x in p)
