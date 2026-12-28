# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The engine clients against local HTTP servers that answer like each model's server.

Why stubs: the real servers need GPUs, gigabytes of weights and the executors, which these
tests must not touch (no ssh, no docker, no GPU). The stubs sit exactly at the HTTP boundary
the clients cross in a run, answering with the documented shapes (zonos: streamed float32 PCM
with X-Audio-Sample-Rate, docs/api.md; higgs: raw PCM16 per the SGLang-Omni cookbook, or SSE
with base64 WAV per its card; drama: a whole WAV, ≤ 44 bytes when empty; the bake-off's own
wrappers and the bg-tts service: a whole WAV). The requests the clients send are checked
against pins.json's generation settings; the timing, decoding and empty-audio handling run for
real."""

import base64
import json
import struct
from array import array

import pytest

import engines
import pins
from conftest import reply

P = pins.load()


@pytest.fixture
def ref(tmp_path):
    w = tmp_path / "daria.wav"
    w.write_bytes(engines.wav_bytes(b"\x01\x00" * 2400, 24000))
    return engines.Reference(w, "Добър ден.", "/srv/bakeoff/daria.wav")


def f32(values):
    return array("f", values).tobytes()


def test_zonos_streams_float32_and_times_the_first_chunk(http_stub, ref):
    def handle(method, path, body, h):
        if path == "/v2/health":
            return reply(h, 200, b'{"status": "ok"}')
        reply(h, 200, b"", "application/octet-stream", {"X-Audio-Sample-Rate": "44100", "X-Audio-Format": "float32"},
              chunks=[(0.05, f32([0.5] * 441)), (0.25, f32([-1.5] * 441))])

    url, seen = http_stub(handle)
    z = engines.make("zonos", url, P, ref)
    r = z.synth("Здравей.", 20261130)
    body = json.loads(seen[-1]["body"])
    assert seen[-1]["path"] == "/v2/generate"
    assert body["text"] == "Здравей." and body["seed"] == 20261130 and body["language"] == "bg"
    assert body["stream"] is True and body["format"] == "pcm"
    assert base64.b64decode(body["speaker_audio_base64"]) == ref.wav.read_bytes()
    assert r["streamed"] and r["rate"] == 44100 and len(r["pcm"]) == 2 * 882
    assert r["first_audio_s"] < r["total_s"] - 0.15
    s = array("h")
    s.frombytes(r["pcm"])
    assert s[0] == round(0.5 * 32767) and s[-1] == -32767  # clipped to -1
    assert z.health()["body"] == {"status": "ok"}


def test_higgs_raw_pcm_stream(http_stub, ref):
    url, seen = http_stub(lambda m, p, b, h: reply(h, 200, b"", "audio/pcm", {"X-Sample-Rate": "24000"},
                                                   chunks=[(0.0, b"\x10\x00" * 100), (0.2, b"\x20\x00" * 50)]))
    r = engines.make("higgs", url, P, ref).synth("Текст.", 7)
    body = json.loads(seen[-1]["body"])
    assert body["references"][0]["text"] == ref.transcript
    assert body["references"][0]["audio_path"].startswith("data:audio/wav;base64,")
    assert {k: body[k] for k in ("temperature", "top_k", "max_new_tokens", "stream", "response_format", "seed")} == \
        {"temperature": 0.8, "top_k": 50, "max_new_tokens": 1024, "stream": True, "response_format": "pcm", "seed": 7}
    assert r["rate"] == 24000 and len(r["pcm"]) == 300 and r["first_audio_s"] < r["total_s"]


def test_higgs_sse_with_wav_chunks(http_stub, ref):
    ev = [json.dumps({"audio": {"data": base64.b64encode(engines.wav_bytes(b"\x05\x00" * 10, 24000)).decode()}}),
          json.dumps({"finish_reason": "stop"})]
    body = "".join(f"data: {e}\n\n" for e in ev).encode() + b"data: [DONE]\n\n"
    url, _ = http_stub(lambda m, p, b, h: reply(h, 200, body, "text/event-stream"))
    r = engines.make("higgs", url, P, ref).synth("Текст.", 1)
    assert r["pcm"] == b"\x05\x00" * 10 and r["rate"] == 24000 and r["streamed"]


def test_drama_whole_wav_no_seed_reference_by_server_path(http_stub, ref):
    wav = engines.wav_bytes(b"\x01\x00" * 4410, 44100)
    url, seen = http_stub(lambda m, p, b, h: reply(h, 200, wav, "audio/wav"))
    r = engines.make("drama", url, P, ref).synth("Добро утро.", None)
    body = json.loads(seen[-1]["body"])
    assert seen[-1]["path"] == "/v1/audio/speech"
    assert body == {"input": "Добро утро.", "response_format": "wav", "temperature": 1.0, "top_p": 0.9,
                    "references": [{"audio_path": "/srv/bakeoff/daria.wav", "text": "Добър ден."}]}
    assert not r["streamed"] and r["first_audio_s"] == r["total_s"] and r["rate"] == 44100
    assert len(r["pcm"]) == 8820


def test_drama_empty_synthesis_is_no_audio(http_stub, ref):
    url, _ = http_stub(lambda m, p, b, h: reply(h, 200, engines.wav_bytes(b"", 44100), "audio/wav"))
    r = engines.make("drama", url, P, ref).synth("x", None)
    assert r["pcm"] == b"" and r["error"] is None


def test_drama_needs_the_server_side_reference_path(ref):
    ref.server_path = None
    with pytest.raises(ValueError):
        engines.make("drama", "http://127.0.0.1:1", P, ref)


@pytest.mark.parametrize("cid, path, want", [
    ("omni-bg", "/synthesize", {"text": "Т.", "seed": 5}),
    ("supertonic", "/synthesize", {"text": "Т.", "seed": 5}),
    ("bgtts", "/synthesize", {"text": "Т.", "seed": 5}),
    ("piper", "/v1/audio/speech", {"model": "piper-bg", "voice": "dimitar", "input": "Т.", "response_format": "wav"}),
])
def test_whole_wav_servers(http_stub, ref, cid, path, want):
    url, seen = http_stub(lambda m, p, b, h: reply(h, 200, engines.wav_bytes(b"\x02\x00" * 240, 24000), "audio/wav"))
    r = engines.make(cid, url, P, ref).synth("Т.", 5)
    assert seen[-1]["path"] == path and json.loads(seen[-1]["body"]) == want
    assert r["rate"] == 24000 and len(r["pcm"]) == 480 and not r["streamed"]


def test_a_server_error_raises(http_stub, ref):
    url, _ = http_stub(lambda m, p, b, h: reply(h, 500, b'{"error": "boom"}'))
    with pytest.raises(engines.SynthError, match="HTTP 500"):
        engines.make("supertonic", url, P, ref).synth("x", 1)


def test_parse_wav_float32_stereo_and_streamed_size():
    data = array("f", [0.5, -0.5, 0.25, -0.25]).tobytes()
    hdr = b"RIFF" + struct.pack("<I", 0xFFFFFFFF) + b"WAVE" + b"fmt " + struct.pack("<IHHIIHH", 16, 3, 2, 16000,
                                                                                   128000, 8, 32)
    pcm, rate = engines.parse_wav(hdr + b"data" + struct.pack("<I", 0xFFFFFFFF) + data)
    s = array("h")
    s.frombytes(pcm)
    assert rate == 16000 and list(s) == [round(0.5 * 32767), round(0.25 * 32767)]


def test_cloning_adapters_need_the_reference():
    for cid in ("zonos", "higgs", "drama"):
        with pytest.raises(ValueError):
            engines.make(cid, "http://127.0.0.1:1", P, None)
