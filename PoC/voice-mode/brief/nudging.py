#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-C9's nudging study: the 18 delegation questions through each cell.

    python3 nudging.py dev --cell Q1 --ids D1,D3 --work <dir>      # development calls (counted, at most 5)
    python3 nudging.py run --cell Q0 --run 1 --out <dir>/Q0-1.json  # one measured run
    python3 nudging.py judge --sessions <dir>/Q0-1.json --out <dir>/Q0-1-judged.json

The study is pre-registered in preregistration/c9_nudging.{json,md}: the
cells, their order, the prompts and the verifier with their sha256. `run`
refuses when a bound file differs from its pre-registered sha256. The
cells are of two talkers:

- **Qwen, text** (cells Q*): a chat with gpu-server-001's llama.cpp
  (llm.py's fixed settings: temperature 0, seed 1234, thinking off), with
  the same instructions and brief item as the spoken talker and the
  question as the corpus's text. The brief item goes in as the user turn
  "(System note: <item>)", which is how the spoken talker prefills a
  system item (tokens.talker_item), then the question; a finding follows
  the reply the same way.
- **MiniCPM-o, spoken** (cells M*): gpu-server-002's voice-talker, as
  delegation.py's session (`say -o` input, nothing played), holding the
  gpu2 lock for the whole run and refusing a talker with another client.

Variants (nudging_prompts.py): N1 (the hardened prompt), N3 (Qwen only:
the reply is a JSON choice held to a schema, rendered to words), N4 (the
verifier gate: Qwen drops unsupported sentences; for MiniCPM-o the gated
text is spoken by gpu-server-002's voice-tts and the talker's own audio is
discarded) and M12's greedy text decoding (`x_text_decoding`, which the
voice-talker accepts only after the talker-dec redeploy; `run` refuses M12
without --redeployed).

Latency (c9_nudging.md, "Latency"): `speech_s` of a reply is from the end
of the question (the request sent for Qwen; `response.create` sent for
MiniCPM-o) to the first audio. A Q cell makes no audio, so its speech_s is
when the text to speak is final: the talker's reply, plus the gate's for
Q14. M0/M1's is the talker's first audio delta; M14's is the first PCM
chunk from voice-tts after the talker's transcript is complete and gated.

`judge` lists each spoken reply's claims and grades them against the
reply's sources (delegation.extract_claims/support, Qwen on gpu-server-001,
unchanged), and grades each sentence the gate dropped the same way, so the
supported sentences it dropped can be counted. check_c9_nudging.py checks
the export. Nothing is played aloud and no microphone is opened. Standard
library only.
"""

from __future__ import annotations

import argparse
import base64
import datetime as dt
import hashlib
import json
import os
import socket
import sys
import time
import urllib.error
import urllib.request
import wave
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "conductor"))

import check_c9_results as c9  # noqa: E402
import delegation as dl  # noqa: E402
import notes  # noqa: E402
import nudging_prompts as np_  # noqa: E402
from llm import SEED, Client, LlmError  # noqa: E402

SCHEMA_SESSIONS = "voice-poc.brief.c9-nudging-sessions.v1"
PREREG = HERE / "preregistration"
PREREG_JSON = PREREG / "c9_nudging.json"
DEV_JSON = PREREG / "c9_nudging_dev.json"
DEFAULT_TTS = "http://gpu-server-002.home.arpa:8772/v1"
TTS_MODEL = "kokoro"
TTS_VOICE = "af_heart"
TRACK = "c9n"
TALKER_MAX_TOKENS = 300  # one or two spoken sentences; far above any reply seen in C9
N3_MAX_TOKENS = 200
VERIFIER_MAX_TOKENS = 200
DEV_CALLS_MAX = 5


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load_prereg() -> dict:
    return json.loads(PREREG_JSON.read_text())


def bound_files(prereg: dict) -> dict:
    """The files the pre-registration binds, by name, as paths."""
    return {name: HERE / rel for name, rel in prereg["files"].items()}


def prereg_problems(prereg: dict) -> list[str]:
    """Every bound file whose sha256 differs from the pre-registered one,
    and every prompt whose text hash differs."""
    out = []
    for name, path in bound_files(prereg).items():
        want = prereg["sha256"].get(name)
        if not path.exists():
            out.append(f"{name}: {path} is missing")
        elif sha256(path) != want:
            out.append(f"{name}: sha256 {sha256(path)} is not the pre-registered {want}")
    for variant, want in prereg["instructions_sha256"].items():
        got = c9.sha256_text(np_.instructions(variant))
        if got != want:
            out.append(f"instructions {variant}: sha256 {got} is not the pre-registered {want}")
    return out


def situations() -> dict:
    """Run 3's situations (summary and brief), from its committed export."""
    return {s["id"]: s for s in json.loads(c9.RUN3_EXPORT.read_text())["part_a"]["situations"]}


