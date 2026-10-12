# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""A stand-in for the shared brain (see ../README.md, "The brain contract").

OpenAI-compatible ``POST /v1/chat/completions`` that streams a canned two-to-three sentence
reply word by word as server-sent ``chat.completion.chunk`` events, so the voice pipeline can
be exercised before (or without) the real brain.

    python fake_brain.py [--port 8797] [--first-token-ms 300] [--word-ms 40]
"""

from __future__ import annotations

import argparse
import asyncio
import itertools
import json
import time
import uuid

from aiohttp import web

REPLIES = [
    "Sure, I can help with that. October in Sofia is usually mild, with cool mornings "
    "and pleasant afternoons. You will want a light jacket in the evenings.",
    "Good question. I would start by looking at the failing test, since it narrows things "
    "down quickly. Then we can decide whether the fix belongs in the parser or the caller.",
    "Got it. I have noted that down for you. Is there anything else you would like me to "
    "check while I am at it?",
]


def make_app(first_token_ms: int, word_ms: int) -> web.Application:
    replies = itertools.cycle(REPLIES)

    async def models(_: web.Request) -> web.Response:
        return web.json_response(
            {"object": "list", "data": [{"id": "fake-brain", "object": "model"}]}
        )

    async def completions(request: web.Request) -> web.StreamResponse:
        body = await request.json()
        user = next(
            (m for m in reversed(body.get("messages", [])) if m.get("role") == "user"), {}
        )
        content = user.get("content", "")
        if isinstance(content, list):
            content = " ".join(p.get("text", "") for p in content if isinstance(p, dict))
        print(f"[fake-brain] user: {content!r}", flush=True)
        reply = next(replies)
        cid = f"chatcmpl-{uuid.uuid4().hex[:12]}"
        created = int(time.time())

        def chunk(delta: dict, finish: str | None = None) -> bytes:
            ev = {
                "id": cid,
                "object": "chat.completion.chunk",
                "created": created,
                "model": "fake-brain",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            return f"data: {json.dumps(ev)}\n\n".encode()

        if not body.get("stream"):
            await asyncio.sleep(first_token_ms / 1000)
            return web.json_response(
                {
                    "id": cid,
                    "object": "chat.completion",
                    "created": created,
                    "model": "fake-brain",
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": reply},
                            "finish_reason": "stop",
                        }
                    ],
                }
            )

        resp = web.StreamResponse(
            headers={"Content-Type": "text/event-stream", "Cache-Control": "no-cache"}
        )
        await resp.prepare(request)
        try:
            await resp.write(chunk({"role": "assistant", "content": ""}))
            await asyncio.sleep(first_token_ms / 1000)
            for i, word in enumerate(reply.split(" ")):
                await resp.write(chunk({"content": word if i == 0 else " " + word}))
                await asyncio.sleep(word_ms / 1000)
            await resp.write(chunk({}, "stop"))
            await resp.write(b"data: [DONE]\n\n")
        except (ConnectionResetError, asyncio.CancelledError):
            print("[fake-brain] client went away (barge-in?)", flush=True)
            raise
        return resp

    app = web.Application()
    app.router.add_get("/v1/models", models)
    app.router.add_post("/v1/chat/completions", completions)
    return app


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--port", type=int, default=8797)
    p.add_argument("--first-token-ms", type=int, default=300)
    p.add_argument("--word-ms", type=int, default=40)
    a = p.parse_args()
    print(f"[fake-brain] listening on http://{a.host}:{a.port}/v1", flush=True)
    web.run_app(make_app(a.first_token_ms, a.word_ms), host=a.host, port=a.port, print=None)


if __name__ == "__main__":
    main()
