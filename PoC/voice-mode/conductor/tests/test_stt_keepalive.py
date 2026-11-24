# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""HttpSTT drops an idle pooled connection before the speech service closes
it (stt.KEEPALIVE_SECS), so a request sent as the server times the
connection out cannot fail with ServerDisconnectedError (VUC-R6 lost two
requests that way, each 5.0 s after the previous reply).

Double, and why: a local aiohttp server stands in for voice-stt. The test
is about connection reuse against a server that closes idle connections,
which must be timed precisely and must not load the shared GPU; the local
server answers the transcription request with a fixed body and closes idle
keep-alive connections after SERVER_KEEPALIVE seconds, as uvicorn does
after 5 s.
"""

import asyncio

import pytest

aiohttp = pytest.importorskip("aiohttp")
from aiohttp import web  # noqa: E402

import stt  # noqa: E402

SERVER_KEEPALIVE = 1.0


def test_the_pool_outlives_no_server_keepalive():
    # uvicorn's timeout_keep_alive default is 5 s
    assert 0 < stt.KEEPALIVE_SECS < 5


async def test_requests_at_the_servers_keepalive_interval_all_succeed():
    async def transcribe(request):
        await request.read()
        return web.json_response({"text": "go ahead"})

    app = web.Application()
    app.router.add_post("/v1/audio/transcriptions", transcribe)
    runner = web.AppRunner(app, keepalive_timeout=SERVER_KEEPALIVE)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    port = site._server.sockets[0].getsockname()[1]
    client = stt.HttpSTT(f"http://127.0.0.1:{port}", "m", keepalive_secs=SERVER_KEEPALIVE / 2)
    try:
        for _ in range(4):
            assert await client.transcribe(b"\0\0" * 1600) == "go ahead"
            await asyncio.sleep(SERVER_KEEPALIVE)  # the moment the server drops the idle connection
        assert client.session().connector._keepalive_timeout == SERVER_KEEPALIVE / 2
    finally:
        await client.close()
        await runner.cleanup()
