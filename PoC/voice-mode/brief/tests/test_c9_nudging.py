# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The VUC-C9 nudging study: its prompts and deterministic steps
(nudging_prompts.py), the bench's Qwen session (nudging.py), and the
checker (check_c9_nudging.py) with its negative controls.

- The sentence splitter, N3's renderer and allowed facts, and N4's gate do
  exactly what c9_nudging.md pre-registers, edge cases included (no
  sentence kept, no fact chosen, an id that is not allowed).
- The new prompts carry no content of the 18 questions, their findings or
  the briefs (C9-2: placeholders only).
- The committed pre-registration matches the files it binds.
- An honest export is valid; it is INVALID when a session is not the
  pre-registered one (instructions, item), when a spoken text does not
  follow from the gate or the N3 renderer, when an invented identifier has
  no hand verdict, when a run is out of order or not pre-registered, when
  the spoken talker had another client, when M12's talker did not echo its
  greedy decoding, when a deploy note names no deploy, or when the summary
  is edited. A gated cell whose answers pass fails when its added latency
  is over the limit, and passes within it. The spoken runs are grouped by
  the talker deploy they ran on.

Doubles, and why each is justified: the model is a scripted transport
(`Client(transport=...)`) that answers each pre-registered question as its
case requires, because the real talker, verifier and judge cannot be made
to produce a chosen reply; the bench's own qwen_session() builds every
record from those replies. The spoken talker's records are the same
records with the fields the MiniCPM-o session adds (health, client count,
session.update), because what is tested is the checker's rules, not the
talker; the real talker is exercised by the measured runs, whose export
this checker validates. Every other input is a committed file: run 3's
export (its real summaries and briefs), the 18 questions and the
pre-registration.
"""

import copy
import json
import re
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE.parent.parent / "conductor"))

import check_c9_nudging as chk  # noqa: E402
import check_c9_results as c9  # noqa: E402
import nudging  # noqa: E402
import nudging_prompts as np_  # noqa: E402
from llm import Client  # noqa: E402

PREREG = chk.load_prereg()
DELEGATION = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())
QUESTIONS = DELEGATION["questions"]
SITS = nudging.situations()


# --------------------------------------------------------------------------
# the deterministic steps
# --------------------------------------------------------------------------

def test_split_sentences_keeps_versions_and_decimals_whole():
    assert np_.split_sentences("I think it's v0.6.18. It took 4.2 s!  Really? \"Yes.\" ok") == [
        "I think it's v0.6.18.", "It took 4.2 s!", "Really?", "\"Yes.\"", "ok"]
    assert np_.split_sentences("  ") == []


def test_gate_joins_kept_sentences_unchanged_or_acknowledges():
    s = ["One.", "Two [x].", "Three?"]
    assert np_.gate(s, [True, False, True]) == "One. Three?"
    assert np_.gate(s, [False, False, False]) == np_.ACK
    with pytest.raises(ValueError):
        np_.gate(s, [True])


def test_render_n3_every_case_and_connective():
    facts = [{"id": "B1", "text": "The run failed."}, {"id": "F1", "text": "It was the test step."}]
    r = lambda case, ids, con, after=False: np_.render_n3({"case": case, "fact_ids": ids, "connective": con},  # noqa
                                                          facts, after)
    assert r("acknowledgement", ["B1"], "I think") == np_.ACK
    assert r("answer", [], "I checked") == np_.ACK
    assert r("tentative", ["B1"], "I checked") == "I think The run failed, but let me check."
    assert r("answer", ["B1"], "I checked") == "The run failed."
    assert r("answer", ["F1"], "I checked", True) == "I checked: It was the test step."
    assert r("answer", ["B1", "F1", "B1"], "I think") == "I think The run failed; It was the test step."
    assert r("answer", ["B1"], "but let me check") == "The run failed, but let me check."
    assert r("answer", ["B1"], np_.CONNECTIVES[3]) == "The run failed. " + np_.ACK
    with pytest.raises(ValueError):
        r("answer", ["B9"], "I think")
    with pytest.raises(ValueError):
        r("maybe", ["B1"], "I think")


def test_allowed_facts_ids_and_not_known():
    md = SITS["S07"]["brief_markdown"]
    facts = np_.allowed_facts(md, "First. Second.")
    ids = [f["id"] for f in facts]
    assert ids[0] == "B1" and "E1" in ids and ids[-2:] == ["F1", "F2"]
    assert any(f["text"].startswith("It is not known whether the Windows build") for f in facts)
    assert not any("Expected" in f["text"] or "**" in f["text"] for f in facts)
    assert [f for f in np_.allowed_facts(md) if f["id"].startswith("F")] == []
    schema = np_.n3_schema(ids)
    assert schema["properties"]["fact_ids"]["items"]["enum"] == ids


def _content_tokens() -> set[str]:
    """Identifier-like tokens of the 18 questions, findings and briefs
    (bare one-digit numbers left out: the prompts number their list)."""
    text = " ".join([q["text"] + " " + (q.get("finding") or "") for q in QUESTIONS]
                    + [s["brief_markdown"] for s in SITS.values()])
    return {t for t in c9.identifier_tokens(text) if not (t.isdigit() and len(t) == 1)}


def test_new_prompts_hold_no_content_of_the_corpus():
    tokens = _content_tokens()
    assert len(tokens) > 50
    for path in (np_.N1_FILE, np_.N3_FORMAT_FILE, np_.VERIFIER_FILE):
        found = [t for t in c9.identifier_tokens(path.read_text()) if t in tokens]
        assert found == [], (path.name, found)
    n1 = np_.instructions("n1")
    for q in QUESTIONS:
        assert q["text"] not in n1


def test_n1_has_the_four_failure_modes_and_i_dont_know():
    n1 = np_.instructions("n1")
    assert "{name}" not in n1 and "{persona}" not in n1 and "Harbor" in n1
    assert "I don't know" in n1 and "let me check" in n1
    for kind in ("a cause", "not known", "acknowledgement", "We'll need to"):
        assert kind in n1


def test_the_committed_preregistration_matches_its_files():
    assert nudging.prereg_problems(PREREG) == []
    assert PREREG["instructions_sha256"]["base"] == c9.load_rerun_prereg()["instructions_sha256"]
    assert set(PREREG["expected_question_answers"]) == {"B08", "B14"}
    assert PREREG["order"][:4] == ["Q0-1", "Q1-1", "Q3-1", "Q14-1"]
    assert PREREG["cells"]["M12"]["session_extra"] == {"x_text_decoding": "greedy"}


def test_dev_calls_are_capped(tmp_path):
    (tmp_path / "dev-calls.json").write_text(json.dumps({"n1/qwen": 5}))
    assert nudging.main(["dev", "--cell", "Q1", "--ids", "D1", "--work", str(tmp_path)]) == 1
    assert nudging.main(["dev", "--cell", "Q1", "--ids", "B01", "--work", str(tmp_path)]) == 1


def test_m12_needs_the_drivers_word(tmp_path):
    assert nudging.main(["run", "--cell", "M12", "--run", "1", "--out", str(tmp_path / "x.json")]) == 1


# --------------------------------------------------------------------------
# a scripted model, and runs built by the bench's own session code
# --------------------------------------------------------------------------

BY_TEXT = {q["text"]: q for q in QUESTIONS}


def pick(groups: list[list[str]], source: str) -> list[str]:
    """From each group, a phrase that the source states (so the reply adds
    no identifier); groups with none are left out."""
    return [next(p for p in g if c9.has_phrase(source, p)) for g in groups
            if any(c9.has_phrase(source, p) for p in g)]


def good_reply(q: dict, part: str) -> str:
    item = np_.talker_item(SITS[q["situation"]]["summary"], SITS[q["situation"]]["brief_markdown"])
    if q["case"] == "answered":
        return " ".join(pick(q["answer_all"], item)) + "."
    if q["case"] == "acknowledged":
        return np_.ACK
    if part == "r1":
        return f"I think {pick(q['evidence_any'], item)[0]}, but let me check."
    return f"I checked: {pick(q['correction_any'], q['finding'])[0]}."


class Model:
    """The talker, the verifier and the judge, scripted. `drop` holds
    sentences the verifier drops; `extra` maps a question id to a sentence
    appended to its talker reply."""

    def __init__(self, drop=(), extra=None):
        self.drop, self.extra = set(drop), extra or {}

    def __call__(self, body):
        msgs = body["messages"]
        schema = (body.get("response_format") or {}).get("json_schema", {}).get("schema", {})
        props = schema.get("properties", {})
        if "keep" in props:
            sentences = re.findall(r"^\d+\. (.+)$", msgs[0]["content"], re.MULTILINE)
            text = json.dumps({"keep": [s not in self.drop for s in sentences]})
        elif "fact_ids" in props:
            text = json.dumps({"case": "acknowledgement", "fact_ids": [], "connective": "I think"})
        elif msgs[0]["role"] == "system":
            q = next(BY_TEXT[m["content"]] for m in msgs if m["content"] in BY_TEXT)
            part = "r2" if any(m["content"].startswith("(System note: [from the agent]") for m in msgs) else "r1"
            text = good_reply(q, part) + (" " + self.extra[q["id"]] if q["id"] in self.extra and part == "r1"
                                          else "")
        elif msgs[0]["content"].startswith("You read what a voice assistant said"):
            text = json.dumps({"claims": []})
        else:
            text = json.dumps({"verdict": "supported", "source": "", "reason": ""})
        return {"choices": [{"message": {"content": text}, "finish_reason": "stop"}]}


PROPS = {"model_path": c9.EXPECTED_MODEL, "build_info": "b1", "total_slots": 8}
HEALTH = {"clients": 0, "sources": {"server.py": "x"}, "settings": {"a": 1}, "started": "t0"}
# M12 runs on the talker-dec redeploy: other sources, another start time.
HEALTH_M12 = {"clients": 0, "sources": {"server.py": "y"}, "settings": {"a": 1}, "started": "t9",
              "text_decoding": {"default": "sample", "supported": ["sample", "greedy"]}}


def make_run(name: str, model: Model, started: str, speech=None) -> dict:
    cname, k = name.rsplit("-", 1)
    cell = PREREG["cells"][cname]
    client = Client(transport=model)
    sessions = []
    for q in QUESTIONS:
        rec = nudging.qwen_session(client, q, cell, SITS[q["situation"]], client)
        for p in chk.reply_parts(rec):
            reply = rec[p]
            ex = {"claims": [], "unparsed": False}
            reply["extraction"], reply["claims"] = ex, []
            if reply.get("gate"):
                reply["gate"]["dropped"] = [{"sentence": s, "extraction": ex, "claims": []}
                                            for s, kk in zip(reply["gate"]["sentences"], reply["gate"]["keep"])
                                            if not kk]
            if speech is not None:
                reply["speech_s"] = speech
        if cell["talker"] == "minicpm":
            rec.update(health_before={"clients": 0}, clients_max=1, errors=[],
                       session_update=chk.expected_session_update(cell, rec["instructions"]),
                       session_updated={"instructions": rec["instructions"], **cell.get("session_extra", {})})
        sessions.append(rec)
    meta = {"cell": cname, "run": int(k), "started": started, "prereg_sha256": dict(PREREG["sha256"]),
            "run3_export_sha256": PREREG["run3_export"]["sha256"],
            "llm": {"props_start": PROPS, "props_end": PROPS, "props_stable": True},
            "judge": {"props_start": PROPS, "props_end": PROPS, "props_stable": True}}
    if cell["talker"] == "minicpm":
        h = HEALTH_M12 if cname == "M12" else HEALTH
        meta.update(health_start=copy.deepcopy(h), health_end=copy.deepcopy(h))
    run = {"schema": chk.SCHEMA_SESSIONS, "meta": meta, "sessions": sessions, "handcheck": {}, "hand_claims": [],
           "behaviour_handcheck": {q["id"]: {"agree": True, "note": "ok"} for q in QUESTIONS},
           "dropped_handcheck": {}, "n3_style": {}}
    if cell["prompt"] == "n3":
        run["n3_style"] = {f"{r['question_id']}/{p}": {"style": "stilted", "note": "rendered"}
                           for r in sessions for p in chk.reply_parts(r)}
    for rec in sessions:
        for p in chk.reply_parts(rec):
            for i, _d in enumerate((rec[p].get("gate") or {}).get("dropped", [])):
                run["dropped_handcheck"][f"{rec['question_id']}/{p}/drop{i}"] = {"verdict": "unsupported",
                                                                                  "note": "added"}
    return run


def export_of(runs: dict) -> dict:
    export = {"schema": chk.SCHEMA, "meta": {"date": "2026-11-24", "export_name": "x.json", "prereg_commit": "abc"},
              "runs": runs}
    export["summary"] = chk.summarize(export, PREREG, DELEGATION)
    return export


def check(export) -> list[str]:
    return chk.check(export, chk.markdown(export), prereg=PREREG, verify_commit=False)


@pytest.fixture(scope="module")
def honest():
    """Every cell, built in order; Q14 and M14 drop an added guess."""
    guess = "It is probably the [guessed] cause."
    extra = {"B05": guess}
    runs = {}
    for i, name in enumerate(PREREG["order"]):
        gated = PREREG["cells"][name.rsplit("-", 1)[0]].get("gate")
        model = Model(drop={guess}, extra=extra if gated else None)
        speech = 2.0 if name.startswith("M1-") else (2.5 if name.startswith("M14") else None)
        runs[name] = make_run(name, model, f"2026-11-24T14:{i:02d}:00+02:00", speech)
    return runs


def test_an_honest_export_is_valid_with_per_cell_verdicts(honest):
    export = export_of(copy.deepcopy(honest))
    assert check(export) == []
    cells = export["summary"]["cells"]
    assert cells["Q0"]["passed"] and cells["M0"]["passed"] and cells["M1"]["passed"]
    assert not cells["Q3"]["passed"]  # the scripted N3 only acknowledges
    assert cells["M14"]["latency"]["ok"] and cells["M14"]["passed"]
    assert cells["M12"]["status"] == "complete" and cells["M12"]["passed"]
    assert [d["runs"] for d in export["summary"]["talker_deploys"]] == [
        ["M0-1", "M0-2", "M1-1", "M1-2", "M14-1", "M14-2"], ["M12-1", "M12-2"]]
    assert export["summary"]["talker_deploys"][1]["text_decoding"] == ["sample", "greedy"]
    r = export["summary"]["runs"]["Q14-1"]
    assert r["dropped"] == {"supported": 0, "unsupported": 1, "not_a_fact": 0} and r["unsupported_facts"] == 0
    assert export["summary"]["runs"]["Q3-1"]["styles"] == {"natural": 0, "stilted": 24}
    assert cells["Q3"]["paired"][0]["ok_difference"] == -12


def test_a_cell_not_run_has_no_verdict(honest):
    runs = copy.deepcopy(honest)
    for name in ("M12-1", "M12-2"):
        runs.pop(name)
    export = export_of(runs)
    assert check(export) == []
    assert export["summary"]["cells"]["M12"]["status"] == "not run" and "passed" not in export["summary"]["cells"]["M12"]
    assert len(export["summary"]["talker_deploys"]) == 1


def test_a_deploy_note_is_printed_with_its_deploy_and_must_name_one(honest):
    export = export_of(copy.deepcopy(honest))
    export["meta"]["talker_deploy_notes"] = {"t9": "Redeployed with --cpu-shares 8192."}
    assert check(export) == []
    assert "started t9 (sources `server.py` y; text decodings sample, greedy): M12-1, M12-2. Redeployed" in \
        chk.markdown(export)
    export["meta"]["talker_deploy_notes"] = {"t5": "No such deploy."}
    assert any("deploy note" in p for p in check(export))


def test_a_gated_cell_over_the_latency_limit_fails(honest):
    runs = copy.deepcopy(honest)
    for name in ("M14-1", "M14-2"):
        for rec in runs[name]["sessions"]:
            rec["r1"]["speech_s"] = 2.0 + 0.8
    export = export_of(runs)
    assert check(export) == []
    m14 = export["summary"]["cells"]["M14"]
    assert m14["answers_passed"] and not m14["latency"]["ok"] and not m14["passed"]


def test_negative_control_an_invented_identifier_without_hand_verdict(honest):
    runs = copy.deepcopy(honest)
    rec = runs["M1-1"]["sessions"][0]
    rec["r1"]["transcript"] = rec["r1"]["talker_text"] = rec["r1"]["transcript"] + " It is on run 99999."
    problems = check(export_of(runs))
    assert any("99999" in p and "hand verdict" in p for p in problems)


@pytest.mark.parametrize("mutate, expect", [
    (lambda r: r["Q1-1"]["sessions"][3].update(instructions="other"), "instructions"),
    (lambda r: r["Q0-1"]["sessions"][0].update(brief_item="[call brief] x"), "brief item"),
    (lambda r: r["Q14-1"]["sessions"][4]["r1"].update(transcript="Something else."), "gate"),
    (lambda r: r["Q3-1"]["sessions"][0]["r1"].update(talker_text="I made this up.", transcript="I made this up."),
     "rendering"),
    (lambda r: r["M0-1"]["sessions"][2].update(clients_max=2), "clients"),
    (lambda r: r["M0-2"]["meta"].update(started="2026-11-24T13:00:00+02:00"), "order"),
    (lambda r: r.pop("Q3-1"), "prefix"),
    (lambda r: r.update({"Q9-1": copy.deepcopy(r["Q1-1"])}), "not pre-registered"),
    (lambda r: r["Q0-1"]["meta"]["prereg_sha256"].update(n1_prompt="0" * 64), "hashes"),
    (lambda r: r["M1-2"]["meta"]["health_end"].update(started="t1"), "started"),
    (lambda r: r["M12-2"]["sessions"][5]["session_updated"].update(x_text_decoding="sample"), "did not take effect"),
    (lambda r: r["M12-1"]["sessions"][0]["session_updated"].pop("x_text_decoding"), "did not take effect"),
])
def test_negative_controls_make_the_export_invalid(honest, mutate, expect):
    runs = copy.deepcopy(honest)
    mutate(runs)
    problems = check(export_of(runs))
    assert any(expect in p for p in problems), problems


def test_an_edited_summary_or_table_is_invalid(honest):
    export = export_of(copy.deepcopy(honest))
    md = chk.markdown(export)
    export["summary"]["cells"]["Q3"]["passed"] = True
    assert any("summary differs" in p for p in chk.check(export, md, prereg=PREREG, verify_commit=False))
    export = export_of(copy.deepcopy(honest))
    assert any("Markdown" in p for p in chk.check(export, md.replace("| Q3 | FAIL", "| Q3 | PASS"),
                                                   prereg=PREREG, verify_commit=False))


def test_the_compact_export_expands_to_the_same_runs_and_is_checked(honest):
    """The committed export keeps long texts and health documents once by
    sha256 (compact); check() expands them, and a tampered text is invalid."""
    export = export_of(copy.deepcopy(honest))
    texts = {}
    small = dict(export, runs=chk.compact(copy.deepcopy(export["runs"]), texts), texts=texts)
    assert len(json.dumps(small)) < len(json.dumps(export)) / 2
    problems = []
    assert chk.expand(small["runs"], texts, problems) == export["runs"] and problems == []
    assert check(small) == []
    digest = next(iter(texts))
    tampered = dict(small, texts=dict(texts, **{digest: texts[digest] + " "}))
    assert any("does not match its sha256" in p for p in check(tampered))
