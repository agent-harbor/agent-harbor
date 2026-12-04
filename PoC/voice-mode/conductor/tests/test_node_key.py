# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""IN4: the inference node's key (node_auth.py). Once the node serves STT
(8771) and TTS (8772) on gpu-server-002, every request to it, health probes
included, carries `Authorization: Bearer <key>`; a request to any other host
never does. The key is the dev-credentials file
`inference-node-gpu-server-002-key` (set agent-harbor-voice); while it is
absent no header is sent, so nothing changes before the cut-over
(inference-node's answers of 2026-11-30).

Doubles, and why each is justified: the node and the chat model are local
aiohttp stubs speaking the same OpenAI-style HTTP the real services do, and
recording each request's Authorization header. The real node is on a GPU
server no automated test may use. The node's host name is the stubs' own
(`localhost`) in place of gpu-server-002's, which is what NodeAuth's `hosts`
is for; the chat model is reached as 127.0.0.1, a different host, to prove
the key does not leak to it. The credentials directory is a temporary one,
named by the variable the policy defines, so no real key is read.
"""

import asyncio
import os

import pytest
from aiohttp import web
from aiohttp.test_utils import TestServer

import host_load
from cascade import CascadedTalker
from dev_credentials import CredentialError
from node_auth import KEY_FILE, NODE_HOST, NodeAuth, NodeKeyError
from stt import HttpSTT

KEY = "k3y-0123456789abcdef"
NODE = "localhost"


def creds(tmp_path, content=None, mode=0o600):
    """A credentials directory, with the node key file in it when `content` is given."""
    d = tmp_path / "creds"
    d.mkdir(mode=0o700)
    if content is not None:
        f = d / KEY_FILE
        f.write_text(content)
        os.chmod(f, mode)
    return {"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": str(d)}


# -- which requests carry the key ----------------------------------------------

def test_the_key_goes_only_to_the_node_host():
    auth = NodeAuth(KEY)
    bearer = {"Authorization": f"Bearer {KEY}"}
    for url in (f"http://{NODE_HOST}:8771/v1/audio/transcriptions", f"http://{NODE_HOST}:8772/v1",
                f"http://{NODE_HOST.upper()}:8769/health", f"ws://{NODE_HOST}:8770/", f"https://{NODE_HOST}/x"):
        assert auth.headers(url) == bearer, url
    for url in ("http://127.0.0.1:8771/v1", "http://gpu-server-001.home.arpa:8771/v1",
                f"http://{NODE_HOST}.evil.example:8771/v1", f"http://evil.example/{NODE_HOST}",
                f"http://evil.example/?h={NODE_HOST}", f"http://{NODE_HOST}@evil.example:8771/v1",
                "https://api.openai.com/v1", "not a url", ""):
        assert auth.headers(url) == {}, url


def test_no_key_no_header():
    auth = NodeAuth(None)
    assert auth.headers(f"http://{NODE_HOST}:8771/v1") == {}
    assert auth.applies(f"http://{NODE_HOST}:8771/v1")  # still the node: a 401 from it is explained


def test_the_key_is_read_from_the_credentials_file(tmp_path):
    auth = NodeAuth.from_credentials(env=creds(tmp_path, KEY + "\n"))
    assert auth.headers(f"http://{NODE_HOST}:8772/v1/audio/speech") == {"Authorization": f"Bearer {KEY}"}


def test_a_missing_key_file_sends_nothing(tmp_path):
    auth = NodeAuth.from_credentials(env=creds(tmp_path))
    assert auth.key is None
    assert auth.headers(f"http://{NODE_HOST}:8771/v1") == {}


@pytest.mark.parametrize("content,mode,why", [(KEY, 0o644, "readable by group or others"), ("\n", 0o600, "empty")])
def test_an_unsafe_or_empty_key_file_stops_with_the_path_named(tmp_path, content, mode, why):
    env = creds(tmp_path, content, mode)
    with pytest.raises(CredentialError) as e:
        NodeAuth.from_credentials(env=env)
    assert why in str(e.value) and KEY_FILE in str(e.value)
    assert KEY not in str(e.value)


def test_clients_read_the_key_by_default(tmp_path, monkeypatch):
    for k, v in creds(tmp_path, KEY).items():
        monkeypatch.setenv(k, v)
    assert HttpSTT(f"http://{NODE_HOST}:8771").node_auth.key == KEY
    talker = CascadedTalker(stt_url=f"http://{NODE_HOST}:8771", llm_url="http://127.0.0.1:1/v1",
                            tts_url=f"http://{NODE_HOST}:8772/v1", instructions="x")
    assert talker.node_auth.key == KEY


# -- the clients, against stubs -------------------------------------------------

class Node:
    """STT, TTS and /health, recording the Authorization header of each request.
    `require`: answer 401 unless the header carries this key, as the node does."""

    def __init__(self, require=None):
        self.require = require
        self.seen = []  # (path, Authorization or None)

    def _gate(self, request):
        auth = request.headers.get("Authorization")
        self.seen.append((request.path, auth))
        if self.require is not None and auth != f"Bearer {self.require}":
            raise web.HTTPUnauthorized(text="missing or wrong key", headers={"WWW-Authenticate": "Bearer"})

    async def stt(self, request):
        self._gate(request)
        await request.post()
        return web.json_response({"text": "What failed?"})

    async def tts(self, request):
        self._gate(request)
        body = await request.json()
        return web.Response(body=b"\x01\x00" * 240 * len(body["input"]), content_type="audio/pcm")

    async def health(self, request):
        self._gate(request)
        return web.json_response({"status": "ok", "clients": 0})

    def app(self):
        app = web.Application()
        app.router.add_post("/v1/audio/transcriptions", self.stt)
        app.router.add_post("/v1/audio/speech", self.tts)
        app.router.add_get("/health", self.health)
        return app


class Chat:
    def __init__(self):
        self.seen = []

    async def chat(self, request):
        self.seen.append(request.headers.get("Authorization"))
        body = await request.json()
        if not body.get("stream"):
            return web.json_response({"choices": [{"message": {"content": "."}}]})
        resp = web.StreamResponse(headers={"Content-Type": "text/event-stream"})
        await resp.prepare(request)
        await resp.write(b'data: {"choices": [{"delta": {"content": "It was the test step."}}]}\n\n')
        await resp.write(b"data: [DONE]\n\n")
        return resp

    def app(self):
        app = web.Application()
        app.router.add_post("/v1/chat/completions", self.chat)
        return app


async def served(app):
    server = TestServer(app, host="127.0.0.1", port=0)
    await server.start_server()
    return server


async def cascade_call(node, auth):
    """One warm-up, one heard turn and one spoken reply through a cascade whose STT
    and TTS are the node (reached as `localhost`) and whose chat model is not."""
    chat = Chat()
    ns, cs = await served(node.app()), await served(chat.app())
    talker = CascadedTalker(stt_url=f"http://{NODE}:{ns.port}", llm_url=f"http://127.0.0.1:{cs.port}/v1",
                            tts_url=f"http://{NODE}:{ns.port}/v1", instructions="Be brief.", node_auth=auth)
    try:
        await talker.connect()
        warmed = await talker.warm()
        heard = await talker.stt.transcribe(b"\x00\x00" * 8000)
        return warmed, heard, chat
    finally:
        await talker.close()
        await ns.close()
        await cs.close()


async def test_every_stt_and_tts_request_to_the_node_carries_the_key():
    node = Node(require=KEY)
    warmed, heard, chat = await cascade_call(node, NodeAuth(KEY, hosts=(NODE,)))
    assert "error" not in warmed and heard == "What failed?"
    paths = sorted({p for p, _ in node.seen})
    assert paths == ["/v1/audio/speech", "/v1/audio/transcriptions"]
    assert all(a == f"Bearer {KEY}" for _, a in node.seen)
    assert chat.seen and all(a is None for a in chat.seen)  # the chat model is another host


async def test_the_spoken_reply_carries_the_key():
    node, chat = Node(require=KEY), Chat()
    ns, cs = await served(node.app()), await served(chat.app())
    talker = CascadedTalker(stt_url=f"http://{NODE}:{ns.port}", llm_url=f"http://127.0.0.1:{cs.port}/v1",
                            tts_url=f"http://{NODE}:{ns.port}/v1", instructions="Be brief.",
                            node_auth=NodeAuth(KEY, hosts=(NODE,)))
    try:
        await talker.connect()
        await talker.inject_text("What failed?", role="user")
        await asyncio.wait_for(talker.active, 10)
        spoken = [a for p, a in node.seen if p == "/v1/audio/speech"]
        assert spoken and all(a == f"Bearer {KEY}" for a in spoken)
        assert chat.seen and all(a is None for a in chat.seen)
    finally:
        await talker.close()
        await ns.close()
        await cs.close()


async def test_no_key_file_sends_no_header_and_works_as_today():
    node = Node()  # today's services: no key required
    warmed, heard, _ = await cascade_call(node, NodeAuth(None, hosts=(NODE,)))
    assert "error" not in warmed and heard == "What failed?"
    assert node.seen and all(a is None for _, a in node.seen)


async def test_a_refused_key_is_a_clear_error_not_a_hang():
    node = Node(require="the-node's-real-key")
    with pytest.raises(NodeKeyError) as e:
        await cascade_call(node, NodeAuth(KEY, hosts=(NODE,)))
    assert "the inference node refused the key" in str(e.value)
    assert KEY_FILE in str(e.value) and KEY not in str(e.value)


async def test_a_missing_key_against_the_keyed_node_names_the_file():
    node = Node(require=KEY)
    ns = await served(node.app())
    stt = HttpSTT(f"http://{NODE}:{ns.port}", node_auth=NodeAuth(None, hosts=(NODE,)))
    try:
        with pytest.raises(NodeKeyError) as e:
            await stt.transcribe(b"\x00\x00" * 8000)
        assert "needs its key" in str(e.value) and KEY_FILE in str(e.value)
    finally:
        await stt.close()
        await ns.close()


async def test_the_warm_up_reports_a_refused_key():
    node = Node(require="the-node's-real-key")
    chat = Chat()
    ns, cs = await served(node.app()), await served(chat.app())
    talker = CascadedTalker(stt_url=f"http://{NODE}:{ns.port}", llm_url=f"http://127.0.0.1:{cs.port}/v1",
                            tts_url=f"http://{NODE}:{ns.port}/v1", instructions="Be brief.",
                            node_auth=NodeAuth(KEY, hosts=(NODE,)))
    try:
        await talker.connect()
        warmed = await talker.warm()
        assert "the inference node refused the key" in warmed["error"]
    finally:
        await talker.close()
        await ns.close()
        await cs.close()


async def test_health_samples_of_the_node_carry_the_key():
    node = Node(require=KEY)
    ns = await served(node.app())
    try:
        got = await host_load.http_get(f"http://{NODE}:{ns.port}/health", node_auth=NodeAuth(KEY, hosts=(NODE,)))
        assert got["status"] == "ok"
        assert node.seen == [("/health", f"Bearer {KEY}")]
    finally:
        await ns.close()
