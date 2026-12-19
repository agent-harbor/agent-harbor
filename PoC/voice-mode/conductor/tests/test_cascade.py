# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-D1.4: the cascaded talker (cascade.py): STT -> a chat model -> TTS,
behind the conductor's talker interface, so the conductor runs it exactly as
it runs the speech-to-speech talker.

Doubles, and why each is justified: the three services are local aiohttp
stubs that speak the same OpenAI-style HTTP the real ones do
(POST /v1/audio/transcriptions, /v1/chat/completions with server-sent
events, /v1/audio/speech returning raw PCM). The real ones run on the GPU
servers, which no automated test may use; what is under test is the talker's
event stream, its pipelining, cancel, and what it sends, all of which the
stubs record. Nothing is played.
"""

import asyncio
import json

import pytest
from aiohttp import web
from aiohttp.test_utils import TestServer

from cascade import CascadedTalker

PCM_PER_CHAR = 480  # bytes of 24 kHz PCM16 the TTS stub returns per character (10 ms)


class Stubs:
    def __init__(self, heard="What failed?", reply="It was the test step. Let me check the rest.",
                 tts_delay=0.0, chat_delay=0.0, sample=b"\x01\x00", chat_failures=0, stt_failures=0):
        """`sample`: the one 16-bit sample the TTS stub repeats; a loud one (b"\x00\x40")
        is audible to the conductor (its --audible-rms), the default is not."""
        self.heard, self.reply, self.sample = heard, reply, sample
        self.chat_failures = chat_failures  # the first N chat requests answer 500
        self.stt_failures = stt_failures  # the first N transcription requests answer 503
        self.tts_delay, self.chat_delay = tts_delay, chat_delay
        self.stt_bodies, self.chat_bodies, self.tts_texts = [], [], []

    async def stt(self, request):
        data = await request.post()
        self.stt_bodies.append({k: (v if isinstance(v, str) else "<file>") for k, v in data.items()})
        if self.stt_failures > 0:
            self.stt_failures -= 1
            return web.Response(status=503, text="speech service unavailable")
        return web.json_response({"text": self.heard})

    async def chat(self, request):
        body = await request.json()
        self.chat_bodies.append(body)
        if self.chat_failures > 0:
            self.chat_failures -= 1
            return web.Response(status=500, text="model unavailable")
        resp = web.StreamResponse(headers={"Content-Type": "text/event-stream"})
        await resp.prepare(request)
        for word in self.reply.split(" "):
            await asyncio.sleep(self.chat_delay)
            chunk = {"choices": [{"delta": {"content": word + " "}}]}
            await resp.write(f"data: {json.dumps(chunk)}\n\n".encode())
        await resp.write(b"data: [DONE]\n\n")
        return resp

    async def tts(self, request):
        body = await request.json()
        self.tts_texts.append(body["input"])
        assert body["response_format"] == "pcm"
        resp = web.StreamResponse(headers={"Content-Type": "audio/pcm"})
        await resp.prepare(request)
        pcm = self.sample * (PCM_PER_CHAR // 2) * len(body["input"])
        for i in range(0, len(pcm), 4801):  # odd-sized chunks: the talker keeps samples whole
            await asyncio.sleep(self.tts_delay)
            await resp.write(pcm[i:i + 4801])
        return resp

    async def __aenter__(self):
        app = web.Application()
        app.router.add_post("/v1/audio/transcriptions", self.stt)
        app.router.add_post("/v1/chat/completions", self.chat)
        app.router.add_post("/v1/audio/speech", self.tts)
        self.server = TestServer(app)
        await self.server.start_server()
        base = str(self.server.make_url("")).rstrip("/")
        self.talker = CascadedTalker(stt_url=base, llm_url=f"{base}/v1", tts_url=f"{base}/v1",
                                     instructions="You are Harbor.")
        await self.talker.connect()
        return self

    async def __aexit__(self, *exc):
        await self.talker.close()
        await self.server.close()


async def collect(talker, until="response_done", timeout=10):
    seen = []
    async with asyncio.timeout(timeout):
        async for ev in talker.events():
            seen.append(ev)
            if ev.kind == until:
                return seen
    raise AssertionError(f"no {until}")


async def test_vuc_d1_cascade_turn_events_match_the_realtime_talker():
    async with Stubs() as s:
        t = s.talker
        await t.begin_user_audio()
        await t.append(b"\0\0" * 16000)  # 1 s of 16 kHz
        await t.commit_and_respond()
        seen = await collect(t)
        kinds = [e.kind for e in seen if e.kind != "ready"]  # "ready": connected, as RealtimeTalker reports it
        assert kinds[0] == "committed" and "response_started" in kinds and kinds[-1] == "response_done"
        assert seen[-1].status == "completed"
        rid = next(e.response_id for e in seen if e.kind == "response_started")
        audio = [e for e in seen if e.kind == "audio"]
        assert audio and all(e.response_id == rid and len(e.audio) % 2 == 0 for e in audio)
        text = "".join(e.text for e in seen if e.kind == "transcript")
        assert text.split() == s.reply.split()
        # Sentence by sentence: the first sentence's audio does not wait for the whole reply.
        assert s.tts_texts == ["It was the test step.", "Let me check the rest."]
        assert sum(len(e.audio) for e in audio) == PCM_PER_CHAR * sum(len(x) for x in s.tts_texts)
        # The chat model got the instructions and the user's transcribed words, thinking off.
        body = s.chat_bodies[0]
        assert body["stream"] is True
        assert body["messages"][0] == {"role": "system", "content": "You are Harbor."}
        assert body["messages"][-1] == {"role": "user", "content": "What failed?"}
        assert body["chat_template_kwargs"] == {"enable_thinking": False}


async def test_vuc_d1_cascade_system_items_reach_the_model_as_notes():
    async with Stubs() as s:
        t = s.talker
        await t.inject_text("[call brief] Fixture summary.", role="system", respond=False)
        await t.inject_text("[call opens] Speak first.", role="system", respond=True)
        await collect(t)
        messages = s.chat_bodies[0]["messages"]
        # Only one system message, first: later system items become notes in user turns,
        # as the speech-to-speech talker prefills them ("(System note: ...)").
        assert [m["role"] for m in messages].count("system") == 1
        assert messages[1:] == [
            {"role": "user", "content": "(System note: [call brief] Fixture summary.)\n"
                                        "(System note: [call opens] Speak first.)"}]
        await t.inject_text("[from the agent] The test step timed out.", role="system", respond=True)
        await collect(t)
        last = s.chat_bodies[1]["messages"]
        assert last[-2]["role"] == "assistant" and last[-2]["content"] == s.reply
        assert last[-1] == {"role": "user", "content": "(System note: [from the agent] The test step timed out.)"}


async def test_vuc_d1_cascade_cancel_stops_audio_at_once():
    async with Stubs(tts_delay=0.05) as s:
        t = s.talker
        await t.inject_text("hello", role="user", respond=True)
        seen = []
        async with asyncio.timeout(10):
            async for ev in t.events():
                seen.append(ev)
                if ev.kind == "audio":
                    await t.cancel()
                if ev.kind == "response_done":
                    break
        assert seen[-1].status == "cancelled"
        after = seen[[e.kind for e in seen].index("audio") + 1:]
        audio_after_cancel = [e for e in after if e.kind == "audio"]
        assert len(audio_after_cancel) == 0
        # What the model said so far stays in the conversation.
        await t.inject_text("again", role="user", respond=True)
        await collect(t)
        assert s.chat_bodies[1]["messages"][-2]["role"] == "assistant"


async def test_vuc_d1_cascade_refuses_a_second_response_like_realtime():
    async with Stubs(chat_delay=0.05) as s:
        t = s.talker
        await t.inject_text("hello", role="user", respond=True)
        await t.respond()
        seen = await collect(t)
        errors = [e for e in seen if e.kind == "error"]
        assert errors and "active response" in errors[0].text
        assert sum(e.kind == "response_started" for e in seen) == 1


async def test_vuc_d1_cascade_empty_turn_gets_no_model_call():
    async with Stubs(heard="") as s:
        t = s.talker
        await t.begin_user_audio()
        await t.commit_and_respond()
        seen = await collect(t)
        assert seen[-1].kind == "response_done" and seen[-1].status == "completed"
        assert s.chat_bodies == [] and not any(e.kind == "audio" for e in seen)


@pytest.mark.parametrize("text, sentences", [
    ("One. Two? Three!", ["One.", "Two?", "Three!"]),
    ("Version 0.9 is out. Next.", ["Version 0.9 is out.", "Next."]),
    ("No end", ["No end"]),
])
def test_vuc_d1_cascade_sentences(text, sentences):
    from cascade import SentenceSplitter

    split = SentenceSplitter()
    out = []
    for ch in text:
        out += split.push(ch)
    out += split.flush()
    assert out == sentences


async def test_vuc_d1_cascade_warm_primes_the_models_prefix_and_tts_without_a_reply():
    """Window 2: the cascade's first reply took 17-26 s, cold. Warming while the
    call rings sends the exact prefix the opening will send (the instructions,
    then the brief as a note), for one token, and wakes TTS; nothing is spoken."""
    async with Stubs() as s:
        t = s.talker
        await t.inject_text("[call brief] Fixture summary.", role="system", respond=False)
        timing = await t.warm()
        assert set(timing) >= {"llm_secs", "tts_secs"} and "error" not in timing
        warm = s.chat_bodies[0]
        assert warm["max_tokens"] == 1 and warm["stream"] is False and warm.get("cache_prompt") is True
        assert warm["messages"] == [{"role": "system", "content": "You are Harbor."},
                                    {"role": "user", "content": "(System note: [call brief] Fixture summary.)"}]
        assert len(s.tts_texts) == 1
        assert t.queue.empty() or all(e.kind in ("ready", "item_created") for e in list(t.queue._queue))
        # The opening's request starts with the warmed prefix.
        await t.inject_text("[call opens] Speak first.", role="system", respond=True)
        await collect(t)
        opening = s.chat_bodies[1]["messages"]
        assert opening[0] == warm["messages"][0]
        assert opening[1]["content"].startswith(warm["messages"][1]["content"])


async def test_vuc_d1_cascade_warm_failure_is_reported_not_raised():
    t = CascadedTalker(stt_url="http://127.0.0.1:9", llm_url="http://127.0.0.1:9/v1",
                       tts_url="http://127.0.0.1:9/v1", instructions="x")
    await t.connect()
    try:
        timing = await t.warm()
        assert "error" in timing
    finally:
        await t.close()


async def test_q17_a_a_prepared_reply_is_made_unheard_and_replayed_in_order_on_release():
    """Question 17, A (approved 2026-11-28): the opening's words and speech are made while
    the call rings and play the instant it is answered. prepare_response() makes the reply
    with no event reaching the conductor; release_prepared() replays its events in order,
    and the conversation holds the opening as the talker's own first turn."""
    async with Stubs() as s:
        t = s.talker
        await t.inject_text("[call brief] Fixture summary.", role="system", respond=False)
        await t.inject_text("[call opens] Speak first.", role="system", respond=False)
        while not t.queue.empty():
            t.queue.get_nowait()  # item_created, ready: not the reply's
        await t.prepare_response()
        async with asyncio.timeout(10):
            while not t.prepared_done():
                await asyncio.sleep(0.01)
        assert t.queue.empty()  # nothing was heard while it rang
        assert s.tts_texts == ["It was the test step.", "Let me check the rest."]
        assert t.messages[-1] == {"role": "assistant", "content": s.reply}
        assert await t.release_prepared() is True
        seen = await collect(t)
        kinds = [e.kind for e in seen]
        assert kinds[0] == "response_started" and kinds[-1] == "response_done" and "audio" in kinds
        assert "".join(e.text for e in seen if e.kind == "transcript").split() == s.reply.split()
        assert sum(len(e.audio) for e in seen if e.kind == "audio") == PCM_PER_CHAR * len("".join(s.tts_texts))
        assert await t.release_prepared() is False  # once only
        # The next reply continues the conversation after the opening.
        await t.inject_text("[from the agent] More.", role="system", respond=True)
        await collect(t)
        assert s.chat_bodies[-1]["messages"][-2] == {"role": "assistant", "content": s.reply}


