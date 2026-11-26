# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talker's per-session text decoding, `session.x_text_decoding`
(../../talker/server.py, ../../talker/minicpm.py): "sample", the default and
the behaviour before the setting existed, or "greedy" (do_sample=False,
which in MiniCPM-o 4.5's remote code reaches the text LLM only; minicpm.py,
TEXT_DECODINGS, says where that was read).

What is checked:
- a reply of a session that never set x_text_decoding calls the model's
  streaming_generate with exactly the arguments it was called with before
  the setting existed (DEFAULT_CALL: the call in minicpm.py's generate() at
  agents 3239f5a8ead, compared by repr, so names, order and values all
  count), and the server passes the backend nothing extra;
- "greedy" changes do_sample to False and nothing else;
- an unknown value is an `error` event that changes nothing in the session
  (not even an x_prefill sent in the same update), and the backend refuses
  one too; a backend that does not implement greedy refuses it the same way;
- session.created/session.updated carry x_text_decoding, and GET /health
  reports the default, the implemented values and the open sessions' use;
- the setting is per session: two connections to one server, one greedy and
  one not, each get their own decoding, reply after reply.

Doubles, and why each is justified:
- `FakeModelTalker` is the real MiniCpmTalker with the model replaced at the
  `_streaming_generate` boundary (the remote code's streaming_generate, as
  minicpm.py binds it): MiniCPM-o 4.5 needs a 24 GB CUDA GPU, which a unit
  test cannot load. Its `generate()`, the code under test, runs unchanged;
  the fake records the arguments of each call and yields one short (wav,
  text) pair, as the remote generator does. Its conversation-state methods
  (reset, add_text, save_state, load_state, release, memory) are no-ops,
  because they call the model directly and what they do is not under test
  here (test_talker_cancel.py, test_talker_oom.py and test_minicpm_pin.py
  cover them).
- `SampleOnlyStub` is a backend without `text_decodings` (as lfm_mlx.py is)
  whose generate() takes no decoding argument at all, so a default reply
  that passed one would fail.
- `torch`: when it is not installed (the talker's own environment on a Mac,
  talker/uv.lock, has no torch), a minimal stand-in module is registered
  while minicpm.py is imported, and only then, because minicpm.py imports
  torch at top level. It provides only what generate() touches on this path:
  inference_mode() (a no-op context) and is_tensor() (the fake yields
  numpy arrays). With torch installed the real one is used.
- Nothing else is a double: the WebSocket, the server's event handling, its
  model thread and GET /health run for real on 127.0.0.1.
"""

import argparse
import asyncio
import contextlib
import importlib.util
import json
import sys
import types
import urllib.request
from pathlib import Path

import numpy as np
import pytest
import websockets

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent.parent
sys.path.insert(0, str(VOICE / "talker"))
sys.path.insert(0, str(HERE))

if importlib.util.find_spec("torch") is None:  # see the header: the talker's own venv has no torch
    # scipy (which minicpm.py imports) inspects any module named torch in
    # sys.modules, so it is imported first, and the stand-in is registered
    # only while minicpm.py is imported: minicpm.torch keeps it, nothing
    # else sees it.
    import scipy.signal  # noqa: F401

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
from testlog import testlog  # noqa: E402,F401 - the per-test log file (autouse fixture)

SESSION_ID = "sess-under-test"
# The streaming_generate call of minicpm.py's generate() before
# x_text_decoding existed (agents 3239f5a8ead), with the backend's defaults
# (TALKER_TTS_CHUNK unset: 1; max_new_tokens 384).
DEFAULT_CALL = ((), {"session_id": SESSION_ID, "generate_audio": True, "audio_token_chunk_size": 1,
                     "use_tts_template": True, "enable_thinking": False, "do_sample": True,
                     "max_new_tokens": 384, "length_penalty": 1.1})


class FakeModelTalker(minicpm.MiniCpmTalker):
    """MiniCpmTalker without its model (see the header)."""

    def __init__(self):  # noqa: D107 - the real one loads the model
        self.calls: list[tuple[tuple, dict]] = []
        self.flow_steps, self.tts_chunk = minicpm.DEFAULT_FLOW_STEPS, minicpm.DEFAULT_TTS_CHUNK
        self.first_chunk, self.wav_chunk = minicpm.DEFAULT_FIRST_CHUNK, minicpm.DEFAULT_WAV_CHUNK
        self.max_new_tokens = 384  # the constructor's default
        self.profile = None
        self.session_id = SESSION_ID
        self.user_turn_open = False
        self._cancelled = lambda: False
        self._streaming_generate = self._fake_streaming_generate

    def _fake_streaming_generate(self, *args, **kwargs):
        self.calls.append((args, kwargs))

        def chunks():
            yield np.full(2400, 0.1, np.float32), "Hi."

        return chunks()

    def reset(self, instructions):
        self.session_id = SESSION_ID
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


class SampleOnlyStub:
    """A backend that implements only the default decoding (see the header)."""

    name = "stub-sample-only"

    def __init__(self):
        self.replies = 0

    def reset(self, instructions):
        return 0

    def generate(self, cancelled):
        self.replies += 1
        yield "text", "Hi."
        yield "audio", np.full(2400, 0.1, np.float32)


def reply(model: FakeModelTalker, *decoding) -> list:
    """One reply through the backend's generate(); returns what it yielded."""
    return list(model.generate(lambda: False, *decoding))


