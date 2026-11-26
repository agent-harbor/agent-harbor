# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The end_silence_ms sweep (end_silence_bench.py) and its check
(check_end_silence_results.py), VUC-R2.

- analyze() on event sequences: an early end at an inserted pause, at one
  of say's own pauses, inside speech; the end of input and its wait.
- build_rows(): a value's count is the largest over the runs; determinism.
- pick(): the smallest value within the threshold, none, and the dictation
  corpus's disagreement.
- guard_reasons(): each of the operator's pause conditions, every one listed;
  the rolling 10-minute swap window (2026-11-26) against the original rule;
  LoadGuard keeps the rule version its stamp started with.
- label_dictation() on synthetic PCM (needs numpy).
- run_utterance(): the conductor's real TurnDetector and Silero VAD over a
  real `say -o` WAV, fed in real time (needs the conductor venv and `say`;
  nothing is played).
- check_end_silence_results on a synthetic complete export: it passes, and
  each mutation fails with its own problem.

Each test appends to its own log file (cache.noindex/test-logs/ at the
repository root, or $VUC_TEST_LOG_DIR); on success little is printed.

Doubles, and why each is justified:
- Synthetic run records for the analysis and export tests: a real export is
  four real-time runs of both corpora (about 40 minutes); the records have
  the shape run_utterance writes (checked against a real one in
  test_run_utterance_with_the_real_vad), produced by an ideal VAD that
  pauses exactly `value` after each gap at least that long.
- A scripted guard.host_load in test_guard_prints_when_the_pause_reason_changes:
  the host's real load, memory and swap cannot be steered by a test.
"""

import asyncio
import copy
import hashlib
import json
import os
import shutil
from pathlib import Path

import pytest

import check_end_silence_results as check
import end_silence_bench as es
import guard
import turn_bench as tb

ROOT = Path(__file__).resolve().parents[4]
LOG_DIR = Path(os.environ.get("VUC_TEST_LOG_DIR", ROOT / "cache.noindex" / "test-logs"))
PREREG = es.load_prereg()
VALUES = es.values(PREREG)


@pytest.fixture(autouse=True)
def log(request):
    """This test's own log file."""
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    path = LOG_DIR / f"test_end_silence-{request.node.name}.log"
    with path.open("w") as f:
        def write(*parts):
            f.write(" ".join(str(p) for p in parts) + "\n")
            f.flush()
        write("test", request.node.nodeid)
        yield write
        write("finished")


# --------------------------------------------------------------------------
# synthetic records (an ideal VAD)
# --------------------------------------------------------------------------

def labels_for(pauses_ms, natural=()):
    """Speech from 0; each inserted pause 1.0 s after the previous speech; the true end 1.0 s after the last.
    natural: (start, secs) gaps added as say's own pauses."""
    pos, pauses = 1.0, []
    for ms in pauses_ms:
        pauses.append({"start": round(pos, 3), "end": round(pos + ms / 1000, 3), "secs": ms / 1000, "inserted_ms": ms})
        pos += ms / 1000 + 1.0
    return {"speech_start": 0.0, "true_end": round(pos, 3), "secs": round(pos + 0.05, 3), "pauses": pauses,
            "natural": [{"start": s, "end": round(s + d, 3), "secs": d} for s, d in natural]}


def ideal_record(utt, corpus, labels, values=VALUES, lag=0.004, extra=None):
    """What run_utterance records for a VAD that reports a pause `value` after
    every gap at least that long (and after the true end)."""
    t0f, base = 25, 1000.0
    gaps = [(g["start"], g["secs"]) for g in labels["pauses"] + labels.get("natural", [])]
    events = {}
    for v in values:
        s = v / 1000
        ev = [{"kind": "speech_started", "t": base, "frame": t0f}]
        for start, secs in sorted(gaps) + [(labels["true_end"], 99.0)]:
            if secs >= s:
                pos = start + s
                ev.append({"kind": "pause", "t": round(base + pos + lag, 4), "frame": t0f + round(pos / 0.02),
                           "eos": round(base + start, 4)})
                if start < labels["true_end"]:
                    ev.append({"kind": "resumed", "t": round(base + start + secs + 0.2, 4),
                               "frame": t0f + round((start + secs + 0.2) / 0.02)})
        ev.extend((extra or {}).get(v, []))
        ev.sort(key=lambda e: e["frame"])
        events[str(v)] = ev
    return {"utt": utt, "corpus": corpus, "t0_frame": t0f, "frames": 0,
            "true_end_frame": t0f + round(labels["true_end"] / 0.02), "true_end_t": round(base + labels["true_end"], 4),
            "events": events, "feed_lag": 0.01, "process_max": 0.003, "frames_over_budget": 0}


