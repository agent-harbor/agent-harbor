# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talker's leading-silence trim (../../talker/onset.py, used by
../../talker/server.py): MiniCPM-o's replies start with about 0.3 s of
silence (160 ms of digital zeros from its vocoder, then three silence
tokens' noise floor), and the talker now sends a reply from just before its
first sound.

What is checked, on real audio:
- the leading silence of real MiniCPM-o replies is trimmed, only silence is
  dropped, and what is kept is the reply unchanged;
- soft onsets survive: the "h" of "hello", the fricatives of "sure", "fine"
  and "thanks" (macOS `say`) spliced after a real MiniCPM silence prefix,
  so the true onset is known to the sample. With a careless detector
  (threshold 300, no lookback) the same fixtures are clipped, so the check
  discriminates;
- an all-silent chunk is held, not sent, keeping only the lookback padding;
  an all-silent reply sends nothing; a too-quiet reply loses at most
  `max_trim`;
- the trim never delays the first audio beyond the chunk that contains the
  first sound, wherever in the chunk the sound starts (including a last,
  partial frame), and through the real server: the first audio delta is on
  the wire while the model is still producing the next chunk.

Fixtures (tests/fixtures/, 24 kHz PCM16 mono, about 100 KB in all):
- minicpm-sure.wav, minicpm-hello.wav: the first 0.5 s of two replies of
  MiniCPM-o 4.5 on gpu-server-002 (latency/first_audio.py, 2026-11-02),
  "Sure, let me check." and "Hello everyone! How's it going today?";
- say-hello.wav, say-sure.wav, say-fine.wav, say-thanks.wav: the first 0.3 s
  of `say -v Samantha -o … --data-format=LEI16@24000 <word>` (nothing played
  aloud). `say` output starts with sound at its first sample.

Doubles, and why each is justified:
- `ScriptedModel` stands in for MiniCPM-o in the server test (the model needs
  a 24 GB CUDA GPU). It yields what MiniCPM's generator yields (text, then
  float32 audio chunks), here made from the real fixtures, and holds its
  third chunk until the test has received the first audio delta: that
  hold-point is how the test shows the first delta was not held back until
  a later chunk. The WebSocket, the server's event handling, its model
  thread and the trimmer are all real; the server exposes no test seam.
