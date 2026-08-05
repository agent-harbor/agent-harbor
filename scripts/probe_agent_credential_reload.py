#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Probe whether a real agent reloads credentials between retries.

This is a developer-operated experiment harness. It runs an installed agent
behind Agent Harbor's raw TLS MITM launcher, routes production hostnames to a
local backend, rewrites file-backed agent credentials when the agent has a
native credential file, returns a retry-inducing fault, and records redacted
auth fingerprints on later attempts.

Implemented probes intentionally use production provider hostnames and native
agent credential inputs so they do not exercise custom-provider setup paths.
"""

from __future__ import annotations

import argparse
import base64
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
from typing import Any, Callable


TARGET_DIR = Path(os.environ["CARGO_TARGET_DIR"]) if os.environ.get("CARGO_TARGET_DIR") else Path("target")


def jwt_like_token(subject: str) -> str:
    def encode(value: dict[str, Any]) -> str:
        return (
            base64.urlsafe_b64encode(
                json.dumps(value, separators=(",", ":")).encode()
            )
            .decode()
            .rstrip("=")
        )

    return ".".join(
        [
            encode({"alg": "none", "typ": "JWT"}),
            encode(
                {
                    "sub": subject,
                    "iat": 1_767_225_600,
                    "exp": 4_102_444_800,
                }
            ),
            "agentharbor",
        ]
    )


PRIMARY_CODEX_KEY = "sk-primary-agent-harbor-reload-probe"
ALTERNATE_CODEX_KEY = "sk-alternate-agent-harbor-reload-probe"
PRIMARY_CODEX_CHATGPT_TOKEN = jwt_like_token("agent-harbor-codex-chatgpt-primary")
ALTERNATE_CODEX_CHATGPT_TOKEN = jwt_like_token("agent-harbor-codex-chatgpt-alternate")
PRIMARY_CLAUDE_KEY = "sk-ant-api03-primary-agent-harbor-reload-probe"
ALTERNATE_CLAUDE_KEY = "sk-ant-api03-alternate-agent-harbor-reload-probe"
PRIMARY_QWEN_KEY = "sk-primary-agent-harbor-qwen-reload-probe"
ALTERNATE_QWEN_KEY = "sk-alternate-agent-harbor-qwen-reload-probe"
PRIMARY_GEMINI_KEY = "AIza-primary-agent-harbor-gemini-reload-probe"
ALTERNATE_GEMINI_KEY = "AIza-alternate-agent-harbor-gemini-reload-probe"
PRIMARY_OPENCODE_KEY = "sk-primary-agent-harbor-opencode-reload-probe"
ALTERNATE_OPENCODE_KEY = "sk-alternate-agent-harbor-opencode-reload-probe"
PRIMARY_GOOSE_KEY = "sk-primary-agent-harbor-goose-reload-probe"
ALTERNATE_GOOSE_KEY = "sk-alternate-agent-harbor-goose-reload-probe"
PRIMARY_CURSOR_TOKEN = jwt_like_token("agent-harbor-cursor-primary")
ALTERNATE_CURSOR_TOKEN = jwt_like_token("agent-harbor-cursor-alternate")
PRIMARY_COPILOT_TOKEN = "github_pat_agent_harbor_copilot_primary"
ALTERNATE_COPILOT_TOKEN = "github_pat_agent_harbor_copilot_alternate"
PRIMARY_GROK_TOKEN = "grok-primary-agent-harbor-reload-probe"
ALTERNATE_GROK_TOKEN = "grok-alternate-agent-harbor-reload-probe"

SENSITIVE_PROVIDER_ENV = {
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_API_KEY_FILE",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CODEX_API_KEY",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_GITHUB_TOKEN",
    "GIT_ASKPASS",
    "GITHUB_ASKPASS",
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
    "GEMINI_API_KEY",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GOOSE_PROVIDER__API_KEY",
    "GOOGLE_API_KEY",
    "OPENAI_API_KEY",
    "OPENCODE_AUTH_CONTENT",
    "OPENCODE_API_KEY",
    "QWEN_API_KEY",
    "XAI_API_KEY",
}

ACTIVE_PROBE_AGENTS = (
    "codex",
    "claude",
    "qwen",
    "gemini",
    "opencode",
    "goose",
    "cursor",
    "copilot",
    "grok",
)

DISABLED_PROBE_REASONS = {
    "amp": (
        "amp transparent credential reload probe is disabled: "
        "the installed amp binary is the unrelated amp.rs editor, while the "
        "current Amp Code distribution is a Bun-compiled @ampcode/cli executable "
        "that needs a pinned launcher wrapper and capture sentinel before AH can "
        "safely run no-cost transparent fault experiments."
    ),
    "crush": (
        "crush transparent credential reload probe is disabled: "
        "the installed Go binary reached the real provider while the current "
        "LD_PRELOAD raw TLS MITM captured no backend attempts. Use this target "
        "only after AH has network-level transparent capture for Go binaries."
    ),
    "groq": (
        "groq transparent credential reload probe is disabled: "
        "Groq Code CLI is not installed in the current development environment. "
        "Add a pinned Groq Code binary or package wrapper and a capture sentinel "
        "before enabling this target."
    ),
    "openhands": (
        "openhands transparent credential reload probe is disabled: "
        "the current source-backed finding depends on OpenHands app-server, "
        "openhands-agent-server, and openhands-sdk runtime boundaries, and no "
        "safe no-cost installed-binary harness is available yet. Add a pinned "
        "uvx or packaged OpenHands launch path and a capture sentinel before "
        "enabling this target."
    ),
    "windsurf": (
        "windsurf transparent credential reload probe is disabled: "
        "the installed windsurf binary is the GUI editor/Cascade extension host, "
        "not a headless no-cost agent prompt harness. Add UI or extension-host "
        "automation with a capture sentinel before enabling this target."
    ),
}

ALL_PROBE_AGENTS = ACTIVE_PROBE_AGENTS + tuple(sorted(DISABLED_PROBE_REASONS))

FAULT_PROFILE_DEFAULT_STATUS = {
    "generic": 500,
    "openai_rate_limit": 429,
    "openai_usage_limit_reached": 429,
    "openai_usage_not_included": 429,
    "openai_insufficient_quota": 429,
    "anthropic_rate_limit": 429,
    "anthropic_overloaded": 529,
    "gemini_quota_exhausted": 429,
}

FAULT_PROFILES = tuple(FAULT_PROFILE_DEFAULT_STATUS)


CredentialWriter = Callable[[Path, str], None]
InferencePathMatcher = Callable[[str], bool]
SuccessResponder = Callable[[str], tuple[str, bytes]]


@dataclass(frozen=True)
class ProbeSpec:
    agent: str
    binary_name: str
    auth_scenario: str
    billing_model: str
    subscription_protocol: str
    origin_hosts: list[str]
    route_hosts: list[str]
    credential_path: Path | None
    credential_writer: CredentialWriter | None
    primary_secret: str
    alternate_secret: str
    is_inference_path: InferencePathMatcher
    success_response: SuccessResponder
    inject_ca_args: list[str]
    use_node_connect_shim: bool
    env: dict[str, str]
    command: list[str]


class ProbeBackend(http.server.ThreadingHTTPServer):
    def __init__(
        self,
        server_address: tuple[str, int],
        handler_class: type[http.server.BaseHTTPRequestHandler],
        *,
        credential_path: Path | None,
        credential_writer: CredentialWriter | None,
        result_path: Path,
        primary_secret: str,
        alternate_secret: str,
        fault_status: int,
        fault_profile: str,
        is_inference_path: InferencePathMatcher,
        success_response: SuccessResponder,
    ) -> None:
        super().__init__(server_address, handler_class)
        self.credential_path = credential_path
        self.credential_writer = credential_writer
        self.result_path = result_path
        self.primary_secret = primary_secret
        self.alternate_secret = alternate_secret
        self.fault_status = fault_status
        self.fault_profile = fault_profile
        self.is_inference_path = is_inference_path
        self.success_response = success_response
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
        headers = {key.lower(): value for key, value in self.headers.items()}

        with server.lock:
            attempt_number = len(server.attempts) + 1
            is_inference = server.is_inference_path(self.path)
            label = auth_label(
                headers,
                primary_secret=server.primary_secret,
                alternate_secret=server.alternate_secret,
            )
            server.attempts.append(
                {
                    "attempt": attempt_number,
                    "method": self.command,
                    "path": self.path,
                    "auth_fingerprint": auth_fingerprint(headers),
                    "auth_label": label,
                    "auth_header_names": auth_header_names(headers),
                    "body_bytes": len(body),
                    "is_inference": is_inference,
                }
            )

            if not is_inference:
                content_type, payload = server.success_response(self.path)
                self._send_body(200, payload, content_type)
                return

            if server.switched_at_attempt is None:
                if server.credential_path is not None and server.credential_writer is not None:
                    server.credential_writer(server.credential_path, server.alternate_secret)
                server.switched_at_attempt = attempt_number
                status, payload, content_type, extra_headers = fault_response(
                    server.fault_profile,
                    server.fault_status,
                )
                self._send_body(status, payload, content_type, extra_headers)
                return

        content_type, payload = server.success_response(self.path)
        self._send_body(200, payload, content_type)

    def _send_body(
        self,
        status: int,
        body: bytes,
        content_type: str,
        extra_headers: dict[str, str] | None = None,
    ) -> None:
        self.send_response(status)
        self.send_header("content-type", content_type)
        for key, value in (extra_headers or {}).items():
            self.send_header(key, value)
        self.send_header("content-length", str(len(body)))
        self.send_header("x-github-request-id", "AH-PROBE")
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


def auth_header_names(headers: dict[str, str]) -> list[str]:
    names: list[str] = []
    for name in headers:
        normalized = name.lower()
        if (
            "auth" in normalized
            or "api-key" in normalized
            or normalized in {"x-goog-api-key", "x-api-key"}
        ):
            names.append(name)
    return sorted(names)


def auth_fingerprint(headers: dict[str, str]) -> str:
    values = [
        headers[name]
        for name in auth_header_names(headers)
        if headers.get(name, "").strip()
    ]
    if not values:
        return "missing"
    return fingerprint("\n".join(values))


def auth_label(
    headers: dict[str, str], *, primary_secret: str, alternate_secret: str
) -> str:
    values = list(headers.values())
    if any(primary_secret in value for value in values):
        return "primary"
    if any(alternate_secret in value for value in values):
        return "alternate"
    if not auth_header_names(headers):
        return "missing"
    return "other"


def codex_inference_path(target: str) -> bool:
    path = normalized_path(target)
    return path.startswith("/v1/responses") or path.startswith(
        "/backend-api/codex/responses"
    )


def claude_inference_path(target: str) -> bool:
    return normalized_path(target).startswith("/v1/messages")


def openai_compatible_inference_path(target: str) -> bool:
    path = normalized_path(target)
    return path.startswith("/v1/chat/completions") or path.startswith("/v1/responses")


def grok_inference_path(target: str) -> bool:
    path = normalized_path(target)
    return path.startswith("/v1/responses") or path.startswith("/v1/chat/completions")


def gemini_inference_path(target: str) -> bool:
    path = normalized_path(target)
    return ":generateContent" in path or ":streamGenerateContent" in path


def cursor_inference_path(target: str) -> bool:
    path = normalized_path(target)
    return path.endswith("/agent.v1.AgentService/RunSSE") or path.endswith(
        "/agent.v1.AgentService/Run"
    )


def copilot_inference_path(target: str) -> bool:
    path = normalized_path(target)
    return path.endswith("/models") or "chat/completions" in path or path.endswith("/responses")


def normalized_path(target: str) -> str:
    path = target
    if "://" in target:
        after_scheme = target.split("://", 1)[1]
        slash = after_scheme.find("/")
        path = "/" if slash == -1 else after_scheme[slash:]
    return path.split("?", 1)[0]


def fault_response(
    fault_profile: str,
    fault_status: int,
) -> tuple[int, bytes, str, dict[str, str]]:
    retry_headers = {"retry-after": "1"}
    if fault_profile == "generic":
        return (
            fault_status,
            json.dumps(
                {
                    "error": {
                        "message": "temporary fault from Agent Harbor credential reload probe"
                    }
                }
            ).encode(),
            "application/json",
            {},
        )
    if fault_profile == "openai_rate_limit":
        return (
            fault_status,
            json.dumps(
                {
                    "error": {
                        "message": "Rate limit reached. Please try again in 1s.",
                        "type": "rate_limit_exceeded",
                        "param": None,
                        "code": "rate_limit_exceeded",
                    }
                }
            ).encode(),
            "application/json",
            retry_headers,
        )
    if fault_profile == "openai_usage_limit_reached":
        return (
            fault_status,
            json.dumps(
                {
                    "error": {
                        "message": "You have reached your weekly usage limit.",
                        "type": "usage_limit_reached",
                        "param": None,
                        "code": "usage_limit_reached",
                    }
                }
            ).encode(),
            "application/json",
            {},
        )
    if fault_profile == "openai_usage_not_included":
        return (
            fault_status,
            json.dumps(
                {
                    "error": {
                        "message": "This model is not included in your current plan.",
                        "type": "usage_not_included",
                        "param": None,
                        "code": "usage_not_included",
                    }
                }
            ).encode(),
            "application/json",
            {},
        )
    if fault_profile == "openai_insufficient_quota":
        return (
            fault_status,
            json.dumps(
                {
                    "error": {
                        "message": "You exceeded your current quota.",
                        "type": "insufficient_quota",
                        "param": None,
                        "code": "insufficient_quota",
                    }
                }
            ).encode(),
            "application/json",
            {},
        )
    if fault_profile == "anthropic_rate_limit":
        return (
            fault_status,
            json.dumps(
                {
                    "type": "error",
                    "error": {
                        "type": "rate_limit_error",
                        "message": "Rate limit exceeded. Please retry later.",
                    },
                }
            ).encode(),
            "application/json",
            retry_headers,
        )
    if fault_profile == "anthropic_overloaded":
        return (
            fault_status,
            json.dumps(
                {
                    "type": "error",
                    "error": {
                        "type": "overloaded_error",
                        "message": "Overloaded. Please retry later.",
                    },
                }
            ).encode(),
            "application/json",
            retry_headers,
        )
    if fault_profile == "gemini_quota_exhausted":
        return (
            fault_status,
            json.dumps(
                {
                    "error": {
                        "code": fault_status,
                        "message": "Quota exhausted for the selected model.",
                        "status": "RESOURCE_EXHAUSTED",
                        "details": [
                            {
                                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                                "reason": "QUOTA_EXHAUSTED",
                                "domain": "googleapis.com",
                                "metadata": {
                                    "service": "generativelanguage.googleapis.com"
                                },
                            }
                        ],
                    }
                }
            ).encode(),
            "application/json",
            {},
        )
    raise ValueError(f"unknown fault profile: {fault_profile}")


def codex_success_response(path: str) -> tuple[str, bytes]:
    request_path = normalized_path(path)
    if request_path.startswith("/backend-api/plugins/") or request_path.startswith(
        "/backend-api/connectors/"
    ):
        return ("application/json", b'{"items":[]}')
    if request_path.startswith("/backend-api/codex/models"):
        return (
            "application/json",
            json.dumps(
                {
                    "models": [
                        {
                            "prefer_websockets": False,
                            "support_verbosity": True,
                            "default_verbosity": "low",
                            "apply_patch_tool_type": "freeform",
                            "input_modalities": ["text"],
                            "truncation_policy": {"mode": "tokens", "limit": 10000},
                            "supports_parallel_tool_calls": True,
                            "context_window": 272000,
                            "max_context_window": 1000000,
                            "reasoning_summary_format": "experimental",
                            "default_reasoning_summary": "none",
                            "slug": "gpt-5.5",
                            "display_name": "gpt-5.5",
                            "description": "Agent Harbor reload probe model",
                            "default_reasoning_level": "low",
                            "supports_image_detail_original": False,
                        }
                    ],
                    "default_model": "gpt-5.5",
                }
            ).encode(),
        )
    if request_path.startswith("/backend-api/codex/responses"):
        return ("application/json", b'{"items":[]}')

    return (
        "application/json",
        json.dumps(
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
        ).encode(),
    )


def claude_success_response(_path: str) -> tuple[str, bytes]:
    return (
        "application/json",
        json.dumps(
            {
                "id": "msg_agent_harbor_reload_probe",
                "type": "message",
                "role": "assistant",
                "model": "claude-sonnet-4-5-20250929",
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn",
                "stop_sequence": None,
                "usage": {
                    "input_tokens": 1,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "output_tokens": 1,
                },
            }
        ).encode(),
    )


def openai_compatible_success_response(path: str) -> tuple[str, bytes]:
    request_path = normalized_path(path)
    if request_path.startswith("/v1/responses"):
        return codex_success_response(path)
    return (
        "application/json",
        json.dumps(
            {
                "id": "chatcmpl_agent_harbor_reload_probe",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": "gpt-4o",
                "choices": [
                    {
                        "index": 0,
                        "message": {"role": "assistant", "content": "ok"},
                        "finish_reason": "stop",
                    }
                ],
                "usage": {
                    "prompt_tokens": 1,
                    "completion_tokens": 1,
                    "total_tokens": 2,
                },
            }
        ).encode(),
    )


def gemini_success_response(path: str) -> tuple[str, bytes]:
    payload = {
        "candidates": [
            {
                "content": {"parts": [{"text": "ok"}], "role": "model"},
                "finishReason": "STOP",
                "index": 0,
            }
        ],
        "usageMetadata": {
            "promptTokenCount": 1,
            "candidatesTokenCount": 1,
            "totalTokenCount": 2,
        },
        "modelVersion": "gemini-2.5-flash",
    }
    if ":streamGenerateContent" in normalized_path(path) or "alt=sse" in path:
        body = "data: " + json.dumps(payload) + "\n\n"
        return ("text/event-stream", body.encode())
    return ("application/json", json.dumps(payload).encode())


def cursor_success_response(path: str) -> tuple[str, bytes]:
    request_path = normalized_path(path)
    if request_path.endswith("/aiserver.v1.DashboardService/GetMe"):
        return ("application/proto", cursor_get_me_response())
    if request_path.endswith("/aiserver.v1.AiService/GetUsableModels"):
        return ("application/proto", cursor_model_list("gpt-4o"))
    if request_path.endswith("/aiserver.v1.AiService/GetDefaultModelForCli"):
        return ("application/proto", cursor_default_model("gpt-4o"))
    if "/agent.v1.AgentService/" in request_path:
        body = b"".join(
            [
                cursor_connect_frame(0x00, cursor_agent_text_delta("ok")),
                cursor_connect_frame(0x00, cursor_agent_turn_ended()),
                cursor_connect_end_stream(),
            ]
        )
        return ("application/connect+proto", body)
    if "/aiserver.v1." in request_path:
        return ("application/proto", b"")
    return ("application/json", b"{}")


def copilot_success_response(path: str) -> tuple[str, bytes]:
    request_path = normalized_path(path)
    if request_path.startswith("/copilot/mcp_registry"):
        return ("application/json", b'{"mcp_registries":[]}')
    if request_path.startswith("/copilot_internal/user"):
        return (
            "application/json",
            json.dumps(
                {
                    "login": "agent-harbor",
                    "chat_enabled": True,
                    "copilot_plan": "individual",
                    "access_type_sku": "pro",
                    "token_based_billing": True,
                    "restricted_telemetry": False,
                    "endpoints": {
                        "api": "https://api.individual.githubcopilot.com",
                        "proxy": "https://api.individual.githubcopilot.com",
                        "telemetry": "https://telemetry.individual.githubcopilot.com/telemetry",
                    },
                    "quota_snapshots": {
                        "chat": {
                            "entitlement": 1000,
                            "remaining": 999,
                            "percent_remaining": 99,
                            "has_quota": True,
                        },
                        "premium_interactions": {
                            "entitlement": 1000,
                            "remaining": 999,
                            "percent_remaining": 99,
                            "has_quota": True,
                        },
                    },
                }
            ).encode(),
        )
    if request_path.startswith("/copilot_internal/managed_settings"):
        return ("application/json", b"{}")
    if request_path.startswith("/copilot_internal/content_exclusion"):
        return ("application/json", b"[]")
    if request_path.startswith("/agents/"):
        return ("application/json", b'{"agents":[]}')
    if request_path.endswith("/models"):
        return (
            "application/json",
            json.dumps(
                {
                    "object": "list",
                    "data": [
                        {
                            "id": "gpt-4o",
                            "object": "model",
                            "owned_by": "github-copilot",
                        }
                    ],
                }
            ).encode(),
        )
    if "chat/completions" in request_path:
        return openai_compatible_success_response(path)
    if request_path.endswith("/responses"):
        return codex_success_response(path)
    if "telemetry" in request_path:
        return ("application/json", b"{}")
    return ("application/json", b"{}")


def cursor_get_me_response() -> bytes:
    out = bytearray()
    proto_string(out, 1, "test-auth-id")
    proto_varint_field(out, 2, 1)
    proto_string(out, 3, "test@example.com")
    proto_string(out, 4, "Test")
    proto_string(out, 5, "User")
    return bytes(out)


def cursor_model_list(model: str) -> bytes:
    details = cursor_model_details(model)
    out = bytearray()
    proto_len(out, 1, details)
    return bytes(out)


def cursor_default_model(model: str) -> bytes:
    return cursor_model_list(model)


def cursor_model_details(model: str) -> bytes:
    out = bytearray()
    proto_string(out, 1, model)
    proto_string(out, 3, model)
    proto_string(out, 4, model)
    proto_string(out, 5, model)
    proto_string(out, 6, model)
    return bytes(out)


def cursor_agent_text_delta(text: str) -> bytes:
    text_delta = bytearray()
    proto_string(text_delta, 1, text)

    interaction_update = bytearray()
    proto_len(interaction_update, 1, bytes(text_delta))

    server_message = bytearray()
    proto_len(server_message, 1, bytes(interaction_update))
    return bytes(server_message)


def cursor_agent_turn_ended() -> bytes:
    interaction_update = bytearray()
    proto_len(interaction_update, 14, b"")

    server_message = bytearray()
    proto_len(server_message, 1, bytes(interaction_update))
    return bytes(server_message)


def cursor_connect_frame(flags: int, payload: bytes) -> bytes:
    return bytes([flags]) + len(payload).to_bytes(4, "big") + payload


def cursor_connect_end_stream() -> bytes:
    return cursor_connect_frame(0x02, b"{}")


def proto_string(out: bytearray, field: int, value: str) -> None:
    proto_len(out, field, value.encode())


def proto_len(out: bytearray, field: int, value: bytes) -> None:
    proto_key(out, field, 2)
    proto_varint(out, len(value))
    out.extend(value)


def proto_varint_field(out: bytearray, field: int, value: int) -> None:
    proto_key(out, field, 0)
    proto_varint(out, value)


def proto_key(out: bytearray, field: int, wire_type: int) -> None:
    proto_varint(out, (field << 3) | wire_type)


def proto_varint(out: bytearray, value: int) -> None:
    while value >= 0x80:
        out.append((value & 0x7F) | 0x80)
        value >>= 7
    out.append(value)


def write_codex_auth(path: Path, api_key: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps({"auth_mode": "apikey", "OPENAI_API_KEY": api_key}, indent=2) + "\n"
    )
    path.chmod(0o600)


def write_codex_chatgpt_auth(path: Path, access_token: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    id_token = jwt_like_token(f"{fingerprint(access_token)}-id")
    refresh_token = f"refresh-{fingerprint(access_token)}"
    path.write_text(
        json.dumps(
            {
                "auth_mode": "chatgpt",
                "chatgpt_account_id": "acct_agent_harbor_probe",
                "tokens": {
                    "access_token": access_token,
                    "id_token": id_token,
                    "refresh_token": refresh_token,
                    "account_id": "acct_agent_harbor_probe",
                },
                "last_refresh": "2026-05-21T00:00:00Z",
            },
            indent=2,
        )
        + "\n"
    )
    path.chmod(0o600)


def write_plain_secret(path: Path, secret: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(secret + "\n")
    path.chmod(0o600)


def write_qwen_settings(path: Path, api_key: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "security": {
                    "auth": {
                        "selectedType": "openai",
                        "apiKey": api_key,
                    }
                },
                "privacy": {"usageStatisticsEnabled": False},
                "telemetry": {"enabled": False},
                "ui": {"hideTips": True},
                "tools": {"approvalMode": "yolo"},
            },
            indent=2,
        )
        + "\n"
    )
    path.chmod(0o600)


def write_opencode_auth(path: Path, api_key: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps({"openai": {"type": "api", "key": api_key}}, indent=2) + "\n"
    )
    path.chmod(0o600)


def write_opencode_config(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "$schema": "https://opencode.ai/config.json",
                "model": "openai/gpt-4o",
                "small_model": "openai/gpt-4o-mini",
                "share": "disabled",
                "autoupdate": False,
                "enabled_providers": ["openai"],
                "provider": {
                    "openai": {
                        "models": {
                            "gpt-4o": {
                                "name": "gpt-4o",
                                "limit": {
                                    "context": 128000,
                                    "output": 4096,
                                },
                            },
                            "gpt-4o-mini": {
                                "name": "gpt-4o-mini",
                                "limit": {
                                    "context": 128000,
                                    "output": 4096,
                                },
                            },
                        }
                    }
                },
            },
            indent=2,
        )
        + "\n"
    )


def write_goose_secrets(path: Path, api_key: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"OPENAI_API_KEY: {json.dumps(api_key)}\n")
    path.chmod(0o600)


def write_goose_config(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        "\n".join(
            [
                "GOOSE_PROVIDER: openai",
                "GOOSE_MODEL: gpt-4o",
                "GOOSE_MODE: auto",
                "GOOSE_TELEMETRY_ENABLED: false",
                "extensions: {}",
                "",
            ]
        )
    )


def write_grok_auth(path: Path, access_token: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {
                    "key": access_token,
                    "auth_mode": "oidc",
                    "refresh_token": f"{access_token}-refresh",
                    "expires_at": "2099-01-01T00:00:00.000Z",
                    "create_time": "2026-01-01T00:00:00.000Z",
                    "user_id": "agent-harbor-reload-probe",
                    "email": "reload-probe@example.invalid",
                    "oidc_issuer": "https://auth.x.ai",
                    "oidc_client_id": "b1a00492-073a-47ea-816f-4c329264a828",
                }
            },
            indent=2,
        )
        + "\n"
    )
    path.chmod(0o600)


def write_grok_config(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        "\n".join(
            [
                "[ui]",
                'permission_mode = "always-approve"',
                "project_picker_disabled = true",
                "auto_update = false",
                "auto_update_checks = false",
                "",
                "[models]",
                'default = "grok-build"',
                "",
                "[model.grok-build]",
                'model = "grok-build"',
                'api_backend = "responses"',
                'env_key = "XAI_API_KEY"',
                "",
            ]
        )
    )


def write_gemini_settings(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "security": {"auth": {"selectedType": "gemini-api-key"}},
                "telemetry": {"enabled": False},
            },
            indent=2,
        )
        + "\n"
    )


def write_cursor_auth(path: Path, access_token: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "accessToken": access_token,
                "refreshToken": f"{access_token}-refresh",
                "apiKey": f"{access_token}-api-key",
            },
            indent=2,
        )
        + "\n"
    )
    path.chmod(0o600)


def write_cursor_config(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "version": 1,
                "approvalMode": "unrestricted",
                "permissions": {"allow": ["Shell(*)"], "deny": []},
                "network": {"useHttp1ForAgent": True},
                "sandbox": {"mode": "disabled", "networkAccess": "allow_all"},
            },
            indent=2,
        )
        + "\n"
    )


def write_copilot_config(path: Path, working_dir: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "theme": "dark",
                "trusted_folders": [".", str(working_dir)],
                "storeTokenPlaintext": True,
                "stream": False,
            },
            indent=2,
        )
        + "\n"
    )


def sh_quote(value: str) -> str:
    return "'" + value.replace("'", "'\"'\"'") + "'"


def codex_spec(work_dir: Path, codex_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    codex_home = home / ".codex"
    credential_path = codex_home / "auth.json"
    write_codex_auth(credential_path, PRIMARY_CODEX_KEY)
    return ProbeSpec(
        agent="codex",
        binary_name=codex_bin,
        auth_scenario="api-key",
        billing_model="metered-api-key",
        subscription_protocol="not-applicable",
        origin_hosts=["api.openai.com", "chatgpt.com"],
        route_hosts=["api.openai.com", "chatgpt.com"],
        credential_path=credential_path,
        credential_writer=write_codex_auth,
        primary_secret=PRIMARY_CODEX_KEY,
        alternate_secret=ALTERNATE_CODEX_KEY,
        is_inference_path=codex_inference_path,
        success_response=codex_success_response,
        inject_ca_args=[
            "--inject-codex-ca",
            "--inject-curl-ca",
            "--inject-node-extra-ca",
        ],
        use_node_connect_shim=False,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "CODEX_HOME": str(codex_home),
            "CODEX_QUIET_MODE": "1",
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


def codex_chatgpt_subscription_spec(work_dir: Path, codex_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    codex_home = home / ".codex"
    credential_path = codex_home / "auth.json"
    write_codex_chatgpt_auth(credential_path, PRIMARY_CODEX_CHATGPT_TOKEN)
    return ProbeSpec(
        agent="codex",
        binary_name=codex_bin,
        auth_scenario="chatgpt-subscription",
        billing_model="subscription",
        subscription_protocol="codex-chatgpt-backend",
        origin_hosts=["chatgpt.com", "api.openai.com"],
        route_hosts=["chatgpt.com", "api.openai.com"],
        credential_path=credential_path,
        credential_writer=write_codex_chatgpt_auth,
        primary_secret=PRIMARY_CODEX_CHATGPT_TOKEN,
        alternate_secret=ALTERNATE_CODEX_CHATGPT_TOKEN,
        is_inference_path=codex_inference_path,
        success_response=codex_success_response,
        inject_ca_args=[
            "--inject-codex-ca",
            "--inject-curl-ca",
            "--inject-node-extra-ca",
        ],
        use_node_connect_shim=False,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "CODEX_HOME": str(codex_home),
            "CODEX_QUIET_MODE": "1",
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


def claude_spec(work_dir: Path, claude_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    claude_dir = home / ".claude"
    credential_path = claude_dir / "agent-harbor-api-key.txt"
    helper_path = claude_dir / "agent-harbor-api-key-helper.sh"
    settings_path = claude_dir / "settings.json"
    write_plain_secret(credential_path, PRIMARY_CLAUDE_KEY)
    helper_path.parent.mkdir(parents=True, exist_ok=True)
    helper_path.write_text(f"#!/bin/sh\ncat {sh_quote(str(credential_path))}\n")
    helper_path.chmod(0o700)
    settings_path.write_text(
        json.dumps(
            {
                "apiKeyHelper": str(helper_path),
                "permissions": {"defaultMode": "bypassPermissions"},
                "hooks": {},
                "statusLine": {"type": "command", "command": "printf ''"},
            },
            indent=2,
        )
        + "\n"
    )
    return ProbeSpec(
        agent="claude",
        binary_name=claude_bin,
        auth_scenario="api-key-helper",
        billing_model="subscription-or-api-key",
        subscription_protocol="claude-code-oauth-bearer",
        origin_hosts=["api.anthropic.com"],
        route_hosts=["api.anthropic.com"],
        credential_path=credential_path,
        credential_writer=write_plain_secret,
        primary_secret=PRIMARY_CLAUDE_KEY,
        alternate_secret=ALTERNATE_CLAUDE_KEY,
        is_inference_path=claude_inference_path,
        success_response=claude_success_response,
        inject_ca_args=["--inject-node-extra-ca", "--inject-curl-ca"],
        use_node_connect_shim=False,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "DISABLE_AUTOUPDATER": "1",
            # Force Claude Code to ask the helper again between retry attempts.
            "CLAUDE_CODE_API_KEY_HELPER_TTL_MS": "0",
        },
        command=[
            claude_bin,
            "--print",
            "--no-session-persistence",
            "--dangerously-skip-permissions",
            "--settings",
            str(settings_path),
            "--model",
            "claude-sonnet-4-5-20250929",
            "Say hi.",
        ],
    )


def qwen_spec(work_dir: Path, qwen_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    settings_path = home / ".qwen" / "settings.json"
    write_qwen_settings(settings_path, PRIMARY_QWEN_KEY)
    return ProbeSpec(
        agent="qwen",
        binary_name=qwen_bin,
        auth_scenario="openai-compatible-api-key",
        billing_model="metered-api-key",
        subscription_protocol="not-applicable",
        origin_hosts=["api.openai.com"],
        route_hosts=["api.openai.com"],
        credential_path=settings_path,
        credential_writer=write_qwen_settings,
        primary_secret=PRIMARY_QWEN_KEY,
        alternate_secret=ALTERNATE_QWEN_KEY,
        is_inference_path=openai_compatible_inference_path,
        success_response=openai_compatible_success_response,
        inject_ca_args=["--inject-node-extra-ca", "--inject-curl-ca"],
        use_node_connect_shim=False,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "QWEN_CODE_NO_RELAUNCH": "true",
            "QWEN_DEFAULT_AUTH_TYPE": "openai",
            "NO_COLOR": "1",
        },
        command=[
            qwen_bin,
            "--auth-type",
            "openai",
            "--openai-base-url",
            "https://api.openai.com/v1",
            "--model",
            "gpt-4o",
            "--approval-mode",
            "yolo",
            "--output-format",
            "text",
            "--prompt",
            "Say hi.",
        ],
    )


def gemini_spec(work_dir: Path, gemini_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    gemini_home = home / ".gemini"
    settings_path = gemini_home / "settings.json"
    write_gemini_settings(settings_path)
    return ProbeSpec(
        agent="gemini",
        binary_name=gemini_bin,
        auth_scenario="gemini-api-key",
        billing_model="metered-api-key",
        subscription_protocol="google-code-assist-oauth-unverified",
        origin_hosts=["generativelanguage.googleapis.com"],
        route_hosts=["generativelanguage.googleapis.com"],
        credential_path=None,
        credential_writer=None,
        primary_secret=PRIMARY_GEMINI_KEY,
        alternate_secret=ALTERNATE_GEMINI_KEY,
        is_inference_path=gemini_inference_path,
        success_response=gemini_success_response,
        inject_ca_args=["--inject-node-extra-ca"],
        use_node_connect_shim=True,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "GEMINI_CLI_HOME": str(gemini_home),
            "GEMINI_CLI_NO_RELAUNCH": "true",
            "GEMINI_API_KEY": PRIMARY_GEMINI_KEY,
            "NO_COLOR": "1",
        },
        command=[
            gemini_bin,
            "--prompt",
            "Say hi.",
            "--model",
            "gemini-2.5-flash",
            "--skip-trust",
            "--output-format",
            "text",
        ],
    )


def opencode_spec(work_dir: Path, opencode_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    project_dir = work_dir / "project"
    project_dir.mkdir(parents=True, exist_ok=True)
    auth_path = home / ".local" / "share" / "opencode" / "auth.json"
    config_path = home / ".config" / "opencode" / "opencode.json"
    write_opencode_auth(auth_path, PRIMARY_OPENCODE_KEY)
    write_opencode_config(config_path)
    return ProbeSpec(
        agent="opencode",
        binary_name=opencode_bin,
        auth_scenario="openai-api-key",
        billing_model="metered-api-key",
        subscription_protocol="not-applicable",
        origin_hosts=["api.openai.com"],
        route_hosts=["api.openai.com"],
        credential_path=auth_path,
        credential_writer=write_opencode_auth,
        primary_secret=PRIMARY_OPENCODE_KEY,
        alternate_secret=ALTERNATE_OPENCODE_KEY,
        is_inference_path=openai_compatible_inference_path,
        success_response=openai_compatible_success_response,
        inject_ca_args=["--inject-node-extra-ca", "--inject-curl-ca"],
        use_node_connect_shim=False,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_DATA_HOME": str(home / ".local" / "share"),
            "XDG_CACHE_HOME": str(home / ".cache"),
            "XDG_STATE_HOME": str(home / ".local" / "state"),
            "NO_COLOR": "1",
        },
        command=[
            opencode_bin,
            "run",
            "--pure",
            "--model",
            "openai/gpt-4o",
            "--format",
            "json",
            "--dangerously-skip-permissions",
            "--title",
            "Agent Harbor Probe",
            "--dir",
            str(project_dir),
            "Say hi.",
        ],
    )


def goose_spec(work_dir: Path, goose_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    config_dir = home / ".config" / "goose"
    secrets_path = config_dir / "secrets.yaml"
    write_goose_config(config_dir / "config.yaml")
    write_goose_secrets(secrets_path, PRIMARY_GOOSE_KEY)
    return ProbeSpec(
        agent="goose",
        binary_name=goose_bin,
        auth_scenario="openai-api-key",
        billing_model="metered-api-key",
        subscription_protocol="not-applicable",
        origin_hosts=["api.openai.com"],
        route_hosts=["api.openai.com"],
        credential_path=secrets_path,
        credential_writer=write_goose_secrets,
        primary_secret=PRIMARY_GOOSE_KEY,
        alternate_secret=ALTERNATE_GOOSE_KEY,
        is_inference_path=openai_compatible_inference_path,
        success_response=openai_compatible_success_response,
        inject_ca_args=["--inject-curl-ca"],
        use_node_connect_shim=False,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_DATA_HOME": str(home / ".local" / "share"),
            "XDG_CACHE_HOME": str(home / ".cache"),
            "GOOSE_DISABLE_KEYRING": "1",
            "GOOSE_PROVIDER": "openai",
            "GOOSE_MODEL": "gpt-4o",
            "GOOSE_MODE": "auto",
            "GOOSE_TELEMETRY_ENABLED": "false",
        },
        command=[
            goose_bin,
            "run",
            "--no-session",
            "--no-profile",
            "--provider",
            "openai",
            "--model",
            "gpt-4o",
            "--max-turns",
            "1",
            "--output-format",
            "text",
            "--text",
            "Say hi.",
        ],
    )


def grok_spec(work_dir: Path, grok_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    project_dir = work_dir / "project"
    project_dir.mkdir(parents=True, exist_ok=True)
    grok_home = home / ".grok"
    credential_path = grok_home / "auth.json"
    write_grok_auth(credential_path, PRIMARY_GROK_TOKEN)
    write_grok_config(grok_home / "config.toml")
    return ProbeSpec(
        agent="grok",
        binary_name=grok_bin,
        auth_scenario="xai-auth-json-bearer",
        billing_model="subscription-or-api-key",
        subscription_protocol="xai-oauth-bearer",
        origin_hosts=["cli-chat-proxy.grok.com", "api.x.ai"],
        route_hosts=["cli-chat-proxy.grok.com", "api.x.ai"],
        credential_path=credential_path,
        credential_writer=write_grok_auth,
        primary_secret=PRIMARY_GROK_TOKEN,
        alternate_secret=ALTERNATE_GROK_TOKEN,
        is_inference_path=grok_inference_path,
        success_response=openai_compatible_success_response,
        inject_ca_args=[
            "--inject-curl-ca",
            "--disable-http2",
            "--child-env-template",
            "HTTPS_PROXY=http://{mitm_addr}",
            "--child-env-template",
            "HTTP_PROXY=http://{mitm_addr}",
            "--child-env-template",
            "ALL_PROXY=http://{mitm_addr}",
            "--child-env-template",
            "https_proxy=http://{mitm_addr}",
            "--child-env-template",
            "http_proxy=http://{mitm_addr}",
            "--child-env-template",
            "all_proxy=http://{mitm_addr}",
            "--child-env-template",
            "NO_PROXY=localhost,127.0.0.1,::1",
            "--child-env-template",
            "no_proxy=localhost,127.0.0.1,::1",
        ],
        use_node_connect_shim=False,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "GROK_HOME": str(grok_home),
            "NO_COLOR": "1",
        },
        command=[
            grok_bin,
            "-p",
            "Say hi.",
            "--cwd",
            str(project_dir),
            "--always-approve",
            "--no-subagents",
            "--max-turns",
            "2",
            "--output-format",
            "plain",
            "-m",
            "grok-build",
        ],
    )


def cursor_spec(work_dir: Path, cursor_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    project_dir = work_dir / "project"
    project_dir.mkdir(parents=True, exist_ok=True)
    credential_path = home / ".config" / "cursor" / "auth.json"
    write_cursor_auth(credential_path, PRIMARY_CURSOR_TOKEN)
    write_cursor_config(home / ".cursor" / "cli-config.json")
    write_cursor_config(home / ".config" / "cursor" / "cli-config.json")
    return ProbeSpec(
        agent="cursor",
        binary_name=cursor_bin,
        auth_scenario="browser-login-bearer",
        billing_model="subscription",
        subscription_protocol="cursor-fixed-version-bearer",
        origin_hosts=["api2.cursor.sh"],
        route_hosts=["api2.cursor.sh"],
        credential_path=credential_path,
        credential_writer=write_cursor_auth,
        primary_secret=PRIMARY_CURSOR_TOKEN,
        alternate_secret=ALTERNATE_CURSOR_TOKEN,
        is_inference_path=cursor_inference_path,
        success_response=cursor_success_response,
        inject_ca_args=["--inject-node-extra-ca", "--inject-curl-ca"],
        use_node_connect_shim=True,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "CURSOR_API_ENDPOINT": "https://api2.cursor.sh",
            "NO_COLOR": "1",
        },
        command=[
            cursor_bin,
            "--print",
            "--trust",
            "--output-format",
            "text",
            "--workspace",
            str(project_dir),
            "--endpoint",
            "https://api2.cursor.sh",
            "--agent-endpoint",
            "https://api2.cursor.sh",
            "--repo-endpoint",
            "https://api2.cursor.sh",
            "--http-version",
            "1.1",
            "--model",
            "gpt-4o",
            "Say hi.",
        ],
    )


def copilot_spec(work_dir: Path, copilot_bin: str) -> ProbeSpec:
    home = work_dir / "home"
    project_dir = work_dir / "project"
    project_dir.mkdir(parents=True, exist_ok=True)
    credential_path = home / ".copilot" / "agent-harbor-github-token.txt"
    helper_path = home / ".copilot" / "agent-harbor-askpass.sh"
    config_path = home / ".copilot" / "config.json"
    write_plain_secret(credential_path, PRIMARY_COPILOT_TOKEN)
    helper_path.parent.mkdir(parents=True, exist_ok=True)
    helper_path.write_text(f"#!/bin/sh\ncat {sh_quote(str(credential_path))}\n")
    helper_path.chmod(0o700)
    write_copilot_config(config_path, project_dir)
    return ProbeSpec(
        agent="copilot",
        binary_name=copilot_bin,
        auth_scenario="github-copilot-bearer",
        billing_model="subscription",
        subscription_protocol="github-copilot-fixed-version-bearer",
        origin_hosts=[
            "api.github.com",
            "api.individual.githubcopilot.com",
            "telemetry.individual.githubcopilot.com",
        ],
        route_hosts=[
            "api.github.com",
            "api.individual.githubcopilot.com",
            "telemetry.individual.githubcopilot.com",
        ],
        credential_path=credential_path,
        credential_writer=write_plain_secret,
        primary_secret=PRIMARY_COPILOT_TOKEN,
        alternate_secret=ALTERNATE_COPILOT_TOKEN,
        is_inference_path=copilot_inference_path,
        success_response=copilot_success_response,
        inject_ca_args=["--inject-node-extra-ca", "--inject-curl-ca"],
        use_node_connect_shim=False,
        env={
            "HOME": str(home),
            "USERPROFILE": str(home),
            "COPILOT_HOME": str(home / ".copilot"),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_CACHE_HOME": str(home / ".cache"),
            "COPILOT_API_URL": "https://api.individual.githubcopilot.com",
            "COPILOT_AUTO_UPDATE": "false",
            "GITHUB_ASKPASS": str(helper_path),
            "NO_COLOR": "1",
        },
        command=[
            copilot_bin,
            "--prompt",
            "Say hi.",
            "--allow-all",
            "--disable-builtin-mcps",
            "--no-auto-update",
            "--no-color",
            "--stream",
            "off",
            "--output-format",
            "json",
            "--model",
            "gpt-4o",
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
        TARGET_DIR / "debug" / name,
        TARGET_DIR / "release" / name,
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
    for directory in [TARGET_DIR / "debug" / "deps", TARGET_DIR / "release" / "deps"]:
        if not directory.is_dir():
            continue
        for suffix in suffixes:
            matches = sorted(directory.glob(f"libah_command_trace_shim*{suffix}"))
            if matches:
                return str(matches[0])
    raise SystemExit("command-trace shim not found; build ah-command-trace-shim first")


def find_node_connect_shim() -> str:
    for key in ["AH_NODE_CONNECT_SHIM_PATH", "AH_MITM_NODE_CONNECT_SHIM"]:
        value = os.environ.get(key)
        if value and Path(value).is_file():
            return str(Path(value).resolve())
    candidate = Path("scripts") / "ah_node_connect_redirect.cjs"
    if candidate.is_file():
        return str(candidate.resolve())
    raise SystemExit("node connect shim not found: scripts/ah_node_connect_redirect.cjs")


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


def base_probe_env() -> dict[str, str]:
    env = os.environ.copy()
    for key in SENSITIVE_PROVIDER_ENV:
        env.pop(key, None)
    return env


def run_probe(args: argparse.Namespace) -> int:
    disabled_reason = DISABLED_PROBE_REASONS.get(args.agent)
    if disabled_reason is not None:
        raise SystemExit(disabled_reason)

    work_root = Path(args.work_dir) if args.work_dir else Path(tempfile.mkdtemp())
    work_root.mkdir(parents=True, exist_ok=True)
    out_dir = work_root / "mitm"
    result_path = work_root / "result.json"
    llm_proxy = find_binary("llm-api-proxy", args.llm_api_proxy)
    shim = find_shim(args.shim)

    if args.agent == "codex":
        codex_bin = find_binary("codex", args.agent_binary)
        if args.auth_scenario in (None, "default", "api-key"):
            spec = codex_spec(work_root, codex_bin)
        elif args.auth_scenario == "chatgpt-subscription":
            spec = codex_chatgpt_subscription_spec(work_root, codex_bin)
        else:
            raise SystemExit(f"unsupported Codex auth scenario: {args.auth_scenario}")
    elif args.agent == "claude":
        reject_auth_scenario_override(args)
        spec = claude_spec(work_root, find_binary("claude", args.agent_binary))
    elif args.agent == "qwen":
        reject_auth_scenario_override(args)
        spec = qwen_spec(work_root, find_binary("qwen", args.agent_binary))
    elif args.agent == "gemini":
        reject_auth_scenario_override(args)
        spec = gemini_spec(work_root, find_binary("gemini", args.agent_binary))
    elif args.agent == "opencode":
        reject_auth_scenario_override(args)
        spec = opencode_spec(work_root, find_binary("opencode", args.agent_binary))
    elif args.agent == "goose":
        reject_auth_scenario_override(args)
        spec = goose_spec(work_root, find_binary("goose", args.agent_binary))
    elif args.agent == "grok":
        reject_auth_scenario_override(args)
        spec = grok_spec(work_root, find_binary("grok", args.agent_binary))
    elif args.agent == "cursor":
        reject_auth_scenario_override(args)
        spec = cursor_spec(work_root, find_binary("cursor-agent", args.agent_binary))
    elif args.agent == "copilot":
        reject_auth_scenario_override(args)
        spec = copilot_spec(work_root, find_binary("copilot", args.agent_binary))
    else:
        raise SystemExit(f"unsupported agent: {args.agent}")

    backend = ProbeBackend(
        ("127.0.0.1", 0),
        ProbeHandler,
        credential_path=spec.credential_path,
        credential_writer=spec.credential_writer,
        result_path=result_path,
        primary_secret=spec.primary_secret,
        alternate_secret=spec.alternate_secret,
        fault_status=args.fault_status,
        fault_profile=args.fault_profile,
        is_inference_path=spec.is_inference_path,
        success_response=spec.success_response,
    )
    backend_thread = threading.Thread(target=backend.serve_forever, daemon=True)
    backend_thread.start()
    backend_url = f"http://127.0.0.1:{backend.server_address[1]}"
    routes = [
        f"{route_host}={backend_url},backend={backend_url}"
        for route_host in spec.route_hosts
    ]

    command = [
        llm_proxy,
        "raw-tls-mitm-launch",
        "--out-dir",
        str(out_dir),
        *spec.inject_ca_args,
    ]
    for route in routes:
        command.extend(["--route", route])
    origins: list[str] = []
    for origin_host in spec.origin_hosts:
        origins.extend(resolve_origins(origin_host))
    for origin in origins:
        command.extend(["--origin", origin])
    if spec.use_node_connect_shim:
        command.extend(["--node-connect-shim", find_node_connect_shim()])
    else:
        command.extend(["--shim", shim])
    command.append("--")
    command.extend(spec.command)

    env = base_probe_env()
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
    inference_attempts_after_fault = [
        attempt
        for attempt in attempts
        if backend.switched_at_attempt is not None
        and attempt["attempt"] > backend.switched_at_attempt
        and attempt["is_inference"]
    ]
    dynamic_reload_detected = "alternate" in labels_after_switch
    primary_reused_after_switch = "primary" in labels_after_switch
    client_inference_retry_detected = bool(inference_attempts_after_fault)
    first_retry_auth_label = labels_after_switch[0] if labels_after_switch else None
    first_alternate_attempt = next(
        (
            attempt["attempt"]
            for attempt in attempts
            if backend.switched_at_attempt is not None
            and attempt["attempt"] > backend.switched_at_attempt
            and attempt["auth_label"] == "alternate"
        ),
        None,
    )
    classification = (
        "dynamic-reread"
        if dynamic_reload_detected
        else "static-process-credential"
        if primary_reused_after_switch and spec.credential_path is None
        else "cached-in-memory"
        if primary_reused_after_switch
        else "inconclusive"
    )

    result = {
        "agent": spec.agent,
        "auth_scenario": spec.auth_scenario,
        "billing_model": spec.billing_model,
        "subscription_protocol": spec.subscription_protocol,
        "origin_hosts": spec.origin_hosts,
        "routes": routes,
        "credential_path": str(spec.credential_path) if spec.credential_path else None,
        "fault_status": args.fault_status,
        "fault_profile": args.fault_profile,
        "work_dir": str(work_root),
        "mitm_out_dir": str(out_dir),
        "child_exit_code": completed.returncode,
        "timed_out": timed_out,
        "elapsed_seconds": elapsed,
        "credential_switched_at_attempt": backend.switched_at_attempt,
        "client_inference_retry_detected": client_inference_retry_detected,
        "inference_attempts_after_fault": len(inference_attempts_after_fault),
        "dynamic_reload_detected": dynamic_reload_detected,
        "primary_reused_after_switch": primary_reused_after_switch,
        "first_retry_auth_label": first_retry_auth_label,
        "first_alternate_attempt": first_alternate_attempt,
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


def reject_auth_scenario_override(args: argparse.Namespace) -> None:
    if args.auth_scenario not in (None, "default"):
        raise SystemExit(
            f"--auth-scenario is currently only implemented for codex; "
            f"{args.agent} uses its default native scenario"
        )


def tail(value: str | bytes, limit: int = 4000) -> str:
    if isinstance(value, bytes):
        value = value.decode(errors="replace")
    if len(value) <= limit:
        return value
    return value[-limit:]


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "agent",
        nargs="?",
        choices=ALL_PROBE_AGENTS,
        help="Agent probe target. Use --list to show active and fail-closed targets.",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List active and fail-closed probe targets, then exit.",
    )
    parser.add_argument("--agent-binary", help="Path to the agent binary.")
    parser.add_argument("--llm-api-proxy", help="Path to llm-api-proxy.")
    parser.add_argument("--shim", help="Path to libah_command_trace_shim.")
    parser.add_argument("--work-dir", help="Directory for probe artifacts.")
    parser.add_argument("--cwd", default=os.getcwd(), help="Working directory for the child.")
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--fault-status", type=int)
    parser.add_argument(
        "--auth-scenario",
        choices=("default", "api-key", "chatgpt-subscription"),
        default="default",
        help=(
            "Native auth path to exercise. Codex supports api-key and "
            "chatgpt-subscription; other agents currently use default."
        ),
    )
    parser.add_argument(
        "--fault-profile",
        choices=FAULT_PROFILES,
        default="generic",
        help="Named fault body/header profile to inject on the first inference request.",
    )
    args = parser.parse_args()
    if not args.list and args.agent is None:
        parser.error("agent is required unless --list is used")
    if args.fault_status is None:
        args.fault_status = FAULT_PROFILE_DEFAULT_STATUS[args.fault_profile]
    return args


def main() -> int:
    args = parse_args()
    if args.list:
        print(
            json.dumps(
                {
                    "active": list(ACTIVE_PROBE_AGENTS),
                    "auth_scenarios": {
                        "codex": ["api-key", "chatgpt-subscription"],
                        "claude": ["api-key-helper"],
                        "qwen": ["openai-compatible-api-key"],
                        "gemini": ["gemini-api-key"],
                        "opencode": ["openai-api-key"],
                        "goose": ["openai-api-key"],
                        "grok": ["xai-auth-json-bearer"],
                        "cursor": ["browser-login-bearer"],
                        "copilot": ["github-copilot-bearer"],
                    },
                    "fail_closed": {
                        agent: DISABLED_PROBE_REASONS[agent]
                        for agent in sorted(DISABLED_PROBE_REASONS)
                    },
                },
                indent=2,
            )
        )
        return 0
    return run_probe(args)


if __name__ == "__main__":
    raise SystemExit(main())
