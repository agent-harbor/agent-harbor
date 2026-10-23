#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Offline capture harness for Muse Code's provider requests (Muse campaign M1).

Muse Code (``muse``) is closed source, so the only way to learn what its
``meta`` provider sends — and what a scenario LLM mock must serve back — is to
point the real binary at a local server and record what arrives. This script is
that server, plus the step that turns one recording into the committed
``agent-requests/muse/<version>/`` fixtures.

The real binary is redirected with ``--base-url http://127.0.0.1:<port>/v1``
(``muse exec`` and the TUI) or ``-c 'endpoint_transport.base_url="…/v1"'``
(``muse serve``). It then sends, in order:

1. ``GET /muse-code/models`` — the model catalog (the ``/v1`` suffix of the
   base URL is dropped). A missing or unparseable catalog is fatal in ``exec``.
   The minimal catalog the 1.4.8 binary accepts is
   ``agent-requests/muse/1.4.8/models.json``; the field rules are documented in
   ``specs/3rd-Party-Agents/Muse.md`` ("Provider wire shape").
2. ``POST /v1/responses`` — an OpenAI Responses API request with
   ``stream: true``. The harness answers with a canonical Responses SSE stream
   carrying ``--reply-text`` (or a 400 error with ``--reject-inference``), so a
   run can complete without any model.

Every request is appended to a JSONL log as ``{method, path, headers, body}``.
Credential-bearing headers are replaced by ``<redacted>`` before anything is
written, so the log never holds the (invented) API key.

Subcommands:

``serve``
    Run the server until killed. Prints ``listening 127.0.0.1:<port>`` on
    stdout once bound (``--port 0`` picks a free port), which is what the
    Rust capture test (``crates/llm-api-proxy/tests/scenario_tests.rs``)
    waits for.
``extract``
    Turn the first main-agent inference request of a log into
    ``request.json`` (the normalized request body) and ``tools.json`` (its
    canonicalized tool definitions, the shape every ``agent-requests``
    fixture has).
``capture``
    ``serve`` + one isolated ``muse exec`` run + ``extract``: how the committed
    fixtures are (re)generated. The run uses a throwaway synthetic HOME, an
    invented ``META_API_KEY``, the file credential backend, telemetry off and
    the base URL pointed at this server, so it can never reach ``api.meta.ai``
    or touch the operator's own Muse login.

