# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The latency bench's overlap guard and idle threshold (../guard.py).

Two benches must never measure at the same time: on one host the bench lock
refuses the second one, and across hosts the talker reports its clients so
that a run that shared the talker is rejected.

Doubles, and why each is justified:
- The talker server (../../talker/server.py) runs for real, in-process on
  127.0.0.1, with a stub in place of the model (`StubBackend`). The model is
  MiniCPM-o 4.5 on a 24 GB CUDA GPU (or LFM2.5-Audio under MLX), neither of
  which a unit test can load; and what is under test (the client registry,
  `session.x_clients`, `x.talker.clients`, `GET /health`) never calls the
  model: connecting, `session.update` and disconnecting do not touch it. The
  client side is the conductor's real RealtimeTalker and a raw WebSocket.
- Nothing else is a double: the bench lock is exercised across real
  processes (a real bench.py refusing to start, and a holder killed with
  SIGKILL), and host_load() reads this host's real sysctl and
  memory_pressure.
"""

# cspell:ignore loadavg ncpu

import argparse
import asyncio
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest
import websockets

HERE = Path(__file__).resolve().parent
LATENCY = HERE.parent
VOICE = LATENCY.parent
for d in (LATENCY, VOICE / "talker", VOICE / "conductor"):
    sys.path.insert(0, str(d))

import guard  # noqa: E402
import server as talker_server  # noqa: E402
import test_client as talker_bench  # noqa: E402  (talker/test_client.py: its --bench mode)
from talkers import RealtimeTalker  # noqa: E402

# --------------------------------------------------------------------------
# one bench per host
# --------------------------------------------------------------------------

HOLD = """
import sys, time
sys.path.insert(0, sys.argv[1])
import guard
guard.BenchLock(sys.argv[2], ["holder"]).acquire()
print("held", flush=True)
time.sleep(600)
"""


def test_a_second_bench_on_the_host_refuses_to_start(tmp_path):
    """bench.py itself exits 2 and names the holder while another bench holds the lock."""
    lock = guard.BenchLock(tmp_path / "bench.lock", ["first bench"]).acquire()
    try:
        env = dict(os.environ, LATENCY_CACHE=str(tmp_path))
        r = subprocess.run([sys.executable, str(LATENCY / "bench.py"), "--preset", "vad", "--repeat", "1",
                            "--out", str(tmp_path / "results")], capture_output=True, text=True, env=env,
                           timeout=60)
    finally:
        lock.release()
    assert r.returncode == 2, (r.stdout, r.stderr)
    assert "another latency bench is running on this host" in r.stderr
    assert f'"pid": {os.getpid()}' in r.stderr and "first bench" in r.stderr
    # it refused before doing anything: no utterances generated, no runs
    assert not (tmp_path / "utts").exists() and not (tmp_path / "results").exists()


def test_the_lock_is_exclusive_across_processes_and_dies_with_its_holder(tmp_path):
    path = tmp_path / "bench.lock"
    holder = subprocess.Popen([sys.executable, "-c", HOLD, str(LATENCY), str(path)], stdout=subprocess.PIPE,
                              text=True)
    try:
        assert holder.stdout.readline().strip() == "held"
        with pytest.raises(guard.BenchBusy, match=f'"pid": {holder.pid}'):
            guard.BenchLock(path).acquire()
    finally:
        holder.send_signal(signal.SIGKILL)  # no cleanup code runs: the kernel must release the flock
        holder.wait()
    with guard.BenchLock(path, ["after"]) as lock:
        assert lock.holder()["argv"] == ["after"]
        with pytest.raises(guard.BenchBusy):  # and it is exclusive within one process too
            guard.BenchLock(path).acquire()


# --------------------------------------------------------------------------
# one client per talker
# --------------------------------------------------------------------------


class StubBackend:
    """Stands in for the model; see the header. Connection bookkeeping must not call it."""

    name = "stub"

    def __getattr__(self, attr):
        raise AssertionError(f"the model was used ({attr}) by connection bookkeeping")


@pytest.fixture
async def talker(monkeypatch):
    monkeypatch.setattr(talker_server, "load_backend", lambda args: StubBackend())
    t = talker_server.Talker(argparse.Namespace())
    async with talker_server.talker_server(t, "127.0.0.1", 0, "incremental") as srv:
        port = srv.sockets[0].getsockname()[1]
        yield f"ws://127.0.0.1:{port}/v1/realtime"


async def health(url):
    return await asyncio.to_thread(guard.talker_health, url)


async def until(cond, what, timeout=10):
    """Wait for `cond()` (a plain or async callable). The timeout only turns a
    guard that never gets there into a failure instead of a hang."""
    end = time.monotonic() + timeout
    while True:
        ok = cond()
        if asyncio.iscoroutine(ok):
            ok = await ok
        if ok:
            return
        if time.monotonic() > end:
            raise AssertionError(f"timed out waiting for {what}")
        await asyncio.sleep(0.01)


async def clients_are(url, n):
    # The server runs on this event loop: ask it from a thread, never inline.
    return (await health(url)).get("clients") == n


async def test_the_talker_reports_its_clients_and_an_overlapped_run_is_rejected(talker):
    threshold = guard.IdleThreshold()
    h = await health(talker)
    assert {k: h[k] for k in ("status", "model", "clients")} == {"status": "ok", "model": "stub", "clients": 0}
    # ... and which deploy it is, read without touching the model (the stub raises if it is used):
    # its start time, its sources and the settings it runs with (a stub backend has none of its own).
    assert h["started"].endswith("Z") and set(h["sources"]) >= {"server.py", "onset.py"}
    assert h["settings"] == {"trim": talker_server.TrimSettings().as_dict()}

    conductor = RealtimeTalker(talker, instructions="bench")
    await conductor.connect()
    try:
        assert conductor.session["x_clients"] == 1
        assert conductor.clients_max == 1
        assert (await health(talker))["clients"] == 1
        # a run that had the talker to itself counts
        assert threshold.talker_reasons({"clients": 0}, conductor.clients_max) == []

        # another client (a second bench, test_client.py --bench, ...) connects mid-run
        async with websockets.connect(talker) as other:
            created = json.loads(await other.recv())
            assert created["type"] == "session.created" and created["session"]["x_clients"] == 2
            await until(lambda: conductor.clients_max == 2, "the conductor to hear of the second client")
            assert (await health(talker))["clients"] == 2
        await until(lambda: clients_are(talker, 1), "the second client to be gone")
    finally:
        await conductor.close()
    await until(lambda: clients_are(talker, 0), "the conductor to be gone")

    # The overlap is remembered for the whole run and rejects it.
    reasons = threshold.talker_reasons({"clients": 0}, conductor.clients_max)
    assert reasons == ["talker had 2 clients during the run (benches overlapped)"]
    # So does a client already connected when the run was about to start.
    assert threshold.ready_reasons(_idle_host(), _idle_server(), {"clients": 1}) == [
        "talker has 1 client(s) connected"]
    # And a talker that cannot report its clients (an older server) never gives a clean run.
    assert "talker did not report its client count during the run" in threshold.talker_reasons({"clients": 0}, None)


async def test_health_is_plain_http_and_opens_no_session(talker):
    """The bench's pre-run check must not be a WebSocket client of the talker itself."""
    for _ in range(3):
        assert (await health(talker))["clients"] == 0
    conductor = RealtimeTalker(talker, instructions="bench")
    await conductor.connect()
    try:
        assert conductor.clients_max == 1  # the three health checks were not clients
    finally:
        await conductor.close()


