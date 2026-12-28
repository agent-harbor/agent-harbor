# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""HTTP clients for the bake-off's candidates: one small adapter per candidate,
each talking to that model's own server (preregistration.md § Speed).

Every adapter's synth(text, seed) returns one dict:

    {"first_audio_s", "total_s", "pcm" (bytes: mono PCM16 little-endian),
     "rate", "streamed", "http_status", "error"}

- `first_audio_s`: from sending the request to the first audio byte. For a
  streaming server (zonos, higgs) that is the first non-empty chunk of audio
  in the body; for the others it is the whole synthesis, and `streamed` is
  False ("not streaming" in the export).
- `total_s`: from sending the request to the last byte.
- `pcm` is empty when the server returned no audio; the bench scores that as
  an empty transcript.

The request each adapter sends is what pins.json's `generation.request` gives
for its candidate (the card's recommendation, cited there), plus the text, the
seed where the stack takes one, and the voice (preregistration.md § Voice).
Nothing is played: audio comes back as bytes and the bench writes it to disk.

Standard library only, so the bench runs as a plain client on any host
(drama's runs on the executor that serves it, the only place its port is
reachable from).
"""

from __future__ import annotations

import base64
import http.client
import json
import re
import struct
import time
from array import array
from pathlib import Path
from urllib.parse import urlparse

TIMEOUT = 300
WARMUP_TEXT = "Загряване."
EMPTY_WAV_BYTES = 44  # a WAV header alone: drama's server answers an empty synthesis with ≤ 44 bytes


class SynthError(RuntimeError):
    """A synthesis the server refused or could not complete."""


# -- audio decoding -----------------------------------------------------------------------------

def float32_to_pcm16(data: bytes) -> bytes:
    """Little-endian float32 samples to PCM16: clipped to [-1, 1], scaled by 32767, rounded."""
    f = array("f")
    f.frombytes(data[: len(data) - len(data) % 4])
    if f.itemsize != 4:
        raise SynthError("float32 decoding needs a 4-byte float")
    out = array("h", (int(round(max(-1.0, min(1.0, x if x == x else 0.0)) * 32767)) for x in f))
    return out.tobytes()


def parse_wav(data: bytes) -> tuple[bytes, int]:
    """(mono PCM16, rate) from a RIFF/WAVE body: PCM16 or float32, the first channel kept.

    A streamed WAV may carry 0xFFFFFFFF sizes (llama.cpp and others write that
    when the length is unknown), so the data chunk runs to the end of the body."""
    if len(data) < 12 or data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise SynthError("not a RIFF/WAVE body")
    pos, fmt = 12, None
    while pos + 8 <= len(data):
        cid, size = data[pos:pos + 4], struct.unpack("<I", data[pos + 4:pos + 8])[0]
        body = pos + 8
        if cid == b"fmt ":
            tag, channels, rate, _br, _align, bits = struct.unpack("<HHIIHH", data[body:body + 16])
            if tag == 0xFFFE and size >= 26:  # WAVE_FORMAT_EXTENSIBLE: the subformat's first two bytes
                tag = struct.unpack("<H", data[body + 24:body + 26])[0]
            fmt = (tag, channels, rate, bits)
        elif cid == b"data":
            if fmt is None:
                raise SynthError("WAV data before its fmt chunk")
            end = len(data) if size == 0xFFFFFFFF or body + size > len(data) else body + size
            return _to_mono_pcm16(data[body:end], *fmt), fmt[2]
        pos = body + size + (size & 1)
    raise SynthError("WAV without a data chunk")


def _to_mono_pcm16(raw: bytes, tag: int, channels: int, rate: int, bits: int) -> bytes:
    if tag == 1 and bits == 16:
        pcm = raw[: len(raw) - len(raw) % 2]
    elif tag == 3 and bits == 32:
        pcm = float32_to_pcm16(raw)
    else:
        raise SynthError(f"unsupported WAV sample format (tag {tag}, {bits} bits)")
    if channels > 1:
        s = array("h")
        s.frombytes(pcm[: len(pcm) - len(pcm) % (2 * channels)])
        pcm = array("h", s[::channels]).tobytes()
    return pcm


def wav_bytes(pcm: bytes, rate: int) -> bytes:
    """A mono PCM16 WAV file."""
    import io
    import wave

    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)
    return buf.getvalue()


def rate_from_headers(headers: dict, default: int | None = None) -> int | None:
    """The sample rate a server states: an X-…-Sample-Rate header or a `rate=` parameter of Content-Type."""
    for k in ("x-audio-sample-rate", "x-sample-rate"):
        if headers.get(k):
            return int(headers[k])
    m = re.search(r"rate=(\d+)", headers.get("content-type", ""))
    return int(m.group(1)) if m else default


# -- HTTP ---------------------------------------------------------------------------------------

class Response:
    """A timed HTTP exchange: status, lower-cased headers, body chunks with their arrival times."""

    def __init__(self, status: int, headers: dict, chunks: list[tuple[float, bytes]], t0: float, t_end: float):
        self.status, self.headers, self.chunks, self.t0, self.t_end = status, headers, chunks, t0, t_end

    @property
    def body(self) -> bytes:
        return b"".join(c for _, c in self.chunks)

    @property
    def total_s(self) -> float:
        return self.t_end - self.t0

    def first_chunk_s(self) -> float | None:
        return next((t - self.t0 for t, c in self.chunks if c), None)


def request(base_url: str, method: str, path: str, body: dict | None = None, timeout: float = TIMEOUT) -> Response:
    """One request on a fresh connection; the clock starts just before the request is sent."""
    u = urlparse(base_url)
    conn_cls = http.client.HTTPSConnection if u.scheme == "https" else http.client.HTTPConnection
    conn = conn_cls(u.hostname, u.port, timeout=timeout)
    prefix = u.path.rstrip("/")
    data = json.dumps(body, ensure_ascii=False).encode() if body is not None else None
    headers = {"Content-Type": "application/json"} if data is not None else {}
    try:
        t0 = time.perf_counter()
        conn.request(method, prefix + path, body=data, headers=headers)
        resp = conn.getresponse()
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        chunks = []
        while True:
            c = resp.read1(65536)
            if not c:
                break
            chunks.append((time.perf_counter(), c))
        return Response(resp.status, hdrs, chunks, t0, time.perf_counter())
    finally:
        conn.close()


def get_json(base_url: str, path: str, timeout: float = 10) -> dict:
    """A health or listing reply: {"status": HTTP status, "body": parsed JSON or text}."""
    r = request(base_url, "GET", path, timeout=timeout)
    text = r.body.decode("utf-8", "replace")
    try:
        return {"status": r.status, "body": json.loads(text)}
    except json.JSONDecodeError:
        return {"status": r.status, "body": text[:500]}


def _error_of(r: Response) -> str:
    return f"HTTP {r.status}: {r.body[:300].decode('utf-8', 'replace')}"


def _result(r: Response, pcm: bytes, rate: int | None, streamed: bool, first: float | None) -> dict:
    return {"first_audio_s": round(first if (streamed and first is not None) else r.total_s, 4),
            "total_s": round(r.total_s, 4), "pcm": pcm, "rate": rate, "streamed": streamed,
            "http_status": r.status, "error": None}


def _first_audio_after_header(r: Response, header_len: int) -> float | None:
    """When the first byte past a WAV header (or other preamble) arrived."""
    seen = 0
    for t, c in r.chunks:
        seen += len(c)
        if seen > header_len:
            return t - r.t0
    return None


# -- the reference voice ------------------------------------------------------------------------

class Reference:
    """The shared reference voice (preregistration.md § Voice): a WAV file and its transcript.

    `server_path` is where the same WAV sits on a server that reads references by
    path (drama's server, which runs elsewhere and is read-only to the bake-off)."""

    def __init__(self, wav: Path, transcript: str, server_path: str | None = None):
        self.wav, self.transcript, self.server_path = Path(wav), transcript, server_path

    def b64(self) -> str:
        return base64.b64encode(self.wav.read_bytes()).decode()

    def data_url(self) -> str:
        return "data:audio/wav;base64," + self.b64()


# -- adapters -----------------------------------------------------------------------------------

class Adapter:
    """One candidate's client. `generation` is pins.json's `generation` entry for it."""

    name = ""
    health_path = "/health"
    streaming = False
    seeded = False
    needs_reference = False

    def __init__(self, base_url: str, generation: dict | None = None, reference: Reference | None = None,
                 timeout: float = TIMEOUT):
        self.base_url, self.gen, self.ref, self.timeout = base_url, generation or {}, reference, timeout
        if self.needs_reference and reference is None:
            raise ValueError(f"{self.name} clones the reference voice: give --reference and its transcript")

    def health(self) -> dict:
        try:
            return get_json(self.base_url, self.health_path)
        except OSError as e:
            return {"status": None, "error": f"{type(e).__name__}: {e}"}

    def request_body(self, text: str, seed: int | None) -> dict:
        raise NotImplementedError

    def synth(self, text: str, seed: int | None) -> dict:
        raise NotImplementedError

    def _post(self, path: str, body: dict) -> Response:
        r = request(self.base_url, "POST", path, body, self.timeout)
        if r.status != 200:
            raise SynthError(_error_of(r))
        return r


class Zonos(Adapter):
    """ZONOS3-Mini through Zyphra's own server: POST /v2/generate, streamed float32 PCM at 44.1 kHz
    (docs/api.md of github.com/Zyphra/ZONOS3-Mini at the commit pins.json names)."""

    name, health_path, streaming, seeded, needs_reference = "zonos", "/v2/health", True, True, True

    def request_body(self, text, seed):
        return {"text": text, **self.gen.get("request", {}), "seed": seed, "speaker_audio_base64": self.ref.b64()}

    def synth(self, text, seed):
        r = self._post("/v2/generate", self.request_body(text, seed))
        fmt = r.headers.get("x-audio-format", "float32")
        if fmt != "float32":
            raise SynthError(f"zonos sent X-Audio-Format {fmt!r}, expected float32")
        return _result(r, float32_to_pcm16(r.body), rate_from_headers(r.headers, 44100), True, r.first_chunk_s())


class Higgs(Adapter):
    """Higgs TTS 3 through SGLang-Omni: POST /v1/audio/speech with `stream` and `response_format: pcm`.

    The SGLang-Omni cookbook streams raw PCM16 with the rate in a header; the
    model card at the pinned revision describes Server-Sent Events carrying
    base64 WAV chunks. Both are read, by Content-Type, so the client follows
    whichever the pinned server sends."""

    name, streaming, seeded, needs_reference = "higgs", True, True, True

    def request_body(self, text, seed):
        return {"input": text, **self.gen.get("request", {}), "seed": seed,
                "references": [{"audio_path": self.ref.data_url(), "text": self.ref.transcript}]}

    def synth(self, text, seed):
        r = self._post("/v1/audio/speech", self.request_body(text, seed))
        if r.headers.get("content-type", "").startswith("text/event-stream"):
            return self._sse(r)
        return _result(r, r.body, rate_from_headers(r.headers, 24000), True, r.first_chunk_s())

    def _sse(self, r: Response) -> dict:
        pcm, rate, first, buf = [], None, None, b""
        for t, c in r.chunks:
            buf += c
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                line = line.strip()
                if not line.startswith(b"data: ") or line == b"data: [DONE]":
                    continue
                ev = json.loads(line[6:])
                data = (ev.get("audio") or {}).get("data")
                if not data:
                    continue
                raw = base64.b64decode(data)
                if raw[:4] == b"RIFF":
                    part, rate = parse_wav(raw)
                else:
                    part, rate = raw, rate or rate_from_headers(r.headers, 24000)
                if part and first is None:
                    first = t - r.t0
                pcm.append(part)
        return _result(r, b"".join(pcm), rate, True, first)


class WavServer(Adapter):
    """A server that returns the whole synthesis as one WAV (not streaming)."""

    path = "/synthesize"

    def synth(self, text, seed):
        r = self._post(self.path, self.request_body(text, seed))
        if len(r.body) <= EMPTY_WAV_BYTES:
            return _result(r, b"", None, False, None)
        pcm, rate = parse_wav(r.body)
        return _result(r, pcm, rate, False, None)


class OmniBg(WavServer):
    """OmniVoice-BG through servers/omni-bg (this bake-off's own wrapper): POST /synthesize {text, seed}.
    The server holds the reference clip and transcript it was started with."""

    name, seeded = "omni-bg", True

    def request_body(self, text, seed):
        return {"text": text, "seed": seed}


class Supertonic(WavServer):
    """Supertonic 3 through servers/supertonic (this bake-off's own wrapper): POST /synthesize {text, seed}."""

    name, seeded = "supertonic", True

    def request_body(self, text, seed):
        return {"text": text, "seed": seed}


class BgTts(WavServer):
    """BgTTS-38M-V2 through servers/bgtts (the 2026-11-26 test's tts.BgTts behind HTTP, cloning the
    Daria reference it was started with): POST /synthesize {text, seed}."""

    name, seeded = "bgtts", True

    def request_body(self, text, seed):
        return {"text": text, "seed": seed}


class Piper(WavServer):
    """Piper dimitar through the call demo's Bulgarian TTS service (../bg-tts/server.py), unchanged:
    POST /v1/audio/speech (it takes no seed)."""

    name, path = "piper", "/v1/audio/speech"

    def request_body(self, text, seed):
        return {"model": "piper-bg", "voice": "dimitar", "input": text, "response_format": "wav"}


class Drama(WavServer):
    """Drama 3 (int4) through the operator's SGLang-Omni server (preregistration.md § Drama 3):
    POST /v1/audio/speech, the whole WAV, no seed, the Daria reference by its path on that server."""

    name, needs_reference, path = "drama", True, "/v1/audio/speech"

    def __init__(self, *a, **kw):
        super().__init__(*a, **kw)
        if not self.ref.server_path:
            raise ValueError("drama reads the reference by its path on the server: give --reference-server-path")

    def request_body(self, text, seed):
        return {"input": text, **self.gen.get("request", {}),
                "references": [{"audio_path": self.ref.server_path, "text": self.ref.transcript}]}


ADAPTERS = {a.name: a for a in (Zonos, Higgs, OmniBg, Supertonic, BgTts, Piper, Drama)}


def make(candidate: str, base_url: str, pins: dict, reference: Reference | None = None,
         timeout: float = TIMEOUT) -> Adapter:
    """The adapter for one candidate, with its generation settings from pins.json."""
    return ADAPTERS[candidate](base_url, pins["candidates"][candidate].get("generation"), reference, timeout)
