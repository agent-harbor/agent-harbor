#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""One warm agent session, spoken to as an LLM.

Starts a third-party agent's ACP adapter once (claude-code-acp, codex-acp,
`gemini --acp`, ...), opens a single session and keeps it for the whole
run, so each spoken turn is one `session/prompt` on an agent that is
already loaded. The session is exposed as:

- POST /v1/chat/completions  (OpenAI shape; "stream": true for SSE chunks)
- POST /v1/messages          (Anthropic shape, non-streaming)

Only the user messages after the last assistant reply are sent: the agent
session already holds the conversation. A request that arrives while the agent is still
answering cancels that turn (barge-in).

Standard library only; see README.md.
"""

import argparse
import itertools
import json
import os
import queue
import subprocess
import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import responder as live

AGENTS = {
    "claude": ["claude-code-acp"],
    "codex": ["codex-acp"],
    "gemini": ["gemini", "--acp"],
    "opencode": ["opencode", "acp"],
    "goose": ["goose", "acp"],
}

VOICE_INSTRUCTIONS = (
    "You are now being spoken to by voice, through Agent Harbor's voice mode. "
    "Everything you write is read aloud by a speech synthesizer. For the rest "
    "of this session: answer in one to three short, natural spoken sentences; "
    "no Markdown, lists, code blocks, headings or emoji; say numbers and paths "
    "the way a person would say them. The user's words come from speech "
    "recognition and may contain mistakes; if a request is unclear, ask a short "
    "clarifying question. If something takes real work, say briefly what you "
    "will do, then do it, then summarise the outcome in a sentence or two. "
    "Reply to this message with just: Ready."
)

# Tool kinds the agent may use without asking (ACP ToolKind values).
SAFE_KINDS = {"read", "search", "fetch", "think"}


def log(message):
    print(f"[brain {time.strftime('%H:%M:%S')}] {message}", file=sys.stderr, flush=True)


class AcpAgent:
    """A minimal ACP client over the agent's stdio."""

    def __init__(self, command, cwd, allow_all, env=None):
        self.allow_all = allow_all
        self.proc = subprocess.Popen(
            command,
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=sys.stderr,
            text=True,
            bufsize=1,
        )
        self.ids = itertools.count(1)
        self.pending = {}
        self.write_lock = threading.Lock()
        self.turn_lock = threading.Lock()
        self.turn_queue = None
        self.session_id = None
        threading.Thread(target=self._read_loop, daemon=True).start()

    # -- JSON-RPC plumbing ------------------------------------------------
    def _send(self, message):
        with self.write_lock:
            self.proc.stdin.write(json.dumps(message) + "\n")
            self.proc.stdin.flush()

    def request(self, method, params, timeout=300):
        request_id = next(self.ids)
        reply = queue.Queue(maxsize=1)
        self.pending[request_id] = reply
        self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        try:
            message = reply.get(timeout=timeout)
        finally:
            self.pending.pop(request_id, None)
        if "error" in message:
            raise RuntimeError(f"{method}: {message['error']}")
        return message.get("result")

    def request_async(self, method, params, on_done):
        request_id = next(self.ids)
        reply = queue.Queue(maxsize=1)
        self.pending[request_id] = reply

        def wait():
            message = reply.get()
            self.pending.pop(request_id, None)
            on_done(message)

        threading.Thread(target=wait, daemon=True).start()
        self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})

    def _read_loop(self):
        for line in self.proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                log(f"agent wrote non-JSON: {line[:200]}")
                continue
            if "method" in message and "id" in message:
                self._answer_agent_request(message)
            elif "method" in message:
                self._notification(message)
            elif message.get("id") in self.pending:
                self.pending[message["id"]].put(message)
        log("agent process exited")
        current = self.turn_queue
        if current is not None:
            current.put(None)

    def _answer_agent_request(self, message):
        method, params = message["method"], message.get("params", {})
        if method == "session/request_permission":
            tool = params.get("toolCall", {})
            kind = tool.get("kind")
            options = params.get("options", [])
            wanted = ("allow_once", "allow_always") if (self.allow_all or kind in SAFE_KINDS) else ("reject_once",)
            chosen = next((o for o in options if o.get("kind") in wanted), None)
            if chosen is None:
                outcome = {"outcome": "cancelled"}
            else:
                outcome = {"outcome": "selected", "optionId": chosen["optionId"]}
            log(f"permission {tool.get('title', kind)!r} ({kind}) -> {chosen and chosen.get('kind')}")
            self._send({"jsonrpc": "2.0", "id": message["id"], "result": {"outcome": outcome}})
        else:
            self._send({
                "jsonrpc": "2.0",
                "id": message["id"],
                "error": {"code": -32601, "message": f"{method} is not supported by the voice brain"},
            })

    def _notification(self, message):
        if message["method"] != "session/update":
            return
        update = message.get("params", {}).get("update", {})
        current = self.turn_queue
        if current is None:
            return
        if update.get("sessionUpdate") == "agent_message_chunk":
            content = update.get("content", {})
            if content.get("type") == "text" and content.get("text"):
                current.put(content["text"])

    # -- session ------------------------------------------------------------
    def start(self, cwd):
        started = time.time()
        self.request("initialize", {
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": False, "writeTextFile": False}, "terminal": False},
        })
        self.session_id = self.request("session/new", {"cwd": cwd, "mcpServers": []})["sessionId"]
        log(f"session {self.session_id} ready in {time.time() - started:.1f}s")
        warm = "".join(self.turn(VOICE_INSTRUCTIONS))
        log(f"warmed up in {time.time() - started:.1f}s: {warm.strip()[:80]!r}")

    def cancel(self):
        if self.session_id:
            self._send({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.session_id}})

    def turn(self, text):
        """Send one prompt; yield reply text chunks until the turn ends."""
        if self.turn_queue is not None:
            # Barge-in: the user spoke again before the last answer finished.
            self.cancel()
        with self.turn_lock:
            chunks = queue.Queue()
            self.turn_queue = chunks
            self.request_async(
                "session/prompt",
                {"sessionId": self.session_id, "prompt": [{"type": "text", "text": text}]},
                lambda reply: chunks.put(None),
            )
            try:
                while True:
                    chunk = chunks.get()
                    if chunk is None:
                        return
                    yield chunk
            finally:
                if self.turn_queue is chunks:
                    self.turn_queue = None


