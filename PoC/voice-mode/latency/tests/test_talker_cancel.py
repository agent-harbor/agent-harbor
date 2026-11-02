# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""response.cancel against the real talker server (../../talker/server.py),
measured by the real scenario client (../../talker/test_client.py).

The race (talker/run.sh test, 2026-11-02, 1 of 4 runs): MiniCPM-o emits its
reply in 1 s chunks, each sent as one audio delta the moment it is ready.
When a chunk was sent in the few milliseconds between the client sending
response.cancel and the server reading it, the client received 1.00 s of
audio after its cancel and the "at most 0.25 s after the cancel" check
failed, although the server had sent that chunk before it knew of the
cancel. Nothing in the stream told the client which deltas were in flight.
The talker now marks the moment it handles the cancel (an x.talker.timing
`cancel_received` event, written in order with the deltas, and after it no
delta), and the client counts only what arrives after that mark.

Here the in-flight chunk is produced deterministically: the client holds its
response.cancel until the server has written the next chunk to the socket.

The server checks the cancel in three places, and each has a test that fails
when that check alone is removed (and passes when either other one is):
- the model thread's generate loop (Talker.generate) stops consuming the
  model once the cancel is set. Without it the pump still drops the late
  chunks, but the words the model produced after the cancel join the reply's
  transcript and the conversation history although they were never sent:
  test_a_chunk_in_flight_at_the_cancel_is_not_audio_after_it.
- the pump's queue-drop check drops a chunk the model thread had already
  queued when the cancel arrived. Without it the pre-write check still keeps
  that chunk's delta off the wire (no await separates the two checks for any
  chunk but a first one), so what it guards is the first_text/first_audio
  timing: the server reported a first_audio time for audio it never sent,
  after its cancel_received mark:
  test_a_chunk_queued_before_the_cancel_is_dropped_by_the_pump.
- the pump's pre-write check catches a cancel that arrives while the pump
  awaits the first_text/first_audio timing send, after it has already passed
  the queue-drop check. Without it that chunk's delta follows the mark:
  test_a_chunk_ready_while_the_first_audio_timing_is_sent_is_not_written.
The three run against the real server with stub models and hold-points
(below); none waits by sleeping.

Doubles, and why each is justified:
- `ChunkedStub`, `OneChunkStub` stand in for the model (MiniCPM-o 4.5 needs a
  24 GB CUDA GPU; a unit test cannot load it). They yield what MiniCPM's
  generator yields, text and 1 s float32 audio chunks, and let the test
  decide when a chunk is ready. What is under test (the server's cancel
  handling, its pump and the client's accounting) sits around the model and
  does not depend on what the audio says.
- The server's Connection.send is wrapped (`watch_sends`) to observe what is
  written and when; it still sends everything. In the pre-write test the
  wrapper also holds the first_audio timing send until cancel_received has
  been written: it puts the cancel exactly where it can arrive in production
  (while the pump is suspended in that send, which awaits the socket), with
  the pump past its queue-drop check.
- In the queue-drop test Connection.flush_timings is wrapped to hold the
  pump at the reply's first queue entry (the model thread's timings) until
  cancel_received has been written. The chunk the model thread queues
  meanwhile is then in the queue, not yet taken by the pump, when the cancel
  is set: the window between call_soon_threadsafe and the pump's next step,
  which no test can hit by timing alone. The flush still sends its events.
- Nothing else is a double: the WebSocket, the server's event handling and
  model thread, and test_client.py's Client.collect and cancel checks run
  for real, on 127.0.0.1. The server exposes no test seam.
