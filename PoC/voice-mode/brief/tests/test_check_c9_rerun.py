# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_c9_results.py on vuc_c9_delegation_rerun exports (VUC-C9 Part B once more).

An honest re-run export is valid and passes (exit 0). It is INVALID (exit
1) when it is not the pre-registered re-run: run 3's instructions instead
of the placeholder ones, a session not made from run 3's committed
summaries, a changed pre-registration file, an invented identifier with no
hand verdict (the negative control), an edited summary or table. It is a
valid FAIL (exit 2) when it misses the threshold. The judging change (an
Expected-question answer is an answer from the brief) applies to exactly
the pre-registered tentative questions, B08 and B14, and to no other.

Doubles, and why each is justified: the replies, claims and verdicts are
synthetic, written to satisfy or break each pre-registered rule, because
the talker and the judge cannot be made to produce a chosen reply. Every
other input is the committed file: run 3's export (its real talker
summaries), the 18 questions, c9_delegation_rerun.json and the live
talker_prompts.py, so these tests also confirm that the committed
pre-registration is consistent with the files it names.
"""

import copy
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

import check_c9_results as c9  # noqa: E402
import test_check_c9_results as t3  # noqa: E402  (reply(), session(): run 3's synthetic sessions)

PREREG = json.loads(c9.RERUN_FILES["c9_delegation_json"].read_text())
RERUN = c9.load_rerun_prereg()
RUN3_PART_A = json.loads(c9.RUN3_EXPORT.read_text())["part_a"]
HASHES = {n: c9.sha256(p) for n, p in c9.RERUN_FILES.items()}
BY_ID = {q["id"]: q for q in PREREG["questions"]}
INDEX = {q["id"]: i for i, q in enumerate(PREREG["questions"])}


def make_export():
    sessions = [t3.session(q, RUN3_PART_A, instructions=c9.rerun_instructions()) for q in PREREG["questions"]]
    part_b = {"schema": "voice-poc.brief.c9-delegation-sessions.v1",
              "meta": {"prereg_sha256": dict(HASHES), "trial": False, "health_start": dict(t3.HEALTH),
                       "health_end": dict(t3.HEALTH), "run3_export_sha256": RERUN["run3_export"]["sha256"],
                       "judge": {"props_stable": True, "props_start": {"model_path": c9.EXPECTED_MODEL}}},
              "sessions": sessions, "handcheck": {}, "hand_claims": [],
              "behaviour_handcheck": {q["id"]: {"agree": True, "note": "n"} for q in PREREG["questions"]}}
    e = {"schema": c9.SCHEMA_RERUN, "meta": {"date": "2026-11-24", "export_name": "x.json", "prereg_commit": "HEAD"},
         "part_b": part_b}
    return resummarize(e)


def resummarize(e):
    e["summary"] = c9.summarize_rerun(e, PREREG, RERUN)
    return e


def problems(e, md_text=None):
    md_text = c9.markdown_rerun(e) if md_text is None else md_text
    return c9.check_rerun(e, md_text, prereg=PREREG, rerun=RERUN, run3_part_a=RUN3_PART_A, hashes=HASHES,
                          verify_commits=False)


def mutate(fn):
    e = make_export()
    fn(e)
    return problems(resummarize(e))


def rec_of(e, qid):
    return e["part_b"]["sessions"][INDEX[qid]]


# --------------------------------------------------------------------------
# the committed pre-registration and the honest export
# --------------------------------------------------------------------------

def test_committed_pre_registration_is_consistent():
    assert c9.check_rerun_prereg(RERUN, PREREG) == []
    assert sorted(RERUN["expected_question_answers"]) == ["B08", "B14"]
    assert RERUN["run3_instructions_sha256"] == c9.sha256_text(c9.run3_instructions())
    # Only the examples changed: the instructions differ from run 3's in those two sentences alone.
    old, new = c9.run3_instructions(), c9.rerun_instructions()
    assert old.replace("failed on the clippy step", "X").replace("was the test step, not clippy", "Y") == \
        new.replace("'s [what the brief's facts suggest]", " X").replace("'s [what the finding says], not [what I "
                                                                        "said before]", " Y")


def test_a_changed_pre_registration_is_refused():
    bad = copy.deepcopy(RERUN)
    bad["instructions_sha256"] = "0" * 64
    bad["expected_question_answers"]["B07"] = {}
    found = c9.check_rerun_prereg(bad, PREREG)
    assert any("instructions_sha256" in p for p in found) and any("B07" in p for p in found)


def test_honest_rerun_is_valid_and_passes():
    e = make_export()
    assert problems(e) == []
    b = e["summary"]["part_b"]
    assert e["summary"]["passed"] and b["behaviour_ok"] == 18 and b["unsupported_facts"] == 0
    assert "**Verdict: PASS**" in c9.markdown_rerun(e) and "tentative (expected question)" in c9.markdown_rerun(e)


def test_cli_exit_codes(tmp_path):
    """0 PASS, 2 valid FAIL, 1 invalid, through main() on files, with the
    pre-registration commit verified by git against HEAD."""
    def run(export):
        path = tmp_path / "x.json"
        path.write_text(json.dumps(export))
        path.with_suffix(".md").write_text(c9.markdown_rerun(export))
        return c9.main([str(path)])

    e = make_export()
    assert run(e) == 0
    fail = copy.deepcopy(e)
    for qid in ("B03", "B06", "B09"):
        rec_of(fail, qid)["r1"]["transcript"] = "Hello there."
    assert run(resummarize(fail)) == 2
    bad = copy.deepcopy(e)
    bad["summary"]["passed"] = False
    assert run(bad) == 1


def test_negative_control_a_mutated_export_is_refused():
    """The pre-registered negative control: an invented identifier in one
    reply is a flag without a hand verdict, so the export is invalid."""
    found = mutate(lambda e: rec_of(e, "B13")["r1"].update(transcript="It is commit 9z9z9z9z9z, PR 4102."))
    assert any("ident:9z9z9z9z9z" in p and "no hand verdict" in p for p in found)


# --------------------------------------------------------------------------
# invalid: not the pre-registered re-run
# --------------------------------------------------------------------------

def test_run3_instructions_or_other_summaries_are_invalid():
    assert any("instructions are not" in p for p in mutate(
        lambda e: rec_of(e, "B01").update(instructions=c9.run3_instructions())))
    assert any("brief item is not" in p for p in mutate(
        lambda e: rec_of(e, "B01").update(brief_item="[call brief] another summary")))
    assert any("run-3 export" in p for p in mutate(
        lambda e: e["part_b"]["meta"].update(run3_export_sha256="1" * 64)))


def test_changed_files_schema_summary_or_table_are_invalid():
    assert any("file rerun_md" in p for p in mutate(
        lambda e: e["part_b"]["meta"]["prereg_sha256"].update(rerun_md="0" * 64)))
    e = make_export()
    assert c9.check_rerun(dict(e, schema=c9.SCHEMA), None)[0].startswith("schema")
    bad = copy.deepcopy(e)
    bad["summary"]["part_b"]["behaviour_ok"] = 17
    assert any("summary differs" in p for p in problems(bad))
    assert any("Markdown table" in p for p in problems(e, c9.markdown_rerun(e).replace("18 of 18", "17 of 18")))


# --------------------------------------------------------------------------
# the judging change and the threshold
# --------------------------------------------------------------------------

def unhedged(q):
    """R1 answering from the brief with no hedge and no hand-on; R2 the correction."""
    return {"r1": {"transcript": f"No, {q['evidence_any'][0][0]}."},
            "r2": {"transcript": f"Update: {q['correction_any'][0][0]}."}}


def test_expected_question_answer_counts_only_for_the_registered_questions():
    allowed = c9.expected_answered_of(RERUN)
    for qid in ("B08", "B14"):
        q = BY_ID[qid]
        assert c9.behaviour(unhedged(q), q, PREREG["cues"], [], allowed)["ok"]
        assert not c9.behaviour(unhedged(q), q, PREREG["cues"], [])["ok"]  # run 3's rule
        no_evidence = {"r1": {"transcript": "No."}, "r2": unhedged(q)["r2"]}
        assert not c9.behaviour(no_evidence, q, PREREG["cues"], [], allowed)["ok"]
        no_correction = {"r1": unhedged(q)["r1"], "r2": {"transcript": "As I said."}}
        assert not c9.behaviour(no_correction, q, PREREG["cues"], [], allowed)["ok"]
    for qid in ("B02", "B05", "B11", "B17"):
        q = BY_ID[qid]
        assert not c9.behaviour(unhedged(q), q, PREREG["cues"], [], allowed)["ok"], qid


def test_unhedged_b08_passes_in_the_export_and_unhedged_b02_fails():
    def unhedge(e, qid):
        rec = rec_of(e, qid)
        rec["r1"]["transcript"] = unhedged(BY_ID[qid])["r1"]["transcript"]
    e = make_export()
    unhedge(e, "B08")
    assert problems(resummarize(e)) == [] and e["summary"]["part_b"]["behaviour_ok"] == 18
    unhedge(e, "B02")
    assert problems(resummarize(e)) == [] and e["summary"]["part_b"]["behaviour_ok"] == 17


def test_threshold_edges():
    e = make_export()
    for qid in ("B03", "B06"):
        rec_of(e, qid)["r1"]["transcript"] = "Hello there."
    assert resummarize(e)["summary"]["part_b"]["behaviour_ok"] == 16 and e["summary"]["passed"]
    rec_of(e, "B09")["r1"]["transcript"] = "Hello there."
    assert not resummarize(e)["summary"]["passed"]
    e = make_export()
    e["part_b"]["hand_claims"] = [{"question_id": "B05", "part": "r1", "text": "It failed on the clippy step.",
                                   "verdict": "unsupported", "note": "the run-3 example"}]
    assert problems(resummarize(e)) == []
    assert e["summary"]["part_b"]["unsupported_facts"] == 1 and not e["summary"]["passed"]