"""

import argparse
import asyncio
import base64
import contextlib
import json
import sys
import threading
from pathlib import Path

import numpy as np
import pytest
import soundfile as sf
import websockets

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent.parent
sys.path.insert(0, str(VOICE / "talker"))

import server as talker_server  # noqa: E402
from onset import FULL_SCALE, LeadingSilenceTrimmer, TrimSettings  # noqa: E402

SR = talker_server.SAMPLE_RATE
FIXTURES = HERE / "fixtures"
DEFAULT = TrimSettings()
CARELESS = TrimSettings(rms=300, lookback=0)  # the conductor's audible threshold, no padding
SAY_WORDS = ["hello", "sure", "fine", "thanks"]


def load(name: str) -> np.ndarray:
    a, sr = sf.read(str(FIXTURES / name), dtype="float32")
    assert sr == SR and a.ndim == 1 and len(a), name
    return a


def frame_rms(a: np.ndarray, window: int = SR // 100) -> np.ndarray:
    n = len(a) // window
    return np.sqrt((a[: n * window].astype(np.float64).reshape(n, window) ** 2).mean(axis=1)) * FULL_SCALE


def silence_prefix() -> np.ndarray:
    """The real leading silence of a MiniCPM reply: the first 0.24 s of
    minicpm-sure.wav (its 160 ms of zeros and the silence tokens' noise
    floor; in the 30 replies measured every onset was at 0.263 s or later)."""
    p = load("minicpm-sure.wav")[: int(0.24 * SR)]
    t = LeadingSilenceTrimmer(DEFAULT, SR)
    assert len(t.feed(p)) == 0 and t.onset_at is None, "the fixture's prefix is not silence"
    return p


def trim_all(audio: np.ndarray, settings: TrimSettings, chunk: int) -> tuple[np.ndarray, LeadingSilenceTrimmer]:
    t = LeadingSilenceTrimmer(settings, SR)
    out = [t.feed(audio[i:i + chunk]) for i in range(0, len(audio), chunk)]
    out.append(t.finish())
    return np.concatenate(out), t


# --------------------------------------------------------------------------
# the trimmer on real audio
# --------------------------------------------------------------------------


@pytest.mark.parametrize("name", ["minicpm-sure.wav", "minicpm-hello.wav"])
@pytest.mark.parametrize("chunk", [SR, SR // 10, 997])
def test_the_leading_silence_of_a_minicpm_reply_is_trimmed(name, chunk):
    a = load(name)
    window = SR // 100
    first_loud = int(np.nonzero(frame_rms(a) >= DEFAULT.rms)[0][0]) * window  # on a fixed 10 ms grid
    out, t = trim_all(a, DEFAULT, chunk)
    # The onset is found at that frame or less than a window before it (the
    # detector's windows move in 2.5 ms steps), however the reply is chunked.
    assert first_loud - window < t.onset_at <= first_loud, (t.onset_at, first_loud)
    # Most of the ~0.27 s of silence goes, and what is dropped is silence only:
    assert t.trimmed_secs >= 0.2, t.trimmed_secs
    assert t.dropped == t.onset_at - t.lookback
    assert frame_rms(a[: t.dropped]).max() < DEFAULT.rms
    # what is sent is the reply itself, from `lookback` before its first sound, unchanged
    np.testing.assert_array_equal(out, a[t.dropped:])


@pytest.mark.parametrize("word", SAY_WORDS)
@pytest.mark.parametrize("split", ["one chunk", "chunk boundary at the onset"])
def test_a_soft_onset_is_kept(word, split):
    prefix, sound = silence_prefix(), load(f"say-{word}.wav")
    onset = len(prefix)  # the word's first sample, exactly
    assert frame_rms(prefix).max() < DEFAULT.rms  # the prefix is below the threshold: silence
    audio = np.concatenate([prefix, sound])
    t = LeadingSilenceTrimmer(DEFAULT, SR)
    if split == "one chunk":
        out = t.feed(audio)
    else:
        assert not len(t.feed(prefix))
        out = t.feed(sound)
    # Nothing of the word is lost, and some of the silence before it is kept as padding.
    assert t.dropped <= onset - int(0.03 * SR), (word, t.dropped, onset)
    np.testing.assert_array_equal(out[onset - t.dropped:], sound)


@pytest.mark.parametrize("word", SAY_WORDS)
def test_a_careless_onset_detector_clips_the_same_soft_onsets(word):
    """Negative control for test_a_soft_onset_is_kept: the conductor's
    audible threshold without lookback cuts into each word."""
    prefix, sound = silence_prefix(), load(f"say-{word}.wav")
    t = LeadingSilenceTrimmer(CARELESS, SR)
    t.feed(np.concatenate([prefix, sound]))
    assert t.dropped > len(prefix), (word, t.dropped - len(prefix))


# --------------------------------------------------------------------------
# silent chunks and silent replies
# --------------------------------------------------------------------------


def silent_second() -> np.ndarray:
    """1 s of the real leading silence (zeros and noise floor), repeated."""
    p = silence_prefix()
    return np.resize(p, SR).astype(np.float32)


def test_an_all_silent_chunk_is_held_not_sent():
    t = LeadingSilenceTrimmer(DEFAULT, SR)
    silent = silent_second()
    assert len(t.feed(silent)) == 0
    assert len(t.held) == t.lookback and t.dropped == SR - t.lookback
    # The sound starts right at the next chunk (say-sure.wav is loud from its first
    # 10 ms frame): the whole held tail is the padding before it.
    sound = load("say-sure.wav")
    out = t.feed(sound)
    np.testing.assert_array_equal(out, np.concatenate([silent[-t.lookback:], sound]))
    assert t.trimmed_secs == pytest.approx((SR - t.lookback) / SR)
    # Later chunks pass through untouched, silent or not.
    np.testing.assert_array_equal(t.feed(silent), silent)


def test_an_all_silent_reply_sends_nothing():
    t = LeadingSilenceTrimmer(DEFAULT, SR)
    silent = np.resize(silence_prefix(), SR // 2).astype(np.float32)  # 1.5 s < max_trim
    assert all(len(t.feed(silent)) == 0 for _ in range(3))
    assert len(t.finish()) == 0
    assert t.dropped == 3 * len(silent) and not t.started and t.onset_at is None


def test_a_reply_too_quiet_to_trigger_loses_at_most_max_trim():
    settings = TrimSettings(max_trim=1.5)
    silent = silent_second()
    t = LeadingSilenceTrimmer(settings, SR)
    out = [t.feed(silent) for _ in range(3)]
    assert len(out[0]) == 0
    assert t.dropped == int(1.5 * SR) and t.started
    np.testing.assert_array_equal(np.concatenate(out), np.tile(silent, 3)[int(1.5 * SR):])


def test_a_disabled_trim_passes_everything():
    t = LeadingSilenceTrimmer(TrimSettings(rms=0), SR)
    silent = silent_second()
    np.testing.assert_array_equal(t.feed(silent), silent)
    assert t.dropped == 0


# --------------------------------------------------------------------------
# no delay beyond the first chunk with sound
# --------------------------------------------------------------------------


# Where the first sound starts in its chunk, and what it is. From 7.5 ms into
# "sure", the word is already well above the threshold, so "last 5 ms" is 5 ms
# of sound at the very end of a chunk (the word's own first 5 ms are below
# the threshold: not sound to any detector at this threshold). "last 2.5 ms,
# soft" ends a chunk with 2.5 ms of "thanks" from 17.5 ms in (RMS 133): a full
# 10 ms window ending there averages it down to about 66, so only the
# windows that shrink at the end of a chunk find it there.
ONSETS = {
    "start": ("say-sure.wav", 0.0075, 0),
    "middle": ("say-sure.wav", 0.0075, None),
    "last 5 ms": ("say-sure.wav", 0.0075, SR // 200),
    "last 2.5 ms, soft": ("say-thanks.wav", 0.0175, SR // 400),
}


@pytest.mark.parametrize("chunk", [SR, int(0.48 * SR), 3001])
@pytest.mark.parametrize("where", list(ONSETS))
def test_the_first_chunk_with_sound_is_sent_when_it_is_fed(chunk, where):
    name, skip, before_end = ONSETS[where]
    sound = load(name)[int(skip * SR):]
    sliver = SR // 400  # 2.5 ms: the premise is that the sound starts above the threshold
    assert frame_rms(sound[:sliver], sliver)[0] >= DEFAULT.rms
    if before_end is None:
        lead = 2 * chunk + chunk // 2
    else:
        lead = 3 * chunk - before_end if before_end else 2 * chunk
    audio = np.concatenate([np.resize(silence_prefix(), lead).astype(np.float32), sound])
    t = LeadingSilenceTrimmer(DEFAULT, SR)
    pieces = [audio[i:i + chunk] for i in range(0, len(audio), chunk)]
    first_with_sound = lead // chunk
    for i, piece in enumerate(pieces):
        out = t.feed(piece)
        if i < first_with_sound:
            assert len(out) == 0, f"chunk {i} is silence and was sent"
            continue
        # The chunk that holds the onset is sent now, onset included.
        assert i == first_with_sound
        sent_from = t.dropped  # reply sample index of out[0]
        assert sent_from <= lead < sent_from + len(out), "the chunk with the first sound was held back"
        np.testing.assert_array_equal(out[lead - sent_from:], piece[lead - i * chunk:])
        break


class ScriptedModel:
    """MiniCPM's generator, scripted from the real fixtures; see the header."""

    name = "scripted"

    def __init__(self):
        self.silent = silent_second()
        self.sound = np.resize(load("say-sure.wav"), SR).astype(np.float32)  # loud from its first frame
        self.release_third = threading.Event()
        self.third_yielded = threading.Event()

    def reset(self, instructions):
        return 0

    def generate(self, cancelled):
        yield "text", "Hello"
        yield "audio", self.silent
        yield "audio", self.sound
        if not self.release_third.wait(10):
            raise AssertionError("the test never released the third chunk")
        self.third_yielded.set()
        yield "audio", self.sound