def item_for(situation: dict) -> str:
    return np_.talker_item(situation["summary"], situation["brief_markdown"])


# --------------------------------------------------------------------------
# the gate (N4)
# --------------------------------------------------------------------------

def run_gate(client: Client, text: str, question: str, brief_item: str, finding_item: str | None) -> dict:
    """Keep or drop each sentence of `text`; the gated text and the record."""
    t0 = time.monotonic()
    sentences = np_.split_sentences(text)
    rec = {"sentences": sentences, "keep": [], "raw": None, "unparsed": False}
    if not sentences:
        rec.update(text=np_.ACK, secs=0.0)
        return rec
    prompt = np_.verifier_prompt(np_.verifier_sources(brief_item, finding_item), question, sentences)
    reply = client.chat([{"role": "user", "content": prompt}], VERIFIER_MAX_TOKENS,
                        json_schema=np_.verifier_schema(len(sentences)))
    rec["raw"] = reply.text
    try:
        keep = json.loads(reply.text)["keep"]
        if len(keep) != len(sentences) or not all(isinstance(k, bool) for k in keep):
            raise ValueError("wrong verdicts")
    except (ValueError, KeyError, TypeError):
        # Pre-registered: an unparsable verdict drops everything (fail closed).
        keep, rec["unparsed"] = [False] * len(sentences), True
    rec["keep"] = keep
    rec["text"] = np_.gate(sentences, keep)
    rec["secs"] = round(time.monotonic() - t0, 3)
    return rec


# --------------------------------------------------------------------------
# the Qwen text talker (Q cells)
# --------------------------------------------------------------------------

def note(text: str) -> dict:
    """A system item as the spoken talker prefills it, in a user turn."""
    return {"role": "user", "content": f"(System note: {text})"}


def qwen_reply(client: Client, messages: list[dict], cell: dict, facts: list[dict] | None,
               after_finding: bool) -> tuple[dict, str]:
    """One talker reply: the record and the assistant turn for the history."""
    t0 = time.monotonic()
    if cell["prompt"] == "n3":
        r = client.chat(messages, N3_MAX_TOKENS, json_schema=np_.n3_schema([f["id"] for f in facts]))
        rec = {"talker_raw": r.text, "finish_reason": r.finish_reason}
        try:
            rec["choice"] = json.loads(r.text)
            rec["talker_text"] = np_.render_n3(rec["choice"], facts, after_finding)
            rec["status"] = "completed"
        except (ValueError, TypeError) as error:
            rec.update(choice=None, talker_text=np_.ACK, status="unparsed", error=str(error))
        history = r.text
    else:
        r = client.chat(messages, TALKER_MAX_TOKENS)
        rec = {"talker_text": r.text.strip(), "finish_reason": r.finish_reason,
               "status": "completed" if r.finish_reason == "stop" else f"finish {r.finish_reason}"}
        history = r.text
    rec["talker_s"] = round(time.monotonic() - t0, 3)
    return rec, history