# ---- the backend ------------------------------------------------------------------


def test_a_default_reply_calls_the_model_exactly_as_before(testlog):
    model = FakeModelTalker()
    out = reply(model)
    testlog("call", model.calls)
    assert [k for k, _ in out] == ["text", "audio"]
    assert repr(model.calls) == repr([DEFAULT_CALL])
    # "sample" spelled out is the same call.
    model.calls.clear()
    reply(model, "sample")
    assert repr(model.calls) == repr([DEFAULT_CALL])


def test_greedy_turns_off_sampling_and_changes_nothing_else(testlog):
    model = FakeModelTalker()
    reply(model, "greedy")
    testlog("call", model.calls)
    expected = (DEFAULT_CALL[0], dict(DEFAULT_CALL[1], do_sample=False))
    assert repr(model.calls) == repr([expected])


def test_the_backend_refuses_an_unknown_decoding_without_calling_the_model(testlog):
    model = FakeModelTalker()
    with pytest.raises(ValueError, match="text_decoding must be one of"):
        reply(model, "beam")
    assert model.calls == []
    assert tuple(type(model).text_decodings) == talker_server.TEXT_DECODINGS


# ---- the server ---------------------------------------------------------------------


@contextlib.asynccontextmanager
async def serve(monkeypatch, model):
    """The real talker server on 127.0.0.1 with `model`; yields its Realtime URL."""
    monkeypatch.setattr(talker_server, "load_backend", lambda args: model)
    t = talker_server.Talker(argparse.Namespace())
    async with talker_server.talker_server(t, "127.0.0.1", 0, "incremental") as srv:
        yield f"ws://127.0.0.1:{srv.sockets[0].getsockname()[1]}/v1/realtime"


def _get_health(url: str) -> dict:
    port = url.split(":")[2].split("/")[0]
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=5) as r:
        return json.loads(r.read())


async def health(url: str) -> dict:
    """GET /health (from a thread: the server runs on this event loop)."""
    return await asyncio.to_thread(_get_health, url)


async def recv(ws, *types_: str) -> dict:
    """The next event of one of `types_` (the client-count events in between are skipped)."""
    while True:
        ev = json.loads(await asyncio.wait_for(ws.recv(), 10))
        if ev["type"] in types_:
            return ev


async def update(ws, **session) -> dict:
    """session.update; returns the session.updated or error event it got."""
    await ws.send(json.dumps({"type": "session.update", "session": session}))
    return await recv(ws, "session.updated", "error")


