# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The service's HTTP shape (Kokoro-FastAPI's, which ../../conductor/cascade.py
speaks) and the resampling to 24 kHz.

Doubles, and why: ToneEngine stands in for a voice in the HTTP tests. What is
under test is the request validation, the status codes, the headers and the
body's format, which do not depend on which voice made the audio; the real
voices are exercised by test_piper_proc.py (Piper through its own process)
and by the smoke run (README.md). The HTTP server is the real aiohttp app on
a local port. Nothing is played.
"""

import asyncio
import io
import wave

import numpy as np
import pytest
from aiohttp import ClientSession
from aiohttp.test_utils import TestServer

import resample
from server import RATE, RequestError, TtsService, parse_request


class ToneEngine:
    """24 kHz PCM16, 10 ms per character of input; `gate` holds load() until set."""

    def __init__(self, gate=None, fail=False):
        self.gate, self.fail, self.texts, self.closed = gate, fail, [], False

    async def load(self):
        if self.gate is not None:
            await self.gate.wait()
        if self.fail:
            raise RuntimeError("no model here")

    async def synthesize(self, text):
        self.texts.append(text)
        return b"\x10\x00" * (RATE // 100) * len(text)

    async def close(self):
        self.closed = True


class Harness:
    def __init__(self, **engines):
        self.engines = engines
        self.service = TtsService(engines, log=lambda *_: None)

    async def __aenter__(self):
        self.server = TestServer(self.service.app())
        await self.server.start_server()
        self.http = ClientSession()
        return self

    async def __aexit__(self, *exc):
        await self.http.close()
        await self.server.close()

    def url(self, path):
        return self.server.make_url(path)

    async def ready(self):
        async with asyncio.timeout(5):
            while (await self.http.get(self.url("/health"))).status != 200:
                await asyncio.sleep(0.01)


def body(**kw):
    return {"model": "piper-bg", "voice": "dimitar", "input": "Здравей.", "response_format": "pcm", **kw}


async def test_speech_returns_24k_pcm16_in_kokoros_shape(testlog):
    async with Harness(**{"piper-bg": ToneEngine(), "bgtts": ToneEngine()}) as h:
        await h.ready()
        # The cascaded talker's request, as cascade.py sends it (stream: true is accepted).
        r = await h.http.post(h.url("/v1/audio/speech"), json=body(stream=True))
        pcm = await r.read()
        testlog("pcm", r.status, r.headers.get("Content-Type"), len(pcm))
        assert r.status == 200 and r.headers["Content-Type"] == "audio/pcm"
        assert r.headers["X-Sample-Rate"] == "24000"
        assert len(pcm) == 2 * (RATE // 100) * len("Здравей.")
        r = await h.http.post(h.url("/v1/audio/speech"), json=body(model="bgtts", response_format="wav"))
        with wave.open(io.BytesIO(await r.read())) as w:
            assert (w.getframerate(), w.getnchannels(), w.getsampwidth()) == (24000, 1, 2)
        assert h.engines["bgtts"].texts == ["Здравей."]
        models = await (await h.http.get(h.url("/v1/models"))).json()
        assert [m["id"] for m in models["data"]] == ["piper-bg", "bgtts"]
        assert (await (await h.http.get(h.url("/v1/audio/voices"))).json()) == {"voices": ["dimitar"]}


@pytest.mark.parametrize("change, why", [
    ({"model": "kokoro"}, "model must be one of"),
    ({"voice": "af_heart"}, "voice must be"),
    ({"input": "   "}, "input must be non-empty"),
    ({"input": 5}, "input must be non-empty"),
    ({"input": "а" * 2001}, "at most 2000"),
    ({"response_format": "mp3"}, "response_format must be one of"),
    ({"speed": 1.5}, "only speed 1.0"),
    ({"speed": True}, "only speed 1.0"),
])
def test_invalid_requests_are_refused(change, why, testlog):
    with pytest.raises(RequestError, match=why):
        parse_request(body(**change))
    testlog("refused", change)


async def test_http_status_codes_for_refusals_loading_and_failures(testlog):
    gate = asyncio.Event()
    async with Harness(**{"piper-bg": ToneEngine(gate=gate), "bgtts": ToneEngine(fail=True)}) as h:
        r = await h.http.get(h.url("/health"))
        assert r.status == 503 and (await r.json())["status"] == "loading"
        r = await h.http.post(h.url("/v1/audio/speech"), json=body())
        assert r.status == 503  # still loading
        gate.set()
        async with asyncio.timeout(5):
            while (await (await h.http.get(h.url("/health"))).json())["models"]["bgtts"] == "loading":
                await asyncio.sleep(0.01)
        health = await (await h.http.get(h.url("/health"))).json()
        testlog("health", health)
        assert health["status"] == "unhealthy" and health["models"] == {"piper-bg": "ready", "bgtts": "failed"}
        assert "no model here" in health["errors"]["bgtts"]
        assert (await h.http.post(h.url("/v1/audio/speech"), json=body())).status == 200
        r = await h.http.post(h.url("/v1/audio/speech"), json=body(model="bgtts"))
        assert r.status == 503 and "no model here" in (await r.json())["detail"]
        r = await h.http.post(h.url("/v1/audio/speech"), data=b"not json", headers={"Content-Type": "application/json"})
        assert r.status == 400
        r = await h.http.post(h.url("/v1/audio/speech"), json=body(model="nope"))
        assert r.status == 400
    assert h.engines["piper-bg"].closed and h.engines["bgtts"].closed  # cleanup closes every engine


async def test_a_synthesis_failure_is_that_requests_500(testlog):
    class Broken(ToneEngine):
        async def synthesize(self, text):
            raise RuntimeError("piper exited")

    async with Harness(**{"piper-bg": Broken()}) as h:
        await h.ready()
        r = await h.http.post(h.url("/v1/audio/speech"), json=body())
        assert r.status == 500 and "RuntimeError" in (await r.json())["error"]
        assert (await h.http.get(h.url("/health"))).status == 200  # the service stays up


# -- resampling ---------------------------------------------------------------


def tone(freq, rate, secs=1.0, amp=0.5):
    t = np.arange(int(rate * secs)) / rate
    return amp * np.sin(2 * np.pi * freq * t)


def peak_hz(x, rate):
    spectrum = np.abs(np.fft.rfft(x * np.hanning(len(x))))
    return np.argmax(spectrum) * rate / len(x)


def test_piper_rate_to_24k_keeps_pitch_length_and_level(testlog):
    x = tone(1000, 22050)
    y = resample.resample_float(x, 22050, 24000)
    testlog("len", len(x), len(y), "peak", peak_hz(y, 24000))
    assert len(y) == 24000
    assert abs(peak_hz(y, 24000) - 1000) < 2
    core = slice(500, -500)  # away from the zero-padded ends
    assert abs(np.sqrt(np.mean(y[core] ** 2)) - 0.5 / np.sqrt(2)) < 0.005
    # Against the ideal 24 kHz tone, sample by sample (away from the ends): close, not just similar.
    assert np.max(np.abs(y[core] - tone(1000, 24000)[core])) < 0.01


def test_polyphase_and_direct_paths_agree():
    x = np.random.default_rng(1).standard_normal(5000)
    fast = resample.resample_float(x, 22050, 24000)
    old, resample.MAX_PHASES = resample.MAX_PHASES, 1  # no table: every weight computed directly
    resample._phase_table.cache_clear()
    try:
        direct = resample.resample_float(x, 22050, 24000)
    finally:
        resample.MAX_PHASES = old
        resample._phase_table.cache_clear()
    assert np.max(np.abs(fast - direct)) < 1e-9


def test_downsampling_removes_what_the_new_rate_cannot_carry():
    # 10 kHz is above 16 kHz's Nyquist frequency (8 kHz): it must be filtered, not aliased to 6 kHz.
    y = resample.resample_float(tone(10000, 24000), 24000, 16000)
    assert np.sqrt(np.mean(y[200:-200] ** 2)) < 0.5 / np.sqrt(2) * 0.01  # at least 40 dB down
    kept = resample.resample_float(tone(3000, 24000), 24000, 16000)
    assert abs(peak_hz(kept, 16000) - 3000) < 2


def test_pcm16_edges():
    assert resample.resample_pcm16(b"", 22050, 24000) == b""
    same = np.arange(-100, 100, dtype="<i2").tobytes()
    assert resample.resample_pcm16(same, 24000, 24000) == same
    with pytest.raises(ValueError):
        resample.resample_pcm16(b"\x00", 22050, 24000)
    loud = (np.ones(2000) * 32767).astype("<i2").tobytes()  # overshoot near a step is clipped, not wrapped
    out = np.frombuffer(resample.resample_pcm16(loud, 22050, 24000), dtype="<i2")
    assert out.max() <= 32767 and out[100:-100].min() > 30000
    assert resample.float_to_pcm16(np.array([2.0, -2.0, 0.0])) == np.array([32767, -32768, 0], dtype="<i2").tobytes()
