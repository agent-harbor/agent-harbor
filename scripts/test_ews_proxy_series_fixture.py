#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for scripts/ews-proxy-series-fixture.py's raw-export reader.

The proxy exports every account on every per-account series, and a reading
the account has none of yet as NaN (specs/Remote-LLM-Proxy.md § Metrics). The
reader turns a NaN sample into no sample, as an export taken before NaN
readings had it, and still refuses an infinite one. Every account name here is
synthetic.

Run with ``python3 -I scripts/test_ews_proxy_series_fixture.py``.
"""

from __future__ import annotations

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "ews-proxy-series-fixture.py"
_spec = importlib.util.spec_from_file_location("ews_proxy_series_fixture", SCRIPT)
fixture = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fixture)

UTIL = "ah_llm_proxy_account_window_utilization_ratio"


def _write_export(directory: Path, util_values: dict[str, list[list]]) -> None:
    """A raw export with every required metric; `util_values` gives the
    utilization samples per account, the other metrics are empty."""
    for metric in fixture.METRICS:
        result = []
        if metric == UTIL:
            result = [
                {
                    "metric": {
                        "__name__": UTIL,
                        "agent": "claude",
                        "account": account,
                        "window": "weekly",
                        "scope": "",
                    },
                    "values": values,
                }
                for account, values in util_values.items()
            ]
        (directory / f"{metric}.json").write_text(
            json.dumps({"status": "success", "data": {"resultType": "matrix", "result": result}})
        )


class NanReadingTests(unittest.TestCase):
    def load(self, util_values):
        with tempfile.TemporaryDirectory() as tmp:
            _write_export(Path(tmp), util_values)
            return fixture._load_raw([Path(tmp)])[UTIL]

    def test_a_nan_reading_is_no_sample(self):
        series = self.load(
            {
                "acct-read": [[300, "0.25"], [600, "0.3"]],
                "acct-unread": [[300, "NaN"], [600, "NaN"]],
                "acct-first-read": [[300, "NaN"], [600, "0.1"]],
            }
        )
        by_account = {key[0]: samples for key, samples in series.items()}
        # Vacuity guard: the read account's samples are all there.
        self.assertEqual(by_account["acct-read"], {300: 0.25, 600: 0.3})
        self.assertEqual(by_account["acct-unread"], {})
        self.assertEqual(by_account["acct-first-read"], {600: 0.1})

    def test_an_infinite_sample_is_still_refused(self):
        # Negative control: only NaN means "no reading".
        with self.assertRaisesRegex(fixture.FixtureError, "non-finite sample"):
            self.load({"acct-read": [[300, "+Inf"]]})


if __name__ == "__main__":
    unittest.main()
