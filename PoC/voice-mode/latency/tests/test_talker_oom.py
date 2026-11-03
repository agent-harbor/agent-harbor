# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talker frees a conversation's GPU memory after a CUDA out-of-memory
failure (../../talker/server.py; the VMP-M6a interim milestone).

The defect (VMP-M2, 2026-11-02): after an 8000-token run's reply failed with
CUDA OOM, the talker kept that conversation's GPU memory once its client had
left, and the next 15 bench runs hit OOM themselves, recovered and replayed
(x.talker.timing `oom_recovery`, `replay`) before they answered. The memory
was held by the failed job's exception: its traceback keeps every frame the
OOM unwound through, and those frames' locals are the half-built KV cache and
the activations of the forward pass that ran out. The exception sits in
reference cycles (the asyncio and concurrent futures that carried it, the
failed reply's coroutine frame, the Connection), which only a full garbage
collection frees, and in a large process full collections are rare: the next
session's own OOM was what triggered one (`_recover_oom` -> free_memory ->
gc.collect()), and so it recovered. The model also kept the last
conversation's KV cache (the backend's state) until the next session reset
it.

What the tests assert, through the real server and a real WebSocket:
- after a reply fails with OOM (in the instructions' prefill, or while the
  reply is generated) the server releases the conversation: the timing
  event `gpu_state_released` comes before response.done, the backend no
  longer holds the conversation, and GPU memory is back at its level
  before that session, while the client is still connected and after it
  leaves (read from the stub's allocator and from GET /health's
  `gpu_memory`);
- the next session starts clean: no `oom_recovery`, no `replay`, the same
  stages and token count as the session before the failure;
- a normal session is unchanged: two normal sessions back to back see the
  same stages and token counts, a normal disconnect drops the conversation
  without emptying the allocator's cache (no free_memory call), and the
  memory a session starts from is the same before and after it.

Doubles, and why each is justified:
- `MemoryStub` stands in for MiniCPM-o 4.5, which needs a 24 GB CUDA GPU a
  unit test cannot have. Its "GPU" (`FakeGpu`) counts `Block` objects while
  they are alive, as the CUDA caching allocator counts tensors, and raises
  the real torch.OutOfMemoryError (torch is in the conductor venv) when an
  allocation would exceed its capacity. Its forward pass keeps its
  activations and the KV cache it is building in local variables, exactly
  where a real forward pass keeps them, so a traceback pins them the way it
  pinned the real tensors. Its reset/release/free_memory mirror minicpm.py's
  (reset_session drops the KV cache; free_memory is gc.collect() and
  empty_cache()). What is under test, the server's handling of a failed job
  and of a disconnect, sits around the model.
