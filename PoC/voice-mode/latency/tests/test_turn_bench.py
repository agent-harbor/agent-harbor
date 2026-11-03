# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The end-of-turn bench (turn_bench.py) and its check (check_turn_results.py).

- analyze() on event sequences of each mode: what counts as a false
  cut-off, a held or vetoed pause, the end decision, a retraction.
- label() on real `say` audio with an inserted [[slnc]] pause.
- run_utterance(): the real TurnDetector with the real Silero VAD over a real
  `say` WAV, real-time paced, as the bench drives it.
- build_export() and check_turn_results on a synthetic complete export: it
  passes, and each mutation fails with its own problem.

Doubles, and why each is justified:
- Synthetic run records for the export tests: a real export is 18+ runs of
  the whole utterance set in real time (about an hour); the records have the
  same shape run_utterance writes (checked against a real one in
  test_run_utterance_with_the_real_vad).
- FixedModel in place of the Smart Turn ONNX model in the real-VAD test: the
  test is about the bench's recording and analysis of a veto, so the
  verdicts must be known (incomplete at the pause, complete at the end).
"""

import asyncio
import copy
import json
import shutil
import time

import pytest

import check_turn_results as check
import guard
import turn_bench as tb

PROV = tb.PROVISIONAL


def labels_for(u):
    """Synthetic labels: speech from 0, each pause 1.0 s after the previous end, the true end 1.0 s after the last."""
    pos, pauses = 1.0, []
    for ms in u["pauses_ms"]:
        pauses.append({"start": round(pos, 3), "end": round(pos + ms / 1000, 3), "secs": ms / 1000, "inserted_ms": ms})
        pos += ms / 1000 + 1.0
    return {"speech_start": 0.0, "true_end": round(pos, 3), "secs": round(pos + 0.05, 3), "pauses": pauses}


def synth_record(u, labels, vad, mode, step=0.035):
    """What run_utterance records for an ideal VAD (it pauses vad s into every
    gap longer than vad) and a Smart Turn that calls a clause pause and the
    true end complete, a hesitation not."""
    t0f, base, ev, seq = 25, 1000.0, [], 0

    def add(kind, pos, **kw):
        ev.append(dict(kind=kind, t=round(base + pos, 4), frame=t0f + round(pos / 0.02), **kw))

    gaps = [(p["start"], p["secs"]) for p in labels["pauses"]] + [(labels["true_end"], 9.0)]
    for i, (start, secs) in enumerate(gaps):
        if secs <= vad:
            continue
        end = i == len(gaps) - 1
        pos = start + vad
        add("pause", pos, eos=round(base + start, 4))
        complete = end or u["category"] == "clause"
        if mode == "off":
            add("turn_complete", pos, how="pause")
            continue
        seq += 1
        if mode == "veto":
            add("turn_complete", pos, how=PROV)
        add("judging", pos, seq=seq)
        outcome = ("confirmed" if complete else "vetoed") if mode == "veto" else ("complete" if complete else "incomplete")
        add("verdict", pos + step, seq=seq, p=0.9 if complete else 0.1, complete=complete, secs=0.03,
            outcome=outcome, submitted=round(base + pos, 4))
        if mode == "gate" and complete:
            add("turn_complete", pos + step, how="smart turn")
        if mode == "veto":
            add("turn_confirmed" if complete else "retracted", pos + step, how="smart turn")
    end_f = t0f + round(labels["true_end"] / 0.02)
    return {"utt": u["id"], "t0_frame": t0f, "frames": end_f + 30, "true_end_t": round(base + labels["true_end"], 4),
            "true_end_frame": end_f, "events": ev, "feed_lag": 0.0, "loop_lag_max": 0.002,
            "loop_lag_max_inference": 0.001, "loop_lag_inference_samples": 6}


def load(x):
    return {"host": "m4", "at": 0, "loadavg": [x, x, x], "ncpu": 16, "memory_pressure": "normal"}


def synth_export(load_before=3.0):
    utts = [dict(u, labels=labels_for(u), sha256="0" * 64) for u in tb.utterance_set()]
    labels = {u["id"]: u["labels"] for u in utts}
    runs = []
    for k in (1, 2):
        for name in tb.CONFIGS:
            vad, mode = tb.parse_config(name)
            recs = [synth_record(u, labels[u["id"]], vad, mode) for u in utts]
            r = {"name": f"s-{name}-r{k}", "stamp": "s", "config": name, "repeat": k, "attempt": 1, "started": 0,
                 "wall": 200, "load_before": load(load_before), "load_after": load(load_before), "feed_lag_max": 0.0,
                 "loop_lag_max": 0.002, "loop_lag_max_inference": 0.001, "loop_lag_inference_samples": 300,
                 "records": recs}
            r["analyses"] = [tb.analyze(labels[x["utt"]], x) for x in recs]
            runs.append(r)
    export = tb.build_export(runs, utts, {"stamp": "s", "host": "m4", "generated": "now"}, guard.IdleThreshold())
    for r in export["runs"]:
        r.pop("analyses")
    return export


def write(tmp_path, export, choice_line=None, link=True):
    stem = tmp_path / "2026-11-03-m4-turn-end"
    tb.write_export(export, stem)
    ch = export["choice"]
    if choice_line is None:
        choice_line = (f"Chosen turn-end configuration: `{ch['config']}`"
                       f"{' (provisional: latency not yet measured idle)' if ch['provisional'] else ''}.")
    (tmp_path / "latency-README.md").write_text(f"[results]({stem.name}.md)\n" if link else "nothing\n")
    (tmp_path / "conductor-README.md").write_text(f"## Turn end\n\n{choice_line}\n")
    return stem


def run_check(tmp_path, stem, capsys):
    rc = check.main([str(stem) + ".json", "--readme", str(tmp_path / "latency-README.md"),
                     "--conductor-readme", str(tmp_path / "conductor-README.md")])
    return rc, capsys.readouterr().out


# --------------------------------------------------------------------------
# analysis
# --------------------------------------------------------------------------

U = {"id": "x", "category": "hesitation", "pauses_ms": [800]}
LAB = {"speech_start": 0.0, "true_end": 3.0, "secs": 3.05,
       "pauses": [{"start": 1.0, "end": 1.8, "secs": 0.8, "inserted_ms": 800}]}


def test_off_cuts_every_pause_longer_than_the_stop_window():
    a = tb.analyze(LAB, synth_record(U, LAB, 0.2, "off"))
    assert [p["outcome"] for p in a["pauses"]] == ["cut"]
    assert a["end"]["how"] == "pause" and a["end"]["latency"] == pytest.approx(0.2)
    a = tb.analyze(LAB, synth_record(U, LAB, 0.9, "off"))  # the pause is shorter than the window
    assert [p["outcome"] for p in a["pauses"]] == ["no pause"]


@pytest.mark.parametrize("late", [0.04, 0.12])
def test_a_vad_pause_after_the_labelled_end_is_still_that_pause(late):
    """A soft onset: Silero still hears silence after the RMS label's pause
    end, so its pause fires up to 0.12 s later than the label's end (36 of
    the export's 636 mid-speech VAD pauses, 0.04-0.12 s). analyze()
    attributes a VAD pause to the labelled pause whose start precedes it,
    up to the next pause or the true end, so it is still that pause's: a
    cut there (off) or a hold (gate), never a cut elsewhere."""
    t0, base = 25, 1000.0
    pos = LAB["pauses"][0]["end"] + late

    def ev(kind, at, **kw):
        return dict(kind=kind, t=round(base + at, 4), frame=t0 + round(at / 0.02), **kw)

    end = LAB["true_end"] + 0.2
    off = {"utt": "x", "t0_frame": t0, "true_end_t": base + LAB["true_end"],
           "events": [ev("speech_started", 0.0), ev("pause", pos, eos=base + pos - 0.2),
                      ev("turn_complete", pos, how="pause"), ev("speech_started", pos + 0.02),
                      ev("pause", end, eos=base + end - 0.2), ev("turn_complete", end, how="pause")]}
    a = tb.analyze(LAB, off)
    assert [p["outcome"] for p in a["pauses"]] == ["cut"]
    assert a["end"]["how"] == "pause" and a["end"]["latency"] == pytest.approx(0.2)
    gate = {"utt": "x", "t0_frame": t0, "true_end_t": base + LAB["true_end"],
            "events": [ev("speech_started", 0.0), ev("pause", pos, eos=base + pos - 0.2), ev("judging", pos, seq=1),
                       ev("verdict", pos + 0.04, seq=1, p=0.1, complete=False, outcome="incomplete"),
                       ev("resumed", pos + 0.06), ev("pause", end, eos=base + end - 0.2), ev("judging", end, seq=2),
                       ev("verdict", end + 0.04, seq=2, p=0.9, complete=True, outcome="complete"),
                       ev("turn_complete", end + 0.04, how="smart turn")]}
    a = tb.analyze(LAB, gate)
    assert [p["outcome"] for p in a["pauses"]] == ["held"] and a["cut"] == 0


def test_gate_holds_a_pause_judged_incomplete_and_decides_at_the_verdict():
    a = tb.analyze(LAB, synth_record(U, LAB, 0.2, "gate"))
    assert [p["outcome"] for p in a["pauses"]] == ["held"]
    assert a["end"]["how"] == "smart turn" and a["end"]["latency"] == pytest.approx(0.235)
    clause = dict(U, category="clause")
    assert tb.analyze(LAB, synth_record(clause, LAB, 0.2, "gate"))["cut"] == 1


def test_veto_retracts_at_the_pause_and_decides_at_the_vad_pause():
    a = tb.analyze(LAB, synth_record(U, LAB, 0.2, "veto"))
    assert [p["outcome"] for p in a["pauses"]] == ["vetoed"]
    assert a["retractions"] == [{"at": "mid", "lag": pytest.approx(0.035), "how": "smart turn"}]
    assert a["end"]["how"] == "pause (veto)" and a["end"]["latency"] == pytest.approx(0.2)
    assert a["end"]["confirmed_after"] == pytest.approx(0.035)


def test_veto_at_the_true_end_costs_the_fallback():
    rec = synth_record(U, LAB, 0.2, "veto")
    end = [e for e in rec["events"] if e["kind"] == "turn_confirmed"][-1]
    end["kind"] = "retracted"
    rec["events"].append({"kind": "turn_complete", "t": round(1000.0 + 3.0 + 3.0, 4), "frame": 25 + 300,
                          "how": "silence fallback"})
    a = tb.analyze(LAB, rec)
    assert a["end"]["fallback"] and a["end"]["latency"] == pytest.approx(3.0)
    assert [r["at"] for r in a["retractions"]] == ["mid", "end"]
    s = tb.summarize_config([a])
    assert s["fallback"] == 1 and s["retractions"]["end"] == 1 and s["false_cutoff_rate"] == 0.0


def test_determinism_notices_a_changed_verdict():
    runs = {"c": [{"analyses": [tb.analyze(LAB, synth_record(U, LAB, 0.2, "gate"))]} for _ in range(2)]}
    assert tb.determinism(runs)["c"]["identical"]
    rec = synth_record(U, LAB, 0.2, "gate")
    next(e for e in rec["events"] if e["kind"] == "verdict")["p"] = 0.12
    runs["c"][1] = {"analyses": [tb.analyze(LAB, rec)]}
    d = tb.determinism(runs)["c"]
    assert not d["identical"] and d["differing_utterances"] == ["x"] and d["max_p_difference"] == pytest.approx(0.02)


# --------------------------------------------------------------------------
# real audio
# --------------------------------------------------------------------------

needs_say = pytest.mark.skipif(shutil.which("say") is None, reason="macOS say is needed")


@needs_say
def test_label_finds_the_inserted_pause(tmp_path, monkeypatch):
    monkeypatch.setattr(tb, "OUT", tmp_path)
    u = {"id": "p", "say": tb.say_text("Show me the logs of the {500} talker container."), "pauses_ms": [500]}
    pcm = tb.read_pcm(tb.make_wav(u))
    lab = tb.label(pcm, [500])
    (p,) = lab["pauses"]
    assert 0.44 <= p["secs"] <= 0.65 and 0.3 < p["start"] < lab["true_end"] - 0.5
    with pytest.raises(ValueError):
        tb.label(pcm, [])  # a pause nobody inserted is an error, not a label


@needs_say
def test_run_utterance_with_the_real_vad(tmp_path, monkeypatch):
    from turns import SmartTurnWorker

    class FixedModel:
        def __init__(self):
            self.answers = [0.1, 0.9]

        def predict(self, segment):
            time.sleep(0.04)  # about the real model's inference time, so the loop is probed while it runs
            return self.answers.pop(0) if self.answers else 0.9

    monkeypatch.setattr(tb, "OUT", tmp_path)
    u = {"id": "p", "category": "hesitation", "say": tb.say_text("Show me the logs of the {800} talker container."),
         "pauses_ms": [800]}
    path = tb.make_wav(u)
    u.update(wav=str(path), labels=tb.label(tb.read_pcm(path), [800]))
    worker = SmartTurnWorker()

    async def go():
        probe = tb.LagProbe()
        probe.start()
        try:
            return await tb.run_utterance(u, 0.2, "veto", FixedModel(), worker, probe)
        finally:
            await probe.stop()

    rec = asyncio.run(go())
    worker.close()
    a = tb.analyze(u["labels"], rec)
    assert [p["outcome"] for p in a["pauses"]] == ["vetoed"]
    assert a["end"]["how"] == "pause (veto)" and 0.15 < a["end"]["latency"] < 0.6
    assert rec["feed_lag"] < 0.1 and rec["loop_lag_inference_samples"] > 0
    json.dumps(rec)  # what the bench writes


# --------------------------------------------------------------------------
# export and check
# --------------------------------------------------------------------------

def test_a_complete_idle_export_passes(tmp_path, capsys):
    export = synth_export(load_before=3.0)
    assert export["status"] == {"decisions": "complete", "deterministic": True, "latency": "measured"}
    assert not export["choice"]["provisional"]
    rc, out = run_check(tmp_path, write(tmp_path, export), capsys)
    assert rc == 0, out
    assert "PASS" in out


def test_loaded_runs_give_blocked_latency_and_a_provisional_choice(tmp_path, capsys):
    export = synth_export(load_before=9.0)
    assert export["status"]["latency"] == "blocked" and export["choice"]["provisional"]
    assert all(r["latency_status"] == "diagnostic" for r in export["rows"].values())
    rc, out = run_check(tmp_path, write(tmp_path, export), capsys)
    assert rc == 3, out
    assert "BLOCKED" in out


def test_the_choice_follows_the_criterion():
    export = synth_export()
    rows = export["rows"]
    # Smart Turn calls clause pauses complete here, so every mode cuts some
    # pause and none is eligible; off cuts every one it pauses at.
    assert rows["vad0.2-off"]["decisions"]["false_cutoff_rate"] == 1.0
    assert export["choice"]["eligible"] == []
    pick = rows[export["choice"]["config"]]
    assert pick["mode"] in ("gate", "veto")
    # Make one configuration eligible: it must win.
    rows = copy.deepcopy(rows)
    rows["vad0.6-gate"]["decisions"].update(false_cutoff_rate=0.05)
    assert tb.choose(rows, True)["config"] == "vad0.6-gate"


def test_none_eligible_ties_break_by_exact_latency():
    """CRITERION's no-eligible sentence as choose() applies it: among the
    lowest cut-off + fallback rate, the lower median latency wins even 0.01 s
    apart (no 0.02 s tie band), and only then the cut-off rate, the VAD stop
    and off < gate < veto."""
    rows = copy.deepcopy(synth_export()["rows"])
    for r in rows.values():
        r["decisions"].update(false_cutoff_rate=0.5, fallback_rate=0.1)
        r["latency"]["median"] = 1.0
    rows["vad0.6-gate"]["decisions"].update(false_cutoff_rate=0.3, fallback_rate=0.06)
    rows["vad0.6-veto"]["decisions"].update(false_cutoff_rate=0.3, fallback_rate=0.06)
    rows["vad0.6-gate"]["latency"]["median"] = 0.63
    rows["vad0.6-veto"]["latency"]["median"] = 0.62
    ch = tb.choose(rows, False)
    assert ch["eligible"] == [] and ch["config"] == "vad0.6-veto"
    rows["vad0.6-veto"]["latency"]["median"] = 0.63  # equal latency: gate before veto
    assert tb.choose(rows, False)["config"] == "vad0.6-gate"
    assert "compared exactly (no 0.02 s tie band)" in tb.CRITERION["text"]


MUTATIONS = {
    "a missing run": lambda e: e["runs"].pop(3),
    "an edited cut-off count": lambda e: e["rows"]["vad0.4-gate"]["decisions"].__setitem__("cut", 0),
    "an edited verdict in a record": lambda e: next(
        x for x in e["runs"][1]["records"] if x["utt"] == "h800a")["events"][2].__setitem__("p", 0.123),
    "a raised load on a run": lambda e: e["runs"][0]["load_before"].__setitem__("loadavg", [6.2, 6, 6]),
    "a loosened threshold": lambda e: e["threshold"].__setitem__("load_fraction", 0.5),
    "a changed criterion": lambda e: e["criterion"].__setitem__("max_false_cutoff_rate", 0.5),
    "a forced choice": lambda e: e["choice"].__setitem__("config", "vad0.2-off"),
    "an edited utterance": lambda e: e["utterances"][0].__setitem__("text", "Something else."),
    "a mislabelled pause": lambda e: e["utterances"][0]["labels"]["pauses"][0].__setitem__("secs", 0.9),
    "a record without an utterance": lambda e: e["runs"][2]["records"].pop(),
    "events out of frame order": lambda e: e["runs"][4]["records"][0]["events"][0].__setitem__("frame", 10 ** 6),
    "a forced latency status": lambda e: e["status"].__setitem__("latency", "measured"),
}


@pytest.mark.parametrize("what", sorted(MUTATIONS))
def test_mutations_fail(tmp_path, capsys, what):
    export = synth_export(load_before=9.0 if what == "a forced latency status" else 3.0)
    stem = write(tmp_path, export)
    data = json.loads((tmp_path / f"{stem.name}.json").read_text())
    MUTATIONS[what](data)
    (tmp_path / f"{stem.name}.json").write_text(json.dumps(data))
    rc, out = run_check(tmp_path, stem, capsys)
    assert rc == 1, f"{what}: {out}"


def test_readme_and_markdown_mutations_fail(tmp_path, capsys):
    export = synth_export()
    stem = write(tmp_path, export, link=False)
    rc, out = run_check(tmp_path, stem, capsys)
    assert rc == 1 and "does not link" in out
    stem = write(tmp_path, export, choice_line="Chosen turn-end configuration: `vad0.6-off`.")
    rc, out = run_check(tmp_path, stem, capsys)
    assert rc == 1 and "another configuration" in out
    loaded = synth_export(load_before=9.0)
    stem = write(tmp_path, loaded, choice_line=f"Chosen turn-end configuration: `{loaded['choice']['config']}`.")
    rc, out = run_check(tmp_path, stem, capsys)
    assert rc == 1 and "provisional" in out
    stem = write(tmp_path, export)
    md = (tmp_path / f"{stem.name}.md").read_text()
    (tmp_path / f"{stem.name}.md").write_text("\n".join(ln for ln in md.splitlines() if not ln.startswith("| vad0.4-veto")))
    rc, out = run_check(tmp_path, stem, capsys)
    assert rc == 1 and "no row for vad0.4-veto" in out


def test_a_truncated_export_fails(tmp_path, capsys):
    stem = write(tmp_path, synth_export())
    p = tmp_path / f"{stem.name}.json"
    p.write_text(p.read_text()[:1000])
    rc, out = run_check(tmp_path, stem, capsys)
    assert rc == 1 and "cannot read" in out
