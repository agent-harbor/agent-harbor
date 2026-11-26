# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_bulgarian_results.py: an export built by export.py from complete
raw runs is valid, and every kind of tampering with a copy is caught (the
negative controls).

Doubles, and why they are justified:
- The raw STT, TTS and round-trip runs are written by the test, not
  measured: the measured runs need gpu-server-002 under the gpu2 lock, and
  only chosen transcripts make the best condition known in advance (here
  large-v3|bg|ids, the only condition whose transcripts equal the
  references) so the test can show the checker recomputes it. The fixture,
  its committed manifest, the scoring and the export code are the real ones.
- The pre-registration commit is the placeholder "test" and the git check
  is skipped (check(git=False)): a test copy has no commit to name.
  test_bench.py tests the git check itself.
- Bootstrap draws are reduced (DRAWS) for speed; the export records the
  count and the checker recomputes with it, as a real run does with 10000.
"""

import copy

import bg_stt as bench
import check_bulgarian_results as checker
import export as ex
import fixture
import pytest
import tts

DRAWS = 200
BEST = "large-v3|bg|ids"
PREREG = "test"


def drop_last_word(s: str) -> str:
    return s.rsplit(" ", 1)[0]


def make_raw():
    reqs = []
    seq = 0
    for it in fixture.items():
        for c in bench.CONDITIONS:
            cond = bench.parse(c)
            reqs.append({"kind": "fixture", "id": it["id"], "group": it["group"], "set": it["set"], "condition": c,
                         "seq": seq, "prompt": bench.prompt_for(it["group"], cond["prompt_kind"]), "m4_load1": 3.0,
                         "text": it["ref"] if c == BEST else drop_last_word(it["ref"]),
                         "language": cond["language"] or ("en" if it["set"].startswith("e") else "bg"),
                         "secs": 0.3 + 0.001 * seq, "attempts": 1})
            seq += 1
    stt = {"schema": bench.SCHEMA_RUN, "mode": "measured", "prereg_commit": PREREG, "requests": reqs}
    runs = []
    for name in (*tts.CANDIDATES, tts.BASELINE):
        items = []
        for k, j in enumerate(tts.jobs()):
            items.append({**j, "seed": tts.SEED + k, "synth_secs": 0.5, "audio_secs": 2.0, "rtf": 0.25, "rate": 16000,
                          "m4_load1": 4.0, "wav": f"{j['id']}-{j['form']}.wav", "sha256": f"{name}-{j['id']}-{j['form']}"})
        runs.append({"candidate": name, "threads": tts.THREADS, "seed": tts.SEED, "load_before": {"loadavg": [4.0]},
                     "load_after": {"loadavg": [5.0]}, "items": items})
    by = {i["id"]: i for i in fixture.items()}
    rt_reqs = [{"kind": "roundtrip", "candidate": r["candidate"], "id": j["id"], "form": j["form"],
                "group": by[j["id"]]["group"], "condition": BEST, "sha256": j["sha256"], "text": by[j["id"]]["ref"],
                "secs": 0.3} for r in runs for j in r["items"]]
    rt = {"schema": bench.SCHEMA_RUN, "mode": "measured", "prereg_commit": PREREG,
          "best_condition": {"condition": BEST}, "requests": rt_reqs}
    return stt, runs, rt


@pytest.fixture(scope="module")
def good():
    stt, runs, rt = make_raw()
    return ex.build_export(stt, runs, rt, {}, draws=DRAWS)


def test_valid_export_passes(good, testlog):
    assert good["derived"]["best_condition"]["condition"] == BEST
    assert good["derived"]["conditions"][BEST]["bg"]["cer"] == 0.0
    assert checker.check(copy.deepcopy(good), git=False) == []
    md = ex.markdown(good, "test")
    assert BEST in md
    testlog("valid export passes; best", BEST)


def _first(export, cond):
    return next(r for r in export["raw"]["stt_run"]["requests"] if r["condition"] == cond)


MUTATIONS = {
    "a transcript edited": lambda e: _first(e, BEST).update(text="нещо друго"),
    "a figure edited": lambda e: e["derived"]["conditions"][BEST]["mix"].update(identifier_recall=0.5),
    "a CI edited": lambda e: e["derived"]["conditions"][BEST]["mono"]["cer_ci95"].__setitem__(1, 0.9),
    "the best condition edited": lambda e: e["derived"]["best_condition"].update(condition="turbo|bg|none"),
    "a request dropped": lambda e: e["raw"]["stt_run"]["requests"].pop(),
    "a request duplicated": lambda e: e["raw"]["stt_run"]["requests"].append(dict(_first(e, BEST))),
    "a prompt changed": lambda e: _first(e, "turbo|bg|ids").update(prompt="LedgerWriter"),
    "a development run": lambda e: e["raw"]["stt_run"].update(mode="development"),
    "the corpus hash changed": lambda e: e.update(manifest_sha256="0" * 64),
    "a TTS text changed": lambda e: e["raw"]["tts_runs"][0]["items"][0].update(text="Друго."),
    "a TTS seed changed": lambda e: e["raw"]["tts_runs"][1]["items"][3].update(seed=1),
    "an RTF edited": lambda e: e["raw"]["tts_runs"][2]["items"][5].update(rtf=0.01),
    "a TTS candidate missing": lambda e: e["raw"]["tts_runs"].pop(),
    "round trip on another condition": lambda e: e["raw"]["roundtrip_run"]["best_condition"].update(condition="turbo|bg|none"),
    "a round-trip WAV swapped": lambda e: e["raw"]["roundtrip_run"]["requests"][0].update(sha256="x"),
    "a round-trip request dropped": lambda e: e["raw"]["roundtrip_run"]["requests"].pop(),
    "a round-trip transcript edited": lambda e: e["raw"]["roundtrip_run"]["requests"][7].update(text=""),
}


@pytest.mark.parametrize("name", sorted(MUTATIONS))
def test_negative_control(good, name, testlog):
    bad = copy.deepcopy(good)
    MUTATIONS[name](bad)
    problems = checker.check(bad, git=False)
    testlog(name, "->", problems[:3])
    assert problems, f"{name} was not caught"


def test_cli_exit_codes(good, tmp_path):
    import json

    p = tmp_path / "e.json"
    p.write_text(json.dumps(good, ensure_ascii=False))
    assert checker.main([str(p), "--no-git"]) == 0
    bad = copy.deepcopy(good)
    MUTATIONS["a figure edited"](bad)
    p.write_text(json.dumps(bad, ensure_ascii=False))
    assert checker.main([str(p), "--no-git"]) == 1
