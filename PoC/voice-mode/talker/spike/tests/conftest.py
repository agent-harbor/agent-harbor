# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The spike tests: the modules under test (..), the synthetic records
(synthetic.py, here) and the per-test log file
(../../../latency/tests/testlog.py)."""

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
for p in (HERE, HERE.parent, HERE.parents[2] / "latency" / "tests"):
    sys.path.insert(0, str(p))

from testlog import testlog  # noqa: E402,F401 - autouse: every test writes its own log file
