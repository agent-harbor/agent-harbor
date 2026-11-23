# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_r3_results.py: the committed VUC-R3 spoken export recomputes from its
own transcripts, and every kind of tampering with a copy of it is caught.

No doubles: the tests run the real checker on the real committed export
(results/2026-11-22-m1-mini-r3-spoken.json) and on mutated copies of it in a
temporary directory; the corpus, manifest and parser are the committed ones.
"""

import copy
import json
from pathlib import Path

import check_r3_results as check
import pytest
import r3_corpus as corpus

EXPORT = Path(__file__).resolve().parent.parent / "results" / "2026-11-22-m1-mini-r3-spoken.json"


@pytest.fixture
def export():
    return json.loads(EXPORT.read_text())


@pytest.fixture
def manifest():
    return json.loads(corpus.MANIFEST.read_text())


def run(tmp_path, data) -> int:
    p = tmp_path / "export.json"
    p.write_text(json.dumps(data))
    return check.main([str(p)])


def test_the_committed_export_recomputes_and_meets_the_threshold(export, manifest):
    assert check.problems_of(export, manifest) == []
    assert check.main([str(EXPORT)]) == 0


def test_an_edited_transcript_no_longer_matches_its_stored_verdict(tmp_path, export):
    bad = copy.deepcopy(export)
    row = next(r for r in bad["rows"] if not r["right"])
    row["transcript"] = row["text"]  # as if the STT had heard it right
    assert run(tmp_path, bad) == 1


def test_a_flipped_verdict_is_caught(tmp_path, export):
    bad = copy.deepcopy(export)
    row = next(r for r in bad["rows"] if not r["right"])
    row["right"] = True
    assert run(tmp_path, bad) == 1


def test_a_dropped_row_is_caught(tmp_path, export):
    bad = copy.deepcopy(export)
    bad["rows"] = bad["rows"][1:]
    assert run(tmp_path, bad) == 1


def test_a_reworded_answer_is_caught(tmp_path, export):
    bad = copy.deepcopy(export)
    bad["rows"][0]["text"] = bad["rows"][0]["text"] + " please"
    assert run(tmp_path, bad) == 1


def test_another_corpus_hash_is_caught(tmp_path, export):
    bad = copy.deepcopy(export)
    bad["corpus_sha256"] = "0" * 64
    assert run(tmp_path, bad) == 1


def test_a_loosened_threshold_is_caught(tmp_path, export):
    bad = copy.deepcopy(export)
    bad["threshold"] = dict(bad["threshold"], parsed_right_min=0.5)
    assert run(tmp_path, bad) == 1


def test_an_inflated_summary_is_caught(tmp_path, export):
    bad = copy.deepcopy(export)
    bad["summary"]["parsed_right"] = 101
    assert run(tmp_path, bad) == 1


def test_a_valid_export_below_the_threshold_exits_2(tmp_path, export):
    # Re-score honestly with enough answers heard wrongly to fall under 90 %:
    # replace 10 right transcripts by a mishearing, then rebuild the rows and
    # the summary with the bench's own rules, so the export stays valid.
    import r3_bench as bench

    low = copy.deepcopy(export)
    items = {it["id"]: it for it in corpus.items()}
    flipped = 0
    for i, row in enumerate(low["rows"]):
        if row["right"] and row["expected"]["kind"] in ("replace", "spell") and flipped < 10:
            low["rows"][i] = bench.score_row(items[row["id"]], "mumble")
            flipped += 1
    low["summary"] = bench.summarize(low["rows"])
    assert not low["summary"]["meets_threshold"]
    assert run(tmp_path, low) == 2
