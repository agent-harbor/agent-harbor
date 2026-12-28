# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The export's figures, the selection rule and the checker, on synthetic raw records.

No stubs: the records are built in the exact shape bench.run_candidate and bench.roundtrip
write (test_bench.py checks those shapes against a server at the HTTP boundary), over the
real corpus, and every figure goes through the same analysis.derive the export and the
checker use. Transcripts are the texts themselves, or the texts with known damage, so the
expected CER is known. Fewer bootstrap draws than the pre-registered 10,000 keep the tests
fast; the checker is told the draw count it should require."""

import copy
import json

import pytest

import analysis
import bench
import check_bakeoff_results as checker
import corpus
import pins

DRAWS = 200
PINS = pins.load()


def filled_pins() -> dict:
    """pins.json as it will be committed: every sha256 filled."""
    p = copy.deepcopy(PINS)
    for c in p["candidates"].values():
        for k, f in enumerate(c["files"]):
            f["sha256"] = f.get("sha256") or f.get("hub_lfs_sha256") or f"{k:064x}"
    return p


def drop_last_word(t: str) -> str:
    return " ".join(t.split()[:-1])


def make_raw(cand: str, pins_sha: str, hear=lambda t: t, rtf=0.5, ttfa=0.3, no_audio=(), prereg="p" * 40):
    """A measured run and its round trip, as the bench writes them."""
    entry = PINS["candidates"][cand]
    jobs = corpus.jobs(cand)
    items, reqs = [], []
    for k, j in enumerate(jobs):
        audio = 0.0 if j["id"] in no_audio else 2.0 + (k % 3)
        sha = None if not audio else f"{k:064x}"
        total = rtf * audio if audio else 1.0
        items.append({"id": j["id"], "set": j["set"], "text": j["text"],
                      "seed": 20261130 + k if entry["seeded"] else None, "first_audio_s": ttfa if audio else None,
                      "total_s": total, "rate": 24000, "streamed": entry["streaming"], "http_status": 200,
                      "error": None, "attempts": 1, "audio_s": audio, "rtf": round(total / audio, 4) if audio else None,
                      "wav": f"{cand}/{j['id']}.wav" if audio else None, "sha256": sha, "bytes": 0})
        reqs.append({"id": j["id"], "sha256": sha, "text": hear(j.get("ref") or j["text"]) if audio else "",
                     **({"skipped": "no audio"} if not audio else {"secs": 0.2, "attempts": 1, "language": "bg"})})
    n = len(jobs)
    samples = [{"after_syntheses": a, "load": {"at": 0, "load1": 2.0},
                **({"gpu": {"at": 0, "gpus": [{"index": 0, "memory_used_mib": 1000 + a, "memory_total_mib": 24576}]}}
                   if entry["runs_on"].startswith("gpu") else {})} for a in sorted({0, n, *range(25, n, 25)})]
    raw = {"schema": analysis.SCHEMA_RAW, "run_id": f"run-{cand}", "candidate": cand, "mode": "measured",
           "prereg_commit": prereg, "pins_sha256": pins_sha, "seeded": entry["seeded"],
           "gpus": ["0"] if entry["runs_on"].startswith("gpu") else None,
           "pins_verify": None, "warmups": [{"ok": True}] * 3, "samples": samples, "items": items,
           "lock_owner": "bgtts bake-off" if cand != "drama" else "drama-agent window",
           "go_file": {"path": "/x/go", "sha256": "a" * 64} if cand == "drama" else None}
    rt = {"schema": analysis.SCHEMA_RT, "candidate": cand, "run_id": raw["run_id"], "model": bench.STT_MODEL,
          "language": "bg", "prompt": bench.glossary_prompt(), "requests": reqs}
    return raw, rt


def verify_report(p: dict, cand: str) -> dict:
    return {"candidate": cand, "files": {f["local"]: f["sha256"] for f in p["candidates"][cand]["files"]},
            "problems": [], "unreadable": []}


@pytest.fixture(scope="module")
def setup():
    p = filled_pins()
    pb = json.dumps(p).encode()
    sha = bench.sha256_bytes(pb)
    runs = {"bgtts": make_raw("bgtts", sha, hear=drop_last_word, rtf=0.8),
            "zonos": make_raw("zonos", sha, rtf=0.4, no_audio={"bm05"}),
            "piper": make_raw("piper", sha, rtf=1.2),
            "drama": make_raw("drama", sha, hear=lambda t: "", rtf=0.6)}
    for c, (raw, _) in runs.items():
        raw["pins_verify"] = verify_report(p, c)
    raws, rts = [r for r, _ in runs.values()], [t for _, t in runs.values()]
    doc = bench.build_export(raws, rts, pb, "p" * 40, draws=DRAWS)
    return {"pins": p, "pins_bytes": pb, "sha": sha, "raws": raws, "rts": rts, "doc": json.loads(json.dumps(doc))}


def test_records_are_valid(setup):
    assert bench.record_problems(setup["raws"], setup["rts"], setup["sha"], "p" * 40) == []


def test_figures(setup):
    s = setup["doc"]["derived"]["summary"]
    assert s["piper"]["all"]["cer"]["value"] == 0.0 and s["piper"]["sets"]["mixed"]["term_recall"]["value"] == 1.0
    assert s["bgtts"]["all"]["cer"]["value"] > 0.05  # every last word dropped
    assert s["drama"]["all"]["cer"]["value"] == 1.0
    z = s["zonos"]
    assert z["speed"]["no_audio"] == 1 and 0 < z["sets"]["mono"]["cer"]["value"] < 0.1  # bm05 scored as empty
    assert z["speed"]["rtf"]["median"] == 0.4 and z["speed"]["streamed"] is True
    assert s["piper"]["speed"]["streamed"] is False and s["piper"]["peak_gpu_memory_mib"] is None
    assert z["peak_gpu_memory_mib"] == {"0": 1100}
    assert z["non_stress"]["texts"] == 80 and z["all"]["texts"] == 100
    lo, hi = s["bgtts"]["all"]["cer"]["ci95"]
    assert lo <= s["bgtts"]["all"]["cer"]["value"] <= hi


def test_drama_rule_and_quantization_named(setup):
    d = setup["doc"]["derived"]["summary"]["drama"]
    assert d["speaks_bulgarian"] is False and "int4" in d["quantization"]


def test_paired_differences_against_bgtts(setup):
    pd = setup["doc"]["derived"]["paired_vs_bgtts"]
    assert set(pd) == {"zonos", "piper", "drama"}
    assert pd["piper"]["cer_non_stress_diff"] < 0 and pd["piper"]["cer_non_stress_diff_ci95"][1] < 0
    assert pd["piper"]["term_recall_diff"] >= 0


def test_selection_without_ratings(setup):
    sel = setup["doc"]["derived"]["selection"]
    e = sel["eligibility"]
    assert e["zonos"]["eligible"] and e["bgtts"]["eligible"]
    assert e["piper"]["cer_ok"] and not e["piper"]["rtf_ok"] and not e["piper"]["eligible"]  # RTF 1.2
    assert not e["drama"]["eligible"]
    assert sel["ranking_all"]["order"] is None and "MOS" in sel["ranking_all"]["pending"]
    assert sel["ranking_all"]["eligible"] == ["bgtts", "zonos"]
    assert sel["ranking_product"]["eligible"] == ["zonos"]
    assert sel["licence_groups"]["drama"] == "restricted" and sel["licence_groups"]["zonos"] == "product"


def _ratings_and_key(mos: dict):
    key = {"clips": {}}
    ratings = {"clips": {}, "picks": []}
    for n, (cand, m) in enumerate(mos.items()):
        for k, v in enumerate(m):
            code = f"c{n}{k}"
            key["clips"][code] = {"candidate": cand, "id": "s01", "set": "everyday"}
            ratings["clips"][code] = {"mos": v, "notes": ""}
    return ratings, key


def test_ranking_by_mos_tie_to_lower_cer(setup):
    ratings, key = _ratings_and_key({"bgtts": [4, 4], "zonos": [4, 4], "piper": [5, 5], "drama": [1]})
    d = analysis.derive(setup["raws"], setup["rts"], setup["pins"], ratings, key, DRAWS)
    assert d["selection"]["ranking_all"]["order"] == ["zonos", "bgtts"]  # equal MOS: zonos has the lower CER
    assert d["selection"]["ranking_product"]["order"] == ["zonos"]
    assert d["summary"]["piper"]["listening"]["mos_mean"] == 5


def test_stress_and_feeling_counts_with_a_struck_pair():
    key = {"clips": {
        "c01": {"candidate": "zonos", "id": "p01-0", "set": "stress", "stress_key": {"pair": "p01", "reading": 0}},
        "c02": {"candidate": "zonos", "id": "p02-1", "set": "stress", "stress_key": {"pair": "p02", "reading": 1}},
        "c03": {"candidate": "zonos", "id": "p03-0", "set": "stress", "stress_key": {"pair": "p03", "reading": 0}},
        "c04": {"candidate": "piper", "id": "p03-1", "set": "stress", "stress_key": {"pair": "p03", "reading": 1}},
        "c05": {"candidate": "piper", "id": "e01", "set": "emotion"}}}
    ratings = {"clips": {"c01": {"mos": 3, "stress": "A", "notes": ""}, "c02": {"mos": 4, "stress": "A", "notes": ""},
                         "c03": {"mos": 2, "stress": "?", "notes": "strike"}, "c04": {"stress": "B", "notes": ""},
                         "c05": {"mos": 5, "feeling": "partly", "notes": ""}}, "picks": ["c05", "c01"]}
    out = analysis.listening_summary(ratings, key)
    assert out["struck_pairs"] == ["p03"]
    z, p = out["per_candidate"]["zonos"], out["per_candidate"]["piper"]
    assert z["stress"] == {"right": 1, "wrong": 1, "cant_tell": 0} and z["mos_mean"] == 3 and z["picks"] == 1
    assert p["stress"] == {"right": 0, "wrong": 0, "cant_tell": 0} and p["feeling"]["partly"] == 1


def test_checker_accepts_the_export(setup):
    assert checker.check(setup["doc"], git=False, draws_required=DRAWS, pins_bytes=setup["pins_bytes"]) == []


def test_checker_checks_the_frozen_files_at_the_runs_recorded_heads(setup, monkeypatch):
    """With git, the checker hands the export's runs to bench.recorded_prereg_problems (tested on a
    real repository in test_bench.py), so the frozen files are compared at each run's recorded head."""
    seen = []
    monkeypatch.setattr(bench, "recorded_prereg_problems", lambda runs, sha: seen.append((runs, sha)) or [])
    monkeypatch.setattr(checker, "pins_problems", lambda export, git, pins_bytes=None: [])
    assert checker.check(setup["doc"], git=True, draws_required=DRAWS) == []
    assert seen == [(setup["doc"]["raw"]["runs"], setup["doc"]["prereg"]["commit"])]


