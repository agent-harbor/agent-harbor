# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Gemini Live adapter against a mock server replaying a recorded-style exchange.

Doubles, and why each is justified:
- mock_server() replaces Google's Gemini Live endpoint with a scripted
  WebSocket server on 127.0.0.1. What is under test is GeminiTalker's
  translation between Gemini's BidiGenerateContent messages and the
  conductor's talker events: the setup message, realtime input, text
  injection, interruption and transcripts. The real endpoint needs an API key
  and network, costs money per call and answers nondeterministically, so it
  cannot pin down which frames the adapter must send and accept. Each script
  replays the message shapes of a recorded exchange, including binary frames
  as Gemini sends them. The live endpoint is exercised by test_live_cloud.py
  when GEMINI_API_KEY is set.
- The same scripted server records the WebSocket handshake request (its path
  and x-goog-api-key header) as Google's endpoint would receive it, to check
  that a key goes only in the header and never in the URL (VMP-M8), and that
  no header is sent without a key. Only the handshake is under test there, so
  no recorded exchange is needed; the key is a fixed non-secret string.
- test_a_split_turn_gets_the_reply_to_its_last_part runs the real Conductor
  on that mock with test_conductor's ScriptedDetector and FakeSTT (their
  justification is test_conductor.py's header: exact turn boundaries, no
  transcription under test). The mock answers only the last activity of a
  split turn, as Gemini Live did in the 2026-11-16 bench (VMP-M8).
"""

import asyncio
import base64
import json

from talkers import GeminiTalker

AUDIO = base64.b64encode(b"\x01\x00" * 2400).decode()  # 0.1 s at 24 kHz


async def mock_server(script):
    """script(ws, received) drives one connection; returns (server, url, received)."""
    from websockets.asyncio.server import serve

    received = []

    async def handler(ws):
        await script(ws, received)

    server = await serve(handler, "127.0.0.1", 0)
    return server, f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}", received


async def collect(talker, until_kind, n=1, timeout=5):
    seen = []
    async with asyncio.timeout(timeout):
        async for ev in talker.events():
            seen.append(ev)
            if sum(e.kind == until_kind for e in seen) >= n:
                return seen


async def test_setup_turn_and_transcript():
    async def script(ws, received):
        received.append(json.loads(await ws.recv()))
        await ws.send(json.dumps({"setupComplete": {}}).encode())  # Gemini sends binary frames
        while True:
            m = json.loads(await ws.recv())
            received.append(m)
            if "activityEnd" in m.get("realtimeInput", {}):
                break
        await ws.send(json.dumps({"serverContent": {"inputTranscription": {"text": "Hi there"}}}))
        await ws.send(json.dumps({"serverContent": {"modelTurn": {"parts": [
            {"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": AUDIO}}]}}}))
        await ws.send(json.dumps({"serverContent": {"outputTranscription": {"text": "Hello! "}}}))
        await ws.send(json.dumps({"serverContent": {"outputTranscription": {"text": "How can I help?"}}}))
        await ws.send(json.dumps({"serverContent": {"generationComplete": True}}))
        await ws.send(json.dumps({"serverContent": {"turnComplete": True}}))
        await ws.wait_closed()

    server, url, received = await mock_server(script)
    talker = GeminiTalker(instructions="be brief", url=url, voice="Kore")
    await talker.connect()
    setup = received[0]["setup"]
    assert setup["model"].startswith("models/")
    assert setup["realtimeInputConfig"]["automaticActivityDetection"]["disabled"] is True
    assert setup["systemInstruction"]["parts"][0]["text"] == "be brief"
    assert setup["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"] == "Kore"
    assert "outputAudioTranscription" in setup
    # The conductor records talker.session in its report (meta.talker_session): the setup, never the
    # instructions (VMP-M8: a Gemini run failed with AttributeError when GeminiTalker had no session).
    assert talker.session == {"model": setup["model"], "voice": "Kore", "response_modalities": ["AUDIO"]}
    assert "be brief" not in json.dumps(talker.session)

    await talker.begin_user_audio()
    await talker.append(b"\x00\x00" * 320)
    await talker.commit_and_respond()
    seen = await collect(talker, "response_done")
    kinds = [e.kind for e in seen]
    assert kinds == ["ready", "user_transcript", "response_started", "audio", "transcript", "transcript",
                     "response_done"]
    assert seen[-1].status == "completed"
    assert "".join(e.text for e in seen if e.kind == "transcript") == "Hello! How can I help?"
    assert len(seen[3].audio) == 4800
    rt = [m["realtimeInput"] for m in received[1:]]
    assert "activityStart" in rt[0]
    assert rt[1]["audio"]["mimeType"] == "audio/pcm;rate=16000"
    assert "activityEnd" in rt[2]
    await talker.close()
    server.close()


async def test_note_injection_and_interruption():
    async def script(ws, received):
        received.append(json.loads(await ws.recv()))
        await ws.send(json.dumps({"setupComplete": {}}))
        received.append(json.loads(await ws.recv()))  # the note
        await ws.send(json.dumps({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"data": AUDIO}}]}}}))
        received.append(json.loads(await ws.recv()))  # activityStart: the user barges in
        await ws.send(json.dumps({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"data": AUDIO}}]}}}))
        await ws.send(json.dumps({"serverContent": {"interrupted": True}}))
        await ws.wait_closed()

    server, url, received = await mock_server(script)
    talker = GeminiTalker(instructions="x", url=url)
    await talker.connect()
    await talker.inject_text("[from the agent] Five repositories.", role="system")
    seen = await collect(talker, "audio")
    await talker.cancel()
    await talker.begin_user_audio()
    seen += await collect(talker, "response_done")
    await asyncio.sleep(0.2)
    note = received[1]["clientContent"]
    assert note["turnComplete"] is True
    assert note["turns"][0]["role"] == "user"
    assert note["turns"][0]["parts"][0]["text"].startswith("[from the agent]")
    done = [e for e in seen if e.kind == "response_done"]
    assert len(done) == 1 and done[0].status == "cancelled"
    # The audio sent after the interruption is dropped, and "interrupted" does not end a second response.
    assert sum(e.kind == "audio" for e in seen) == 1
    assert talker.queue.empty()
    await talker.close()
    server.close()


async def test_api_key_goes_in_the_header_not_the_url():
    """VMP-M8: the key is supplied at run time and must never reach a URL,
    which handshake errors and logs repeat. The mock records the handshake
    request as Google's endpoint would receive it."""
    key = "test-key-not-a-secret"

    async def script(ws, received):
        received.append({"path": ws.request.path, "key": ws.request.headers.get("x-goog-api-key")})
        received.append(json.loads(await ws.recv()))
        await ws.send(json.dumps({"setupComplete": {}}))
        await ws.wait_closed()

    server, url, received = await mock_server(script)
    talker = GeminiTalker(instructions="x", url=url + "/ws/live", api_key=key)
    await talker.connect()
    handshake = received[0]
    assert handshake["key"] == key
    assert key not in handshake["path"]
    assert "key=" not in handshake["path"]
    assert "setup" in received[1]
    await talker.close()
    server.close()


