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
