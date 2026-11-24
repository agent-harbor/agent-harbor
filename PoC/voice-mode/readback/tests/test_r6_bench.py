# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R6: the corpus (r6_corpus.py), the bench's replay (r6_bench.py) and
the checker (check_closing_phrase_results.py), with negative controls.

- r6_corpus: the committed manifest matches the code; a changed text, gap,
  expectation or pre-registration is caught.
- r6_bench: silences() and request_for() on event sequences; the replay and
  the pre-registered classification on an ideal run of the real corpus;
  build_rows(), pick() and the per-run maximum.
- check_closing_phrase_results: a synthetic complete export passes (exit 0);
  one where no pair passes is valid and FAILS (exit 2); each mutation of an
  export (a count, a stored STT word, the pre-registration, the manifest
  hash, a run removed, the pick) makes it invalid (exit 1).
- run_item() with the conductor's real TurnDetector over a real corpus WAV,
  in real time (needs the conductor venv and the WAVs; skipped otherwise).

Doubles, and why each is justified:
- Synthetic run records ("ideal_run"): a real run is about ten minutes of
  real-time audio through voice-stt on gpu-server-002, which a unit test
  must not load. The records have the shape run_item writes (compared with
  a real one in test_run_item_with_the_real_vad); they come from an ideal
  VAD (a pause exactly `value` after each scripted gap at least that long,
  speech reported START_SECS after it resumes) and an ideal STT (the
  scripted words, evenly spread over each segment, 0.3 s after each
  request), so every expected count follows from the corpus alone.
- A fake STT client in test_run_item_with_the_real_vad: the test checks the
  real VAD's events and the request schedule, not transcription; it must
  not send audio to the shared GPU.