async def test_the_talker_prefill_bench_refuses_a_shared_talker(talker):
    """talker/test_client.py --bench (the client that overlapped the 2026-11-02 runs) is a bench too."""
    async with websockets.connect(talker) as other:
        await other.recv()
        args = argparse.Namespace(url=talker, out_dir="/nonexistent/never-created", bench=1)
        with pytest.raises(SystemExit) as exit_:
            await talker_bench.bench(args)
        assert exit_.value.code == 2  # before it generated a single utterance
    assert await asyncio.to_thread(talker_bench.talker_clients, talker) == 0


def test_health_of_a_talker_without_the_endpoint_is_up_but_unknown():
    # Port 9 (discard) on localhost: nothing listens there on a workstation.
    assert "clients" not in guard.talker_health("ws://127.0.0.1:9/v1/realtime", timeout=2)
    assert guard.health_url("ws://gpu-server-002.home.arpa:8770/v1/realtime") == \
        "http://gpu-server-002.home.arpa:8770/health"


# --------------------------------------------------------------------------
# idle threshold
# --------------------------------------------------------------------------


def _idle_host(load=1.0):
    return {"host": "m4", "loadavg": [load, 1.0, 1.0], "ncpu": 16, "memory_pressure": "normal"}


def _idle_server(load=2.0, util=0):
    return {"host": "gpu", "loadavg": [load, 1.0, 1.0], "ncpu": 24,
            "gpus": [{"index": 0, "util_pct": util, "mem_used_mib": 1, "mem_total_mib": 2},
                     {"index": 1, "util_pct": 0, "mem_used_mib": 1, "mem_total_mib": 2}]}


def _bench(**over):
    b = {"rc": 0, "load_before": _idle_host(), "load_after": _idle_host(), "server_before": _idle_server(),
         "server_after": _idle_server(util=90), "talker_health_before": {"clients": 0},
         "talker_recovery": {"oom_recoveries": 0, "replays": 0, "oom_failures": 0}}
    b.update(over)
    return b


GOOD_META = {"talker_clients_max": 1, "feed_lag_max": 0.02}


def test_a_run_on_idle_hosts_counts():
    # GPU busy *after* the run is the talker's own work, not a reason
    assert guard.IdleThreshold().run_reasons(_bench(), GOOD_META) == []


