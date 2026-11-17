# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The bench's local talker path (the operator's Q-local decision of
2026-11-17, by Zahary Karadjov: measure the local talker on m1-mini, 3
utterances × 3 runs): `bench.py --preset local` and `check_results.py
--local`.

- The local preset has three utterances, each one the gpu matrix has too, so
  the local figures compare like with like; the gpu matrix the VMP-M2
  checker requires is unchanged (no local case in it).
- A local bench's export names the local talker on the conductor host and
  the STT host apart (the host its runs record as the talker host's is the
  STT host, --stt), and passes `check_results.py --local`; a session that
  has gpu runs too keeps the gpu title and talker host.
- `--local` keeps every check: a run left out, a failed run, a second talker
  client or a load record missing fail it; the gpu checker does not take a
  local export, nor `--local` a gpu one.

Doubles, and why each is justified:
- fake_local_conductor.py replaces conductor.py: the real one needs the
  LFM2.5-Audio talker running on this host (a 1.5 GB MLX model, Apple
  silicon only) and gpu-server-002's STT, and answers nondeterministically.
  The double takes the bench's real arguments and writes a report of the
  shape a local run writes, so the real bench.run_one, bench.export and
  check_results read real files. The live run on m1-mini is the measurement.
- guard.host_load is replaced by a fixed m1-mini snapshot, guard.server_load
  by a fixed gpu-server-002 snapshot and guard.talker_health by a fixed
  /health document: the test host is not m1-mini, cannot reach
  gpu-server-002, and runs no talker.
- bench.probe_prefill is replaced by the local talker's echo ("commit": it
  prefills nothing before the commit, ../talker/README.md): the real probe
  opens a WebSocket to a running talker.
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

M1 = {"host": "m1-mini", "at": 1.0, "loadavg": [7.5, 6.0, 5.0], "ncpu": 10, "memory_pressure": "warning",
      "memory_free_pct": 41, "swap_used_mb": 10000.0}
GPU_HOST = {"host": "gpu-server-002.home.arpa", "at": 1.0, "loadavg": [12.0, 11.0, 10.0], "ncpu": 24,
            "gpus": [{"index": 0, "util_pct": 0, "mem_used_mib": 20000, "mem_total_mib": 24576},
                     {"index": 1, "util_pct": 0, "mem_used_mib": 3000, "mem_total_mib": 24576}],
            "compute_apps": 2}
HEALTH = {"status": "ok", "model": "LFM2.5-Audio-1.5B-8bit", "clients": 0}


def bench_args(tmp_path, **kw):
    a = dict(preset="local", repeat=3, utts=None, variants=None, exclude_variants=None, exclude_why=None,
             brain="none", gpu_talker=bench.GPU_TALKER, local_talker=bench.LOCAL_TALKER, stt=bench.GPU_STT,
             stt_model=bench.STT_MODEL, max_wait=60, idle_wait=60, load_fraction=None, host_mode="m1-mini",
             attempts=1, talker_ssh="gpu-server-002.home.arpa", keep_wav=False, export=None, stamp="20261117-local",
             out=tmp_path / "cache", python=sys.executable, list=False, dry_run=False, summarize=False)
    a.update(kw)
    return argparse.Namespace(**a)


@pytest.fixture
def local_bench(tmp_path, monkeypatch):
    """bench.bench with the fake conductor and fixed host, STT-host and talker records."""
    conductor = tmp_path / "conductor"
    conductor.mkdir()
    shutil.copy(HERE / "fake_local_conductor.py", conductor / "conductor.py")
    monkeypatch.setattr(bench, "CONDUCTOR", conductor)
    monkeypatch.setattr(bench, "make_wav", lambda path, text: None)
    monkeypatch.setattr(bench, "probe_prefill", lambda python, talker, mode: {"x_prefill": "commit"})
    monkeypatch.setattr(guard, "host_load", lambda: dict(M1))
    monkeypatch.setattr(guard, "server_load", lambda host, timeout=20: dict(GPU_HOST, host=host))
    monkeypatch.setattr(guard, "talker_health", lambda url, timeout=5: dict(HEALTH))
    return tmp_path


def _readme(tmp_path, md):
    readme = tmp_path / "README.md"
    readme.write_text(f"See [results/{md.name}](results/{md.name}).\n\n| Step |\n| true end → VAD pause |\n")
    return readme


def _export(local_bench, **kw):
    stem = local_bench / "results" / "2026-11-17-m1-mini-local"
    assert bench.bench(bench_args(local_bench, export=str(stem), **kw), ["local"]) == 0
    js = stem.with_suffix(".json")
    return js, _readme(local_bench, stem.with_suffix(".md"))


def test_the_local_preset_has_three_utterances_the_gpu_matrix_has():
    utts = bench.PRESETS["local"]["utts"]
    assert utts == ["smalltalk", "question", "long"]
    gpu_utts = {u for _, _, u in check_results.required_groups()}
    assert set(utts) <= gpu_utts
    # The gpu matrix the VMP-M2 checker requires is unchanged: no local case in it.
    assert all(p != "local" for p, _, _ in check_results.required_groups())
    assert check_results.required_groups(local=True) == [("local", "", u) for u in utts]
    with pytest.raises(ValueError):
        check_results.required_groups(cloud="gemini", local=True)