def snap(load1=6.0, mp="warning", free=40, swap=10000.0):
    return {"host": "m1-mini", "at": 1.0, "loadavg": [load1, 5.0, 5.0], "ncpu": 10, "memory_pressure": mp,
            "memory_free_pct": free, "swap_used_mb": swap}


# --------------------------------------------------------------------------
# analysis
# --------------------------------------------------------------------------

def test_analyze_early_ends_and_wait(log):
    lab = labels_for([1200, 500], natural=[(0.5, 0.3)])
    rec = ideal_record("x", "turn", lab)
    a1000 = es.analyze(lab, rec, 1000)
    log(a1000)
    assert [p["outcome"] for p in a1000["pauses"]] == ["early", "held"]
    assert a1000["early"] == 1 and a1000["early_natural"] == 0 and a1000["early_inside_speech"] == 0
    assert a1000["end"]["wait_audio"] == pytest.approx(1.0) and a1000["end"]["wait"] == pytest.approx(1.004)
    a1250 = es.analyze(lab, rec, 1250)
    assert a1250["early"] == 0 and a1250["end"]["wait_audio"] == pytest.approx(1.25, abs=0.011)  # frame-rounded


def test_analyze_natural_and_inside_speech(log):
    lab = labels_for([2000], natural=[(3.5, 0.4)])
    extra = {1000: [{"kind": "pause", "t": 1000.3, "frame": 25 + 15, "eos": 999.0},  # 0.3 s: before any gap
                    {"kind": "pause", "t": 1003.86, "frame": 25 + 193, "eos": 1002.86}]}  # in the natural gap
    rec = ideal_record("x", "dictation", lab, extra=extra)
    a = es.analyze(lab, rec, 1000)
    log(a)
    assert a["early"] == 1 and a["early_natural"] == 1 and a["early_inside_speech"] == 1
    s = es.summarize([a])
    assert s["inputs_ended_early"] == 1 and s["early"] == 1 and s["by_pause_ms"] == {"2000": {"pauses": 1, "early": 1}}


def test_missed_end(log):
    lab = labels_for([300])
    rec = ideal_record("x", "turn", lab)
    rec["events"]["1000"] = [e for e in rec["events"]["1000"] if e["kind"] != "pause"]
    a = es.analyze(lab, rec, 1000)
    assert a["end"] is None and es.summarize([a])["missed_end"] == 1


def synth_runs(corpora, repeats=2, mutate=None):
    """Runs over synthetic corpora ({corpus: [(id, pauses_ms)]}), one per corpus and repeat."""
    runs, labels = [], {}
    for k in range(1, repeats + 1):
        for c, items in corpora.items():
            recs = []
            for uid, pauses in items:
                labels[uid] = labels_for(pauses)
                recs.append(ideal_record(uid, c, labels[uid]))
            r = {"name": f"s-{c}-r{k}", "corpus": c, "repeat": k, "load_before": snap(), "load_after": snap(),
                 "guard_checks": [{"host": snap(load1=9.5), "reasons": []}], "guard_pauses": [], "records": recs,
                 "wall": 10.0, "feed_lag_max": 0.01, "process_max": 0.003}
            if mutate:
                mutate(r)
            runs.append(r)
    return runs, labels


def test_rows_take_the_largest_count_over_runs(log):
    def mutate(r):
        if r["repeat"] == 2:  # the second run also ends early at a's 1000-ms pause at 1250 ms
            rec = r["records"][0]
            rec["events"]["1250"].append({"kind": "pause", "t": 1002.25, "frame": 25 + 113, "eos": 1001.0})
            rec["events"]["1250"].sort(key=lambda e: e["frame"])

    runs, labels = synth_runs({"turn": [("a", [1000]), ("b", [1500])]}, mutate=mutate)
    rows, det = es.build_rows(runs, labels, VALUES)
    log(rows["turn"]["1250"], det["turn"]["1250"])
    assert rows["turn"]["1000"]["early_max"] == 2 and rows["turn"]["1000"]["early_per_run"] == [2, 2]
    assert rows["turn"]["1250"]["early_per_run"] == [1, 2] and rows["turn"]["1250"]["early_max"] == 2
    assert det["turn"]["1250"] == {"runs": 2, "identical": False, "differing_utterances": ["a"]}
    assert det["turn"]["1000"]["identical"] is True
    assert rows["turn"]["1500"]["early_max"] == 1 and rows["turn"]["1750"]["early_max"] == 0
    assert rows["turn"]["2000"]["wait"]["n"] == 4


