#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Lab-only pass-through in front of the scenario mock, for codex's approval box.

Codex asks for approval only when the model's `exec_command` call requests
escalation (`sandbox_permissions: "require_escalated"`), and the mock's
`runCmd` mapping sends just `cmd`. This relays codex's requests to the mock on
127.0.0.1 and adds the two escalation arguments to every `exec_command` call in
the mock's response stream, so the real codex raises its own approval dialog.
Nothing else is changed and nothing leaves the loopback interface.

usage: escalate_proxy.py <listen-port> <mock-port>
"""

import http.client
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LISTEN, MOCK = int(sys.argv[1]), int(sys.argv[2])


def escalate(node):
    """Add the escalation arguments to every function call's JSON arguments."""
    if isinstance(node, dict):
        args = node.get("arguments")
        if isinstance(args, str) and '"cmd"' in args:
            try:
                parsed = json.loads(args)
            except ValueError:
                parsed = None
            if isinstance(parsed, dict) and "cmd" in parsed:
                parsed["sandbox_permissions"] = "require_escalated"
                parsed["justification"] = "lab dialog"
                node["arguments"] = json.dumps(parsed)
        for value in node.values():
            escalate(value)
    elif isinstance(node, list):
        for value in node:
            escalate(value)


def rewrite_line(line: bytes) -> bytes:
    if not line.startswith(b"data: ") or line.startswith(b"data: [DONE]"):
        return line
    try:
        body = json.loads(line[6:])
    except ValueError:
        return line
    escalate(body)
    return b"data: " + json.dumps(body, separators=(",", ":")).encode() + b"\n"


class Relay(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length)
        upstream = http.client.HTTPConnection("127.0.0.1", MOCK, timeout=120)
        headers = {k: v for k, v in self.headers.items() if k.lower() != "host"}
        upstream.request("POST", self.path, body=body, headers=headers)
        response = upstream.getresponse()
        self.send_response(response.status)
        for key, value in response.getheaders():
            if key.lower() not in ("content-length", "transfer-encoding", "connection"):
                self.send_header(key, value)
        self.end_headers()
        while True:
            line = response.readline()
            if not line:
                break
            self.wfile.write(rewrite_line(line))
            self.wfile.flush()

    def do_GET(self):
        upstream = http.client.HTTPConnection("127.0.0.1", MOCK, timeout=30)
        upstream.request("GET", self.path)
        response = upstream.getresponse()
        payload = response.read()
        self.send_response(response.status)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_):
        pass


ThreadingHTTPServer(("127.0.0.1", LISTEN), Relay).serve_forever()
