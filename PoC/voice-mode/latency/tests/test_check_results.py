# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The results export (bench.export) and its checker (../check_results.py),
the VMP-M2 verification.

Doubles, and why each is justified:
- The run reports are synthetic (`run_report`): a complete export takes 200
  real-time conductor runs (about 1.5 hours against the GPU talker on idle
  hosts). They have the shape the conductor's --report-json and bench.run_one
  write (the fields export and the checker read), with plausible values, and
  go through the real bench.export into real files; the checker then reads
  those files. The real results file is checked by the verification command
  itself (check_results.py on latency/results/...json).
"""

# cspell:ignore loadavg ncpu nosmart

import json
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
LATENCY = HERE.parent
sys.path.insert(0, str(LATENCY))

import bench  # noqa: E402
import check_results  # noqa: E402
import guard  # noqa: E402

STAMP = "20261102-190000"
STAGES = {"vad_pause": 0.21, "turn_complete": 0.45, "commit_sent": 0.45, "talker_committed": 0.47,
          "talker_response_created": 0.47, "talker_first_audible_audio": 1.2, "audible_playback": 1.5,
          "stt_result": 0.6}


def run_report(preset, variant, utt, k, cfg):
    name = f"{STAMP}-{preset}-{variant or 'base'}-{utt}-r{k}"
    host = {"host": "m4", "loadavg": [2.0 + k / 10, 2.0, 2.0], "ncpu": 16, "memory_pressure": "normal",
            "memory_free_pct": 70}
    server = {"host": "gpu-server-002.home.arpa", "loadavg": [12.0, 12.0, 12.0], "ncpu": 24, "compute_apps": 3,
              "gpus": [{"index": 0, "util_pct": 0, "mem_used_mib": 23000, "mem_total_mib": 24576},
                       {"index": 1, "util_pct": 0, "mem_used_mib": 3600, "mem_total_mib": 24576}]}
    fte = {s: round(v + k * 0.01, 4) for s, v in STAGES.items()}
    return name, {
        "meta": {"talker_clients_max": 1, "feed_lag_max": 0.02, "prefill_echo": cfg["prefill"]},
        "utterances": [{"from_true_end": fte, "from_true_start": {}, "talker_timing": [
            {"timing": "first_audio", "secs": 0.7}], "partials": []}],
        "events": [],
        "bench": {"name": name, "preset": preset, "variant": variant, "utt": utt, "repeat": k, "attempt": 1,
                  "rc": 0, "wall": 12.0, "config": cfg, "load_before": host, "load_after": host,
                  "server_before": server, "server_after": dict(server, gpus=[dict(g, util_pct=80)
                                                                             for g in server["gpus"]]),
                  "talker_health_before": {"status": "ok", "clients": 0},
                  "threshold": guard.IdleThreshold().as_dict(), "rejected": [], "accepted": True},
    }


@pytest.fixture
def export(tmp_path):
    out = tmp_path / "cache"
    (out / "runs").mkdir(parents=True)
    for preset, variant, utt in check_results.required_groups():
        cfg = dict(bench.BASE, **bench.PRESETS[preset]["variants"][variant])
        for k in range(1, 6):
            name, report = run_report(preset, variant, utt, k, cfg)
            (out / "runs" / f"{name}.json").write_text(json.dumps(report))
    # one rejected attempt, kept for the record
    name, report = run_report("vad", "vad0.2-smart", "question", 1, dict(bench.BASE))
    report["bench"].update(accepted=False, rejected=["conductor host load before 6.10 > 4.00"])
    (out / "runs" / "rejected").mkdir()
    (out / "runs" / "rejected" / f"{name}-a1.json").write_text(json.dumps(report))
    md, js = bench.export(out, STAMP, tmp_path / "results" / "m4-gpu", guard.IdleThreshold())
    readme = tmp_path / "README.md"
    readme.write_text(f"See [results/{md.name}](results/{md.name}).\n\n| Step |\n| true end → VAD pause |\n")
    return js, readme


def check(js, readme):
    return check_results.check(js, 5, readme)


def mutate(js, fn):
    doc = json.loads(js.read_text())
    fn(doc)
    js.write_text(json.dumps(doc))


def test_a_complete_export_passes(export, capsys):
    js, readme = export
    assert check(js, readme) == []
    assert check_results.main([str(js), "--readme", str(readme)]) == 0
    assert "ok: 200 accepted runs (40 cases × 5), 1 rejected attempts recorded" in capsys.readouterr().out
    doc = json.loads(js.read_text())
    assert len(doc["runs"]) == 200 and len(doc["breakdown"]) == 40
    md = js.with_suffix(".md").read_text()
    assert "conductor host load before N > N: 1" in md  # the rejection is summarised


def _drop_run(doc):
    doc["runs"] = [r for r in doc["runs"] if r["name"] != f"{STAMP}-context-ctx8000-question-r3"]


def _loaded(doc):
    doc["runs"][7]["load_before"]["loadavg"][0] = 4.5


def _no_server_after(doc):
    del doc["runs"][0]["server_after"]


def _no_memory_pressure(doc):
    del doc["runs"][1]["load_after"]["memory_pressure"]


def _loosened(doc):
    doc["threshold"]["load_fraction"] = 0.5


def _overlapped(doc):
    doc["runs"][3]["talker_clients_max"] = 2


def _edited_breakdown(doc):
    doc["breakdown"]["incremental/incremental/long"]["steps"]["true end → VAD pause"] = 0.1


def _no_breakdown(doc):
    del doc["breakdown"]["vad/vad0.4-nosmart/smalltalk"]


def _forced_accept(doc):
    doc["runs"][5]["rejected"] = ["conductor feed lag 0.400 s > 0.1 s"]


def _contaminated(doc):
    # baseline small talk answered on a talker recovering from the previous run's OOM
    r = next(r for r in doc["runs"] if r["name"] == f"{STAMP}-baseline-base-smalltalk-r2")
    r["talker_recovery"] = {"oom_recoveries": 1, "replays": 1, "oom_failures": 0}
    r["talker_timing"].update(oom_recovery=[0.0], replay=[0.2])


def _recovery_dropped(doc):
    # the counts zeroed, but the run's own timings still show the recovery
    doc["runs"][9]["talker_timing"].update(oom_recovery=[0.0], replay=[0.5])


def _no_recovery(doc):
    del doc["runs"][11]["talker_recovery"]


@pytest.mark.parametrize("mutation, expected", [
    (_drop_run, "context/ctx8000/question repeat 3: no run"),
    (_loaded, "conductor host load before 4.50 > 4.00"),
    (_no_server_after, "talker host server_after missing or incomplete"),
    (_no_memory_pressure, "conductor host load_after missing or incomplete"),
    (_loosened, "is not guard.IdleThreshold()"),
    (_overlapped, "talker had 2 clients during the run (benches overlapped)"),
    (_edited_breakdown, "incremental/incremental/long: step 'true end → VAD pause' is 0.1"),
    (_no_breakdown, "vad/vad0.4-nosmart/smalltalk: no per-stage breakdown"),
    (_forced_accept, "not accepted"),
    (_contaminated, "baseline-base-smalltalk-r2: talker recovered from an earlier run's GPU out-of-memory during "
                    "the run (1 OOM recoveries, 1 replays)"),
    (_recovery_dropped, "talker_recovery oom_recoveries 0 < 1 in the run's own record"),
    (_no_recovery, "talker recovery not recorded"),
])
def test_a_mutated_export_fails(export, mutation, expected):
    js, readme = export
    mutate(js, mutation)
    problems = check(js, readme)
    assert any(expected in p for p in problems), problems
    assert check_results.main([str(js), "--readme", str(readme)]) == 1


def test_a_missing_markdown_row_or_readme_breakdown_fails(export):
    js, readme = export
    md = js.with_suffix(".md")
    text = md.read_text()
    md.write_text(text.replace("| baseline/base/long |", "| baseline/base/LONG |"))
    assert "m4-gpu.md: no breakdown row for baseline/base/long" in check(js, readme)
    md.write_text(text.replace("### partials\n", ""))
    assert "m4-gpu.md: no section for preset partials" in check(js, readme)
    md.write_text(text)
    readme.write_text("no link here\n")
    assert any("does not link m4-gpu.md" in p for p in check(js, readme))


def test_fewer_repeats_than_required_fail(export):
    js, readme = export
    assert check_results.check(js, 6, readme)[:1] == ["baseline/base/smalltalk repeat 6: no run"]


def test_a_group_the_talker_always_failed_must_record_the_failures(export):
    js, readme = export

    def no_reply(doc):
        for r in doc["runs"]:
            if (r["preset"], r["variant"]) == ("context", "ctx8000"):
                r["from_true_end"] = {k: v for k, v in r["from_true_end"].items() if k not in
                                      ("talker_first_audible_audio", "audible_playback")}
    mutate(js, no_reply)
    assert "context/ctx8000/question: no run reached an audible reply and the talker failures are not recorded" \
        in check(js, readme)

    def failures_recorded(doc):
        for r in doc["runs"]:
            if (r["preset"], r["variant"]) == ("context", "ctx8000"):
                r["talker_failed"] = ["CUDA out of memory"]
    mutate(js, failures_recorded)
    # the whole-run counts must cover the failure the run records
    assert "talker_recovery oom_failures 0 < 1 in the run's own record" in \
        {p.split(": ", 1)[1] for p in check(js, readme) if "ctx8000" in p}

    def counted(doc):
        for r in doc["runs"]:
            if (r["preset"], r["variant"]) == ("context", "ctx8000"):
                # the OOM is this run's own (the finding): its recovery does not reject it
                r["talker_recovery"] = {"oom_recoveries": 2, "replays": 0, "oom_failures": 1}
    mutate(js, counted)
    assert not [p for p in check(js, readme) if "ctx8000" in p]


def test_export_counts_a_recovery_anywhere_in_the_run(tmp_path):
    """compact_run takes talker_recovery from the whole event log: a barge-in
    run whose recovery happened in its first turn (not the measured one)
    still exports it, and the checker rejects the run."""
    out = tmp_path / "cache"
    (out / "runs").mkdir(parents=True)
    cfg = dict(bench.BASE, brain=True)
    name, report = run_report("baseline", "", "bargein", 1, cfg)
    report["events"] = [{"stage": "talker_timing", "t": 1.0, "turn": 1, "timing": "oom_recovery", "secs": 0.0},
                        {"stage": "talker_timing", "t": 1.2, "turn": 1, "timing": "replay", "secs": 0.9}]
    (out / "runs" / f"{name}.json").write_text(json.dumps(report))
    _, js = bench.export(out, STAMP, tmp_path / "results" / "x", guard.IdleThreshold())
    run = json.loads(js.read_text())["runs"][0]
    assert run["talker_recovery"] == {"oom_recoveries": 1, "replays": 1, "oom_failures": 0}
    assert "oom_recovery" not in run["talker_timing"]  # the measured (last) utterance never saw it
    assert any("talker recovered from an earlier run's GPU out-of-memory" in p
               for p in check_results.check_runs(json.loads(js.read_text()), 1))


def test_a_resume_rejects_an_accepted_run_that_no_longer_counts(tmp_path, capsys):
    """bench.still_accepted: the 2026-11-02 runs were accepted before the
    recovery check existed; resuming with the same --stamp re-checks them,
    and a contaminated one moves to runs/rejected/ after the attempts already
    there, so that it runs again and no earlier rejection is overwritten."""
    out = tmp_path / "cache"
    (out / "runs" / "rejected").mkdir(parents=True)
    cfg = dict(bench.BASE, brain=True)
    name, clean = run_report("baseline", "", "question", 1, cfg)
    (out / "runs" / f"{name}.json").write_text(json.dumps(clean))
    assert bench.still_accepted(out, name, guard.IdleThreshold())
    assert json.loads((out / "runs" / f"{name}.json").read_text())["bench"]["talker_recovery"] == {
        "oom_recoveries": 0, "replays": 0, "oom_failures": 0}

    name, dirty = run_report("baseline", "", "smalltalk", 2, cfg)
    dirty["bench"]["attempt"] = 1
    dirty["events"] = [{"stage": "talker_timing", "t": 1.0, "turn": 1, "timing": "oom_recovery", "secs": 0.0},
                       {"stage": "talker_timing", "t": 1.2, "turn": 1, "timing": "replay", "secs": 0.2}]
    (out / "runs" / f"{name}.json").write_text(json.dumps(dirty))
    (out / "runs" / f"{name}.log").write_text("log\n")
    earlier = out / "runs" / "rejected" / f"{name}-a1.json"
    earlier.write_text('{"earlier": true}')
    assert not bench.still_accepted(out, name, guard.IdleThreshold())
    assert not (out / "runs" / f"{name}.json").exists()
    moved = json.loads((out / "runs" / "rejected" / f"{name}-a2.json").read_text())["bench"]
    assert moved["accepted"] is False and "rechecked" in moved
    assert moved["rejected"] == ["talker recovered from an earlier run's GPU out-of-memory during the run "
                                 "(1 OOM recoveries, 1 replays)"]
    assert (out / "runs" / "rejected" / f"{name}-a2.log").exists()
    assert json.loads(earlier.read_text()) == {"earlier": True}
    assert bench.last_attempt(out, name) == 2
    assert "no longer counts" in capsys.readouterr().out
