#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Probe whether a real agent reloads on-disk credentials between retries.

This is a developer-operated experiment harness. It runs an installed agent
behind Agent Harbor's raw TLS MITM launcher, routes production hostnames to a
local backend, rewrites the agent credential file after the first intercepted
request, returns a retry-inducing fault, and records redacted auth fingerprints
on later attempts.

The first implemented probe is Codex API-key mode. It intentionally uses the
normal `api.openai.com` production hostname and Codex's native auth file so it
does not exercise custom-provider setup paths.
"""

from __future__ import annotations

import argparse
import hashlib
import http.server
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any


PRIMARY_CODEX_KEY = "sk-primary-agent-harbor-reload-probe"
ALTERNATE_CODEX_KEY = "sk-alternate-agent-harbor-reload-probe"


@dataclass(frozen=True)
class ProbeSpec:
    agent: str
    binary_name: str
    origin_host: str
    route_host: str
    credential_relative_path: Path
    primary_bearer: str
    alternate_bearer: str
    env: dict[str, str]
    command: list[str]


class ProbeBackend(http.server.ThreadingHTTPServer):
    def __init__(
        self,
        server_address: tuple[str, int],
        handler_class: type[http.server.BaseHTTPRequestHandler],
        *,
        credential_path: Path,
        result_path: Path,
        primary_bearer: str,
        alternate_bearer: str,
        fault_status: int,
    ) -> None:
        super().__init__(server_address, handler_class)
        self.credential_path = credential_path
        self.result_path = result_path
        self.primary_bearer = primary_bearer
        self.alternate_bearer = alternate_bearer
        self.fault_status = fault_status
        self.lock = threading.Lock()
        self.attempts: list[dict[str, Any]] = []
        self.switched_at_attempt: int | None = None


class ProbeHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self) -> None:
        self._handle()

    def do_POST(self) -> None:
        self._handle()

    def _handle(self) -> None:
        server = typed_server(self.server)
        length = int(self.headers.get("content-length", "0") or "0")
        body = self.rfile.read(length) if length else b""
        authorization = self.headers.get("authorization", "")

        with server.lock:
            attempt_number = len(server.attempts) + 1
            label = auth_label(
                authorization,
                primary_bearer=server.primary_bearer,
                alternate_bearer=server.alternate_bearer,
            )
            server.attempts.append(
                {
                    "attempt": attempt_number,
                    "method": self.command,
                    "path": self.path,
                    "auth_fingerprint": fingerprint(authorization),
                    "auth_label": label,
                    "body_bytes": len(body),
                }
            )

            if attempt_number == 1:
                write_codex_auth(server.credential_path, ALTERNATE_CODEX_KEY)
                server.switched_at_attempt = attempt_number
                payload = json.dumps(
                    {
                        "error": {
                            "message": "temporary fault from Agent Harbor credential reload probe"
                        }
                    }
                ).encode()
                self._send_json(server.fault_status, payload)
                return

        self._send_json(200, codex_success_payload())

    def _send_json(self, status: int, body: bytes) -> None:
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.send_header("connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, _format: str, *args: object) -> None:
        return


def typed_server(server: http.server.HTTPServer) -> ProbeBackend:
    assert isinstance(server, ProbeBackend)
    return server


def fingerprint(value: str) -> str:
    if not value:
        return "missing"
    return hashlib.sha256(value.encode()).hexdigest()[:16]


def auth_label(value: str, *, primary_bearer: str, alternate_bearer: str) -> str:
    if value == primary_bearer:
        return "primary"
    if value == alternate_bearer:
        return "alternate"
    if not value:
        return "missing"
    return "other"


def codex_success_payload() -> bytes:
    return json.dumps(
        {
            "id": "resp_agent_harbor_reload_probe",
            "object": "response",
            "model": "gpt-5.5",
            "output": [
                {
                    "type": "message",
                    "content": [{"type": "output_text", "text": "ok"}],
                }
            ],
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2},
        }
    ).encode()


def write_codex_auth(path: Path, api_key: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps({"auth_mode": "apikey", "OPENAI_API_KEY": api_key}, indent=2) + "\n"
    )
    path.chmod(0o600)


def codex_spec(work_dir: Path, codex_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    codex_home = home / ".codex"
    credential_path = codex_home / "auth.json"
    write_codex_auth(credential_path, PRIMARY_CODEX_KEY)
    return ProbeSpec(
        agent="codex",
        binary_name=codex_bin,
        origin_host="api.openai.com",
        route_host="api.openai.com",
        credential_relative_path=Path(".codex/auth.json"),
        primary_bearer=f"Bearer {PRIMARY_CODEX_KEY}",
        alternate_bearer=f"Bearer {ALTERNATE_CODEX_KEY}",
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "CODEX_HOME": str(codex_home),
        },
        command=[
            codex_bin,
            "exec",
            "--full-auto",
            "--model",
            "gpt-5.5",
            "Say hi.",
        ],
    )


def find_binary(name: str, explicit: str | None = None) -> str:
    if explicit:
        path = Path(explicit)
        if path.is_file():
            return str(path)
        raise SystemExit(f"{name} binary not found: {explicit}")
    found = shutil.which(name)
    if found:
        return found
    candidates = [
        Path("target/debug") / name,
        Path("target/release") / name,
    ]
    for candidate in candidates:
        if candidate.is_file():
            return str(candidate)
    raise SystemExit(f"{name} binary not found in PATH or target/{{debug,release}}")


def find_shim(explicit: str | None = None) -> str:
    if explicit:
        path = Path(explicit)
        if path.is_file():
            return str(path)
        raise SystemExit(f"command-trace shim not found: {explicit}")

    suffixes = [".dylib"] if sys.platform == "darwin" else [".so"]
    for directory in [Path("target/debug/deps"), Path("target/release/deps")]:
        if not directory.is_dir():
            continue
        for suffix in suffixes:
            matches = sorted(directory.glob(f"libah_command_trace_shim*{suffix}"))
            if matches:
                return str(matches[0])
    raise SystemExit("command-trace shim not found; build ah-command-trace-shim first")


def resolve_origins(host: str) -> list[str]:
    infos = socket.getaddrinfo(host, 443, type=socket.SOCK_STREAM)
    origins: list[str] = []
    seen: set[str] = set()
    for family in [socket.AF_INET, socket.AF_INET6]:
        for info in infos:
            if info[0] != family:
                continue
            address = info[4][0]
            origin = f"[{address}]:443" if ":" in address else f"{address}:443"
            if origin not in seen:
                seen.add(origin)
                origins.append(origin)
    if not origins:
        raise SystemExit(f"no socket origins resolved for {host}")
    return origins


def run_probe(args: argparse.Namespace) -> int:
    work_root = Path(args.work_dir) if args.work_dir else Path(tempfile.mkdtemp())
    work_root.mkdir(parents=True, exist_ok=True)
    out_dir = work_root / "mitm"
    result_path = work_root / "result.json"
    llm_proxy = find_binary("llm-api-proxy", args.llm_api_proxy)
    shim = find_shim(args.shim)

    if args.agent == "codex":
        spec = codex_spec(work_root, find_binary("codex", args.agent_binary))
        inject_ca_args = ["--inject-codex-ca"]
    else:
        raise SystemExit(f"unsupported agent: {args.agent}")

    backend = ProbeBackend(
        ("127.0.0.1", 0),
        ProbeHandler,
        credential_path=work_root / "home" / spec.credential_relative_path,
        result_path=result_path,
        primary_bearer=spec.primary_bearer,
        alternate_bearer=spec.alternate_bearer,
        fault_status=args.fault_status,
    )
    backend_thread = threading.Thread(target=backend.serve_forever, daemon=True)
    backend_thread.start()
    backend_url = f"http://127.0.0.1:{backend.server_address[1]}"
    route = f"{spec.route_host}={backend_url},backend={backend_url}"

    command = [
        llm_proxy,
        "raw-tls-mitm-launch",
        "--out-dir",
        str(out_dir),
        "--route",
        route,
        "--shim",
        shim,
        *inject_ca_args,
    ]
    for origin in resolve_origins(spec.origin_host):
        command.extend(["--origin", origin])
    command.append("--")
    command.extend(spec.command)

    env = os.environ.copy()
    env.update(spec.env)
    env.setdefault("AH_CMDTRACE_LOG", "0")
    env.setdefault("STACKABLE_HOOKS_LOG", "0")

    started = time.monotonic()
    try:
        completed = subprocess.run(
            command,
            env=env,
            cwd=args.cwd,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=args.timeout,
            check=False,
        )
        timed_out = False
    except subprocess.TimeoutExpired as exc:
        completed = subprocess.CompletedProcess(
            command, 124, stdout=exc.stdout or "", stderr=exc.stderr or ""
        )
        timed_out = True
    finally:
        backend.shutdown()
        backend.server_close()

    elapsed = round(time.monotonic() - started, 3)
    attempts = backend.attempts
    labels_after_switch = [
        attempt["auth_label"]
        for attempt in attempts
        if backend.switched_at_attempt is not None
        and attempt["attempt"] > backend.switched_at_attempt
    ]
    dynamic_reload_detected = "alternate" in labels_after_switch
    primary_reused_after_switch = "primary" in labels_after_switch
    classification = (
        "dynamic-reread"
        if dynamic_reload_detected
        else "cached-in-memory"
        if primary_reused_after_switch
        else "inconclusive"
    )

    result = {
        "agent": spec.agent,
        "origin_host": spec.origin_host,
        "route": route,
        "work_dir": str(work_root),
        "mitm_out_dir": str(out_dir),
        "child_exit_code": completed.returncode,
        "timed_out": timed_out,
        "elapsed_seconds": elapsed,
        "credential_switched_at_attempt": backend.switched_at_attempt,
        "dynamic_reload_detected": dynamic_reload_detected,
        "primary_reused_after_switch": primary_reused_after_switch,
        "classification": classification,
        "attempts": attempts,
        "stdout_tail": tail(completed.stdout),
        "stderr_tail": tail(completed.stderr),
    }
    result_path.write_text(json.dumps(result, indent=2) + "\n")

    print(json.dumps(result, indent=2))
    if not attempts:
        print("no backend attempts were captured", file=sys.stderr)
        return 1
    return 0


def tail(value: str, limit: int = 4000) -> str:
    if len(value) <= limit:
        return value
    return value[-limit:]


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("agent", choices=["codex"])
    parser.add_argument("--agent-binary", help="Path to the agent binary.")
    parser.add_argument("--llm-api-proxy", help="Path to llm-api-proxy.")
    parser.add_argument("--shim", help="Path to libah_command_trace_shim.")
    parser.add_argument("--work-dir", help="Directory for probe artifacts.")
    parser.add_argument("--cwd", default=os.getcwd(), help="Working directory for the child.")
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--fault-status", type=int, default=500)
    return parser.parse_args()


def main() -> int:
    return run_probe(parse_args())


if __name__ == "__main__":
    raise SystemExit(main())
