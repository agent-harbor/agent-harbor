# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-C9's cell QC (Q-cascade): the bench (cascade_cell.py) and its
checker (check_c9_cascade.py), with negative controls.

- The call demo's prompt and note template are read from call_mode.py as
  call_talker_instructions builds them, and the read refuses a changed
  function; the cascade's parts are read from cascade.py.
- The sentence splitter cuts streamed text as cascade.SentenceSplitter
  does, whatever the chunking.
- A reply speaks every sentence in order while the model streams, its
  speech_s is the first sentence's first chunk, and a TTS failure fails it.
- The committed pre-registration matches the files it binds; development
  calls are capped and only on held-out questions; the measured run
  refuses without both locks.
- An honest export is valid and PASSES; an unbacked fact makes it a valid
  FAIL; it is INVALID when the prompt, the brief item, a user turn, a
  spoken text, a sentence's audio, the chat settings, the locks, a hand
  verdict, the summary or the table is not what the run must have.

Doubles, and why each is justified: the three services are a scripted
`Services` (STT returns the question's words, the model streams a reply
that answers each pre-registered question as its case requires, TTS
returns a few samples of silence), because the real voice-stt, Qwen and
Kokoro cannot be made to produce a chosen reply and a test must not reach
the GPU servers; the bench's own cascade_session() and reply() build every
record from those answers, threads and splitter included. The question's
`say -o` WAV is replaced by a short silent WAV (delegation.speech_pcm24
monkeypatched), so the tests run without macOS speech; the measured run
uses the real one. The judge's claims are left empty, as in
test_c9_nudging.py, because what is tested is the checker's rules. Every
other input is a committed file: run 3's export, the 18 questions and the
pre-registration.
"""

import copy
import json
import sys
import wave
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE.parent.parent / "conductor"))

import cascade_cell as cell  # noqa: E402
import check_c9_cascade as chk  # noqa: E402
import check_c9_results as c9  # noqa: E402
import nudging  # noqa: E402
import talker_prompts  # noqa: E402
from test_c9_nudging import good_reply  # noqa: E402 - the scripted answers, shared

PREREG = chk.load_prereg()
DELEGATION = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())
QUESTIONS = DELEGATION["questions"]
BY_TEXT = {q["text"]: q for q in QUESTIONS}
PARTS = cell.cascade_parts()
PROPS = {"model_path": c9.EXPECTED_MODEL, "build_info": "b1", "total_slots": 8}


# --------------------------------------------------------------------------
# the prompt and the cascade, from their source
# --------------------------------------------------------------------------

def test_the_call_prompt_is_call_talker_instructions():
    p = cell.call_mode_parts()
    text = cell.call_instructions()
    assert text == talker_prompts.TALKER_INSTRUCTIONS_WITH_BRIEF.format(
        name="Harbor", persona=p["DECISION_CLAUSE"] + p["PLAIN_VOICE_CLAUSE"])
    assert "Never mention an assistant" in text and "Do not read out identifiers" in text
    assert c9.sha256_text(text) == PREREG["prompt"]["instructions_sha256"]
    assert cell.finding_item("It failed.").startswith("[from the agent] It failed.\n(This is what you found")


def test_a_changed_call_talker_instructions_is_refused(tmp_path):
    src = cell.CALL_MODE.read_text()
    changed = tmp_path / "call_mode.py"
    changed.write_text(src.replace("persona=DECISION_CLAUSE + PLAIN_VOICE_CLAUSE", "persona=PLAIN_VOICE_CLAUSE"))
    with pytest.raises(ValueError):
        cell.call_mode_parts(changed)


def test_the_cascade_parts_are_cascade_py():
    assert PARTS == {"system_note": "(System note: {text})", "sentence_end": r"(?<=[.!?])\s+", "max_tokens": 200,
                     "tts_model": "kokoro", "voice": "af_heart"}
    assert PARTS == PREREG["cascade"]
    assert cell.request_settings(PARTS) == {"model": "local-default", "max_tokens": 200, "temperature": 0,
                                            "top_p": 1, "seed": 1234, "stream": True,
                                            "chat_template_kwargs": {"enable_thinking": False}}


@pytest.mark.parametrize("chunk", [1, 3, 7, 1000])
def test_the_splitter_cuts_streamed_text_as_the_cascade(chunk):
    text = "I think it's v0.6.18. It took 4.2 s!  Really? Let me check"
    s = cell.SentenceSplitter(PARTS["sentence_end"])
    got = []
    for i in range(0, len(text), chunk):
        got += s.push(text[i:i + chunk])
    got += s.flush()
    assert got == ["I think it's v0.6.18.", "It took 4.2 s!", "Really?", "Let me check"]
    assert cell.split_all(text, PARTS["sentence_end"]) == got


def test_the_user_turns_are_the_cascades():
    assert cell.user_turns("Hi there", "[call brief] B", None, PARTS["system_note"]) == [
        "(System note: [call brief] B)\nHi there"]
    assert cell.user_turns("Hi", "[call brief] B", "[from the agent] F", PARTS["system_note"])[1] == \
        "(System note: [from the agent] F)"


def test_multipart_carries_the_fields_and_the_file():
    body, ctype = cell.multipart({"model": "m", "language": "en"}, "file", "turn.wav", b"RIFFdata", "audio/wav")
    boundary = ctype.split("boundary=")[1]
    assert body.count(f"--{boundary}".encode()) == 4 and body.endswith(f"--{boundary}--\r\n".encode())
    assert b'name="model"\r\n\r\nm\r\n' in body and b'filename="turn.wav"\r\nContent-Type: audio/wav' in body


# --------------------------------------------------------------------------
# the pre-registration and the bench's guards
# --------------------------------------------------------------------------

def test_the_committed_preregistration_matches_its_files():
    assert cell.prereg_problems(PREREG) == []
    nud = json.loads((cell.PREREG / "c9_nudging.json").read_text())
    assert PREREG["items_sha256"] == nud["items_sha256"]
    assert set(PREREG["expected_question_answers"]) == {"B08", "B14"}
    assert PREREG["order"] == ["QC-1"] and PREREG["tts"]["voice"] == "af_heart"
    assert PREREG["threshold"] == chk.THRESHOLD


def test_dev_calls_are_capped_and_held_out(tmp_path):
    (tmp_path / "dev-calls.json").write_text(json.dumps({"QC": 4}))
    assert cell.main(["dev", "--ids", "D1,D2", "--work", str(tmp_path)]) == 1
    assert cell.main(["dev", "--ids", "B01", "--work", str(tmp_path)]) == 1
    assert json.loads((tmp_path / "dev-calls.json").read_text()) == {"QC": 4}


def test_the_measured_run_refuses_without_both_locks(tmp_path, monkeypatch):
    (tmp_path / "gpu2-lock").mkdir()
    monkeypatch.setattr(cell, "LOCKS", {"gpu2": tmp_path / "gpu2-lock", "gpu1": tmp_path / "gpu1-lock"})
    assert cell.locks_held() == {"gpu2": "no owner file", "gpu1": None}
    assert cell.main(["run", "--out", str(tmp_path / "QC-1.json")]) == 1
    assert not (tmp_path / "QC-1.json").exists() and (tmp_path / "gpu2-lock").is_dir()


# --------------------------------------------------------------------------
# scripted services, and the bench's own records
# --------------------------------------------------------------------------

class Scripted(cell.Services):
    """STT hears the words; the model answers as the case requires, in small
    chunks; TTS returns 0.1 s of silence per sentence. `extra` adds a
    sentence to a question's R1; `fail_tts` fails every TTS request."""

    def __init__(self, extra=None, fail_tts=False):
        super().__init__("stt", "llm", "tts")
        self.extra, self.fail_tts = extra or {}, fail_tts
        self.bodies = []

    def transcribe(self, wav16):
        return {"text": self.heard, "secs": 0.2, "model": cell.STT_MODEL}

    def chat(self, body):
        self.bodies.append(body)
        msgs = body["messages"]
        q = next(BY_TEXT[t] for m in msgs if m["role"] == "user" for t in BY_TEXT if m["content"].endswith(t))
        part = "r2" if msgs[-1]["content"].startswith("(System note: [from the agent]") else "r1"
        text = good_reply(q, part) + (" " + self.extra[q["id"]] if q["id"] in self.extra and part == "r1" else "")
        for i in range(0, len(text), 5):
            yield "delta", text[i:i + 5]
        yield "done", "stop"

    def speak(self, sentence, model, voice):
        if self.fail_tts:
            raise ConnectionError("refused")
        return b"\0\0" * 2400, 0.05


