# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A stand-in for piper-tts's `piper` program, speaking its --output-dir protocol
(piper/__main__.py of piper-tts 1.8.0): one stdin line in, one WAV file in the
output directory and "Wrote <path>" on stderr out.

Why a stand-in (test_piper_proc.py's header): it lets the protocol tests run
where piper-tts is not installed, and it can misbehave on cue, which the real
program cannot be made to do: the line CRASH exits, HANG never answers. Each
line received is appended to --log, so a test can check what was sent.
The real program is exercised by test_piper_real.py when it is installed.
"""

import argparse
import math
import struct
import sys
import time
import wave
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("--model", required=True)
ap.add_argument("--config")
ap.add_argument("--output-dir", required=True)
ap.add_argument("--output-dir-naming", default="timestamp")
ap.add_argument("--log")
ap.add_argument("--rate", type=int, default=22050)
a = ap.parse_args()
out = Path(a.output_dir)
print("INFO:__main__:fake piper ready", file=sys.stderr, flush=True)
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    if a.log:
        with open(a.log, "a", encoding="utf-8") as f:
            f.write(line + "\n")
    if line == "CRASH":
        sys.exit(3)
    if line == "HANG":
        time.sleep(3600)
    path = out / f"{time.monotonic_ns()}.wav"
    n = 100 * len(line)  # samples: 100 per character
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(a.rate)
        w.writeframes(b"".join(struct.pack("<h", int(8000 * math.sin(2 * math.pi * 440 * i / a.rate)))
                               for i in range(n)))
    print(f"INFO:__main__:Wrote {path}", file=sys.stderr, flush=True)