def message_text(message):
    content = message.get("content")
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return " ".join(part.get("text", "") for part in content if part.get("type") == "text")
    return ""


def last_user_text(messages):
    """The user's words since the last assistant reply.

    Turn detection can split one spoken request in two ("Never mind." then
    "what time is it?"); clients then send both unanswered user messages,
    and the agent must hear them together.
    """
    trailing = []
    for message in reversed(messages):
        if message.get("role") != "user":
            break
        trailing.append(message_text(message).strip())
    return " ".join(text for text in reversed(trailing) if text)


def conversation(messages):
    """The request's user/assistant turns as alternating text messages."""
    out = []
    for message in messages:
        role = message.get("role")
        if role not in ("user", "assistant"):
            continue  # the client's own system prompt; the responder has its own
        text = message_text(message).strip()
        if not text:
            continue
        if out and out[-1]["role"] == role:
            out[-1]["content"] += " " + text
        else:
            out.append({"role": role, "content": text})
    while out and out[0]["role"] != "user":
        out.pop(0)
    return out


class Brain:
    """The agent, optionally behind a live responder."""

    def __init__(self, agent, responder, name, cwd):
        self.agent = agent
        self.responder = responder
        self.lock = threading.Lock()
        repos = sorted(d for d in os.listdir(cwd) if os.path.isdir(os.path.join(cwd, d)) and not d.startswith("."))
        self.system = live.system_prompt(name, cwd, repos)

    def respond(self, messages, text):
        """Yield the spoken reply to the user's latest words, `text`."""
        if self.responder is None:
            yield from self.agent.turn(text)
            return
        started = time.time()
        task, said = None, False
        # One responder generation at a time: an interrupted turn's generator
        # stops at its next chunk, so the next turn waits only briefly.
        with self.lock:
            first = None
            prefill = live.ROUTE if self.responder.prefills else ""
            reply = self.responder.stream(self.system, conversation(messages), prefill=prefill)
            if prefill:
                reply = itertools.chain([prefill], reply)
            for kind, value in live.split_decision(reply):
                if first is None:
                    first = time.time() - started
                    log(f"responder first output in {first:.2f}s")
                if kind == "agent":
                    task = value
                    log(f"responder hands to the agent: {task!r}")
                else:
                    said = True
                    yield value
        if task is None:
            return
        if not said:
            yield "Let me check."
        yield " "
        agent_started = time.time()
        first_agent = None
        for piece in self.agent.turn(f"{task}\n\n(The user said: \"{text}\")"):
            if first_agent is None:
                first_agent = time.time() - agent_started
                log(f"agent first words {first_agent:.2f}s after the hand-off")
            yield piece


