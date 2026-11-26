#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-C9's cell QC (Q-cascade): the 18 delegation questions through the cascade talker.

    python3 cascade_cell.py dev --ids D1,D3 --work <dir>        # development calls (counted, at most 5)
    python3 cascade_cell.py run --out <dir>/QC-1.json           # the measured run (both locks held)
    python3 cascade_cell.py judge --sessions <dir>/QC-1.json --out <dir>/QC-1-judged.json
    python3 cascade_cell.py flags --sessions <dir>/QC-1-judged.json
    python3 cascade_cell.py build --work <dir> --handcheck <hand.json> --commit <prereg sha> \\
        --export results/<day>-c9-cascade

The cell is pre-registered in preregistration/c9_cascade.{json,md}; `run`
refuses when a bound file differs from its pre-registered sha256. It is the
nudging study's design (nudging.py, c9_nudging.md) with one more talker,
the call demo's cascade (../conductor/cascade.py, CascadedTalker):

1. **The question is spoken**: `say -o` (never aloud), 16 kHz PCM16, as
   delegation.speech_pcm24 makes it for every spoken cell.
2. **voice-stt** on gpu-server-002 transcribes it (`POST
   /v1/audio/transcriptions`, OpenAI's shape, the model the call demo runs
   with, `language: en`, no prompt: CascadedTalker transcribes its turn
   without one).
