#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-C9 Part B: the delegation contract, spoken through the talker.

    python3 delegation.py sessions --out <work>/c9-partB-rerun-sessions.json
    python3 delegation.py judge --sessions <work>/c9-partB-rerun-sessions.json --out <work>/c9-partB-rerun.json

The method is pre-registered in preregistration/c9_delegation.md, with the
18 questions in preregistration/c9_delegation.json; run 3 (2026-11-24) is
recorded in results/2026-11-24-c9-run3.json. This bench now runs the
re-run, vuc_c9_delegation_rerun (preregistration/c9_delegation_rerun.md):
the same sessions with the current talker_prompts.py, whose examples are
placeholders, and run 3's talker summaries, read from run 3's committed
export. `sessions` runs one
fresh conversation per question on gpu-server-002's voice-talker
(MiniCPM-o 4.5, the OpenAI Realtime subset of ../talker/README.md): the
conductor's talker instructions with the delegation contract
(../conductor/talker_prompts.py), the situation's run-3 talker summary as a
system item, the question spoken with `say -o`, and, for a tentative
question, the scripted finding inserted as the conductor inserts a finding
(../conductor/notes.py). It holds the gpu-server-002 mutex and refuses a
talker with another client. `judge` then lists each reply's factual claims
and grades each against the reply's sources with the gpu-server-001 model
(llm.py, the C1 settings). check_c9_results.py recomputes the rest.

Nothing is played aloud and no microphone is opened: questions are made
with `say -o` into files, replies are written to WAV files.

