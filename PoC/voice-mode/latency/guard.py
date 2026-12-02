# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Measurement validity for the latency bench (bench.py): one bench per host,
one client per talker, and idle hosts.

A latency number is only worth keeping when nothing else competed for the
machines that produced it:

- **One bench per host.** `BenchLock` is an exclusive `flock(2)` on
  `~/.cache/agent-harbor/voice-poc/latency/bench.lock`; a second bench on the
  same host refuses to start and names the holder. The kernel releases the
  lock when the holder exits, however it exits, so a crashed bench never
  leaves a stale lock behind.
- **One client per talker.** The talker serves its connections one model job
  at a time, so a second client (another bench on another host, the talker's
  own `test_client.py --bench`, a live conductor) delays every stage of the
  measured run. Our talker reports its client count (`GET /health`,
  `session.x_clients`, `x.talker.clients` events; ../talker/README.md).
  The bench waits until the talker has no client before a run, and rejects
  a run during which the conductor saw more than one.
- **Idle hosts.** `IdleThreshold` is the definition of "idle" the plan's rule
  "discard runs taken under load" needs (README.md, "Measurement
  validity"). Runs outside it are rejected and run again.
- **Cloud talkers.** A talker reached over a cloud API (`CLOUD_TALKERS`:
  Gemini Live, VMP-M8) has no host of ours to measure and no client count
  to read: the API serves its own clients and the conductor is the only
  client of its session. A run on one records `cloud_talker()` where the
  talker host's load and the talker's health would be. Only a run whose
  configuration declares a cloud talker (`cloud_spec_of`) is spared the
  talker-host and client conditions, and it must carry that talker's
  records (`cloud_reasons`); a cloud record in any other run counts for
  nothing. The conductor host's conditions are unchanged.
- **Browser talkers.** A provider's web voice mode driven in a browser
  (`BROWSER_TALKERS`; the brain bench's `--browser`, VMP-M11) is judged
  like a cloud talker: no host of ours, no client count, its
  `cloud_talker()` record in their place. The microphone is Chromium's own
  fake capture device, not a conductor feeding audio in real time, so such
  a run has no feed lag to record or limit; the browser's own evidence
  (fake microphone, no real audio device, the page signed in) is the
  bench's to check (browser_bench.turn_reasons).
- **A clean talker.** When a run exhausts the talker's GPU memory (the
  8000-token context cases do), the talker is left short of memory, and a
  later run hits CUDA OOM too: the talker recovers (`oom_recovery`), rebuilds
  the conversation (`replay`) and answers up to ~1 s late. `talker_recovery()`
  counts both in a run's x.talker.timing events, and `IdleThreshold` rejects
  a run that saw them but had no reply fail for lack of memory itself (the
  OOM was an earlier run's); its rerun starts on the talker that run just
  recovered. A run whose own reply ran out of memory is the measurement (the
  OOM is the finding) and stays.

Everything here is the standard library only, so the results checker
(check_results.py) can use it without the conductor's venv.
"""

# cspell:ignore loadavg getloadavg ncpu nproc noheader nounits memorystatus

from __future__ import annotations

import fcntl
import json
import os
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass
from pathlib import Path
from urllib.parse import urlparse

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "keys"))
from inference_node_key import auth_headers  # noqa: E402

# --------------------------------------------------------------------------
# one bench per host
# --------------------------------------------------------------------------


class BenchBusy(RuntimeError):
    """Another bench holds the host's bench lock."""


class BenchLock:
    """An exclusive, non-blocking flock on `path`, held for the life of the
    object (use it as a context manager). The lock file records the holder
    (pid, host, start time, command line) so that a refused bench can say who
    is running."""

    def __init__(self, path: Path, argv: list[str] | None = None):
        self.path = Path(path)
        self.argv = argv or []
        self._fd: int | None = None

    def acquire(self) -> "BenchLock":
        self.path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(self.path, os.O_RDWR | os.O_CREAT, 0o644)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            holder = self.holder()
            os.close(fd)
            raise BenchBusy(f"another latency bench is running on this host (lock {self.path}, holder "
                            f"{json.dumps(holder) if holder else 'unknown'}); benches must not overlap") from None
        except BaseException:
            os.close(fd)
            raise
        owner = {"pid": os.getpid(), "host": socket.gethostname(), "started": time.time(), "argv": self.argv}
        os.ftruncate(fd, 0)
        os.pwrite(fd, (json.dumps(owner) + "\n").encode(), 0)
        self._fd = fd
        return self

    def holder(self) -> dict | None:
        try:
            return json.loads(self.path.read_text() or "null")
        except (OSError, json.JSONDecodeError):
            return None

    def release(self) -> None:
        if self._fd is not None:
            # Closing the descriptor releases the flock. The file stays: removing
            # it here would race with a bench that has just opened it.
            os.close(self._fd)
            self._fd = None

    def __enter__(self) -> "BenchLock":
        return self.acquire()

    def __exit__(self, *exc) -> None:
        self.release()


# --------------------------------------------------------------------------
# one client per talker
# --------------------------------------------------------------------------


def health_url(talker_url: str) -> str:
    """ws://host:port/any/path -> http://host:port/health (the talker answers it on its WebSocket port)."""
    u = urlparse(talker_url)
    scheme = "https" if u.scheme == "wss" else "http"
    return f"{scheme}://{u.hostname}:{u.port or (443 if scheme == 'https' else 80)}/health"


def talker_health(talker_url: str, timeout: float = 5) -> dict:
    """The talker's GET /health: {"status": "ok", "model": ..., "clients": N}.

    On failure: {"error": ...}, with "up": True when something answered on the
    port but not with our health document (an older talker, another server)."""
    try:
        url = health_url(talker_url)
        # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
        with urllib.request.urlopen(urllib.request.Request(url, headers=auth_headers(url)), timeout=timeout) as r:
            data = json.loads(r.read().decode())
        if not isinstance(data, dict) or not isinstance(data.get("clients"), int):
            return {"error": f"not a talker health document: {str(data)[:120]}", "up": True}
        return data
    except urllib.error.HTTPError as e:
        return {"error": f"HTTP {e.code} (no /health: an older talker?)", "up": True}
    except (OSError, ValueError) as e:
        return {"error": str(e) or type(e).__name__}


# --------------------------------------------------------------------------
# cloud talkers
# --------------------------------------------------------------------------

# The conductor's --talker specs that name a cloud API (../conductor/talkers.py
# make_talker), each with the API host recorded in place of a talker host.
CLOUD_TALKERS = {"gemini": "generativelanguage.googleapis.com"}

# The talkers reached through a provider's web voice mode in a browser
# (brain_bench.py --browser SERVICE: "browser-" + browser_brain.SERVICES),
# each with the page's host recorded in place of a talker host. local-test is
# the local voice test page, for functional runs.
BROWSER_TALKERS = {"browser-chatgpt": "chatgpt.com", "browser-grok": "grok.com",
                   "browser-local-test": "127.0.0.1"}

# Every talker with no host of ours: judged by its cloud_talker() records.
REMOTE_TALKERS = {**CLOUD_TALKERS, **BROWSER_TALKERS}


def cloud_talker(spec: str) -> dict:
    """What a run on a cloud or browser talker (REMOTE_TALKERS) records where
    a talker host's load and the talker's GET /health would be: which API or
    page it was, and when."""
    if spec not in REMOTE_TALKERS:
        raise ValueError(f"not a cloud talker: {spec!r} (one of {', '.join(REMOTE_TALKERS)})")
    return {"cloud": spec, "host": REMOTE_TALKERS[spec], "at": round(time.time(), 3)}


def is_cloud(snap) -> bool:
    """A record `cloud_talker()` wrote (a known API and its host, nothing else claimed)."""
    return (isinstance(snap, dict) and snap.get("cloud") in REMOTE_TALKERS
            and snap.get("host") == REMOTE_TALKERS[snap["cloud"]])


def cloud_spec_of(run: dict) -> str | None:
    """The cloud talker a run declares, from its configuration (bench.py's
    `config.path`, which chose the conductor's --talker), else None. Only
    a run that declares one is judged as a cloud run: a cloud record in a
    gpu run's talker fields proves nothing about that run and leaves its
    talker-host and client checks in force (they then fail)."""
    path = (run.get("config") or {}).get("path")
    return path if path in REMOTE_TALKERS else None


def cloud_reasons(run: dict, spec: str) -> list[str]:
    """A run that declares cloud talker `spec` must carry that talker's
    `cloud_talker()` record in place of the talker host's load before and
    after and of the talker's health."""
    return [f"cloud talker {spec}: {field} is not its record ({run.get(field)})"
            for field in ("server_before", "server_after", "talker_health_before")
            if not (is_cloud(run.get(field)) and run[field]["cloud"] == spec)]


# --------------------------------------------------------------------------
# host load
# --------------------------------------------------------------------------

# kern.memorystatus_vm_pressure_level (xnu, osfmk/kern/kern_memorystatus.h):
# 1 normal, 2 warning, 4 critical. Activity Monitor's "memory pressure" colour.
MEMORY_PRESSURE = {1: "normal", 2: "warning", 4: "critical"}


def _run(argv, timeout):
    return subprocess.run(argv, capture_output=True, text=True, timeout=timeout)


def host_load() -> dict:
    """This host's load: load average (1/5/15 min), logical CPUs, memory
    pressure level (macOS) and the free-memory percentage memory_pressure(1) reports."""
    snap = {"host": socket.gethostname(), "at": round(time.time(), 3),
            "loadavg": [round(x, 2) for x in os.getloadavg()], "ncpu": os.cpu_count()}
    try:
        level = int(_run(["sysctl", "-n", "kern.memorystatus_vm_pressure_level"], 5).stdout.strip())
        snap["memory_pressure"] = MEMORY_PRESSURE.get(level, f"level {level}")
    except (OSError, ValueError, subprocess.TimeoutExpired):
        snap["memory_pressure"] = "unknown"
    try:
        out = _run(["memory_pressure", "-Q"], 10).stdout
        for line in out.splitlines():
            if "free percentage" in line:
                snap["memory_free_pct"] = int(line.rsplit(":", 1)[1].strip().rstrip("%"))
    except (OSError, ValueError, subprocess.TimeoutExpired):
        pass
    try:
        # "total = 20480.00M  used = 19746.81M  free = 733.19M  (encrypted)" (sysctl(8), vm.swapusage):
        # recorded so that a bench on a desktop can see swap growing (EverydayThreshold).
        out = _run(["sysctl", "-n", "vm.swapusage"], 5).stdout
        used = out.split("used =", 1)[1].split()[0]
        snap["swap_used_mb"] = round(float(used.rstrip("M")), 1)
    except (OSError, ValueError, IndexError, subprocess.TimeoutExpired):
        pass
    return snap


# Read-only: /proc/loadavg, nproc and two nvidia-smi queries.
SERVER_PROBE = ("cat /proc/loadavg; nproc; "
                "nvidia-smi --query-gpu=index,utilization.gpu,memory.used,memory.total --format=csv,noheader,nounits; "
                "echo apps; nvidia-smi --query-compute-apps=gpu_uuid,pid,used_memory --format=csv,noheader,nounits")


def parse_server_probe(host: str, out: str) -> dict:
    lines = [ln.strip() for ln in out.strip().splitlines()]
    load = lines[0].split()
    snap = {"host": host, "loadavg": [float(x) for x in load[:3]], "ncpu": int(lines[1]), "gpus": []}
    i = 2
    while i < len(lines) and lines[i] != "apps":
        idx, util, used, total = (int(x.strip()) for x in lines[i].split(","))
        snap["gpus"].append({"index": idx, "util_pct": util, "mem_used_mib": used, "mem_total_mib": total})
        i += 1
    snap["compute_apps"] = len([ln for ln in lines[i + 1:] if ln])
    return snap


def server_load(host: str, timeout: float = 20) -> dict:
    """A fleet host's load over ssh (read-only): load average, CPUs, per-GPU
    utilisation and memory, and the number of GPU compute processes.
    {"host", "error"} when ssh fails."""
    t = time.time()
    try:
        r = _run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", host, SERVER_PROBE], timeout)
        if r.returncode != 0:
            return {"host": host, "at": round(t, 3), "error": (r.stderr.strip() or f"ssh exit {r.returncode}")[:200]}
        return dict(parse_server_probe(host, r.stdout), at=round(t, 3))
    except (OSError, ValueError, IndexError, subprocess.TimeoutExpired) as e:
        return {"host": host, "at": round(t, 3), "error": str(e)[:200] or type(e).__name__}


# --------------------------------------------------------------------------
# a clean talker
# --------------------------------------------------------------------------

# x.talker.timing stages with which the talker reports rebuilding model state
# (../talker/README.md, "Extension: x.talker.timing events").
RECOVERY_STAGES = ("oom_recovery", "replay")


def is_oom(message: str | None) -> bool:
    """A failed response's error message is a CUDA out-of-memory error
    (torch.OutOfMemoryError: "CUDA out of memory. Tried to allocate ...")."""
    return "out of memory" in (message or "").lower()


def talker_recovery(report: dict) -> dict:
    """What a conductor report (--report-json) says about the talker's model
    state during the run: how often it recovered from CUDA OOM and replayed
    a conversation (x.talker.timing, every one in the run's event log, not
    only those of the measured utterance), and how many of its replies failed
    with OOM."""
    out = {"oom_recoveries": 0, "replays": 0, "oom_failures": 0}
    for e in report.get("events") or []:
        if e.get("stage") == "talker_timing" and e.get("timing") in RECOVERY_STAGES:
            out["oom_recoveries" if e["timing"] == "oom_recovery" else "replays"] += 1
        elif e.get("stage") == "talker_response_failed":
            if is_oom(((e.get("details") or {}).get("error") or {}).get("message")):
                out["oom_failures"] += 1
    return out


# --------------------------------------------------------------------------
# what "idle" means
# --------------------------------------------------------------------------


@dataclass(frozen=True)
class IdleThreshold:
    """When a run counts (README.md, "Measurement validity").

    Conductor host (m4: 16 logical CPUs):
    - the 1-minute load average is at most `load_fraction` × logical CPUs
      (4.0 on m4), before the run and after it;
    - macOS memory pressure is "normal", before and after;
    - the conductor's real-time feeding fell behind by at most
      `feed_lag_max` seconds (the direct evidence that the host kept up).
    Talker host (gpu-server-002):
    - its 1-minute load average is at most `server_load_fraction` × its CPUs
      (not oversubscribed; the talker runs at nice -20), before and after;
    - before the run every GPU is at most `gpu_util_max` % busy (the talker
      and STT are idle between runs, so anything above that is another job);
    - the talker reports no client before the run, and exactly one (the
      conductor) throughout it;
    - the talker did not recover from CUDA OOM or replay a conversation
      during the run, unless one of the run's own replies ran out of memory
      (`recovery_reasons`).
    """

    load_fraction: float = 0.25
    memory_pressure: str = "normal"
    feed_lag_max: float = 0.1
    server_load_fraction: float = 1.0
    gpu_util_max: int = 10
    max_talker_clients: int = 1

    def as_dict(self) -> dict:
        return asdict(self)

    def host_reasons(self, snap: dict | None, when: str) -> list[str]:
        if not snap or "loadavg" not in snap:
            return [f"m4 load {when}: not recorded"]
        out = []
        limit = self.load_fraction * snap["ncpu"]
        if snap["loadavg"][0] > limit:
            out.append(f"conductor host load {when} {snap['loadavg'][0]:.2f} > {limit:.2f}")
        if snap.get("memory_pressure") != self.memory_pressure:
            out.append(f"conductor host memory pressure {when} {snap.get('memory_pressure')}")
        return out

    def server_reasons(self, snap: dict | None, when: str, check_gpu: bool) -> list[str]:
        if not snap or "loadavg" not in snap:
            return [f"talker host load {when}: not recorded ({(snap or {}).get('error', 'missing')})"]
        out = []
        limit = self.server_load_fraction * snap["ncpu"]
        if snap["loadavg"][0] > limit:
            out.append(f"talker host load {when} {snap['loadavg'][0]:.2f} > {limit:.2f}")
        return out + (self.gpu_reasons(snap, when) if check_gpu else [])

    def gpu_reasons(self, snap: dict, when: str) -> list[str]:
        """Every talker-host GPU at most `gpu_util_max` % busy (checked before a run)."""
        busy = [g for g in snap.get("gpus", []) if g["util_pct"] > self.gpu_util_max]
        if busy:
            return [f"talker host GPU busy {when}: " + ", ".join(f"GPU {g['index']} {g['util_pct']}%" for g in busy)]
        return []

    def talker_reasons(self, health_before: dict | None, clients_max) -> list[str]:
        out = []
        if not health_before or "clients" not in health_before:
            out.append(f"talker client count before the run unknown ({(health_before or {}).get('error')})")
        elif health_before["clients"] != 0:
            out.append(f"talker had {health_before['clients']} other client(s) before the run")
        if not isinstance(clients_max, int):
            out.append("talker did not report its client count during the run")
        elif clients_max > self.max_talker_clients:
            out.append(f"talker had {clients_max} clients during the run (benches overlapped)")
        return out

    def recovery_reasons(self, recovery: dict | None) -> list[str]:
        """A run measured on a talker still recovering from an earlier run's
        out-of-memory (`talker_recovery()`; the module docstring)."""
        if not isinstance(recovery, dict) or not all(
                isinstance(recovery.get(k), int) for k in ("oom_recoveries", "replays", "oom_failures")):
            return ["talker recovery not recorded"]
        if (recovery["oom_recoveries"] or recovery["replays"]) and not recovery["oom_failures"]:
            return [f"talker recovered from an earlier run's GPU out-of-memory during the run "
                    f"({recovery['oom_recoveries']} OOM recoveries, {recovery['replays']} replays)"]
        return []

    def run_reasons(self, bench: dict, meta: dict | None) -> list[str]:
        """Why a finished run does not count (empty: it counts)."""
        out = []
        if bench.get("rc") != 0:
            out.append(f"conductor exit {bench.get('rc')}")
        out += self.host_reasons(bench.get("load_before"), "before")
        out += self.host_reasons(bench.get("load_after"), "after")
        meta = meta or {}
        spec = cloud_spec_of(bench)
        if spec is not None:
            # A cloud talker: no talker host and no client count (the module
            # docstring), so only its records are checked.
            out += cloud_reasons(bench, spec)
        else:
            out += self.server_reasons(bench.get("server_before"), "before", check_gpu=True)
            out += self.server_reasons(bench.get("server_after"), "after", check_gpu=False)
            out += self.talker_reasons(bench.get("talker_health_before"), meta.get("talker_clients_max"))
        if spec not in BROWSER_TALKERS:
            # A browser plays its own fake microphone: no conductor feed (the module docstring).
            out += self.feed_lag_reasons(meta.get("feed_lag_max"))
        out += self.recovery_reasons(bench.get("talker_recovery"))
        return out

    def feed_lag_reasons(self, lag, prefix: str = "conductor ") -> list[str]:
        """The conductor's real-time feed kept up: at most `feed_lag_max` s behind."""
        if not isinstance(lag, (int, float)):
            return [f"{prefix}feed lag not recorded"]
        if lag > self.feed_lag_max:
            return [f"{prefix}feed lag {lag:.3f} s > {self.feed_lag_max} s"]
        return []

    def stop_reasons(self, host: dict | None) -> list[str]:
        """Why the bench must stop now rather than wait (empty: carry on). An
        idle host never stops a bench: a busy one only makes it wait."""
        return []

    def ready_reasons(self, host: dict, server: dict, health: dict, cloud: str | None = None) -> list[str]:
        """Why a run should not start now (empty: start it). `cloud`: the run
        goes to that cloud talker, so `server` and `health` must be its
        `cloud_talker()` records and nothing else of the talker is checked."""
        out = self.host_reasons(host, "now")
        if cloud is not None:
            return out + cloud_reasons({"server_before": server, "server_after": server,
                                        "talker_health_before": health}, cloud)
        out += self.server_reasons(server, "now", check_gpu=True)
        if "clients" not in health:
            out.append(f"talker health: {health.get('error')}")
        elif health["clients"] != 0:
            out.append(f"talker has {health['clients']} client(s) connected")
        return out


# --------------------------------------------------------------------------
# m1-mini: everyday-use figures
# --------------------------------------------------------------------------

# How each bench judges its conductor host (`--host-mode`; README.md
# "Measurement validity"). "m4" is the idle-host rule above, unchanged.
HOST_MODES = ("m4", "m1-mini")

EVERYDAY_LABEL = ("Everyday-use figures: measured on m1-mini, the operator's desktop, under its everyday load "
                  "(decided 2026-11-04 by Zahary Karadjov). They are not idle-host figures and are not comparable "
                  "in absolute terms with the m4 VMP-M2 baseline.")


@dataclass(frozen=True)
class EverydayThreshold(IdleThreshold):
    """When a run counts on m1-mini (`--host-mode m1-mini`).

    The operator's decision of 2026-11-04 (by Zahary Karadjov; the plan's
    rules for every milestone): the VMP-M3, M4, M5 and M6 benches measure
    real conditions on m1-mini, the desktop where the feature will be used,
    under its everyday load. So, for the conductor host only:
    - the load average and memory pressure must be recorded before and after
      every run, on m1-mini itself, but no load limit applies (not the 4.0
      threshold, no load control);
    - the conductor's feed lag must be recorded, but no limit applies;
    - a run is discarded only when it fails outright (the conductor's exit,
      or a talker-side failure below).
    The talker host's load (gpu-server-002, the talker and the STT service):
    the operator's answer to Q2 (decided 2026-11-07 by Zahary Karadjov) drops
    its limit (1.0 × its CPUs, 24) in this mode as well: its 1-minute load
    average must be recorded before and after every run, beside m1-mini's,
    and no limit applies (`server_load_fraction` None). The GPU-idle check
    before a run, the client-count and the recovery conditions are
    IdleThreshold's, unchanged: the decision covers the load only, and a run
    that shared the talker with another client, or found it still recovering
    from an out-of-memory, did not measure this conversation.

    `EverydayThreshold(server_load_fraction=1.0)` is the rule from 2026-11-04
    to 2026-11-07, which kept gpu-server-002's limit (SUPERSEDED_THRESHOLDS).

    The bench stops (rather than waits) when m1-mini's memory pressure is
    critical: the desktop visibly suffers (`stop_reasons`).
    """

    mode: str = "m1-mini-everyday"
    host: str = "m1-mini"
    load_fraction: float | None = None
    memory_pressure: str | None = None
    feed_lag_max: float | None = None
    server_load_fraction: float | None = None
    stop_memory_pressure: str = "critical"

    def host_reasons(self, snap: dict | None, when: str) -> list[str]:
        if not snap or not isinstance(snap.get("loadavg"), list) or not snap["loadavg"]:
            return [f"conductor host load {when}: not recorded"]
        out = []
        if str(snap.get("host") or "").split(".")[0] != self.host:
            out.append(f"conductor host {when} is {snap.get('host')!r}, not {self.host}")
        if snap.get("memory_pressure") not in MEMORY_PRESSURE.values():
            out.append(f"conductor host memory pressure {when} not recorded ({snap.get('memory_pressure')})")
        return out

    def feed_lag_reasons(self, lag, prefix: str = "conductor ") -> list[str]:
        return [] if isinstance(lag, (int, float)) else [f"{prefix}feed lag not recorded"]

    def server_reasons(self, snap: dict | None, when: str, check_gpu: bool) -> list[str]:
        if self.server_load_fraction is not None:  # the superseded 2026-11-04 rule: the limit kept
            return super().server_reasons(snap, when, check_gpu)
        load = (snap or {}).get("loadavg")
        if not isinstance(load, list) or not load or not isinstance(load[0], (int, float)) \
                or not isinstance((snap or {}).get("ncpu"), int):
            return [f"talker host load {when}: not recorded ({(snap or {}).get('error', 'missing')})"]
        return self.gpu_reasons(snap, when) if check_gpu else []

    def stop_reasons(self, host: dict | None) -> list[str]:
        if (host or {}).get("memory_pressure") == self.stop_memory_pressure:
            return [f"{self.host} memory pressure is {self.stop_memory_pressure}: the desktop suffers, the bench "
                    "stops"]
        return []


def threshold_for(mode: str) -> IdleThreshold:
    """The threshold of a `--host-mode`: IdleThreshold() for m4 (unchanged),
    EverydayThreshold() for m1-mini."""
    if mode == "m4":
        return IdleThreshold()
    if mode == "m1-mini":
        return EverydayThreshold()
    raise ValueError(f"unknown host mode {mode!r} (one of {', '.join(HOST_MODES)})")


# Thresholds an export may record although guard no longer writes them, per
# host mode, each with the decision that replaced it. A checker accepts one of
# these only as recorded in the export, exactly, and re-checks the export's
# accepted runs against the current threshold (which must not be stricter, so
# a run accepted then is accepted now). The rejected attempts the earlier rule
# set aside are not re-judged: the operator accepted that they were run
# again (the plan's item (f), Q6, decided 2026-11-08 by Zahary Karadjov).
SUPERSEDED_THRESHOLDS = {
    "m4": (),
    "m1-mini": (
        (EverydayThreshold(server_load_fraction=1.0).as_dict(),
         "the m1-mini rule of 2026-11-04 (decided by Zahary Karadjov), which kept gpu-server-002's load limit "
         "(1.0 × its CPUs); replaced by Q2, decided 2026-11-07 by Zahary Karadjov: no limit, its load recorded"),
    ),
}


def recorded_threshold(recorded, mode: str) -> tuple[bool, str | None]:
    """Whether an export's recorded threshold is acceptable for `--host-mode
    mode`: guard's current threshold for the mode, or one of the mode's
    SUPERSEDED_THRESHOLDS exactly (so never a loosened one). Returns (ok,
    note); the note names the superseded rule when the export was taken
    under one. In m4 mode only the current IdleThreshold is acceptable."""
    if recorded == threshold_for(mode).as_dict():
        return True, None
    for d, why in SUPERSEDED_THRESHOLDS.get(mode, ()):
        if recorded == d:
            return True, f"the export was taken under {why}"
    return False, None


def only_talker_host_load(reasons) -> bool:
    """A rejected attempt whose reasons are all the talker host's load limit
    (the reasons IdleThreshold.server_reasons gives), so the current m1-mini
    rule would have counted it."""
    return bool(reasons) and all(r.startswith("talker host load ") and " > " in r for r in reasons)


def threshold_from_dict(d: dict) -> IdleThreshold:
    """The threshold an export recorded (`as_dict()`), as its class."""
    return EverydayThreshold(**d) if "mode" in d else IdleThreshold(**d)
