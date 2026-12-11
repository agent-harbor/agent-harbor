#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""A minimal stand-in for the Anthropic Messages API, so the reproduction
needs no account and makes no real model requests.

The first turn of a conversation that asks for `sleep 900` is answered with a
Bash tool call that runs it in the background; every other request gets the
text "ready". Streaming requests get server-sent events in the Messages API's
shape (https://docs.anthropic.com/en/api/messages-streaming).

Usage: mock_api.py <port file> [log file]
MOCK_DELAY (seconds, default 0) delays every Messages response, standing in
for a real model's latency.
Binds 127.0.0.1 on a free port and writes the port to <port file>.
"""

import json
import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port_file = sys.argv[1]
log = open(sys.argv[2], "a") if len(sys.argv) > 2 else None
counter = 0
delay = float(os.environ.get("MOCK_DELAY", "0"))

BACKGROUND_SLEEP = {
    "command": "sleep 900",
    "run_in_background": True,
    "description": "Sleep in the background",
}


def wants_background_sleep(body):
    """True for the turn that should start the background command: a user
    message names `sleep 900`, and no tool has run yet in the conversation.
    (Recent Claude Code versions end the message list with entries of their
    own, so the prompt is not necessarily the last message.)"""
    if "Bash" not in {t.get("name") for t in body.get("tools") or []}:
        return False
    asked = False
    for msg in body.get("messages") or []:
        content = msg.get("content")
        parts = content if isinstance(content, list) else [{"type": "text", "text": content or ""}]
        for part in parts:
            if not isinstance(part, dict):
                continue
            if part.get("type") in ("tool_result", "tool_use"):
                return False
            if msg.get("role") == "user" and "sleep 900" in part.get("text", ""):
                asked = True
    return asked


def message(blocks, stop_reason):
    global counter
    counter += 1
    return {
        "id": f"msg_mock_{counter}",
        "type": "message",
        "role": "assistant",
        "model": "mock",
        "content": blocks,
        "stop_reason": stop_reason,
        "stop_sequence": None,
        "usage": {"input_tokens": 10, "output_tokens": 5},
    }


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply_json(self, payload, status=200):
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.reply_json({"data": [], "has_more": False})

    def do_HEAD(self):
        self.send_response(200)
        self.send_header("content-length", "0")
        self.end_headers()

    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        try:
            body = json.loads(self.rfile.read(length) or b"{}")
        except ValueError:
            body = {}
        path = self.path.split("?")[0]
        if path.endswith("/count_tokens"):
            return self.reply_json({"input_tokens": 10})
        if not path.endswith("/v1/messages"):
            return self.reply_json({})

        time.sleep(delay)
        if wants_background_sleep(body):
            blocks = [{"type": "tool_use", "id": f"toolu_mock_{counter}", "name": "Bash",
                       "input": BACKGROUND_SLEEP}]
            stop = "tool_use"
        else:
            blocks = [{"type": "text", "text": "ready"}]
            stop = "end_turn"
        if log:
            tools = sorted(t.get("name", "?") for t in body.get("tools") or [])
            last = (body.get("messages") or [{}])[-1]
            print(f"{path} stream={bool(body.get('stream'))} tools={tools[:12]}"
                  f" last={json.dumps(last)[:300]} -> {stop}", file=log, flush=True)

        if not body.get("stream"):
            return self.reply_json(message(blocks, stop))

        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("cache-control", "no-cache")
        self.send_header("connection", "close")
        self.end_headers()

        def event(name, data):
            self.wfile.write(f"event: {name}\ndata: {json.dumps(data)}\n\n".encode())

        start = message([], None)
        start["usage"]["output_tokens"] = 0
        event("message_start", {"type": "message_start", "message": start})
        for index, block in enumerate(blocks):
            if block["type"] == "text":
                event("content_block_start", {"type": "content_block_start", "index": index,
                                              "content_block": {"type": "text", "text": ""}})
                event("content_block_delta", {"type": "content_block_delta", "index": index,
                                              "delta": {"type": "text_delta", "text": block["text"]}})
            else:
                event("content_block_start", {"type": "content_block_start", "index": index,
                                              "content_block": {**block, "input": {}}})
                event("content_block_delta", {"type": "content_block_delta", "index": index,
                                              "delta": {"type": "input_json_delta",
                                                        "partial_json": json.dumps(block["input"])}})
            event("content_block_stop", {"type": "content_block_stop", "index": index})
        event("message_delta", {"type": "message_delta",
                                "delta": {"stop_reason": stop, "stop_sequence": None},
                                "usage": {"output_tokens": 5}})
        event("message_stop", {"type": "message_stop"})
        self.wfile.flush()
        self.close_connection = True


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with open(port_file, "w") as f:
    f.write(str(server.server_address[1]))
server.serve_forever()