"""

import argparse
import asyncio
import json
import sys
import threading
import time
from pathlib import Path

import numpy as np
import pytest
import websockets

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent.parent
sys.path.insert(0, str(VOICE / "talker"))

import server as talker_server  # noqa: E402
import test_client  # noqa: E402

SR = talker_server.SAMPLE_RATE
CHECK_ARGS = argparse.Namespace(max_cancel_s=1.0, max_audio_after_cancel=0.25)


class ChunkedStub:
    """A model that speaks in 1 s chunks; see the header."""

    name = "stub-chunks"

    def __init__(self):
        self.second_ready = threading.Event()  # the test releases chunk 2
        self.late_chunk_yielded = threading.Event()

    def reset(self, instructions):
        return 0

    def generate(self, cancelled):
        yield "text", "Once upon a time"
        yield "audio", np.full(SR, 0.1, np.float32)
        if not self.second_ready.wait(10):
            raise AssertionError("the test never released the second chunk")
        yield "audio", np.full(SR, 0.2, np.float32)
        # A model that does not stop at once: one more chunk after the cancel.
        end = time.monotonic() + 10
        while not cancelled() and time.monotonic() < end:
            time.sleep(0.002)
        self.late_chunk_yielded.set()
        yield "text", " there was"
        yield "audio", np.full(SR, 0.3, np.float32)


class OneChunkStub:
    """A model with one 1 s audio chunk ready at once; it then waits for the
    cancel and stops, yielding nothing after it (so the generate loop's
    check has nothing to stop and only the pump's checks are under test)."""

    name = "stub-one-chunk"

    def __init__(self):
        self.chunk_queued = threading.Event()  # set once the server took the chunk

    def reset(self, instructions):
        return 0

    def generate(self, cancelled):
        yield "audio", np.full(SR, 0.1, np.float32)
        # Resumed only after the server's emit() for that chunk returned, so
        # its put_nowait is already scheduled on the event loop.
        self.chunk_queued.set()
        end = time.monotonic() + 10
        while not cancelled() and time.monotonic() < end:
            time.sleep(0.002)


async def serve_stub(monkeypatch, stub):
    """Run the real talker server on 127.0.0.1 with `stub` as its model;
    yields its Realtime URL."""
    monkeypatch.setattr(talker_server, "load_backend", lambda args: stub)
    t = talker_server.Talker(argparse.Namespace())
    async with talker_server.talker_server(t, "127.0.0.1", 0, "commit") as srv:
        port = srv.sockets[0].getsockname()[1]
        yield f"ws://127.0.0.1:{port}/v1/realtime"


@pytest.fixture
async def talker(monkeypatch):
    stub = ChunkedStub()
    async for url in serve_stub(monkeypatch, stub):
        yield url, stub


@pytest.fixture
async def one_chunk_talker(monkeypatch):
    stub = OneChunkStub()
    async for url in serve_stub(monkeypatch, stub):
        yield url, stub


def watch_sends(monkeypatch, hold_first_audio=False):
    """Record every event the server writes; returns (list, an asyncio.Event set
    once the second audio delta has been written, an asyncio.Event set once
    cancel_received has been written, an asyncio.Event set once the pump is
    held in its first_audio timing send).

    hold_first_audio: hold that send until cancel_received has been written
    (see the header)."""
    sent, second, mark, held = [], asyncio.Event(), asyncio.Event(), asyncio.Event()
    real = talker_server.Connection.send

    async def send(self, event):
        if hold_first_audio and event.get("stage") == "first_audio":
            held.set()
            await asyncio.wait_for(mark.wait(), 10)
        await real(self, event)
        sent.append(event)
        if sum(e["type"] == "response.audio.delta" for e in sent) == 2:
            second.set()
        if event.get("stage") == "cancel_received":
            mark.set()

    monkeypatch.setattr(talker_server.Connection, "send", send)
    return sent, second, mark, held


def after_mark(sent):
    """The events written after cancel_received (and the mark's index)."""
    mark = next(i for i, e in enumerate(sent) if e.get("stage") == "cancel_received")
    return mark, sent[mark + 1:]


async def read_until_done(ws):
    async for raw in ws:
        if json.loads(raw)["type"] == "response.done":
            return


async def test_a_chunk_in_flight_at_the_cancel_is_not_audio_after_it(talker, monkeypatch, tmp_path):
    url, stub = talker
    sent, second_written, _, _ = watch_sends(monkeypatch)
    async with websockets.connect(url, max_size=32 * 1024 * 1024) as ws:
        c = test_client.Client(ws)
        await c.expect("session.created")
        real_send = c.send

        async def send(**ev):
            if ev.get("type") == "response.cancel":
                # The client has stamped its cancel; the model now has chunk 2
                # ready and the server writes it before the cancel reaches it.
                stub.second_ready.set()
                await asyncio.wait_for(second_written.wait(), 10)
            await real_send(**ev)

        c.send = send
        t0 = time.monotonic()
        await c.send(type="response.create")
        r = await c.collect(t0, tmp_path / "reply.wav", cancel_after=0.05)
        c.reader.cancel()

    assert r["status"] == "cancelled"
    assert r["cancel_acked"], "the talker sent no cancel_received mark"
    # Chunk 2 left the server before it saw the cancel: in flight, not late.
    assert r["audio_in_flight_s"] == pytest.approx(1.0)
    assert r["audio_after_cancel_s"] == 0.0
    assert r["audio_s"] == pytest.approx(2.0)
    failed = [what for ok, what in test_client.cancel_checks(r, CHECK_ARGS) if not ok]
    assert not failed, failed
    # And the server wrote nothing after its mark: the chunk the stub yielded
    # after the cancel never left it.
    assert stub.late_chunk_yielded.is_set()
    types = [e["type"] for e in sent]
    mark = next(i for i, e in enumerate(sent) if e.get("stage") == "cancel_received")
    assert "response.audio.delta" not in types[mark:]
    assert "response.audio_transcript.delta" not in types[mark:]
    assert types.count("response.audio.delta") == 2
    assert sent[-1]["type"] == "response.done" and sent[-1]["response"]["status"] == "cancelled"
    assert sent[mark]["response_id"] == sent[-1]["response"]["id"]
    # The model's words after the cancel (" there was") were never sent, so
    # they are not in the reply's transcript nor in the conversation: the
    # generate loop stopped at the cancel and did not consume them.
    done = next(e for e in sent if e["type"] == "response.audio_transcript.done")
    assert done["transcript"] == "Once upon a time"
    assert sent[-1]["response"]["output"][0]["content"][0]["transcript"] == "Once upon a time"


async def test_without_the_mark_everything_after_the_cancel_counts(talker, monkeypatch, tmp_path):
    """Another Realtime server (no cancel_received): in flight and late cannot
    be told apart, so the client stays strict and the in-flight chunk fails
    the check, as it did on 2026-11-02."""
    url, stub = talker
    sent, second_written, _, _ = watch_sends(monkeypatch)
    real_cancel = talker_server.Connection.on_response_cancel

    async def cancel_without_mark(self, ev):
        real_send = self.send

        async def drop_mark(event):
            if event.get("stage") != "cancel_received":
                await real_send(event)

        self.send = drop_mark
        try:
            await real_cancel(self, ev)
        finally:
            del self.send

    monkeypatch.setattr(talker_server.Connection, "on_response_cancel", cancel_without_mark)
    async with websockets.connect(url, max_size=32 * 1024 * 1024) as ws:
        c = test_client.Client(ws)
        await c.expect("session.created")
        real_send = c.send

        async def send(**ev):
            if ev.get("type") == "response.cancel":
                stub.second_ready.set()
                await asyncio.wait_for(second_written.wait(), 10)
            await real_send(**ev)

        c.send = send
        t0 = time.monotonic()
        await c.send(type="response.create")
        r = await c.collect(t0, tmp_path / "reply.wav", cancel_after=0.05)
        c.reader.cancel()

    assert not r["cancel_acked"]
    assert r["audio_after_cancel_s"] == pytest.approx(1.0) and r["audio_in_flight_s"] == 0.0
    failed = [what for ok, what in test_client.cancel_checks(r, CHECK_ARGS) if not ok]
    assert len(failed) == 1 and "audio sent after the server received the cancel" in failed[0]


async def test_a_chunk_ready_while_the_first_audio_timing_is_sent_is_not_written(one_chunk_talker, monkeypatch):
    """The pump's pre-write check: the cancel arrives while the pump awaits
    the first_audio timing send, after it took the chunk from the queue (so
    past its queue-drop check). The chunk must not follow the mark."""
    url, stub = one_chunk_talker
    sent, _, _, held = watch_sends(monkeypatch, hold_first_audio=True)
    async with websockets.connect(url, max_size=32 * 1024 * 1024) as ws:
        await ws.send(json.dumps({"type": "response.create"}))
        # The pump took the chunk, passed its queue-drop check (no cancel
        # yet) and is suspended in the first_audio send: cancel now.
        await asyncio.wait_for(held.wait(), 10)
        await ws.send(json.dumps({"type": "response.cancel"}))
        await asyncio.wait_for(read_until_done(ws), 10)

    mark, later = after_mark(sent)
    later_types = [e["type"] for e in later]
    # Precondition: the pump was past its queue check when the cancel came.
    assert any(e.get("stage") == "first_audio" for e in later)
    assert "response.audio.delta" not in later_types, later_types
    assert [e["type"] for e in sent].count("response.audio.delta") == 0
    assert sent[-1]["type"] == "response.done" and sent[-1]["response"]["status"] == "cancelled"


async def test_a_chunk_queued_before_the_cancel_is_dropped_by_the_pump(one_chunk_talker, monkeypatch):
    """The pump's queue-drop check: the model thread queued a chunk before
    on_response_cancel set the cancel, and the pump had not taken it yet. The
    pump must drop it: no delta, and no first_audio timing for audio that was
    never sent, after the mark."""
    url, stub = one_chunk_talker
    sent, _, mark_written, _ = watch_sends(monkeypatch)
    real_flush = talker_server.Connection.flush_timings
    holds = []

    async def flush_timings(self, **extra):
        # The reply's first queue entry ("outbox", from Talker.generate):
        # hold the pump here until the cancel has been handled.
        if "response_id" in extra and not mark_written.is_set():
            holds.append(extra["response_id"])
            await asyncio.wait_for(mark_written.wait(), 10)
        await real_flush(self, **extra)

    monkeypatch.setattr(talker_server.Connection, "flush_timings", flush_timings)
    async with websockets.connect(url, max_size=32 * 1024 * 1024) as ws:
        await ws.send(json.dumps({"type": "response.create"}))
        # The model thread has queued its chunk (behind the held outbox
        # entry), and the cancel is not set yet: cancel now.
        assert await asyncio.to_thread(stub.chunk_queued.wait, 10)
        await ws.send(json.dumps({"type": "response.cancel"}))
        await asyncio.wait_for(read_until_done(ws), 10)

    assert len(holds) == 1, "the pump was not held at its first queue entry"
    mark, later = after_mark(sent)
    later_types = [e["type"] for e in later]
    assert "response.audio.delta" not in later_types, later_types
    stages = [e.get("stage") for e in sent]
    assert "first_audio" not in stages, "a first_audio time was reported for audio never sent"
    assert sent[-1]["type"] == "response.done" and sent[-1]["response"]["status"] == "cancelled"