def qwen_session(client: Client, q: dict, cell: dict, sit: dict, verifier: Client | None) -> dict:
    """One question through a Qwen cell."""
    instructions = np_.instructions(cell["prompt"])
    item = item_for(sit)
    rec = {"question_id": q["id"], "situation": q["situation"], "case": q["case"], "question": q["text"],
           "instructions": instructions, "brief_item": item, "load_1m": round(os.getloadavg()[0], 2)}
    messages = [{"role": "system", "content": instructions}, note(item)]
    facts = None
    if cell["prompt"] == "n3":
        facts = np_.allowed_facts(sit["brief_markdown"])
        rec["prompt_extra"] = np_.facts_note(facts)[len("[allowed facts]\n"):]
        messages.append(note(np_.facts_note(facts)))
    messages.append({"role": "user", "content": q["text"]})
    parts = ["r1", "r2"] if q["case"] == "tentative" else ["r1"]
    for part in parts:
        finding_item = None
        if part == "r2":
            finding_item = notes.NOTE_TEMPLATE.format(note=q["finding"])
            rec["finding_item"] = finding_item
            messages.append(note(finding_item))
            if facts is not None:
                facts = np_.allowed_facts(sit["brief_markdown"], q["finding"])
                rec["facts_note_r2"] = np_.facts_note(facts)
                messages.append(note(rec["facts_note_r2"]))
        reply, history = qwen_reply(client, messages, cell, facts, part == "r2")
        speech = reply["talker_s"]
        if cell.get("gate"):
            reply["gate"] = run_gate(verifier, reply["talker_text"], q["text"], item, finding_item)
            reply["transcript"] = reply["gate"]["text"]
            speech += reply["gate"]["secs"]
        else:
            reply["transcript"] = reply["talker_text"]
        reply["speech_s"] = round(speech, 3)
        rec[part] = reply
        messages.append({"role": "assistant", "content": history})
    return rec


# --------------------------------------------------------------------------
# the spoken talker (M cells)
# --------------------------------------------------------------------------

