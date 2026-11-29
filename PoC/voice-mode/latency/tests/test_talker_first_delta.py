# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talker's first audio delta carries at least `first_chunk_secs` of
audio after the leading-silence trim (../../talker/onset.py,
FirstDeltaBuffer; ../../talker/server.py; ../../talker/minicpm.py,
ChunkSchedule). The operator's decision of 2026-11-26 (the stall bar, (a)):
keep zero stalls, and make the first delta carry at least 0.5 s of sound.
Before this, the trim cut MiniCPM-o's 0.56 s first chunk to 0.32-0.36 s, and
the second chunk had about 0.34 s to arrive
(../results/2026-11-26-gpu2-talker-cpushares-ab.md).

What is checked:
- FirstDeltaBuffer: holds the first audio until it is long enough, sends it
  whole and every later chunk at once, sends a short reply whole at its
  end, reports what is missing, and passes everything when disabled;
- ChunkSchedule: the first chunk keeps its size, the chunk after a short
  first delta is a top-up sized to what is missing (between
  MIN_TOPUP_CHUNK and the later size), every chunk's size is fixed the
  first time it is asked for, and without a hint it is the plain
  first/later schedule;
- through the real server, the real MiniCpmTalker.generate and the real
  chunked_generate patch, on real MiniCPM-o audio: the first delta holds at
  least first_chunk_secs (0.56 s) and so at least 0.5 s, from just before
  the reply's first sound; the first chunk is still 14 tokens and the
  second a top-up of the missing tokens only; no sample is lost or
  repeated; the first delta is on the wire before the chunk after the
  top-up is made; `first_delta_audio` reports it, and GET /health reports
  the effective minimum and where it came from;
- a backend that cannot size its chunks (no `first_delta_missing`
  parameter, as lfm_mlx.py) is passed nothing extra, keeps sending each
  chunk as it comes by default, and with --first-delta-min set gets the
  same minimum by accumulation in the server alone.

Negative controls, each on the same fixture as the check it controls:
- --first-delta-min 0 (the talker before this change): the first delta is
  the trimmed first chunk alone, shorter than 0.5 s, so the main check
  discriminates;
- a ChunkSchedule that does not fix a chunk's size once asked (the size
  read again after the server consumed the chunk) skips speech tokens: the
  sample-continuity check catches it.

Fixtures (tests/fixtures/, as in test_talker_trim.py): minicpm-sure.wav
(the first 0.5 s of a real MiniCPM-o 4.5 reply on gpu-server-002, its
leading silence included) followed by the four `say` words, repeated: the
"reply" a fake vocoder cuts into chunks.

Doubles, and why each is justified:
- `FakeModel` stands in for MiniCPM-o 4.5 at the remote code's
  streaming_generate (the model needs a 24 GB CUDA GPU). It is defined in a
  real file under tmp_path, whose streaming_generate has the token2wav loop
  of modeling_minicpmo.py at MODEL_REVISION (lines 2358-2395: a 3-token
  silence prefix, pre_lookahead 3, the three CHUNK_SIZE lines that
  chunked_generate edits, the flush of the rest), so the real
  chunked_generate hashes and recompiles real source. Its "TTS" hands over
  one token at a time (TALKER_TTS_CHUNK 1) and its "vocoder" maps token i
  to the fixture's samples [960 i, 960 (i + 1)) (24 kHz, 25 tokens/s), so a
  token skipped or vocoded twice shows in the audio. The real vocoder's
  output per chunk is the same length (14 tokens: 0.56 s,
  first_chunk_secs). Its third vocoder call waits until the test has the
  first delta (or times out and fails): that hold-point shows the first
  delta was not held back past the top-up.
- `FakeModelTalker` is the real MiniCpmTalker with the model's state calls
  (reset, add_text, save/load_state, release, memory) as no-ops, as in
  test_talker_decoding.py: they call the model directly and are not under
  test here.
- `torch`: a minimal stand-in while minicpm.py is imported when torch is not
  installed, exactly as test_talker_decoding.py does (inference_mode as a
  no-op context, is_tensor False: the fake yields numpy arrays).
- `PlainBackend` (no first_delta_missing, no first_chunk_secs): a backend
  like lfm_mlx.py; its generate() takes only `cancelled`, so a server that
  passed it anything extra would fail.
- Nothing else is a double: the WebSocket, the server's event handling, its
  model thread, the trimmer and GET /health run for real on 127.0.0.1.
