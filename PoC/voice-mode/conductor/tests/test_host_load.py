# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The hosts' load samples during a call (host_load.py).

Double, and why: the remote command runs through an injected `run` (the
test's scripted output or failure), because what is tested is parsing and
that a failed host is recorded and does not stop the others; no test may
ssh to a fleet host. The ssh command line itself is checked as data: its
own connection (ControlPath=none), non-interactive, short.
"""

import asyncio

import host_load


def test_the_remote_sample_is_parsed():
    out = host_load.parse_remote("0.52 0.61 0.70 1/400 12345\n0, 87, 20100, 24576\n1, 3, 500, 24576\n")
    assert out == {"load1": 0.52, "load5": 0.61, "load15": 0.70,
                   "gpus": [{"index": 0, "util": 87.0, "mem_used": 20100.0, "mem_total": 24576.0},
                            {"index": 1, "util": 3.0, "mem_used": 500.0, "mem_total": 24576.0}]}


def test_the_ssh_connection_is_its_own_and_non_interactive():
    assert ("-o", "ControlPath=none") == host_load.SSH[1:3]
    assert "BatchMode=yes" in host_load.SSH and "ConnectTimeout=3" in host_load.SSH


async def test_a_failed_host_is_recorded_and_the_others_still_sampled():
    samples = []

    async def run(host):
        if host == "down":
            raise RuntimeError("ssh exit 255: unreachable")
        return "1.00 2.00 3.00 1/1 1\n"

    sampler = host_load.HostSampler(["gpu-a", "down"], sink=samples.append, run=run, local_name="here",
                                    clock=lambda: 42.0)
    await sampler.sample_once()
    assert [s["host"] for s in samples] == ["here", "gpu-a", "down"]
    assert samples[1]["load1"] == 1.0 and samples[1]["t"] == 42.0
    assert samples[2]["error"].startswith("RuntimeError: ssh exit 255")


async def test_it_samples_at_start_and_then_every_period():
    samples = []

    async def run(host):
        return "0.1 0.1 0.1 1/1 1\n"

    sampler = host_load.HostSampler(["gpu-a"], every=0.05, sink=samples.append, run=run, local_name="here")
    sampler.start()
    await asyncio.sleep(0.12)
    sampler.stop()
    assert 4 <= len(samples) <= 8  # 2 hosts at 0, 0.05, 0.10 (and perhaps 0.15)


async def test_http_probes_record_the_gpu_services_state_without_ssh():
    # Window 3a: m1-mini has no ssh key for the GPU servers; the services'
    # own status endpoints are read instead (the talker's /health, llama.cpp's /slots).
    from aiohttp import web
    from aiohttp.test_utils import TestServer

    async def health(_):
        return web.json_response({"status": "ok", "clients": 1, "settings": {"x": 1},
                                  "gpu_memory": {"allocated": 21.9e9, "reserved": 24.3e9}})

    async def slots(_):
        return web.json_response([{"id": 0, "is_processing": True, "params": {"seed": 1}},
                                  {"id": 1, "is_processing": False}])

    app = web.Application()
    app.router.add_get("/health", health)
    app.router.add_get("/slots", slots)
    server = TestServer(app)
    await server.start_server()
    samples = []
    try:
        sampler = host_load.HostSampler([], sink=samples.append, local_name="here",
                                        http={"talker": str(server.make_url("/health")),
                                              "llm": str(server.make_url("/slots")),
                                              "down": "http://127.0.0.1:9/health"})
        await sampler.sample_once()
    finally:
        await server.close()
    by = {s["host"]: s for s in samples}
    assert by["talker"]["clients"] == 1 and by["talker"]["gpu_memory"]["allocated"] == 21.9e9
    assert "settings" not in by["talker"]
    assert by["llm"]["slots_busy"] == 1 and by["llm"]["slots"] == 2
    assert "error" in by["down"]