def rows_with(turn_early: dict, dict_early: dict, turn_pauses=44, dict_pauses=80):
    def r(e, n):
        return {"early_max": e, "pauses": n}
    return {"turn": {str(v): r(turn_early[v], turn_pauses) for v in VALUES},
            "dictation": {str(v): r(dict_early[v], dict_pauses) for v in VALUES}}


def test_pick_smallest_within_threshold(log):
    turn = dict(zip(VALUES, [11, 3, 1, 0, 0, 0, 0]))
    dic = dict(zip(VALUES, [70, 60, 50, 40, 30, 15, 2]))
    p = es.pick(rows_with(turn, dic), PREREG)
    log(p)
    assert p["value_ms"] == 1500 and p["meets"] == [1500, 1750, 2000, 2500, 3000]
    assert p["dictation"]["disagrees"] is True and p["dictation"]["early_at_pick"] == 50
    assert p["dictation"]["smallest_value_within_rate"] is None  # 2/80 > 1/44
    assert check.independent_pick(rows_with(turn, dic)["turn"], VALUES, 1) == 1500


def test_pick_none_and_agreement(log):
    turn = dict(zip(VALUES, [5, 5, 5, 4, 3, 2, 2]))
    p = es.pick(rows_with(turn, dict(zip(VALUES, [0] * 7))), PREREG)
    assert p["value_ms"] is None and p["how"].startswith("none") and p["dictation"]["disagrees"] is None
    turn = dict(zip(VALUES, [1, 0, 0, 0, 0, 0, 0]))
    p = es.pick(rows_with(turn, dict(zip(VALUES, [1, 1, 0, 0, 0, 0, 0]))), PREREG)
    log(p)
    assert p["value_ms"] == 1000 and p["dictation"]["disagrees"] is False  # 1/80 within 1/44
    assert p["dictation"]["smallest_value_within_rate"] == 1000


def test_guard_reasons(log):
    first, lim = snap(swap=10000.0), es.GUARD_LIMITS
    assert es.guard_reasons(snap(), first, lim) == []  # plain warning is m1-mini's normal level
    assert es.guard_reasons(snap(load1=16.5), first, lim) == ["1-minute load 16.5 > 16"]
    assert es.guard_reasons(snap(mp="critical"), first, lim) == ["memory pressure critical"]
    assert es.guard_reasons(snap(free=19), first, lim)[0].startswith("memory pressure warning with 19 %")
    assert es.guard_reasons(snap(mp="normal", free=10), first, lim) == []
    assert es.guard_reasons(snap(swap=11100.0), first, lim)[0].startswith("swap grew 1100 MB")
    assert es.guard_reasons(snap(swap=11000.0), first, lim) == []


def test_guard_prints_when_the_pause_reason_changes(log, tmp_path, monkeypatch, capsys):
    seq = [snap(load1=24.5, swap=10000.0), snap(load1=20.0, swap=10000.0), snap(load1=6.0, swap=11500.0),
           snap(load1=6.5, swap=11600.0), snap(load1=6.0, swap=10500.0)]
    monkeypatch.setattr(es.guard, "host_load", lambda: dict(seq.pop(0), at=1.0))
    (tmp_path / "first.json").write_text(json.dumps(snap(swap=10000.0)))
    lg = es.LoadGuard(tmp_path / "first.json", recheck_secs=0)
    checks, pauses = [], []
    lg.wait_clear(checks, pauses)
    out = capsys.readouterr().out.splitlines()
    log(out)
    assert len(out) == 2 and "load 24.5" in out[0] and "now (swap grew 1500 MB" in out[1]
    assert len(checks) == 5 and len(pauses) == 1


def at(t, **kw):
    return dict(snap(**kw), at=float(t))


def test_guard_reasons_lists_every_reason(log):
    first = snap(swap=10000.0)
    got = es.guard_reasons(snap(load1=20.0, mp="critical", swap=11500.0), first, es.GUARD_LIMITS)
    log(got)
    assert [r.split()[0] for r in got] == ["1-minute", "memory", "swap"]


def test_guard_rolling_swap_window(log):
    lim = es.GUARD_RULES["rolling-10-min"]
    first = at(0, swap=10000.0)
    # Grown 1.5 GB since the first check, but only 0.4 GB within the last 10 minutes: no pause.
    hist = [at(500, swap=11100.0), at(800, swap=11300.0)]
    assert es.guard_reasons(at(1200, swap=11500.0), first, lim, hist) == []
    # The original rule pauses on the same readings.
    assert es.guard_reasons(at(1200, swap=11500.0), first, es.GUARD_LIMITS)[0].startswith("swap grew 1500 MB")
    # Grown 1.1 GB within 10 minutes: pause, against the lowest reading inside the window.
    hist = [at(500, swap=9000.0), at(700, swap=10400.0), at(900, swap=10200.0)]
    got = es.guard_reasons(at(1200, swap=11300.0), first, lim, hist)
    log(got)
    assert got == ["swap grew 1100 MB within the last 10 minutes (> 1024)"]
    # Exactly 1024 MB is not more than the limit.
    assert es.guard_reasons(at(100, swap=11024.0), first, lim, []) == []