"""

import argparse
import asyncio
import base64
import contextlib
import hashlib
import importlib.util
import json
import math
import sys
import threading
import types
import urllib.request
from pathlib import Path

import numpy as np
import pytest
import soundfile as sf
import websockets

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent.parent
sys.path.insert(0, str(VOICE / "talker"))
sys.path.insert(0, str(HERE))

if importlib.util.find_spec("torch") is None:  # see the header
    import scipy.signal  # noqa: F401  (scipy inspects a module named torch; import it first)

    _torch = types.ModuleType("torch")
    _torch.inference_mode = contextlib.nullcontext
    _torch.is_tensor = lambda x: False
    sys.modules["torch"] = _torch
    try:
        import minicpm
    finally:
        del sys.modules["torch"]
else:
    import minicpm
import server as talker_server  # noqa: E402
from onset import FirstDeltaBuffer, LeadingSilenceTrimmer, TrimSettings  # noqa: E402
from testlog import testlog  # noqa: E402,F401 - the per-test log file (autouse fixture)

SR = talker_server.SAMPLE_RATE
SPT = SR // minicpm.TOKENS_PER_SEC  # samples per speech token: 960
FIXTURES = HERE / "fixtures"
FIRST, LATER = minicpm.DEFAULT_FIRST_CHUNK, minicpm.DEFAULT_WAV_CHUNK
FIRST_SECS = FIRST / minicpm.TOKENS_PER_SEC  # 0.56
N_TOKENS = 75  # a 3 s reply


def load(name: str) -> np.ndarray:
    a, sr = sf.read(str(FIXTURES / name), dtype="float32")
    assert sr == SR and a.ndim == 1 and len(a), name
    return a


def reply_wave() -> np.ndarray:
    """A real MiniCPM-o reply start (its leading silence and first sound),
    then `say` speech: N_TOKENS tokens' worth."""
    words = np.concatenate([load(f"say-{w}.wav") for w in ("sure", "hello", "fine", "thanks")])
    head = load("minicpm-sure.wav")
    tail = np.resize(words, N_TOKENS * SPT - len(head)).astype(np.float32)
    return np.concatenate([head, tail])


def pcm16(a: np.ndarray) -> np.ndarray:
    return (np.clip(a, -1.0, 1.0) * 32767).astype("<i2")


# --------------------------------------------------------------------------
# FirstDeltaBuffer
# --------------------------------------------------------------------------


def test_the_buffer_holds_the_first_audio_until_it_is_long_enough(testlog):
    b = FirstDeltaBuffer(0.5, SR)
    a, c = np.full(int(0.3 * SR), 0.1, np.float32), np.full(int(0.3 * SR), 0.2, np.float32)
    assert b.missing_secs == pytest.approx(0.5)
    assert len(b.feed(a)) == 0 and b.missing_secs == pytest.approx(0.2)
    out = b.feed(c)
    np.testing.assert_array_equal(out, np.concatenate([a, c]))
    assert b.released and b.missing_secs == 0 and b.first_delta_samples == len(a) + len(c) and b.chunks == 2
    np.testing.assert_array_equal(b.feed(a), a)  # later chunks pass at once
    assert len(b.finish()) == 0


def test_an_empty_chunk_does_not_count_and_a_long_first_chunk_passes_at_once(testlog):
    b = FirstDeltaBuffer(0.5, SR)
    assert len(b.feed(np.zeros(0, np.float32))) == 0 and b.chunks == 0
    a = np.full(SR, 0.1, np.float32)
    np.testing.assert_array_equal(b.feed(a), a)
    assert b.first_delta_samples == SR and b.chunks == 1


def test_a_reply_shorter_than_the_minimum_is_sent_whole_at_its_end(testlog):
    b = FirstDeltaBuffer(0.5, SR)
    a = np.full(int(0.2 * SR), 0.1, np.float32)
    assert len(b.feed(a)) == 0
    np.testing.assert_array_equal(b.finish(), a)
    assert b.first_delta_samples == len(a)
    silent = FirstDeltaBuffer(0.5, SR)
    assert len(silent.finish()) == 0 and silent.first_delta_samples is None


def test_a_disabled_buffer_passes_everything(testlog):
    b = FirstDeltaBuffer(0.0, SR)
    a = np.full(100, 0.1, np.float32)
    np.testing.assert_array_equal(b.feed(a), a)
    assert b.missing_secs == 0 and b.first_delta_samples is None
    with pytest.raises(ValueError):
        FirstDeltaBuffer(-0.1, SR)


