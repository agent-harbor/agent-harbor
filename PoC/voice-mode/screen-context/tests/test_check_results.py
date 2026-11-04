# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests of check_results.py (the VMP-M6 screen-context results check).

    python3 -m unittest discover -s PoC/voice-mode/screen-context/tests -v

Standard library only, like the checker (no pytest in this directory's
environment, and the checker runs under any python3).

No mocks. The fixtures are the real m4 results in ../results/ and copies of
them with one field changed (the mutations), written to a temporary directory
together with a log rendered by the bench's own print_table. A real run cannot
be made to fail on purpose (it needs the operator's unlocked screen and their
windows), so mutated copies of real runs are the negative cases.
"""

from __future__ import annotations

import contextlib
import copy
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(HERE))

import check_results as cr  # noqa: E402

RESULTS = HERE / "results"
CHROME = RESULTS / "2026-11-03-m4-chrome.json"
AX = RESULTS / "2026-11-03-m4-ax.json"
MACHINE = "Apple M4 Max"


def load(path: Path) -> dict:
    return json.loads(path.read_text())


def run_cli(argv: list[str]) -> int:
    """check_results.main with its report swallowed (it prints PASS/FAIL lines)."""
    with contextlib.redirect_stdout(io.StringIO()):
        return cr.main(argv)


class Case(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, name: str, results: dict, log: str | None = None) -> Path:
        """A results file and its log (the bench's table for it unless given)."""
        path = self.dir / name
        path.write_text(json.dumps(results, indent=2) + "\n")
        if log is None:
            log = cr.render_table(results) + f"\nwrote results/{path.stem}.json\n"
        path.with_suffix(".txt").write_text(log)
        return path

    def problems(self, results: dict, log: str | None = None) -> list[str]:
        path = self.write("2026-11-03-m4-x.json", results, log)
        return cr.check(results, path.with_suffix(".txt"), MACHINE)

    def assertFails(self, results: dict, fragment: str, log: str | None = None) -> None:
        problems = self.problems(results, log)
        self.assertTrue(any(fragment in p for p in problems), f"no problem with {fragment!r}: {problems}")


class RealResults(Case):
    """Negative control: the real files and their real logs pass."""

    def test_real_files_pass(self) -> None:
        for path in (CHROME, AX):
            with self.subTest(path.name):
                self.assertEqual(cr.check(load(path), path.with_suffix(".txt"), MACHINE), [])

    def test_cli_passes_with_the_readme(self) -> None:
        self.assertEqual(run_cli([str(CHROME), str(AX), "--machine", MACHINE, "--readme",
                                  str(HERE / "README.md")]), 0)

    def test_a_refused_sck_capture_still_passes(self) -> None:
        # The bench records SCK's refusal (-3811) and carries on with CGWindowList.
        r = load(CHROME)
        r["chrome"][cr.SCK] = {"error": "SCStreamErrorDomain -3811"}
        self.assertEqual(self.problems(r), [])

    def test_the_real_ax_file_holds_no_window_text(self) -> None:
        # Independent of the checker's rules: only these fields, only short strings.
        ax = load(AX)["ax"]
        for kind in ("terminal", "editor", "browser"):
            self.assertLessEqual(set(ax[kind]), cr.AX_KEYS)
            strings = [v for v in ax[kind].values() if isinstance(v, str)]
            self.assertTrue(all(len(s) <= 20 and "\n" not in s for s in strings), strings)


class ChromeMutations(Case):
    def test_locked_screen(self) -> None:
        r = load(CHROME)
        r["chrome"]["screen_locked"] = True
        self.assertFails(r, "screen_locked True")

    def test_blank_capture(self) -> None:
        r = load(CHROME)
        r["chrome"]["capture_blank"] = True
        self.assertFails(r, "capture_blank True")

    def test_skipped(self) -> None:
        r = load(CHROME)
        r["chrome"]["skipped"] = "the capture is blank"
        self.assertFails(r, "chrome.skipped")

    def test_no_screen_recording(self) -> None:
        r = load(CHROME)
        r["chrome"]["screen_recording"] = False
        self.assertFails(r, "Screen Recording is not granted")

    def test_missing_ocr_stage(self) -> None:
        r = load(CHROME)
        del r["chrome"][cr.OCR["accurate"]]
        self.assertFails(r, "OCR accurate (Chrome window)' is missing")

    def test_missing_cg_capture(self) -> None:
        r = load(CHROME)
        del r["chrome"][cr.CG]
        self.assertFails(r, "CGWindowListCreateImage (Chrome window, deprecated)' is missing")

    def test_recall_out_of_range(self) -> None:
        r = load(CHROME)
        r["chrome"][cr.OCR["fast"]]["identifier_recall"] = 1.2
        self.assertFails(r, "identifier_recall 1.2 is not in [0, 1]")

    def test_fewer_repetitions_than_meta(self) -> None:
        r = load(CHROME)
        r["chrome"][cr.PIPE["accurate"]]["n"] = 3
        self.assertFails(r, "n 3, expected meta.reps 5")

    def test_p90_below_median(self) -> None:
        r = load(CHROME)
        r["chrome"][cr.CG]["wall_ms_p90"] = 1.0
        self.assertFails(r, "is below the median")

    def test_summary_of_another_window(self) -> None:
        r = load(CHROME)
        r["chrome"]["example_summary"] = r["chrome"]["example_summary"].replace(
            "screen.py — chrome-probe", "Inbox — Gmail")
        self.assertFails(r, "is not the bench's page")

    def test_summary_with_foreign_identifiers(self) -> None:
        r = load(CHROME)
        r["chrome"]["example_summary"] += " operator_secret_token"
        self.assertFails(r, "identifiers not on the bench's page: ['operator_secret_token']")

    def test_summary_with_a_selection(self) -> None:
        r = load(CHROME)
        r["chrome"]["example_summary"] += "\nselection: something"
        self.assertFails(r, "has a selection")

    def test_ocr_text_stored(self) -> None:
        r = load(CHROME)
        r["chrome"][cr.OCR["fast"]]["lines"] = ["def identifiers(lines, limit):"]
        self.assertFails(r, "fields the bench does not write: ['lines']")


class AxMutations(Case):
    def test_not_trusted(self) -> None:
        r = load(AX)
        r["ax"]["trusted"] = False
        self.assertFails(r, "trusted False")

    def test_api_disabled(self) -> None:
        r = load(AX)
        r["ax"]["editor"]["error"] = "kAXErrorAPIDisabled (no Accessibility permission)"
        self.assertFails(r, "ax editor: AX error")

    def test_missing_target(self) -> None:
        r = load(AX)
        del r["ax"]["browser"]
        self.assertFails(r, "no browser was measured")

    def test_no_nodes(self) -> None:
        r = load(AX)
        r["ax"]["terminal"]["nodes"] = 0
        self.assertFails(r, "nodes 0")

    def test_window_texts_stored(self) -> None:
        r = load(AX)
        r["ax"]["terminal"]["texts"] = ["$ git status"]
        self.assertFails(r, "fields the bench does not write: ['texts']")

    def test_window_title_in_an_allowed_field(self) -> None:
        r = load(AX)
        r["ax"]["browser"]["app"] = "Google Chrome — " + "x" * 100
        self.assertFails(r, "window text must not be stored")

    def test_multiline_text_in_an_allowed_field(self) -> None:
        r = load(AX)
        r["ax"]["editor"]["app"] = "Cursor\nfn main()"
        self.assertFails(r, "window text must not be stored")

    def test_focused_role_that_is_not_a_role(self) -> None:
        r = load(AX)
        r["ax"]["terminal"]["focused_role"] = "user@host ~ %"
        self.assertFails(r, "is not an AX role")

    def test_selection_text_instead_of_a_flag(self) -> None:
        r = load(AX)
        r["ax"]["terminal"]["has_selection"] = "selected words"
        self.assertFails(r, "has_selection 'selected words' is not a flag")


class MetaAndLogMutations(Case):
    def test_other_machine(self) -> None:
        r = load(AX)
        r["meta"]["machine"] = "Apple M1 Pro"
        self.assertFails(r, "expected 'Apple M4 Max'")

    def test_load_not_recorded(self) -> None:
        r = load(CHROME)
        del r["meta"]["load_at_end"]
        self.assertFails(r, "meta.load_at_end None")

    def test_smoke_run(self) -> None:
        r = load(AX)
        r["meta"]["reps"] = 1
        for kind in ("terminal", "editor", "browser"):
            r["ax"][kind]["n"] = 1
        self.assertFails(r, "at least 5 repetitions")

    def test_no_stage(self) -> None:
        r = load(AX)
        del r["ax"]
        self.assertFails(r, "neither a chrome nor an ax stage")

    def test_log_with_dev_shell_output(self) -> None:
        r = load(AX)
        log = "direnv: error invalid line: CSC_NAME=Apple Development: Someone (TEAMID)\n" + AX.with_suffix(
            ".txt").read_text()
        self.assertFails(r, "dev-shell line(s)", log)

    def test_log_with_an_edited_number(self) -> None:
        r = load(AX)
        log = AX.with_suffix(".txt").read_text().replace("3.06", "2.06")
        self.assertFails(r, "not the bench's table", log)

    def test_log_of_other_results(self) -> None:
        r = load(AX)
        other = copy.deepcopy(r)
        other["ax"]["browser"]["wall_ms_median"] = 9.0
        log = cr.render_table(other) + "\nwrote results/2026-11-03-m4-x.json\n"
        self.assertFails(r, "not the bench's table", log)

    def test_log_with_trailing_output(self) -> None:
        r = load(AX)
        log = cr.render_table(r) + "\nwrote results/2026-11-03-m4-x.json\nmore output\n"
        self.assertFails(r, "expected only 'wrote", log)

    def test_missing_log(self) -> None:
        r = load(AX)
        path = self.write("2026-11-03-m4-y.json", r)
        path.with_suffix(".txt").unlink()
        self.assertTrue(any("console output is missing" in p for p in cr.check(r, path.with_suffix(".txt"), None)))

    def test_cli_fails_on_a_mutation_and_without_the_readme_link(self) -> None:
        r = load(CHROME)
        r["chrome"]["capture_blank"] = True
        path = self.write("2026-11-03-m4-z.json", r)
        self.assertEqual(run_cli([str(path)]), 1)
        good = self.write("2026-11-03-m4-w.json", load(AX))
        self.assertEqual(run_cli([str(good), "--readme", str(HERE / "README.md")]), 1)
        self.assertEqual(run_cli([str(good)]), 0)


if __name__ == "__main__":
    unittest.main()
