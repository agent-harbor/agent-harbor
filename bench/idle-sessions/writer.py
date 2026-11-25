#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Synthetic transcript writer: models M appends/s by other active sessions.

usage: writer.py <projects-dir> <files> <appends-per-second> <seconds>

Appends one ~1 KiB JSON line per tick, round-robin, to <files> transcripts
under <projects-dir> (the bench's isolated ~/.claude/projects).
"""
import json
import os
import sys
import time
import uuid


def main():
    root, count, rate, seconds = sys.argv[1], int(sys.argv[2]), float(sys.argv[3]), float(sys.argv[4])
    files = []
    for k in range(count):
        directory = os.path.join(root, f"-bench-project-{k}")
        os.makedirs(directory, exist_ok=True)
        files.append(open(os.path.join(directory, f"{uuid.uuid4()}.jsonl"), "a"))
    line = json.dumps({"type": "assistant", "pad": "x" * 1000}) + "\n"
    end, i = time.time() + seconds, 0
    while time.time() < end:
        files[i % count].write(line)
        files[i % count].flush()
        i += 1
        time.sleep(1 / rate)
    print(i)


if __name__ == "__main__":
    main()