# --------------------------------------------------------------------------
# ChunkSchedule
# --------------------------------------------------------------------------


def test_the_schedule_tops_up_only_what_is_missing(testlog):
    s = minicpm.ChunkSchedule(FIRST, LATER)
    need = {"secs": 0.22}
    s.begin(lambda: need["secs"])
    assert s.size(0) == FIRST  # the first chunk is never changed
    assert s.size(1) == 6  # ceil(0.22 s x 25 tokens/s)
    need["secs"] = 0.0
    assert s.size(1) == 6, "a chunk's size changed after it was first asked for"
    assert s.size(2) == LATER
    # Clamped: a tiny deficit still makes MIN_TOPUP_CHUNK tokens, a large one at most LATER.
    for secs, expected in ((0.01, minicpm.MIN_TOPUP_CHUNK), (0.2, 5), (0.2001, 6), (0.9, LATER)):
        s.begin(lambda secs=secs: secs)
        assert s.size(0) == FIRST and s.size(1) == expected, (secs, s.size(1))
    s.begin(None)  # no first-delta buffer: the plain schedule
    assert [s.size(i) for i in range(4)] == [FIRST, LATER, LATER, LATER]
    with pytest.raises(ValueError):
        minicpm.ChunkSchedule(0, LATER)


# --------------------------------------------------------------------------
# the server, MiniCpmTalker.generate and chunked_generate, on real audio
# --------------------------------------------------------------------------

FAKE_MODELING = '''
import threading

import numpy as np


class FakeModel:
    """See test_talker_first_delta.py's header."""

    def __init__(self, wave, n_tokens, spt):
        self.wave, self.n_tokens, self.spt = wave, n_tokens, spt
        self.vocoded = []  # the speech-token indices of each vocoder call (lookahead excluded)
        self.release_third = threading.Event()
        self.timed_out = False

    def vocode(self, tokens, last_chunk):
        n = len(tokens) if last_chunk else len(tokens) - 3
        self.vocoded.append(list(tokens[:n]))
        if len(self.vocoded) == 3 and not self.release_third.wait(10):
            self.timed_out = True
        return np.concatenate([self.wave[t * self.spt:(t + 1) * self.spt] for t in tokens[:n]])

    def streaming_generate(self, **kwargs):
        self.kwargs = kwargs
        buffer = [0, 1, 2]  # the model's 3 silence tokens (4218): here the first 3 of the reply
        pre_lookahead = 3
        CHUNK_SIZE = 25
        chunk_idx = 0
        for token in range(3, self.n_tokens):
            buffer += [token]
            if len(buffer) >= CHUNK_SIZE + pre_lookahead:
                waveform_chunk = self.vocode(
                    buffer[: CHUNK_SIZE + pre_lookahead],
                    False,
                )
                yield waveform_chunk, ("Sure, let me check. " if chunk_idx == 0 else "")
                buffer = buffer[CHUNK_SIZE:]
                chunk_idx += 1
        if len(buffer) > 0:
            yield self.vocode(buffer, True), ""
'''


def fake_model(tmp_path, wave):
    path = tmp_path / "fake_modeling_minicpmo.py"
    path.write_text(FAKE_MODELING)
    spec = importlib.util.spec_from_file_location("fake_modeling_minicpmo", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.FakeModel(wave, N_TOKENS, SPT), hashlib.sha256(path.read_bytes()).hexdigest()


class FakeModelTalker(minicpm.MiniCpmTalker):
    """MiniCpmTalker on FakeModel, through the real chunked_generate (see the header)."""

    def __init__(self, model, sha, schedule=None):  # noqa: D107 - the real one loads the model
        self.flow_steps, self.tts_chunk = minicpm.DEFAULT_FLOW_STEPS, minicpm.DEFAULT_TTS_CHUNK
        self.first_chunk, self.wav_chunk = FIRST, LATER
        self.max_new_tokens = 384
        self.profile = None
        self.session_id = "sess"
        self.user_turn_open = False
        self._cancelled = lambda: False
        self.model = model
        self.schedule = schedule or minicpm.ChunkSchedule(FIRST, LATER)
        self._streaming_generate = minicpm.chunked_generate(model, FIRST, LATER, expected_sha256=sha,
                                                            schedule=self.schedule)

    def reset(self, instructions):
        return 0

    def add_text(self, role, text):
        return 0

    def save_state(self):
        return None

    def load_state(self, state):
        pass

    def release(self):
        pass

    def memory(self):
        return None


class UnfrozenSchedule(minicpm.ChunkSchedule):
    """Negative control: a chunk's size is read again on every call."""

    def size(self, idx, _model_size=None):
        return self._size(idx)


class PlainBackend:
    """A backend that cannot size its chunks (see the header)."""

    name = "plain"

    def __init__(self, chunks):
        self.chunks = chunks

    def reset(self, instructions):
        return 0

    def generate(self, cancelled):
        yield "text", "Sure."
        for c in self.chunks:
            yield "audio", c


@contextlib.asynccontextmanager
async def serve(monkeypatch, backend, **opts):
    """The real talker server on 127.0.0.1 with `backend`; yields its Realtime URL."""
    monkeypatch.setattr(talker_server, "load_backend", lambda args: backend)
    t = talker_server.Talker(argparse.Namespace(**opts))
    async with talker_server.talker_server(t, "127.0.0.1", 0, "commit") as srv:
        yield f"ws://127.0.0.1:{srv.sockets[0].getsockname()[1]}/v1/realtime"


def _get_health(url: str) -> dict:
    port = url.split(":")[2].split("/")[0]
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=5) as r:
        return json.loads(r.read())