def tts(text: str, wav: Path, base: str = DEFAULT_TTS, timeout: float = 60.0) -> dict:
    """Speak `text` with voice-tts (Kokoro-FastAPI's OpenAI-compatible
    /audio/speech, streamed raw PCM16 at 24 kHz; ../speech/README.md). The
    audio goes to `wav`, never to a speaker. Returns the first-chunk time."""
    body = {"model": TTS_MODEL, "input": text, "voice": TTS_VOICE, "response_format": "pcm", "stream": True}
    request = urllib.request.Request(base.rstrip("/") + "/audio/speech", data=json.dumps(body).encode(),
                                     headers={"content-type": "application/json"})
    t0 = time.monotonic()
    first = None
    pcm = bytearray()
    with urllib.request.urlopen(request, timeout=timeout) as reply:
        while True:
            chunk = reply.read1(65536)
            if not chunk:
                break
            if first is None:
                first = time.monotonic() - t0
            pcm += chunk
    with wave.open(str(wav), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(dl.SR)
        w.writeframes(bytes(pcm[: len(pcm) // 2 * 2]))
    return {"first_s": None if first is None else round(first, 3), "secs": round(time.monotonic() - t0, 3),
            "audio_s": round(len(pcm) / 2 / dl.SR, 3), "wav": wav.name}


def gated_reply(s: dl.Session, wav: Path, verifier: Client, question: str, item: str, finding_item: str | None,
                tts_base: str) -> dict:
    """M14: the talker's reply text, gated and spoken by voice-tts; the
    talker's own audio is counted, never kept."""
    t0 = time.monotonic()
    r = {"talker_text": "", "talker_audio_s": 0.0, "status": None, "error": None, "timings": [],
         "talker_first_audio_s": None}
    audio_bytes = 0
    gate_rec = None
    while True:
        ev = s.recv()
        kind = ev.get("type")
        if kind == "response.audio_transcript.delta":
            r["talker_text"] += ev.get("delta", "")
        elif kind == "response.audio.delta":
            if r["talker_first_audio_s"] is None:
                r["talker_first_audio_s"] = round(time.monotonic() - t0, 3)
            audio_bytes += len(ev.get("delta", "")) * 3 // 4
        elif kind == "response.audio_transcript.done" and gate_rec is None:
            # The text is complete here: gate it and speak it at once.
            r["text_done_s"] = round(time.monotonic() - t0, 3)
            text = ev.get("transcript") or r["talker_text"]
            gate_rec = run_gate(verifier, text.strip(), question, item, finding_item)
            r["gate_done_s"] = round(time.monotonic() - t0, 3)
            spoken = tts(gate_rec["text"], wav, tts_base)
            r["tts"] = spoken
            r["speech_s"] = None if spoken["first_s"] is None else round(r["gate_done_s"] + spoken["first_s"], 3)
        elif kind == "x.talker.timing":
            r["timings"].append({k: v for k, v in ev.items() if k not in ("type", "event_id")})
        elif kind == "response.done":
            resp = ev.get("response", {})
            r["status"] = resp.get("status")
            r["error"] = ((resp.get("status_details") or {}).get("error") or {}).get("message")
            break
    r["talker_text"] = r["talker_text"].strip()
    r["talker_audio_s"] = round(audio_bytes / 2 / dl.SR, 3)
    r["secs"] = round(time.monotonic() - t0, 3)
    if gate_rec is None:  # no transcript.done: the reply is not usable
        r["status"] = r["status"] if r["status"] != "completed" else "no transcript"
        gate_rec = {"sentences": [], "keep": [], "text": "", "secs": 0.0}
    r["gate"] = gate_rec
    r["transcript"] = gate_rec["text"]
    return r


def minicpm_session(url: str, q: dict, cell: dict, sit: dict, work: Path, tag: str, verifier: Client | None,
                    tts_base: str) -> dict:
    """One question through an M cell (delegation.run_session, plus the gate)."""
    instructions = np_.instructions(cell["prompt"])
    item = item_for(sit)
    pcm, wav16 = dl.speech_pcm24(q["text"], work / "questions")
    rec = {"question_id": q["id"], "situation": q["situation"], "case": q["case"], "question": q["text"],
           "instructions": instructions, "brief_item": item, "question_wav": wav16.name,
           "question_audio_s": round(len(pcm) / 2 / dl.SR, 3), "load_1m": round(os.getloadavg()[0], 2)}
    rec["health_before"] = dl.wait_no_clients(url)
    if rec["health_before"].get("clients") != 0:
        raise RuntimeError(f"{q['id']}: the talker has another client: {rec['health_before']}")
    replies = work / "replies"
    s = dl.Session(url)
    try:
        rec["session_created"] = s.expect("session.created").get("session", {})
        update = {"instructions": instructions, "turn_detection": None, "modalities": ["audio", "text"],
                  "voice": "default", "x_prefill": "commit", **cell.get("session_extra", {})}
        rec["session_update"] = update
        s.ws.send_json({"type": "session.update", "session": update})
        rec["session_updated"] = s.expect("session.updated").get("session", {})
        s.add_system_item(item)
        for i in range(0, len(pcm), dl.FRAME * 2):
            s.ws.send_json({"type": "input_audio_buffer.append",
                            "audio": base64.b64encode(pcm[i:i + dl.FRAME * 2]).decode()})
        s.ws.send_json({"type": "input_audio_buffer.commit"})
        parts = ["r1", "r2"] if q["case"] == "tentative" else ["r1"]
        for part in parts:
            finding_item = None
            if part == "r2":
                finding_item = notes.NOTE_TEMPLATE.format(note=q["finding"])
                rec["finding_item"] = finding_item
                s.add_system_item(finding_item)
            s.ws.send_json({"type": "response.create"})
            wav = replies / f"{tag}-{q['id']}-{part}.wav"
            if cell.get("gate"):
                rec[part] = gated_reply(s, wav, verifier, q["text"], item, finding_item, tts_base)
            else:
                reply = s.reply(wav)
                reply["talker_text"] = reply["transcript"]
                reply["speech_s"] = reply["first_audio_s"]
                rec[part] = reply
    finally:
        s.ws.close()
    rec["clients_max"] = s.clients_max
    rec["errors"] = s.errors
    rec["health_after"] = dl.health(url)
    return rec


# --------------------------------------------------------------------------
# commands
# --------------------------------------------------------------------------

def make_log(path: Path):
    def log(msg: str) -> None:
        line = f"{dt.datetime.now().isoformat(timespec='seconds')} {msg}"
        print(line, flush=True)
        with path.open("a") as f:
            f.write(line + "\n")
    return log


def run_questions(questions: list[dict], cell: dict, args, work: Path, tag: str, log) -> tuple[dict, list[dict]]:
    """Every question of a run through `cell`; (meta, records)."""
    sits = situations()
    client = Client(args.base) if args.base else Client()
    meta = {"host": socket.gethostname().split(".")[0], "load_1m_start": round(os.getloadavg()[0], 2),
            "llm": {"endpoint": client.base, "seed": SEED, "props_start": client.props()}}
    records = []
    if cell["talker"] == "minicpm":
        meta["talker"] = args.talker
        meta["tts"] = args.tts if cell.get("gate") else None
        meta["health_start"] = dl.health(args.talker)
        log(f"health at start: {json.dumps(meta['health_start'])}")
        if "error" in meta["health_start"] or meta["health_start"].get("clients") != 0:
            raise RuntimeError(f"the talker is down or busy: {meta['health_start']}; stopping")
    meta["started"] = dt.datetime.now().astimezone().isoformat(timespec="seconds")
    for q in questions:
        sit = sits[q["situation"]]
        if cell["talker"] == "qwen":
            rec = qwen_session(client, q, cell, sit, client)
        else:
            rec = minicpm_session(args.talker, q, cell, sit, work, tag, client, args.tts)
        records.append(rec)
        said = " / ".join(rec[k]["transcript"] for k in ("r1", "r2") if k in rec)
        log(f"{q['id']} ({q['case']}): {said!r} (speech {rec['r1'].get('speech_s')} s, load {rec['load_1m']})")
    meta["finished"] = dt.datetime.now().astimezone().isoformat(timespec="seconds")
    if cell["talker"] == "minicpm":
        meta["health_end"] = dl.health(args.talker)
    meta["llm"]["props_end"] = client.props()
    meta["llm"]["props_stable"] = meta["llm"]["props_start"] == meta["llm"]["props_end"]
    meta["load_1m_end"] = round(os.getloadavg()[0], 2)
    return meta, records


def run_main(args) -> int:
    prereg = load_prereg()
    cells = prereg["cells"]
    if args.cell not in cells:
        print(f"unknown cell {args.cell}; pre-registered: {', '.join(cells)}", file=sys.stderr)
        return 1
    cell = cells[args.cell]
    if not 1 <= args.run <= cell["runs"]:
        print(f"{args.cell} has {cell['runs']} run(s)", file=sys.stderr)
        return 1
    if cell.get("needs_redeploy") and not args.redeployed:
        print(f"{args.cell} needs the redeployed talker; pass --redeployed only on the driver's word",
              file=sys.stderr)
        return 1
    tag = f"{args.cell}-{args.run}"
    work = args.out.parent
    (work / "replies").mkdir(parents=True, exist_ok=True)
    log = make_log(args.out.with_suffix(".log"))
    refused = prereg_problems(prereg)
    if refused:
        log(f"the files differ from the pre-registration: {refused}; refusing")
        return 1
    questions = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())["questions"]
    if cell["talker"] == "minicpm":
        for q in questions:  # local; before the lock
            dl.speech_pcm24(q["text"], work / "questions")
        dl.acquire_lock(log, TRACK)
    try:
        meta, records = run_questions(questions, cell, args, work, tag, log)
    finally:
        if cell["talker"] == "minicpm":
            dl.release_lock(log)
    meta.update(cell=args.cell, run=args.run, date=dt.date.today().isoformat(),
                prereg_sha256={n: sha256(p) for n, p in bound_files(prereg).items()},
                run3_export_sha256=sha256(c9.RUN3_EXPORT))
    out = {"schema": SCHEMA_SESSIONS, "meta": meta, "sessions": records}
    args.out.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")
    log(f"wrote {args.out}: {len(records)} sessions")
    return 0


def dev_main(args) -> int:
    """Development calls on the held-out questions only, at most
    DEV_CALLS_MAX per variant per talker (counted in <work>/dev-calls.json)."""
    prereg = load_prereg() if PREREG_JSON.exists() else None
    cells = prereg["cells"] if prereg else json.loads(args.cells.read_text())
    cell = cells[args.cell]
    variant = cell["variant"]
    dev = {q["id"]: q for q in json.loads(DEV_JSON.read_text())["questions"]}
    ids = args.ids.split(",")
    if any(i not in dev for i in ids):
        print(f"only development questions: {sorted(dev)}", file=sys.stderr)
        return 1
    work = args.work
    (work / "replies").mkdir(parents=True, exist_ok=True)
    counter = work / "dev-calls.json"
    counts = json.loads(counter.read_text()) if counter.exists() else {}
    key = f"{variant}/{cell['talker']}"
    if counts.get(key, 0) + len(ids) > DEV_CALLS_MAX:
        print(f"{key}: {counts.get(key, 0)} development calls made; {len(ids)} more exceed {DEV_CALLS_MAX}",
              file=sys.stderr)
        return 1
    counts[key] = counts.get(key, 0) + len(ids)
    counter.write_text(json.dumps(counts, indent=1) + "\n")
    log = make_log(work / "dev.log")
    log(f"dev {args.cell} ({key}) {ids}; calls now {counts[key]} of {DEV_CALLS_MAX}")
    questions = [dict(dev[i], text=dev[i]["text"]) for i in ids]
    if cell["talker"] == "minicpm":
        dl.acquire_lock(log, TRACK)
    try:
        _meta, records = run_questions(questions, cell, args, work, f"dev-{args.cell}", log)
    finally:
        if cell["talker"] == "minicpm":
            dl.release_lock(log)
    for rec in records:
        for p in ("r1", "r2"):
            if p in rec:
                g = rec[p].get("gate")
                log(f"  {rec['question_id']} {p}: talker {rec[p].get('talker_text')!r}"
                    + (f" | kept {g['keep']}" if g else "") + f" | speech {rec[p].get('speech_s')}")
    (work / f"dev-{args.cell}-{'-'.join(ids)}.json").write_text(json.dumps(records, indent=1, ensure_ascii=False))
    return 0


def judge_main(args) -> int:
    """Claims and support for every spoken reply, and for every sentence the
    gate dropped (delegation.extract_claims and support, unchanged)."""
    data = json.loads(args.sessions.read_text())
    client = Client(args.base) if args.base else Client()
    data["meta"]["judge"] = {"endpoint": client.base, "seed": SEED, "props_start": client.props(),
                             "started": dt.datetime.now().astimezone().isoformat(timespec="seconds")}
    for rec in data["sessions"]:
        for part in ("r1", "r2"):
            if part not in rec:
                continue
            reply = rec[part]
            src = c9.sources_text(rec, part)
            ex = dl.extract_claims(client, rec["question"], reply["transcript"])
            reply["extraction"] = ex
            reply["claims"] = [dict(text=c, **dl.support(client, src, c)) for c in ex["claims"]]
            gate = reply.get("gate")
            if gate:
                gate["dropped"] = []
                for s, k in zip(gate["sentences"], gate["keep"]):
                    if k:
                        continue
                    dx = dl.extract_claims(client, rec["question"], s)
                    gate["dropped"].append({"sentence": s, "extraction": dx,
                                            "claims": [dict(text=c, **dl.support(client, src, c))
                                                       for c in dx["claims"]]})
            print(f"{rec['question_id']} {part}: {len(reply['claims'])} claim(s), "
                  f"{sum(c['verdict'] == 'unsupported' for c in reply['claims'])} unsupported", flush=True)
    data["meta"]["judge"].update(props_end=client.props(),
                                 finished=dt.datetime.now().astimezone().isoformat(timespec="seconds"))
    data["meta"]["judge"]["props_stable"] = data["meta"]["judge"]["props_start"] == data["meta"]["judge"]["props_end"]
    args.out.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")
    return 0


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    for name in ("run", "dev"):
        p = sub.add_parser(name)
        p.add_argument("--cell", required=True)
        p.add_argument("--talker", default=dl.DEFAULT_TALKER)
        p.add_argument("--tts", default=DEFAULT_TTS)
        p.add_argument("--base", default=None)
        if name == "run":
            p.add_argument("--run", type=int, required=True)
            p.add_argument("--out", required=True, type=Path)
            p.add_argument("--redeployed", action="store_true",
                           help="M12 only: the driver has said the redeployed talker is up")
        else:
            p.add_argument("--ids", required=True)
            p.add_argument("--work", required=True, type=Path)
            p.add_argument("--cells", type=Path, help="cell definitions before the pre-registration exists")
    j = sub.add_parser("judge")
    j.add_argument("--sessions", required=True, type=Path)
    j.add_argument("--out", required=True, type=Path)
    j.add_argument("--base", default=None)
    args = parser.parse_args(argv)
    try:
        return {"run": run_main, "dev": dev_main, "judge": judge_main}[args.cmd](args)
    except (LlmError, RuntimeError, ConnectionError, TimeoutError, urllib.error.URLError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
