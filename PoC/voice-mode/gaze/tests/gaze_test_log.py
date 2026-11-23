# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Per-test log files for the gaze tests.

Every test writes its own log, `<GAZE_TEST_LOG_DIR>/<test id>.log`, with what
it checked; the console stays quiet on success. The directory defaults to
~/.cache/agent-harbor/voice-poc/gaze/test-logs (the PoC's cache convention).
"""

from __future__ import annotations

import json
import os
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
GAZE_DIR = HERE.parent
FIXTURES = HERE / "fixtures"
sys.path.insert(0, str(GAZE_DIR))

LOG_DIR = Path(os.environ.get("GAZE_TEST_LOG_DIR", Path.home() / ".cache/agent-harbor/voice-poc/gaze/test-logs"))


def fixture(name: str):
    with open(FIXTURES / name, encoding="utf-8") as f:
        return json.load(f)


class LoggedTestCase(unittest.TestCase):
    """A TestCase whose tests each write a log file (self.log)."""

    def setUp(self) -> None:
        LOG_DIR.mkdir(parents=True, exist_ok=True)
        self.log_path = LOG_DIR / f"{self.id()}.log"
        self._log = open(self.log_path, "w", encoding="utf-8")
        self._log.write(f"# {self.id()}\n")
        self.addCleanup(self._close_log)

    def _close_log(self) -> None:
        self._log.write("# end of test\n")
        self._log.close()

    def log(self, msg: str, data=None) -> None:
        self._log.write(msg + ("" if data is None else " " + json.dumps(data, sort_keys=True, default=str)) + "\n")
        self._log.flush()