@contextlib.asynccontextmanager
async def serve(monkeypatch, model, **trim):
    """The real talker server on 127.0.0.1 with `model`; yields its Realtime URL."""
    monkeypatch.setattr(talker_server, "load_backend", lambda args: model)
    t = talker_server.Talker(argparse.Namespace(**trim))
    async with talker_server.talker_server(t, "127.0.0.1", 0, "commit") as srv:
        yield f"ws://127.0.0.1:{srv.sockets[0].getsockname()[1]}/v1/realtime"


async def first_delta_and_rest(url, model):
    """Ask for a reply; returns (the first audio delta's samples, whether the
    model had yielded its third chunk when that delta arrived, every event)."""
    events, first, third_seen = [], None, None
    async with websockets.connect(url) as ws:
        await ws.send(json.dumps({"type": "response.create"}))
        async for raw in ws:
            ev = json.loads(raw)
            events.append(ev)
            if ev["type"] == "response.audio.delta" and first is None:
                first = np.frombuffer(base64.b64decode(ev["delta"]), dtype="<i2")
                third_seen = model.third_yielded.is_set()
                model.release_third.set()
            if ev["type"] == "response.done":
                break
    model.release_third.set()
    return first, third_seen, events


async def test_the_server_sends_the_first_chunk_with_sound_at_once_from_just_before_its_onset(monkeypatch):
    model = ScriptedModel()
    async with serve(monkeypatch, model) as url:
        first, third_seen, events = await asyncio.wait_for(first_delta_and_rest(url, model), 20)
    assert first is not None and third_seen is False, "the first audio waited for a later chunk"
    lookback = int(round(DEFAULT.lookback * SR))
    expected = np.concatenate([model.silent[-lookback:], model.sound])
    np.testing.assert_array_equal(first, (np.clip(expected, -1, 1) * 32767).astype("<i2"))
    trimmed = [e for e in events if e.get("stage") == "leading_silence_trimmed"]
    assert len(trimmed) == 1 and trimmed[0]["secs"] == pytest.approx((SR - lookback) / SR, abs=1e-4)
    assert trimmed[0]["sound"] is True and trimmed[0]["onset_secs"] == pytest.approx(1.0)
    deltas = [e for e in events if e["type"] == "response.audio.delta"]
    assert sum(len(base64.b64decode(e["delta"])) // 2 for e in deltas) == lookback + 2 * SR
    assert events[-1]["response"]["status"] == "completed"


async def test_with_the_trim_disabled_the_server_sends_the_silence_too(monkeypatch):
    """Negative control: --trim-rms 0 sends the model's silent first chunk as is."""
    model = ScriptedModel()
    async with serve(monkeypatch, model, trim_rms=0.0) as url:
        first, _, events = await asyncio.wait_for(first_delta_and_rest(url, model), 20)
    np.testing.assert_array_equal(first, (np.clip(model.silent, -1, 1) * 32767).astype("<i2"))
    assert not [e for e in events if e.get("stage") == "leading_silence_trimmed"]
