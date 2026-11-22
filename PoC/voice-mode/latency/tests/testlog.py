# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A per-test log file for the VUC tests (test_vuc_t1.py, ../../readback/tests).

Each test that uses the `testlog` fixture writes <VUC_TEST_LOGS>/<module>/<test>.log
(default ~/.cache/agent-harbor/voice-poc/test-logs): the lines the test logs
and, at teardown, whether it passed. Pytest's own output stays short.
"""

from __future__ import annotations

import os
import re
import time
from pathlib import Path

import pytest

LOG_ROOT = Path(os.environ.get("VUC_TEST_LOGS", Path.home() / ".cache/agent-harbor/voice-poc/test-logs"))


@pytest.fixture(autouse=True)
def testlog(request):
    module = request.node.module.__name__.rsplit(".", 1)[-1]
    name = re.sub(r"[^A-Za-z0-9_.-]", "_", request.node.name)
    path = LOG_ROOT / module / f"{name}.log"
    path.parent.mkdir(parents=True, exist_ok=True)
    failed_before = request.session.testsfailed
    with open(path, "w") as f:
        f.write(f"{time.strftime('%Y-%m-%d %H:%M:%S')} {request.node.nodeid}\n")

        def log(*parts):
            f.write(" ".join(str(p) for p in parts) + "\n")
            f.flush()

        yield log
        f.write("FAILED\n" if request.session.testsfailed > failed_before else "passed\n")
