#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""An `.ahr`'s terminal as an asciicast v2, in real time.

Input: `ah session-file inspect-ahr --json --events <file.ahr>` (the
production decoder) on stdin. Every PTY `data` record becomes one output event
at its own timestamp, relative to the recording's first record; a `resize`
becomes an `r` event. Nothing is merged, dropped or compressed: the idle time
and the chunking are the agent's (specs/WebUI-Testing-Architecture.md,
"Native casts").

Usage: ahr-to-asciicast.py --title TITLE < inspect.json > out.cast
"""
import argparse
import json
import sys


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--title", required=True)
    a = ap.parse_args()
    records = json.load(sys.stdin)
    timed = [r for r in records if r.get("type") in ("data", "resize")]
    if not timed:
        sys.exit("ahr-to-asciicast: the recording has no terminal records")
    t0 = int(timed[0]["timestamp_ns"])
    size = next((r for r in timed if r["type"] == "resize"), None)
    cols = int(size["cols"]) if size else 120
    rows = int(size["rows"]) if size else 40
    out = sys.stdout
    out.write(json.dumps({"version": 2, "width": cols, "height": rows,
                          "timestamp": t0 // 1_000_000_000, "title": a.title,
                          "env": {"TERM": "xterm-256color"}}) + "\n")
    for r in timed:
        t = round((int(r["timestamp_ns"]) - t0) / 1e9, 6)
        if r["type"] == "resize":
            out.write(json.dumps([t, "r", f"{r['cols']}x{r['rows']}"]) + "\n")
        else:
            out.write(json.dumps([t, "o", r.get("data", "")]) + "\n")


if __name__ == "__main__":
    main()