def make_handler(brain):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):
            pass

        def _json(self, status, body):
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path.rstrip("/").endswith("/models"):
                self._json(200, {"object": "list", "data": [{"id": "harbor", "object": "model", "owned_by": "agent-harbor"}]})
            else:
                self._json(404, {"error": "not found"})

        def do_POST(self):
            length = int(self.headers.get("Content-Length", 0))
            body = json.loads(self.rfile.read(length) or b"{}")
            text = last_user_text(body.get("messages", []))
            started = time.time()
            if not text.strip():
                # Turn detection can end a "turn" on noise that transcribes to
                # nothing. An error here makes clients (Pipecat) give up on the
                # LLM for good, so answer with an empty reply instead.
                log("empty user turn: replying with nothing")
                text = None
            else:
                log(f"user: {text!r}")
            if self.path.endswith("/chat/completions"):
                self._openai(body, text, started)
            elif self.path.endswith("/messages"):
                reply = "".join(brain.respond(body.get("messages", []), text) if text is not None else iter(()))
                log(f"reply in {time.time() - started:.2f}s: {reply!r}")
                self._json(200, {
                    "id": f"msg_{uuid.uuid4().hex}",
                    "type": "message",
                    "role": "assistant",
                    "model": "harbor",
                    "content": [{"type": "text", "text": reply}],
                    "stop_reason": "end_turn",
                })
            else:
                self._json(404, {"error": "not found"})

        def _openai(self, body, text, started):
            completion_id = f"chatcmpl-{uuid.uuid4().hex}"

            def chunk(delta, finish=None):
                return {
                    "id": completion_id,
                    "object": "chat.completion.chunk",
                    "created": int(time.time()),
                    "model": "harbor",
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
                }

            def pieces():
                return brain.respond(body.get("messages", []), text) if text is not None else iter(())

            if not body.get("stream"):
                reply = "".join(pieces())
                self._json(200, {
                    "id": completion_id,
                    "object": "chat.completion",
                    "created": int(time.time()),
                    "model": "harbor",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}],
                })
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()

            def send(payload):
                data = f"data: {payload}\n\n".encode()
                self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
                self.wfile.flush()

            first = None
            reply = []
            try:
                send(json.dumps(chunk({"role": "assistant", "content": ""})))
                for piece in pieces():
                    if first is None:
                        first = time.time() - started
                    reply.append(piece)
                    send(json.dumps(chunk({"content": piece})))
                send(json.dumps(chunk({}, "stop")))
                send("[DONE]")
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError):
                # The client hung up (barge-in): stop the agent's turn too.
                brain.agent.cancel()
            log(f"reply first chunk {first if first is None else round(first, 2)}s, "
                f"total {time.time() - started:.2f}s: {''.join(reply)!r}")

    return Handler


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--agent", choices=sorted(AGENTS), default="claude")
    parser.add_argument("--cwd", default=os.path.expanduser("~/ah/dev"), help="workspace the agent works in")
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--responder", default="local",
                        help="live responder in front of the agent: local[:mlx-model], anthropic[:model], "
                             "openai:model[@base-url], or none (the agent answers every turn itself)")
    parser.add_argument("--name", default="Harbor", help="the Manager's name, as the responder calls itself")
    parser.add_argument("--model", help="model for the agent, e.g. haiku or sonnet (Claude: ANTHROPIC_MODEL)")
    parser.add_argument("--allow-all", action="store_true",
                        help="let the agent edit files and run commands without asking (default: read-only tools only)")
    args = parser.parse_args()

    env = dict(os.environ)
    if args.model:
        # Claude Code reads its model from ANTHROPIC_MODEL; other adapters
        # take their own settings.
        env["ANTHROPIC_MODEL"] = args.model
    agent = AcpAgent(AGENTS[args.agent], args.cwd, args.allow_all, env)
    responder = None if args.responder == "none" else live.make_responder(args.responder)
    if responder is not None:
        started = time.time()
        warm = "".join(responder.stream("Reply with one word.", [{"role": "user", "content": "Ready?"}], max_tokens=4))
        log(f"live responder {args.responder} ({responder.model_id}) warm in {time.time() - started:.1f}s: {warm.strip()!r}")
    agent.start(args.cwd)
    brain = Brain(agent, responder, args.name, args.cwd)
    server = ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(brain))
    log(f"{args.agent} brain on http://127.0.0.1:{args.port}/v1 (cwd {args.cwd}, "
        f"{'all tools' if args.allow_all else 'read-only tools'}, responder {args.responder})")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        agent.proc.terminate()


if __name__ == "__main__":
    main()
