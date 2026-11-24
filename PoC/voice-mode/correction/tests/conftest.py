# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The correction tests: the strategies, the bench and the checker, the
latency bench they build on, and the per-test log file
(../../latency/tests/testlog.py)."""

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
for p in (HERE.parent, HERE.parent.parent / "brief", HERE.parent.parent / "latency",
          HERE.parent.parent / "latency" / "tests"):
    sys.path.insert(0, str(p))

from testlog import testlog  # noqa: E402,F401 - autouse: every test writes its own log file