def test_checker_requires_the_preregistered_draws(setup):
    probs = checker.check(setup["doc"], git=False, pins_bytes=setup["pins_bytes"])
    assert probs == [f"intervals use {DRAWS} draws, pre-registered 10000"]


@pytest.mark.parametrize("tamper, expect", [
    (lambda d: d["derived"]["summary"]["zonos"]["all"]["cer"].update(value=0.0), "derived.summary.zonos.all.cer"),
    (lambda d: d["raw"]["roundtrips"][1]["requests"][0].update(text="нещо друго"), "derived.summary.zonos"),
    (lambda d: d["raw"]["runs"][1]["items"][5].update(seed=1), "seed 1"),
    (lambda d: d["raw"]["runs"][1]["items"].pop(), "not corpus.jobs"),
    (lambda d: d["raw"]["runs"][1].update(mode="development"), "not a measured run"),
    (lambda d: d["raw"]["roundtrips"][0].update(prompt="другo"), "glossary prompt"),
    (lambda d: d["raw"]["runs"][0]["warmups"].pop(), "warm-ups"),
    (lambda d: d["raw"]["runs"][1]["pins_verify"]["files"].update({"zonos/README.md": "0" * 64}), "zonos/README.md sha256"),
    (lambda d: d["pins"]["candidates"]["zonos"]["files"][0].update(sha256=None), "FILLED AT FETCH"),
    (lambda d: d["raw"]["runs"][3].update(go_file=None), "drama: no go file"),
])
def test_checker_refuses_tampering(setup, tamper, expect):
    doc = copy.deepcopy(setup["doc"])
    tamper(doc)
    probs = checker.check(doc, git=False, draws_required=DRAWS, pins_bytes=setup["pins_bytes"])
    assert probs and any(expect in x for x in probs), probs


def test_checker_refuses_another_pins_json(setup):
    probs = checker.check(setup["doc"], git=False, draws_required=DRAWS, pins_bytes=b"{}")
    assert any("pins.json" in x for x in probs)


def test_markdown_renders(setup):
    md = analysis.render_md(setup["doc"])
    assert "| zonos" in md and "not speaking Bulgarian" in md and "pending" in md