def test_a_local_run_asks_the_conductor_for_the_local_talker(tmp_path):
    cfg = dict(bench.BASE, **bench.PRESETS["local"]["variants"][""])
    argv = bench.conductor_argv(cfg, "long", tmp_path / "r.json", bench_args(tmp_path))
    assert argv[argv.index("--talker") + 1] == bench.LOCAL_TALKER
    assert argv[argv.index("--stt") + 1] == bench.GPU_STT
    assert argv[argv.index("--brain") + 1] == "none"


def test_a_local_bench_exports_what_the_local_checker_passes(local_bench, capsys):
    js, readme = _export(local_bench)
    doc = json.loads(js.read_text())
    assert len(doc["runs"]) == 9 and not doc["rejected"]
    assert doc["talker_path"] == "local"
    assert doc["conductor_host"] == doc["talker_host"] == "m1-mini"
    assert doc["stt_host"] == "gpu-server-002.home.arpa"
    assert {r["talker"] for r in doc["runs"]} == {bench.LOCAL_TALKER}
    md = js.with_suffix(".md").read_text()
    assert md.startswith("# Latency bench: m1-mini conductor, local talker on m1-mini, STT on "
                         "gpu-server-002.home.arpa\n")
    assert "Local talker: the talker runs on the conductor host (m1-mini)" in md
    assert guard.EVERYDAY_LABEL in " ".join(md.split())
    assert check_results.check(js, 3, readme, host_mode="m1-mini", local=True) == []
    capsys.readouterr()
    assert check_results.main([str(js), "--repeat", "3", "--readme", str(readme), "--host-mode", "m1-mini",
                               "--local"]) == 0
    assert "ok: 9 accepted runs (3 cases × 3)" in capsys.readouterr().out
    # The gpu checker does not take it: its matrix is the gpu presets'.
    assert any("not a required gpu preset" in p for p in check_results.check(js, 3, readme, host_mode="m1-mini"))


def test_a_gpu_export_keeps_its_title_and_talker_host(local_bench, monkeypatch):
    stem = local_bench / "results" / "gpu"
    args = bench_args(local_bench, preset="vad", repeat=1, utts="question", variants="vad0.2-smart",
                      export=str(stem))
    assert bench.bench(args, ["vad"]) == 0
    doc = json.loads(stem.with_suffix(".json").read_text())
    assert doc["talker_host"] == "gpu-server-002.home.arpa" and "talker_path" not in doc
    assert stem.with_suffix(".md").read_text().startswith(
        "# Latency bench: m1-mini conductor, gpu-server-002.home.arpa talker\n")
    # ... and --local does not take a gpu export.
    problems = check_results.check(stem.with_suffix(".json"), 1, _readme(local_bench, stem.with_suffix(".md")),
                                   host_mode="m1-mini", local=True)
    assert any("not a required local preset" in p for p in problems), problems


def test_a_session_with_gpu_runs_too_is_not_labelled_local(local_bench):
    # Only a session whose every accepted run is on the local path names the
    # local talker: a mixed one has gpu runs, whose talker host is the gpu
    # host, so it keeps the gpu title and talker host.
    stem = local_bench / "results" / "mixed"
    args = bench_args(local_bench, repeat=1, utts="question", variants=",vad0.2-smart", export=str(stem))
    assert bench.bench(args, ["local", "vad"]) == 0
    doc = json.loads(stem.with_suffix(".json").read_text())
    assert {r["talker"] for r in doc["runs"]} == {bench.LOCAL_TALKER, bench.GPU_TALKER}
    assert doc["talker_host"] == "gpu-server-002.home.arpa" and "talker_path" not in doc
    assert stem.with_suffix(".md").read_text().startswith(
        "# Latency bench: m1-mini conductor, gpu-server-002.home.arpa talker\n")


@pytest.mark.parametrize("what,fn,want", [
    ("a run left out", lambda d: d["runs"].pop(0), "no run"),
    ("a failed run kept", lambda d: d["runs"][2].update(rc=1), "conductor exit 1"),
    ("a second talker client", lambda d: d["runs"][3].update(talker_clients_max=2),
     "talker had 2 clients during the run"),
    ("the STT host's load dropped", lambda d: d["runs"][4].update(server_after=None),
     "talker host server_after missing or incomplete"),
    ("m1-mini's load dropped", lambda d: d["runs"][5].update(load_before=None),
     "conductor host load_before missing or incomplete"),
    ("a step edited", lambda d: d["breakdown"]["local/base/long"]["steps"].update({"true end → VAD pause": 0.5}),
     "step 'true end → VAD pause' is 0.5"),
])
def test_the_local_checker_rejects(local_bench, what, fn, want):
    js, readme = _export(local_bench)
    doc = json.loads(js.read_text())
    fn(doc)
    js.write_text(json.dumps(doc))
    problems = check_results.check(js, 3, readme, host_mode="m1-mini", local=True)
    assert any(want in p for p in problems), (what, problems)


def test_local_takes_no_cloud_or_baseline(tmp_path, capsys):
    js = tmp_path / "x.json"
    js.write_text("{}")
    for extra in (["--cloud", "gemini"], ["--baseline", str(js)]):
        with pytest.raises(SystemExit):
            check_results.main([str(js), "--local", *extra])
    assert "--local cannot be combined" in capsys.readouterr().err