def test_load_guard_keeps_the_rule_its_stamp_started_with(log, tmp_path, monkeypatch):
    readings = iter([at(0, swap=10000.0)] + [at(60 * k, swap=10000.0 + 300 * k) for k in range(1, 20)])
    monkeypatch.setattr(es.guard, "host_load", lambda: next(readings))
    old = tmp_path / "old" / "guard-first.json"
    old.parent.mkdir()
    old.write_text(json.dumps(at(0, swap=10000.0)))  # written before 2026-11-26: no rule recorded
    assert es.LoadGuard(old).rule == "since-first-check"
    new = es.LoadGuard(tmp_path / "new" / "guard-first.json")
    assert new.rule == "rolling-10-min"
    assert json.loads((tmp_path / "new" / "guard-first.json").read_text())["guard_rule"] == "rolling-10-min"
    assert es.LoadGuard(tmp_path / "new" / "guard-first.json").rule == "rolling-10-min"
    with pytest.raises(ValueError):
        es.LoadGuard(tmp_path / "x" / "guard-first.json", rule="nonsense")
    # Swap rising 300 MB a minute: the rolling rule pauses once 4 readings span more than 1 GB.
    out = [new.reasons(at(60 * k, swap=10000.0 + 300 * k)) for k in range(1, 6)]
    log(out)
    assert [bool(r) for r in out] == [False, False, False, True, True]
    assert es.lg_first(tmp_path / "new")["guard_rule"] == "rolling-10-min" and es.lg_first(tmp_path / "none") == {}


def test_label_dictation_synthetic(log):
    np = pytest.importorskip("numpy")
    rate = 16000

    def tone(s):
        t = np.arange(int(s * rate)) / rate
        return (3000 * np.sin(2 * np.pi * 220 * t)).astype(np.int16)

    def quiet(s):
        return np.zeros(int(s * rate), dtype=np.int16)

    pcm = np.concatenate([quiet(0.2), tone(1.0), quiet(0.3), tone(0.8), quiet(1.5), tone(1.0), quiet(0.1)])
    lab = es.label_dictation(pcm, [1500])
    log(lab)
    assert [p["inserted_ms"] for p in lab["pauses"]] == [1500] and len(lab["natural"]) == 1
    assert lab["true_end"] == pytest.approx(4.8, abs=0.021)
    with pytest.raises(ValueError):
        es.label_dictation(pcm, [1500, 2000])
    with pytest.raises(ValueError):
        es.label_dictation(pcm, [3000])  # 1.5 s measured where 3000 ms were inserted


def test_run_utterance_with_the_real_vad(tmp_path, monkeypatch, log):
    pytest.importorskip("pipecat")
    if shutil.which("say") is None:
        pytest.skip("needs macOS say")
    monkeypatch.setattr(es, "OUT", tmp_path)
    u = {"id": "p", "say": tb.say_text("Please add a test where the {1500} file is missing."), "pauses_ms": [1500]}
    path = es.make_dictation_wav(u, "Samantha")
    u.update(wav=str(path), labels=es.label_dictation(tb.read_pcm(path), [1500]))
    rec = asyncio.run(es.run_utterance(u, [1000, 2000], "dictation"))
    log(json.dumps(rec)[:2000])
    a1, a2 = es.analyze(u["labels"], rec, 1000), es.analyze(u["labels"], rec, 2000)
    log(a1, a2)
    assert a1["early"] == 1 and a2["early"] == 0
    assert 0.9 < a1["end"]["wait"] < 1.3 and 1.9 < a2["end"]["wait"] < 2.3
    assert rec["feed_lag"] < 0.2
    json.dumps(rec)


# --------------------------------------------------------------------------
# export and check
# --------------------------------------------------------------------------

def synth_corpora():
    """Both registered corpora with synthetic labels and the registered hashes."""
    out = {}
    for c in es.CORPORA:
        hashes = PREREG[f"{c}_corpus"]["sha256"]
        out[c] = [dict(u, sha256=hashes[u["id"]], labels=labels_for(u["pauses_ms"])) for u in es.corpus_set(PREREG, c)]
    return out