async def test_q17_a_a_reply_released_while_still_being_made_goes_on_live():
    """Answered before the opening is fully made: what exists is replayed, the rest is live."""
    async with Stubs(tts_delay=0.05) as s:
        t = s.talker
        await t.inject_text("[call opens] Speak first.", role="system", respond=False)
        while not t.queue.empty():
            t.queue.get_nowait()
        await t.prepare_response()
        await asyncio.sleep(0.05)
        assert not t.prepared_done()
        assert await t.release_prepared() is True
        seen = await collect(t)
        assert seen[0].kind == "response_started" and seen[-1].kind == "response_done"
        assert seen[-1].status == "completed"
        assert sum(len(e.audio) for e in seen if e.kind == "audio") == PCM_PER_CHAR * len("".join(s.tts_texts))


async def test_q17_a_nothing_prepared_releases_nothing():
    async with Stubs() as s:
        assert await s.talker.release_prepared() is False
        assert s.talker.prepared_done() is False


async def test_q17_a_a_prepared_reply_that_failed_is_made_again_live_on_release():
    """The opening could not be made ahead (the model failed while it rang): the answer
    still opens the call, with the opening made live from the same conversation."""
    async with Stubs(chat_failures=1) as s:
        t = s.talker
        await t.inject_text("[call opens] Speak first.", role="system", respond=False)
        while not t.queue.empty():
            t.queue.get_nowait()
        await t.prepare_response()
        async with asyncio.timeout(10):
            while not t.prepared_done():
                await asyncio.sleep(0.01)
        assert t.prepared_failed() and t.queue.empty()
        assert await t.release_prepared() is True
        seen = await collect(t)
        assert seen[-1].status == "completed" and any(e.kind == "audio" for e in seen)
        assert not any(e.kind == "error" for e in seen)  # the failed attempt stays unheard
        notes = [m for m in s.chat_bodies[-1]["messages"] if "[call opens]" in m["content"]]
        assert len(notes) == 1  # the opening's note once, not twice
