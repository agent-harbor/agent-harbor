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

Doubles, and why each is justified: the exports are synthetic, built by the
benches' real export functions (bench.export, turn_bench.build_export,
stt_prompt_bench.build_export) from run records shaped as the benches write
them (the helpers of test_check_results.py, test_turn_bench.py and
test_check_stt_prompt.py, whose headers justify them): a real export is
hours of real-time runs on hosts whose load the test cannot choose. The real
exports are checked by the commands in the milestones' Verification entries.
"""

# cspell:ignore loadavg ncpu swapusage

import copy
import json
import random
import sys

import pytest

import bench
import check_results
import check_stt_prompt_results as stt_checker
import check_turn_results as turn_checker
import guard
import stt_prompt_bench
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
    ("a busy talker host", lambda b, m: b.update(server_before=dict(SERVER, loadavg=[30.0, 30.0, 30.0])),
     "talker host load before 30.00 > 24.00"),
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


def _results_export(tmp_path, everyday=True, stem="m1-mini-gpu", trim=False):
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
                report["utterances"][0]["from_true_end"]["audible_playback"] -= 0.2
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