Normalization (``extract``) only rewrites values the harness itself caused or
that change on every run: the synthetic HOME path the capture created becomes
``<synthetic-home>``, every UUID becomes a fixed invented one, and the dated
session-log directory becomes ``sessions/YYYY/MM/DD``. Anything else that looks
host-specific is a reason to fix where the capture ran, never to edit the
fixture by hand (see ``docs/contributors/recording-agent-archives.md``).
"""

from __future__ import annotations

import argparse
import http.server
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
from pathlib import Path
from typing import Any

CATALOG_PATH = "/muse-code/models"
INFERENCE_PATH = "/v1/responses"

# Headers whose values are credentials. Matching is case-insensitive; any
# header whose name contains one of the SECRET_HEADER_FRAGMENTS is redacted too,
# so a header the binary adds in a later version cannot slip through by name.
SECRET_HEADERS = {"authorization", "proxy-authorization", "cookie", "set-cookie"}
SECRET_HEADER_FRAGMENTS = ("token", "secret", "api-key", "apikey", "cookie")
REDACTED = "<redacted>"

# The prompt every committed capture uses. Invented; asks for nothing that
# needs a tool, so the scripted one-step reply below completes the run.
DEFAULT_PROMPT = "Reply with the single word OK"
DEFAULT_REPLY = "OK"

# An invented key: Muse requires *some* credential before it fetches the
# catalog, and META_API_KEY beats any stored login, so the operator's own
# login is masked for the capture process.
INVENTED_API_KEY = "test-invalid-key"

SYNTHETIC_HOME_PLACEHOLDER = "<synthetic-home>"
UUID_RE = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
SESSION_DATE_RE = re.compile(r"/sessions/\d{4}/\d{2}/\d{2}/")


# ── Server ──────────────────────────────────────────────────────────────────


def redact_headers(headers: Any) -> dict[str, str]:
    """Copy request headers, replacing every credential-bearing value."""
    out: dict[str, str] = {}
    for name, value in headers.items():
        lower = name.lower()
        if lower in SECRET_HEADERS or any(f in lower for f in SECRET_HEADER_FRAGMENTS):
            out[lower] = REDACTED
        else:
            out[lower] = value
    return out


def responses_sse(text: str, model: str) -> bytes:
    """A complete OpenAI Responses API stream with one assistant message.

    Event names and payloads follow the Responses streaming reference
    (https://platform.openai.com/docs/api-reference/responses-streaming).
    Muse 1.4.8 accepts this stream and ends the run with a
    ``run.terminal.completed`` record whose text is ``text``. It is the
    dialect the binary ACCEPTS, not a recording of Meta's real stream (that
    is the M9 live capture).
    """
    response_id = "resp_capture_0001"
    item_id = "msg_capture_0001"

    def response(status: str, output: list[Any], usage: dict[str, Any] | None = None) -> dict[str, Any]:
        body: dict[str, Any] = {
            "id": response_id,
            "object": "response",
            "created_at": 0,
            "status": status,
            "model": model,
            "output": output,
        }
        if usage is not None:
            body["usage"] = usage
        return body

    done_part = {"type": "output_text", "text": text, "annotations": []}
    done_item = {
        "id": item_id,
        "type": "message",
        "status": "completed",
        "role": "assistant",
        "content": [done_part],
    }
    usage = {
        "input_tokens": 1,
        "input_tokens_details": {"cached_tokens": 0},
        "output_tokens": 1,
        "output_tokens_details": {"reasoning_tokens": 0},
        "total_tokens": 2,
    }
    location = {"item_id": item_id, "output_index": 0, "content_index": 0}
    events: list[tuple[str, dict[str, Any]]] = [
        ("response.created", {"response": response("in_progress", [])}),
        ("response.in_progress", {"response": response("in_progress", [])}),
        (
            "response.output_item.added",
            {"output_index": 0, "item": {**done_item, "status": "in_progress", "content": []}},
        ),
        (
            "response.content_part.added",
            {**location, "part": {"type": "output_text", "text": "", "annotations": []}},
        ),
        ("response.output_text.delta", {**location, "delta": text}),
        ("response.output_text.done", {**location, "text": text}),
        ("response.content_part.done", {**location, "part": done_part}),
        ("response.output_item.done", {"output_index": 0, "item": done_item}),
        ("response.completed", {"response": response("completed", [done_item], usage)}),
    ]
    chunks = []
    for sequence, (event, payload) in enumerate(events):
        data = json.dumps({"type": event, "sequence_number": sequence, **payload})
        chunks.append(f"event: {event}\ndata: {data}\n\n")
    return "".join(chunks).encode("utf-8")


class CaptureServer:
    """A local HTTP server that serves the catalog, answers inference, and logs."""

    def __init__(self, catalog: bytes, log_path: Path, reply_text: str | None, port: int = 0):
        self.catalog = catalog
        self.log_path = log_path
        self.reply_text = reply_text
        self._lock = threading.Lock()
        handler = self._handler_class()
        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", port), handler)

    @property
    def port(self) -> int:
        return self.httpd.server_address[1]

    def record(self, method: str, path: str, headers: Any, body: bytes) -> None:
        text = body.decode("utf-8", "replace")
        try:
            parsed: Any = json.loads(text) if text else None
        except ValueError:
            parsed = text
        entry = {"method": method, "path": path, "headers": redact_headers(headers), "body": parsed}
        with self._lock, self.log_path.open("a", encoding="utf-8") as log:
            log.write(json.dumps(entry, ensure_ascii=False) + "\n")

    def _handler_class(self) -> type[http.server.BaseHTTPRequestHandler]:
        server = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def _send(self, status: int, body: bytes, content_type: str) -> None:
                self.send_response(status)
                self.send_header("content-type", content_type)
                self.send_header("content-length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def _error(self, status: int, message: str, kind: str) -> None:
                body = json.dumps({"error": {"message": message, "type": kind}}).encode()
                self._send(status, body, "application/json")

            def do_GET(self) -> None:  # noqa: N802 (http.server naming)
                server.record("GET", self.path, self.headers, b"")
                if self.path.split("?", 1)[0] == CATALOG_PATH:
                    self._send(200, server.catalog, "application/json")
                else:
                    self._error(404, "not served by the capture harness", "not_found")

            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("content-length") or 0)
                body = self.rfile.read(length)
                server.record("POST", self.path, self.headers, body)
                if self.path.split("?", 1)[0] != INFERENCE_PATH:
                    self._error(404, "not served by the capture harness", "not_found")
                elif server.reply_text is None:
                    self._error(400, "capture only", "invalid_request_error")
                else:
                    try:
                        model = json.loads(body).get("model", "")
                    except (ValueError, AttributeError):
                        model = ""
                    self._send(200, responses_sse(server.reply_text, model), "text/event-stream")

            def log_message(self, *args: Any) -> None:
                # The JSONL log is the record; keep stderr quiet.
                pass

        return Handler


# ── Fixture extraction ──────────────────────────────────────────────────────


def _rewrite_strings(value: Any, rewrite: Any) -> Any:
    if isinstance(value, str):
        return rewrite(value)
    if isinstance(value, list):
        return [_rewrite_strings(v, rewrite) for v in value]
    if isinstance(value, dict):
        return {k: _rewrite_strings(v, rewrite) for k, v in value.items()}
    return value


def normalize_body(body: Any, synthetic_home: Path) -> Any:
    """Replace the run-specific values of a captured body (see module docs)."""
    homes = sorted({str(synthetic_home), os.path.realpath(synthetic_home)}, key=len, reverse=True)
    uuids: dict[str, str] = {}

    def invented_uuid(match: re.Match[str]) -> str:
        found = match.group(0).lower()
        if found not in uuids:
            uuids[found] = f"00000000-0000-7000-8000-{len(uuids) + 1:012d}"
        return uuids[found]

    def rewrite(text: str) -> str:
        for home in homes:
            text = text.replace(home, SYNTHETIC_HOME_PLACEHOLDER)
        text = UUID_RE.sub(invented_uuid, text)
        return SESSION_DATE_RE.sub("/sessions/YYYY/MM/DD/", text)

    normalized = _rewrite_strings(body, rewrite)
    leftover = [h for h in homes if h in json.dumps(normalized, ensure_ascii=False)]
    if leftover:
        raise SystemExit(f"normalization left the synthetic HOME in the body: {leftover}")
    return normalized


def canonicalize(value: Any) -> Any:
    """Mirror of ``canonicalize_json_value`` in ``crates/llm-api-proxy/src/scenario/mod.rs``."""
    if isinstance(value, dict):
        return {k: canonicalize(value[k]) for k in sorted(value) if k != "cache_control"}
    if isinstance(value, list):
        return [canonicalize(v) for v in value]
    return value


def first_main_inference(log_path: Path) -> dict[str, Any]:
    """The first ``POST /v1/responses`` sent by the main agent (not a reminder child)."""
    for line in log_path.read_text(encoding="utf-8").splitlines():
        entry = json.loads(line)
        if (
            entry["method"] == "POST"
            and entry["path"].split("?", 1)[0] == INFERENCE_PATH
            and entry["headers"].get("x-tbh-agent-role", "main") == "main"
        ):
            return entry
    raise SystemExit(f"{log_path}: no main-agent POST {INFERENCE_PATH} was captured")


def write_json(path: Path, value: Any) -> None:
    # Two-space indentation, `": "` separators and literal UTF-8 match
    # `serde_json::to_string_pretty`, so the files compare cleanly with what
    # the Rust fixture writer would produce.
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def extract(log_path: Path, synthetic_home: Path, out_dir: Path) -> None:
    entry = first_main_inference(log_path)
    body = normalize_body(entry["body"], synthetic_home)
    out_dir.mkdir(parents=True, exist_ok=True)
    write_json(out_dir / "request.json", canonicalize(body))
    tools = sorted((canonicalize(t) for t in body.get("tools", [])), key=lambda t: t.get("name", ""))
    write_json(out_dir / "tools.json", tools)


# ── End-to-end capture ──────────────────────────────────────────────────────


def muse_env(home: Path) -> dict[str, str]:
    """The isolated environment of a capture run: nothing from the caller but PATH."""
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        # Foreign personal context (Claude/Codex rules and skills) is read
        # from these; keep them inside the synthetic HOME.
        "CODEX_HOME": str(home / ".codex"),
        "CLAUDE_CONFIG_DIR": str(home / ".claude"),
        # Muse names its shell-sandbox temp root in the request. Without
        # TMPDIR, macOS falls back to the per-user /var/folders/… directory,
        # which identifies the capturing machine.
        "TMPDIR": str(home / "tmp"),
        "TBH_CREDENTIAL_BACKEND": "file",
        "TBH_DISABLE_TELEMETRY": "1",
        "META_API_KEY": INVENTED_API_KEY,
        "NO_PROXY": "127.0.0.1,localhost",
        "TERM": "dumb",
    }
    if "SYSTEMROOT" in os.environ:  # Windows processes need it to start at all.
        env["SYSTEMROOT"] = os.environ["SYSTEMROOT"]
    return env


def muse_exec_args(muse: str, port: int, prompt: str) -> list[str]:
    return [
        muse,
        "exec",
        "--base-url",
        f"http://127.0.0.1:{port}/v1",
        "--json",
        "--approval-mode",
        "never",
        "--approval-judge",
        "off",
        # Reminder agents add their own model calls; the capture wants the
        # main agent's request only.
        "--disable-reminders",
        "--no-foreign-personal-context",
        # Offers request_user_input (spec Q2) without a client to answer it.
        "--user-input-auto-resolve",
        "--max-model-steps",
        "1",
        prompt,
    ]


def capture(muse: str, catalog: Path, out_dir: Path, prompt: str, timeout: float) -> int:
    with tempfile.TemporaryDirectory(prefix="muse-capture-") as tmp:
        home = Path(tmp) / "home"
        workspace = home / "ws"
        workspace.mkdir(parents=True)
        (home / "tmp").mkdir()
        log_path = Path(tmp) / "capture.jsonl"
        server = CaptureServer(catalog.read_bytes(), log_path, DEFAULT_REPLY)
        thread = threading.Thread(target=server.httpd.serve_forever, daemon=True)
        thread.start()
        try:
            run = subprocess.run(
                muse_exec_args(muse, server.port, prompt),
                cwd=workspace,
                env=muse_env(home),
                capture_output=True,
                text=True,
                timeout=timeout,
            )
        finally:
            server.httpd.shutdown()
        if run.returncode != 0:
            sys.stderr.write(run.stderr)
            print(f"muse exec exited {run.returncode}", file=sys.stderr)
            return 1
        extract(log_path, home, out_dir)
        # The catalog the run was served is part of the fixture set.
        if catalog.resolve() != (out_dir / "models.json").resolve():
            shutil.copyfile(catalog, out_dir / "models.json")
    print(f"wrote {out_dir}/request.json and {out_dir}/tools.json")
    return 0


# ── CLI ─────────────────────────────────────────────────────────────────────


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)

    serve_p = sub.add_parser("serve", help="run the capture server until killed")
    serve_p.add_argument("--catalog", type=Path, required=True, help="catalog JSON served at /muse-code/models")
    serve_p.add_argument("--log", type=Path, required=True, help="JSONL request log (appended)")
    serve_p.add_argument("--port", type=int, default=0, help="port to bind on 127.0.0.1 (0 = any free port)")
    reply = serve_p.add_mutually_exclusive_group()
    reply.add_argument("--reply-text", default=DEFAULT_REPLY, help="assistant text of the canned Responses stream")
    reply.add_argument("--reject-inference", action="store_true", help="answer inference with HTTP 400 instead")

    extract_p = sub.add_parser("extract", help="write request.json + tools.json from a capture log")
    extract_p.add_argument("--log", type=Path, required=True)
    extract_p.add_argument("--home", type=Path, required=True, help="the synthetic HOME the capture ran in")
    extract_p.add_argument("--out", type=Path, required=True, help="fixture directory, e.g. agent-requests/muse/1.4.8")

    capture_p = sub.add_parser("capture", help="serve + one isolated `muse exec` run + extract")
    capture_p.add_argument("--catalog", type=Path, required=True)
    capture_p.add_argument("--out", type=Path, required=True)
    capture_p.add_argument("--muse", default=os.environ.get("AH_MUSE_BINARY") or shutil.which("muse"))
    capture_p.add_argument("--prompt", default=DEFAULT_PROMPT)
    capture_p.add_argument("--timeout", type=float, default=180.0)

    args = parser.parse_args(argv)
    if args.command == "serve":
        server = CaptureServer(
            args.catalog.read_bytes(), args.log, None if args.reject_inference else args.reply_text, args.port
        )
        print(f"listening 127.0.0.1:{server.port}", flush=True)
        try:
            server.httpd.serve_forever()
        except KeyboardInterrupt:
            pass
        return 0
    if args.command == "extract":
        extract(args.log, args.home, args.out)
        return 0
    if not args.muse:
        print("muse is not on PATH (set AH_MUSE_BINARY or pass --muse)", file=sys.stderr)
        return 2
    return capture(args.muse, args.catalog, args.out, args.prompt, args.timeout)


if __name__ == "__main__":
    sys.exit(main())
