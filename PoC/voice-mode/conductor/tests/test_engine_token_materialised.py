# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The engine endpoint's bearer check as deployed: `call_server.py --engine`
started as its own process, reading `call-engine-token` from the dev-credentials
set agent-harbor-voice (dev_credentials.py), and a hub client that reads the
same file by path, as the hub's `AH_VOICE_ENGINE_TOKEN` is filled from it
(specs/Voice-Channel.md, "The call engine of the product's calls": the bearer
token, approved 2026-11-30 by ZK, call-surfaces q4).

test_engine_endpoint.py checks the endpoint in process with a constant token;
this file checks what it does not: the command line, the file's resolution and
safety checks at start-up, and that the materialised token is the one the
running engine accepts. The tests against the materialised file are skipped on
a host where the dev-credentials module has not placed it (infra
secrets/dev-credentials/agent-harbor-voice, home-switch).

No doubles: a real server process on loopback, real files, a real aiohttp
client. The talker, STT and brain are pointed at nothing, because the endpoints
under test (`GET /engine/talkers` and the WebSocket handshake of
`/engine/calls/{id}`) reach none of them. Nothing is played and no microphone
is opened.

The token is never printed: assertions compare status codes and booleans, and
the server's own output is checked not to contain it.
"""

import asyncio
import os
import socket
import stat
import subprocess
import sys
from pathlib import Path

import aiohttp
import pytest
from aiohttp import WSServerHandshakeError

from dev_credentials import credentials_dir, read_secret

HERE = Path(__file__).resolve().parent.parent
CALL_SERVER = HERE / "call_server.py"
TOKEN_FILE = "call-engine-token"
MATERIALISED = credentials_dir() / TOKEN_FILE
STARTUP_SECS = 60.0

needs_materialised = pytest.mark.skipif(
    not MATERIALISED.exists(),
    reason=f"{MATERIALISED} is not materialised on this host (dev-credentials, home-switch)")


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _argv(port: int) -> list[str]:
    """The engine on loopback with every other service pointed at nothing."""
    return [sys.executable, str(CALL_SERVER), "--engine", "--host", "127.0.0.1", "--port", str(port),
            "--talker", "ws://127.0.0.1:9/", "--stt", "none", "--brain", "none", "--records", "none",
            "--sample-http", "", "--keep-warm-every", "0"]


class Engine:
    """`call_server.py --engine` as a process; its output is kept for the leak check."""

    def __init__(self, env=None):
        self.port = _free_port()
        self.env = dict(os.environ if env is None else env)
        self.proc = None
        self.output = ""

    @property
    def base(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    async def __aenter__(self):
        self.proc = await asyncio.create_subprocess_exec(
            *_argv(self.port), cwd=str(HERE), env=self.env,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT)
        loop = asyncio.get_running_loop()
        deadline = loop.time() + STARTUP_SECS
        async with aiohttp.ClientSession() as http:
            while loop.time() < deadline:
                if self.proc.returncode is not None:
                    break
                try:
                    async with http.get(f"{self.base}/call-demo/health") as resp:
                        if resp.status == 200:
                            return self
                except aiohttp.ClientConnectionError:
                    pass
                await asyncio.sleep(0.2)
        await self.__aexit__()
        raise AssertionError(f"the engine did not start (exit {self.proc.returncode}):\n{self.output[-2000:]}")

    async def __aexit__(self, *exc):
        if self.proc.returncode is None:
            self.proc.terminate()
            try:
                await asyncio.wait_for(self.proc.wait(), 15)
            except asyncio.TimeoutError:
                self.proc.kill()
                await self.proc.wait()
        self.output = (await self.proc.stdout.read()).decode(errors="replace")


def _start_refused(env) -> subprocess.CompletedProcess:
    return subprocess.run(_argv(_free_port()), cwd=str(HERE), env=env, capture_output=True, text=True,
                          timeout=STARTUP_SECS)


# -- start-up: the file decides whether the engine runs -----------------------

def test_engine_refuses_to_start_without_the_token_file(tmp_path):
    env = dict(os.environ, AGENT_HARBOR_VOICE_CREDENTIALS_DIR=str(tmp_path))
    run = _start_refused(env)
    assert run.returncode == 2
    assert f"{tmp_path / TOKEN_FILE}: missing" in run.stderr


def test_engine_refuses_a_token_file_others_can_read(tmp_path):
    secret = "not-the-real-token-" + os.urandom(8).hex()
    f = tmp_path / TOKEN_FILE
    f.write_text(secret + "\n")
    f.chmod(0o644)
    run = _start_refused(dict(os.environ, AGENT_HARBOR_VOICE_CREDENTIALS_DIR=str(tmp_path)))
    assert run.returncode == 2
    assert "readable by group or others" in run.stderr
    leaked = secret in run.stdout + run.stderr
    assert not leaked, "the refusal printed the file's value"  # it names the path only


# -- the materialised token ---------------------------------------------------

@needs_materialised
def test_the_materialised_token_file_is_private():
    st = MATERIALISED.stat()  # through the agenix link, as the server reads it
    assert stat.S_ISREG(st.st_mode)
    assert st.st_mode & 0o077 == 0
    assert MATERIALISED.parent.stat().st_mode & 0o077 == 0
    assert bool(read_secret(TOKEN_FILE))  # non-empty after stripping; a boolean, never the value


@needs_materialised
async def test_the_running_engine_accepts_only_the_materialised_token():
    token = read_secret(TOKEN_FILE)  # the hub's copy, read by path like the server's
    async with Engine() as engine, aiohttp.ClientSession() as http:
        talkers = f"{engine.base}/engine/talkers"
        call = f"{engine.base}/engine/calls/token-check"

        for label, headers in (("no header", {}),
                               ("wrong token", {"Authorization": "Bearer " + "0" * len(token)}),
                               ("token without the scheme", {"Authorization": token}),
                               ("another scheme", {"Authorization": "Basic " + token})):
            async with http.get(talkers, headers=headers) as resp:
                assert resp.status == 401, label
                assert resp.headers.get("WWW-Authenticate") == "Bearer", label
            with pytest.raises(WSServerHandshakeError) as e:
                await http.ws_connect(call, headers=headers)
            assert e.value.status == 401, label

        bearer = {"Authorization": f"Bearer {token}"}
        async with http.get(talkers, headers=bearer) as resp:
            assert resp.status == 200
            listed = await resp.json()
        assert listed and listed[0]["id"] == "cascade"
        ws = await http.ws_connect(call, headers=bearer)
        await ws.close()
    # The server never prints it. Through a boolean, so a failure can't print it either
    # (pytest's assertion rewriting would show both operands of `in`).
    leaked = token in engine.output
    assert not leaked, "the token appears in the engine's output"
