# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_brain_results.py's named allowances (ALLOWANCES): an accepted gap in
one export's runs, decided by the operator for that export and that question
by name. The one entry is Q14 (a), decided 2026-11-19 by Zahary Karadjov:
the Grok browser brain export of 2026-11-19 is accepted with 2 repos runs in
place of 3.

No doubles: every test checks the real export as it is committed
(results/2026-11-19-m1-mini-grok-brain.{json,md}), copied into a temporary
directory with a README that links it, either unchanged or with one edit that
the allowance must not excuse (another file name, another question short of a
run, a single repos run, a missing run other than r3, a pause or a run the
other checks reject). The real export is what the allowance names, so it is
the input that shows the allowance applies to it and to nothing else; after an
edit that removes a run the summaries are recomputed (brain_bench.summary,
brain_bench.spoken_summary) so that only the edit itself is under test.
"""

import json
from pathlib import Path

import pytest

import brain_bench
import check_brain_results as checker

REAL = Path(checker.__file__).resolve().parent / "results" / "2026-11-19-m1-mini-grok-brain.json"
STEM = REAL.stem
OPTIONS = ["--host-mode", "m1-mini", "--browser", "grok", "--variants", "early-facts"]


def place(tmp_path, stem=STEM, fn=None):
    """The real export, under `stem` in tmp_path/results, after `fn(doc)`,
    and a README that links it; returns (json path, readme)."""
    doc = json.loads(REAL.read_text())
    if fn is not None:
        fn(doc)
        doc["summary"] = brain_bench.summary(doc["runs"])
        doc["spoken"] = brain_bench.spoken_summary(doc["runs"])
    results = tmp_path / "results"
    results.mkdir()
    js = results / f"{stem}.json"
    js.write_text(json.dumps(doc))
    (results / f"{stem}.md").write_text(REAL.with_suffix(".md").read_text())
    readme = tmp_path / "README.md"
    readme.write_text(f"see [results/{stem}.md](results/{stem}.md)\n")
    return js, readme


def run(js, readme, capsys):
    """The checker's command line on the placed export: (exit code, output lines)."""
    rc = checker.main([str(js), "--readme", str(readme), *OPTIONS])
    return rc, capsys.readouterr().out.splitlines()


def fails(lines):
    return [line for line in lines if line.startswith("FAIL ")]


def drop(utt, k):
    def fn(doc):
        doc["runs"] = [r for r in doc["runs"] if (r["utt"], r["repeat"]) != (utt, k)]
    return fn


def test_the_allowance_table_is_q14_a_and_nothing_else():
    assert list(checker.ALLOWANCES) == [(STEM, "repos")]
    entry = checker.ALLOWANCES[(STEM, "repos")]
    assert entry["runs"] == 2
    assert entry["decision"].startswith("accepted 2026-11-19 by Zahary Karadjov (Q14 a): ")
    for why in ("rejected", "6-conversation cap", "deleted"):
        assert why in entry["reason"]


def test_the_allowed_export_passes_and_prints_the_allowance(tmp_path, capsys):
    rc, lines = run(*place(tmp_path), capsys)
    assert rc == 0, lines
    notes = [line for line in lines if line.startswith("ALLOWANCE ")]
    assert len(notes) == 1, lines
    assert f"{STEM}/repos" in notes[0] and "early-facts/repos r3" in notes[0]
    assert checker.ALLOWANCES[(STEM, "repos")]["decision"] in notes[0]
    assert checker.ALLOWANCES[(STEM, "repos")]["reason"] in notes[0]
    assert any(line.startswith("ok: 5 accepted runs") and "1 allowed missing" in line for line in lines), lines


def test_the_allowance_is_printed_when_the_export_fails_too(tmp_path, capsys):
    js, readme = place(tmp_path)
    readme.write_text("nothing\n")
    rc, lines = run(js, readme, capsys)
    assert rc == 1
    assert fails(lines) == [f"FAIL README.md: does not link {STEM}.md"], lines
    assert sum(line.startswith("ALLOWANCE ") for line in lines) == 1, lines


def test_the_same_export_under_another_name_gets_no_relief(tmp_path, capsys):
    rc, lines = run(*place(tmp_path, stem="2026-11-19-m1-mini-grok-brain-copy"), capsys)
    assert rc == 1
    assert "FAIL missing run early-facts/repos r3" in lines
    assert any("did not alternate" in line for line in fails(lines)), lines
    assert not any("ALLOWANCE" in line for line in lines), lines


def test_another_question_short_of_a_run_fails(tmp_path, capsys):
    rc, lines = run(*place(tmp_path, fn=drop("branch", 3)), capsys)
    assert rc == 1
    assert "FAIL missing run early-facts/branch r3" in lines
    assert any("did not alternate" in line for line in fails(lines)), lines
    # repos r3 stays allowed: the allowance is for repos only.
    assert "FAIL missing run early-facts/repos r3" not in lines


def test_a_single_repos_run_gets_no_relief(tmp_path, capsys):
    rc, lines = run(*place(tmp_path, fn=drop("repos", 2)), capsys)
    assert rc == 1
    assert "FAIL missing run early-facts/repos r2" in lines
    assert "FAIL missing run early-facts/repos r3" in lines
    notes = [line for line in lines if line.startswith("ALLOWANCE ")]
    assert len(notes) == 1 and "NOT APPLIED" in notes[0], lines


def test_a_missing_run_other_than_r3_gets_no_relief(tmp_path, capsys):
    def r2_as_r3(doc):
        r = next(r for r in doc["runs"] if (r["utt"], r["repeat"]) == ("repos", 2))
        r["repeat"], r["name"] = 3, r["name"].replace("-repos-r2", "-repos-r3")

    rc, lines = run(*place(tmp_path, fn=r2_as_r3), capsys)
    assert rc == 1
    assert "FAIL missing run early-facts/repos r2" in lines
    notes = [line for line in lines if line.startswith("ALLOWANCE ")]
    assert len(notes) == 1 and "NOT APPLIED" in notes[0], lines


def repos_r2(doc):
    return next(r for r in doc["runs"] if (r["utt"], r["repeat"]) == ("repos", 2))


@pytest.mark.parametrize("edit, want", [
    (lambda doc: repos_r2(doc).update(paused_s=12.0), "each after the first must pause 60-180 s"),
    (lambda doc: repos_r2(doc).update(accepted=False, rejected=["edited"]), "not accepted"),
    (lambda doc: doc.pop("ah_build"), "no ah_build recorded"),
], ids=["pace", "validity", "account-route"])
def test_the_other_checks_still_apply_in_full(tmp_path, capsys, edit, want):
    rc, lines = run(*place(tmp_path, fn=edit), capsys)
    assert rc == 1
    assert any(want in line for line in fails(lines)), lines
    assert "FAIL missing run early-facts/repos r3" not in lines
