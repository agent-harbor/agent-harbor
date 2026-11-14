# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""brain_bench.export and check_brain_results.py (latency_bench_brain_first_event)
on a synthetic complete export, and the mutations the check must reject.

Doubles, and why each is justified: the run reports are synthetic. A real
export is 18 brain runs against Claude Code over the user's subscription
(about 20 minutes, and queries that cost the subscription), and its numbers
are not known in advance; what is under test is the export's and the
checker's bookkeeping, which needs exact, known values. They are shaped like
real ones (brain_bench.run_one's record, the conductor's report, the
brain's /v1/brain/trace). The real export is checked by the command
pointer in the milestone.
"""

import argparse
import json
from pathlib import Path

import pytest

import brain_bench
import check_brain_results as checker
import guard

NOTES = {"branch": "The platform repo is on the dev branch.",
         "repos": "There are four: agent-harbor, platform, infra and nixpkgs."}
EXPECTED = {"branch": {"all_of": ["dev"], "what": "the platform checkout's branch (dev)"},
            "repos": {"at_least": 3, "of": ["agent-harbor", "infra", "nixpkgs", "platform"],
                      "what": "at least three of the workspace's repositories"}}


def snap(load, at, ncpu=16):
    return {"host": "m4", "at": at, "loadavg": [load, load, load], "ncpu": ncpu, "memory_pressure": "normal",
            "memory_free_pct": 80}


def server(load=1.0):
    return {"host": "gpu-server-002", "loadavg": [load, load, load], "ncpu": 24,
            "gpus": [{"index": 0, "util_pct": 0, "mem_used_mib": 1, "mem_total_mib": 24576}], "compute_apps": 1}


def breakdown(wall=8.0, model=7.0, tools=0.5, hooks=0.2):
    return {"wall": wall, "first_update": 0.9, "first_text": wall - 0.5, "last_update_to_result": 0.0,
            "acp_updates": 20, "permission_requests": 1, "permission_answer_max": 0.0001,
            "tools": [{"title": "Read platform/.git/HEAD", "kind": "read", "status": "completed", "secs": 3.0}],
            "tool_secs": 3.0, "otel_tools": [], "model_calls": [{"secs": 3.5}, {"secs": 3.5}], "hooks": [],
            "hook_secs": hooks, "model_secs": model, "model_ttft_secs": 1.8, "tool_secs_outside_model": tools,
            "other_secs": round(wall - model - tools - hooks, 3), "before_first_model_call": 0.07}


def run_data(stamp, variant, utt, k, load=3.0, first_note=8.0, sent=None, facts=None, early=None, argv=None):
    """One run report as brain_bench.run_one writes it (`argv`: its
    brain_agent_argv; None leaves it out, as a run recorded before it was)."""
    v_early, v_facts = brain_bench.VARIANTS[variant]
    early = v_early if early is None else early
    facts = v_facts if facts is None else facts
    eos = 10_000.0 + 1000 * k + 100 * brain_bench.CASES.index((variant, utt))
    sent = (0.05 if early else 2.5) if sent is None else sent
    rid = f"{variant}-{utt}-{k}"
    note_t = eos + sent + first_note
    req = {"id": rid, "sent": eos + sent, "turns": [1], "early": early, "amends": None, "change": None,
           "events": [{"type": "user", "text": brain_bench.UTTERANCES[utt], **({"partial": True} if early else {})}],
           "stream": [{"event": "accepted", "t": eos + sent + 0.01}, {"event": "note", "t": note_t,
                                                                      "note": NOTES[utt]},
                      {"event": "done", "t": note_t, "status": "completed"}],
           "first": eos + sent + 0.005, "first_note": note_t, "done": note_t, "status": "completed",
           "note": NOTES[utt]}
    utterance = {"utt": 1, "true_speech_end": eos, "transcript": brain_bench.UTTERANCES[utt],
                 "from_true_end": {"brain_first_note": round(note_t - eos, 4), "stt_result": 0.5},
                 "early": {"text": brain_bench.UTTERANCES[utt], "confirmed": True, "superseded": False,
                           "change": None} if early else None}
    record = {"name": brain_bench.run_name(stamp, variant, utt, k), "variant": variant, "utt": utt, "repeat": k,
              "load_before": snap(load, eos - 10), "load_after": snap(load, eos + 30), "server_before": server(),
              "server_after": server(), "talker_health_before": {"clients": 0}, "rc": 0,
              "expected": EXPECTED[utt], "brain_start_secs": 4.0,
              "talker_recovery": {"oom_recoveries": 0, "replays": 0, "oom_failures": 0}}
    trace = [{"id": rid, "state": "completed", "prefetched_facts": facts, "breakdown": breakdown()}]
    data = {"meta": {"talker_clients_max": 1, "feed_lag_max": 0.02}, "utterances": [utterance],
            "brain_requests": [req], "brain_trace": trace}
    if argv is not None:
        record["brain_agent_argv"] = argv
    record["threshold"] = guard.IdleThreshold().as_dict()
    record["rejected"] = guard.IdleThreshold(load_fraction=0.5).run_reasons(record, data["meta"]) + \
        brain_bench.measurement_reasons(data, trace, early, EXPECTED[utt])
    record["accepted"] = not record["rejected"]
    data["bench"] = record
    return data


def write_runs(out, stamp, repeat=3, **over):
    runs = out / "runs"
    runs.mkdir(parents=True, exist_ok=True)
    for k in range(1, repeat + 1):
        for variant, utt in brain_bench.CASES:
            data = run_data(stamp, variant, utt, k, **over)
            (runs / f"{data['bench']['name']}.json").write_text(json.dumps(data))


def args_of(out, stamp, control=None, load_fraction=None, **route):
    return argparse.Namespace(out=out, stamp=stamp, control=control, workspace=Path("/w"), repeat=3,
                              load_fraction=load_fraction, **route)


@pytest.fixture
def export(tmp_path):
    """A complete export (stem results/x) and a README that links it; returns (json path, readme)."""
    out = tmp_path / "cache"
    write_runs(out, "s")
    stem = tmp_path / "results" / "x"
    js, md = brain_bench.export(args_of(out, "s"), stem)
    readme = tmp_path / "README.md"
    readme.write_text(f"see [results/{md.name}](results/{md.name})\n")
    return js, readme


def problems(js, readme):
    return checker.check(js, 3, readme)


def edit(js, fn):
    doc = json.loads(js.read_text())
    fn(doc)
    js.write_text(json.dumps(doc))


def test_a_complete_export_passes_and_prints_the_table(export, capsys):
    js, readme = export
    assert problems(js, readme) == []
    assert checker.main([str(js), "--readme", str(readme)]) == 0
    out = capsys.readouterr().out
    # Sent 2.5 s (late) or 0.05 s (early) after the end of speech, the note 8 s after that.
    assert "branch: late 10.50 (3/3), early 8.05 (3/3), early-facts 8.05 (3/3)" in out
    doc = json.loads(js.read_text())
    assert len(doc["runs"]) == 18 and len(doc["summary"]) == 6
    late = doc["summary"][0]
    assert (late["variant"], late["first_useful_median"], late["sent_median"]) == ("late", 10.5, 2.5)


def test_a_missing_run_fails(export):
    js, readme = export
    edit(js, lambda d: d["runs"].pop(3))
    assert any(p.startswith("missing run") for p in problems(js, readme))


def test_a_run_above_the_load_limit_fails(export):
    js, readme = export
    edit(js, lambda d: d["runs"][0]["load_after"]["loadavg"].__setitem__(0, 6.0))
    assert any("conductor host load after 6.00 > 4.00" in p for p in problems(js, readme))


def test_an_edited_measurement_or_summary_fails(export):
    js, readme = export
    edit(js, lambda d: d["runs"][0]["measured"].__setitem__("first_useful", 1.0))
    assert any("does not match a recomputation" in p for p in problems(js, readme))
    edit(js, lambda d: d["runs"][0]["measured"].__setitem__("first_useful", 8.05))  # restored
    assert problems(js, readme) == []
    edit(js, lambda d: d["summary"][1].__setitem__("first_useful_median", 1.0))
    found = problems(js, readme)
    assert "the summary does not match a recomputation from the runs" in found
    assert all(p.startswith(("the summary", "x.md: summary row missing")) for p in found), found


def test_a_wrong_answer_is_kept_but_not_useful(tmp_path):
    out = tmp_path / "cache"
    write_runs(out, "s")
    path = out / "runs" / f"{brain_bench.run_name('s', 'late', 'branch', 1)}.json"
    data = json.loads(path.read_text())
    data["brain_requests"][0]["note"] = "I could not check."
    path.write_text(json.dumps(data))
    js, md = brain_bench.export(args_of(out, "s"), tmp_path / "x")
    (tmp_path / "README.md").write_text(md.name)
    assert problems(js, tmp_path / "README.md") == []
    late = json.loads(js.read_text())["summary"][0]
    assert (late["variant"], late["utt"], late["answered"], late["runs"]) == ("late", "branch", 2, 3)


def test_variants_must_do_what_they_say(tmp_path):
    out = tmp_path / "cache"
    write_runs(out, "s")
    runs = out / "runs"
    # A late run whose request was early, an early-facts run without facts, an early run sent after the final.
    for variant, utt, over in (("late", "repos", {"early": True}), ("early-facts", "branch", {"facts": False}),
                               ("early", "branch", {"sent": 0.6})):
        data = run_data("s", variant, utt, 2, **over)
        (runs / f"{data['bench']['name']}.json").write_text(json.dumps(data))
    data = json.loads((runs / f"{brain_bench.run_name('s', 'late', 'repos', 2)}.json").read_text())
    data["bench"]["accepted"], data["bench"]["rejected"] = True, []  # forged: the bench rejected it
    (runs / f"{data['bench']['name']}.json").write_text(json.dumps(data))
    js, md = brain_bench.export(args_of(out, "s"), tmp_path / "x")
    (tmp_path / "README.md").write_text(md.name)
    found = problems(js, tmp_path / "README.md")
    assert any("an early request without --brain-early" in p for p in found), found
    assert any("a late variant with an early request" in p for p in found), found
    assert any("prefetched facts were [False], the variant says True" in p for p in found), found
    assert any("did not leave before the final transcript" in p for p in found), found


def test_a_breakdown_that_does_not_add_up_fails(tmp_path):
    out = tmp_path / "cache"
    write_runs(out, "s")
    path = out / "runs" / f"{brain_bench.run_name('s', 'early', 'repos', 3)}.json"
    data = json.loads(path.read_text())
    data["brain_trace"][0]["breakdown"]["model_secs"] = 2.0
    path.write_text(json.dumps(data))
    js, md = brain_bench.export(args_of(out, "s"), tmp_path / "x")
    (tmp_path / "README.md").write_text(md.name)
    assert any("model + tools + hooks + other" in p for p in problems(js, tmp_path / "README.md"))


def test_the_markdown_and_the_readme_must_be_complete(export):
    js, readme = export
    md = js.with_suffix(".md")
    md.write_text(md.read_text().replace("| late | branch |", "| late | ? |"))
    assert any("summary row missing" in p for p in problems(js, readme))
    readme.write_text("nothing")
    assert any("does not link x.md" in p for p in problems(js, readme))


def control(tmp_path, loaded_shift=0.0, fixed_before=True):
    """A load control from two synthetic stamps: reference at load 3, loaded at 6."""
    out = tmp_path / "cache"
    for stamp, load, shift in (("ref", 3.0, 0.0), ("hot", 6.0, loaded_shift)):
        runs = out / "runs"
        runs.mkdir(parents=True, exist_ok=True)
        for k, note in zip(range(1, 5), (7.0, 8.0, 9.0, 10.0)):
            data = run_data(stamp, "early", "branch", k, load=load, first_note=note + shift)
            (runs / f"{data['bench']['name']}.json").write_text(json.dumps(data))
    criterion = {"text": "per metric |Δmedian| <= reference IQR and Mann-Whitney p >= 0.05",
                 "metrics": list(checker.CONTROL_METRICS), "alpha": checker.ALPHA,
                 "fixed_at": 0.0 if fixed_before else 1e12}
    (tmp_path / "criterion.json").write_text(json.dumps(criterion))
    ns = argparse.Namespace(out=out, criterion=str(tmp_path / "criterion.json"), reference_stamp="ref",
                            loaded_stamp="hot", control=str(tmp_path / "control.json"))
    return brain_bench.build_control(ns), out


def test_a_raised_load_limit_needs_a_passing_control(tmp_path):
    out = tmp_path / "cache"
    write_runs(out, "s", load=6.0)
    readme = tmp_path / "README.md"
    # No control: the default limit applies.
    js, md = brain_bench.export(args_of(out, "s", load_fraction=0.5), tmp_path / "x")
    readme.write_text(md.name)
    found = problems(js, readme)
    assert "load fraction 0.5 without a load control" in found and any("6.00 > 4.00" in p for p in found)
    # A passing control: the same runs pass.
    c, _ = control(tmp_path)
    assert c["decision"] == "pass", c
    js, md = brain_bench.export(args_of(out, "s", control=str(tmp_path / "control.json"), load_fraction=0.5),
                                tmp_path / "x")
    assert problems(js, readme) == []
    # A control whose loaded runs moved by more than the reference IQR fails, and so does the export.
    c, _ = control(tmp_path, loaded_shift=5.0)
    assert c["decision"] == "fail" and not c["metrics"]["first_note"]["ok"], c
    js, md = brain_bench.export(args_of(out, "s", control=str(tmp_path / "control.json"), load_fraction=0.5),
                                tmp_path / "x")
    assert any("the load control does not pass" in p for p in problems(js, readme))
    # A criterion written after the control's first run does not count.
    c, _ = control(tmp_path, fixed_before=False)
    assert c["decision"] == "fail" and any("not fixed before" in p for p in c["problems"])


def test_a_load_fraction_other_than_the_two_allowed_fails(export):
    js, readme = export
    edit(js, lambda d: d["threshold"].__setitem__("load_fraction", 2.0))
    assert any("only 0.25, or 0.5 with a passing load control" in p for p in problems(js, readme))
    edit(js, lambda d: d["threshold"].update(load_fraction=0.25, feed_lag_max=1.0))
    assert any("loosens guard.IdleThreshold" in p for p in problems(js, readme))


def test_mann_whitney_exact_p():
    assert checker.mann_whitney_p([1, 2, 3], [4, 5, 6]) == pytest.approx(0.1)  # 2 of 20 splits
    assert checker.mann_whitney_p([1, 2, 3], [1, 2, 3]) == pytest.approx(1.0)
    assert checker.mann_whitney_p([1, 2, 3, 4], [5, 6, 7, 8]) == pytest.approx(2 / 70)


# --------------------------------------------------------------------------
# The brain's route (VMP-M5, Q11): an export of a bench that ran through
# Agent Harbor's ACP server records the brain agent argv and the ah build, so
# its results can state that they ran through ah's account selection.
#
# Double, and why it is justified: `ah` is a stand-in script on AH_BIN that
# prints a version, because what is under test is that the export records
# what the binary says; the real ah is a Rust build of its own.

AH_VERSION = "ah 0.6.17 (stand-in)"


def ah_route_export(tmp_path, monkeypatch, commit="f4fd7c137", version=AH_VERSION):
    """A complete export of an ah-acp-server bench; returns (json path, readme)."""
    ah = tmp_path / "bin" / "ah"
    ah.parent.mkdir()
    ah.write_text(f"#!/bin/sh\n[ \"$1\" = --version ] && echo {version!r} || exit 2\n" if version
                  else "#!/bin/sh\nexit 3\n")
    ah.chmod(0o755)
    monkeypatch.setenv("AH_BIN", str(ah))
    monkeypatch.delenv("AH_ACP_ADAPTER", raising=False)
    if commit:
        monkeypatch.setenv("AH_COMMIT", commit)
    else:
        monkeypatch.delenv("AH_COMMIT", raising=False)
    out = tmp_path / "cache"
    write_runs(out, "s", argv=["--ah-acp-server"])
    js, md = brain_bench.export(args_of(out, "s", brain_ah_acp_server=True), tmp_path / "results" / "ah")
    readme = tmp_path / "README.md"
    readme.write_text(f"see [results/{md.name}](results/{md.name})\n")
    return js, readme


def test_an_ah_acp_server_export_records_its_route_and_passes(tmp_path, monkeypatch, capsys):
    js, readme = ah_route_export(tmp_path, monkeypatch)
    doc = json.loads(js.read_text())
    assert doc["brain_route"] == brain_bench.AH_ACP_ROUTE == "ah-acp-server"
    assert doc["brain_agent_argv"] == ["--ah-acp-server"]
    assert doc["ah_build"] == {"bin": str(tmp_path / "bin" / "ah"), "version": AH_VERSION,
                               "commit": "f4fd7c137", "adapter": "claude-code-acp"}
    assert all(r["brain_agent_argv"] == ["--ah-acp-server"] for r in doc["runs"])
    md = js.with_suffix(".md").read_text()
    assert f"ah build `{AH_VERSION}`, commit f4fd7c137" in md
    assert problems(js, readme) == []
    assert checker.main([str(js), "--readme", str(readme)]) == 0
    assert f"brain route: ah-acp-server (ah's account selection), ah {AH_VERSION!r}, commit f4fd7c137" \
        in capsys.readouterr().out


def test_an_ah_acp_server_export_without_a_commit_passes(tmp_path, monkeypatch):
    js, readme = ah_route_export(tmp_path, monkeypatch, commit=None)
    assert json.loads(js.read_text())["ah_build"]["commit"] is None
    assert problems(js, readme) == []


def test_an_ah_acp_server_export_whose_ah_cannot_say_its_version_fails(tmp_path, monkeypatch):
    js, readme = ah_route_export(tmp_path, monkeypatch, version=None)
    assert json.loads(js.read_text())["ah_build"]["version"] is None
    assert any("no `ah --version` recorded" in p for p in problems(js, readme))


@pytest.mark.parametrize("fn,want", [
    (lambda d: d.pop("ah_build"), "no ah_build recorded"),
    (lambda d: d["ah_build"].update(version=""), "no `ah --version` recorded"),
    (lambda d: d["ah_build"].pop("commit"), "commit must be recorded"),
    (lambda d: d.pop("brain_agent_argv"), "but not its brain_agent_argv"),
    (lambda d: d.update(brain_agent_argv=[]), "has no --ah-acp-server"),
    (lambda d: d["runs"][2].update(brain_agent_argv=[]), "brain agent argv [], the export says"),
    (lambda d: d["runs"][4].pop("brain_agent_argv"), "brain agent argv None, the export says"),
])
def test_an_ah_acp_server_export_must_record_its_route(tmp_path, monkeypatch, fn, want):
    js, readme = ah_route_export(tmp_path, monkeypatch)
    edit(js, fn)
    assert any(want in p for p in problems(js, readme)), problems(js, readme)


def test_an_ah_acp_server_export_must_name_its_route_in_the_markdown(tmp_path, monkeypatch):
    js, readme = ah_route_export(tmp_path, monkeypatch)
    md = js.with_suffix(".md")
    md.write_text("\n".join(line for line in md.read_text().splitlines()
                            if not line.startswith("- Brain route:")))
    assert any("does not name the brain route" in p for p in problems(js, readme))


def test_the_default_route_is_recorded_and_needs_no_ah_build(export):
    js, readme = export
    doc = json.loads(js.read_text())
    assert (doc["brain_route"], doc["brain_agent_argv"], doc["ah_build"]) == ("adapter", [], None)
    assert problems(js, readme) == []
    # A run that went through ah while the export says otherwise is caught.
    edit(js, lambda d: d["runs"][0].update(brain_agent_argv=["--ah-acp-server"]))
    assert any("brain agent argv ['--ah-acp-server'], the export says []" in p for p in problems(js, readme))


def test_an_export_that_predates_the_route_is_not_checked_for_it(export):
    js, readme = export
    edit(js, lambda d: [d.pop(k) for k in ("brain_route", "brain_agent_argv", "ah_build")])
    assert problems(js, readme) == []
