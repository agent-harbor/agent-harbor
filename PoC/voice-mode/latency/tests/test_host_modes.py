# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The benches' host modes: m4 (guard.IdleThreshold, unchanged) and m1-mini
(guard.EverydayThreshold, the operator's decision of 2026-11-04, by Zahary
Karadjov: the VMP-M3, M4, M5 and M6 benches run on m1-mini under its
everyday load).

- The m4 idle check is exactly as strict as before: its threshold, its
  verdicts at and just past each limit and its messages are pinned here,
  and every checker still rejects a loaded run and an m1-mini export in its
  default mode.
- m1-mini mode records the load and memory pressure of every run and
  discards only runs that fail outright (or fail a talker-side condition,
  which is not about m1-mini's load): a run at load 90 with warning memory
  pressure and a 0.4 s feed lag counts; a run on another host, a run without
  its load or memory pressure, and a run whose conductor failed do not.
  Each checker takes the mode explicitly (--host-mode m1-mini), requires
  the export to be m1-mini's and to carry the everyday-use label, and the
  STT prompt rounds must alternate their conditions.
- The operator's answers of 2026-11-07 (by Zahary Karadjov), in m1-mini mode
  only: Q1, a disagreement between turn-end runs counts when a measured
  event-loop stall explains it (turn_bench.explain_by_stall), and only then;
  Q2, gpu-server-002's load is recorded per run beside m1-mini's with no
  limit (its GPU-idle, client and recovery checks unchanged), and an export
  taken under the superseded 2026-11-04 rule is accepted as recorded; Q3,
  the brain bench gets the m1-mini mode (its variants alternate within each
  repeat). In m4 mode each of these is as before.
- The operator's answers of 2026-11-08 (by Zahary Karadjov): Q4, in m1-mini
  mode VMP-M3's leading silence must be shorter by its median over the
  cases and in a strict majority of them (check_results.judge_shorter),
  each case that is not printed as an OUTLIER line, while m4 keeps "shorter
  in every case"; Q6, the attempts the superseded rule set aside were run
  again and the replaced first STT run stands, which the checkers' NOTE
  lines now say (still counting the attempts).

Doubles, and why each is justified: the exports are synthetic, built by the
benches' real export functions (bench.export, turn_bench.build_export,
stt_prompt_bench.build_export, brain_bench.export) from run records shaped as the benches write
them (the helpers of test_check_results.py, test_turn_bench.py,
test_check_stt_prompt.py and test_check_brain_results.py, whose headers
justify them; a turn-end stall is written into such a record as the real
2026-11-05 m1-mini export recorded one, which a test below also checks): a real export is
hours of real-time runs on hosts whose load the test cannot choose. The real
exports are checked by the commands in the milestones' Verification entries.
"""

# cspell:ignore loadavg ncpu swapusage

import copy
import json
import random
import sys

import pytest

import brain_bench
import bench
import check_brain_results as brain_checker
import check_results
import check_stt_prompt_results as stt_checker
import check_turn_results as turn_checker
import guard
import stt_prompt_bench
import test_check_brain_results as tcb
import test_check_results as tcr
import test_check_stt_prompt as tcs
import test_turn_bench as ttb
import turn_bench

M1 = {"host": "m1-mini", "at": 1.0, "loadavg": [90.0, 70.0, 60.0], "ncpu": 10, "memory_pressure": "warning",
      "memory_free_pct": 29, "swap_used_mb": 19746.8}
SERVER = {"host": "gpu-server-002.home.arpa", "loadavg": [12.0, 12.0, 12.0], "ncpu": 24, "compute_apps": 3,
          "gpus": [{"index": 0, "util_pct": 0, "mem_used_mib": 23000, "mem_total_mib": 24576},
                   {"index": 1, "util_pct": 0, "mem_used_mib": 3600, "mem_total_mib": 24576}]}


def m4(load, pressure="normal"):
    return {"host": "m4", "loadavg": [load, load, load], "ncpu": 16, "memory_pressure": pressure}


def bench_record(load_before, load_after=None, rc=0, clients=1):
    return {"rc": rc, "load_before": load_before, "load_after": load_after or load_before,
            "server_before": SERVER, "server_after": SERVER, "talker_health_before": {"clients": 0},
            "talker_recovery": {"oom_recoveries": 0, "replays": 0, "oom_failures": 0}}, \
        {"talker_clients_max": clients, "feed_lag_max": 0.02}


# --------------------------------------------------------------------------
# guard: the m4 threshold is unchanged
# --------------------------------------------------------------------------

def test_the_m4_threshold_is_exactly_the_idle_threshold_it_was():
    t = guard.IdleThreshold()
    assert t.as_dict() == {"load_fraction": 0.25, "memory_pressure": "normal", "feed_lag_max": 0.1,
                           "server_load_fraction": 1.0, "gpu_util_max": 10, "max_talker_clients": 1}
    assert guard.threshold_for("m4") == t and type(guard.threshold_for("m4")) is guard.IdleThreshold
    assert guard.threshold_from_dict(t.as_dict()) == t


@pytest.mark.parametrize("load_before,load_after,pressure,lag,want", [
    (4.0, 4.0, "normal", 0.1, []),
    (4.01, 4.0, "normal", 0.1, ["conductor host load before 4.01 > 4.00"]),
    (4.0, 4.01, "normal", 0.1, ["conductor host load after 4.01 > 4.00"]),
    (2.0, 2.0, "warning", 0.1, ["conductor host memory pressure before warning",
                                "conductor host memory pressure after warning"]),
    (2.0, 2.0, "normal", 0.101, ["conductor feed lag 0.101 s > 0.1 s"]),
    (2.0, 2.0, "normal", None, ["conductor feed lag not recorded"]),
])
def test_the_m4_verdicts_at_each_limit_are_unchanged(load_before, load_after, pressure, lag, want):
    b, meta = bench_record(m4(load_before, pressure), m4(load_after, pressure))
    meta["feed_lag_max"] = lag
    assert guard.IdleThreshold().run_reasons(b, meta) == want


@pytest.mark.parametrize("load_before,load_after,pressure,lag,want", [
    (4.0, 4.0, "normal", 0.1, []),
    (4.01, 4.0, "normal", 0.1, ["conductor host load before 4.01 > 4.00"]),
    (4.0, 4.01, "normal", 0.1, ["conductor host load after 4.01 > 4.00"]),
    (2.0, 2.0, "warning", 0.1, ["conductor host memory pressure before warning",
                                "conductor host memory pressure after warning"]),
    (2.0, 2.0, "normal", 0.101, ["feed lag 0.101 s > 0.1 s"]),
    (2.0, 2.0, "normal", None, ["feed lag not recorded"]),
])
def test_the_m4_turn_end_verdicts_at_each_limit_are_unchanged(load_before, load_after, pressure, lag, want):
    # turn_bench.run_reasons has its own conductor-host check (no talker host), refactored onto
    # IdleThreshold.feed_lag_reasons: its m4 verdicts and messages must not move.
    run = {"load_before": m4(load_before, pressure), "load_after": m4(load_after, pressure), "feed_lag_max": lag}
    assert turn_bench.run_reasons(run, guard.IdleThreshold()) == want


@pytest.mark.parametrize("load,pressure,want", [
    (4.0, "normal", []),
    (4.01, "normal", ["conductor host load before 4.01 > 4.00", "conductor host load after 4.01 > 4.00"]),
    (2.0, "warning", ["conductor host memory pressure before warning", "conductor host memory pressure after warning"]),
])
def test_the_m4_stt_prompt_round_verdicts_at_each_limit_are_unchanged(load, pressure, want):
    rnd = {"load_before": m4(load, pressure), "load_after": m4(load, pressure),
           "server_before": SERVER, "server_after": SERVER}
    assert stt_prompt_bench.round_reasons(rnd, guard.IdleThreshold()) == want


def test_m4_never_stops_a_bench_it_only_waits():
    t = guard.IdleThreshold()
    assert t.stop_reasons(m4(30.0, "critical")) == []
    assert t.ready_reasons(m4(4.5), SERVER, {"clients": 0}) == ["conductor host load now 4.50 > 4.00"]
    assert t.host_reasons(None, "before") == ["m4 load before: not recorded"]


def test_an_m1_mini_run_fails_the_m4_threshold():
    b, meta = bench_record(M1)
    assert guard.IdleThreshold().run_reasons(b, meta)  # load 90 > 2.5 on 10 CPUs, memory warning


# --------------------------------------------------------------------------
# guard: m1-mini
# --------------------------------------------------------------------------

def test_m1_mini_counts_a_run_under_everyday_load():
    t = guard.threshold_for("m1-mini")
    assert isinstance(t, guard.EverydayThreshold)
    b, meta = bench_record(M1)
    meta["feed_lag_max"] = 0.4
    assert t.run_reasons(b, meta) == []
    assert t.ready_reasons(M1, SERVER, {"clients": 0}) == []
    assert guard.threshold_from_dict(t.as_dict()) == t
    assert t.as_dict()["mode"] == "m1-mini-everyday" and t.as_dict()["load_fraction"] is None


@pytest.mark.parametrize("what,change,want", [
    ("another host", lambda b, m: b.update(load_before=dict(M1, host="m4")), "conductor host before is 'm4'"),
    ("no load", lambda b, m: b.update(load_after={"host": "m1-mini"}), "conductor host load after: not recorded"),
    ("no memory pressure", lambda b, m: b.update(load_before={k: v for k, v in M1.items() if k != "memory_pressure"}),
     "conductor host memory pressure before not recorded"),
    ("no feed lag", lambda b, m: m.pop("feed_lag_max"), "conductor feed lag not recorded"),
    ("the conductor failed", lambda b, m: b.update(rc=1), "conductor exit 1"),
    ("a timeout", lambda b, m: b.update(rc="timeout"), "conductor exit timeout"),
    ("another talker client", lambda b, m: m.update(talker_clients_max=2), "talker had 2 clients during the run"),
    ("no talker host load", lambda b, m: b.update(server_after={"host": "gpu-server-002", "error": "ssh: timeout"}),
     "talker host load after: not recorded (ssh: timeout)"),
    ("a busy talker GPU", lambda b, m: b.update(server_before=dict(SERVER, gpus=[dict(SERVER["gpus"][0], util_pct=40)])),
     "talker host GPU busy before: GPU 0 40%"),
    ("a talker still recovering", lambda b, m: b.update(talker_recovery={"oom_recoveries": 1, "replays": 1,
                                                                         "oom_failures": 0}),
     "talker recovered from an earlier run's GPU out-of-memory"),
])
def test_m1_mini_still_rejects(what, change, want):
    b, meta = bench_record(dict(M1))
    change(b, meta)
    reasons = guard.EverydayThreshold().run_reasons(b, meta)
    assert any(want in r for r in reasons), (what, reasons)


def test_m1_mini_stops_when_memory_pressure_turns_critical():
    t = guard.EverydayThreshold()
    assert t.stop_reasons(M1) == []
    assert t.stop_reasons(dict(M1, memory_pressure="critical")) == [
        "m1-mini memory pressure is critical: the desktop suffers, the bench stops"]


def test_bench_wait_stops_at_once_on_critical_memory_pressure(monkeypatch):
    monkeypatch.setattr(guard, "host_load", lambda: dict(M1, memory_pressure="critical"))
    monkeypatch.setattr(guard, "server_load", lambda host: SERVER)
    monkeypatch.setattr(guard, "talker_health", lambda url: {"clients": 0})

    class Args:
        talker_ssh, idle_wait = "gpu-server-002", 900

    with pytest.raises(bench.HostsBusy, match="critical"):
        bench.wait_until_idle(Args, "ws://x:1", guard.EverydayThreshold())


def test_bench_threshold_of_takes_the_mode_and_no_load_fraction_with_it():
    class Args:
        host_mode, load_fraction = "m1-mini", None

    assert isinstance(bench.threshold_of(Args), guard.EverydayThreshold)
    Args.load_fraction = 0.5
    with pytest.raises(SystemExit):
        bench.threshold_of(Args)
    Args.host_mode = "m4"
    assert bench.threshold_of(Args) == guard.IdleThreshold(load_fraction=0.5)


@pytest.mark.skipif(sys.platform != "darwin", reason="vm.swapusage is macOS's")
def test_host_load_records_swap_and_memory_pressure():
    snap = guard.host_load()
    assert snap["memory_pressure"] in guard.MEMORY_PRESSURE.values()
    assert isinstance(snap.get("swap_used_mb"), float)


# --------------------------------------------------------------------------
# check_results.py (VMP-M2 baseline, VMP-M3 comparison)
# --------------------------------------------------------------------------

def _everyday_report(preset, variant, utt, k, cfg):
    name, report = tcr.run_report(preset, variant, utt, k, cfg)
    load = dict(M1, loadavg=[50.0 + k, 60.0, 60.0])
    report["bench"].update(load_before=load, load_after=dict(load, memory_pressure="normal"),
                           threshold=guard.EverydayThreshold().as_dict())
    report["meta"]["feed_lag_max"] = 0.3  # over m4's 0.1 s limit: recorded, no limit on m1-mini
    return name, report


def _results_export(tmp_path, everyday=True, stem="m1-mini-gpu", trim=False, longer=()):
    """An export through the real bench.export. `trim`: the VMP-M3 talker
    (its deploy recorded, 0.2 s less leading silence); with it, the cases in
    `longer` get 0.05 s more leading silence instead (outliers)."""
    out = tmp_path / f"cache-{stem}"
    (out / "runs").mkdir(parents=True)
    make = _everyday_report if everyday else tcr.run_report
    for preset, variant, utt in check_results.required_groups():
        cfg = dict(bench.BASE, **bench.PRESETS[preset]["variants"][variant])
        for k in range(1, 6):
            name, report = make(preset, variant, utt, k, cfg)
            if trim:
                report["bench"]["talker_health_before"] = {
                    "status": "ok", "clients": 0, "started": "2026-11-05T20:00:00Z", "sources": {"server.py": "x"},
                    "settings": {"trim": {"rms": 100.0}}}
                report["utterances"][0]["talker_timing"].append({"timing": "leading_silence_trimmed", "secs": 0.2})
                shift = 0.05 if check_results.group_name(preset, variant, utt) in longer else -0.2
                report["utterances"][0]["from_true_end"]["audible_playback"] += shift
            (out / "runs" / f"{name}.json").write_text(json.dumps(report))
    threshold = guard.EverydayThreshold() if everyday else guard.IdleThreshold()
    md, js = bench.export(out, tcr.STAMP, tmp_path / "results" / stem, threshold)
    readme = tmp_path / "README.md"
    text = readme.read_text() if readme.exists() else ""
    readme.write_text(text + f"See [results/{md.name}](results/{md.name}).\n\n| Step |\n| true end → VAD pause |\n")
    return js, readme


def test_an_m1_mini_baseline_passes_in_m1_mini_mode_only(tmp_path, capsys):
    js, readme = _results_export(tmp_path)
    doc = json.loads(js.read_text())
    assert doc["host_mode"] == "m1-mini" and doc["conductor_host"] == "m1-mini"
    assert check_results.check(js, 5, readme, host_mode="m1-mini") == []
    assert check_results.main([str(js), "--readme", str(readme), "--host-mode", "m1-mini"]) == 0
    assert "m1-mini mode: Everyday-use figures" in capsys.readouterr().out
    md = js.with_suffix(".md").read_text()
    assert guard.EVERYDAY_LABEL in md and "no limit applies to them" in md
    # The default (m4) mode is as strict as ever: the threshold, the load, the memory pressure, the feed lag.
    problems = check_results.check(js, 5, readme)
    assert any("is not guard.IdleThreshold()" in p for p in problems)
    assert any("conductor host load before 51.00 > 2.50" in p for p in problems)
    assert any("memory pressure before warning" in p for p in problems)
    assert any("feed lag 0.300 s > 0.1 s" in p for p in problems)
    assert any("an m1-mini export, checked with --host-mode m4" in p for p in problems)


def test_an_m4_export_fails_in_m1_mini_mode_and_still_passes_in_m4_mode(tmp_path):
    js, readme = _results_export(tmp_path, everyday=False, stem="m4-gpu")
    assert check_results.check(js, 5, readme) == []
    problems = check_results.check(js, 5, readme, host_mode="m1-mini")
    assert any("is not guard.EverydayThreshold()" in p for p in problems)
    assert any("conductor host before is 'm4', not m1-mini" in p for p in problems)
    assert any("does not say these are everyday-use figures" in p for p in problems)


@pytest.mark.parametrize("what,fn,want", [
    ("a failed run kept", lambda d: d["runs"][3].update(rc=1), "conductor exit 1"),
    ("a run without its load", lambda d: d["runs"][4].pop("load_after"), "load_after missing"),
    ("a run without memory pressure", lambda d: d["runs"][5]["load_before"].pop("memory_pressure"),
     "memory pressure before not recorded"),
    ("a run on m4", lambda d: d["runs"][6]["load_before"].update(host="m4"), "before is 'm4'"),
    ("the threshold loosened", lambda d: d["threshold"].update(server_load_fraction=2.0), "is not guard.Everyday"),
    ("a run left out", lambda d: d["runs"].pop(0), "no run"),
])
def test_m1_mini_mode_rejects(tmp_path, what, fn, want):
    js, readme = _results_export(tmp_path)
    tcr.mutate(js, fn)
    problems = check_results.check(js, 5, readme, host_mode="m1-mini")
    assert any(want in p for p in problems), (what, problems)


def test_m1_mini_mode_needs_the_everyday_label(tmp_path):
    js, readme = _results_export(tmp_path)
    md = js.with_suffix(".md")
    md.write_text(md.read_text().replace(guard.EVERYDAY_LABEL, "Figures."))
    problems = check_results.check(js, 5, readme, host_mode="m1-mini")
    assert any("everyday-use figures" in p for p in problems)


def test_an_m1_mini_comparison_needs_an_m1_mini_baseline(tmp_path, capsys):
    old, readme = _results_export(tmp_path, stem="m1-mini-base")
    new, readme = _results_export(tmp_path, stem="m1-mini-m3", trim=True)
    talker = tmp_path / "talker-README.md"
    talker.write_text(f"[m3](results/{new.with_suffix('.md').name})\n")
    argv = [str(new), "--readme", str(readme), "--talker-readme", str(talker), "--host-mode", "m1-mini"]
    assert check_results.main(argv + ["--baseline", str(old)]) == 0, capsys.readouterr().out
    capsys.readouterr()
    m4_old, _ = _results_export(tmp_path, everyday=False, stem="m4-base")
    assert check_results.main(argv + ["--baseline", str(m4_old)]) == 1
    assert "baseline: threshold" in capsys.readouterr().out


# --------------------------------------------------------------------------
# check_turn_results.py (VMP-M4)
# --------------------------------------------------------------------------

def _turn_export(load_before, host_mode):
    export = ttb.synth_export(load_before=load_before)
    if host_mode == "m1-mini":
        runs = copy.deepcopy(export["runs"])
        utts = export["utterances"]
        labels = {u["id"]: u["labels"] for u in utts}
        for r in runs:
            r["load_before"] = r["load_after"] = dict(M1, loadavg=[load_before] * 3)
            r["feed_lag_max"] = 0.25
            r["analyses"] = [turn_bench.analyze(labels[x["utt"]], x) for x in r["records"]]
        export = turn_bench.build_export(runs, utts, {"stamp": "s", "host": "m1-mini", "generated": "now"},
                                         guard.EverydayThreshold())
        for r in export["runs"]:
            r.pop("analyses")
    return export


def _turn_check(tmp_path, export, capsys, mode):
    stem = ttb.write(tmp_path, export)
    rc = turn_checker.main([str(stem) + ".json", "--readme", str(tmp_path / "latency-README.md"),
                            "--conductor-readme", str(tmp_path / "conductor-README.md"), "--host-mode", mode])
    return rc, capsys.readouterr().out


def test_turn_end_on_m1_mini_is_measured_as_everyday_figures(tmp_path, capsys):
    export = _turn_export(80.0, "m1-mini")
    assert export["host_mode"] == "m1-mini"
    assert export["status"]["latency"] == "measured" and not export["choice"]["provisional"]
    assert export["choice"]["latency_basis"] == "measured (everyday-use runs on m1-mini)"
    rc, out = _turn_check(tmp_path, export, capsys, "m1-mini")
    assert rc == 0, out
    assert "PASS" in out and "Everyday-use figures" in out
    # The same export in the default (m4) mode fails outright, not merely "blocked".
    rc, out = _turn_check(tmp_path, export, capsys, "m4")
    assert rc == 1 and "is not guard.IdleThreshold's" in out
    assert "an m1-mini export, checked with --host-mode m4" in out


def test_turn_end_m4_mode_is_unchanged(tmp_path, capsys):
    rc, out = _turn_check(tmp_path, _turn_export(3.0, "m4"), capsys, "m4")
    assert rc == 0, out
    rc, out = _turn_check(tmp_path, _turn_export(4.5, "m4"), capsys, "m4")
    assert rc == 3 and "BLOCKED" in out  # above 4.0 on m4: still blocked
    rc, out = _turn_check(tmp_path, _turn_export(3.0, "m4"), capsys, "m1-mini")
    assert rc == 1 and "is not guard.EverydayThreshold's" in out


@pytest.mark.parametrize("what,fn,want", [
    ("a run on m4", lambda e: e["runs"][0]["load_before"].update(host="m4"), "latency verdict"),
    ("no memory pressure", lambda e: e["runs"][1]["load_after"].pop("memory_pressure"), "latency verdict"),
    ("no label", None, "everyday-use figures"),
])
def test_turn_end_m1_mini_mode_rejects(tmp_path, capsys, what, fn, want):
    export = _turn_export(80.0, "m1-mini")
    if fn:
        fn(export)
    stem = ttb.write(tmp_path, export)
    if fn is None:
        md = stem.with_suffix(".md")
        md.write_text(md.read_text().replace(guard.EVERYDAY_LABEL, "x"))
    rc = turn_checker.main([str(stem) + ".json", "--readme", str(tmp_path / "latency-README.md"),
                            "--conductor-readme", str(tmp_path / "conductor-README.md"), "--host-mode", "m1-mini"])
    out = capsys.readouterr().out
    assert rc == 1 and want in out, (what, out)


# --------------------------------------------------------------------------
# check_stt_prompt_results.py (VMP-M6)
# --------------------------------------------------------------------------

def _stt_export(m1=True, alternate=True, rotate=True):
    """tcs.make's synthetic export, with m1-mini loads and, when `alternate`,
    each round's requests numbered in alternating_plan's order (without
    `rotate`, every utterance's group starts with the same condition)."""
    export, _ = tcs.make(m4_load=60.0 if m1 else 2.0)
    records, rounds = export["records"], export["rounds"]
    if m1:
        for r in rounds:
            r["load_before"] = r["load_after"] = dict(M1, loadavg=[60.0] * 3)
        rng = random.Random(stt_prompt_bench.SEED)
        by = {(rec["id"], rec["condition"]): rec for rec in records}
        for rnd in range(1, len(rounds) + 1):
            plan = stt_prompt_bench.alternating_plan(stt_prompt_bench.utterances(), rng)
            if not alternate:
                rng.shuffle(plan)
            elif not rotate:
                plan = [(uid, c) for uid in dict.fromkeys(u for u, _ in plan)
                        for c in stt_prompt_bench.CONDITIONS]
            for seq, key in enumerate(plan):
                next(q for q in by[key]["requests"] if q["round"] == rnd)["seq"] = seq
    meta = dict(export["meta"], host="m1-mini" if m1 else "m4")
    threshold = guard.EverydayThreshold() if m1 else guard.IdleThreshold()
    export = stt_prompt_bench.build_export(records, rounds, meta, threshold)
    return export, stt_prompt_bench.markdown(export, tcs.NAME)


def test_stt_prompt_on_m1_mini_alternates_and_measures_everyday_latency():
    export, md = _stt_export()
    assert export["host_mode"] == "m1-mini" and export["order"] == "alternating"
    assert export["latency"]["status"] == "measured" and export["latency"]["accepted_rounds"] == [1, 2, 3]
    assert guard.EVERYDAY_LABEL in md
    assert stt_checker.check(export, md, tcs.README, tcs.NAME, "m1-mini") == []
    problems = stt_checker.check(export, md, tcs.README, tcs.NAME)  # the default, m4
    assert any("is not guard.IdleThreshold's" in p for p in problems)
    assert any("an m1-mini export, checked with --host-mode m4" in p for p in problems)


def test_stt_prompt_alternating_plan_shape():
    utts = stt_prompt_bench.utterances()
    plan = stt_prompt_bench.alternating_plan(utts, random.Random(1))
    assert len(plan) == len(utts) * 3
    n = len(stt_prompt_bench.CONDITIONS)
    groups = [plan[i:i + n] for i in range(0, len(plan), n)]
    assert all(len({u for u, _ in g}) == 1 and sorted(c for _, c in g) == sorted(stt_prompt_bench.CONDITIONS)
               for g in groups)
    firsts = [g[0][1] for g in groups]
    assert all(firsts.count(c) >= len(groups) // n for c in stt_prompt_bench.CONDITIONS)


def test_stt_prompt_m1_mini_mode_rejects_a_round_that_did_not_alternate():
    export, md = _stt_export(alternate=False)
    problems = stt_checker.check(export, md, tcs.README, tcs.NAME, "m1-mini")
    assert any("not one utterance under every condition" in p for p in problems), problems


def test_stt_prompt_m1_mini_mode_rejects_a_round_whose_first_condition_does_not_rotate():
    export, md = _stt_export(rotate=False)
    problems = stt_checker.check(export, md, tcs.README, tcs.NAME, "m1-mini")
    assert any("the first condition does not rotate" in p for p in problems), problems


def test_stt_prompt_m4_mode_is_unchanged():
    export, md = tcs.make(m4_load=2.0)
    assert export["latency"]["status"] == "measured" and export.get("order") == "shuffled"
    assert stt_checker.check(export, md, tcs.README, tcs.NAME) == []
    loaded, md = tcs.make(m4_load=4.5)
    assert loaded["latency"]["status"] == "blocked"
    assert stt_checker.check(loaded, md, tcs.README, tcs.NAME) == []  # blocked, as before, not a failure
    problems = stt_checker.check(export, md, tcs.README, tcs.NAME, "m1-mini")
    assert any("is not guard.EverydayThreshold's" in p for p in problems)


# --------------------------------------------------------------------------
# Q2 (decided 2026-11-07 by Zahary Karadjov): gpu-server-002's load in m1-mini mode
# --------------------------------------------------------------------------

BUSY = dict(SERVER, loadavg=[199.0, 150.0, 90.0])


def test_m1_mini_records_the_talker_hosts_load_without_a_limit():
    t = guard.EverydayThreshold()
    assert t.as_dict()["server_load_fraction"] is None
    b, meta = bench_record(dict(M1))
    b.update(server_before=BUSY, server_after=BUSY)
    assert t.run_reasons(b, meta) == []
    assert t.ready_reasons(M1, BUSY, {"clients": 0}) == []
    assert t.server_reasons(BUSY, "after", check_gpu=False) == []


@pytest.mark.parametrize("load,want", [(24.0, []), (24.01, ["talker host load before 24.01 > 24.00"])])
def test_the_m4_talker_host_limit_is_unchanged(load, want):
    snap = dict(SERVER, loadavg=[load] * 3)
    assert guard.IdleThreshold().server_reasons(snap, "before", check_gpu=True) == want
    b, meta = bench_record(m4(2.0))
    b.update(server_before=snap)
    assert guard.IdleThreshold().run_reasons(b, meta) == want
    assert guard.IdleThreshold().ready_reasons(m4(2.0), snap, {"clients": 0}) == [r.replace("before", "now")
                                                                                     for r in want]


def test_the_superseded_m1_mini_rule_is_the_2026_11_04_one_exactly():
    old = guard.EverydayThreshold(server_load_fraction=1.0)
    b, meta = bench_record(dict(M1))
    b.update(server_after=BUSY)
    assert old.run_reasons(b, meta) == ["talker host load after 199.00 > 24.00"]
    assert guard.threshold_from_dict(old.as_dict()) == old
    assert guard.recorded_threshold(old.as_dict(), "m1-mini")[0]
    assert "2026-11-04" in guard.recorded_threshold(old.as_dict(), "m1-mini")[1]
    assert guard.recorded_threshold(guard.EverydayThreshold().as_dict(), "m1-mini") == (True, None)
    # Never a loosened one, never another mode's, and nothing superseded in m4 mode.
    assert not guard.recorded_threshold(guard.EverydayThreshold(server_load_fraction=2.0).as_dict(), "m1-mini")[0]
    assert not guard.recorded_threshold(guard.EverydayThreshold(gpu_util_max=50).as_dict(), "m1-mini")[0]
    assert not guard.recorded_threshold(old.as_dict(), "m4")[0]
    assert not guard.recorded_threshold(guard.IdleThreshold(server_load_fraction=2.0).as_dict(), "m4")[0]
    assert guard.recorded_threshold(guard.IdleThreshold().as_dict(), "m4") == (True, None)


def test_only_talker_host_load_rejections_are_counted_for_q6():
    assert guard.only_talker_host_load(["talker host load after 24.69 > 24.00"])
    assert not guard.only_talker_host_load(["talker host load after 24.69 > 24.00",
                                            "talker recovered from an earlier run's GPU out-of-memory during the run"])
    assert not guard.only_talker_host_load(["talker host load after: not recorded (x)"])
    assert not guard.only_talker_host_load([])


def test_an_m1_mini_export_shows_both_hosts_load_per_run(tmp_path, capsys):
    js, readme = _results_export(tmp_path)
    doc = json.loads(js.read_text())
    md = js.with_suffix(".md").read_text()
    assert bench.PER_RUN_LOAD_HEADING in md and "no limit" in md
    section = md.split(bench.PER_RUN_LOAD_HEADING, 1)[1]
    assert all(f"| {r['name']} | {r['load_before']['loadavg'][0]:.2f} |" in section for r in doc["runs"])
    assert check_results.check(js, 5, readme, host_mode="m1-mini") == []
    # A run row dropped from the table fails.
    gone = doc["runs"][7]["name"]
    js.with_suffix(".md").write_text("\n".join(ln for ln in md.splitlines() if not ln.startswith(f"| {gone} |")))
    assert check_results.check(js, 5, readme, host_mode="m1-mini") == [
        f"{js.with_suffix('.md').name}: no per-run load row for {gone}"]
    # And without the section at all.
    js.with_suffix(".md").write_text(md.replace(bench.PER_RUN_LOAD_HEADING, "## Loads"))
    assert any("no '## Load per run'" in p for p in check_results.check(js, 5, readme, host_mode="m1-mini"))


def test_an_m4_export_has_no_per_run_table_and_its_talker_limit_holds(tmp_path):
    js, readme = _results_export(tmp_path, everyday=False, stem="m4-gpu")
    assert bench.PER_RUN_LOAD_HEADING not in js.with_suffix(".md").read_text()
    tcr.mutate(js, lambda d: d["runs"][2].update(server_after=dict(SERVER, loadavg=[30.0] * 3)))
    assert any("talker host load after 30.00 > 24.00" in p for p in check_results.check(js, 5, readme))


def test_an_m1_mini_run_on_a_busy_talker_host_counts(tmp_path):
    js, readme = _results_export(tmp_path)
    tcr.mutate(js, lambda d: d["runs"][2].update(server_after=BUSY))
    assert check_results.check(js, 5, readme, host_mode="m1-mini") == []


def _superseded(doc):
    """An export as the 2026-11-04 rule wrote it: its threshold, and two
    rejected attempts (one for the talker host's load only, one also for a
    recovering talker)."""
    doc["threshold"] = guard.EverydayThreshold(server_load_fraction=1.0).as_dict()
    r = copy.deepcopy(doc["runs"][0])
    doc["rejected"] = [dict(r, name="a1", accepted=False, rejected=["talker host load after 24.69 > 24.00"]),
                       dict(r, name="a2", accepted=False, rejected=[
                           "talker host load after 30.00 > 24.00",
                           "talker recovered from an earlier run's GPU out-of-memory during the run (1 OOM "
                           "recoveries, 0 replays)"])]


def test_an_export_under_the_superseded_rule_is_accepted_as_recorded_with_a_note(tmp_path, capsys):
    js, readme = _results_export(tmp_path)
    md = js.with_suffix(".md")
    # The 2026-11-04 exporter wrote no per-run table: not required of such an export.
    md.write_text(md.read_text().replace(bench.PER_RUN_LOAD_HEADING, "## Loads"))
    tcr.mutate(js, _superseded)
    assert check_results.check(js, 5, readme, host_mode="m1-mini") == []
    assert check_results.main([str(js), "--readme", str(readme), "--host-mode", "m1-mini"]) == 0
    out = capsys.readouterr().out
    assert "taken under the m1-mini rule of 2026-11-04" in out
    assert "1 of its 2 rejected attempts were set aside only for the talker host's load" in out
    # Q6 (decided 2026-11-08 by Zahary Karadjov): the re-runs are accepted; the count stays as evidence.
    assert "they were run again, which the operator accepted (the plan's item (f), Q6, decided 2026-11-08" in out
    assert "is open" not in out
    # The superseded rule is not an m4 rule.
    assert any("is not guard.IdleThreshold()" in p for p in check_results.check(js, 5, readme))


def test_the_current_rule_rechecks_runs_an_old_export_accepted(tmp_path):
    js, readme = _results_export(tmp_path)
    tcr.mutate(js, lambda d: (_superseded(d), d["runs"][1]["load_after"].pop("memory_pressure")))
    assert any("memory pressure after not recorded" in p for p in check_results.check(js, 5, readme,
                                                                                       host_mode="m1-mini"))


def test_stt_prompt_m1_mini_rows_show_gpu_server_002s_load_and_count_it_without_a_limit():
    export, md = _stt_export()
    for r in export["rounds"]:
        r["server_before"] = r["server_after"] = dict(r["server_before"], loadavg=[88.5, 60.0, 40.0])
    export = stt_prompt_bench.build_export(export["records"], export["rounds"], export["meta"],
                                           guard.EverydayThreshold())
    md = stt_prompt_bench.markdown(export, tcs.NAME)
    assert export["latency"]["status"] == "measured" and export["latency"]["accepted_rounds"] == [1, 2, 3]
    assert "with no limit" in md
    assert stt_checker.check(export, md, tcs.README, tcs.NAME, "m1-mini") == []
    # A row that does not show gpu-server-002's load fails.
    bad = md.replace("| 88.5 | 88.5 |", "| – | – |", 1)
    assert bad != md
    problems = stt_checker.check(export, bad, tcs.README, tcs.NAME, "m1-mini")
    assert problems and all("does not show gpu-server-002's load" in p for p in problems), problems
    # On m4 the same load blocks the latency, as before.
    m4_export, _ = tcs.make(m4_load=2.0)
    for r in m4_export["rounds"]:
        r["server_before"] = r["server_after"] = dict(r["server_before"], loadavg=[88.5, 60.0, 40.0])
    m4_export = stt_prompt_bench.build_export(m4_export["records"], m4_export["rounds"], m4_export["meta"])
    assert m4_export["latency"]["status"] == "blocked"


def test_stt_prompt_m1_mini_accepts_the_superseded_rule_as_recorded():
    export, md = _stt_export()
    export["threshold"] = guard.EverydayThreshold(server_load_fraction=1.0).as_dict()
    assert stt_checker.check(export, md, tcs.README, tcs.NAME, "m1-mini") == []
    export["threshold"] = guard.EverydayThreshold(server_load_fraction=3.0).as_dict()
    assert any("is not guard.EverydayThreshold's" in p for p in stt_checker.check(export, md, tcs.README, tcs.NAME,
                                                                                  "m1-mini"))


def test_stt_prompt_note_says_the_replaced_run_was_accepted(tmp_path, capsys):
    """Q6 (decided 2026-11-08 by Zahary Karadjov): the NOTE for an export
    under the superseded rule says the replacement of its first run was
    accepted, no longer that the question is open."""
    export, md = _stt_export()
    export["threshold"] = guard.EverydayThreshold(server_load_fraction=1.0).as_dict()
    js = tmp_path / f"{tcs.NAME}.json"
    js.write_text(json.dumps(export))
    js.with_suffix(".md").write_text(md)
    readme = tmp_path / "README.md"
    readme.write_text(tcs.README)
    assert stt_checker.main([str(js), "--readme", str(readme), "--host-mode", "m1-mini"]) == 0
    out = capsys.readouterr().out
    assert "taken under the m1-mini rule of 2026-11-04" in out
    assert ("A run this export replaced is not in it; the operator accepted that replacement (the plan's "
            "item (f), Q6, decided 2026-11-08 by Zahary Karadjov)") in out
    assert "open" not in out


# --------------------------------------------------------------------------
# Q1 (decided 2026-11-07 by Zahary Karadjov): a turn-end disagreement a stall explains
# --------------------------------------------------------------------------

STALLED = ("vad0.2-gate", "c300a")


def _arrivals(rec):
    for e in rec["events"]:
        if e["kind"] == "verdict":
            e.setdefault("arrived", e["t"])


def _stall(rec, stall=0.44, feed=0.42, behind=0.14, late=0.07, p=None):
    """In `rec`, the first verdict goes stale because speech resumed first, as
    in vad0.2-gate r1 of the 2026-11-05 m1-mini export: the judgement is
    submitted at a pause, speech resumes 18 frames (0.36 s of audio) later,
    `behind` s late on the wall clock (the loop stalled), and the verdict
    arrives `late` s after that. The loop lag and feed lag the record carries
    are `stall` and `feed`."""
    ev = rec["events"]
    j = next(i for i, e in enumerate(ev) if e["kind"] == "judging")
    judging = ev[j]
    v = next(i for i, e in enumerate(ev) if e["kind"] == "verdict" and e["seq"] == judging["seq"])
    verdict = dict(ev[v])
    resumed_t = judging["t"] + 0.36 + behind
    verdict.update(t=round(resumed_t + late, 4), frame=judging["frame"] + 18 + round((behind + late) / 0.02),
                   arrived=round(resumed_t + late, 4), outcome="stale: speech resumed")
    if p is not None:
        verdict["p"] = p
    resumed = {"kind": "resumed", "t": round(resumed_t, 4), "frame": judging["frame"] + 18}
    rest = [e for e in ev[v + 1:] if not (e["kind"] == "turn_complete" and e.get("how") == "smart turn"
                                          and e["frame"] == ev[v]["frame"])]
    rec["events"] = ev[:j + 1] + [resumed, verdict] + rest
    rec.update(loop_lag_max_inference=stall, loop_lag_max=stall, feed_lag=feed)


def _stall_export(host_mode="m1-mini", other_step=None, **stall):
    """The synthetic turn-end export with STALLED's utterance stalled in r1."""
    export = ttb.synth_export(load_before=3.0)
    runs = copy.deepcopy(export["runs"])
    utts = export["utterances"]
    labels = {u["id"]: u["labels"] for u in utts}
    for r in runs:
        if host_mode == "m1-mini":
            r["load_before"] = r["load_after"] = dict(M1, loadavg=[12.0] * 3)
        for rec in r["records"]:
            _arrivals(rec)
        if r["config"] == STALLED[0]:
            rec = next(x for x in r["records"] if x["utt"] == STALLED[1])
            if r["repeat"] == 1:
                _stall(rec, **stall)
                r["feed_lag_max"] = max(r["feed_lag_max"], rec["feed_lag"])
            elif other_step is not None:
                v = next(e for e in rec["events"] if e["kind"] == "verdict")
                v["arrived"] = round(v["submitted"] + other_step, 4)
        r["analyses"] = [turn_bench.analyze(labels[x["utt"]], x) for x in r["records"]]
    threshold = guard.EverydayThreshold() if host_mode == "m1-mini" else guard.IdleThreshold()
    export = turn_bench.build_export(runs, utts, {"stamp": "s", "host": host_mode, "generated": "now"}, threshold)
    for r in export["runs"]:
        r.pop("analyses")
    return export


def test_a_stalled_run_makes_one_gate_decision_differ():
    export = _stall_export()
    d = export["determinism"][STALLED[0]]
    assert not d["identical"] and d["differing_utterances"] == [STALLED[1]]
    assert all(v["identical"] for n, v in export["determinism"].items() if n != STALLED[0])


def test_m1_mini_counts_a_disagreement_a_measured_stall_explains(tmp_path, capsys):
    rc, out = _turn_check(tmp_path, _stall_export(), capsys, "m1-mini")
    assert rc == 0, out
    assert f"EXPLAINED (m1-mini, Q1): {STALLED[0]} {STALLED[1]} differs between runs" in out
    assert "the event loop stalled 0.44 s" in out


def test_m4_keeps_the_strict_rule_for_the_same_disagreement(tmp_path, capsys):
    rc, out = _turn_check(tmp_path, _stall_export(host_mode="m4"), capsys, "m4")
    assert rc == 1, out
    assert f"FAIL: {STALLED[0]}: decisions differ between runs ({STALLED[1]}), so they cannot count at any load" in out
    assert "EXPLAINED" not in out


@pytest.mark.parametrize("what,kw,want", [
    ("no stall at all", dict(stall=0.004, feed=0.0), "no event-loop stall over 0.1 s recorded"),
    ("a loop stall without a feed lag", dict(feed=0.05), "no event-loop stall over 0.1 s recorded"),
    ("a stall outside the verdict's window", dict(behind=0.05), "so the stall is not shown inside this verdict's window"),
    ("a verdict later than the stall", dict(stall=0.2, late=0.3, behind=0.15),
     "not less than the 0.200 s stall"),
    ("Smart Turn answered differently", dict(p=0.7), "Smart Turn's verdicts differ between the runs"),
    ("the other run was as slow", dict(other_step=0.9), "would not have been in time either"),
])
def test_m1_mini_still_fails_a_disagreement_no_stall_explains(tmp_path, capsys, what, kw, want):
    rc, out = _turn_check(tmp_path, _stall_export(**kw), capsys, "m1-mini")
    assert rc == 1, (what, out)
    assert f"FAIL: {STALLED[0]}: decisions differ between runs ({STALLED[1]}), and no measured event-loop stall " \
           "explains it" in out, (what, out)
    assert want in out, (what, out)
    assert "EXPLAINED" not in out


def test_m1_mini_fails_a_stalled_run_that_differs_elsewhere_too(tmp_path, capsys):
    export = _stall_export()
    run = next(r for r in export["runs"] if r["config"] == STALLED[0] and r["repeat"] == 1)
    rec = next(x for x in run["records"] if x["utt"] == STALLED[1])
    end = next(e for e in rec["events"] if e["kind"] == "turn_complete" and e["how"] == "smart turn")
    end["how"] = "silence fallback"  # a different end decision as well
    runs = copy.deepcopy(export["runs"])
    labels = {u["id"]: u["labels"] for u in export["utterances"]}
    for r in runs:
        r["analyses"] = [turn_bench.analyze(labels[x["utt"]], x) for x in r["records"]]
    export = turn_bench.build_export(runs, export["utterances"], export["meta"], guard.EverydayThreshold())
    for r in export["runs"]:
        r.pop("analyses")
    rc, out = _turn_check(tmp_path, export, capsys, "m1-mini")
    assert rc == 1 and "the end or the retractions differ" in out, out


def _stalled_runs(labels):
    """vad0.2-gate's runs of the stall export, analysed against `labels` for
    STALLED's utterance (explain_by_stall's input)."""
    export = _stall_export()
    runs = [r for r in copy.deepcopy(export["runs"]) if r["config"] == STALLED[0]]
    for r in runs:
        r["analyses"] = [turn_bench.analyze(labels, x) for x in r["records"] if x["utt"] == STALLED[1]]
    return runs


def test_m1_mini_fails_a_stalled_run_that_differs_at_a_pause_no_stale_verdict_judged():
    """The stall explains the pause its stale verdict judged, and only that
    one: a second pause held in the stalled run alone, with the end, the
    retractions and every verdict unchanged, is not explained."""
    labels = copy.deepcopy(next(u["labels"] for u in _stall_export()["utterances"] if u["id"] == STALLED[1]))
    labels["pauses"].append({"start": 1.6, "end": 1.8, "secs": 0.2, "inserted_ms": 200})
    runs = _stalled_runs(labels)
    assert turn_bench.explain_by_stall(runs, STALLED[1], labels)["explained"]  # the stall alone is explained
    stalled = next(r for r in runs if r["repeat"] == 1)
    rec = next(x for x in stalled["records"] if x["utt"] == STALLED[1])
    i = next(i for i, e in enumerate(rec["events"]) if e["kind"] == "pause" and e["frame"] > 100)
    rec["events"].insert(i, {"kind": "pause", "t": rec["events"][i]["t"] - 0.6, "frame": rec["t0_frame"] + 85})
    stalled["analyses"] = [turn_bench.analyze(labels, rec)]
    other = next(r for r in runs if r["repeat"] == 2)
    assert [p["outcome"] for p in stalled["analyses"][0]["pauses"]][1] != \
           [p["outcome"] for p in other["analyses"][0]["pauses"]][1]
    e = turn_bench.explain_by_stall(runs, STALLED[1], labels)
    assert not e["explained"]
    assert any("pauses [1] differ, which no stale verdict judged" in w for w in e["why"]), e["why"]


def test_m1_mini_fails_when_the_runs_without_a_stale_verdict_disagree_too():
    """With three runs, the two that did not stall must agree with each
    other: a disagreement between them is not the stall's."""
    labels = next(u["labels"] for u in _stall_export()["utterances"] if u["id"] == STALLED[1])
    runs = _stalled_runs(labels)
    third = copy.deepcopy(next(r for r in runs if r["repeat"] == 2))
    third.update(name=third["name"].replace("-r2", "-r3"), repeat=3)
    rec = next(x for x in third["records"] if x["utt"] == STALLED[1])
    end = next(e for e in rec["events"] if e["kind"] == "turn_complete" and e["frame"] > 100)
    end["how"] = "silence fallback"
    third["analyses"] = [turn_bench.analyze(labels, rec)]
    assert turn_bench.explain_by_stall(runs, STALLED[1], labels)["explained"]
    e = turn_bench.explain_by_stall(runs + [third], STALLED[1], labels)
    assert not e["explained"]
    assert any("the runs without a stale verdict" in w and "disagree too" in w for w in e["why"]), e["why"]


def test_the_real_m1_mini_turn_end_export_is_explained_by_its_stall():
    """The export of 2026-11-05 (latency/results/): vad0.2-gate's h300a, r1."""
    path = turn_checker.HERE / "results" / "2026-11-05-m1-mini-turn-end.json"
    export = json.loads(path.read_text())
    labels = {u["id"]: u["labels"] for u in export["utterances"]}
    runs = [dict(r, analyses=[turn_bench.analyze(labels[x["utt"]], x) for x in r["records"]])
            for r in export["runs"] if r["config"] == "vad0.2-gate"]
    e = turn_bench.explain_by_stall(runs, "h300a", labels["h300a"])
    assert e["explained"], e["why"]
    (st,) = e["stalls"]
    assert st["run"].endswith("vad0.2-gate-r1") and st["loop_stall"] == 0.4434 and st["feed_lag"] == 0.4198
    assert st["late_by"] == 0.0669 and st["feed_behind_in_window"] == 0.1549 and st["other_runs_steps"] == [0.1111]


def test_conductor_readme_lines_per_host_mode(tmp_path, capsys):
    """Each export is held to its own mode's line: the m1-mini choice is
    final while the m4 export's stays provisional."""
    m1 = _turn_export(80.0, "m1-mini")
    m4_loaded = _turn_export(4.5, "m4")
    both = (f"Chosen turn-end configuration (m1-mini, everyday use): `{m1['choice']['config']}`, final.\n"
            f"Chosen turn-end configuration (m4, idle host): `{m4_loaded['choice']['config']}`, provisional.\n")
    for export, mode, want in ((m1, "m1-mini", 0), (m4_loaded, "m4", 3)):
        stem = ttb.write(tmp_path, export)
        (tmp_path / "conductor-README.md").write_text(both)
        rc = turn_checker.main([str(stem) + ".json", "--readme", str(tmp_path / "latency-README.md"),
                                "--conductor-readme", str(tmp_path / "conductor-README.md"), "--host-mode", mode])
        out = capsys.readouterr().out
        assert rc == want, out
    # The lines swapped: each mode now fails on its own line.
    swapped = both.replace("final", "XX").replace("provisional", "final").replace("XX", "provisional")
    for export, mode in ((m1, "m1-mini"), (m4_loaded, "m4")):
        stem = ttb.write(tmp_path, export)
        (tmp_path / "conductor-README.md").write_text(swapped)
        rc = turn_checker.main([str(stem) + ".json", "--readme", str(tmp_path / "latency-README.md"),
                                "--conductor-readme", str(tmp_path / "conductor-README.md"), "--host-mode", mode])
        out = capsys.readouterr().out
        assert rc == 1 and "not marked provisional exactly when it is" in out, out


# --------------------------------------------------------------------------
# Q3 (decided 2026-11-07 by Zahary Karadjov): the brain bench on m1-mini
# --------------------------------------------------------------------------

def test_brain_plan_alternates_the_variants_on_m1_mini_only():
    cases = brain_bench.CASES
    assert brain_bench.plan(3, cases) == [(v, u, k) for k in (1, 2, 3) for v, u in cases]  # m4: as before
    alt = brain_bench.plan(3, cases, alternate=True)
    assert sorted(alt) == sorted(brain_bench.plan(3, cases)) and len(alt) == 18
    assert alt[:6] == [("late", "branch", 1), ("early", "branch", 1), ("early-facts", "branch", 1),
                       ("late", "repos", 1), ("early", "repos", 1), ("early-facts", "repos", 1)]
    assert [alt[i][0] for i in (6, 12)] == ["early", "early-facts"]  # the first variant rotates by repeat


def _brain_export(tmp_path, everyday=True, order=None, mutate_run=None):
    out = tmp_path / "cache"
    stamp = "s"
    seq = brain_bench.plan(3, brain_bench.CASES, alternate=True) if order is None else order
    (out / "runs").mkdir(parents=True, exist_ok=True)
    for i, (variant, utt, k) in enumerate(seq):
        data = tcb.run_data(stamp, variant, utt, k)
        b = data["bench"]
        if everyday:
            b["load_before"] = dict(M1, at=1000.0 + 60 * i, loadavg=[40.0 + i, 30.0, 30.0])
            b["load_after"] = dict(M1, at=1030.0 + 60 * i)
            b["server_before"] = dict(tcb.server(), loadavg=[60.0 + i, 50.0, 40.0])
            b["server_after"] = dict(tcb.server(), loadavg=[70.0, 50.0, 40.0])
            t = guard.EverydayThreshold()
            b["threshold"] = t.as_dict()
            b["rejected"] = t.run_reasons(b, data["meta"]) + brain_bench.measurement_reasons(
                data, data["brain_trace"], brain_bench.VARIANTS[variant][0], b["expected"])
            b["accepted"] = not b["rejected"]
        if mutate_run:
            mutate_run(i, data)
        (out / "runs" / f"{b['name']}.json").write_text(json.dumps(data))
    args = tcb.args_of(out, stamp)
    args.host_mode = "m1-mini" if everyday else "m4"
    js, md = brain_bench.export(args, tmp_path / "results" / "m1-brain")
    readme = tmp_path / "README.md"
    readme.write_text(f"see [results/{md.name}](results/{md.name})\n")
    return js, readme


def test_an_m1_mini_brain_export_passes_in_m1_mini_mode_only(tmp_path, capsys):
    js, readme = _brain_export(tmp_path)
    doc = json.loads(js.read_text())
    assert doc["host_mode"] == "m1-mini" and len(doc["runs"]) == 18
    md = js.with_suffix(".md").read_text()
    assert guard.EVERYDAY_LABEL in md and "gpu-server-002 load before/after" in md
    assert brain_checker.check(js, 3, readme, "m1-mini") == []
    assert brain_checker.main([str(js), "--readme", str(readme), "--host-mode", "m1-mini"]) == 0
    assert "m1-mini mode: Everyday-use figures" in capsys.readouterr().out
    problems = brain_checker.check(js, 3, readme)  # m4: as strict as before
    assert any("loosens guard.IdleThreshold" in p for p in problems)
    assert any("conductor host load before 40.00 > 2.50" in p for p in problems)
    assert any("an m1-mini export, checked with --host-mode m4" in p for p in problems)


def test_an_m4_brain_export_fails_m1_mini_mode_and_passes_m4(tmp_path):
    out = tmp_path / "cache"
    tcb.write_runs(out, "s")
    js, md = brain_bench.export(tcb.args_of(out, "s"), tmp_path / "results" / "m4-brain")
    readme = tmp_path / "README.md"
    readme.write_text(f"see [results/{md.name}](results/{md.name})\n")
    assert json.loads(js.read_text())["host_mode"] == "m4"
    assert brain_checker.check(js, 3, readme) == []
    problems = brain_checker.check(js, 3, readme, "m1-mini")
    assert any("is not guard.EverydayThreshold's" in p for p in problems)
    assert any("conductor host before is 'm4', not m1-mini" in p for p in problems)
    assert any("everyday-use figures" in p for p in problems)


@pytest.mark.parametrize("what,fn,want", [
    ("a failed run kept", lambda d: d["runs"][3].update(rc=1), "conductor exit 1"),
    ("a run without memory pressure", lambda d: d["runs"][4]["load_after"].pop("memory_pressure"),
     "memory pressure after not recorded"),
    ("a run without gpu-server-002's load", lambda d: d["runs"][5].update(server_after={"error": "ssh"}),
     "talker host load after: not recorded"),
    ("a load control", lambda d: d.update(load_control={"decision": "pass"}), "a load control in an m1-mini export"),
    ("a loosened threshold", lambda d: d["threshold"].update(gpu_util_max=90), "is not guard.EverydayThreshold's"),
    ("the superseded rule", lambda d: d.update(threshold=guard.EverydayThreshold(server_load_fraction=1.0).as_dict()),
     "is not guard.EverydayThreshold's"),
])
def test_m1_mini_brain_mode_rejects(tmp_path, what, fn, want):
    js, readme = _brain_export(tmp_path)
    tcb.edit(js, fn)
    problems = brain_checker.check(js, 3, readme, "m1-mini")
    assert any(want in p for p in problems), (what, problems)


def test_m1_mini_brain_mode_rejects_runs_that_did_not_alternate(tmp_path):
    js, readme = _brain_export(tmp_path, order=brain_bench.plan(3, brain_bench.CASES))
    problems = brain_checker.check(js, 3, readme, "m1-mini")
    assert any("did not alternate the variants" in p for p in problems), problems


def test_m1_mini_brain_mode_needs_the_label_and_both_loads_per_run(tmp_path):
    js, readme = _brain_export(tmp_path)
    md = js.with_suffix(".md")
    text = md.read_text()
    md.write_text(text.replace(guard.EVERYDAY_LABEL, "Figures."))
    assert any("everyday-use figures" in p for p in brain_checker.check(js, 3, readme, "m1-mini"))
    name = json.loads(js.read_text())["runs"][2]["name"]
    md.write_text("\n".join(ln for ln in text.splitlines() if not ln.startswith(f"| {name} |")))
    assert brain_checker.check(js, 3, readme, "m1-mini") == [f"{md.name}: no row for {name} with both hosts' load"]


def _pad_tables(text):
    """`text` with every markdown table padded the way prettier pads it when
    the export is committed (each cell left-aligned to its column's width,
    the separator row's dashes to the same width)."""
    lines, out, block = text.splitlines(), [], []

    def flush():
        if block:
            cells = [[c.strip() for c in ln.strip()[1:-1].split("|")] for ln in block]
            widths = [max(len(row[i]) for row in cells if i < len(row)) for i in range(len(cells[0]))]
            for row in cells:
                if all(set(c) <= {"-"} for c in row):
                    row = ["-" * w for w in widths]
                out.append("| " + " | ".join(c.ljust(w) for c, w in zip(row, widths)) + " |")
            block.clear()

    for ln in lines:
        if ln.startswith("|"):
            block.append(ln)
        else:
            flush()
            out.append(ln)
    flush()
    return "\n".join(out) + "\n"


def test_m1_mini_brain_markdown_padded_by_a_formatter_still_passes(tmp_path):
    # The repository's prettier hook pads the committed export's tables
    # (2026-11-14: the real m1-mini export failed 21 rows on its padding alone).
    js, readme = _brain_export(tmp_path)
    md = js.with_suffix(".md")
    padded = _pad_tables(md.read_text())
    doc = json.loads(js.read_text())
    name = doc["runs"][2]["name"]
    assert f"| {name} |" not in padded and f"| late        |" in padded  # the padding is real
    md.write_text(padded)
    assert brain_checker.check(js, 3, readme, "m1-mini") == []
    # Padding hides nothing: an edited load in a padded run row, and an edited
    # cell in a padded summary row, still fail.
    load = f"{doc['runs'][2]['load_before']['loadavg'][0]:.2f} / "
    row = next(ln for ln in padded.splitlines() if ln.startswith(f"| {name} "))
    md.write_text(padded.replace(row, row.replace(load, "99.99 / ")))
    assert brain_checker.check(js, 3, readme, "m1-mini") == [f"{md.name}: no row for {name} with both hosts' load"]
    late = next(ln for ln in padded.splitlines() if ln.startswith("| late ") and "| branch " in ln)
    md.write_text(padded.replace(late, late.replace("| branch ", "| repos  ", 1)))
    assert any("summary row missing: | late | branch |" in p for p in brain_checker.check(js, 3, readme, "m1-mini"))


# --------------------------------------------------------------------------
# Q4 (decided 2026-11-08 by Zahary Karadjov): VMP-M3's "shorter" on m1-mini
# --------------------------------------------------------------------------

def _pairs(old, new):
    return [(f"c{i}", n, o) for i, (o, n) in enumerate(zip(old, new))]


def test_m1_mini_passes_on_the_median_and_a_majority_and_keeps_the_outlier():
    v = check_results.judge_shorter(_pairs([0.3, 0.3, 0.3, 0.16, 0.4], [0.1, 0.1, 0.1, 0.20, 0.2]), "m1-mini")
    assert v["passed"] and v["problems"] == []
    assert (v["shorter"], v["cases"], v["median"]) == (4, 5, (0.3, 0.1))
    assert v["outliers"] == [("c3", 0.20, 0.16)]
    assert v["rule"] == "median and majority"


def test_m1_mini_fails_when_a_majority_is_shorter_but_the_median_is_not():
    # 3 of 5 shorter, by a little; the other two much longer: the median goes 3 → 4.9.
    v = check_results.judge_shorter(_pairs([5, 1, 2, 3, 4], [4.9, 0.9, 1.9, 6, 6]), "m1-mini")
    assert not v["passed"] and v["shorter"] == 3
    assert v["problems"] == ["median leading silence over the cases 3.00 → 4.90 s is not shorter (m1-mini: the "
                             "median and a majority of the cases must be shorter)"]


@pytest.mark.parametrize("old,new,shorter", [
    ([1, 1, 1, 1], [0.5, 0.5, 1.0, 1.2], 2),       # exactly half (an equal case is not shorter)
    ([1, 1, 3, 3, 3], [1, 1, 0.5, 0.5, 3.5], 2),   # a minority, while the median falls 3 → 1
])
def test_m1_mini_fails_when_the_median_is_shorter_but_only_half_or_fewer_cases_are(old, new, shorter):
    v = check_results.judge_shorter(_pairs(old, new), "m1-mini")
    assert v["median"][1] < v["median"][0]
    assert not v["passed"]
    assert v["problems"] == [f"leading silence shorter in {shorter} of {len(old)} cases, not a strict majority "
                             "(m1-mini: the median and a majority of the cases must be shorter)"]


def test_m1_mini_fails_when_the_median_is_equal_though_a_majority_is_shorter():
    # 3 of 5 shorter, but the median stays 1.00 → 1.00: equal is not shorter, for the median too.
    v = check_results.judge_shorter(_pairs([3, 3, 1, 1, 1], [1, 1, 0.5, 3, 3]), "m1-mini")
    assert (v["shorter"], v["cases"], v["median"]) == (3, 5, (1, 1))
    assert not v["passed"]
    assert v["problems"] == ["median leading silence over the cases 1.00 → 1.00 s is not shorter (m1-mini: the "
                             "median and a majority of the cases must be shorter)"]


@pytest.mark.parametrize("new,outliers", [
    ([0.5, 0.5, 0.5, 1.5], [("c3", 1.5, 1)]),                    # 3 of 4: the smallest strict majority of an even count
    ([0.5, 0.5, 0.5, 1.5, 1.0], [("c3", 1.5, 1), ("c4", 1.0, 1)]),  # 3 of 5, one outlier equal to the baseline
])
def test_m1_mini_passes_on_the_smallest_strict_majority_and_lists_every_outlier(new, outliers):
    v = check_results.judge_shorter(_pairs([1] * len(new), new), "m1-mini")
    assert v["passed"] and v["problems"] == []
    assert (v["shorter"], v["cases"]) == (len(new) - len(outliers), len(new))
    assert v["outliers"] == outliers


def test_m4_still_fails_on_a_single_case_that_is_not_shorter():
    pairs = _pairs([0.3, 0.3, 0.3, 0.16, 0.4], [0.1, 0.1, 0.1, 0.20, 0.2])
    v = check_results.judge_shorter(pairs, "m4")
    assert not v["passed"] and v["rule"] == "every case"
    assert v["problems"] == ["c3: leading silence 0.20 s is not shorter than the baseline's 0.16 s"]
    assert check_results.judge_shorter(pairs) == v  # m4 is the default
    # An equal case is not shorter either.
    assert check_results.judge_shorter(_pairs([0.3, 0.3], [0.1, 0.3]), "m4")["problems"] == [
        "c1: leading silence 0.30 s is not shorter than the baseline's 0.30 s"]
    with pytest.raises(ValueError):
        check_results.judge_shorter(pairs, "m5")


OUTLIER_CASE = "incremental/incremental/question"


def _comparison_argv(tmp_path, everyday, longer):
    """argv for check_results.main: a baseline and a VMP-M3 export (the cases
    in `longer` with more leading silence than the baseline), both READMEs."""
    mode = "m1-mini" if everyday else "m4"
    old, readme = _results_export(tmp_path, everyday=everyday, stem=f"{mode}-base")
    new, readme = _results_export(tmp_path, everyday=everyday, stem=f"{mode}-m3", trim=True, longer=longer)
    talker = tmp_path / "talker-README.md"
    talker.write_text(f"[m3](results/{new.with_suffix('.md').name})\n")
    return [str(new), "--readme", str(readme), "--talker-readme", str(talker), "--baseline", str(old)]


def test_an_m1_mini_comparison_passes_with_an_outlier_and_prints_it(tmp_path, capsys):
    argv = _comparison_argv(tmp_path, True, {OUTLIER_CASE})
    assert check_results.main(argv + ["--host-mode", "m1-mini"]) == 0
    out = capsys.readouterr().out
    outliers = [ln for ln in out.splitlines() if ln.startswith("OUTLIER")]
    assert len(outliers) == 1, out
    assert outliers[0].startswith(f"OUTLIER (m1-mini, Q4): {OUTLIER_CASE}: leading silence ")
    assert "(+0.05), not shorter than the baseline's; end → audible " in outliers[0]
    assert "shorter in 39 of 40 (m1-mini: median and majority, Q4); 1 outlier(s) listed above" in out
    assert "FAIL" not in out


def test_an_m1_mini_comparison_fails_when_only_half_the_cases_are_shorter(tmp_path, capsys):
    cases = [check_results.group_name(*g) for g in check_results.required_groups()]
    argv = _comparison_argv(tmp_path, True, set(cases[::2]))
    assert check_results.main(argv + ["--host-mode", "m1-mini"]) == 1
    out = capsys.readouterr().out
    assert "FAIL leading silence shorter in 20 of 40 cases, not a strict majority" in out
    assert sum(ln.startswith("OUTLIER") for ln in out.splitlines()) == 20


def test_m4_mode_fails_the_same_single_outlier(tmp_path, capsys):
    """The every-case rule is unchanged on m4: the same pair of exports,
    taken as m4 exports, fails on its one outlier and prints no OUTLIER."""
    argv = _comparison_argv(tmp_path, False, {OUTLIER_CASE})
    assert check_results.main(argv) == 1
    out = capsys.readouterr().out
    fails = [ln for ln in out.splitlines() if ln.startswith("FAIL")]
    assert len(fails) == 1, out
    assert fails[0] == f"FAIL {OUTLIER_CASE}: leading silence 0.35 s is not shorter than the baseline's 0.30 s"
    assert "OUTLIER" not in out