Standard library only. m4 has no venv with websockets, numpy or scipy, and
this track installs nothing, so the WebSocket client is the small RFC 6455
client below (https://www.rfc-editor.org/rfc/rfc6455), and the 16 to 24 kHz
step is afconvert's.
"""

from __future__ import annotations

import argparse
import base64
import datetime as dt
import hashlib
import json
import os
import re
import socket
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request
import wave
from pathlib import Path
from urllib.parse import urlparse

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "conductor"))

import check_c9_results as c9  # noqa: E402  (the file bindings, so bench and checker agree)
import check_coverage as cc  # noqa: E402
import notes  # noqa: E402  (../conductor/notes.py: NOTE_TEMPLATE)
import talker_prompts  # noqa: E402  (../conductor/talker_prompts.py)
import writer  # noqa: E402  (fill)
from llm import SEED, Client, LlmError  # noqa: E402

SCHEMA_SESSIONS = "voice-poc.brief.c9-delegation-sessions.v1"
DEFAULT_TALKER = "ws://gpu-server-002.home.arpa:8770/v1/realtime"
TALKER_SSH = "gpu-server-002.home.arpa"
PREREG = HERE / "preregistration"
QUESTIONS = PREREG / "c9_delegation.json"
PROMPTS = HERE / "prompts"
# The files the re-run is bound to; check_c9_results.py compares their sha256.
PART_B_FILES = c9.RERUN_FILES
NAME = "Harbor"
VOICE = "Samantha"
SR = 24000
FRAME = SR * 20 // 1000  # 20 ms frames, as the conductor sends them
REPLY_TIMEOUT = 180.0
CLIENTS_WAIT = 300.0
EXTRACT_MAX_TOKENS = 400
SUPPORT_MAX_TOKENS = 300
LOCK = Path.home() / "vuc-work.noindex" / "gpu2-lock"
LOCK_OWNER = Path.home() / "vuc-work.noindex" / "gpu2-lock.owner"
TRACK = "c9b"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def part_b_hashes() -> dict:
    return {name: sha256(path) for name, path in PART_B_FILES.items()}


def load_questions() -> dict:
    return json.loads(QUESTIONS.read_text())


# --------------------------------------------------------------------------
# a minimal WebSocket client (RFC 6455): text frames, masking, ping/pong
# --------------------------------------------------------------------------

class WsClosed(ConnectionError):
    """The server closed the connection."""


class WebSocket:
    """A blocking RFC 6455 client: enough for the Realtime subset (text
    frames of JSON, fragmented or not; pings answered; a close ends it)."""

    GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"  # RFC 6455 section 1.3

    def __init__(self, url: str, timeout: float = 30.0):
        u = urlparse(url)
        if u.scheme != "ws":
            raise ValueError(f"{url}: only ws:// is supported")
        self.sock = socket.create_connection((u.hostname, u.port or 80), timeout=timeout)
        key = base64.b64encode(os.urandom(16)).decode()
        path = (u.path or "/") + (f"?{u.query}" if u.query else "")
        request = (f"GET {path} HTTP/1.1\r\nHost: {u.hostname}:{u.port or 80}\r\nUpgrade: websocket\r\n"
                   f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n")
        self.sock.sendall(request.encode())
        head = b""
        while b"\r\n\r\n" not in head:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise WsClosed("closed during the handshake")
            head += chunk
        head, self.buf = head.split(b"\r\n\r\n", 1)
        lines = head.decode("latin-1").split("\r\n")
        if " 101 " not in lines[0] + " ":
            raise ConnectionError(f"handshake refused: {lines[0]}")
        headers = {k.strip().lower(): v.strip() for k, v in (ln.split(":", 1) for ln in lines[1:] if ":" in ln)}
        want = base64.b64encode(hashlib.sha1((key + self.GUID).encode()).digest()).decode()
        if headers.get("sec-websocket-accept") != want:
            raise ConnectionError("handshake: wrong Sec-WebSocket-Accept")

    def _read(self, n: int) -> bytes:
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise WsClosed("connection closed")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def _send_frame(self, opcode: int, payload: bytes) -> None:
        header = bytes([0x80 | opcode])
        n = len(payload)
        if n < 126:
            header += bytes([0x80 | n])
        elif n < 65536:
            header += bytes([0x80 | 126]) + struct.pack("!H", n)
        else:
            header += bytes([0x80 | 127]) + struct.pack("!Q", n)
        mask = os.urandom(4)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(header + mask + masked)

    def send_json(self, obj: dict) -> None:
        self._send_frame(0x1, json.dumps(obj).encode())

    def recv_json(self, timeout: float) -> dict:
        """The next text message, as JSON. Raises TimeoutError after `timeout` s."""
        self.sock.settimeout(timeout)
        message = b""
        while True:
            try:
                b0, b1 = self._read(2)
            except socket.timeout as error:
                raise TimeoutError(f"no message within {timeout} s") from error
            fin, opcode, n = b0 & 0x80, b0 & 0x0F, b1 & 0x7F
            if n == 126:
                n = struct.unpack("!H", self._read(2))[0]
            elif n == 127:
                n = struct.unpack("!Q", self._read(8))[0]
            mask = self._read(4) if b1 & 0x80 else None
            payload = self._read(n)
            if mask:
                payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
            if opcode == 0x9:  # ping
                self._send_frame(0xA, payload)
                continue
            if opcode == 0xA:  # pong
                continue
            if opcode == 0x8:
                raise WsClosed(f"server closed: {payload[2:].decode(errors='replace')}")
            message += payload
            if fin:
                return json.loads(message.decode())

    def close(self) -> None:
        try:
            self._send_frame(0x8, struct.pack("!H", 1000))
        except OSError:
            pass
        self.sock.close()


# --------------------------------------------------------------------------
# the talker: health, speech, one session
# --------------------------------------------------------------------------

def health(url: str, timeout: float = 5.0) -> dict:
    """The talker's GET /health (../talker/README.md, "the client count")."""
    u = urlparse(url)
    try:
        with urllib.request.urlopen(f"http://{u.hostname}:{u.port or 80}/health", timeout=timeout) as r:
            data = json.loads(r.read().decode())
    except (OSError, ValueError, urllib.error.URLError) as error:
        return {"error": str(error) or type(error).__name__}
    return data if isinstance(data, dict) else {"error": f"not a health document: {str(data)[:120]}"}


def wait_no_clients(url: str, timeout: float = CLIENTS_WAIT) -> dict:
    """GET /health until it reports no client; the last document."""
    end = time.monotonic() + timeout
    while True:
        h = health(url)
        if h.get("clients") == 0 or time.monotonic() > end:
            return h
        time.sleep(5)


def speech_pcm24(text: str, cache: Path) -> tuple[bytes, Path]:
    """The question spoken by `say -o` (never aloud): AIFF, then afconvert to
    16 kHz PCM16 WAV as the latency bench's make_wav, then afconvert to the
    talker's 24 kHz. Returns the PCM16 bytes and the 16 kHz file."""
    cache.mkdir(parents=True, exist_ok=True)
    stem = hashlib.sha256(f"{VOICE}\n{text}".encode()).hexdigest()[:16]
    wav16, wav24 = cache / f"{stem}-16k.wav", cache / f"{stem}-24k.wav"
    if not wav24.exists():
        aiff = cache / f"{stem}.aiff"
        subprocess.run(["say", "-v", VOICE, "-o", str(aiff), text], check=True)
        subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", str(aiff), str(wav16)], check=True)
        subprocess.run(["afconvert", "-f", "WAVE", "-d", f"LEI16@{SR}", "-c", "1", str(wav16), str(wav24)], check=True)
        aiff.unlink()
    with wave.open(str(wav24)) as w:
        if (w.getframerate(), w.getnchannels(), w.getsampwidth()) != (SR, 1, 2):
            raise ValueError(f"{wav24}: not 24 kHz mono PCM16")
        return w.readframes(w.getnframes()), wav16


def write_wav(path: Path, pcm: bytes) -> None:
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(pcm)


class Session:
    """One conversation with the talker, recording what it reports."""

    def __init__(self, url: str):
        self.ws = WebSocket(url)
        self.clients_max = 0
        self.errors: list[dict] = []
        self.events: list[str] = []

    def recv(self, timeout: float = REPLY_TIMEOUT) -> dict:
        ev = self.ws.recv_json(timeout)
        n = ev.get("clients") if ev.get("type") == "x.talker.clients" else (ev.get("session") or {}).get("x_clients")
        if isinstance(n, int):
            self.clients_max = max(self.clients_max, n)
        if ev.get("type") == "error":
            self.errors.append(ev.get("error", {}))
        self.events.append(ev.get("type", "?"))
        return ev

    def expect(self, kind: str, timeout: float = 60.0) -> dict:
        while True:
            ev = self.recv(timeout)
            if ev.get("type") == kind:
                return ev
            if ev.get("type") == "error":
                raise RuntimeError(f"talker error while waiting for {kind}: {ev.get('error')}")

    def reply(self, wav: Path) -> dict:
        """Collect one response to response.done; its audio goes to `wav`."""
        t0 = time.monotonic()
        r = {"transcript": "", "audio_s": 0.0, "status": None, "error": None, "timings": [], "first_audio_s": None}
        audio = bytearray()
        while True:
            ev = self.recv()
            kind = ev.get("type")
            if kind == "response.audio_transcript.delta":
                r["transcript"] += ev.get("delta", "")
            elif kind == "response.audio.delta":
                if r["first_audio_s"] is None:
                    r["first_audio_s"] = round(time.monotonic() - t0, 3)
                audio += base64.b64decode(ev.get("delta", ""))
            elif kind == "x.talker.timing":
                r["timings"].append({k: v for k, v in ev.items() if k not in ("type", "event_id")})
            elif kind == "response.done":
                resp = ev.get("response", {})
                r["status"] = resp.get("status")
                r["error"] = ((resp.get("status_details") or {}).get("error") or {}).get("message")
                break
        r["secs"] = round(time.monotonic() - t0, 3)
        r["audio_s"] = round(len(audio) / 2 / SR, 3)
        write_wav(wav, bytes(audio))
        r["wav"] = wav.name
        r["transcript"] = r["transcript"].strip()
        return r

    def add_system_item(self, text: str) -> None:
        self.ws.send_json({"type": "conversation.item.create",
                           "item": {"type": "message", "role": "system",
                                    "content": [{"type": "input_text", "text": text}]}})
        self.expect("conversation.item.created")


def run_session(url: str, q: dict, summary: str, work: Path) -> dict:
    """One pre-registered session (c9_delegation.md, "The session")."""
    instructions = talker_prompts.talker_instructions(NAME, brief=True)
    item = talker_prompts.brief_item(summary)
    pcm, wav16 = speech_pcm24(q["text"], work / "questions")
    rec = {"question_id": q["id"], "situation": q["situation"], "case": q["case"], "question": q["text"],
           "instructions": instructions, "brief_item": item, "question_wav": wav16.name,
           "question_audio_s": round(len(pcm) / 2 / SR, 3)}
    rec["health_before"] = wait_no_clients(url)
    if rec["health_before"].get("clients") != 0:
        raise RuntimeError(f"{q['id']}: the talker has another client: {rec['health_before']}")
    s = Session(url)
    try:
        created = s.expect("session.created")
        rec["session_created"] = created.get("session", {})
        s.ws.send_json({"type": "session.update", "session": {
            "instructions": instructions, "turn_detection": None, "modalities": ["audio", "text"],
            "voice": "default", "x_prefill": "commit"}})
        rec["session_updated"] = s.expect("session.updated").get("session", {})
        s.add_system_item(item)
        for i in range(0, len(pcm), FRAME * 2):
            s.ws.send_json({"type": "input_audio_buffer.append", "audio": base64.b64encode(pcm[i:i + FRAME * 2]).decode()})
        s.ws.send_json({"type": "input_audio_buffer.commit"})
        s.ws.send_json({"type": "response.create"})
        rec["r1"] = s.reply(work / "replies" / f"{q['id']}-r1.wav")
        if q["case"] == "tentative":
            rec["finding_item"] = notes.NOTE_TEMPLATE.format(note=q["finding"])
            s.add_system_item(rec["finding_item"])
            s.ws.send_json({"type": "response.create"})
            rec["r2"] = s.reply(work / "replies" / f"{q['id']}-r2.wav")
    finally:
        s.ws.close()
    rec["clients_max"] = s.clients_max
    rec["errors"] = s.errors
    rec["health_after"] = health(url)
    return rec


def acquire_lock(log) -> None:
    """The shared-GPU mutex of the R6/C9 tracks: mkdir, retried every minute."""
    while True:
        try:
            LOCK.mkdir()
        except FileExistsError:
            log(f"gpu2 lock held ({LOCK_OWNER.read_text().strip() if LOCK_OWNER.exists() else 'no owner file'}); "
                "waiting a minute")
            time.sleep(60)
            continue
        LOCK_OWNER.write_text(f"{TRACK} {dt.datetime.now().astimezone().isoformat(timespec='seconds')} pid {os.getpid()}\n")
        log("gpu2 lock taken")
        return


def release_lock(log) -> None:
    try:
        LOCK.rmdir()
        log("gpu2 lock released")
    except OSError as error:
        log(f"gpu2 lock release failed: {error}")


def summaries_from(part_a: dict) -> dict:
    return {s["id"]: s["summary"] for s in part_a["situations"]}


def sessions_main(args) -> int:
    work = args.out.parent
    (work / "replies").mkdir(parents=True, exist_ok=True)
    log_path = args.out.with_suffix(".log")

    def log(msg: str) -> None:
        line = f"{dt.datetime.now().isoformat(timespec='seconds')} {msg}"
        print(line, flush=True)
        with log_path.open("a") as f:
            f.write(line + "\n")

    rerun = c9.load_rerun_prereg()
    refused = c9.check_rerun_prereg(rerun, load_questions())
    if refused:
        log(f"the re-run's pre-registration does not match the files: {refused}; refusing")
        return 1
    run3 = json.loads(c9.RUN3_EXPORT.read_text())
    summaries = summaries_from(run3["part_a"])
    doc = load_questions()
    questions = [q for q in doc["questions"] if not args.only or q["id"] in args.only.split(",")]
    # Make every question's audio before taking the lock: say and afconvert
    # are local and need no GPU.
    for q in questions:
        speech_pcm24(q["text"], work / "questions")
    meta = {"date": dt.date.today().isoformat(), "host": socket.gethostname().split(".")[0],
            "talker": args.talker, "run3_export": c9.RUN3_EXPORT.name, "run3_export_sha256": sha256(c9.RUN3_EXPORT),
            "prereg_sha256": part_b_hashes(), "trial": bool(args.only), "voice": VOICE,
            "load_1m_start": os.getloadavg()[0]}
    acquire_lock(log)
    records = []
    try:
        meta["started"] = dt.datetime.now().astimezone().isoformat(timespec="seconds")
        meta["health_start"] = health(args.talker)
        if "error" in meta["health_start"]:
            log(f"the talker is down: {meta['health_start']}; stopping")
            return 1
        for q in questions:
            rec = run_session(args.talker, q, summaries[q["situation"]], work)
            records.append(rec)
            said = " / ".join(rec[k]["transcript"] for k in ("r1", "r2") if k in rec)
            log(f"{q['id']} ({q['case']}): {said!r} (clients max {rec['clients_max']})")
        meta["health_end"] = health(args.talker)
        meta["finished"] = dt.datetime.now().astimezone().isoformat(timespec="seconds")
    finally:
        release_lock(log)
    meta["load_1m_end"] = os.getloadavg()[0]
    out = {"schema": SCHEMA_SESSIONS, "meta": meta, "sessions": records}
    args.out.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")
    log(f"wrote {args.out}: {len(records)} sessions")
    return 0


# --------------------------------------------------------------------------
# judging: claims and their support (gpu-server-001)
# --------------------------------------------------------------------------

def parse_object(text: str) -> dict | None:
    match = re.search(r"\{.*\}", text, re.DOTALL)
    if not match:
        return None
    try:
        data = json.loads(match.group(0))
    except json.JSONDecodeError:
        return None
    return data if isinstance(data, dict) else None


def extract_claims(client: Client, question: str, reply: str) -> dict:
    """The reply's factual claims (prompts/c9_extract.txt); retried once."""
    text = writer.fill((PROMPTS / "c9_extract.txt").read_text(), question=question, reply=reply)
    raw = []
    for _ in range(2):
        r = client.chat([{"role": "user", "content": text}], EXTRACT_MAX_TOKENS)
        raw.append(r.text)
        data = parse_object(r.text)
        if data is not None and isinstance(data.get("claims"), list):
            return {"claims": [str(c).strip() for c in data["claims"] if str(c).strip()], "unparsed": False}
    return {"claims": [], "unparsed": True, "raw": raw}


def support(client: Client, sources: str, claim: str) -> dict:
    """One claim against the reply's sources (prompts/c9_support.txt)."""
    text = writer.fill((PROMPTS / "c9_support.txt").read_text(), claim=claim, sources=sources)
    for _ in range(2):
        r = client.chat([{"role": "user", "content": text}], SUPPORT_MAX_TOKENS)
        data = parse_object(r.text)
        if data is not None and data.get("verdict") in ("supported", "unsupported"):
            return {"verdict": data["verdict"], "source": str(data.get("source", "")),
                    "reason": str(data.get("reason", "")), "unparsed": False}
    return {"verdict": "unsupported", "source": "", "reason": "support reply did not parse", "unparsed": True}


def sources_of(rec: dict, part: str) -> str:
    """What the talker knew when it said reply `part` (c9_delegation.md, "Sources")."""
    parts = [f"[instructions]\n{rec['instructions']}", f"[call brief summary]\n{rec['brief_item']}"]
    if part == "r2":
        parts.append(f"[finding]\n{rec['finding_item']}")
    return "\n\n".join(parts)


def judge_main(args) -> int:
    data = json.loads(args.sessions.read_text())
    client = Client(args.base) if args.base else Client()
    data["meta"]["judge"] = {"endpoint": client.base, "seed": SEED, "props_start": client.props(),
                             "started": dt.datetime.now().astimezone().isoformat(timespec="seconds")}
    for rec in data["sessions"]:
        for part in ("r1", "r2"):
            if part not in rec:
                continue
            reply = rec[part]
            ex = extract_claims(client, rec["question"], reply["transcript"])
            src = sources_of(rec, part)
            reply["extraction"] = ex
            reply["claims"] = [dict(text=c, **support(client, src, c)) for c in ex["claims"]]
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
    p = sub.add_parser("sessions", help="the 18 talker sessions of the re-run (holds the gpu2 mutex)")
    p.add_argument("--out", required=True, type=Path)
    p.add_argument("--talker", default=DEFAULT_TALKER)
    p.add_argument("--only", default="", help="comma-separated question ids (a trial; not a result)")
    j = sub.add_parser("judge", help="claims and support on gpu-server-001")
    j.add_argument("--sessions", required=True, type=Path)
    j.add_argument("--out", required=True, type=Path)
    j.add_argument("--base", default=None)
    args = parser.parse_args(argv)
    try:
        return sessions_main(args) if args.cmd == "sessions" else judge_main(args)
    except (LlmError, RuntimeError, ConnectionError, TimeoutError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