- The automatic garbage collector is disabled while each test runs
  (`no_auto_gc`). In the talker's process (torch, transformers, millions of
  objects) a full collection runs rarely, which is what let the leak
  outlive the client; in a small test process one could run at any
  allocation and hide it. With it disabled the test sees what production
  saw, deterministically, and the fix may not rely on the collector running
  by itself. Explicit gc.collect() calls (the server's) still work.
- The server's "talker" logger gets a NullHandler and stops propagating
  (`quiet_log`): pytest's log capture keeps every record of the test, with
  its exc_info, which would itself keep the failed job's exception alive.
  The talker's own handler (a StreamHandler) formats a record and drops it.
- Nothing else is a double: the server's event handling, model thread and
  GET /health run for real on 127.0.0.1, and the client is a raw WebSocket.
"""

import argparse
import asyncio
import gc
import json
import logging
import sys
import urllib.request
import weakref
from pathlib import Path

import numpy as np
import pytest
import websockets

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent.parent
sys.path.insert(0, str(VOICE / "talker"))

import server as talker_server  # noqa: E402

try:  # the real class when torch is importable (it is in the conductor venv)
    import torch

    OutOfMemoryError = torch.OutOfMemoryError
except ImportError:  # pragma: no cover - same name, which is what server.py checks

    class OutOfMemoryError(RuntimeError):
        pass


SR = talker_server.SAMPLE_RATE
# Sizes in "bytes" of the fake GPU: the weights take most of it and a normal
# conversation fits easily. The big context's prefill runs out part-way: its
# working memory and two of its four KV layers (300) are allocated when the
# third does not fit, and while a traceback pins those 300 the GPU is full,
# so the next conversation's first forward pass (100) does not fit either.
CAPACITY = 1000
WEIGHTS = 700
KV_PER_WORD = 1  # KV cache per word of the prefilled text
ACTIVATIONS = 100  # a forward pass's working memory, freed when it returns
BIG = "word " * 400
REPLY_OOM = "please run out of memory while you answer"


class Block:
    """A stand-in for a CUDA tensor: counted by its FakeGpu while it is alive."""

    def __init__(self, gpu: "FakeGpu", nbytes: int):
        self.nbytes = nbytes
        gpu.live[id(self)] = nbytes
        weakref.finalize(self, gpu.live.pop, id(self), None)


class FakeGpu:
    """Allocated memory = the live Blocks; reserved = the caching allocator's
    high-water mark until empty_cache(), as torch.cuda reports them."""

    def __init__(self, capacity: int):
        self.capacity = capacity
        self.live: dict[int, int] = {}
        self.reserved = 0

    def allocated(self) -> int:
        return sum(self.live.values())

    def alloc(self, nbytes: int) -> Block:
        if self.allocated() + nbytes > self.capacity:
            raise OutOfMemoryError(f"CUDA out of memory. Tried to allocate {nbytes} bytes "
                                   f"({self.capacity - self.allocated()} free)")
        b = Block(self, nbytes)
        self.reserved = max(self.reserved, self.allocated())
        return b

    def empty_cache(self) -> None:
        self.reserved = self.allocated()


class MemoryStub:
    """A model whose state lives on a FakeGpu; see the header."""

    name = "stub-memory"

    def __init__(self):
        self.gpu = FakeGpu(CAPACITY)
        self.weights = self.gpu.alloc(WEIGHTS)
        self.kv: list[Block] | None = None  # the conversation (model.llm_past_key_values)
        self.resets = 0
        self.frees = 0
        self.releases = 0

    def _forward(self, words: int) -> Block:
        """One forward pass over `words` new words: working memory first,
        then the KV cache for them, layer by layer (an OOM part-way leaves
        what was built so far in this frame's locals)."""
        activations = self.gpu.alloc(ACTIVATIONS)
        layers = []
        for _ in range(4):
            layers.append(self.gpu.alloc(max(1, words * KV_PER_WORD // 4)))
        del activations
        return layers

    def reset(self, instructions: str) -> int:
        self.kv = None  # reset_session(): the previous conversation is dropped
        self.resets += 1
        words = len(instructions.split())
        self.kv = self._forward(words)
        return words

    def add_text(self, role: str, text: str) -> int:
        words = len(text.split())
        self.kv += self._forward(words)
        return words

    def begin_user_audio(self) -> None:
        pass

    def feed_user_audio(self, pcm, last):
        self.kv += self._forward(int(len(pcm) / SR * 3))
        return [(0.0, len(pcm) / SR)]

    def add_user_audio(self, pcm):
        return self.feed_user_audio(pcm, True)

    def snapshot(self):
        return len(self.kv or [])

    def restore(self, snap) -> bool:
        del self.kv[snap:]
        return True

    def save_state(self):
        return self.kv

    def load_state(self, state) -> None:
        self.kv = state

    def _decode(self, out_of_memory: bool) -> None:
        """A decoding step (a plain function, as the model's forward is):
        working memory, then, for the prompt that asks for it, more than
        the GPU has."""
        working = self.gpu.alloc(ACTIVATIONS)
        if out_of_memory:
            more = self.gpu.alloc(CAPACITY)  # noqa: F841  (raises: the reply runs out of memory)
        del working

    def generate(self, cancelled):
        self._decode(any(REPLY_OOM in getattr(it, "text", "") for it in self.items()))
        yield "text", "Hello there."
        yield "audio", np.full(SR // 2, 0.1, np.float32)
        self.kv += self._forward(3)

    # The server's conversation is the source of the prompt here; the stub
    # reads it through the Talker it was given (see serve()).
    talker = None

    def items(self):
        return self.talker.owner.items if self.talker and self.talker.owner else []

    def release(self) -> None:
        self.kv = None  # minicpm.py: reset_session(reset_token2wav_cache=False)
        self.releases += 1

    def free_memory(self) -> None:
        gc.collect()
        self.gpu.empty_cache()
        self.frees += 1

    def memory(self) -> dict:
        return {"allocated": self.gpu.allocated(), "reserved": self.gpu.reserved}


@pytest.fixture
def no_auto_gc():
    """See the header: production's rare full collections, made certain."""
    gc.collect()
    was = gc.isenabled()
    gc.disable()
    try:
        yield
    finally:
        if was:
            gc.enable()


@pytest.fixture
def quiet_log(monkeypatch):
    """See the header: no handler that keeps records (and their exceptions)."""
    log = talker_server.log
    monkeypatch.setattr(log, "propagate", False)
    monkeypatch.setattr(log, "handlers", [logging.NullHandler()])


@pytest.fixture
async def talker(monkeypatch, no_auto_gc, quiet_log):
    stub = MemoryStub()
    monkeypatch.setattr(talker_server, "load_backend", lambda args: stub)
    t = talker_server.Talker(argparse.Namespace())
    stub.talker = t
    async with talker_server.talker_server(t, "127.0.0.1", 0, "commit") as srv:
        port = srv.sockets[0].getsockname()[1]
        yield f"ws://127.0.0.1:{port}/v1/realtime", t, stub


def _get_health(url: str) -> dict:
    port = url.split(":")[2].split("/")[0]
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=5) as r:
        return json.loads(r.read())


async def health(url: str) -> dict:
    """GET /health (from a thread: the server runs on this event loop)."""
    return await asyncio.to_thread(_get_health, url)


async def no_clients(t) -> None:
    """Wait until the server has finished with every connection (its
    disconnect handling ran: the client count drops after it)."""
    for _ in range(500):
        if not t.connections:
            return
        await asyncio.sleep(0.01)
    raise AssertionError("a client is still registered")


async def session(url: str, instructions: str, prompt: str, keep_open=None) -> dict:
    """One conversation: instructions, a text user item, one reply. Returns
    the reply's status, error and the x.talker.timing stages in order.
    keep_open(ws, result) runs before the client disconnects."""
    out = {"stages": [], "timings": [], "status": None, "error": None}
    async with websockets.connect(url) as ws:
        await ws.send(json.dumps({"type": "session.update", "session": {"instructions": instructions}}))
        await ws.send(json.dumps({"type": "conversation.item.create", "item": {
            "type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}]}}))
        await ws.send(json.dumps({"type": "response.create"}))
        async for raw in ws:
            ev = json.loads(raw)
            if ev["type"] == "x.talker.timing":
                out["stages"].append(ev["stage"])
                out["timings"].append(ev)
            elif ev["type"] == "response.done":
                out["status"] = ev["response"]["status"]
                out["error"] = ((ev["response"].get("status_details") or {}).get("error") or {}).get("message")
                break
        if keep_open:
            await keep_open(ws, out)
    return out


def tokens(result: dict) -> list:
    return [(e["stage"], e.get("tokens")) for e in result["timings"] if "tokens" in e]


def stages(result: dict) -> list:
    """The stages that describe the model's work, sorted: queue waits vary,
    and the model thread's and the pump's timings interleave either way."""
    return sorted(s for s in result["stages"] if s != "queue_wait")


NORMAL = ("You are a test talker.", "Hi there, how are you?")


@pytest.mark.parametrize("where", ["prefill", "reply"])
async def test_talker_frees_gpu_state_after_oom(talker, where):
    url, t, stub = talker
    first = await session(url, *NORMAL)
    await no_clients(t)
    assert first["status"] == "completed", first
    baseline = stub.gpu.allocated()
    assert baseline == WEIGHTS, "a finished normal session leaves only the weights allocated"
    assert (await health(url))["gpu_memory"]["allocated"] == baseline

    held = {}

    async def while_connected(ws, result):
        # The reply has failed and the client is still here.
        held["allocated"] = stub.gpu.allocated()
        held["health"] = await health(url)

    if where == "prefill":
        failed = await session(url, BIG, "Hello?", keep_open=while_connected)
    else:
        failed = await session(url, "You are a test talker.", REPLY_OOM, keep_open=while_connected)
    assert failed["status"] == "failed" and "out of memory" in (failed["error"] or "").lower(), failed
    assert "gpu_state_released" in failed["stages"], failed["stages"]
    released = next(e for e in failed["timings"] if e["stage"] == "gpu_state_released")
    assert released["allocated_after"] == baseline, released
    # Released after the failed reply, before the client left ...
    assert held["allocated"] == baseline, held
    assert held["health"]["gpu_memory"]["allocated"] == baseline, held
    await no_clients(t)
    # ... and still after it left: nothing of it survives.
    assert stub.gpu.allocated() == baseline
    assert (await health(url))["gpu_memory"]["allocated"] == baseline
    assert stub.kv is None and t.owner is None and not t.parked

    after = await session(url, *NORMAL)
    await no_clients(t)
    assert after["status"] == "completed", after
    assert not {"oom_recovery", "replay"} & set(after["stages"]), after["stages"]
    assert stages(after) == stages(first) and tokens(after) == tokens(first), (first, after)
    assert stub.gpu.allocated() == baseline


async def test_a_normal_session_starts_from_the_same_state(talker):
    url, t, stub = talker
    first = await session(url, *NORMAL)
    await no_clients(t)
    start, frees, resets = stub.gpu.allocated(), stub.frees, stub.resets
    reserved = stub.gpu.reserved
    second = await session(url, *NORMAL)
    await no_clients(t)
    assert first["status"] == second["status"] == "completed"
    assert stages(second) == stages(first) and tokens(second) == tokens(first), (first, second)
    assert not {"oom_recovery", "replay", "gpu_state_released"} & set(first["stages"] + second["stages"])
    # One reset per session, as before; a normal disconnect drops the
    # conversation but does not empty the allocator's cache.
    assert stub.resets == resets + 1
    assert stub.frees == frees == 0
    assert stub.gpu.reserved == reserved
    assert stub.gpu.allocated() == start == WEIGHTS


def test_the_minicpm_backend_releases_the_conversation_and_keeps_the_warm_state():
    """MiniCpmTalker.release() (talker/minicpm.py) against a stand-in for
    the remote-code model object: the real one needs the GPU. It must drop
    the conversation (reset_session without the token2wav prompt cache, the
    speculative snapshot) and the last reply's token2wav streaming state,
    which streaming_generate re-clones before the next reply's first chunk,
    and keep the voice's token2wav prompt cache."""
    import minicpm  # noqa: PLC0415  (imports torch)

    calls = []

    class Tokenizer:
        stream_cache = {"estimator_att_cache": object()}
        hift_cache_dict = {"mel": object()}

    class Model:
        token2wav_cache = {"flow_cache_base": object()}
        tts = type("Tts", (), {"audio_tokenizer": Tokenizer()})()

        def reset_session(self, reset_token2wav_cache=True):
            calls.append(("reset_session", reset_token2wav_cache))

        def clear_speculative_snapshot(self):
            calls.append(("clear_speculative_snapshot",))

    backend = object.__new__(minicpm.MiniCpmTalker)
    backend.model, backend.session_id, backend.user_turn_open, backend._audio_pos = Model(), "s1", True, 16000
    warm = backend.model.token2wav_cache
    backend.release()
    assert calls == [("reset_session", False), ("clear_speculative_snapshot",)]
    tok = backend.model.tts.audio_tokenizer
    assert tok.stream_cache is None and tok.hift_cache_dict == {}
    assert backend.model.token2wav_cache is warm
    assert (backend.session_id, backend.user_turn_open, backend._audio_pos) == (None, False, 0)
    backend.release()  # idempotent: nothing left to drop
    assert tok.stream_cache is None
