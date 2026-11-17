# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brain bench on the cloud talker path (brain_bench.py --cloud gemini,
check_brain_results.py --cloud gemini --variants ...): VMP-M11's "the
brain's answer spoken" on Gemini Live (Q2, decided 2026-11-17 by Zahary
Karadjov: the VMP-M5 brain bench with pre-fetched facts, 2 questions × 3
runs, with the Gemini Live talker, on m1-mini).

- The conductor gets `--talker gemini`; the gpu talker is neither probed
  nor its host read; the bench refuses to start without the key.
- Each run declares the cloud talker in its configuration and records
  guard.cloud_talker() in place of the talker host and health, so guard
  judges it as a cloud run, and it is accepted.
- The export names the talker and the cases it ran; the checker passes it
  only with --cloud gemini and those --variants, and rejects a run that
  declares another talker than the one checked, either way.
- The Gemini key reaches the conductor and never the brain (brain_env): the
  brain hands its environment to its agent.

What is real: brain_bench.main (the lock, the plan, run_one, the export),
bench.wait_until_idle and guard's thresholds, brain.py as its own process
over stdio ACP, and check_brain_results.

Doubles, and why each is justified (the same as test_brain_limit.py's,
whose fixture this uses; its header has the details): fake_acp_agent.py in
place of Claude Code (a real session costs the subscription and answers
nondeterministically), a script in place of brain/run.sh (it only enters
the dev shell), fake_conductor.py in place of conductor.py (the real one
needs Gemini Live with a key, the STT service and the VAD models), fixed
m1-mini host snapshots and no `say`. The gpu talker's probe, its host's
load and its /health are tripwires: a cloud run must not read them. The
key is a placeholder that is not a secret; the scripts that record which
key variables the brain and the conductor saw write the names only.
"""

import json
import stat

import pytest

import bench
import brain_bench
import check_brain_results as checker
import guard
from test_brain_limit import bench_env  # noqa: F401  (the fixture)

REAL_WAIT_UNTIL_IDLE = bench.wait_until_idle
ANSWER = {"rules": [{"match": "branch", "reply": "NOTE: The platform repo is on the dev branch."}],
          "default": "NOTE: There are three: platform, infra and agent-harbor."}


def tripwire(what):
    def fail(*args, **kwargs):
        raise AssertionError(f"a cloud run read {what}")
    return fail


@pytest.fixture
def cloud_env(bench_env, monkeypatch):  # noqa: F811
    """bench_env with the real wait_until_idle and tripwires on every gpu-talker read."""
    monkeypatch.setattr(bench, "wait_until_idle", REAL_WAIT_UNTIL_IDLE)
    monkeypatch.setattr(bench, "wait_for_talker", tripwire("the gpu talker's probe"))
    monkeypatch.setattr(guard, "server_load", tripwire("the talker host's load"))
    monkeypatch.setattr(guard, "talker_health", tripwire("the talker's /health"))
    monkeypatch.setenv("GEMINI_API_KEY", "test-key-not-a-secret")
    return bench_env


def test_the_conductor_talks_to_the_cloud_talker_only_with_cloud():
    args = type("A", (), {"gpu_talker": bench.GPU_TALKER, "stt": "S", "stt_model": "M", "max_wait": 5,
                          "cloud": "gemini"})()
    argv = brain_bench.conductor_argv(True, "branch", bench.BENCH_CACHE / "r.json", "http://b", args)
    assert argv[argv.index("--talker") + 1] == "gemini" and bench.GPU_TALKER not in argv
    args.cloud = None
    argv = brain_bench.conductor_argv(True, "branch", bench.BENCH_CACHE / "r.json", "http://b", args)
    assert argv[argv.index("--talker") + 1] == bench.GPU_TALKER


def _cloud_export(cloud_env, capsys, tmp_path):
    rc, printed, out, prompts = cloud_env(ANSWER, "--cloud", "gemini", "--variants", "early-facts",
                                          "--utts", "branch,repos", capsys=capsys)
    assert rc == 0, printed
    js = tmp_path / "export" / "x.json"
    readme = tmp_path / "README.md"
    readme.write_text(f"see [x](export/{js.with_suffix('.md').name})\n")
    return js, readme, out, printed


def test_a_cloud_run_is_judged_as_one_and_its_export_passes_the_cloud_check(cloud_env, capsys, tmp_path):
    js, readme, out, printed = _cloud_export(cloud_env, capsys, tmp_path)
    assert printed.count("accepted: first useful") == 2, printed
    for name in ("t-brain-early-facts-branch-r1", "t-brain-early-facts-repos-r1"):
        b = json.loads((out / "runs" / f"{name}.json").read_text())["bench"]
        assert b["accepted"] and b["config"] == {"path": "gemini"}
        for field in ("server_before", "server_after", "talker_health_before"):
            assert guard.is_cloud(b[field]) and b[field]["cloud"] == "gemini", (field, b[field])
    doc = json.loads(js.read_text())
    assert doc["cloud"] == "gemini" and doc["cases"] == [["early-facts", "branch"], ["early-facts", "repos"]]
    assert [r["config"] for r in doc["runs"]] == [{"path": "gemini"}] * 2
    md = js.with_suffix(".md").read_text()
    assert "the cloud talker gemini (generativelanguage.googleapis.com" in md
    assert "talker host (cloud: none) load before/after" in md and "| – / – |" in md
    assert checker.check(js, 1, readme, "m1-mini", "gemini", ["early-facts"]) == []
    assert checker.main([str(js), "--repeat", "1", "--readme", str(readme), "--host-mode", "m1-mini",
                         "--cloud", "gemini", "--variants", "early-facts"]) == 0
    printed = capsys.readouterr().out
    assert "branch: early-facts " in printed and "ok: 2 accepted runs (2 cases × 1)" in printed
    assert "talker: the cloud talker gemini (generativelanguage.googleapis.com)" in printed


def test_the_cloud_check_is_exact_about_the_talker_and_the_cases(cloud_env, capsys, tmp_path):
    js, readme, out, printed = _cloud_export(cloud_env, capsys, tmp_path)
    # Checked as a gpu export: the export's talker, and each run's.
    problems = checker.check(js, 1, readme, "m1-mini", None, ["early-facts"])
    assert "the export's talker is gemini, checked as gpu (--cloud)" in problems
    assert sum("declares the talker gemini, checked as gpu" in p for p in problems) == 2, problems
    # Checked for every variant: the cases differ and the other variants' runs are missing.
    problems = checker.check(js, 1, readme, "m1-mini", "gemini")
    assert any(p.startswith("the export ran the cases [('early-facts', 'branch')") for p in problems), problems
    assert "missing run late/branch r1" in problems
    # A run that declares no cloud talker, with gpu-shaped talker records that
    # pass the gpu rules, in a cloud export: caught by its declared talker alone.
    doc = json.loads(js.read_text())
    run = doc["runs"][0]
    run.update(config=None, talker_health_before={"clients": 0}, talker_clients_max=1,
               server_before={"host": "gpu-server-002", "loadavg": [1.0, 1.0, 1.0], "ncpu": 24, "gpus": []},
               server_after={"host": "gpu-server-002", "loadavg": [1.0, 1.0, 1.0], "ncpu": 24, "gpus": []})
    assert guard.EverydayThreshold().run_reasons(run, {"talker_clients_max": 1, "feed_lag_max": 0.02}) == []
    assert checker.check_doc(doc, 1, "m1-mini", "gemini", ["early-facts"]) == [
        f"{run['name']}: declares the talker gpu, checked as gemini"]


def test_the_gpu_exports_are_checked_as_before(tmp_path):
    # An export written before `cloud` and `cases` existed (the 2026-11-14 shape) is a gpu
    # export of every case.
    import test_check_brain_results as tcb
    out = tmp_path / "cache"
    tcb.write_runs(out, "s")
    js, md = brain_bench.export(tcb.args_of(out, "s"), tmp_path / "results" / "x")
    readme = tmp_path / "README.md"
    readme.write_text(md.name)
    doc = json.loads(js.read_text())
    assert doc["cloud"] is None and [tuple(c) for c in doc["cases"]] == brain_bench.CASES
    assert checker.check(js, 3, readme) == []
    doc.pop("cloud"), doc.pop("cases")
    js.write_text(json.dumps(doc))
    assert checker.check(js, 3, readme) == []
    assert "the export's talker is gpu, checked as gemini (--cloud)" in checker.check(js, 3, readme, "m4", "gemini")


def test_the_cloud_bench_refuses_to_start_without_the_key(cloud_env, capsys, monkeypatch):
    monkeypatch.delenv("GEMINI_API_KEY")
    with pytest.raises(SystemExit, match="--cloud gemini needs the Gemini key"):
        cloud_env(ANSWER, "--cloud", "gemini", "--variants", "early-facts", capsys=capsys)


def recording(path, seen, target):
    """A script that writes which talker-key variables are set (names only)
    to `seen`, then execs `target` with its arguments."""
    names = " ".join(brain_bench.TALKER_KEY_VARS)
    path.write_text("#!/usr/bin/env bash\n"
                    f'for v in {names}; do [[ -n "${{!v:-}}" ]] && echo "$v"; done >> "{seen}"\n'
                    f'echo --- >> "{seen}"\nexec "{target}" "$@"\n')
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def test_the_key_reaches_the_conductor_and_never_the_brain(cloud_env, capsys, tmp_path, monkeypatch):
    monkeypatch.setenv("GOOGLE_API_KEY", "another-test-key-not-a-secret")
    brain_seen, conductor_seen = tmp_path / "brain-seen", tmp_path / "conductor-seen"
    monkeypatch.setattr(brain_bench, "BRAIN_RUN",
                        recording(tmp_path / "brain-rec.sh", brain_seen, brain_bench.BRAIN_RUN))
    # The fixture's --python stand-in runs fake_conductor.py; a later --python wins.
    python = recording(tmp_path / "python-rec.sh", conductor_seen, tmp_path / "python")
    rc, printed, out, prompts = cloud_env(ANSWER, "--cloud", "gemini", "--variants", "early-facts",
                                          "--utts", "branch", "--python", str(python), capsys=capsys)
    assert rc == 0 and printed.count("accepted: first useful") == 1, printed
    assert brain_seen.read_text() == "---\n", "a talker key reached the brain"
    assert conductor_seen.read_text() == "GEMINI_API_KEY\nGOOGLE_API_KEY\n---\n"
    # And ah's --version, which the export runs for the ah-acp-server route.
    assert brain_bench.brain_env({"GEMINI_API_KEY": "k", "GOOGLE_API_KEY": "k", "PATH": "/bin"}) == {"PATH": "/bin"}