async def test_no_key_sends_no_key_header(monkeypatch):
    """Without a key (none given, none in the environment) the handshake
    carries no x-goog-api-key header at all: the adapter must not send an
    empty or placeholder key. The negative control for the test above."""
    monkeypatch.delenv("GEMINI_API_KEY", raising=False)
    monkeypatch.delenv("GOOGLE_API_KEY", raising=False)

    async def script(ws, received):
        received.append({"path": ws.request.path, "key": ws.request.headers.get("x-goog-api-key")})
        received.append(json.loads(await ws.recv()))
        await ws.send(json.dumps({"setupComplete": {}}))
        await ws.wait_closed()

    server, url, received = await mock_server(script)
    talker = GeminiTalker(instructions="x", url=url + "/ws/live")
    assert talker.api_key is None
    await talker.connect()
    assert received[0]["key"] is None
    assert "key=" not in received[0]["path"]
    assert "setup" in received[1]
    await talker.close()
    server.close()


async def test_a_split_turn_gets_the_reply_to_its_last_part():
    """A turn split at a pause (activityEnd, then activityStart as the user goes
    on): Gemini Live answers only the last part. The conductor must pair that
    reply with the last part's request, not cancel it as the first part's
    stale reply (VMP-M8, 2026-11-16: the bench's long utterance got no audible
    reply until this was fixed)."""
    import io

    from audio_io import FRAME_BYTES, ClockOutput
    from brain_client import FakeBrainClient
    from conductor import Conductor, parse_args
    from test_conductor import FakeSTT, ScriptedDetector, until
    from timeline import Timeline

    async def script(ws, received):
        received.append(json.loads(await ws.recv()))
        await ws.send(json.dumps({"setupComplete": {}}))
        ends = 0
        while ends < 2:  # nothing is answered before the second part ends
            m = json.loads(await ws.recv())
            received.append(m)
            ends += "activityEnd" in m.get("realtimeInput", {})
        loud = base64.b64encode((3000).to_bytes(2, "little", signed=True) * 2400).decode()  # audible, 0.1 s
        await ws.send(json.dumps({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"data": loud}}]}}}))
        await ws.send(json.dumps({"serverContent": {"outputTranscription": {"text": "Sure."}}}))
        await ws.send(json.dumps({"serverContent": {"turnComplete": True}}))
        await ws.wait_closed()

    server, url, received = await mock_server(script)
    talker = GeminiTalker(instructions="x", url=url)
    await talker.connect()
    tl = Timeline(out=io.StringIO())
    args = parse_args(["--input-wav", "x.wav", "--brain", "none"])
    c = Conductor(args, talker, FakeSTT(["look at the conductor", "and tell me"]), FakeBrainClient([], delay=0.0),
                  tl, ScriptedDetector({0: "start", 20: "end", 25: "start", 45: "end"}))
    clock = ClockOutput(c.player)
    clock.start()
    task = asyncio.create_task(c.talker_loop())
    try:
        for _ in range(60):
            await c.on_frame(bytes(FRAME_BYTES))
            await asyncio.sleep(0.01)
        await until(lambda: any(e["stage"] == "talker_first_audible_audio" for e in c.log), "an audible reply")
    finally:
        clock.stop()
        task.cancel()
        await talker.close()
        server.close()
    created = [e for e in c.log if e["stage"] == "talker_response_created"]
    assert [(e["turn"], e["kind"]) for e in created] == [(2, "reply")]
    # The adapter dropped the first part's id too: the reply carries the second part's, and none is left over.
    assert created[0]["response_id"] == "gemini-resp-2" and not talker._expected
    assert not c.cancelled and not c.requests
    audible = [e for e in c.log if e["stage"] == "talker_first_audible_audio"]
    assert [e["turn"] for e in audible] == [2]
    assert not any("cut off" in line for _, line in tl.events)
