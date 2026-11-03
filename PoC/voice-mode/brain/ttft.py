# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Time to first token of a live responder, as brain.py would see it.

Each run sends one spoken turn through responder.make_responder(<spec>)
with the live responder's real system prompt and measures, from the request,
the first streamed text (what the voice would start speaking from) and the
end of the reply. Every run opens a new connection, as the responder does,
so the time includes the TCP connect. This host's load average and memory
pressure, and the load average of each fleet host serving the responder
(over `ssh <host> uptime`; "unknown" when that fails), are recorded before
and after, so a loaded run can be discarded.

    python3 ttft.py gpu-server-001                 # 10 runs per question
    python3 ttft.py llm-proxy --runs 5             # through macbook-2012's proxy
    python3 ttft.py gpu-server-001 --json out.json

Needs only the standard library (the online responders use urllib), so it
runs on the dev shell's Python without the brain's MLX venv. Not for
--responder local: that one loads an MLX model in-process.
"""

import argparse
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import time
import urllib.parse

import responder as live

QUESTIONS = [
    ("small talk", "Hi there, how's it going?"),
    ("work request", "Which branch is the platform repo on?"),
]


def host_load():
    """Load average and memory pressure of this host (macOS; best effort elsewhere)."""
    load = None
    try:
        load = [round(x, 2) for x in os.getloadavg()]
    except OSError:
        pass
    pressure = None
    if platform.system() == "Darwin":
        # kern.memorystatus_vm_pressure_level: 1 normal, 2 warning, 4 critical.
        levels = {"1": "normal", "2": "warning", "4": "critical"}
        try:
            raw = subprocess.run(["sysctl", "-n", "kern.memorystatus_vm_pressure_level"],
                                 capture_output=True, text=True, check=True).stdout.strip()
            pressure = levels.get(raw, raw)
            free = subprocess.run(["memory_pressure", "-Q"], capture_output=True, text=True).stdout
            for line in free.splitlines():
                if "free percentage" in line:
                    pressure += f", {line.split(':')[-1].strip()} free"
        except (OSError, subprocess.CalledProcessError):
            pass
    return {"load_average": load, "memory_pressure": pressure}


# Fleet hosts whose load shows in a responder's latency besides the one its
# URL names: the LLM proxy on macbook-2012 forwards to these backends
# (llm-api-proxy.service --backends; responder.py PRESETS).
BACKENDS = {"macbook-2012.home.arpa": ["gpu-server-001.home.arpa", "m3.home.arpa"]}
# Fleet hosts are reached by their home.arpa names (responder.py PRESETS).
FLEET_SUFFIX = ".home.arpa"
# `uptime` prints "load average: 0.43, 0.51, 0.61" on Linux and
# "load averages: 1.2 1.3 1.4" on macOS.
UPTIME_LOAD = re.compile(r"load averages?:\s*([\d.]+),?\s+([\d.]+),?\s+([\d.]+)")


def server_hosts(base_url):
    """The fleet hosts serving a responder at `base_url`: its own host and,
    for the LLM proxy, the proxy's backends. Empty for a non-fleet API."""
    host = urllib.parse.urlparse(base_url or "").hostname or ""
    if not host.endswith(FLEET_SUFFIX):
        return []
    return [host] + BACKENDS.get(host, [])


def server_load(hosts):
    """{host: [1, 5, 15 min load average] or "unknown"}, over ssh. Fails soft:
    no key, a host that is down or an unparsable reply gives "unknown", so a
    measurement never stops for want of it."""
    loads = {}
    for host in hosts:
        try:
            out = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", host, "uptime"],
                                 capture_output=True, text=True, timeout=15).stdout
            match = UPTIME_LOAD.search(out)
            loads[host] = [float(x) for x in match.groups()] if match else "unknown"
        except (OSError, subprocess.SubprocessError):
            loads[host] = "unknown"
    return loads


def one_run(resp, system, text):
    """One turn: first streamed text, first speech (after the route line, as
    brain.py splits it), whole reply."""
    started = time.monotonic()
    first = None
    reply = ""

    def chunks():
        nonlocal first, reply
        for chunk in resp.stream(system, [{"role": "user", "content": text}]):
            if first is None and chunk.strip():
                first = time.monotonic() - started
            reply += chunk
            yield chunk

    first_say = None
    for kind, piece in live.split_decision(chunks()):
        if kind == "say" and first_say is None and piece.strip():
            first_say = time.monotonic() - started
    return {"first_token_s": first, "first_speech_s": first_say, "total_s": time.monotonic() - started,
            "reply": reply}


def summary(xs):
    xs = sorted(x for x in xs if x is not None)
    if not xs:
        return "-"
    return f"median {statistics.median(xs):.3f} s (min {xs[0]:.3f}, max {xs[-1]:.3f}, n={len(xs)})"


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("responder", help="a --responder spec of brain.py: a preset or openai:model@base")
    ap.add_argument("--runs", type=int, default=10, help="runs per question (after one warm-up)")
    ap.add_argument("--json", help="write every run here")
    args = ap.parse_args(argv)
    if args.responder.partition(":")[0] == "local":
        sys.exit("ttft.py measures online responders; the local one runs inside brain.py")
    resp = live.make_responder(args.responder)
    system = live.system_prompt("Harbor", "~/ah/dev", [])
    servers = server_hosts(getattr(resp, "base_url", ""))
    before = host_load()
    before["servers"] = server_load(servers)
    print(f"responder {args.responder} ({resp.model_id} at {getattr(resp, 'base_url', '?')})")
    print(f"before: load average {before['load_average']}, memory pressure {before['memory_pressure']}; "
          f"servers {before['servers']}")
    one_run(resp, system, "Hello!")  # warm-up: the server's prompt cache, not measured
    runs = []
    for label, text in QUESTIONS:
        for i in range(args.runs):
            r = one_run(resp, system, text)
            r.update(question=label, run=i)
            runs.append(r)
            print(f"  {label:12s} #{i}: first token {r['first_token_s'] or float('nan'):.3f} s, "
                  f"first speech {r['first_speech_s'] or float('nan'):.3f} s, "
                  f"reply {r['total_s']:.3f} s :: {r['reply'][:60]!r}", flush=True)
    after = host_load()
    after["servers"] = server_load(servers)
    print(f"after: load average {after['load_average']}, memory pressure {after['memory_pressure']}; "
          f"servers {after['servers']}")
    for label, _ in QUESTIONS:
        rs = [r for r in runs if r["question"] == label]
        print(f"{label:12s} first token {summary(r['first_token_s'] for r in rs)}; "
              f"first speech {summary(r['first_speech_s'] for r in rs)}; "
              f"whole reply {summary(r['total_s'] for r in rs)}")
    missing = [r for r in runs if r["first_token_s"] is None]
    if args.json:
        with open(args.json, "w") as out:
            json.dump({"responder": args.responder, "before": before, "after": after, "runs": runs}, out, indent=2)
    if missing:
        sys.exit(f"{len(missing)} runs produced no text")


if __name__ == "__main__":
    main()
