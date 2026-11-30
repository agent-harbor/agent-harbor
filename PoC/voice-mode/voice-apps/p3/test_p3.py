#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P3's two verifications (milestone VA-P3), on the VA-P1 corpus's audio.

    python3 test_p3.py            # needs sherpa-onnx, the VA-P1 models and corpus, and strace on PATH

- voice_apps_p3_arbitration: one P item mixed into two endpoint streams
  0–1.2 s apart (the second 6 dB quieter, as from the next room) gives one
  decision, heard by both endpoints, made for the louder one.
- voice_apps_p3_buffer_never_on_disk: pipeline.py runs under strace(1)
  (https://man7.org/linux/man-pages/man1/strace.1.html), which records every
  file the process opens for writing and every write-family call with the
  path behind its descriptor. Apart from the counters file the test names,
  no write may reach a regular file; the counters file must hold JSON with
  no sample arrays. That covers the ring and the excerpt on both sides,
  since the endpoints and the hub run in the one process.

Nothing is mocked: the real VAD, recogniser and rules verifier run. The P
item is one C2 recalled clean in VA-P1 (results/va-p1-2026-11-29-run-c1-c2-c3.json),
so a missed detection doesn't hide an arbitration fault.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import wave
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import p1_bench as b  # noqa: E402
import p2_bench  # noqa: E402
import pipeline as pl  # noqa: E402

SR = b.SR
RUN = HERE.parent / "results" / "va-p1-2026-11-29-run-c1-c2-c3.json"


def recalled_p_item() -> np.ndarray:
    run = json.loads(RUN.read_text())
    ids = [r["id"] for r in run["rows"] if r["candidate"] == "c2" and r["condition"] == "clean"
           and r["set"] == "P" and r["hits"] and p2_bench.rules_verdict(" ".join(s["text"] for s in r["segments"])) == "real"]
    manifest = b.cm.load_manifest(b.MANIFEST)
    wav = next(e["wav"] for e in manifest["items"] if e["id"] == ids[0])
    return b.read_wav(b.WAV_DIR / wav)


def place(item: np.ndarray, at_s: float, gain: float, total_s: float) -> np.ndarray:
    out = np.zeros(int(total_s * SR), dtype=np.float32)
    i = int(at_s * SR)
    out[i:i + len(item)] = item * gain
    return out


def write_wav(path: Path, x: np.ndarray) -> None:
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(SR)
        w.writeframes((np.clip(x, -1, 1) * 32767).astype(np.int16).tobytes())


class P3(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.item = recalled_p_item()
        cls.transcribe = staticmethod(pl.c2_transcriber())

    def test_arbitration(self):
        total = 2 + len(self.item) / SR + 4
        for d in (0.0, 0.4, 0.8, 1.2):
            with self.subTest(offset_s=d):
                hub = pl.run({"desk": place(self.item, 2.0, 1.0, total + d),
                              "living": place(self.item, 2.0 + d, 0.5, total + d)},
                             self.transcribe, lambda t: p2_bench.verdict("rules", t))
                decisions = hub.sessions + hub.counters
                self.assertEqual(len(decisions), 1, decisions)
                self.assertEqual(decisions[0]["heard_by"], ["desk", "living"])
                self.assertEqual(decisions[0]["endpoint"], "desk")
                self.assertEqual(len(hub.sessions), 1, decisions)

    @unittest.skipUnless(shutil.which("strace"), "strace is not on PATH")
    def test_buffer_never_on_disk(self):
        with tempfile.TemporaryDirectory() as td:
            td = Path(td)
            for name, at, gain in (("desk", 1.0, 1.0), ("living", 1.6, 0.5)):
                write_wav(td / f"{name}.wav", place(self.item, at, gain, 1 + len(self.item) / SR + 4))
            counters, trace = td / "counters.json", td / "trace.txt"
            os.sync()
            subprocess.run(["strace", "-f", "-qq", "-y", "-o", str(trace),
                            "-e", "trace=openat,creat,write,pwrite64,writev,pwritev,pwritev2,sendfile,copy_file_range",
                            sys.executable, "-B", str(HERE / "pipeline.py"), str(counters),
                            str(td / "desk.wav"), str(td / "living.wav")],
                           check=True, capture_output=True, timeout=600)
            bad = []
            for line in trace.read_text(errors="replace").splitlines():
                m = re.search(r"(write|pwrite64|writev|pwritev2?|sendfile|copy_file_range)\((\d+)<([^>]*)>", line)
                if m and m.group(3).startswith("/") and not m.group(3).startswith("/dev/") \
                        and Path(m.group(3)) != counters:
                    bad.append(line[:200])
            self.assertEqual(bad, [], "writes to regular files other than the counters file")
            rows = json.loads(counters.read_text())
            text = json.dumps(rows)
            self.assertNotIn("excerpt", text)
            self.assertIsNone(re.search(r"\[\s*-?\d+\.\d+\s*,\s*-?\d+\.\d+\s*,", text), "a sample array in the counters")
            self.assertEqual(len(rows["sessions"]) + len(rows["counters"]), 1, rows)


if __name__ == "__main__":
    unittest.main()
