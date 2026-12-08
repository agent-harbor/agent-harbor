# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The hosts' load during a staged call (the operator's request of
2026-11-26, item 3: "a lightweight load sample of m1-mini, gpu-server-001
and gpu-server-002 at call start and every N seconds").

The call server's own host is sampled in process (os.getloadavg). Each
other host is sampled read-only over ssh: `cat /proc/loadavg` and, where
there is one, the GPUs' utilisation and memory from nvidia-smi. The ssh
connection is the sampler's own (-o ControlPath=none: it never attaches to
or ends a shared connection), non-interactive (BatchMode) and short
(ConnectTimeout 3, the whole sample within 8 s). Nothing is started,
stopped or written on a sampled host.

Where no ssh login exists (m1-mini has none for the GPU servers, window 3a),
a service's own status endpoint is read over HTTP instead (`http`): the
talker's /health (its clients and GPU memory) or llama.cpp's /slots (how
many slots are busy).

A failed sample is kept as an error, never raised: the call goes on.
"""

from __future__ import annotations

import asyncio
import os
import socket
import time

REMOTE = ("cat /proc/loadavg; command -v nvidia-smi >/dev/null && nvidia-smi "
          "--query-gpu=index,utilization.gpu,memory.used,memory.total --format=csv,noheader,nounits || true")
SSH = ("ssh", "-o", "ControlPath=none", "-o", "BatchMode=yes", "-o", "ConnectTimeout=3")
SAMPLE_TIMEOUT = 8.0


def parse_status(data) -> dict:
    """The few fields kept from a service's status JSON: a llama.cpp /slots list as
    its busy and total slots; else the top-level numbers and strings, and gpu_memory."""
    if isinstance(data, list):
        return {"slots": len(data), "slots_busy": sum(1 for s in data if isinstance(s, dict) and s.get("is_processing"))}
    if not isinstance(data, dict):
        raise ValueError("not a status object")
    out = {k: v for k, v in data.items() if isinstance(v, (int, float, str, bool)) and k != "started"}
    if isinstance(data.get("gpu_memory"), dict):
        out["gpu_memory"] = data["gpu_memory"]
    return out


async def http_get(url: str, node_auth=None):
    """A status endpoint's JSON. `node_auth`: the inference node's key (node_auth.py),
    sent when `url` is on the node, whose /health needs it; None reads it from the
    dev-credentials set."""
    import aiohttp  # noqa: PLC0415 - only the HTTP probes need it

    from node_auth import NodeAuth  # noqa: PLC0415

    auth = node_auth if node_auth is not None else NodeAuth.from_credentials()
    async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=SAMPLE_TIMEOUT)) as http:
        async with http.get(url, headers=auth.headers(url)) as resp:
            auth.check(resp.status, url)
            resp.raise_for_status()
            return await resp.json(content_type=None)


def parse_remote(text: str) -> dict:
    """{"load1", "load5", "load15", "gpus": [{"index", "util", "mem_used", "mem_total"}]} from REMOTE's output."""
    lines = [ln.strip() for ln in text.strip().splitlines() if ln.strip()]
    if not lines:
        raise ValueError("no output")
    first = lines[0].split()
    out = {"load1": float(first[0]), "load5": float(first[1]), "load15": float(first[2]), "gpus": []}
    for line in lines[1:]:
        parts = [p.strip() for p in line.split(",")]
        if len(parts) == 4:
            out["gpus"].append({"index": int(parts[0]), "util": float(parts[1]), "mem_used": float(parts[2]),
                                "mem_total": float(parts[3])})
    return out


async def ssh_run(host: str) -> str:
    proc = await asyncio.create_subprocess_exec(*SSH, host, REMOTE, stdin=asyncio.subprocess.DEVNULL,
                                                stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
    try:
        out, err = await asyncio.wait_for(proc.communicate(), SAMPLE_TIMEOUT)
    except TimeoutError:
        proc.kill()  # our own child, by its PID
        await proc.wait()
        raise
    if proc.returncode != 0:
        raise RuntimeError(f"ssh exit {proc.returncode}: {err.decode(errors='replace').strip()[:200]}")
    return out.decode(errors="replace")


class HostSampler:
    """Samples the local host and `hosts` now and every `every` seconds into `sink(sample)`."""

    def __init__(self, hosts=(), every=15.0, sink=print, run=ssh_run, local_name=None, clock=time.time, http=None,
                 get=http_get):
        self.hosts = list(hosts)
        self.http = dict(http or {})  # name -> a status URL
        self.get = get
        self.every = every
        self.sink = sink
        self.run = run
        self.local_name = local_name or socket.gethostname().split(".")[0]
        self.clock = clock
        self.task: asyncio.Task | None = None

    async def sample_once(self):
        t = self.clock()
        load = os.getloadavg()
        self.sink({"t": t, "host": self.local_name, "load1": round(load[0], 2), "load5": round(load[1], 2),
                   "load15": round(load[2], 2)})
        names = list(self.hosts) + list(self.http)
        results = await asyncio.gather(*(self.run(h) for h in self.hosts),
                                       *(self.get(u) for u in self.http.values()), return_exceptions=True)
        for i, (name, result) in enumerate(zip(names, results, strict=True)):
            sample = {"t": t, "host": name}
            try:
                if isinstance(result, BaseException):
                    raise result
                sample.update(parse_remote(result) if i < len(self.hosts) else parse_status(result))
            except Exception as e:  # noqa: BLE001 - a failed sample is recorded, never raised
                sample["error"] = f"{type(e).__name__}: {e}"[:200]
            self.sink(sample)

    async def _loop(self):
        while True:
            await self.sample_once()
            await asyncio.sleep(self.every)

    def start(self):
        self.task = asyncio.create_task(self._loop())

    def stop(self):
        if self.task is not None:
            self.task.cancel()
            self.task = None
