# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The bench's cloud talker path (VMP-M8): `bench.py --preset gemini` runs the
conductor's Gemini Live adapter (`--talker gemini`) and `check_results.py
--cloud gemini` checks its export.

- The gemini preset runs only when named: `--preset all` leaves it out, and
  the gpu checker's matrix does not include it.
- A cloud talker has no host of ours and reports no client count: the bench
  records guard.cloud_talker() in their place, reads no talker host over ssh
  and no /health, and both thresholds accept that record, and only a
  well-formed one. The gpu talker's conditions are unchanged.
- The bench passes the key only through the environment (never argv), and
  refuses to start the gemini preset without it.
- A quota or rate refusal stops the bench after the run that met it.
- The export of such a bench passes `check_results.py --cloud gemini`, which
  lets only the steps Gemini Live has no event for be missing.

Doubles, and why each is justified:
- fake_cloud_conductor.py replaces conductor.py: the real one would open a
  Gemini Live session, which needs the operator's key, the network and the
  free tier's quota, and answers nondeterministically. The double takes the
  bench's real arguments and writes a report of the shape a Gemini Live run
  writes (no `talker_committed`, no client count, the talker's name), so the
  real bench.run_one, bench.export and check_results read real files. The
  live run is the milestone's verification (latency_bench_gemini_live).
- guard.host_load is replaced by a fixed m1-mini snapshot: the test host's
  name and load are not m1-mini's, and its load cannot be chosen.
- bench.make_wav is replaced by a no-op: it runs `say`, and the double never
  reads the WAVs.
"""

# cspell:ignore loadavg ncpu

import argparse
import json
import shutil
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import bench  # noqa: E402
import check_results  # noqa: E402
import guard  # noqa: E402

M1 = {"host": "m1-mini", "at": 1.0, "loadavg": [7.5, 6.0, 5.0], "ncpu": 10, "memory_pressure": "normal",
      "memory_free_pct": 41}
KEY = "test-key-not-a-secret"


def bench_args(tmp_path, **kw):
    a = dict(preset="gemini", repeat=2, utts=None, variants=None, exclude_variants=None, exclude_why=None,
             brain="none", gpu_talker=bench.GPU_TALKER, local_talker=bench.LOCAL_TALKER, stt=bench.GPU_STT,
             stt_model=bench.STT_MODEL, max_wait=60, idle_wait=60, load_fraction=None, host_mode="m1-mini",
             attempts=1, talker_ssh="gpu-server-002.home.arpa", keep_wav=False, export=None, stamp="20261116-gem",
             out=tmp_path / "cache", python=sys.executable, list=False, dry_run=False, summarize=False)
    a.update(kw)
    return argparse.Namespace(**a)


@pytest.fixture
def cloud_bench(tmp_path, monkeypatch):
    """bench.bench with the fake conductor, m1-mini's load fixed and no talker host reachable."""
    conductor = tmp_path / "conductor"
    conductor.mkdir()
    shutil.copy(HERE / "fake_cloud_conductor.py", conductor / "conductor.py")
    monkeypatch.setattr(bench, "CONDUCTOR", conductor)
    monkeypatch.setattr(bench, "make_wav", lambda path, text: None)
    monkeypatch.setattr(guard, "host_load", lambda: dict(M1))

    def unreachable(*a, **k):
        raise AssertionError("a cloud run read a talker host or its /health")
    monkeypatch.setattr(guard, "server_load", unreachable)
    monkeypatch.setattr(guard, "talker_health", unreachable)
    monkeypatch.setenv("GEMINI_API_KEY", KEY)
    monkeypatch.delenv("FAKE_CLOUD_CONDUCTOR", raising=False)
    return tmp_path


# --------------------------------------------------------------------------
# the preset
# --------------------------------------------------------------------------

def test_the_gemini_preset_runs_only_when_named():
    assert "gemini" not in bench.names_of(argparse.Namespace(preset="all"))
    assert "local" in bench.names_of(argparse.Namespace(preset="all"))  # the other presets stay in `all`
    assert bench.names_of(argparse.Namespace(preset="gemini")) == ["gemini"]
    assert [n for n in bench.PRESETS if bench.is_cloud_preset(n)] == ["gemini"]
    # The gpu matrix the VMP-M2 checker requires is unchanged: no gemini case in it.
    assert all(p != "gemini" for p, _, _ in check_results.required_groups())
    assert {u for _, _, u in check_results.required_groups(cloud="gemini")} == {"smalltalk", "question", "long",
                                                                                 "bargein"}


def test_a_gemini_run_asks_the_conductor_for_gemini_with_no_key_in_argv(tmp_path):
    cfg = dict(bench.BASE, **bench.PRESETS["gemini"]["variants"][""])
    argv = bench.conductor_argv(cfg, "question", tmp_path / "r.json", bench_args(tmp_path))
    assert argv[argv.index("--talker") + 1] == "gemini"
    assert "--brain" in argv and argv[argv.index("--brain") + 1] == "none"
    gpu = bench.conductor_argv(dict(bench.BASE), "question", tmp_path / "r.json", bench_args(tmp_path))
    assert gpu[gpu.index("--talker") + 1] == bench.GPU_TALKER  # the gpu path is unchanged


# --------------------------------------------------------------------------
# guard
# --------------------------------------------------------------------------

def _record(server, health, clients=None, path="gemini"):
    return ({"rc": 0, "config": dict(bench.BASE, path=path), "load_before": M1, "load_after": M1, "server_before": server, "server_after": server,
             "talker_health_before": health,
             "talker_recovery": {"oom_recoveries": 0, "replays": 0, "oom_failures": 0}},
            {"talker_clients_max": clients, "feed_lag_max": 0.03})


@pytest.mark.parametrize("threshold", [guard.EverydayThreshold(), guard.IdleThreshold(load_fraction=1.0)])
def test_both_thresholds_accept_a_cloud_run_and_only_a_well_formed_one(threshold):
    cloud = guard.cloud_talker("gemini")
    assert cloud["host"] == "generativelanguage.googleapis.com" and guard.is_cloud(cloud)
    m1 = dict(M1, host="m4") if not isinstance(threshold, guard.EverydayThreshold) else M1
    bench_rec, meta = _record(cloud, cloud)
    bench_rec.update(load_before=m1, load_after=m1)
    assert threshold.run_reasons(bench_rec, meta) == []
    assert threshold.ready_reasons(m1, cloud, cloud, cloud="gemini") == []
    # A run that declares gemini needs gemini's records: a forged one (another host, an unknown API,
    # a bare "cloud" key) or a gpu host's load is refused.
    for bad in (dict(cloud, host="example.com"), dict(cloud, cloud="openai"), {"cloud": "gemini"},
                {"host": "gpu-server-002.home.arpa", "loadavg": [1.0, 1.0, 1.0], "ncpu": 24, "gpus": []}):
        b, m = _record(bad, bad)
        b.update(load_before=m1, load_after=m1)
        reasons = threshold.run_reasons(b, m)
        assert any("cloud talker gemini: server_before is not its record" in r for r in reasons), (bad, reasons)
        assert any("cloud talker gemini: talker_health_before is not its record" in r for r in reasons), (bad, reasons)
        assert threshold.ready_reasons(m1, bad, bad, cloud="gemini"), bad
    # Cloud records in a run that declares no cloud talker count for nothing: the gpu conditions apply.
    b, m = _record(cloud, cloud, path="gpu")
    b.update(load_before=m1, load_after=m1)
    reasons = threshold.run_reasons(b, m)
    assert any("talker host load before: not recorded" in r for r in reasons), reasons
    assert any("talker client count before the run unknown" in r for r in reasons), reasons
    assert any("talker host load now: not recorded" in r for r in threshold.ready_reasons(m1, cloud, cloud))
    with pytest.raises(ValueError):
        guard.cloud_talker("ws://gpu-server-002.home.arpa:8770")


def test_a_gpu_run_without_its_talker_host_is_still_rejected():
    b, m = _record(None, {"error": "down"}, clients=1, path="gpu")
    reasons = guard.EverydayThreshold().run_reasons(b, m)
    assert any("talker host load before: not recorded" in r for r in reasons)
    assert any("talker client count before the run unknown" in r for r in reasons)


def test_waiting_for_a_cloud_talker_reads_no_talker_host(cloud_bench):
    host, server, health = bench.wait_until_idle(bench_args(cloud_bench), "gemini", guard.EverydayThreshold())
    assert host["host"] == "m1-mini" and guard.is_cloud(server) and guard.is_cloud(health)


# --------------------------------------------------------------------------
# the bench end to end (the fake conductor)
# --------------------------------------------------------------------------

def _readme(tmp_path, md):
    readme = tmp_path / "README.md"
    readme.write_text(f"See [results/{md.name}](results/{md.name}).\n\n| Step |\n| true end → VAD pause |\n")
    return readme


def test_a_gemini_bench_exports_what_the_cloud_checker_passes(cloud_bench, capsys):
    stem = cloud_bench / "results" / "2026-11-16-m1-mini-gemini-live"
    args = bench_args(cloud_bench, export=str(stem))
    assert bench.bench(args, ["gemini"]) == 0
    runs = sorted((args.out / "runs").glob("*.json"))
    assert len(runs) == 8  # 4 utterances × 2 repeats, no rejected attempt
    for path in runs:
        data = json.loads(path.read_text())
        seen = data["meta"]["fake_seen"]
        assert seen["key_in_env"] and seen["argv"][seen["argv"].index("--talker") + 1] == "gemini"
        assert not any(KEY in a for a in seen["argv"])
        assert guard.is_cloud(data["bench"]["server_before"]) and guard.is_cloud(data["bench"]["server_after"])
        assert KEY not in path.read_text() and KEY not in path.with_suffix(".log").read_text()
    js = stem.with_suffix(".json")
    readme = _readme(cloud_bench, stem.with_suffix(".md"))
    assert check_results.check(js, 2, readme, host_mode="m1-mini", cloud="gemini") == []
    capsys.readouterr()
    assert check_results.main([str(js), "--repeat", "2", "--readme", str(readme), "--host-mode", "m1-mini",
                               "--cloud", "gemini"]) == 0
    out = capsys.readouterr().out
    assert "ok: 8 accepted runs (4 cases × 2)" in out and "commit sent → committed" in out
    doc = json.loads(js.read_text())
    assert doc["talker_host"] == "generativelanguage.googleapis.com"
    assert {r["talker"] for r in doc["runs"]} == {"gemini:gemini-live-fake"}
    bd = doc["breakdown"]["gemini/base/question"]
    assert bd["steps"]["commit sent → committed"] is None and bd["end_to_audible_median"] == 1.1
    md = js.with_suffix(".md").read_text()
    assert "cloud talker gemini (gemini:gemini-live-fake; no /health, no talker host): 8 runs" in md
    assert guard.EVERYDAY_LABEL in " ".join(md.split())
    assert "Cloud talker (gemini): the talker-host, GPU and client conditions above do not apply" in md
    assert KEY not in js.read_text() and KEY not in md
    # The gpu checker does not take it: its matrix is the gpu presets'.
    assert any("not a required gpu preset" in p for p in check_results.check(js, 2, readme, host_mode="m1-mini"))


@pytest.mark.parametrize("what,fn,want", [
    ("a gpu talker host recorded", lambda d: d["runs"][0].update(server_before={"host": "gpu-server-002"}),
     "server_before is not the gemini cloud talker's record"),
    ("a talker /health recorded", lambda d: d["runs"][1].update(talker_health_before={"clients": 0}),
     "talker_health_before is not the gemini cloud talker's record"),
    ("a measured step dropped", lambda d: d["breakdown"]["gemini/base/long"]["steps"].update(
        {"true end → VAD pause": None}), "step 'true end → VAD pause' is None"),
    ("an unmeasured step invented", lambda d: d["breakdown"]["gemini/base/long"]["steps"].update(
        {"commit sent → committed": 0.01}), "step 'commit sent → committed' is 0.01, but no run has it"),
    ("a run left out", lambda d: d["runs"].pop(0), "no run"),
    ("a failed run kept", lambda d: d["runs"][2].update(rc=1), "conductor exit 1"),
])
def test_the_cloud_checker_rejects(cloud_bench, what, fn, want):
    stem = cloud_bench / "results" / "gem"
    assert bench.bench(bench_args(cloud_bench, export=str(stem)), ["gemini"]) == 0
    js = stem.with_suffix(".json")
    readme = _readme(cloud_bench, stem.with_suffix(".md"))
    doc = json.loads(js.read_text())
    fn(doc)
    js.write_text(json.dumps(doc))
    problems = check_results.check(js, 2, readme, host_mode="m1-mini", cloud="gemini")
    assert any(want in p for p in problems), (what, problems)


def test_the_cloud_checker_misses_a_step_gemini_has(cloud_bench, monkeypatch):
    monkeypatch.setenv("FAKE_CLOUD_CONDUCTOR", "no-created")
    stem = cloud_bench / "results" / "gem"
    assert bench.bench(bench_args(cloud_bench, repeat=1, export=str(stem)), ["gemini"]) == 0
    problems = check_results.check(stem.with_suffix(".json"), 1, _readme(cloud_bench, stem.with_suffix(".md")),
                                   host_mode="m1-mini", cloud="gemini")
    assert any("step 'response.created → first audible audio received' missing from every run" in p
               for p in problems), problems


def test_the_cloud_checker_takes_no_baseline(capsys, tmp_path):
    with pytest.raises(SystemExit):
        check_results.main([str(tmp_path / "x.json"), "--cloud", "gemini", "--baseline", str(tmp_path / "y.json")])
    assert "--cloud cannot be combined with --baseline" in capsys.readouterr().err


def test_the_gemini_preset_needs_the_key(cloud_bench, monkeypatch):
    monkeypatch.delenv("GEMINI_API_KEY")
    with pytest.raises(SystemExit, match="with-gemini-key"):
        bench.bench(bench_args(cloud_bench), ["gemini"])
    assert not (cloud_bench / "cache" / "runs").exists()  # nothing ran


def test_a_quota_refusal_stops_the_bench_after_one_run(cloud_bench, monkeypatch, capsys):
    monkeypatch.setenv("FAKE_CLOUD_CONDUCTOR", "quota")
    args = bench_args(cloud_bench, attempts=3)
    assert bench.bench(args, ["gemini"]) == 3
    out = capsys.readouterr().out
    assert "BLOCKED: the cloud talker gemini refused for quota or rate" in out and "RESOURCE_EXHAUSTED" in out
    attempts = list((args.out / "runs" / "rejected").glob("*.json"))
    assert len(attempts) == 1  # neither another attempt nor the next case
    assert not list((args.out / "runs").glob("*.json"))


def test_cloud_refusal_reads_only_talker_failures():
    assert bench.cloud_refusal("x\n  talker error: connection: received 1011 quota exceeded\n").startswith(
        "talker error")
    assert bench.cloud_refusal("talker gemini:m: Gemini Live closed: HTTP 429") is not None
    # A reply that talks about quotas, or a talker failure of another kind, is not a refusal.
    assert bench.cloud_refusal("talker said: 'your quota of jokes is 429 per day'") is None
    assert bench.cloud_refusal("talker error: connection: received 1006 (abnormal closure)") is None


# --------------------------------------------------------------------------
# the gpu checks are not weakened (the VMP-M8 review, 2026-11-16)
# --------------------------------------------------------------------------

GPU_EXPORT = HERE.parent / "results" / "2026-11-02-m4-gpu-server-002.json"


def _gpu_doc():
    """The real VMP-M2 m4 export (every gpu run accepted under guard.IdleThreshold)."""
    return json.loads(GPU_EXPORT.read_text())


def _thresholded(run):
    return {k: run.get(k) for k in ("rc", "config", "load_before", "load_after", "server_before", "server_after",
                                    "talker_health_before", "talker_recovery")}, \
        {"talker_clients_max": run.get("talker_clients_max"), "feed_lag_max": run.get("feed_lag_max")}


def test_a_cloud_record_in_a_gpu_run_does_not_hide_its_overlap():
    """The review's case: a gpu run with 3 talker clients and a cloud health record (and talker host) swapped
    in still fails the client check, because the run declares no cloud talker."""
    doc = _gpu_doc()
    run = doc["runs"][0]
    assert run["config"]["path"] == "gpu" and guard.IdleThreshold().run_reasons(*_thresholded(run)) == []
    cloud = guard.cloud_talker("gemini")
    run.update(talker_clients_max=3, talker_health_before=cloud)
    reasons = guard.IdleThreshold().run_reasons(*_thresholded(run))
    assert "talker had 3 clients during the run (benches overlapped)" in reasons, reasons
    run.update(server_before=cloud, server_after=cloud)
    reasons = guard.IdleThreshold().run_reasons(*_thresholded(run))
    assert "talker had 3 clients during the run (benches overlapped)" in reasons, reasons
    assert any(r.startswith("talker host load before: not recorded") for r in reasons), reasons


def test_the_gpu_checker_rejects_a_run_with_a_cloud_record(tmp_path):
    """check_results.py without --cloud: a cloud record in a gpu export is a problem by itself."""
    doc = _gpu_doc()
    assert check_results.check_runs(doc, 5) == []  # the real export passes as it is
    doc["runs"][0]["talker_health_before"] = guard.cloud_talker("gemini")
    problems = check_results.check_runs(doc, 5)
    name = doc["runs"][0]["name"]
    assert f"{name}: carries a cloud talker record; only --cloud checks cloud runs" in problems, problems
