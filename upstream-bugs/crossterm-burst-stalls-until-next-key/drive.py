#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Run the counter in a pseudo-terminal, write BURST keys in one write, then
one more key, and print the count the counter reports after each.

Usage: drive.py <counter binary> [BURST]
Exit status 0 when every key arrived without waiting for the next one.
"""

import os
import pty
import re
import select
import signal
import sys
import time

binary = sys.argv[1]
burst = int(sys.argv[2]) if len(sys.argv) > 2 else 4096

pid, fd = pty.fork()
if pid == 0:
    os.execv(binary, [binary])


def drain(seconds):
    """Read everything the counter writes for `seconds`; return its text."""
    out = b""
    deadline = time.time() + seconds
    while time.time() < deadline:
        ready, _, _ = select.select([fd], [], [], 0.05)
        if ready:
            try:
                out += os.read(fd, 65536)
            except OSError:
                break
    return out


def last_count(out, default):
    counts = re.findall(rb"count=(\d+)", out)
    return int(counts[-1]) if counts else default


if b"ready" not in drain(3):
    sys.exit("the counter did not start")

# The counter reports its count after 500 ms without input; 2.5 s is ample.
os.write(fd, b"a" * burst)
after_burst = last_count(drain(2.5), 0)
os.write(fd, b"b")
after_key = last_count(drain(2.5), after_burst)
# With the bug the counter would not see an Esc behind the unread keys, so
# it is ended with a signal instead.
os.kill(pid, signal.SIGKILL)
os.waitpid(pid, 0)

print(f"wrote {burst} keys in one write -> counter received {after_burst}")
print(f"wrote 1 more key              -> counter received {after_key} (all: {burst + 1})")
sys.exit(0 if after_burst == burst and after_key == burst + 1 else 1)
