# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Manager-name pool checker (check_name_pool.py,
manager_name_pool_meets_the_bar) on synthetic name-selection.md and
Voice-Channel.md texts, and the mutations it must reject.

    python3 -m unittest discover -s PoC/voice-mode/wake-and-voice-id/tests

Standard library unittest, like the checker itself, so both run with a plain
python3 and need no dev shell or model. (The latency tests next door use
pytest because their code under test runs in the PoC's dev shell; this
checker does not.)

Doubles, and why they are justified: the texts here are synthetic markdown
written by the test, because the real name-selection.md passes and so
cannot show that the checker rejects a failing admitted name, a dropped
passing name, an admitted "Harbor" or a stated pool size that disagrees.
The real files are checked by the command in VMP-M9's Verification entry,
and the last test runs the checker on them too.
"""

import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import check_name_pool as checker  # noqa: E402

CANDIDATES = """\
# Choosing a Manager name

## Candidate names

### Run one

| Name    | Detected | False alarms     | Whisper | Notes |
| ------- | -------- | ---------------- | ------- | ----- |
| Vega    | 19/24    | none             | 15/16   |       |
| Onyx    | 21/24    | none             | 16/16   |       |
| Drake   | 23/24    | none             | 15/16   |       |
| Jarvis  | 19/24    | 1 on real speech | 16/16   |       |
| Harbor  | 18/24    | 5 on real speech | 10/16   |       |
| Lyra    | 21/24    | none             | 16/16   |       |

### Run two

| Name | Detected | False alarms | Whisper | Notes |
| ---- | -------- | ------------ | ------- | ----- |
| Vega | 24/24    | none         | 16/16   |       |
| Lyra | 12/24    | none         | 13/16   |       |
"""

POOL = """\
## Admitted suggestion pool

| Name | Style               | Detected     | Whisper      |
| ---- | ------------------- | ------------ | ------------ |
| Vega | classical and stars | 19/24, 24/24 | 15/16, 16/16 |
| Onyx | classical and stars | 21/24        | 16/16        |

### Left out by rule 1

- **Drake**: an ordinary word.

## What makes a good name