async def one_reply(url, on_first=None) -> tuple[list[np.ndarray], list[dict], dict]:
    """Ask for a reply; returns (every audio delta's samples, every event, /health before it)."""
    deltas, events = [], []
    h = await asyncio.to_thread(_get_health, url)
    async with websockets.connect(url) as ws:
        await ws.send(json.dumps({"type": "response.create"}))
        async for raw in ws:
            ev = json.loads(raw)
            events.append(ev)
            if ev["type"] == "response.audio.delta":
                deltas.append(np.frombuffer(base64.b64decode(ev["delta"]), dtype="<i2"))
                if len(deltas) == 1 and on_first:
                    on_first()
            if ev["type"] == "response.done":
                break
    return deltas, events, h


def trimmed_start(wave: np.ndarray) -> int:
    """Where the default trim makes this reply start (an independent run of
    the trimmer over the first chunk, as the server feeds it)."""
    t = LeadingSilenceTrimmer(TrimSettings(), SR)
    t.feed(wave[: FIRST * SPT])
    assert t.started, "the fixture's first chunk has no sound"
    return t.dropped


async def run_fake(monkeypatch, tmp_path, schedule=None, **opts):
    wave = reply_wave()
    model, sha = fake_model(tmp_path, wave)
    backend = FakeModelTalker(model, sha, schedule)
    async with serve(monkeypatch, backend, **opts) as url:
        deltas, events, h = await asyncio.wait_for(one_reply(url, model.release_third.set), 30)
    model.release_third.set()
    return wave, model, deltas, events, h


async def test_the_first_delta_holds_first_chunk_secs_after_the_trim(monkeypatch, tmp_path, testlog):
    wave, model, deltas, events, h = await run_fake(monkeypatch, tmp_path)
    sizes = [len(v) for v in model.vocoded]
    start = trimmed_start(wave)
    kept = FIRST * SPT - start  # what the trim left of the first chunk
    topup = max(minicpm.MIN_TOPUP_CHUNK, math.ceil((FIRST * SPT - kept) / SPT))
    testlog("vocoder chunks", sizes, "trimmed", start / SR, "first chunk after the trim", kept / SR,
            "first delta", len(deltas[0]) / SR)
    assert events[-1]["response"]["status"] == "completed"
    # The premise: the trim leaves the first chunk short of 0.5 s (0.32-0.36 s live).
    assert kept < 0.5 * SR
    # The first chunk is still 14 tokens; the second makes up the missing tokens only.
    assert sizes[0] == FIRST and sizes[1] == topup < LATER and set(sizes[2:-1]) == {LATER}, sizes
    assert sum(sizes) == N_TOKENS and model.vocoded[0][0] == 0 and model.vocoded[-1][-1] == N_TOKENS - 1
    # The first delta: at least first_chunk_secs, so at least 0.5 s, and it is the two chunks.
    assert len(deltas[0]) >= FIRST_SECS * SR - 1 and len(deltas[0]) >= 0.5 * SR
    assert len(deltas[0]) == (FIRST + topup) * SPT - start
    # Every sample from just before the first sound to the end, once, in order.
    np.testing.assert_array_equal(np.concatenate(deltas), pcm16(wave[start:]))
    # It went out before the chunk after the top-up was made.
    assert not model.timed_out, "the first delta waited for a later chunk"
    fd = [e for e in events if e.get("stage") == "first_delta_audio"]
    assert len(fd) == 1 and fd[0]["secs"] == pytest.approx(len(deltas[0]) / SR, abs=1e-4)
    assert fd[0]["min_secs"] == pytest.approx(FIRST_SECS) and fd[0]["chunks"] == 2
    assert h["settings"]["first_delta_min_secs"] == pytest.approx(FIRST_SECS)
    assert h["settings"]["first_delta_min_source"] == "first_chunk_secs"
    assert h["settings"]["min_topup_chunk"] == minicpm.MIN_TOPUP_CHUNK
    # The model is called exactly as before (the hint never reaches streaming_generate).
    assert "first_delta_missing" not in model.kwargs


