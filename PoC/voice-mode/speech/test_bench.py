# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for bench.py's cached input recordings.

    uv run --script bench.py ...   # the bench; this test needs the same dependencies:
    python3 test_bench.py          # in an environment with bench.py's imports (httpx)

`say` exists only on macOS, so subprocess.run is replaced by a stand-in that
writes a short silent WAV where `say -o` would; the test checks which file
make_inputs reads for which text, not how speech is rendered.
"""

import sys
import tempfile
import unittest
import wave
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench as b  # noqa: E402


def fake_say(cmd, check=True):
    path = Path(cmd[cmd.index("-o") + 1])
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(16000)
        w.writeframes(b"\0\0" * 1600)


class CachedInputs(unittest.TestCase):
    def test_changed_text_is_spoken_again(self):
        with tempfile.TemporaryDirectory() as d, mock.patch.object(b.subprocess, "run", side_effect=fake_say) as run:
            out = Path(d)
            first = {name: p for name, p, _, _ in b.make_inputs(out)}
            self.assertEqual(run.call_count, len(b.STT_CASES))
            b.make_inputs(out)                       # same texts: every file is reused
            self.assertEqual(run.call_count, len(b.STT_CASES))
            changed = [(n, v, t + " Again.") if n == "name" else (n, v, t) for n, v, t in b.STT_CASES]
            with mock.patch.object(b, "STT_CASES", changed):
                again = {name: p for name, p, _, _ in b.make_inputs(out)}
            self.assertEqual(run.call_count, len(b.STT_CASES) + 1)  # only the changed one
            self.assertNotEqual(first["name"], again["name"])
            self.assertEqual(first["short"], again["short"])


if __name__ == "__main__":
    unittest.main()
