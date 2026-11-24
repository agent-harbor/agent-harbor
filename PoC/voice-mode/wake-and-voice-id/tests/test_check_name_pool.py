# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Manager-name pool checker (check_name_pool.py,
manager_name_pool_meets_the_bar) on synthetic name-selection.md and
Voice-Activation.md texts, and the mutations it must reject.

    python3 -m unittest discover -s PoC/voice-mode/wake-and-voice-id/tests

Standard library unittest, like the checker itself, so both run with a plain
python3 and need no dev shell or model. (The latency tests next door use
pytest because their code under test runs in the PoC's dev shell; this
checker does not.)

Doubles, and why they are justified: the texts here are synthetic markdown
written by the test, because the real name-selection.md passes and so
cannot show that the checker rejects a failing admitted name, a dropped
passing name, an admitted "Harbor", a stated pool size that disagrees, or a
spec pool table whose names, categories or measurements disagree.
The real files are checked by the command in VMP-M9's Verification entry,
and the last test runs the checker on them too.
"""

import os
import re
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

| Name | Category            | Detected     | Whisper      | Real speech  |
| ---- | ------------------- | ------------ | ------------ | ------------ |
| Vega | Classical and stars | 19/24, 24/24 | 15/16, 16/16 | none on 41   |
| Onyx | Classical and stars | 21/24        | 16/16        | not measured |

### Left out by rule 1

- **Drake**: an ordinary word.

## What makes a good name

Text.
"""

SPEC_TABLE = """\
| Category            | Name | Syllables | Detected     | Heard        | Real speech  |
| ------------------- | ---- | --------- | ------------ | ------------ | ------------ |
| Classical and stars | Onyx | 2         | 21/24        | 16/16        | not measured |
| Classical and stars | Vega | 2         | 19/24, 24/24 | 15/16, 16/16 | none         |
"""


def spec(size_sentence="The admitted pool holds 2 names (2026-11-04).", table=SPEC_TABLE):
    """A synthetic Voice-Activation.md: the pool-size sentence and the pool
    table, as "The suggestion pool" states them."""
    return f"{size_sentence}\n\n{table}\n"


SPEC = spec()


def run(selection, spec=SPEC):
    return checker.check(selection, spec)[0]


def run_pool(selection):
    """The failures of checks 1 to 5 only. A test that swaps a name in the
    pool table also makes the synthetic spec's pool table disagree with it
    (check 6); that disagreement has its own tests below, so it is left
    out here to keep each test's expected list about one check."""
    return [f for f in run(selection) if "the spec's" not in f]


