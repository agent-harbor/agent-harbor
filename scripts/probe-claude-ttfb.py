#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""
Probe stock Claude Code's HTTP-client tolerance of a delayed first byte.

Spins up a minimal stand-in for `api.anthropic.com` on `127.0.0.1:<port>`
that:

  1. Logs each POST /v1/messages as it arrives (with claude's auth header
     prefix and a wall-clock timestamp). This lets you tell apart a single
     long wait from claude silently retrying or abandoning.

  2. Holds the response for `--delay-seconds` before sending anything
     back (the "pre-headers" mode, mirroring what our proxy does when it
     honors an upstream Retry-After).

  3. Returns a canned Anthropic SSE assistant turn that says "pong".

Usage
-----

In one terminal, start the server:

    scripts/probe-claude-ttfb.py --port 9999 --delay-seconds 30

In a second terminal, run real Claude Code pointed at it:

    ANTHROPIC_BASE_URL=http://127.0.0.1:9999 \\
    ANTHROPIC_API_KEY=test \\
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \\
        claude

Then in claude's TUI, type a one-line prompt like "say pong" and observe:

  * Does claude wait the full `--delay-seconds` for the SSE to start,
    then render "pong" normally?  -> pre-headers hold is safe up to that
    duration.
  * Does claude abort with an error after some shorter timeout?  -> the
    proxy needs the eager-200 + SSE keep-alive strategy below that limit.
  * Does claude retry internally (the server log will show two POSTs
    instead of one)?  -> claude has a transparent retry path the proxy
    must not trigger by surfacing a connection close.

Walk `--delay-seconds` from 30 -> 60 -> 120 -> 180 -> 300 to map the cliff.

For a single laddered probe pass:

    for n in 30 60 120 180 300; do
      echo "--- ttfb=$n ---"
      scripts/probe-claude-ttfb.py --port 9999 --delay-seconds $n --once
      # (then run claude in the other terminal, observe, Ctrl-C the server)
    done
"""

from __future__ import annotations

import argparse
import asyncio
import json
import sys
import time
import uuid


def build_anthropic_sse(text: str) -> bytes:
    """Build a minimal valid Anthropic streaming response that says `text`."""
    message_id = f"msg_{uuid.uuid4().hex[:24]}"
    events = [
        ("message_start", {
            "type": "message_start",
            "message": {
                "id": message_id,
                "type": "message",
                "role": "assistant",
                "content": [],
                "model": "claude-3-5-sonnet-20241022",
                "stop_reason": None,
                "stop_sequence": None,
                "usage": {"input_tokens": 1, "output_tokens": 0},
            },
        }),
        ("content_block_start", {
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "text", "text": ""},
        }),
        ("content_block_delta", {
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "text_delta", "text": text},
        }),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": None},
            "usage": {"output_tokens": len(text)},
        }),
        ("message_stop", {"type": "message_stop"}),
    ]
    out = []
    for ev_name, payload in events:
        out.append(f"event: {ev_name}\n".encode())
        out.append(f"data: {json.dumps(payload)}\n\n".encode())
    return b"".join(out)


async def handle(reader: asyncio.StreamReader, writer: asyncio.StreamWriter, args) -> None:
    started_at = time.monotonic()
    peer = writer.get_extra_info("peername")

    # Read request line + headers
    raw = []
    content_length = 0
    auth_prefix = "<no-auth>"
    while True:
        line = await reader.readline()
        if not line or line == b"\r\n":
            break
        raw.append(line)
        try:
            decoded = line.decode("latin-1")
        except Exception:
            continue
        if decoded.lower().startswith("content-length:"):
            try:
                content_length = int(decoded.split(":", 1)[1].strip())
            except ValueError:
                pass
        if decoded.lower().startswith("x-api-key:") or decoded.lower().startswith("authorization:"):
            value = decoded.split(":", 1)[1].strip()
            auth_prefix = value[:16] + ("…" if len(value) > 16 else "")

    request_line = raw[0].decode("latin-1").strip() if raw else "<empty>"
    body = await reader.readexactly(content_length) if content_length else b""

    print(
        f"[{time.strftime('%H:%M:%S')}] {peer[0]}:{peer[1]} → {request_line} "
        f"(auth={auth_prefix}, body={len(body)}b)",
        flush=True,
    )

    # Hold the response by simply not writing anything for `delay-seconds`.
    if args.delay_seconds > 0:
        print(
            f"[{time.strftime('%H:%M:%S')}] holding response for "
            f"{args.delay_seconds}s …",
            flush=True,
        )
        await asyncio.sleep(args.delay_seconds)

    sse_body = build_anthropic_sse(args.reply_text)
    headers = (
        b"HTTP/1.1 200 OK\r\n"
        b"Content-Type: text/event-stream\r\n"
        b"Cache-Control: no-cache\r\n"
        b"Connection: keep-alive\r\n"
        + f"Content-Length: {len(sse_body)}\r\n".encode()
        + b"\r\n"
    )
    try:
        writer.write(headers + sse_body)
        await writer.drain()
    finally:
        try:
            writer.close()
            await writer.wait_closed()
        except Exception:
            pass

    elapsed = time.monotonic() - started_at
    print(
        f"[{time.strftime('%H:%M:%S')}] responded after {elapsed:.2f}s with "
        f"{len(sse_body)}b SSE body",
        flush=True,
    )


async def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--port", type=int, default=9999, help="port to bind on 127.0.0.1 (default: 9999)")
    parser.add_argument(
        "--delay-seconds",
        type=float,
        default=30.0,
        help="seconds to hold the response before sending headers (default: 30)",
    )
    parser.add_argument(
        "--reply-text",
        default="pong",
        help="text the canned SSE response should contain (default: 'pong')",
    )
    parser.add_argument(
        "--once",
        action="store_true",
        help="exit after serving a single request (useful for laddered probes)",
    )
    args = parser.parse_args()

    served_one = asyncio.Event()

    async def wrapped(reader, writer):
        try:
            await handle(reader, writer, args)
        finally:
            if args.once:
                served_one.set()

    server = await asyncio.start_server(wrapped, host="127.0.0.1", port=args.port)
    print(
        f"Listening on http://127.0.0.1:{args.port}  (delay={args.delay_seconds}s, "
        f"reply={args.reply_text!r}, once={args.once})",
        flush=True,
    )
    print(
        "In another terminal:\n"
        f"  ANTHROPIC_BASE_URL=http://127.0.0.1:{args.port} "
        "ANTHROPIC_API_KEY=test \\\n"
        "  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 claude",
        flush=True,
    )
    try:
        if args.once:
            await served_one.wait()
            server.close()
            await server.wait_closed()
        else:
            async with server:
                await server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