@pytest.mark.parametrize("over, meta, reason", [
    ({"load_before": _idle_host(4.01)}, GOOD_META, "conductor host load before 4.01 > 4.00"),
    ({"load_after": _idle_host(9.0)}, GOOD_META, "conductor host load after 9.00 > 4.00"),
    ({"load_before": dict(_idle_host(), memory_pressure="warning")}, GOOD_META,
     "conductor host memory pressure before warning"),
    ({"load_after": None}, GOOD_META, "m4 load after: not recorded"),
    ({"server_before": _idle_server(util=40)}, GOOD_META, "talker host GPU busy before: GPU 0 40%"),
    ({"server_after": _idle_server(load=30.0)}, GOOD_META, "talker host load after 30.00 > 24.00"),
    ({"server_before": {"host": "gpu", "error": "ssh: timeout"}}, GOOD_META,
     "talker host load before: not recorded (ssh: timeout)"),
    ({"talker_health_before": {"clients": 2}}, GOOD_META, "talker had 2 other client(s) before the run"),
    ({}, {"talker_clients_max": 1, "feed_lag_max": 0.3}, "conductor feed lag 0.300 s > 0.1 s"),
    ({"rc": 1}, GOOD_META, "conductor exit 1"),
])
def test_a_run_outside_the_threshold_is_rejected(over, meta, reason):
    assert guard.IdleThreshold().run_reasons(_bench(**over), meta) == [reason]


def test_a_run_on_a_talker_recovering_from_an_earlier_oom_is_rejected():
    """The 2026-11-02 baseline: after an 8000-token run exhausted the talker's
    GPU memory, later runs found it short of memory, recovered and replayed
    (up to ~0.5 s on their medians)."""
    t = guard.IdleThreshold()
    contaminated = {"oom_recoveries": 1, "replays": 1, "oom_failures": 0}
    assert t.run_reasons(_bench(talker_recovery=contaminated), GOOD_META) == [
        "talker recovered from an earlier run's GPU out-of-memory during the run (1 OOM recoveries, 1 replays)"]
    # a recovery alone (no conversation to replay yet) is just as late
    assert t.recovery_reasons({"oom_recoveries": 1, "replays": 0, "oom_failures": 0})
    # a replay without an OOM (a rebuilt conversation) costs the same time
    assert t.recovery_reasons({"oom_recoveries": 0, "replays": 1, "oom_failures": 0})
    # the run whose own reply ran out of memory is the measurement (the finding)
    assert t.recovery_reasons({"oom_recoveries": 3, "replays": 0, "oom_failures": 1}) == []
    assert t.recovery_reasons({"oom_recoveries": 0, "replays": 0, "oom_failures": 0}) == []
    # a run recorded without the counts never counts
    assert t.recovery_reasons(None) == ["talker recovery not recorded"]
    assert t.recovery_reasons({"oom_recoveries": 1}) == ["talker recovery not recorded"]


def test_talker_recovery_reads_the_whole_event_log():
    oom = "CUDA out of memory. Tried to allocate 214.00 MiB. GPU 0 has a total capacity of 23.56 GiB"
    report = {"events": [
        {"stage": "talker_timing", "timing": "context_prefill", "secs": 0.13, "turn": 1},
        {"stage": "talker_timing", "timing": "oom_recovery", "secs": 0.0, "turn": 1},
        {"stage": "talker_timing", "timing": "replay", "secs": 0.99, "turn": 2},
        {"stage": "talker_timing", "timing": "oom_recovery", "secs": 0.0},  # outside any turn
        {"stage": "talker_response_failed", "details": {"error": {"message": oom}}},
        {"stage": "talker_response_failed", "details": {"error": {"message": "something else"}}},
        {"stage": "talker_response_failed", "details": None},
    ]}
    assert guard.talker_recovery(report) == {"oom_recoveries": 2, "replays": 1, "oom_failures": 1}
    assert guard.talker_recovery({}) == {"oom_recoveries": 0, "replays": 0, "oom_failures": 0}


def test_host_load_reads_this_host():
    snap = guard.host_load()
    assert len(snap["loadavg"]) == 3 and snap["ncpu"] == os.cpu_count()
    if sys.platform == "darwin":
        assert snap["memory_pressure"] in guard.MEMORY_PRESSURE.values()
        assert 0 <= snap["memory_free_pct"] <= 100


def test_server_probe_parses_nvidia_smi():
    out = "21.0 24.0 22.5 3/900 1\n24\n0, 0, 23079, 24576\n1, 12, 3644, 24576\napps\nGPU-a, 11, 22000\nGPU-b, 12, 3000\n"
    snap = guard.parse_server_probe("gpu-server-002", out)
    assert snap["loadavg"] == [21.0, 24.0, 22.5] and snap["ncpu"] == 24 and snap["compute_apps"] == 2
    assert [g["util_pct"] for g in snap["gpus"]] == [0, 12]
