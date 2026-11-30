#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Per-process and per-thread CPU and wakeup sampler for the idle-session bench.

usage: sample.py <seconds> <out.json> [<environ-marker>]

Reads /proc twice, <seconds> apart, for this user's processes. With a marker
(``NAME=value``), takes every process whose environment holds it (the bench's
sessions and the daemon they started). Without one, takes every Agent Harbor
process (an executable under ``*/ah`` or an ``agent-harbor`` store path), which
is how production hosts are read. Nothing is traced or signalled.

For each process it records CPU seconds (utime+stime of each thread), context
switches (voluntary + involuntary, a proxy for wakeups) and read/write
syscalls (/proc/<pid>/io), with the six busiest threads by name. See
proc(5): https://man7.org/linux/man-pages/man5/proc.5.html
"""
import collections
import json
import os
import sys
import time

CLK = os.sysconf("SC_CLK_TCK")


def classify(argv, exe):
    """Names the role of an Agent Harbor process from its argv."""
    joined = " ".join(argv)
    if "raw-tls-mitm-launch" in argv:
        return "proxy"
    if any(a.startswith("__ah-supervise") for a in argv):
        return "supervisor"
    # `ah server start`, or `ah daemon serve --daemon-child` for a daemon started on demand.
    if ("server" in argv and "start" in argv) or ("daemon" in argv and "serve" in argv):
        return "daemon"
    if len(argv) > 1 and argv[1] == "claude":
        return "inner" if "--no-record" in argv else "wrapper"
    if "stand-in-agent" in joined or argv[:1] == ["cat"]:
        return "agent"
    return " ".join(argv[1:3]) or os.path.basename(exe)


def read_procs(marker):
    out = {}
    uid = os.getuid()
    for pid in filter(str.isdigit, os.listdir("/proc")):
        base = f"/proc/{pid}"
        try:
            if os.stat(base).st_uid != uid:
                continue
            exe = os.readlink(f"{base}/exe")
            argv = [a.decode(errors="replace") for a in open(f"{base}/cmdline", "rb").read().split(b"\0") if a]
            if marker:
                if marker.encode() not in open(f"{base}/environ", "rb").read():
                    continue
            elif not (exe.endswith("/ah") or exe.endswith(".ah-wrapped") or "agent-harbor" in exe):
                continue
        except OSError:
            continue
        threads = {}
        for tid in os.listdir(f"{base}/task"):
            try:
                stat = open(f"{base}/task/{tid}/stat").read()
                fields = stat[stat.rfind(")") + 2:].split()
                status = open(f"{base}/task/{tid}/status").read()
                switches = sum(int(status.split(k)[1].split()[0]) for k in ("\nvoluntary_ctxt_switches:", "nonvoluntary_ctxt_switches:"))
                threads[tid] = (stat[stat.find("(") + 1:stat.rfind(")")], int(fields[11]) + int(fields[12]), switches)
            except (OSError, IndexError, ValueError):
                pass
        try:
            io = dict(line.split(": ") for line in open(f"{base}/io").read().splitlines())
        except OSError:
            io = {}
        store = exe.split("/")[3][:8] if exe.startswith("/nix/store/") else ""
        out[pid] = (classify(argv, exe) + (f"|{store}" if store else ""), threads, int(io.get("syscr", 0)) + int(io.get("syscw", 0)))
    return out


def main():
    seconds, path = float(sys.argv[1]), sys.argv[2]
    marker = sys.argv[3] if len(sys.argv) > 3 else ""
    before = read_procs(marker)
    time.sleep(seconds)
    after = read_procs(marker)
    results = []
    for pid, (kind, threads, syscalls) in after.items():
        if pid not in before:
            continue
        old = before[pid][1]
        cpu = collections.Counter()
        wakeups = collections.Counter()
        for tid, (name, ticks, switches) in threads.items():
            if tid in old:
                cpu[name] += ticks - old[tid][1]
                wakeups[name] += switches - old[tid][2]
        results.append(dict(pid=pid, kind=kind, cpu_s=sum(cpu.values()) / CLK, wakeups=sum(wakeups.values()),
                            rw_syscalls=syscalls - before[pid][2], threads=len(threads),
                            top=cpu.most_common(6), topw=wakeups.most_common(6)))
    json.dump(dict(dur=seconds, res=results), open(path, "w"))


if __name__ == "__main__":
    main()