Text.
"""

SPEC = "The admitted pool holds 2 names (2026-11-04)."


def run(selection, spec=SPEC):
    return checker.check(selection, spec)[0]


class CheckNamePool(unittest.TestCase):
    def test_a_pool_that_meets_the_bar_passes(self):
        failures, summary = checker.check(CANDIDATES + POOL, SPEC)
        self.assertEqual(failures, [])
        # Six names measured, Vega and Lyra twice: the tables were all read.
        self.assertEqual(summary, "2 admitted names, 6 measured, 1 left out by rule 1: ok")

    def test_an_admitted_name_below_the_bar_fails(self):
        # Jarvis replaces Onyx, so Onyx, which passes, is now dropped too.
        pool = POOL.replace("| Onyx |", "| Jarvis |")
        failures = run(CANDIDATES + pool)
        self.assertEqual(len(failures), 2, failures)
        self.assertTrue(failures[0].startswith("Jarvis: admitted but below the bar"), failures)
        self.assertEqual(failures[1], "onyx: meets the bar but is neither admitted nor left out by rule 1")

    def test_a_name_below_the_bar_in_one_of_its_runs_fails(self):
        # Lyra passes run one and fails run two: it must meet the bar in
        # every run that measured it.
        pool = POOL.replace("| Onyx |", "| Lyra |")
        failures = run(CANDIDATES + pool)
        self.assertEqual(len(failures), 2, failures)
        self.assertTrue(failures[0].startswith("Lyra: admitted but below the bar in a run"), failures)
        self.assertEqual(failures[1], "onyx: meets the bar but is neither admitted nor left out by rule 1")

    def test_an_admitted_name_never_measured_fails(self):
        pool = POOL.replace("| Onyx |", "| Wiggles |")
        failures = run(CANDIDATES + pool)
        self.assertIn("Wiggles: admitted but not in any candidate table", failures)

    def test_a_passing_name_dropped_silently_fails(self):
        pool = POOL.replace("- **Drake**: an ordinary word.\n", "")
        failures = run(CANDIDATES + pool)
        self.assertEqual(failures, ["drake: meets the bar but is neither admitted nor left out by rule 1"])

    def test_a_left_out_name_needs_a_reason(self):
        pool = POOL.replace("- **Drake**: an ordinary word.", "- **Drake**:")
        failures = run(CANDIDATES + pool)
        self.assertEqual(failures, ["drake: meets the bar but is neither admitted nor left out by rule 1"])

    def test_harbor_admitted_fails(self):
        # Harbor fails the bar, and the checker also refuses it by name, so
        # a table edited to make it pass is still refused.
        candidates = CANDIDATES.replace("| Harbor  | 18/24    | 5 on real speech | 10/16   |",
                                        "| Harbor  | 24/24    | none             | 16/16   |")
        pool = POOL.replace("| Onyx |", "| Harbor |").replace("- **Drake**", "- **Onyx**: test.\n- **Drake**")
        failures = run(candidates + pool)
        self.assertEqual(failures, ["Harbor is admitted"])
        failures = run(CANDIDATES + POOL.replace("| Onyx |", "| Harbor |"))
        self.assertIn("Harbor is admitted", failures)
        self.assertTrue(any(f.startswith("Harbor: admitted but below the bar") for f in failures), failures)

    def test_a_pool_size_that_disagrees_with_the_spec_fails(self):
        failures = run(CANDIDATES + POOL, "The admitted pool holds 3 names (2026-11-04).")
        self.assertEqual(failures, ["specs/Voice-Channel.md says 3 names, the pool has 2"])

    def test_a_spec_that_states_no_pool_size_fails(self):
        failures = run(CANDIDATES + POOL, "The admitted pool holds many names.")
        self.assertEqual(failures, ["specs/Voice-Channel.md does not state the pool size"])

    def test_a_missing_pool_table_fails(self):
        failures = run(CANDIDATES, "The admitted pool holds 0 names.")
        self.assertIn("name-selection.md has no 'Admitted suggestion pool' table", failures)

    def test_a_name_admitted_twice_fails(self):
        pool = POOL.replace("| Onyx |", "| Vega |")
        failures = run(CANDIDATES + pool)
        self.assertIn("the admitted pool lists a name twice", failures)

    def test_a_name_both_admitted_and_left_out_fails(self):
        pool = POOL.replace("- **Drake**", "- **Onyx**: test.\n- **Drake**")
        failures = run(CANDIDATES + pool)
        self.assertEqual(failures, ["onyx: both admitted and left out by rule 1"])

    def test_left_out_section_at_the_end_of_the_file_is_read(self):
        pool = POOL[: POOL.index("## What makes a good name")]
        self.assertEqual(run(CANDIDATES + pool), [])

    def test_a_bar_edge_is_inclusive_and_one_below_fails(self):
        # 19/24 and 15/16 are the bar itself (Vega's first run); 18/24 or
        # 14/16 in any run is below it.
        for old, new in (("| Vega    | 19/24", "| Vega    | 18/24"), ("| 19/24    | none             | 15/16",
                                                                      "| 19/24    | none             | 14/16")):
            failures = run(CANDIDATES.replace(old, new, 1) + POOL)
            self.assertTrue(any(f.startswith("Vega: admitted but below the bar") for f in failures), (old, failures))

    def test_the_real_files_pass(self):
        self.assertEqual(checker.main([]), 0)

    def test_the_command_line_reports_an_unreadable_file(self):
        self.assertEqual(checker.main(["--selection", os.path.join(HERE, "does-not-exist.md")]), 1)


if __name__ == "__main__":
    unittest.main()