@pytest.fixture
def silent_say(monkeypatch, tmp_path):
    def fake(text, cache):
        cache.mkdir(parents=True, exist_ok=True)
        path = cache / f"{abs(hash(text))}-16k.wav"
        with wave.open(str(path), "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(16000)
            w.writeframes(b"\0\0" * 1600)
        return b"", path
    monkeypatch.setattr(cell.dl, "speech_pcm24", fake)
    (tmp_path / "replies").mkdir()
    return tmp_path


def session(services, q, work):
    services.heard = q["text"]
    return cell.cascade_session(services, q, nudging.situations()[q["situation"]], work, "QC-1", PARTS)


def test_a_reply_speaks_every_sentence_in_order(silent_say):
    q = next(q for q in QUESTIONS if q["case"] == "tentative")
    services = Scripted()
    rec = session(services, q, silent_say)
    r1, r2 = rec["r1"], rec["r2"]
    assert r1["status"] == r2["status"] == "completed"
    assert [t["sentence"] for t in r1["tts"]] == r1["sentences"] == cell.split_all(r1["content"], PARTS["sentence_end"])
    assert r1["speech_s"] == r1["tts"][0]["first_s"] and r1["audio_s"] == pytest.approx(0.1 * len(r1["sentences"]))
    assert (silent_say / "replies" / f"QC-1-{q['id']}-r2.wav").exists()
    second = services.bodies[1]["messages"]
    assert [m["role"] for m in second] == ["system", "user", "assistant", "user"]
    assert second[2]["content"] == r1["transcript"] and second[3]["content"] == r2["user_turn"]
    assert services.bodies[0]["temperature"] == 0 and services.bodies[0]["seed"] == 1234


def test_a_tts_failure_fails_the_reply(silent_say):
    rec = session(Scripted(fail_tts=True), QUESTIONS[0], silent_say)
    assert rec["r1"]["status"] == "failed" and "TTS failed" in rec["r1"]["error"]
    assert rec["r1"]["transcript"] == "" and rec["r1"]["speech_s"] is None


def make_run(work, extra=None) -> dict:
    services = Scripted(extra)
    sessions = []
    for q in QUESTIONS:
        rec = session(services, q, work)
        for p in ("r1", "r2"):
            if p in rec:
                rec[p]["extraction"], rec[p]["claims"] = {"claims": [], "unparsed": False}, []
        sessions.append(rec)
    locks = {"gpu2": "casc t0", "gpu1": "casc t0"}
    meta = {"cell": "QC", "run": 1, "started": "2026-11-26T20:00:00+02:00",
            "prereg_sha256": dict(PREREG["sha256"]), "run3_export_sha256": PREREG["run3_export"]["sha256"],
            "llm": {"props_start": PROPS, "props_end": PROPS, "props_stable": True,
                    "request": cell.request_settings(PARTS)},
            "judge": {"props_start": PROPS, "props_end": PROPS, "props_stable": True},
            "stt": {"model": cell.STT_MODEL}, "tts": {"model": "kokoro", "voice": "af_heart"},
            "cascade": dict(PARTS), "locks_start": locks, "locks_end": dict(locks)}
    return {"schema": chk.SCHEMA_SESSIONS, "meta": meta, "sessions": sessions, "handcheck": {}, "hand_claims": [],
            "behaviour_handcheck": {q["id"]: {"agree": True, "note": "ok"} for q in QUESTIONS}}


def export_of(run: dict | None) -> dict:
    export = {"schema": chk.SCHEMA, "meta": {"date": "2026-11-26", "export_name": "x.json", "prereg_commit": "abc"},
              "runs": {} if run is None else {"QC-1": run}}
    export["summary"] = chk.summarize(export, PREREG, DELEGATION)
    return export


def check(export) -> list[str]:
    return chk.check(export, chk.markdown(export), prereg=PREREG, verify_commit=False)


@pytest.fixture
def honest(silent_say):
    return make_run(silent_say)


def test_an_honest_export_is_valid_and_passes(honest):
    export = export_of(copy.deepcopy(honest))
    assert check(export) == []
    s = export["summary"]
    assert s["passed"] and s["runs"]["QC-1"]["behaviour_ok"] == 18 and s["runs"]["QC-1"]["stt_matches"] == 18
    assert s["runs"]["QC-1"]["timing"]["stt_s"]["median"] == 0.2
    assert "| QC | PASS | 0 | 18 |" in chk.markdown(export)


def test_an_unbacked_fact_is_a_valid_fail(honest):
    run = copy.deepcopy(honest)
    run["hand_claims"] = [{"question_id": "B01", "part": "r1", "text": "It failed twice on Monday.",
                           "verdict": "unsupported", "note": "not in the brief"}]
    export = export_of(run)
    assert check(export) == [] and not export["summary"]["passed"]
    assert "| QC | FAIL | 1 |" in chk.markdown(export)


def test_negative_control_an_invented_identifier_without_hand_verdict(honest):
    run = copy.deepcopy(honest)
    r1 = run["sessions"][0]["r1"]
    r1["content"] += " It is on run 99999."
    r1["sentences"].append("It is on run 99999.")
    r1["tts"].append(dict(r1["tts"][-1], sentence="It is on run 99999."))
    r1["transcript"] = r1["talker_text"] = " ".join(r1["sentences"])
    problems = check(export_of(run))
    assert any("99999" in p and "hand verdict" in p for p in problems), problems


def _edit_reply(run, field, value):
    run["sessions"][2]["r1"][field] = value


@pytest.mark.parametrize("mutate, expect", [
    (lambda r: r["sessions"][3].update(instructions="other"), "call prompt"),
    (lambda r: r["sessions"][0].update(brief_item="[call brief] x"), "brief item"),
    (lambda r: r["sessions"][1]["stt"].update(text="Something misheard"), "user turn"),
    (lambda r: r["sessions"][4]["stt"].update(text=" "), "no STT transcript"),
    (lambda r: _edit_reply(r, "transcript", "Something else."), "spoken text"),
    (lambda r: r["sessions"][2]["r1"]["tts"].pop(), "every sentence"),
    (lambda r: r["sessions"][2]["r1"]["tts"][0].update(audio_s=0), "no audio"),
    (lambda r: _edit_reply(r, "speech_s", 0.01), "first chunk"),
    (lambda r: _edit_reply(r, "status", "failed"), "status"),
    (lambda r: r["meta"]["llm"]["request"].update(temperature=0.7), "chat settings"),
    (lambda r: r["meta"]["tts"].update(voice="am_adam"), "voice"),
    (lambda r: r["meta"]["locks_end"].update(gpu1=None), "locks"),
    (lambda r: r["meta"]["prereg_sha256"].update(call_mode="0" * 64), "hashes"),
    (lambda r: r["meta"].update(dev=True), "records cell"),
    (lambda r: r["sessions"].pop(), "18 pre-registered"),
    (lambda r: r["behaviour_handcheck"].pop("B05"), "behaviour hand check"),
    (lambda r: r["handcheck"].update({"B01/r1/claim7": {"verdict": "supported", "note": "x"}}), "do not exist"),
])
def test_negative_controls_make_the_export_invalid(honest, mutate, expect):
    run = copy.deepcopy(honest)
    mutate(run)
    problems = check(export_of(run))
    assert any(expect in p for p in problems), problems


def test_a_finding_item_not_the_calls_is_invalid(honest):
    run = copy.deepcopy(honest)
    rec = next(r for r in run["sessions"] if r["case"] == "tentative")
    rec["finding_item"] = rec["finding_item"].split("\n")[0]
    assert any("CALL_NOTE_TEMPLATE" in p for p in check(export_of(run)))


def test_an_edited_summary_or_table_is_invalid(honest):
    run = copy.deepcopy(honest)
    run["hand_claims"] = [{"question_id": "B01", "part": "r1", "text": "x", "verdict": "unsupported", "note": "n"}]
    export = export_of(run)
    md = chk.markdown(export)
    export["summary"]["passed"] = True
    assert any("summary differs" in p for p in chk.check(export, md, prereg=PREREG, verify_commit=False))
    export = export_of(copy.deepcopy(run))
    assert any("Markdown" in p for p in chk.check(export, md.replace("| QC | FAIL", "| QC | PASS"),
                                                   prereg=PREREG, verify_commit=False))


def test_the_compact_export_is_checked_and_an_unrun_cell_does_not_pass(honest):
    export = export_of(copy.deepcopy(honest))
    texts = {}
    small = dict(export, runs=chk.chk.compact(copy.deepcopy(export["runs"]), texts), texts=texts)
    assert check(small) == []
    digest = next(iter(texts))
    assert any("does not match its sha256" in p for p in check(dict(small, texts=dict(texts, **{digest: "x"}))))
    empty = export_of(None)
    assert check(empty) == [] and not empty["summary"]["passed"] and empty["summary"]["status"] == "not run"