async def respond(ws) -> dict:
    """response.create; returns its response.done."""
    await ws.send(json.dumps({"type": "response.create"}))
    return await recv(ws, "response.done")


async def test_an_unknown_value_is_an_error_and_changes_nothing(monkeypatch, testlog):
    model = FakeModelTalker()
    async with serve(monkeypatch, model) as url, websockets.connect(url) as ws:
        created = await recv(ws, "session.created")
        assert created["session"]["x_text_decoding"] == "sample"
        for bad in ("beam", "GREEDY", None, 0):
            ev = await update(ws, x_text_decoding=bad, x_prefill="commit")
            testlog(repr(bad), ev)
            assert ev["type"] == "error" and "x_text_decoding" in ev["error"]["message"], ev
        ev = await update(ws)
        assert ev["session"]["x_text_decoding"] == "sample"
        assert ev["session"]["x_prefill"] == "incremental", "a refused update applied its x_prefill"
        done = await respond(ws)
    assert done["response"]["status"] == "completed"
    assert repr(model.calls) == repr([DEFAULT_CALL])


async def test_session_events_and_health_report_the_decoding(monkeypatch, testlog):
    model = FakeModelTalker()
    async with serve(monkeypatch, model) as url, websockets.connect(url) as a, websockets.connect(url) as b:
        assert (await recv(a, "session.created"))["session"]["x_text_decoding"] == "sample"
        assert (await recv(b, "session.created"))["session"]["x_text_decoding"] == "sample"
        h = await health(url)
        testlog("before", h["text_decoding"])
        assert h["text_decoding"] == {"default": "sample", "supported": ["sample", "greedy"],
                                      "sessions": {"sample": 2, "greedy": 0}}
        ev = await update(a, x_text_decoding="greedy")
        assert ev["type"] == "session.updated" and ev["session"]["x_text_decoding"] == "greedy"
        h = await health(url)
        testlog("after", h["text_decoding"])
        assert h["text_decoding"]["sessions"] == {"sample": 1, "greedy": 1}
        ev = await update(a, x_text_decoding="sample")
        assert ev["session"]["x_text_decoding"] == "sample"
        assert (await health(url))["text_decoding"]["sessions"] == {"sample": 2, "greedy": 0}


async def test_the_decoding_is_per_session(monkeypatch, testlog):
    model = FakeModelTalker()
    async with serve(monkeypatch, model) as url, websockets.connect(url) as greedy, \
            websockets.connect(url) as default:
        await recv(greedy, "session.created")
        await recv(default, "session.created")
        assert (await update(greedy, x_text_decoding="greedy"))["type"] == "session.updated"
        order = [default, greedy, default, greedy, greedy, default]
        for ws in order:
            assert (await respond(ws))["response"]["status"] == "completed"
    testlog("do_sample per reply", [k["do_sample"] for _, k in model.calls])
    assert [k["do_sample"] for _, k in model.calls] == [ws is default for ws in order]
    greedy_call = (DEFAULT_CALL[0], dict(DEFAULT_CALL[1], do_sample=False))
    assert all(repr(c) == repr(DEFAULT_CALL if ws is default else greedy_call) for c, ws in zip(model.calls, order))


async def test_a_backend_without_greedy_refuses_it_and_is_called_as_before(monkeypatch, testlog):
    stub = SampleOnlyStub()
    async with serve(monkeypatch, stub) as url, websockets.connect(url) as ws:
        await recv(ws, "session.created")
        ev = await update(ws, x_text_decoding="greedy")
        testlog(ev)
        assert ev["type"] == "error" and "not implemented" in ev["error"]["message"], ev
        assert (await update(ws, x_text_decoding="sample"))["session"]["x_text_decoding"] == "sample"
        assert (await health(url))["text_decoding"] == {"default": "sample", "supported": ["sample"],
                                                       "sessions": {"sample": 1}}
        done = await respond(ws)
    # generate(self, cancelled) takes no decoding argument: a reply that passed one would have failed.
    assert done["response"]["status"] == "completed" and stub.replies == 1
