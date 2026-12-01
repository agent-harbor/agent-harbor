# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The study's tests: the modules under test (..), the per-test log file
(../../../latency/tests/testlog.py) and the synthetic records (synthetic.py,
here)."""

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
for p in (HERE, HERE.parent, HERE.parents[2] / "latency" / "tests", HERE.parents[2] / "latency"):
    sys.path.insert(0, str(p))

from testlog import testlog  # noqa: F401 - autouse: every test writes its own log file
