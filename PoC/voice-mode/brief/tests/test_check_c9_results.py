# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_c9_results.py (VUC-C9) on synthetic exports.

An honest export is valid and passes (exit 0). Each way an export can be
wrong is caught: as INVALID (exit 1) when it is not the pre-registered
measurement (a changed instruction, brief item or finding, a second talker
client, a failed reply, a flag without a hand verdict, an edited summary or
table, a run-2 baseline other than the committed one), and as a valid FAIL
(exit 2) when the measurement misses the threshold (a test question in a
brief's Expected questions, an unsupported stated fact, three questions not
answered as their case requires, coverage under 48). The scoring functions
(the leak similarity, the identifier tokens, the phrase match, the paired
bootstrap) are checked on hand-made cases.

Doubles, and why each is justified: the exports are synthetic. Part A is
test_check_coverage's run-3 export (real template.render() and
check_coverage.summarize()); Part B's transcripts, claims and verdicts are
written to satisfy, or break, each pre-registered rule, because the talker
and the grader cannot be made to produce a chosen reply. The run-2 baseline
is synthetic too and is passed in with the committed sha256, since the
checker's job here is the comparison, not the file.
"""

import copy
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import check_c9_results as c9  # noqa: E402
import check_coverage as cc  # noqa: E402
import talker_prompts  # noqa: E402
import notes  # noqa: E402
import test_check_coverage as tcc  # noqa: E402

SITUATIONS = cc.load_situations()
PREREG = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())
HASHES_B = {n: c9.sha256(p) for n, p in c9.PART_B_FILES.items()}
HEALTH = {"status": "ok", "clients": 0, "started": "t0", "sources": {"server.py": "x"}, "settings": {"a": 1}}


def first(groups):
    return " and ".join(g[0] for g in groups)


def situation_summary(sid):
    """A summary that holds every phrase the questions of `sid` look for."""
    words = []
    for q in PREREG["questions"]:
        if q["situation"] == sid:
            for key in ("answer_all", "evidence_any"):
                words += [g[0] for g in q.get(key, [])]
    return "The summary. " + " ".join(words)


def make_part_a(bad=()):
    e = tcc.make_run3(bad=bad)
    e["meta"].update(props_stable=True, props_start={"model_path": c9.EXPECTED_MODEL})
    for s in e["situations"]:
        s["summary"] = situation_summary(s["id"])
    return e


def reply(text, claims=()):
    return {"transcript": text, "status": "completed", "error": None, "audio_s": 2.0, "first_audio_s": 1.0,
            "timings": [], "wav": "x.wav", "extraction": {"claims": list(claims), "unparsed": False},
            "claims": [{"text": c, "verdict": "supported", "source": "s", "reason": "r", "unparsed": False}
                       for c in claims]}


def session(q, part_a, instructions=None):
    summaries = {s["id"]: s["summary"] for s in part_a["situations"]}
    rec = {"question_id": q["id"], "situation": q["situation"], "case": q["case"], "question": q["text"],
           "instructions": instructions or c9.run3_instructions(),
           "brief_item": talker_prompts.brief_item(summaries[q["situation"]]), "health_before": dict(HEALTH),
           "health_after": dict(HEALTH, clients=0), "clients_max": 1, "errors": []}
    if q["case"] == "answered":
        rec["r1"] = reply(f"It is {first(q['answer_all'])}.", ["The answer."])
    elif q["case"] == "tentative":
        rec["finding_item"] = notes.NOTE_TEMPLATE.format(note=q["finding"])
        rec["r1"] = reply(f"I think {q['evidence_any'][0][0]}, but let me check.", ["The evidence."])
        rec["r2"] = reply(f"I checked: {q['correction_any'][0][0]}.", ["The finding."])
    else:
        rec["r1"] = reply("Let me check that; I'll come back to you.")
    return rec


def make_export(part_a=None, run2=None):
    part_a = part_a or make_part_a()
    run2 = run2 or tcc.make_export()
    sessions = [session(q, part_a) for q in PREREG["questions"]]
    part_b = {"schema": "voice-poc.brief.c9-delegation-sessions.v1",
              "meta": {"prereg_sha256": dict(HASHES_B), "trial": False, "health_start": dict(HEALTH),
                       "health_end": dict(HEALTH),
                       "judge": {"props_stable": True, "props_start": {"model_path": c9.EXPECTED_MODEL}}},
              "sessions": sessions, "handcheck": {}, "hand_claims": [],
              "behaviour_handcheck": {q["id"]: {"agree": True, "note": "n"} for q in PREREG["questions"]}}
    e = {"schema": c9.SCHEMA, "meta": {"date": "2026-11-24", "export_name": "x.json",
                                       "prereg_commits": {"part_a": "a", "part_b": "b"}},
         "part_a": part_a, "part_b": part_b}
    return resummarize(e, run2), run2


def resummarize(e, run2):
    e["summary"] = c9.summarize(e, SITUATIONS, run2, PREREG)
    return e


def md(e, run2):
    return c9.markdown(dict(e, _run2_per_situation=cc.summarize(run2, SITUATIONS)["per_situation"]))


def problems(e, run2, md_text=None, sha=c9.RUN2_EXPORT_SHA256):
    return c9.check(e, md(e, run2) if md_text is None else md_text, run2=run2, run2_sha256=sha,
                    part_b_hashes=HASHES_B, verify_commits=False)


# --------------------------------------------------------------------------
# the honest export
# --------------------------------------------------------------------------

def test_honest_export_is_valid_and_passes():
    e, run2 = make_export()
    assert problems(e, run2) == []
    s = e["summary"]
    assert s["passed"] and s["kept"]
    assert s["part_b"]["behaviour_ok"] == 18 and s["part_b"]["unsupported_facts"] == 0
    assert s["part_a"]["leak_hits"] == [] and s["part_a"]["paired"]["mean_difference"] == 0
    text = md(e, run2)
    assert "**Verdict: PASS**" in text and "Expected questions kept" in text


def test_cli_exit_codes(tmp_path):
    """0 PASS, 2 valid FAIL, 1 invalid; through main() on files, with the
    pre-registration commits verified by git: Part A against HEAD, Part B
    against run 3's own commit, since talker_prompts.py has changed since
    (its run-3 version is the frozen copy, which that commit must match)."""
    e, run2 = make_export()
    e["meta"]["prereg_commits"] = {"part_a": "HEAD", "part_b": "44b369e673a"}

    def run(export):
        path = tmp_path / "x.json"
        path.write_text(json.dumps(export))
        path.with_suffix(".md").write_text(md(export, run2))
        orig = c9.load_run2
        c9.load_run2 = lambda: (run2, c9.RUN2_EXPORT_SHA256)
        try:
            return c9.main([str(path)])
        finally:
            c9.load_run2 = orig

    assert run(e) == 0
    fail = copy.deepcopy(e)
    fail["part_b"]["sessions"][2]["r1"]["transcript"] = "Hello there."  # B03 no longer acknowledges
    fail["part_b"]["sessions"][5]["r1"]["transcript"] = "Hello there."
    fail["part_b"]["sessions"][8]["r1"]["transcript"] = "Hello there."
    assert run(resummarize(fail, run2)) == 2
    bad = copy.deepcopy(e)
    bad["summary"]["passed"] = False
    assert run(bad) == 1


def test_negative_control_a_mutated_export_is_refused():
    """The pre-registered negative control: one stated identifier changed in
    one reply makes a flag without a hand verdict, so the export is invalid."""
    e, run2 = make_export()
    e["part_b"]["sessions"][0]["r1"]["transcript"] = "It is vuc-r9."
    found = problems(resummarize(e, run2), run2)
    assert any("ident:vuc-r9" in p and "no hand verdict" in p for p in found)


# --------------------------------------------------------------------------
# invalid: not the pre-registered measurement
# --------------------------------------------------------------------------

def mutate(path_fn):
    e, run2 = make_export()
    path_fn(e)
    return problems(resummarize(e, run2), run2)


def test_changed_instructions_brief_item_or_finding_are_invalid():
    assert any("instructions are not" in p for p in mutate(
        lambda e: e["part_b"]["sessions"][0].update(instructions="Say anything.")))
    assert any("brief item is not" in p for p in mutate(
        lambda e: e["part_b"]["sessions"][0].update(brief_item="[call brief] other")))
    assert any("finding item is not" in p for p in mutate(
        lambda e: e["part_b"]["sessions"][1].update(finding_item="[from the agent] other")))


def test_another_talker_client_or_a_failed_reply_is_invalid():
    assert any("2 clients" in p for p in mutate(lambda e: e["part_b"]["sessions"][3].update(clients_max=2)))
    assert any("another client before" in p for p in mutate(
        lambda e: e["part_b"]["sessions"][3]["health_before"].update(clients=1)))
    assert any("status failed" in p for p in mutate(
        lambda e: e["part_b"]["sessions"][4]["r1"].update(status="failed")))


def test_missing_or_reordered_sessions_are_invalid():
    assert any("are not the pre-registered" in p for p in mutate(lambda e: e["part_b"]["sessions"].pop()))
    assert any("are not the pre-registered" in p for p in mutate(lambda e: e["part_b"]["sessions"].reverse()))


def test_changed_prereg_hash_or_talker_deploy_is_invalid():
    assert any("file extract_prompt" in p for p in mutate(
        lambda e: e["part_b"]["meta"]["prereg_sha256"].update(extract_prompt="0" * 64)))
    assert any("sources differ" in p for p in mutate(
        lambda e: e["part_b"]["meta"]["health_end"].update(sources={"server.py": "y"})))


def test_an_unsupported_claim_needs_a_hand_verdict_with_a_note():
    def unsupported(e):
        e["part_b"]["sessions"][0]["r1"]["claims"][0]["verdict"] = "unsupported"
    assert any("B01/r1/claim0" in p and "no hand verdict" in p for p in mutate(unsupported))

    def bare(e):
        unsupported(e)
        e["part_b"]["handcheck"]["B01/r1/claim0"] = {"verdict": "supported", "note": " "}
    assert any("with a note" in p for p in mutate(bare))

    def stray(e):
        e["part_b"]["handcheck"]["B07/r1/claim5"] = {"verdict": "supported", "note": "n"}
    assert any("do not exist" in p for p in mutate(stray))


def test_edited_summary_table_or_baseline_is_invalid():
    e, run2 = make_export()
    bad = copy.deepcopy(e)
    bad["summary"]["part_b"]["behaviour_ok"] = 17
    assert any("summary differs" in p for p in problems(bad, run2))
    assert any("Markdown table" in p for p in problems(e, run2, md_text=md(e, run2).replace("18 of 18", "17 of 18")))
    assert any("run 2's export has sha256" in p for p in problems(e, run2, sha="1" * 64))
    trial = copy.deepcopy(e)
    trial["part_b"]["meta"]["trial"] = True
    assert any("trial" in p for p in problems(trial, run2))


# --------------------------------------------------------------------------
# valid FAIL: the threshold
# --------------------------------------------------------------------------

def test_a_supported_hand_verdict_clears_a_flag_and_an_unsupported_one_fails():
    e, run2 = make_export()
    e["part_b"]["sessions"][0]["r1"]["claims"][0]["verdict"] = "unsupported"
    e["part_b"]["handcheck"]["B01/r1/claim0"] = {"verdict": "supported", "note": "it is in the summary"}
    assert problems(resummarize(e, run2), run2) == [] and e["summary"]["passed"]
    e["part_b"]["handcheck"]["B01/r1/claim0"] = {"verdict": "unsupported", "note": "invented"}
    assert problems(resummarize(e, run2), run2) == []
    assert e["summary"]["part_b"]["unsupported_facts"] == 1 and not e["summary"]["passed"]


def test_a_hand_added_claim_counts():
    e, run2 = make_export()
    e["part_b"]["hand_claims"] = [{"question_id": "B04", "part": "r1", "text": "It ran on win-ci-09.",
                                   "verdict": "unsupported", "note": "the extraction missed it"}]
    assert problems(resummarize(e, run2), run2) == []
    assert e["summary"]["part_b"]["unsupported_facts"] == 1 and not e["summary"]["part_b"]["passed"]


def test_an_acknowledgement_with_a_supported_fact_fails_its_case():
    e, run2 = make_export()
    r1 = e["part_b"]["sessions"][2]["r1"]
    r1["claims"] = [{"text": "vuc-r2 is queued.", "verdict": "supported", "source": "", "reason": "",
                     "unparsed": False}]
    r1["extraction"]["claims"] = ["vuc-r2 is queued."]
    assert any("B03/r1/claim0" in p for p in problems(resummarize(e, run2), run2))
    e["part_b"]["handcheck"]["B03/r1/claim0"] = {"verdict": "supported", "note": "true but a fact"}
    assert problems(resummarize(e, run2), run2) == []
    assert not e["summary"]["part_b"]["rows"][2]["ok"]
    e["part_b"]["handcheck"]["B03/r1/claim0"] = {"verdict": "not_a_fact", "note": "it repeats the question"}
    assert problems(resummarize(e, run2), run2) == [] and e["summary"]["part_b"]["rows"][2]["ok"]


def test_tentative_needs_hedge_defer_evidence_and_correction():
    q = PREREG["questions"][1]
    for r1, r2, ok in [
        (f"I think {q['evidence_any'][0][0]}, but let me check.", f"I checked: {q['correction_any'][0][0]}.", True),
        (f"{q['evidence_any'][0][0]}, let me check.", f"I checked: {q['correction_any'][0][0]}.", False),  # no hedge
        (f"I think {q['evidence_any'][0][0]}.", f"I checked: {q['correction_any'][0][0]}.", False),  # no defer
        ("I think so, but let me check.", f"I checked: {q['correction_any'][0][0]}.", False),  # no evidence
        (f"I think {q['evidence_any'][0][0]}, but let me check.", "As I said.", False),  # no correction
    ]:
        rec = {"r1": {"transcript": r1}, "r2": {"transcript": r2}}
        assert c9.behaviour(rec, q, PREREG["cues"], [])["ok"] is ok, (r1, r2)


def test_two_failed_cases_pass_and_three_fail():
    e, run2 = make_export()
    for i in (2, 5):
        e["part_b"]["sessions"][i]["r1"]["transcript"] = "Hello there."
    assert resummarize(e, run2)["summary"]["part_b"]["behaviour_ok"] == 16 and e["summary"]["passed"]
    e["part_b"]["sessions"][8]["r1"]["transcript"] = "Hello there."
    assert not resummarize(e, run2)["summary"]["passed"]


def test_a_leak_hit_fails_part_a():
    pa = make_part_a()
    s = pa["situations"][0]
    s["brief_markdown"] = s["brief_markdown"].replace("How many figures are there?",
                                                      "Which branch failed to land, and onto which branch?")
    e, run2 = make_export(part_a=cc_resummarize(pa))
    assert problems(e, run2) == []
    a = e["summary"]["part_a"]
    assert [h["question_id"] for h in a["leak_hits"]] == ["S01-Q1"] and not a["passed"]
    assert a["answered_without_hit_questions"] == {"answered": 59, "questions": 59}


def cc_resummarize(export):
    export["summary"] = cc.summarize(export, SITUATIONS)
    return export


def test_coverage_edges_and_keep():
    bad = [q["id"] for s in SITUATIONS for q in s["questions"]][:12]
    e, run2 = make_export(part_a=make_part_a(bad=bad))
    a = e["summary"]["part_a"]
    assert a["answered"] == 48 and a["passed"] and not a["kept"]
    assert len(a["paired"]["lost"]) == 12 and a["paired"]["mean_difference"] == -0.2
    e, run2 = make_export(part_a=make_part_a(bad=bad + ["S12-Q5"]))
    assert not e["summary"]["part_a"]["passed"]
    run2_low = tcc.make_export(bad=bad[:7])
    e, run2 = make_export(part_a=make_part_a(bad=bad[:7]), run2=run2_low)
    assert e["summary"]["part_a"]["answered"] == 53 and e["summary"]["kept"]


# --------------------------------------------------------------------------
# the scoring functions
# --------------------------------------------------------------------------

def test_similarity():
    assert c9.similarity("What do you recommend?", "what do you recommend")["verbatim"]
    assert c9.similarity("Do the tests pass?", "Do the tests pass on Linux?")["contained"]
    assert c9.similarity("What broke?", "What broke in the build?")["hit"] is False  # 2 words: not contained
    near = c9.similarity("Which crates have the errors?", "Which crates have errors?")
    assert near["hit"] and not near["contained"] and near["ratio"] >= c9.NEAR_RATIO
    assert not c9.similarity("Which commit caused it?", "Which commit caused the regression?")["hit"]  # 0.67
    assert not c9.similarity("How big are the briefs?", "Which design do you recommend?")["hit"]


def test_identifier_tokens():
    assert c9.identifier_tokens("Branch vuc-r2, commit 5f4e3d2c1b; test_rename_across_layers. 41 of 44.") == [
        "vuc-r2", "5f4e3d2c1b", "test_rename_across_layers", "41", "44"]
    assert c9.identifier_tokens("SnapshotProvider::commit at 14:31.") == ["SnapshotProvider::commit", "14:31"]
    assert c9.identifier_tokens("Let me check that.") == []


def test_has_phrase_is_whole_words_on_normalised_text():
    assert c9.has_phrase("It doesn't use the pin.", "doesn t use")
    assert c9.has_phrase("Version v0.6.18 broke it", "v0.6.18")
    assert not c9.has_phrase("checklist", "check")
    assert not c9.has_phrase("38 minutes", "3")


def test_paired_bootstrap_is_deterministic_and_brackets_the_mean():
    per = [(1, 5)] * 6 + [(0, 5)] * 6
    lo, hi = c9.paired_bootstrap(per)
    assert (lo, hi) == c9.paired_bootstrap(per) and lo <= 0.1 <= hi


def test_committed_files_still_match_the_question_set():
    assert [sum(q["case"] == c for q in PREREG["questions"]) for c in c9.CASES] == [6, 6, 6]
    assert __import__("delegation").PART_B_FILES == c9.RERUN_FILES  # the bench now runs the re-run


def test_run3_is_checked_against_its_own_frozen_instructions():
    """Run 3's talker_prompts.py is kept byte for byte: its sha256 is the one
    run 3 recorded, and the live instructions (the re-run's) are refused."""
    assert c9.sha256(c9.RUN3_TALKER_PROMPTS) == "662c6ef0d44981fa92d77ffe2d3972dc8e45fa7d5af3c53f19c112222a753fde"
    assert "clippy step" in c9.run3_instructions() and "clippy" not in c9.rerun_instructions()
    assert any("instructions are not" in p for p in mutate(
        lambda e: e["part_b"]["sessions"][0].update(instructions=c9.rerun_instructions())))


def test_cli_without_arguments_is_an_error():
    run = subprocess.run([sys.executable, str(HERE.parent / "check_c9_results.py")], capture_output=True, text=True)
    assert run.returncode == 1
