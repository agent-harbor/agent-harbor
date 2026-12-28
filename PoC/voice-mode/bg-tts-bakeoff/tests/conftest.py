# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The bake-off's tests, with the per-test log file (../../latency/tests/testlog.py) and a
local HTTP stub server for the tests that need a model server or voice-stt at the HTTP
boundary (each test file's header says why it uses one)."""

import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent.parent
sys.path.insert(0, str(HERE.parent))
for p in (VOICE / "bulgarian" / "realvoice", VOICE / "bulgarian", VOICE / "latency", VOICE / "latency" / "tests",
          VOICE / "conductor"):
    sys.path.append(str(p))  # after the bake-off's own directory: ../latency has a bench.py of its own

# The bake-off's bench before anything else: ../latency/vuc_t1_corpus.py (imported through the
# corpus) puts ../latency, which has a bench.py of its own, at the front of sys.path.
import bench  # noqa: E402,F401,I001
from testlog import testlog  # noqa: E402,F401 - autouse: every test writes its own log file


@pytest.fixture
def http_stub():
    """Start a stub server on 127.0.0.1 with handle(method, path, body, handler) -> None,
    where the function writes the response itself; returns (base_url, requests list)."""
    servers = []

    def start(handle):
        seen = []

        class H(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def _do(self, method):
                n = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(n) if n else b""
                seen.append({"method": method, "path": self.path, "body": body,
                             "headers": {k.lower(): v for k, v in self.headers.items()}})
                handle(method, self.path, body, self)

            def do_GET(self):  # noqa: N802
                self._do("GET")

            def do_POST(self):  # noqa: N802
                self._do("POST")

            def log_message(self, *a):
                pass

        srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        servers.append(srv)
        return f"http://127.0.0.1:{srv.server_address[1]}", seen

    yield start
    for s in servers:  # only the servers this test started
        s.shutdown()
        s.server_close()


def reply(h, code, body: bytes, ctype="application/json", headers=None, chunks=None):
    """Write a response: whole (Content-Length) or chunked (transfer-encoding) when `chunks` is given."""
    import time

    h.send_response(code)
    h.send_header("Content-Type", ctype)
    for k, v in (headers or {}).items():
        h.send_header(k, v)
    if chunks is None:
        h.send_header("Content-Length", str(len(body)))
        h.end_headers()
        h.wfile.write(body)
        return
    h.send_header("Transfer-Encoding", "chunked")
    h.end_headers()
    for delay, c in chunks:
        time.sleep(delay)
        h.wfile.write(b"%x\r\n" % len(c) + c + b"\r\n")
        h.wfile.flush()
    h.wfile.write(b"0\r\n\r\n")