def synth_export(tmp_path=None):
    corpora = synth_corpora()
    runs = []
    for k in (1, 2):
        for c in es.CORPORA:
            runs.append({"name": f"s-{c}-r{k}", "stamp": "s", "corpus": c, "repeat": k, "load_before": snap(),
                         "load_after": snap(load1=7.0), "guard_checks": [], "guard_pauses": [], "wall": 1.0,
                         "records": [ideal_record(u["id"], c, u["labels"]) for u in corpora[c]],
                         "feed_lag_max": 0.01, "process_max": 0.003})
    sha = es.prereg_sha256()
    checks = {c: es.corpus_check(PREREG, c, corpora[c]) for c in es.CORPORA}
    ex = es.build_export(runs, corpora, copy.deepcopy(PREREG), sha, {"stamp": "s", "host": "m1-mini"}, checks)
    return json.loads(json.dumps(ex)), sha


def run_check(ex, sha, md=None, readme="see 2026-11-22-m1-mini-end-silence.md"):
    md = es.markdown(ex, "2026-11-22-m1-mini-end-silence") if md is None else md
    return check.check(ex, PREREG, sha, md, readme, "2026-11-22-m1-mini-end-silence")


def test_a_complete_export_passes(log):
    ex, sha = synth_export()
    problems = run_check(ex, sha)
    log(problems, ex["pick"])
    assert problems == []
    # The ideal VAD ends at every 1200-ms pause up to 1000 ms (the 11 of them), at none from 1250 ms.
    assert ex["rows"]["turn"]["1000"]["early_max"] == 11 and ex["pick"]["value_ms"] == 1250
    assert ex["pick"]["dictation"]["disagrees"] is True


@pytest.mark.parametrize("mutation, expected", [
    (lambda ex: ex["pick"].update(value_ms=1000), "pick: not equal"),
    (lambda ex: ex["rows"]["turn"]["1000"].update(early_max=0), "rows: not equal"),
    (lambda ex: ex["prereg"]["threshold"].update(max_early=2), "pre-registration is not"),
    (lambda ex: ex["prereg"]["values_ms"].pop(), "pre-registration is not"),
    (lambda ex: ex.update(prereg_sha256="0" * 64), "prereg_sha256"),
    (lambda ex: ex["runs"][0].pop("load_before"), "counted run(s)"),
    (lambda ex: ex["runs"].pop(), "counted run(s)"),
    (lambda ex: ex["runs"][1]["records"].pop(), "exactly once"),
    (lambda ex: ex["corpora"]["dictation"][0].update(sha256="ab" * 32), "not the registered one"),
    (lambda ex: ex["corpora"]["turn"][0].update(text="something else"), "turn corpus is not the registered"),
    (lambda ex: ex["runs"][0]["records"][0]["events"]["1000"].insert(
        1, {"kind": "pause", "t": 1000.1, "frame": 26, "eos": 999.0}), "rows: not equal"),
    (lambda ex: ex["corpus_checks"]["dictation"].update(sha256_match=0), "corpus_checks"),
    (lambda ex: ex.update(schema="x"), "schema"),
])
def test_each_mutation_fails(mutation, expected, log):
    ex, sha = synth_export()
    md = es.markdown(ex, "2026-11-22-m1-mini-end-silence")
    mutation(ex)
    problems = run_check(ex, sha, md=md)
    log(expected, problems)
    assert any(expected in p for p in problems), problems


def test_markdown_problems(log):
    ex, sha = synth_export()
    md = es.markdown(ex, "2026-11-22-m1-mini-end-silence")
    p = run_check(ex, sha, md=md.replace("Picked: end_silence_ms = 1250", "Picked: 1500"))
    assert any("does not state the pick" in x for x in p)
    p = run_check(ex, sha, md="\n".join(ln for ln in md.splitlines() if not ln.startswith("| 1750 |")))
    assert any("no row for 1750" in x for x in p)
    p = run_check(ex, sha, readme="nothing")
    log(p)
    assert any("does not link" in x for x in p)


def test_main_reads_files(tmp_path, capsys, log):
    ex, sha = synth_export()
    stem = tmp_path / "2026-11-22-m1-mini-end-silence"
    es.write_export(ex, stem)
    readme = tmp_path / "README.md"
    readme.write_text("results: 2026-11-22-m1-mini-end-silence.md\n")
    rc = check.main([str(stem.with_suffix(".json")), "--readme", str(readme)])
    out = capsys.readouterr().out
    log(out)
    assert rc == 0 and "PASS" in out
    assert hashlib.sha256(es.PREREG_PATH.read_bytes()).hexdigest() == sha
