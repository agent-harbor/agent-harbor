#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Summarizes a sample.py result by process role: CPU-s/min and wakeups/s.

usage: analyze.py <result.json> [--threads]
"""
import collections
import json
import statistics
import sys


def main():
    data = json.load(open(sys.argv[1]))
    dur, rows = data["dur"], data["res"]
    by_kind = collections.defaultdict(list)
    for row in rows:
        by_kind[row["kind"]].append(row)
    print(f"window {dur:.0f} s, {len(rows)} processes")
    print(f"{'role':32} {'n':>4} {'CPU-s/min med':>14} {'sum':>8} {'wakeups/s med':>14} {'sum':>8} {'rw syscalls/s med':>18} {'threads':>8}")
    for kind, group in sorted(by_kind.items(), key=lambda kv: -sum(r["cpu_s"] for r in kv[1])):
        cpu = [r["cpu_s"] / dur * 60 for r in group]
        wake = [r["wakeups"] / dur for r in group]
        sysc = [r["rw_syscalls"] / dur for r in group]
        print(f"{kind[:32]:32} {len(group):4} {statistics.median(cpu):14.3f} {sum(cpu):8.2f} {statistics.median(wake):14.1f} "
              f"{sum(wake):8.0f} {statistics.median(sysc):18.0f} {statistics.median(r['threads'] for r in group):8.0f}")
        if "--threads" in sys.argv:
            names = collections.Counter()
            for r in group:
                for name, n in r["topw"]:
                    names[name] += n
            print("    wakeups by thread:", [(n, round(v / dur / len(group), 1)) for n, v in names.most_common(6)])


if __name__ == "__main__":
    main()