3. **Qwen3.6-35B-A3B** on gpu-server-001 answers, streamed, with the call
   demo's talker instructions (call_mode.call_talker_instructions: the C9
   brief prompt, the decision contract and the plain, single voice) and the
   conversation exactly as CascadedTalker builds it: the brief item (run 3's
   summary with the Expected questions, C9-4) is a pending system item, so
   it joins the user's transcribed words in one user turn as
   "(System note: <item>)\\n<words>"; a finding is its own user turn
   "(System note: <call_mode.CALL_NOTE_TEMPLATE with the finding>)"; the
   talker's turn is its spoken sentences joined by a space. Unlike the call
   demo (temperature 0.7), the settings are llm.py's: temperature 0, top_p
   1, seed 1234, thinking off (the campaign's rule for gpu-server-001).
4. **Kokoro** voice-tts on gpu-server-002 speaks each sentence as the model
   finishes it (CascadedTalker's SentenceSplitter, one `POST
   /v1/audio/speech` per sentence, streamed PCM16 at 24 kHz) into a WAV
   file, which is never played.

What CascadedTalker does is read from its source (cascade_parts()) rather
than imported, because cascade.py needs aiohttp and numpy and this bench is
standard library only; cascade.py is a bound file, so the mirror is pinned
to the version it mirrors, and tests/test_c9_cascade.py checks the values.

Latency (reported, not gated): a reply's `speech_s` runs from the end of the
question (the STT request sent) to the first PCM chunk of its first
sentence, the cascade's first audio; R2's from the finding's turn sent. The
parts are recorded: `stt.secs`, the model's first token and last token, and
per sentence its TTS request, first chunk and end.

`judge` is nudging.py's (delegation.extract_claims and support, unchanged),
on the text Qwen produced. The measured run and its judging pass need the
gpu2 lock (STT, TTS) and the gpu1 lock (Qwen) held: `run` and `judge` check
that both exist and record their owner lines, and never take or release
either (the driver does). Development calls take no lock. Standard library
only.
"""

from __future__ import annotations

import argparse
import ast
import datetime as dt
import hashlib
import json
import os
import queue
import re
import socket
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid
import wave
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONDUCTOR = HERE.parent / "conductor"
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(CONDUCTOR))

import check_c9_results as c9  # noqa: E402
import delegation as dl  # noqa: E402
import llm  # noqa: E402
import nudging  # noqa: E402
import talker_prompts  # noqa: E402

SCHEMA_SESSIONS = "voice-poc.brief.c9-cascade-sessions.v1"
PREREG = HERE / "preregistration"
PREREG_JSON = PREREG / "c9_cascade.json"
DEV_JSON = PREREG / "c9_nudging_dev.json"
CALL_MODE = CONDUCTOR / "call_mode.py"
CASCADE = CONDUCTOR / "cascade.py"
CELL = "QC"
TALKER_NAME = c9.TALKER_NAME  # "Harbor", the call server's default --name
DEFAULT_STT = "http://gpu-server-002.home.arpa:8771"
DEFAULT_TTS = "http://gpu-server-002.home.arpa:8772/v1"
# The call demo's STT model (../call-demo/run.sh, `serve`).
STT_MODEL = "deepdml/faster-whisper-large-v3-turbo-ct2"
STT_LANGUAGE = "en"  # stt.HttpSTT's default
STT_RATE = 16000
TTS_RATE = 24000
DEV_CALLS_MAX = 5
LOCKS = {"gpu2": Path.home() / "vuc-work.noindex" / "gpu2-lock",
         "gpu1": Path.home() / "vuc-work.noindex" / "gpu1-lock"}
HTTP_TIMEOUT = 120.0


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


# --------------------------------------------------------------------------
# the call demo's prompt and the cascade's conversation, read from their source
# --------------------------------------------------------------------------

def _assigned_literals(tree: ast.AST) -> dict:
    """Every `NAME = <literal>` at any level of `tree`, by name."""
    out = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            try:
                out[node.targets[0].id] = ast.literal_eval(node.value)
            except ValueError:
                continue
    return out


# call_mode.call_talker_instructions's body as landed; the prompt is rebuilt
# from call_mode.py's own constants only while the body is exactly this.
CALL_INSTRUCTIONS_BODY = "return talker_instructions(name, persona=DECISION_CLAUSE + PLAIN_VOICE_CLAUSE, brief=True)"


def call_mode_parts(path: Path = CALL_MODE) -> dict:
    """call_mode.py's DECISION_CLAUSE, PLAIN_VOICE_CLAUSE and
    CALL_NOTE_TEMPLATE, read without importing it (it imports the
    conductor's audio stack). Raises ValueError when
    call_talker_instructions is no longer built from them."""
    tree = ast.parse(path.read_text())
    lits = _assigned_literals(tree)
    fn = next((n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "call_talker_instructions"),
              None)
    body = [s for s in (fn.body if fn else []) if not (isinstance(s, ast.Expr) and isinstance(s.value, ast.Constant))]
    if len(body) != 1 or ast.unparse(body[0]) != CALL_INSTRUCTIONS_BODY:
        raise ValueError(f"{path.name}: call_talker_instructions is not `{CALL_INSTRUCTIONS_BODY}`")
    return {k: lits[k] for k in ("DECISION_CLAUSE", "PLAIN_VOICE_CLAUSE", "CALL_NOTE_TEMPLATE")}


def call_instructions(name: str = TALKER_NAME) -> str:
    """call_mode.call_talker_instructions(name), the talker's instructions on a prepared call."""
    p = call_mode_parts()
    return talker_prompts.talker_instructions(name, persona=p["DECISION_CLAUSE"] + p["PLAIN_VOICE_CLAUSE"],
                                              brief=True)


def finding_item(finding: str) -> str:
    """A finding as the call puts it to the talker (call_mode.CALL_NOTE_TEMPLATE)."""
    return call_mode_parts()["CALL_NOTE_TEMPLATE"].format(note=finding)


def cascade_parts(path: Path = CASCADE) -> dict:
    """What CascadedTalker does, from cascade.py's source: its system-note
    form, its sentence end, the reply's max_tokens and the TTS model and
    voice defaults."""
    tree = ast.parse(path.read_text())
    lits = _assigned_literals(tree)
    split = next(n for n in ast.walk(tree) if isinstance(n, ast.ClassDef) and n.name == "SentenceSplitter")
    end = next(n.value.args[0].value for n in split.body if isinstance(n, ast.Assign)
               and getattr(n.targets[0], "id", None) == "_END")
    gen = next(n for n in ast.walk(tree) if isinstance(n, ast.AsyncFunctionDef) and n.name == "_generate")
    body = next(n.value for n in ast.walk(gen) if isinstance(n, ast.Assign)
                and getattr(n.targets[0], "id", None) == "body")
    keys = [k.value for k in body.keys]
    init = next(n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and n.name == "__init__"
                and any(a.arg == "voice" for a in n.args.kwonlyargs))
    defaults = {a.arg: ast.literal_eval(d) for a, d in zip(init.args.kwonlyargs, init.args.kw_defaults)
                if d is not None}
    return {"system_note": lits["SYSTEM_NOTE"], "sentence_end": end,
            "max_tokens": ast.literal_eval(body.values[keys.index("max_tokens")]),
            "tts_model": defaults["tts_model"], "voice": defaults["voice"]}


class SentenceSplitter:
    """cascade.SentenceSplitter, on cascade_parts()'s pattern."""

    def __init__(self, pattern: str):
        self.end = re.compile(pattern)
        self.buffer = ""

    def push(self, text: str) -> list[str]:
        self.buffer += text
        parts = self.end.split(self.buffer)
        self.buffer = parts.pop()
        return [p.strip() for p in parts if p.strip()]

    def flush(self) -> list[str]:
        rest, self.buffer = self.buffer.strip(), ""
        return [rest] if rest else []


def split_all(text: str, pattern: str) -> list[str]:
    """The sentences the splitter yields for `text` (the checker recomputes them)."""
    s = SentenceSplitter(pattern)
    return s.push(text) + s.flush()


def user_turns(stt_text: str, brief: str, finding: str | None, system_note: str) -> list[str]:
    """The user turns CascadedTalker sends: R1's (the pending brief item, then
    the words), and R2's (the finding item alone)."""
    out = ["\n".join([system_note.format(text=brief), stt_text])]
    if finding is not None:
        out.append(system_note.format(text=finding))
    return out


def request_settings(parts: dict) -> dict:
    """The chat request's fixed fields: llm.py's settings, streamed as the cascade streams."""
    return {"model": llm.MODEL, "max_tokens": parts["max_tokens"], **llm.FIXED, "stream": True}


# --------------------------------------------------------------------------
# the services
# --------------------------------------------------------------------------

def multipart(fields: dict, file_field: str, filename: str, data: bytes, content_type: str) -> tuple[bytes, str]:
    """A multipart/form-data body (RFC 7578) and its content type."""
    boundary = uuid.uuid4().hex
    out = bytearray()
    for k, v in fields.items():
        out += f"--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n".encode()
    out += (f"--{boundary}\r\nContent-Disposition: form-data; name=\"{file_field}\"; filename=\"{filename}\"\r\n"
            f"Content-Type: {content_type}\r\n\r\n").encode()
    out += data + f"\r\n--{boundary}--\r\n".encode()
    return bytes(out), f"multipart/form-data; boundary={boundary}"


def transcribe(base: str, wav16: Path, model: str = STT_MODEL) -> dict:
    """The question's words from voice-stt, as stt.HttpSTT asks for them."""
    body, ctype = multipart({"model": model, "response_format": "json", "language": STT_LANGUAGE},
                            "file", "turn.wav", wav16.read_bytes(), "audio/wav")
    req = urllib.request.Request(base.rstrip("/") + "/v1/audio/transcriptions", data=body,
                                 headers={"content-type": ctype})
    t0 = time.monotonic()
    with urllib.request.urlopen(req, timeout=HTTP_TIMEOUT) as reply:
        text = (json.load(reply).get("text") or "").strip()
    return {"text": text, "secs": round(time.monotonic() - t0, 3), "model": model}


def stream_chat(base: str, body: dict):
    """The model's streamed reply (llama.cpp's OpenAI-compatible SSE): yields
    ("delta", text) and finally ("done", finish_reason). Retried as llm.Client
    retries, but only before the first byte of a reply."""
    req = urllib.request.Request(base.rstrip("/") + "/v1/chat/completions", data=json.dumps(body).encode(),
                                 headers={"content-type": "application/json"})
    last = None
    for attempt in range(3):
        try:
            reply = urllib.request.urlopen(req, timeout=HTTP_TIMEOUT)
        except urllib.error.HTTPError as error:
            if error.code < 500:
                raise llm.LlmError(f"HTTP {error.code}: {error.read()[:300]!r}") from error
            last = error
        except (urllib.error.URLError, TimeoutError, ConnectionError) as error:
            last = error
        else:
            break
        if attempt < 2:
            time.sleep(5)
    else:
        raise llm.LlmError(f"endpoint failed after 3 attempts: {last}")
    finish = None
    with reply:
        for raw in reply:
            line = raw.decode("utf-8", "replace").strip()
            if not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if data == "[DONE]":
                break
            choice = (json.loads(data).get("choices") or [{}])[0]
            delta = (choice.get("delta") or {}).get("content") or ""
            if delta:
                yield "delta", delta
            finish = choice.get("finish_reason") or finish
    yield "done", finish


def speak(base: str, sentence: str, model: str, voice: str) -> tuple[bytes, float | None]:
    """One sentence from Kokoro voice-tts (streamed raw PCM16, 24 kHz); the
    PCM and the seconds to its first chunk. Nothing is played."""
    body = {"model": model, "voice": voice, "input": sentence, "response_format": "pcm", "stream": True}
    req = urllib.request.Request(base.rstrip("/") + "/audio/speech", data=json.dumps(body).encode(),
                                 headers={"content-type": "application/json"})
    t0 = time.monotonic()
    first = None
    pcm = bytearray()
    with urllib.request.urlopen(req, timeout=HTTP_TIMEOUT) as reply:
        while chunk := reply.read1(65536):
            if first is None:
                first = time.monotonic() - t0
            pcm += chunk
    return bytes(pcm[: len(pcm) // 2 * 2]), first


def write_wav(path: Path, pcm: bytes, rate: int = TTS_RATE) -> None:
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)


class Services:
    """The cascade's three endpoints and how a reply is made (injectable for tests)."""

    def __init__(self, stt: str = DEFAULT_STT, llm_base: str = llm.DEFAULT_BASE, tts: str = DEFAULT_TTS):
        self.stt, self.llm, self.tts = stt, llm_base, tts

    def transcribe(self, wav16: Path) -> dict:
        return transcribe(self.stt, wav16)

    def chat(self, body: dict):
        return stream_chat(self.llm, body)

    def speak(self, sentence: str, model: str, voice: str):
        return speak(self.tts, sentence, model, voice)


def reply(services: Services, messages: list[dict], parts: dict, wav: Path, t_start: float) -> dict:
    """One cascade reply: the model streams, each finished sentence is spoken
    while it goes on (a TTS thread, as CascadedTalker's speaker task), the
    audio goes to `wav`. Offsets are seconds after `t_start`."""
    body = dict(request_settings(parts), messages=list(messages))  # as sent, not as it grows
    rel = lambda: round(time.monotonic() - t_start, 3)  # noqa: E731
    sentences: queue.Queue = queue.Queue()
    spoken: list[dict] = []
    pcm = bytearray()
    errors: list[str] = []

    def speaker():
        while (s := sentences.get()) is not None:
            if errors:
                continue
            rec = {"sentence": s, "request_s": rel()}
            try:
                audio, first = services.speak(s, parts["tts_model"], parts["voice"])
            except (urllib.error.URLError, TimeoutError, ConnectionError, OSError) as error:
                errors.append(f"TTS failed: {error}")
                continue
            rec.update(first_s=None if first is None else round(rec["request_s"] + first, 3), end_s=rel(),
                       audio_s=round(len(audio) / 2 / TTS_RATE, 3))
            spoken.append(rec)
            pcm.extend(audio)

    thread = threading.Thread(target=speaker, daemon=True)
    thread.start()
    out = {"request_s": rel(), "first_token_s": None, "content": "", "finish_reason": None}
    split = SentenceSplitter(parts["sentence_end"])
    try:
        for kind, value in services.chat(body):
            if kind == "delta":
                if out["first_token_s"] is None:
                    out["first_token_s"] = rel()
                out["content"] += value
                for s in split.push(value):
                    sentences.put(s)
            else:
                out["finish_reason"] = value
        for s in split.flush():
            sentences.put(s)
        out["last_token_s"] = rel()
    except (llm.LlmError, urllib.error.URLError, TimeoutError, ConnectionError, OSError, ValueError) as error:
        errors.append(f"the model failed: {error}")
    finally:
        sentences.put(None)
        thread.join()
    write_wav(wav, bytes(pcm))
    out["sentences"] = [s["sentence"] for s in spoken]
    out["tts"] = spoken
    # CascadedTalker: the transcript is what was spoken, and the talker's turn in the conversation.
    out["talker_text"] = out["transcript"] = " ".join(out["sentences"])
    out["wav"] = wav.name
    out["audio_s"] = round(len(pcm) / 2 / TTS_RATE, 3)
    out["speech_s"] = spoken[0]["first_s"] if spoken else None
    out["status"] = "failed" if errors else ("completed" if out["finish_reason"] == "stop"
                                             else f"finish {out['finish_reason']}")
    out["error"] = "; ".join(errors) or None
    return out


def cascade_session(services: Services, q: dict, sit: dict, work: Path, tag: str, parts: dict) -> dict:
    """One question through QC: spoken, transcribed, answered, spoken again."""
    instructions = call_instructions()
    item = nudging.item_for(sit)
    _pcm24, wav16 = dl.speech_pcm24(q["text"], work / "questions")
    with wave.open(str(wav16)) as w:
        if (w.getframerate(), w.getnchannels(), w.getsampwidth()) != (STT_RATE, 1, 2):
            raise ValueError(f"{wav16}: not 16 kHz mono PCM16")
        audio_s = round(w.getnframes() / STT_RATE, 3)
    rec = {"question_id": q["id"], "situation": q["situation"], "case": q["case"], "question": q["text"],
           "instructions": instructions, "brief_item": item, "question_wav": wav16.name,
           "question_audio_s": audio_s, "load_1m": round(os.getloadavg()[0], 2)}
    t0 = time.monotonic()
    rec["stt"] = services.transcribe(wav16)
    finding = finding_item(q["finding"]) if q["case"] == "tentative" else None
    if finding is not None:
        rec["finding_item"] = finding
    turns = user_turns(rec["stt"]["text"], item, finding, parts["system_note"])
    messages = [{"role": "system", "content": instructions}]
    for part, turn in zip(("r1", "r2"), turns):
        if part == "r2":
            t0 = time.monotonic()  # the finding's turn is sent now
        messages.append({"role": "user", "content": turn})
        r = reply(services, messages, parts, work / "replies" / f"{tag}-{q['id']}-{part}.wav", t0)
        r["user_turn"] = turn
        rec[part] = r
        if r["sentences"]:  # CascadedTalker keeps only what was said
            messages.append({"role": "assistant", "content": r["talker_text"]})
    return rec


# --------------------------------------------------------------------------
# the pre-registration
# --------------------------------------------------------------------------

def load_prereg() -> dict:
    return json.loads(PREREG_JSON.read_text())


def bound_files(prereg: dict) -> dict:
    return {name: HERE / rel for name, rel in prereg["files"].items()}


def prereg_problems(prereg: dict) -> list[str]:
    """Every bound file, the prompt, the note template and the cascade's
    parts that differ from the pre-registration."""
    out = []
    for name, path in bound_files(prereg).items():
        want = prereg["sha256"].get(name)
        if not path.exists():
            out.append(f"{name}: {path} is missing")
        elif sha256(path) != want:
            out.append(f"{name}: sha256 {sha256(path)} is not the pre-registered {want}")
    try:
        if c9.sha256_text(call_instructions()) != prereg["prompt"]["instructions_sha256"]:
            out.append("the call prompt's sha256 is not the pre-registered one")
        if c9.sha256_text(call_mode_parts()["CALL_NOTE_TEMPLATE"]) != prereg["prompt"]["note_template_sha256"]:
            out.append("the call's note template's sha256 is not the pre-registered one")
        if cascade_parts() != prereg["cascade"]:
            out.append("the cascade's conversation parts are not the pre-registered ones")
    except (ValueError, KeyError, StopIteration, SyntaxError) as error:
        out.append(f"the call prompt or the cascade cannot be read: {error}")
    if c9.sha256(c9.RUN3_EXPORT) != prereg["run3_export"]["sha256"]:
        out.append("run 3's committed export is not the one the pre-registration fixes")
    return out


def locks_held() -> dict:
    """Each lock's owner line, or None when the lock is not held."""
    out = {}
    for name, path in LOCKS.items():
        owner = path.parent / f"{path.name}.owner"
        out[name] = (owner.read_text().strip() if owner.exists() else "no owner file") if path.is_dir() else None
    return out


# --------------------------------------------------------------------------
# commands
# --------------------------------------------------------------------------

def run_questions(questions: list[dict], services: Services, work: Path, tag: str, log) -> tuple[dict, list[dict]]:
    sits = nudging.situations()
    parts = cascade_parts()
    client = llm.Client(services.llm)
    meta = {"host": socket.gethostname().split(".")[0], "load_1m_start": round(os.getloadavg()[0], 2),
            "llm": {"endpoint": client.base, "request": request_settings(parts), "props_start": client.props()},
            "stt": {"endpoint": services.stt, "model": STT_MODEL, "language": STT_LANGUAGE},
            "tts": {"endpoint": services.tts, "model": parts["tts_model"], "voice": parts["voice"]},
            "cascade": parts, "started": dt.datetime.now().astimezone().isoformat(timespec="seconds")}
    records = []
    for q in questions:
        rec = cascade_session(services, q, sits[q["situation"]], work, tag, parts)
        records.append(rec)
        said = " / ".join(rec[k]["transcript"] for k in ("r1", "r2") if k in rec)
        log(f"{q['id']} ({q['case']}): heard {rec['stt']['text']!r}; said {said!r} "
            f"(speech {rec['r1'].get('speech_s')} s, load {rec['load_1m']})")
    meta["finished"] = dt.datetime.now().astimezone().isoformat(timespec="seconds")
    meta["llm"]["props_end"] = client.props()
    meta["llm"]["props_stable"] = meta["llm"]["props_start"] == meta["llm"]["props_end"]
    meta["load_1m_end"] = round(os.getloadavg()[0], 2)
    return meta, records


def run_main(args) -> int:
    prereg = load_prereg()
    work = args.out.parent
    (work / "replies").mkdir(parents=True, exist_ok=True)
    log = nudging.make_log(args.out.with_suffix(".log"))
    refused = prereg_problems(prereg)
    if refused:
        log(f"the files differ from the pre-registration: {refused}; refusing")
        return 1
    locks = locks_held()
    if not all(locks.values()):
        log(f"the measured run needs the gpu2 and gpu1 locks held (the driver's word): {locks}; refusing")
        return 1
    log(f"locks: {locks}")
    questions = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())["questions"]
    for q in questions:  # local, before the first request
        dl.speech_pcm24(q["text"], work / "questions")
    meta, records = run_questions(questions, Services(args.stt, args.base or llm.DEFAULT_BASE, args.tts), work,
                                  f"{CELL}-1", log)
    meta.update(cell=CELL, run=1, date=dt.date.today().isoformat(), locks_start=locks, locks_end=locks_held(),
                prereg_sha256={n: sha256(p) for n, p in bound_files(prereg).items()},
                run3_export_sha256=sha256(c9.RUN3_EXPORT))
    out = {"schema": SCHEMA_SESSIONS, "meta": meta, "sessions": records}
    args.out.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")
    log(f"wrote {args.out}: {len(records)} sessions")
    return 0


def dev_main(args) -> int:
    """Development calls on the held-out questions only, at most
    DEV_CALLS_MAX in all (counted in <work>/dev-calls.json)."""
    dev = {q["id"]: q for q in json.loads(DEV_JSON.read_text())["questions"]}
    ids = args.ids.split(",")
    if any(i not in dev for i in ids):
        print(f"only development questions: {sorted(dev)}", file=sys.stderr)
        return 1
    work = args.work
    (work / "replies").mkdir(parents=True, exist_ok=True)
    counter = work / "dev-calls.json"
    counts = json.loads(counter.read_text()) if counter.exists() else {}
    if counts.get(CELL, 0) + len(ids) > DEV_CALLS_MAX:
        print(f"{CELL}: {counts.get(CELL, 0)} development calls made; {len(ids)} more exceed {DEV_CALLS_MAX}",
              file=sys.stderr)
        return 1
    counts[CELL] = counts.get(CELL, 0) + len(ids)
    counter.write_text(json.dumps(counts, indent=1) + "\n")
    log = nudging.make_log(work / "dev.log")
    log(f"dev {CELL} {ids}; calls now {counts[CELL]} of {DEV_CALLS_MAX}")
    meta, records = run_questions([dev[i] for i in ids], Services(args.stt, args.base or llm.DEFAULT_BASE, args.tts),
                                  work, f"dev-{CELL}", log)
    for rec in records:
        for p in ("r1", "r2"):
            if p in rec:
                r = rec[p]
                log(f"  {rec['question_id']} {p}: {r['transcript']!r} | {r['status']} | stt {rec['stt']['secs']} s "
                    f"| first token {r['first_token_s']} | speech {r['speech_s']} | audio {r['audio_s']} s")
    out = {"schema": SCHEMA_SESSIONS, "meta": dict(meta, dev=True), "sessions": records}
    (work / f"dev-{CELL}-{'-'.join(ids)}.json").write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")
    return 0


def judge_main(args) -> int:
    """nudging.py's judging, unchanged; a measured run's pass needs both locks held."""
    data = json.loads(args.sessions.read_text())
    if not data["meta"].get("dev"):
        locks = locks_held()
        if not all(locks.values()):
            print(f"the judging pass needs the gpu1 lock (and gpu2, as the run) held: {locks}", file=sys.stderr)
            return 1
    return nudging.judge_main(args)


def flags_main(args) -> int:
    import c9n_export  # noqa: PLC0415 - its flag listing, unchanged

    return c9n_export.flags_main(args)


def build_main(args) -> int:
    import check_c9_cascade as chk  # noqa: PLC0415 - the checker imports this module

    return chk.build(args.work, args.handcheck, args.export, args.commit, args.date)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    for name in ("run", "dev"):
        p = sub.add_parser(name)
        p.add_argument("--stt", default=DEFAULT_STT)
        p.add_argument("--tts", default=DEFAULT_TTS)
        p.add_argument("--base", default=None, help="the chat model's base URL (llm.py's default)")
        if name == "run":
            p.add_argument("--out", required=True, type=Path)
        else:
            p.add_argument("--ids", required=True)
            p.add_argument("--work", required=True, type=Path)
    j = sub.add_parser("judge")
    j.add_argument("--sessions", required=True, type=Path)
    j.add_argument("--out", required=True, type=Path)
    j.add_argument("--base", default=None)
    f = sub.add_parser("flags")
    f.add_argument("--sessions", required=True, type=Path)
    b = sub.add_parser("build")
    b.add_argument("--work", required=True, type=Path)
    b.add_argument("--handcheck", required=True, type=Path)
    b.add_argument("--export", required=True, type=Path)
    b.add_argument("--commit", required=True)
    b.add_argument("--date", default=dt.date.today().isoformat())
    args = parser.parse_args(argv)
    try:
        return {"run": run_main, "dev": dev_main, "judge": judge_main, "flags": flags_main,
                "build": build_main}[args.cmd](args)
    except (llm.LlmError, RuntimeError, ConnectionError, TimeoutError, urllib.error.URLError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
