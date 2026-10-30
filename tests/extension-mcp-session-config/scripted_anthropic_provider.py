#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""A scripted Anthropic Messages API: the model half of an agent session, replaced.

    scripted_anthropic_provider.py --port PORT --log LOG.jsonl --script SCRIPT.json

WHY IT EXISTS. `t_only_the_sessions_mcp_servers_reach_an_allow_listed_agent`
runs a REAL agent CLI (Claude Code) under a REAL `ah server` and needs the agent
to ATTEMPT specific tool calls (a listed MCP tool, an unlisted one, a planted
server's tool) so the test can observe what the session allows. A real model
cannot be told to do that deterministically, and a test must not depend on a
paid, networked model. This server answers the agent's `POST /v1/messages` the
way the provider would, with the tool calls the script lists, one per turn,
then a final text answer. Nothing else is simulated: the agent CLI, Agent
Harbor, its sandbox and the filesystem are real.

THE SCRIPT. A JSON array of `{"name": TOOL, "input": {...}}`, the tool_use blocks
to answer with, in order. The string `${CWD}` in an input is replaced by the
agent's working directory, read from the request (Claude Code states it as
"Primary working directory: <path>" in its first user turn), because the agent's
workspace is a copy Agent Harbor makes and its path is not known in advance.

THE LOG. One JSON line per request: the path and the full body. The test reads
the tools the agent CLI offered the model (`body.tools[].name`) and the tool
results it sent back from here: that is what the agent could do and what
happened when it tried.

Only requests that carry `tools` advance the script; a side request (title
generation, token counting) gets a plain text answer.
"""

from __future__ import annotations

import argparse
import http.server
import json
import re
import threading

WORKDIR_RE = re.compile(r"Primary working directory: ([^\n\\\"]+)")


class Script:
    def __init__(self, steps: list[dict]):
        self.steps = steps
        self.turn = 0
        self.lock = threading.Lock()

    def next_blocks(self, body: dict) -> tuple[list[dict], str]:
        with self.lock:
            if body.get("tools") and self.turn < len(self.steps):
                step = self.steps[self.turn]
                n = self.turn
                self.turn += 1
                match = WORKDIR_RE.search(json.dumps(body))
                cwd = match.group(1).strip() if match else ""
                step_input = json.loads(json.dumps(step["input"]).replace("${CWD}", cwd))
                block = {"type": "tool_use", "id": f"toolu_{n:04d}", "name": step["name"], "input": step_input}
                return [block], "tool_use"
        return [{"type": "text", "text": "done"}], "end_turn"


def make_handler(script: Script, log_path: str):
    log_lock = threading.Lock()

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):  # quiet: the JSONL log is the record
            pass

        def _json(self, status: int, payload: dict):
            data = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            self._json(200, {"data": []})

        def do_HEAD(self):
            self.send_response(200)
            self.end_headers()

        def do_POST(self):
            length = int(self.headers.get("content-length", 0))
            body = json.loads(self.rfile.read(length) or b"{}")
            if not self.path.startswith("/v1/messages") or "count_tokens" in self.path:
                self._json(200, {"input_tokens": 1})
                return
            with log_lock, open(log_path, "a", encoding="utf-8") as fh:
                fh.write(json.dumps({"path": self.path, "body": body}) + "\n")
            blocks, stop = script.next_blocks(body)
            message = {
                "id": "msg_scripted", "type": "message", "role": "assistant",
                "model": body.get("model", "scripted"), "content": [], "stop_reason": None,
                "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1},
            }
            if not body.get("stream"):
                message["content"] = blocks
                message["stop_reason"] = stop
                self._json(200, message)
                return
            # The streaming form (https://docs.anthropic.com/en/api/messages-streaming).
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.end_headers()

            def event(name: str, data: dict):
                self.wfile.write(f"event: {name}\ndata: {json.dumps(data)}\n\n".encode())

            event("message_start", {"type": "message_start", "message": message})
            for index, block in enumerate(blocks):
                if block["type"] == "text":
                    event("content_block_start", {"type": "content_block_start", "index": index,
                                                  "content_block": {"type": "text", "text": ""}})
                    event("content_block_delta", {"type": "content_block_delta", "index": index,
                                                  "delta": {"type": "text_delta", "text": block["text"]}})
                else:
                    event("content_block_start", {"type": "content_block_start", "index": index,
                                                  "content_block": {"type": "tool_use", "id": block["id"],
                                                                    "name": block["name"], "input": {}}})
                    event("content_block_delta", {"type": "content_block_delta", "index": index,
                                                  "delta": {"type": "input_json_delta",
                                                            "partial_json": json.dumps(block["input"])}})
                event("content_block_stop", {"type": "content_block_stop", "index": index})
            event("message_delta", {"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None},
                                    "usage": {"output_tokens": 1}})
            event("message_stop", {"type": "message_stop"})

    return Handler


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--log", required=True)
    ap.add_argument("--script", required=True)
    args = ap.parse_args()
    with open(args.script, encoding="utf-8") as fh:
        script = Script(json.load(fh))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(script, args.log))
    server.serve_forever()


if __name__ == "__main__":
    main()