class CheckNamePool(unittest.TestCase):
    def test_a_pool_that_meets_the_bar_passes(self):
        failures, summary = checker.check(CANDIDATES + POOL, SPEC)
        self.assertEqual(failures, [])
        # Six names measured, Vega and Lyra twice: the tables were all read.
        self.assertEqual(summary, "2 admitted names, 6 measured, 1 left out by rule 1: ok")

    def test_an_admitted_name_below_the_bar_fails(self):
        # Jarvis replaces Onyx, so Onyx, which passes, is now dropped too.
        pool = POOL.replace("| Onyx |", "| Jarvis |")
        failures = run_pool(CANDIDATES + pool)
        self.assertEqual(len(failures), 2, failures)
        self.assertTrue(failures[0].startswith("Jarvis: admitted but below the bar"), failures)
        self.assertEqual(failures[1], "onyx: meets the bar but is neither admitted nor left out by rule 1")

    def test_a_name_below_the_bar_in_one_of_its_runs_fails(self):
        # Lyra passes run one and fails run two: it must meet the bar in
        # every run that measured it.
        pool = POOL.replace("| Onyx |", "| Lyra |")
        failures = run_pool(CANDIDATES + pool)
        self.assertEqual(len(failures), 2, failures)
        self.assertTrue(failures[0].startswith("Lyra: admitted but below the bar in a run"), failures)
        self.assertEqual(failures[1], "onyx: meets the bar but is neither admitted nor left out by rule 1")

    def test_an_admitted_name_below_the_bar_in_a_later_run_fails(self):
        # MN-Q19: Onyx is admitted on run one, and a later run that ranks the
        # pool again puts it below the bar. Entering that run in a candidate
        # table is enough for the checker to refuse Onyx; taking Onyx out of
        # the pool and the spec's table then passes, with nothing else to do.
        later_run = ("\n### Run three\n\n"
                     "| Name | Detected | False alarms | Whisper | Notes |\n"
                     "| ---- | -------- | ------------ | ------- | ----- |\n"
                     "| Onyx | 18/24    | none         | 16/16   |       |\n")
        failures = run_pool(CANDIDATES + later_run + POOL)
        self.assertEqual(len(failures), 1, failures)
        self.assertTrue(failures[0].startswith("Onyx: admitted but below the bar in a run"), failures)
        pool = POOL.replace("| Onyx | Classical and stars | 21/24        | 16/16        | not measured |\n", "")
        table = SPEC_TABLE.replace("| Classical and stars | Onyx | 2         | 21/24        | 16/16        "
                                   "| not measured |\n", "")
        self.assertEqual(run(CANDIDATES + later_run + pool,
                             spec("The admitted pool holds 1 names (2026-11-12).", table)), [])

    def test_the_real_pool_refuses_a_name_that_failed_the_2026_11_12_run(self):
        # Hermes, Onyx and Marbles left the pool by MN-Q19 (2026-11-12); the
        # run that put them below the bar is in the real candidate tables, so
        # admitting any of them again is refused by the every-run rule alone.
        with open(checker.SELECTION, encoding="utf-8") as f:
            selection = f.read()
        with open(checker.SPEC, encoding="utf-8") as f:
            spec_text = f.read()
        # The row goes right under the header of the admitted pool's table
        # (its header and separator lines), whatever the column widths.
        header = re.search(r"^\| Name +\| Category +\|.*\n\|[-| ]+\|\n", selection, re.M)
        self.assertIsNotNone(header)
        self.assertEqual(checker.check(selection, spec_text)[0], [])
        for name, category in (("Hermes", "Classical and stars"), ("Onyx", "Classical and stars"),
                               ("Marbles", "Pets and playful")):
            row = f"| {name} | {category} | 21/24 | 16/16 | none on 41 |\n"
            readmitted = selection[:header.end()] + row + selection[header.end():]
            failures = checker.check(readmitted, spec_text)[0]
            self.assertTrue(any(f.startswith(f"{name}: admitted but below the bar in a run") for f in failures),
                            (name, failures))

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
        failures = run_pool(candidates + pool)
        self.assertEqual(failures, ["Harbor is admitted"])
        failures = run_pool(CANDIDATES + POOL.replace("| Onyx |", "| Harbor |"))
        self.assertIn("Harbor is admitted", failures)
        self.assertTrue(any(f.startswith("Harbor: admitted but below the bar") for f in failures), failures)

    def test_a_pool_size_that_disagrees_with_the_spec_fails(self):
        failures = run(CANDIDATES + POOL, spec("The admitted pool holds 3 names (2026-11-04)."))
        self.assertEqual(failures, ["specs/Voice-Activation.md says 3 names, the pool has 2"])

    def test_a_spec_that_states_no_pool_size_fails(self):
        failures = run(CANDIDATES + POOL, spec("The admitted pool holds many names."))
        self.assertEqual(failures, ["specs/Voice-Activation.md does not state the pool size"])

    def test_a_missing_pool_table_fails(self):
        failures = run(CANDIDATES, spec("The admitted pool holds 0 names."))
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

    def test_a_spec_without_a_pool_table_fails(self):
        failures = run(CANDIDATES + POOL, spec(table=""))
        self.assertEqual(failures, ["specs/Voice-Activation.md has no pool table "
                                    "(Category, Name, Detected, Heard, Real speech)"])

    def test_a_name_missing_from_the_spec_table_fails(self):
        table = SPEC_TABLE.replace("| Classical and stars | Onyx | 2         | 21/24        | 16/16        "
                                   "| not measured |\n", "")
        failures = run(CANDIDATES + POOL, spec(table=table))
        self.assertEqual(failures, ["Onyx: admitted in name-selection.md but not in the spec's pool table"])

    def test_a_spec_name_that_is_not_admitted_fails(self):
        # Lyra, measured and below the bar in its second run, in the spec's
        # table and not in the pool: the spec may not suggest it.
        table = SPEC_TABLE + "| Classical and stars | Lyra | 2         | 21/24, 12/24 | 16/16, 13/16 | none         |\n"
        failures = run(CANDIDATES + POOL, spec(table=table))
        self.assertEqual(failures, ["Lyra: in the spec's pool table but not admitted in name-selection.md"])

    def test_a_name_listed_twice_in_the_spec_table_fails(self):
        table = SPEC_TABLE + "| Maritime            | Onyx | 2         | 21/24        | 16/16        | not measured |\n"
        failures = run(CANDIDATES + POOL, spec(table=table))
        self.assertEqual(failures, ["Onyx: listed twice in the spec's pool table"])

    def test_a_category_that_disagrees_fails(self):
        table = SPEC_TABLE.replace("| Classical and stars | Onyx |", "| Maritime            | Onyx |")
        failures = run(CANDIDATES + POOL, spec(table=table))
        self.assertEqual(failures, ["Onyx: the spec's category is 'Maritime', name-selection.md's is 'Classical and stars'"])

    def test_a_category_that_differs_only_in_case_fails(self):
        # Onboarding shows the spec's category labels, so the two files must
        # spell them the same way.
        pool = POOL.replace("| Onyx | Classical and stars |", "| Onyx | classical and stars |")
        failures = run(CANDIDATES + pool)
        self.assertEqual(failures, ["Onyx: the spec's category is 'Classical and stars', "
                                    "name-selection.md's is 'classical and stars'"])

    def test_a_measurement_that_disagrees_with_the_runs_fails(self):
        for old, new, expected in (
            ("| 21/24        | 16/16        | not measured |", "| 24/24        | 16/16        | not measured |",
             "Onyx: the spec's detected is 24/24, the runs measured 21/24"),
            # A run left out: Vega was measured twice and the spec must show both.
            ("| 19/24, 24/24 | 15/16, 16/16 |", "| 24/24        | 15/16, 16/16 |",
             "Vega: the spec's detected is 24/24, the runs measured 19/24, 24/24"),
            # The later run left out: the first value alone is not enough.
            ("| 19/24, 24/24 | 15/16, 16/16 |", "| 19/24        | 15/16, 16/16 |",
             "Vega: the spec's detected is 19/24, the runs measured 19/24, 24/24"),
            # The runs in the wrong order.
            ("| 19/24, 24/24 | 15/16, 16/16 |", "| 19/24, 24/24 | 16/16, 15/16 |",
             "Vega: the spec's heard is 16/16, 15/16, the runs measured 15/16, 16/16"),
        ):
            failures = run(CANDIDATES + POOL, spec(table=SPEC_TABLE.replace(old, new)))
            self.assertEqual(failures, [expected], (old, new))

    def test_a_real_speech_result_that_disagrees_fails(self):
        table = SPEC_TABLE.replace("| 16/16        | not measured |", "| 16/16        | none         |")
        failures = run(CANDIDATES + POOL, spec(table=table))
        self.assertEqual(failures, ["Onyx: the spec's real speech is 'none', name-selection.md's is 'not measured'"])

    def test_the_real_files_pass(self):
        self.assertEqual(checker.main([]), 0)

    def test_the_command_line_reports_an_unreadable_file(self):
        self.assertEqual(checker.main(["--selection", os.path.join(HERE, "does-not-exist.md")]), 1)


if __name__ == "__main__":
    unittest.main()
