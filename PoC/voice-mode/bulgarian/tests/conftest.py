# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian tests: the fixture, the scoring, the bench's refusals, the
stress sheet and the checker, with the per-test log file
(../../latency/tests/testlog.py)."""

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
for p in (HERE.parent, HERE.parent.parent / "latency", HERE.parent.parent / "latency" / "tests",
          HERE.parent.parent / "conductor"):
    sys.path.insert(0, str(p))

from testlog import testlog  # noqa: E402,F401 - autouse: every test writes its own log file
