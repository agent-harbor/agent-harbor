# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Every test module writes its own log file: tests/logs/<module>.log, one
line per test with its outcome and duration, and the failure text for a
failed test. The console stays quiet on success (-q)."""

import datetime as dt
from pathlib import Path

LOGS = Path(__file__).resolve().parent / "logs"


def pytest_sessionstart(session):
    LOGS.mkdir(exist_ok=True)


def pytest_runtest_logreport(report):
    if report.when != "call" and not (report.failed or report.skipped):
        return
    module = Path(report.location[0]).stem
    with (LOGS / f"{module}.log").open("a") as f:
        stamp = dt.datetime.now().isoformat(timespec="seconds")
        f.write(f"{stamp} {report.outcome.upper():7} {report.when:8} {report.duration:7.3f}s {report.nodeid}\n")
        if report.failed:
            f.write(str(report.longrepr) + "\n")