async def test_without_the_buffer_the_first_delta_is_the_short_trimmed_chunk(monkeypatch, tmp_path, testlog):
    """Negative control: --first-delta-min 0, the talker before this change."""
    wave, model, deltas, events, h = await run_fake(monkeypatch, tmp_path, first_delta_min=0.0)
    sizes = [len(v) for v in model.vocoded]
    testlog("vocoder chunks", sizes, "first delta", len(deltas[0]) / SR)
    start = trimmed_start(wave)
    assert sizes[0] == FIRST and sizes[1] == LATER
    assert len(deltas[0]) == FIRST * SPT - start < 0.5 * SR
    np.testing.assert_array_equal(np.concatenate(deltas), pcm16(wave[start:]))
    assert not [e for e in events if e.get("stage") == "first_delta_audio"]
    assert h["settings"]["first_delta_min_secs"] == 0 and h["settings"]["first_delta_min_source"] == "option"


async def test_a_schedule_that_resizes_a_chunk_after_it_was_yielded_loses_speech(monkeypatch, tmp_path, testlog):
    """Negative control for the continuity check: without fixing each chunk's
    size, the advance after the top-up uses the later size and skips tokens."""
    wave, model, deltas, _, _ = await run_fake(monkeypatch, tmp_path, schedule=UnfrozenSchedule(FIRST, LATER))
    got = np.concatenate(deltas)
    testlog("received", len(got) / SR, "expected", (len(wave) - trimmed_start(wave)) / SR)
    vocoded = [t for chunk in model.vocoded for t in chunk]
    assert vocoded != list(range(N_TOKENS))
    assert len(got) != len(wave) - trimmed_start(wave) or not np.array_equal(got, pcm16(wave[trimmed_start(wave):]))


async def test_a_backend_that_cannot_size_its_chunks_is_passed_nothing_and_sends_as_before(monkeypatch, testlog):
    chunk = np.full(int(0.3 * SR), 0.2, np.float32)  # loud from its first sample: nothing is trimmed but lookback
    async with serve(monkeypatch, PlainBackend([chunk, chunk, chunk])) as url:
        deltas, events, h = await asyncio.wait_for(one_reply(url), 20)
    assert h["settings"]["first_delta_min_secs"] == 0 and h["settings"]["first_delta_min_source"] == "off"
    assert [len(d) for d in deltas] == [len(chunk)] * 3
    assert events[-1]["response"]["status"] == "completed"


async def test_with_the_option_the_server_alone_accumulates_the_first_delta(monkeypatch, testlog):
    chunk = np.full(int(0.3 * SR), 0.2, np.float32)
    async with serve(monkeypatch, PlainBackend([chunk, chunk, chunk]), first_delta_min=0.5) as url:
        deltas, events, h = await asyncio.wait_for(one_reply(url), 20)
    testlog("deltas", [len(d) / SR for d in deltas])
    assert h["settings"]["first_delta_min_secs"] == 0.5 and h["settings"]["first_delta_min_source"] == "option"
    assert [len(d) for d in deltas] == [2 * len(chunk), len(chunk)]
    fd = [e for e in events if e.get("stage") == "first_delta_audio"]
    assert len(fd) == 1 and fd[0]["chunks"] == 2


def test_a_negative_minimum_is_refused(testlog):
    with pytest.raises(ValueError):
        talker_server.first_delta_min(argparse.Namespace(first_delta_min=-1.0), {})
    assert talker_server.first_delta_min(argparse.Namespace(), {"first_chunk_secs": 0.56}) == (0.56, "first_chunk_secs")
    assert talker_server.first_delta_min(argparse.Namespace(), {}) == (0.0, "off")
