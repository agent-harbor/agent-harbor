# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""bench.py's refusals and plans, and stress.py's blind sheet scoring.

No request is sent and no service is touched. Doubles, and why:
- The gpu2 lock is a directory under tmp_path, never the real
  ~/vuc-work.noindex/gpu2-lock: a test must not take, release or fake the
  shared lock.
- The stress key is written by the test: the real one exists only after
  every candidate has synthesized the clips.
"""

import bg_stt as bench
import stress


def test_conditions_are_the_pre_registered_twelve():
    assert len(bench.CONDITIONS) == 12
    assert {c.split("|")[0] for c in bench.CONDITIONS} == {"turbo", "large-v3"}
    assert bench.parse("large-v3|auto|ids+bg") == {"model": "Systran/faster-whisper-large-v3", "language": None,
                                                   "prompt_kind": "ids+bg"}


def test_lock_must_be_held_by_bg(tmp_path):
    lock, owner = tmp_path / "gpu2-lock", tmp_path / "gpu2-lock.owner"
    assert bench.lock_problems(lock, owner)  # no lock
    lock.mkdir()
    assert bench.lock_problems(lock, owner)  # no owner file
    owner.write_text("m12 2026-11-26T18:00")
    assert bench.lock_problems(lock, owner)  # someone else's
    owner.write_text("bg 2026-11-26T18:00")
    assert bench.lock_problems(lock, owner) == []


def test_prereg_check_refuses_an_unknown_commit(testlog):
    p = bench.prereg_problems("0" * 40)
    testlog(p)
    assert p


def test_plan_covers_every_item_and_condition_once(tmp_path):
    plan = bench.stt_plan(tmp_path)
    keys = [(p["id"], p["condition"]) for p in plan]
    assert len(keys) == len(set(keys)) == 90 * 12
    assert bench.stt_plan(tmp_path) == plan  # seeded


def test_multipart_carries_fields_and_file():
    body, ctype = bench.multipart({"model": "m", "language": "bg"}, b"RIFFdata")
    b = ctype.split("boundary=")[1]
    assert body.count(f"--{b}".encode()) == 4 and b'name="language"\r\n\r\nbg' in body and b"RIFFdata" in body


def test_stress_score_counts_and_strikes():
    key = {"clips": {"c001": {"candidate": "x", "pair": "p01", "intended": "A"},
                     "c002": {"candidate": "x", "pair": "p01", "intended": "B"},
                     "c003": {"candidate": "y", "pair": "p02", "intended": "A"},
                     "c004": {"candidate": "y", "pair": "p03", "intended": "B"}}}
    s = stress.score({"c001": "A", "c002": "A", "c003": "?"}, key)
    assert s["per_candidate"]["x"] == {"right": 1, "wrong": 1, "unsure": 0, "unrated": 0}
    assert s["per_candidate"]["y"] == {"right": 0, "wrong": 0, "unsure": 1, "unrated": 1}
    s = stress.score({"c001": "strike"}, key)
    assert "x" not in s["per_candidate"] and s["struck_pairs"] == ["p01"]


def test_stress_pairs_are_ten_with_two_readings():
    ps = stress.pairs()
    assert len(ps) == 10 and all(len(p["readings"]) == 2 for p in ps)
    for p in ps:
        for r in p["readings"]:
            assert p["word"] in r["sentence"].lower().rstrip(".").split()
