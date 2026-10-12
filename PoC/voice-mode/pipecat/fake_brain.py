# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Stand-in for the shared brain (../README.md, "The brain contract").

An OpenAI-compatible `POST /v1/chat/completions` endpoint that streams a canned
two-to-three sentence reply word by word as server-sent `chat.completion.chunk`
events, so the voice pipeline can be exercised before `brain/` exists.
Standard library only.

    python fake_brain.py [--port 8787 | --port 0 --port-file F] [--first-token-ms 250] [--word-ms 40]
"""

import argparse
import itertools
import json
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

REPLIES = [
    "Sure, I can help with that. I looked at the build output and the failing "
    "test is the one about workspace locks. Want me to open the file and walk "
    "you through the fix?",
    "Good question. The short answer is that the session keeps its own history, "
    "so you only need to send the latest message. Everything else is already "
    "on the agent's side.",
    "Got it. I'll start the refactor now and ping you when the tests pass. It "
    "should take a couple of minutes.",
]

_reply_cycle = itertools.cycle(REPLIES)


def last_user_text(body: dict) -> str:
    for msg in reversed(body.get("messages", [])):
        if msg.get("role") == "user":
            content = msg.get("content")
            if isinstance(content, list):
                return " ".join(p.get("text", "") for p in content if isinstance(p, dict))
            return str(content or "")
    return ""


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    first_token_s = 0.25
    word_s = 0.04

    def log_message(self, fmt, *args):  # quieter than the default access log
        pass

    def do_GET(self):
        if self.path.rstrip("/") == "/v1/models":
            payload = json.dumps({"object": "list", "data": [{"id": "fake-brain", "object": "model"}]})
            self._send_json(payload)
        else:
            self.send_error(404)

    def do_POST(self):
        if self.path.rstrip("/") != "/v1/chat/completions":
            self.send_error(404)
            return
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length) or b"{}")
        heard = last_user_text(body)
        reply = next(_reply_cycle)
        print(f"[fake-brain] heard: {heard!r}", flush=True)
        print(f"[fake-brain] reply: {reply!r}", flush=True)

        cid = f"chatcmpl-{uuid.uuid4().hex[:12]}"
        created = int(time.time())

        def chunk(delta, finish=None):
            return {
                "id": cid,
                "object": "chat.completion.chunk",
                "created": created,
                "model": "fake-brain",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }

        if not body.get("stream"):
            msg = {"role": "assistant", "content": reply}
            self._send_json(json.dumps({
                "id": cid, "object": "chat.completion", "created": created, "model": "fake-brain",
                "choices": [{"index": 0, "message": msg, "finish_reason": "stop"}],
            }))
            return

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            self._sse(chunk({"role": "assistant", "content": ""}))
            time.sleep(self.first_token_s)
            words = reply.split(" ")
            for i, word in enumerate(words):
                self._sse(chunk({"content": word if i == 0 else " " + word}))
                time.sleep(self.word_s)
            self._sse(chunk({}, "stop"))
            if (body.get("stream_options") or {}).get("include_usage"):
                usage = {"prompt_tokens": 0, "completion_tokens": len(words), "total_tokens": len(words)}
                self._sse({"id": cid, "object": "chat.completion.chunk", "created": created,
                           "model": "fake-brain", "choices": [], "usage": usage})
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            # The client went away, e.g. the user interrupted the reply.
            print("[fake-brain] client disconnected mid-reply", flush=True)
        self.close_connection = True

    def _sse(self, obj):
        self.wfile.write(b"data: " + json.dumps(obj).encode() + b"\n\n")
        self.wfile.flush()

    def _send_json(self, payload: str):
        data = payload.encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8787, help="0 picks a free port")
    ap.add_argument("--port-file", help="write the bound port here once listening")
    ap.add_argument("--first-token-ms", type=float, default=250, help="delay before the first word")
    ap.add_argument("--word-ms", type=float, default=40, help="delay between words")
    args = ap.parse_args()
    Handler.first_token_s = args.first_token_ms / 1000
    Handler.word_s = args.word_ms / 1000
    server = ThreadingHTTPServer((args.host, args.port), Handler)
    server.daemon_threads = True
    port = server.server_address[1]
    if args.port_file:
        with open(args.port_file, "w") as f:
            f.write(str(port))
    print(f"[fake-brain] listening on http://{args.host}:{port}/v1", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