"""

import copy
import json
import subprocess
from pathlib import Path

import pytest

import check_closing_phrase_results as check
import closing_phrases as cp
import corpus_manifest as cm
import r6_bench as B
import r6_corpus as corpus

MANIFEST = cm.load_manifest(corpus.MANIFEST)
MANIFEST_SHA = cm.sha256_of(corpus.MANIFEST)
T0 = 1_800_000_000.0
STT_SECS = 0.3


def _commit_of_manifest() -> str | None:
    r = subprocess.run(["git", "-C", str(corpus.HERE), "log", "-1", "--format=%H", "--", str(corpus.MANIFEST)],
                       capture_output=True, text=True)
    return r.stdout.strip() or None


# -- the ideal run --

def ideal_record(entry: dict, stt_secs: float = STT_SECS, drop_word: str | None = None) -> dict:
    lead = round(B.LEAD_SECS / B.FRAME_SECS)
    segs = entry["labels"]["segments"]
    words = []
    for s, lab in zip(entry["segments"], segs):
        toks = s["say"].split()
        step = (lab["end"] - lab["start"]) / len(toks)
        words += [[w, round(lab["start"] + i * step, 3), round(lab["start"] + (i + 1) * step, 3)]
                  for i, w in enumerate(toks) if w != drop_word]

    def frame_at(pos):
        return lead + round(pos / B.FRAME_SECS)

    events = {}
    for v in B.VALUES:
        ev = [{"kind": "speech_started", "frame": frame_at(segs[0]["start"] + B.START_SECS), "t": None}]
        for a, b in zip(segs, segs[1:] + [None]):
            if b is None or b["start"] - a["end"] >= v / 1000 - 1e-9:
                ev.append({"kind": "pause", "frame": frame_at(a["end"] + v / 1000), "t": None})
                if b is not None:
                    ev.append({"kind": "speech_started", "frame": frame_at(b["start"] + B.START_SECS), "t": None})
        for e in ev:
            e["t"] = round(T0 + e["frame"] * B.FRAME_SECS, 4)
        events[str(v)] = ev
    requests = []
    for e in events[str(B.TRIGGER)]:
        if e["kind"] == "pause":
            pos = (e["frame"] - lead) * B.FRAME_SECS
            requests.append({"frame": e["frame"], "why": "pause", "samples": round(pos * 16000), "sent": e["t"],
                             "done": round(e["t"] + stt_secs, 4), "text": "",
                             "words": [w for w in words if w[2] <= pos + 1e-9], "error": None})
    seg_end_frames = [frame_at(s["end"]) for s in segs]
    return {"id": entry["id"], "frames": seg_end_frames[-1] + 110, "lead_frames": lead, "events": events,
            "requests": requests, "marks": [round(T0 + f * B.FRAME_SECS, 4) for f in seg_end_frames],
            "seg_end_frames": seg_end_frames, "feed_lag": 0.0, "process_max": 0.001}


SNAP = {"host": "m1-mini", "at": T0, "loadavg": [5.0, 6.0, 7.0], "ncpu": 8, "memory_pressure": "warning",
        "memory_free_pct": 40, "swap_used_mb": 10000.0}


def ideal_run(k: int, **kw) -> dict:
    return {"name": f"s-r{k}", "stamp": "s", "repeat": k, "started": T0, "wall": 600.0, "load_before": SNAP,
            "load_after": SNAP, "server_before": {"loadavg": [1.0]}, "server_after": {"loadavg": [1.0]},
            "guard_checks": [{"host": SNAP, "reasons": []}], "guard_pauses": [],
            "records": [ideal_record(e, **kw) for e in MANIFEST["items"]], "feed_lag_max": 0.0, "process_max": 0.001}


@pytest.fixture(scope="module")
def ideal_export():
    meta = {"stamp": "s", "host": "m1-mini", "prereg_commit": _commit_of_manifest() or "unknown"}
    return B.build_export([ideal_run(1), ideal_run(2)], MANIFEST, MANIFEST_SHA, meta)


def write(tmp_path: Path, export: dict, stem="2026-11-24-m1-mini-r6-closing-phrases"):
    B.write_export(export, tmp_path / stem)
    readme = tmp_path / "README.md"
    readme.write_text(f"[results]({stem}.md)\n")
    return tmp_path / f"{stem}.json", readme


def run_checker(js, readme):
    return check.main([str(js), "--readme", str(readme)])


# -- the corpus --

def test_the_committed_manifest_is_the_corpus(testlog):
    p = corpus.manifest_problems(MANIFEST)
    testlog(p)
    assert p == []
    assert MANIFEST["count"] == 70 and MANIFEST["prereg"] == corpus.PREREG


@pytest.mark.parametrize("mutate", ["text", "gap", "expected", "prereg", "sha"])
def test_a_changed_manifest_is_caught(mutate, testlog):
    m = copy.deepcopy(MANIFEST)
    if mutate == "text":
        m["items"][0]["segments"][-1]["say"] = "Done."
    elif mutate == "gap":
        m["items"][3]["labels"]["segments"][2]["start"] += 0.1
    elif mutate == "expected":
        m["expected_by_hold"]["x01"]["500"]["kind"] = "end"
    elif mutate == "prereg":
        m["prereg"]["threshold"]["max_false_ends"] = 3
    else:
        m["corpus_sha256"] = "0" * 64
    p = corpus.manifest_problems(m)
    testlog(mutate, p)
    assert p


def test_expected_outcomes_of_the_traps(testlog):
    by = {i["id"]: i for i in corpus.items()}
    x = by["x04"]  # 650 ms between "go ahead" and "right away"
    assert corpus.expected(x, 500) == {"kind": "end", "segment": 1, "phrase": "go ahead", "text": x["text"]}
    assert corpus.expected(x, 800)["kind"] == "go_ahead_now" and corpus.expected(x, 800)["segment"] == 2
    testlog(x)


# -- silences and the transcript at a hold --

def test_silences_from_events(testlog):
    ev = [{"kind": "speech_started", "frame": 40, "t": 1}, {"kind": "pause", "frame": 100, "t": 2},
          {"kind": "speech_started", "frame": 130, "t": 3}, {"kind": "pause", "frame": 200, "t": 4}]
    s = B.silences(ev, 400)
    testlog(s)
    assert s[0]["start"] == pytest.approx(100 * 0.02 - 0.5 - 0.4) and s[0]["end"] == pytest.approx(130 * 0.02 - 0.5 - 0.2)
    assert s[1]["end"] is None and s[1]["frame"] == 200


def test_request_for_a_hold(testlog):
    reqs = [{"frame": 90, "sent": 1, "done": 2, "words": [], "error": None},
            {"frame": 120, "sent": 3, "done": 4, "words": [], "error": None},
            {"frame": 300, "sent": 5, "done": 6, "words": [], "error": None}]
    hold = {"frame": 150}
    assert B.request_for(hold, 800, reqs)["frame"] == 120  # newest before the hold that covers its eos (110)
    assert B.request_for({"frame": 150}, 200, reqs)["frame"] == 300  # none covers eos 140 by then: wait for the next
    assert B.request_for({"frame": 500}, 200, reqs) is None
    testlog("ok")


# -- the replay and the classification on the ideal run --

def test_ideal_counts_follow_from_the_corpus(ideal_export, testlog):
    rows = ideal_export["rows"]
    testlog(json.dumps({k: {c: r[c] for c in ("false_ends_max", "missed_ends_max", "go_ahead_uninvited_max",
                                               "other_wrong_kind_max", "traps_right_min")} for k, r in rows.items()}))
    for k, r in rows.items():
        p, h = r["pause_ms"], r["hold_ms"]
        # missed: the closing phrases whose scripted pause is shorter than the pause value
        assert r["missed_ends_max"] == 6 * sum(x < p for x in corpus.PAUSES_MS), k
        assert r["go_ahead_uninvited_max"] == 0 and r["other_wrong_kind_max"] == 0, k
        assert r["traps_right_min"] == 10, k
        # false ends: form 3's lone phrases with a pause of at least p and more speech no sooner than h
        f3 = [i for i in corpus.items() if i.get("form") == 3]
        want = sum(i["pre_pause_ms"] >= p and i["follow_ms"] >= h for i in f3)
        assert r["false_ends_max"] == want, k
        assert r["wait"]["median"] == pytest.approx(h / 1000, abs=0.021), k
    assert ideal_export["pick"]["pause_ms"] == 200 and ideal_export["pick"]["hold_ms"] == 800
    assert all(d["identical"] for d in ideal_export["determinism"].values())


def test_the_text_without_the_phrase(testlog):
    e = next(x for x in MANIFEST["items"] if x["id"] == "c28")  # "ask me before sending it"
    d = B.decide_record(ideal_record(e), 200, 800)["decision"]
    testlog(d)
    assert d["kind"] == "confirm_first" and d["phrase"] == "ask me before sending"
    assert d["closing_words"] == "ask me before sending it" and d["text"] == "The search box loses focus after each letter Fix the re-render."


def test_a_count_is_the_largest_over_the_runs(testlog):
    # Run 2's STT drops "away." everywhere: the traps' "go ahead right away" becomes "go ahead right".
    runs = [ideal_run(1), ideal_run(2, drop_word="away.")]
    rows, det = B.build_rows(runs, MANIFEST)
    r = rows["200/800"]
    testlog(r["traps_right_per_run"], det["200/800"])
    assert r["traps_right_per_run"][0] == 10 and r["traps_right_per_run"][1] < 10
    assert r["traps_right_min"] == r["traps_right_per_run"][1]
    assert not det["200/800"]["identical"]


def test_classify_cases(testlog):
    entry = next(x for x in MANIFEST["items"] if x["id"] == "c01")  # "go", an end command
    exp = MANIFEST["expected_by_hold"]["c01"]["800"]
    end = entry["labels"]["segments"][-1]["end"]
    marks = [None, None, T0]

    def got(kind, phrase_end):
        return {"decision": {"kind": kind, "phrase_end": phrase_end}, "decision_wall": T0 + 0.9}

    ok = B.classify(entry, exp, got("end", end), marks)
    assert ok["at_phrase"] and not ok["missed_end"] and ok["wait"] == pytest.approx(0.9)
    bad = B.classify(entry, exp, got("go_ahead_now", end), marks)
    assert bad["go_ahead_uninvited"] and not bad["other_wrong_kind"]
    other = B.classify(entry, exp, got("confirm_first", end), marks)
    assert other["other_wrong_kind"] and not other["go_ahead_uninvited"]
    early = B.classify(entry, exp, got("end", end - 1.0), marks)
    assert early["missed_end"] and early["early_in_closing"]
    none = B.classify(entry, exp, {"decision": {"kind": "none"}, "decision_wall": None}, marks)
    assert none["missed_end"] and none["wait"] is None
    testlog(ok, bad, other, early, none)


# -- the checker --

def test_the_checker_passes_a_complete_export(ideal_export, tmp_path, testlog):
    if _commit_of_manifest() is None:
        pytest.skip("the manifest is not committed yet")
    js, readme = write(tmp_path, ideal_export)
    code = run_checker(js, readme)
    testlog(code)
    assert code == check.PASS


def test_no_passing_pair_is_valid_and_fails(tmp_path, testlog):
    if _commit_of_manifest() is None:
        pytest.skip("the manifest is not committed yet")
    meta = {"stamp": "s", "host": "m1-mini", "prereg_commit": _commit_of_manifest()}
    slow = B.build_export([ideal_run(1, stt_secs=2.0), ideal_run(2, stt_secs=2.0)], MANIFEST, MANIFEST_SHA, meta)
    assert slow["pick"]["hold_ms"] is None and slow["verdict"] == "FAIL"
    js, readme = write(tmp_path, slow)
    code = run_checker(js, readme)
    testlog(code)
    assert code == check.FAIL


def _mutations():
    def count(e):
        e["rows"]["200/800"]["false_ends_max"] = 0 if e["rows"]["200/800"]["false_ends_max"] else 1

    def stt_word(e):  # t26's stored "go ahead now." loses "now.": a lone end command before a 1.3 s silence
        rec = next(r for r in e["runs"][0]["records"] if r["id"] == "t26")
        for q in rec["requests"]:
            q["words"] = [w for w in q["words"] if w[0] != "now."]

    def prereg(e):
        e["prereg"]["threshold"]["max_missed_ends"] = 10

    def manifest_sha(e):
        e["manifest"]["sha256"] = "0" * 64

    def drop_run(e):
        e["runs"].pop()

    def the_pick(e):
        e["pick"]["hold_ms"] = 500

    def commit(e):
        e["meta"]["prereg_commit"] = "0" * 40

    def schema(e):
        e["schema"] = "something else"

    def load(e):
        e["runs"][0]["load_before"]["memory_pressure"] = None

    return {"count": count, "stt_word": stt_word, "prereg": prereg, "manifest_sha": manifest_sha,
            "drop_run": drop_run, "pick": the_pick, "commit": commit, "schema": schema, "load": load}


@pytest.mark.parametrize("name", sorted(_mutations()))
def test_a_mutated_export_fails_the_checker(name, ideal_export, tmp_path, testlog, capsys):
    if _commit_of_manifest() is None:
        pytest.skip("the manifest is not committed yet")
    js, readme = write(tmp_path, ideal_export)
    e = json.loads(js.read_text())
    _mutations()[name](e)
    js.write_text(json.dumps(e))
    code = run_checker(js, readme)
    testlog(name, code, capsys.readouterr().out[-600:])
    assert code == check.INVALID


def test_the_checker_needs_the_readme_link_and_the_markdown(ideal_export, tmp_path, testlog):
    if _commit_of_manifest() is None:
        pytest.skip("the manifest is not committed yet")
    js, readme = write(tmp_path, ideal_export)
    readme.write_text("nothing\n")
    assert run_checker(js, readme) == check.INVALID
    write(tmp_path, ideal_export)
    js.with_suffix(".md").unlink()
    assert run_checker(js, readme) == check.INVALID
    testlog("ok")


# -- the real VAD --

def test_run_item_with_the_real_vad(testlog):
    pytest.importorskip("pipecat")
    pytest.importorskip("aiohttp")
    entry = next(x for x in MANIFEST["items"] if x["id"] == "x04")
    if not (corpus.WAV_DIR / entry["wav"]).exists():
        pytest.skip("the corpus WAVs are not here")
    import asyncio

    calls = []

    async def fake_words(stt, pcm16):
        calls.append(len(pcm16))
        return "", []

    real, B.transcribe_words = B.transcribe_words, fake_words
    try:
        rec = asyncio.run(B.run_item(entry, corpus.WAV_DIR, stt=None))
    finally:
        B.transcribe_words = real
    ideal = ideal_record(entry)
    testlog(json.dumps({k: rec["events"][k] for k in rec["events"]})[:2000])
    assert sorted(rec) == sorted(ideal) and sorted(rec["events"]) == sorted(ideal["events"])
    assert len(calls) == len(rec["requests"]) >= 3
    # The real VAD reports every silence the ideal one does, its end of speech within 60 ms. It may
    # report more: it counts the START_SECS it takes to confirm resumed speech as silence, so a gap
    # reads as up to gap + START_SECS (x04's 650 ms gap is a pause at stop_secs 0.8). That is the
    # conductor's own measurement, which the run keeps; the test pins the property down.
    segs = entry["labels"]["segments"]
    gaps = [(a["end"], b["start"] - a["end"]) for a, b in zip(segs, segs[1:])]
    for v in B.VALUES:
        real_p = [s["start"] for s in B.silences(rec["events"][str(v)], v)]
        ideal_p = [s["start"] for s in B.silences(ideal["events"][str(v)], v)]
        assert all(any(abs(a - b) <= 0.06 for a in real_p) for b in ideal_p), (v, real_p, ideal_p)
        for a in real_p:
            if not any(abs(a - b) <= 0.06 for b in ideal_p):
                g = next(g for e, g in gaps if abs(a - e) <= 0.06)
                assert g + B.START_SECS + 0.06 >= v / 1000, (v, a, g)
