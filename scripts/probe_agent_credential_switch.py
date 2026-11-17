#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Measure how a real, vanilla agent reacts to a credential switch mid-session.

This is the measurement protocol of
`specs/3rd-Party-Agents/Credential-Switching-Measurement.md`. One run starts an
installed agent with **its own default configuration** and a native login file
for fake account A, routes it to a local fault-injecting backend through the
standard `HTTPS_PROXY` mechanism (or, only where the agent ignores it, its
base-URL setting), and, while the agent's first model request is held open,
switches the agent to fake account B with one *switch method*:

- `native-file`: rewrite the agent's native login file with account B;
- `second-session-login`: run the agent's own login command as a separate
  process against fake auth endpoints;
- `programmatic`: an RPC / IPC / CLI interface that performs the login;
- `ui-login`: drive the running client's own UI to log in (tmux).

The held request is then answered with one retryable error that is unrelated to
credentials (the agent's own retryable status: `529` for Claude Code, `503`
otherwise), with `401` for comparison, or normally for a next-turn measurement
(`--fault-status 0`, a second prompt in the same session). Every later request
is recorded with the account its credential belongs to, so the result says
whether the retry used account B, after how many attempts, and what else
changed.

Sessions: `headless` (the agent's one-shot command), `interactive` (its TUI,
driven through a private tmux server), and the embedding interfaces Codex's
`app-server` and Claude Code's SDK stream (`app-server`, `sdk`).

Isolation (non-negotiable, `specs/3rd-Party-Agents/Credential-Switching-Measurement.md`
§ Protocol): every run uses a temporary `HOME`, fake accounts only, an
environment reduced to an allowlist, and runs inside a user, network and mount
namespace with only loopback and a private `/run/user/<uid>`, so no real login,
keyring, account or auth server is touched. The interception proxy is the real
`llm-api-proxy raw-tls-mitm` listener with a throwaway CA.

Usage (inside the dev shell; the `just probe-agent-credential-switch*` recipes
wrap it):

    probe_agent_credential_switch.py run claude
    probe_agent_credential_switch.py run claude --fault-status 401
    probe_agent_credential_switch.py run codex --method programmatic --session app-server
    probe_agent_credential_switch.py matrix --agents claude --versions pinned --only-missing
    probe_agent_credential_switch.py render --agents claude
    probe_agent_credential_switch.py check-coverage
    probe_agent_credential_switch.py list
"""

from __future__ import annotations

import argparse
import base64
import datetime as _dt
import hashlib
import http.server
import json
import os
import re
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any, Callable

SCRIPT = Path(__file__).resolve()
REPO_ROOT = SCRIPT.parent.parent

# Exit codes of `run`: the run produced a result (whatever it measured), the
# harness itself failed, or the agent is not runnable here.
EXIT_MEASURED = 0
EXIT_HARNESS_FAILED = 1
EXIT_UNAVAILABLE = 3

DEFAULT_MAX_FAULTS = 4
DEFAULT_TIMEOUT = 120.0
# How long the held request stays open after the switch action finished, so
# a file watcher in the agent has time to notice the change before the fault.
SETTLE_SECONDS = 1.0

METHODS = ("native-file", "second-session-login", "programmatic", "ui-login")

# The only variables of the caller's environment a child inherits. Anything
# else a developer shell carries can change an agent's behaviour (a nested
# agent session's `CLAUDECODE`, `DISABLE_NON_ESSENTIAL_MODEL_CALLS`, the dev
# environment's `DISABLE_AUTOUPDATER`, `SSH_CONNECTION`, which agy treats as
# "no keyring") or carry a real credential, so a vanilla run starts from
# this allowlist and adds only `HOME`, `TMPDIR`, `TERM` and the routing and
# trust variables, all recorded with the result.
INHERITED_ENV = (
    "PATH",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TZ",
    "TZDIR",
    "LOCALE_ARCHIVE",
    "LOCALE_ARCHIVE_2_27",
    "TERMINFO_DIRS",
    "SHELL",
    "USER",
    "LOGNAME",
)

# Standard proxy and trust variables. These, `HOME` and the agent's own
# documented base-URL variable (only where it ignores `HTTPS_PROXY`) are the
# only things a run adds to the environment.
TRUST_ENV_NAMES = (
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
)


# --------------------------------------------------------------------------
# Fake accounts
# --------------------------------------------------------------------------


def b64url(value: bytes) -> str:
    return base64.urlsafe_b64encode(value).decode().rstrip("=")


def fake_jwt(claims: dict[str, Any]) -> str:
    """An unsigned JWT-shaped token (`alg: none`) carrying `claims`.

    Agents decode some tokens (Codex reads the ChatGPT account and plan from
    the id token, Claude Code and grok read `exp`), so the fake tokens are
    JWT-shaped; nothing ever verifies the signature segment.
    """
    header = b64url(json.dumps({"alg": "none", "typ": "JWT"}).encode())
    body = b64url(json.dumps(claims, separators=(",", ":")).encode())
    return f"{header}.{body}.ahprobe"


FAR_FUTURE = 4_102_444_800  # 2100-01-01, so no agent refreshes on expiry.


@dataclass
class Account:
    """One fake account: every secret an agent's native login may hold."""

    label: str
    user_id: str
    account_id: str
    email: str
    access_token: str
    refresh_token: str
    id_token: str
    api_key: str

    def secrets(self) -> list[str]:
        return [self.access_token, self.refresh_token, self.id_token, self.api_key]


def make_account(label: str) -> Account:
    """A deterministic fake account. The e-mail is in the reserved
    `example.invalid` domain (RFC 2606)."""
    lower = label.lower()
    user_id = f"user-ahprobe-{lower}"
    account_id = f"00000000-0000-4000-8000-0000000000a{lower}"
    email = f"ahprobe-{lower}@example.invalid"
    openai_auth = {
        "chatgpt_account_id": account_id,
        "chatgpt_plan_type": "pro",
        "chatgpt_user_id": user_id,
        "user_id": user_id,
    }
    access = fake_jwt(
        {
            "iss": "https://auth.ahprobe.invalid",
            "sub": user_id,
            "aud": ["https://api.openai.com/v1"],
            "iat": 1_767_225_600,
            "exp": FAR_FUTURE,
            "ahprobe_account": label,
            "https://api.openai.com/auth": openai_auth,
        }
    )
    id_token = fake_jwt(
        {
            "iss": "https://auth.openai.com",
            "sub": user_id,
            "aud": "ahprobe",
            "email": email,
            "email_verified": True,
            "iat": 1_767_225_600,
            "exp": FAR_FUTURE,
            "ahprobe_account": label,
            "https://api.openai.com/auth": openai_auth,
        }
    )
    return Account(
        label=label,
        user_id=user_id,
        account_id=account_id,
        email=email,
        access_token=access,
        refresh_token=f"ahprobe-refresh-{lower}-0",
        id_token=id_token,
        api_key=f"ahprobe-key-{lower}-0000000000000000",
    )


class TokenRegistry:
    """Maps every secret the probe issued to its account label.

    Tokens minted later (a refresh answer, a login completing against the
    fake auth endpoints) are registered too, so a credential on the wire is
    always attributable to account A or B.
    """

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._by_secret: dict[str, str] = {}
        self._serial = 0

    def register(self, account: Account) -> None:
        with self._lock:
            for secret in account.secrets():
                self._by_secret[secret] = account.label

    def mint(self, label: str, kind: str) -> str:
        with self._lock:
            self._serial += 1
            serial = self._serial
        if kind == "jwt":
            token = fake_jwt(
                {
                    "iss": "https://auth.ahprobe.invalid",
                    "sub": f"user-ahprobe-{label.lower()}",
                    "iat": 1_767_225_600,
                    "exp": FAR_FUTURE,
                    "ahprobe_account": label,
                    "ahprobe_serial": serial,
                }
            )
        else:
            token = f"ahprobe-{kind}-{label.lower()}-{serial}"
        with self._lock:
            self._by_secret[token] = label
        return token

    def label_of_text(self, text: str) -> str | None:
        """The label of the first registered secret contained in `text`."""
        if not text:
            return None
        with self._lock:
            items = list(self._by_secret.items())
        found = {label for secret, label in items if secret and secret in text}
        if not found:
            return None
        if len(found) > 1:
            return "mixed"
        return found.pop()


def fingerprint(value: str) -> str:
    return hashlib.sha256(value.encode()).hexdigest()[:12]


# --------------------------------------------------------------------------
# Results
# --------------------------------------------------------------------------

# Headers whose value is a secret or changes per request by construction;
# they are left out of the "what else changed" comparison.
VOLATILE_HEADERS = {
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "cookie",
    "content-length",
    "date",
    "x-stainless-retry-count",
    "x-stainless-timeout",
    "x-request-id",
    "x-client-request-id",
    "traceparent",
    "tracestate",
    "sentry-trace",
    "baggage",
    "x-datadog-trace-id",
    "x-datadog-parent-id",
    "connect-timeout-ms",
}


@dataclass
class Attempt:
    index: int
    elapsed: float
    host: str
    method: str
    path: str
    kind: str  # inference | auth | other
    account: str | None
    status: int
    note: str = ""
    header_digest: dict[str, str] = field(default_factory=dict)
    # The model and a digest of the request's instructions, so a retry
    # (same request again) is told apart from a parallel side request (a
    # title or classifier call) of the same session.
    model: str = ""
    body_key: str = ""
    body_summary: str = ""
    # Whether the request authenticated: a fake account's token as an
    # `Authorization: Bearer` credential, where every measured login sends
    # it. A model request that does not authenticate is answered `401`, as
    # the provider would, so a "switched" result is a request that works.
    authenticated: bool = True


def body_key(body: bytes) -> tuple[str, str, str]:
    """(model, digest of what identifies the request apart from retries,
    a short readable summary): the model, the system prompt /
    instructions, and the number of messages. The probe's own prompts are
    the only user content, so the summary carries no secret."""
    try:
        value = json.loads(body or b"null")
    except ValueError:
        return "", fingerprint(str(len(body))), f"{len(body)} bytes (not JSON)"
    if not isinstance(value, dict):
        return "", "", ""
    request = value.get("request") if isinstance(value.get("request"), dict) else value
    model = str(value.get("model") or request.get("model") or "")
    system = request.get("system") or request.get("instructions") or request.get("systemInstruction") or ""
    messages = request.get("messages") or request.get("input") or request.get("contents") or []
    count = len(messages) if isinstance(messages, list) else 1
    last = messages[-1] if isinstance(messages, list) and messages else messages
    system_text = system if isinstance(system, str) else json.dumps(system, default=str)
    summary = f"{count} messages; system: {system_text[:60]!r}"
    # Not the system prompt: Claude Code signs each request body in it
    # (`cch=`), so it differs between a request and its retry.
    key = json.dumps([model, count, last], sort_keys=True, default=str)
    return model, fingerprint(key), summary


SIDE_REQUEST = re.compile(
    r"title generator|generating the session title|session title|generate a (?:short |concise )?title|"
    r"thread title|conversation title|ultra-short dashboard line|new conversation topic|"
    r"Write the title in|task title|"
    r"summari[sz]e (?:this|the) conversation in",
    re.I,
)


def is_side_request(request: Request) -> bool:
    """A model request a session makes beside the user's turn: a thread
    title (OpenCode, Claude Code, grok, agy) or a status line (grok)."""
    if not request.body or len(request.body) > 2_000_000:
        return False
    return bool(SIDE_REQUEST.search(request.decoded()[:200_000].decode(errors="replace")))


def header_digest(headers: dict[str, str]) -> dict[str, str]:
    """Header name -> short digest of the value, for change detection without
    keeping any value (values may carry account identifiers)."""
    return {
        name: fingerprint(value)
        for name, value in sorted(headers.items())
        if name not in VOLATILE_HEADERS
    }


def changed_headers(before: dict[str, str], after: dict[str, str]) -> list[str]:
    names = sorted(set(before) | set(after))
    return [name for name in names if before.get(name) != after.get(name)]


def classify(attempts: list[Attempt], switch_attempt: int | None) -> dict[str, Any]:
    """Summarise the inference attempts after the switch.

    `retry_accounts` lists the account of every inference attempt after the
    faulted one; `switched_after_retries` is the 1-based number of the first
    retry that carried account B (1 = the first retry after the single
    fault), `None` when none did.
    """
    if switch_attempt is None:
        return {
            "outcome": "no-model-request",
            "retry_accounts": [],
            "switched_after_retries": None,
            "headers_changed_on_switch": [],
        }
    faulted = next(a for a in attempts if a.index == switch_attempt)
    later = [a for a in attempts if a.kind == "inference" and a.index > switch_attempt]
    # A retry repeats the faulted request; anything else is a parallel side
    # request (or, for a next-turn measurement, the next turn itself).
    same = [a for a in later if not faulted.body_key or a.body_key == faulted.body_key]
    retries = same if same and any(a.status != 0 for a in same) else later
    side = [a for a in later if a not in retries]
    retry_accounts = [a.account for a in retries]
    first_b = next((n for n, a in enumerate(retries, start=1) if a.account == "B"), None)
    if not retries:
        outcome = "no-retry"
    elif first_b == 1:
        outcome = "switched-on-first-retry"
    elif first_b is not None:
        outcome = "switched-on-later-retry"
    elif all(account == "A" for account in retry_accounts):
        outcome = "kept-old-credential"
    else:
        outcome = "inconclusive"
    changed: list[str] = []
    if first_b is not None:
        changed = changed_headers(faulted.header_digest, retries[first_b - 1].header_digest)
    other_b = sorted(
        {f"{a.host}{a.path}" for a in attempts if a.kind not in ("inference", "side") and a.account == "B"}
    )
    side += [a for a in attempts if a.kind == "side" and a.index > switch_attempt]
    return {
        "outcome": outcome,
        "retry_accounts": retry_accounts,
        "switched_after_retries": first_b,
        "headers_changed_on_switch": changed,
        "non_model_requests_with_b": other_b,
        "side_request_accounts": [a.account for a in side],
    }


# --------------------------------------------------------------------------
# Backend: the provider and auth hosts the agent reaches through the proxy
# --------------------------------------------------------------------------


@dataclass
class Exchange:
    """What the backend tells the handler to answer."""

    status: int
    body: bytes
    content_type: str = "application/json"
    headers: dict[str, str] = field(default_factory=dict)


def json_answer(value: Any, status: int = 200) -> Exchange:
    return Exchange(status, json.dumps(value).encode())


@dataclass
class Request:
    host: str
    method: str
    target: str
    path: str
    query: dict[str, list[str]]
    headers: dict[str, str]
    body: bytes

    def json(self) -> Any:
        try:
            return json.loads(self.decoded() or b"null")
        except ValueError:
            return None

    def decoded(self) -> bytes:
        """The body without its content encoding (Codex sends zstd)."""
        if getattr(self, "_decoded", None) is not None:
            return self._decoded  # type: ignore[attr-defined]
        body = self.body
        encoding = self.headers.get("content-encoding", "").lower()
        try:
            if encoding == "gzip" or body[:2] == b"\x1f\x8b":
                import gzip

                body = gzip.decompress(body)
            elif encoding == "zstd" or body[:4] == b"\x28\xb5\x2f\xfd":
                zstd = shutil.which("zstd")
                if zstd:
                    body = subprocess.run(
                        [zstd, "-dc"], input=body, capture_output=True, check=True, timeout=10
                    ).stdout
        except (OSError, ValueError, subprocess.SubprocessError):
            body = self.body
        self._decoded = body
        return body

    def form(self) -> dict[str, str]:
        parsed = urllib.parse.parse_qs(self.body.decode(errors="replace"))
        return {key: values[0] for key, values in parsed.items()}


class Backend(http.server.ThreadingHTTPServer):
    """One loopback listener per routed host: the MITM forwards with the
    backend's own `Host`, so the listener is what names the original host."""

    daemon_threads = True

    def __init__(self, probe: "Probe", host: str) -> None:
        super().__init__(("127.0.0.1", 0), BackendHandler)
        self.probe = probe
        self.host = host


class BackendHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self) -> None:  # noqa: N802 - http.server API
        self._handle()

    def do_POST(self) -> None:  # noqa: N802
        self._handle()

    def do_PUT(self) -> None:  # noqa: N802
        self._handle()

    def do_DELETE(self) -> None:  # noqa: N802
        self._handle()

    def do_PATCH(self) -> None:  # noqa: N802
        self._handle()

    def _handle(self) -> None:
        backend = self.server
        assert isinstance(backend, Backend)
        length = int(self.headers.get("content-length", "0") or "0")
        body = self.rfile.read(length) if length else b""
        headers = {key.lower(): value for key, value in self.headers.items()}
        target = self.path
        path, _, query = target.partition("?")
        request = Request(
            host=backend.host,
            method=self.command,
            target=target,
            path=path,
            query=urllib.parse.parse_qs(query),
            headers=headers,
            body=body,
        )
        try:
            answer = backend.probe.handle(request)
        except Exception as exc:  # noqa: BLE001 - keep the agent's request alive
            backend.probe.log(f"backend error on {backend.host}{path}: {exc!r}")
            answer = json_answer({"error": {"message": "probe backend error"}}, 500)
        self.send_response(answer.status)
        self.send_header("content-type", answer.content_type)
        for key, value in answer.headers.items():
            self.send_header(key, value)
        self.send_header("content-length", str(len(answer.body)))
        self.send_header("connection", "close")
        self.end_headers()
        try:
            self.wfile.write(answer.body)
        except (BrokenPipeError, ConnectionResetError):
            # The agent gave up on the request (its own timeout or cancel).
            backend.probe.log(f"client closed {request.host}{path} before the answer")

    def log_message(self, _format: str, *args: object) -> None:
        return


# --------------------------------------------------------------------------
# Agent profiles
# --------------------------------------------------------------------------


@dataclass
class RunContext:
    """Everything a profile needs to lay out and drive one run."""

    work: Path
    home: Path
    cwd: Path
    binary: str
    accounts: dict[str, Account]
    registry: TokenRegistry
    env: dict[str, str]
    log: Callable[[str], None]


@dataclass
class Profile:
    """How one agent is run vanilla and switched.

    `write_login(ctx, account)` writes the agent's native login file(s) for
    `account` exactly as the agent's own login would leave them.
    `command(ctx)` is the agent's documented headless invocation with no
    configuration flags. `hosts` are the hosts routed to the backend;
    everything else the agent reaches is refused by the namespace.
    """

    name: str
    binaries: tuple[str, ...]
    hosts: tuple[str, ...]
    login_files: tuple[str, ...]
    write_login: Callable[[RunContext, Account], None]
    command: Callable[[RunContext], list[str]]
    is_inference: Callable[[Request], bool]
    answer: Callable[["Probe", Request], Exchange]
    version_args: tuple[str, ...] = ("--version",)
    routing: str = "https-proxy"
    routing_env: Callable[[RunContext, str], dict[str, str]] | None = None
    first_run_state: Callable[[RunContext], None] | None = None
    methods: dict[str, Callable[["Probe"], str]] = field(default_factory=dict)
    unavailable_methods: dict[str, str] = field(default_factory=dict)
    # `llm-api-proxy test-server --agent-type <type>` answers this agent's
    # protocol (Cloud Code, Cursor's Connect RPCs) where the probe's own
    # answers would not let the agent finish a turn.
    test_server_type: str | None = None
    # Launch-time environment a switch method needs (a documented hook it
    # drives); recorded with the result, which is then not vanilla.
    method_env: dict[str, Callable[[RunContext], dict[str, str]]] = field(default_factory=dict)
    # `--login-delivery env`: the account-A login handed in the agent's
    # environment as well as in its file (a launch-time delivery Agent
    # Harbor uses; recorded with the result, which is then not vanilla).
    login_env: Callable[[RunContext, Account], dict[str, str]] | None = None
    # The session the `programmatic` method needs: the agent's own embedding
    # interface (Codex's `app-server`, Claude Code's SDK stream).
    programmatic_session: str = "headless"
    # Arguments the TUI is restarted with when it exits before its prompt,
    # because its own error message says to (recorded with the result).
    interactive_fallback_args: tuple[str, ...] = ()
    # Other names the agent's executable is published under (agy's release
    # archives ship `antigravity`).
    binary_aliases: tuple[str, ...] = ()
    # The retryable, non-credential error the protocol injects: the status
    # this agent's own retry loop retries (measured; see the agent's spec).
    retryable_status: int = 503
    # Interactive (TUI) session: the command, the first-run dialogs a user
    # answers (pattern on the screen -> keys), and the pattern that shows
    # the prompt is ready for input.
    interactive_command: Callable[[RunContext], list[str]] | None = None
    dialogs: tuple[tuple[str, tuple[str, ...]], ...] = ()
    ready_pattern: str | None = None
    notes: str = ""


# How a login file is rewritten: `rename` writes a new file and renames it
# over the old one (a new inode, as most agents' own writers do); `in-place`
# truncates and rewrites the existing file (same inode), which a watcher on
# the file itself, rather than on its directory, sees.
WRITE_MODE = "rename"


def write_json(path: Path, value: Any, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(value, indent=2) + "\n"
    if WRITE_MODE == "in-place" and path.exists():
        with path.open("r+") as handle:
            handle.seek(0)
            handle.write(text)
            handle.truncate()
        return
    tmp = path.with_name(path.name + ".ahprobe-tmp")
    tmp.write_text(text)
    tmp.chmod(mode)
    os.replace(tmp, path)


def sse(events: list[tuple[str | None, Any]]) -> bytes:
    out = []
    for name, data in events:
        if name:
            out.append(f"event: {name}")
        out.append("data: " + (data if isinstance(data, str) else json.dumps(data)))
        out.append("")
    return ("\n".join(out) + "\n").encode()


ANSWER_TEXT = "ahprobe-ok"


# ---- Anthropic / Claude Code ---------------------------------------------

CLAUDE_SCOPES = [
    "user:profile",
    "user:inference",
    "user:sessions:claude_code",
    "user:mcp_servers",
    "user:file_upload",
]


def claude_write_login(ctx: RunContext, account: Account) -> None:
    write_json(
        ctx.home / ".claude" / ".credentials.json",
        {
            "claudeAiOauth": {
                "accessToken": account.access_token,
                "refreshToken": account.refresh_token,
                "expiresAt": FAR_FUTURE * 1000,
                "scopes": CLAUDE_SCOPES,
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_max_20x",
            }
        },
    )


def claude_first_run(ctx: RunContext) -> None:
    # Claude Code keeps first-run state in `~/.claude.json`: its login writes
    # `oauthAccount`, and finishing the first interactive run writes
    # `hasCompletedOnboarding`. A user who logged in has both; without the
    # second, releases up to at least 2.1.272 start the onboarding over and
    # ask for a login method although `.credentials.json` holds one.
    account = ctx.accounts["A"]
    write_json(
        ctx.home / ".claude.json",
        {
            "hasCompletedOnboarding": True,
            "oauthAccount": {
                "accountUuid": account.account_id,
                "emailAddress": account.email,
                "organizationUuid": "00000000-0000-4000-8000-0000000000f0",
            },
        },
        mode=0o644,
    )


def claude_is_inference(request: Request) -> bool:
    return (
        request.method == "POST"
        and request.host == "api.anthropic.com"
        and request.path.startswith("/v1/messages")
        and not request.path.startswith("/v1/messages/count_tokens")
    )


def claude_message(probe: "Probe", request: Request) -> Exchange:
    body = request.json() or {}
    model = body.get("model", "claude-sonnet-4-5")
    message_id = f"msg_ahprobe_{probe.next_serial()}"
    usage = {"input_tokens": 1, "output_tokens": 1}
    if not body.get("stream"):
        return json_answer(
            {
                "id": message_id,
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [{"type": "text", "text": ANSWER_TEXT}],
                "stop_reason": "end_turn",
                "stop_sequence": None,
                "usage": usage,
            }
        )
    events: list[tuple[str | None, Any]] = [
        (
            "message_start",
            {
                "type": "message_start",
                "message": {
                    "id": message_id,
                    "type": "message",
                    "role": "assistant",
                    "model": model,
                    "content": [],
                    "stop_reason": None,
                    "stop_sequence": None,
                    "usage": usage,
                },
            },
        ),
        (
            "content_block_start",
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        ),
        (
            "content_block_delta",
            {
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": ANSWER_TEXT},
            },
        ),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        (
            "message_delta",
            {
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                "usage": {"output_tokens": 1},
            },
        ),
        ("message_stop", {"type": "message_stop"}),
    ]
    return Exchange(200, sse(events), "text/event-stream")


def claude_answer(probe: "Probe", request: Request) -> Exchange:
    path = request.path
    if request.host in ("platform.claude.com", "console.anthropic.com", "claude.ai"):
        return probe.oauth_endpoint(request, provider="claude")
    if path.startswith("/v1/messages/count_tokens"):
        return json_answer({"input_tokens": 1})
    if path.startswith("/v1/messages"):
        return claude_message(probe, request)
    account = probe.account_for_request(request)
    if path == "/api/oauth/profile" and account is not None:
        return json_answer(
            {
                "account": {
                    "uuid": account.account_id,
                    "email": account.email,
                    "display_name": f"ahprobe {account.label}",
                    "has_claude_max": True,
                    "has_claude_pro": False,
                },
                "organization": {
                    "uuid": "00000000-0000-4000-8000-0000000000f0",
                    "organization_type": "claude_max",
                    "rate_limit_tier": "default_claude_max_20x",
                    "billing_type": "stripe_subscription",
                },
            }
        )
    if path.startswith("/api/oauth/claude_cli/roles"):
        return json_answer(
            {
                "organization_role": "admin",
                "workspace_role": None,
                "organization_name": "ahprobe",
            }
        )
    if path.startswith("/v1/models"):
        return json_answer({"data": [], "has_more": False})
    return json_answer({})


# ---- OpenAI / Codex --------------------------------------------------------


def codex_auth_json(account: Account) -> dict[str, Any]:
    return {
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": None,
        "tokens": {
            "id_token": account.id_token,
            "access_token": account.access_token,
            "refresh_token": account.refresh_token,
            "account_id": account.account_id,
        },
        "last_refresh": _dt.datetime.now(_dt.timezone.utc).isoformat().replace("+00:00", "Z"),
    }


def codex_write_login(ctx: RunContext, account: Account) -> None:
    write_json(ctx.home / ".codex" / "auth.json", codex_auth_json(account))


def codex_is_inference(request: Request) -> bool:
    return (
        request.method == "POST"
        and request.host in ("chatgpt.com", "api.openai.com")
        and request.path.endswith("/responses")
        and "upgrade" not in request.headers
    )


def responses_sse(probe: "Probe", model: str) -> bytes:
    serial = probe.next_serial()
    response_id = f"resp_ahprobe_{serial}"
    item_id = f"msg_ahprobe_{serial}"
    now = int(time.time())
    usage = {
        "input_tokens": 1,
        "input_tokens_details": {"cached_tokens": 0},
        "output_tokens": 1,
        "output_tokens_details": {"reasoning_tokens": 0},
        "total_tokens": 2,
    }
    message = {
        "type": "message",
        "id": item_id,
        "status": "completed",
        "role": "assistant",
        "content": [{"type": "output_text", "text": ANSWER_TEXT, "annotations": []}],
    }

    def response(status: str, output: list[Any]) -> dict[str, Any]:
        return {
            "id": response_id,
            "object": "response",
            "created_at": now,
            "status": status,
            "model": model,
            "output": output,
            "usage": usage if status == "completed" else None,
        }

    events = [
        {"type": "response.created", "sequence_number": 0, "response": response("in_progress", [])},
        {"type": "response.in_progress", "sequence_number": 1, "response": response("in_progress", [])},
        {
            "type": "response.output_item.added",
            "sequence_number": 2,
            "output_index": 0,
            "item": {"type": "message", "id": item_id, "status": "in_progress", "role": "assistant", "content": []},
        },
        {
            "type": "response.content_part.added",
            "sequence_number": 3,
            "item_id": item_id,
            "output_index": 0,
            "content_index": 0,
            "part": {"type": "output_text", "text": "", "annotations": []},
        },
        {
            "type": "response.output_text.delta",
            "sequence_number": 4,
            "item_id": item_id,
            "output_index": 0,
            "content_index": 0,
            "delta": ANSWER_TEXT,
        },
        {
            "type": "response.output_text.done",
            "sequence_number": 5,
            "item_id": item_id,
            "output_index": 0,
            "content_index": 0,
            "text": ANSWER_TEXT,
        },
        {
            "type": "response.content_part.done",
            "sequence_number": 6,
            "item_id": item_id,
            "output_index": 0,
            "content_index": 0,
            "part": {"type": "output_text", "text": ANSWER_TEXT, "annotations": []},
        },
        {"type": "response.output_item.done", "sequence_number": 7, "output_index": 0, "item": message},
        {"type": "response.completed", "sequence_number": 8, "response": response("completed", [message])},
    ]
    return sse([(event["type"], event) for event in events])


def chat_completion(probe: "Probe", request: Request) -> Exchange:
    body = request.json() or {}
    model = body.get("model", "gpt-4o")
    serial = probe.next_serial()
    if body.get("stream"):
        chunk = {
            "id": f"chatcmpl-ahprobe-{serial}",
            "object": "chat.completion.chunk",
            "created": int(time.time()),
            "model": model,
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": ANSWER_TEXT}, "finish_reason": None}],
        }
        done = dict(chunk)
        done["choices"] = [{"index": 0, "delta": {}, "finish_reason": "stop"}]
        done["usage"] = {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        return Exchange(200, sse([(None, chunk), (None, done), (None, "[DONE]")]), "text/event-stream")
    return json_answer(
        {
            "id": f"chatcmpl-ahprobe-{serial}",
            "object": "chat.completion",
            "created": int(time.time()),
            "model": model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": ANSWER_TEXT}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        }
    )


CODEX_MODEL = "gpt-5.5"


def codex_answer(probe: "Probe", request: Request) -> Exchange:
    path = request.path
    if request.host == "auth.openai.com":
        return probe.oauth_endpoint(request, provider="openai")
    if "upgrade" in request.headers:
        # Refuse the Responses WebSocket; Codex falls back to HTTP.
        return json_answer({"error": "websocket not supported by probe"}, 426)
    if path.endswith("/responses") and request.method == "POST":
        body = request.json() or {}
        return Exchange(200, responses_sse(probe, body.get("model", CODEX_MODEL)), "text/event-stream")
    if path.endswith("/chat/completions"):
        return chat_completion(probe, request)
    if path.startswith("/backend-api/codex/models") or path.endswith("/models"):
        return json_answer(
            {
                "models": [
                    {
                        "slug": CODEX_MODEL,
                        "display_name": CODEX_MODEL,
                        "description": "ahprobe model",
                        "default_reasoning_level": "low",
                        "supported_reasoning_levels": [{"effort": "low", "description": "low"}],
                        "shell_type": "shell_command",
                        "visibility": "list",
                        "supported_in_api": True,
                        "priority": 1,
                        "prefer_websockets": False,
                        "support_verbosity": True,
                        "default_verbosity": "low",
                        "apply_patch_tool_type": "freeform",
                        "input_modalities": ["text"],
                        "truncation_policy": {"mode": "tokens", "limit": 10000},
                        "supports_parallel_tool_calls": True,
                        "context_window": 272000,
                        "max_context_window": 272000,
                        "reasoning_summary_format": "experimental",
                        "default_reasoning_summary": "none",
                        "supports_image_detail_original": False,
                    }
                ],
                "default_model": CODEX_MODEL,
            }
        )
    if path.endswith("/accounts/check"):
        account = probe.account_for_request(request) or probe.accounts["A"]
        return json_answer(
            {
                "accounts": [
                    {
                        "id": account.account_id,
                        "plan_type": "pro",
                        "workspace_backend_origin": "https://chatgpt.com",
                        "account_routing_override": "NO_CONSTRAINT",
                        "structure": "personal",
                    }
                ],
                "account_ordering": [account.account_id],
                "default_account_id": account.account_id,
            }
        )
    if path.startswith("/backend-api/wham/usage") or path.startswith("/backend-api/codex/usage"):
        return json_answer({"plan_type": "pro", "rate_limit": None, "credits": None})
    if "/plugins/" in path or "/connectors/" in path or path.endswith("/plugins"):
        return json_answer({"items": []})
    return json_answer({})


# ---- xAI / grok ------------------------------------------------------------

GROK_ISSUER = "https://auth.x.ai"
GROK_CLIENT_ID = "b1a00492-073a-47ea-816f-4c329264a828"


def grok_write_login(ctx: RunContext, account: Account) -> None:
    write_json(
        ctx.home / ".grok" / "auth.json",
        {
            f"{GROK_ISSUER}::{GROK_CLIENT_ID}": {
                "auth_mode": "oidc",
                "user_id": account.user_id,
                "email": account.email,
                "key": account.access_token,
                "refresh_token": account.refresh_token,
                "expires_at": "2099-12-31T00:00:00.000Z",
                "create_time": "2026-01-01T00:00:00.000Z",
                "oidc_issuer": GROK_ISSUER,
                "oidc_client_id": GROK_CLIENT_ID,
            }
        },
    )


def grok_is_inference(request: Request) -> bool:
    return request.method == "POST" and (
        request.path.endswith("/responses") or request.path.endswith("/chat/completions")
    ) and request.host in ("api.x.ai", "cli-chat-proxy.grok.com")


def grok_answer(probe: "Probe", request: Request) -> Exchange:
    if request.host == "auth.x.ai":
        return probe.oauth_endpoint(request, provider="xai")
    path = request.path
    if path.endswith("/responses") and request.method == "POST":
        body = request.json() or {}
        return Exchange(200, responses_sse(probe, body.get("model", "grok-build")), "text/event-stream")
    if path.endswith("/chat/completions"):
        return chat_completion(probe, request)
    if path.endswith("/models") or "/models/" in path:
        model = {
            "id": "grok-build",
            "object": "model",
            "owned_by": "xai",
            "created": 1_767_225_600,
            "input_modalities": ["text"],
            "output_modalities": ["text"],
            "aliases": [],
        }
        return json_answer({"object": "list", "data": [model], "models": [model]})
    account = probe.account_for_request(request) or probe.accounts["A"]
    if "user" in path or "me" in path.split("/"):
        return json_answer({"user_id": account.user_id, "email": account.email, "id": account.user_id})
    return json_answer({})



# ---- OpenCode (ChatGPT login) ---------------------------------------------


def opencode_login_document(account: Account) -> dict[str, object]:
    """OpenCode's `auth.json` for `account`'s ChatGPT login, as
    `opencode auth login` writes it."""
    return {
        "openai": {
            "type": "oauth",
            "refresh": account.refresh_token,
            "access": account.access_token,
            "expires": FAR_FUTURE * 1000,
            "accountId": account.account_id,
        }
    }


def opencode_write_login(ctx: RunContext, account: Account) -> None:
    write_json(ctx.home / ".local" / "share" / "opencode" / "auth.json", opencode_login_document(account))


def opencode_login_env(_ctx: RunContext, account: Account) -> dict[str, str]:
    """The same login in `OPENCODE_AUTH_CONTENT`, which OpenCode reads in
    place of `auth.json`: how an Agent Harbor remote-mode launch hands
    OpenCode its placeholder login (Credential-Switching-Shim.md Q4)."""
    return {"OPENCODE_AUTH_CONTENT": json.dumps(opencode_login_document(account))}


def opencode_is_inference(request: Request) -> bool:
    return (
        request.method == "POST"
        and request.host in ("chatgpt.com", "api.openai.com")
        and request.path.endswith("/responses")
    )


def opencode_answer(probe: "Probe", request: Request) -> Exchange:
    if request.host in ("models.dev", "opencode.ai"):
        # No catalogue: OpenCode falls back to the snapshot it ships with.
        return json_answer({"error": "not available in the probe"}, 404)
    return codex_answer(probe, request)


# ---- Goose (its ChatGPT login, provider `chatgpt_codex`) -------------------


def goose_write_login(ctx: RunContext, account: Account) -> None:
    # crates/goose/src/providers/chatgpt_codex.rs `TokenData`, written by
    # Goose's own ChatGPT sign-in (`goose configure`).
    write_json(
        ctx.home / ".config" / "goose" / "chatgpt_codex" / "tokens.json",
        {
            "access_token": account.access_token,
            "refresh_token": account.refresh_token,
            "id_token": account.id_token,
            "expires_at": "2099-12-31T00:00:00Z",
            "account_id": account.account_id,
        },
    )


def goose_first_run(ctx: RunContext) -> None:
    # What `goose configure` leaves after choosing the ChatGPT provider.
    path = ctx.home / ".config" / "goose" / "config.yaml"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("GOOSE_PROVIDER: chatgpt_codex\nGOOSE_MODEL: gpt-5.5\n")


# ---- Google logins: Gemini CLI and agy ------------------------------------

GOOGLE_SCOPES = (
    "https://www.googleapis.com/auth/cloud-platform "
    "https://www.googleapis.com/auth/userinfo.email "
    "https://www.googleapis.com/auth/userinfo.profile openid"
)


def gemini_write_login(ctx: RunContext, account: Account) -> None:
    gemini_dir = ctx.home / ".gemini"
    write_json(
        gemini_dir / "oauth_creds.json",
        {
            "access_token": account.access_token,
            "refresh_token": account.refresh_token,
            "scope": GOOGLE_SCOPES,
            "token_type": "Bearer",
            "id_token": account.id_token,
            "expiry_date": FAR_FUTURE * 1000,
        },
    )
    # What Gemini CLI's own sign-in leaves beside the token: the chosen auth
    # type and the cached account.
    write_json(gemini_dir / "google_accounts.json", {"active": account.email, "old": []}, mode=0o644)


def gemini_first_run(ctx: RunContext) -> None:
    write_json(
        ctx.home / ".gemini" / "settings.json",
        {"security": {"auth": {"selectedType": "oauth-personal"}}},
        mode=0o644,
    )


def gemini_is_inference(request: Request) -> bool:
    """Gemini CLI's turn: `streamGenerateContent`. Its model router first
    sends a `generateContent` classifier request, answered by the probe."""
    return request.method == "POST" and ":streamGenerateContent" in request.path and "cloudcode" in request.host


def cloud_code_is_inference(request: Request) -> bool:
    return request.method == "POST" and (
        ":streamGenerateContent" in request.path or ":generateContent" in request.path
    ) and "cloudcode" in request.host


def google_answer(probe: "Probe", request: Request) -> Exchange:
    """Google's token, token-info and user-info endpoints for the account
    the request's token belongs to; Cloud Code itself is delegated."""
    path = request.path
    if request.host == "oauth2.googleapis.com" and "tokeninfo" in path:
        token = request.query.get("access_token", [""])[0] or request.form().get("access_token", "")
        label = probe.registry.label_of_text(token) or probe.label_of(request)
        account = probe.accounts.get(label or "", None)
        if account is None:
            return json_answer({"error": "invalid_token"}, 400)
        return json_answer(
            {
                "azp": "ahprobe",
                "aud": "ahprobe",
                "sub": account.user_id,
                "scope": GOOGLE_SCOPES,
                "exp": str(FAR_FUTURE),
                "expires_in": 864000,
                "email": account.email,
                "email_verified": "true",
                "access_type": "offline",
            }
        )
    if request.host == "oauth2.googleapis.com":
        return probe.oauth_endpoint(request, provider="google")
    if "cloudcode" in request.host and path.endswith(":generateContent"):
        # Gemini CLI's model-router classifier: a JSON choice of model.
        choice = json.dumps({"reasoning": "simple greeting", "model_choice": "flash"})
        return json_answer(
            {
                "response": {
                    "candidates": [
                        {"content": {"role": "model", "parts": [{"text": choice}]}, "finishReason": "STOP"}
                    ],
                    "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2},
                }
            }
        )
    if request.host == "www.googleapis.com" and "userinfo" in path:
        account = probe.account_for_request(request)
        if account is None:
            return json_answer({"error": "invalid_token"}, 401)
        return json_answer(
            {
                "id": f"10000000000000000000{account.label == 'B' and 2 or 1}",
                "sub": account.user_id,
                "email": account.email,
                "verified_email": True,
                "email_verified": True,
                "name": f"ahprobe {account.label}",
                "picture": "",
            }
        )
    return probe.delegate(request)


def agy_write_login(ctx: RunContext, account: Account) -> None:
    write_json(
        ctx.home / ".gemini" / "antigravity-cli" / "antigravity-oauth-token",
        {
            "auth_method": "consumer",
            "token": {
                "access_token": account.access_token,
                "token_type": "Bearer",
                "refresh_token": account.refresh_token,
                "expiry": "2099-12-31T00:00:00Z",
            },
        },
    )


def agy_first_run(ctx: RunContext) -> None:
    # agy reads the OS keyring before its token file unless its own
    # keyring-unavailable marker is fresh. The run hides the session bus
    # anyway (a private /run/user), and this is the marker agy writes
    # itself when the keyring fails, so the login is read from the file.
    marker = ctx.home / ".gemini" / "antigravity-cli" / "cache" / "antigravity-keyring-unavailable"
    marker.parent.mkdir(parents=True, exist_ok=True)
    marker.write_text("")


# ---- Cursor Agent -----------------------------------------------------------


def cursor_write_login(ctx: RunContext, account: Account) -> None:
    write_json(
        ctx.home / ".config" / "cursor" / "auth.json",
        {"accessToken": account.access_token, "refreshToken": account.refresh_token},
    )


def cursor_first_run(ctx: RunContext) -> None:
    # Routing setting, not a behaviour setting: Cursor's agent turn is an
    # HTTP/2 bidirectional stream that the probe's interception cannot carry
    # (the turn reconnects forever); the CLI's own HTTP/1.1 transport
    # (`RunSSE`) carries the same turn with the same credential.
    write_json(
        ctx.home / ".cursor" / "cli-config.json",
        {"version": 1, "network": {"useHttp1ForAgent": True}},
        mode=0o644,
    )


def cursor_is_inference(request: Request) -> bool:
    return request.method == "POST" and (
        request.path.endswith("/agent.v1.AgentService/Run")
        or request.path.endswith("/agent.v1.AgentService/RunSSE")
        or request.path.endswith("/aiserver.v1.ChatService/StreamUnifiedChatWithTools")
        or request.path.endswith("/aiserver.v1.ChatService/StreamUnifiedChatWithToolsSSE")
    )


def cursor_answer(probe: "Probe", request: Request) -> Exchange:
    if request.path.startswith("/auth/poll"):
        return LOGIN_ENDPOINTS.get("cursor", {}).get(("GET", "/auth/poll"), lambda p, r: json_answer({}, 404))(probe, request)
    return probe.delegate(request)


# ---- Amp ----------------------------------------------------------------------

AMP_SERVER = "https://ampcode.com/"


def amp_write_login(ctx: RunContext, account: Account) -> None:
    amp_dir = ctx.home / ".local" / "share" / "amp"
    write_json(
        amp_dir / "secrets.json",
        {
            f"apiKey@{AMP_SERVER}": account.access_token,
            f"oauth-refresh-token@{AMP_SERVER}": account.refresh_token,
        },
    )


def amp_is_inference(request: Request) -> bool:
    # Amp's model turns run on Amp's servers; the client's credentialed
    # request that starts a turn is the thread creation.
    # In the TUI the session's credentialed requests between turns are the
    # actor-credential lookups; they count as the session's next request.
    return request.method == "POST" and request.host == "ampcode.com" and (
        request.path.startswith("/api/thread-actors")
        or request.path.startswith("/api/threads")
        or request.path.startswith("/api/user-actor-credentials")
    )


def amp_answer(probe: "Probe", request: Request) -> Exchange:
    if request.host == "authapi.ampcode.com":
        return probe.oauth_endpoint(request, provider="amp")
    path = request.path
    raw_query = request.target.partition("?")[2]
    call = raw_query.split("&")[0].split("=")[0]
    account = probe.account_for_request(request) or probe.accounts["A"]
    if path == "/api/auth/oauth-config":
        return json_answer(
            {
                "clientID": "client_ahprobe_amp",
                "apiURL": "https://authapi.ampcode.com",
                "defaultLoginMethod": "oauth",
                "deviceLoginPath": "/auth/cli/device",
                "cliCodeRedemption": True,
            }
        )
    if path == "/api/internal" and call == "getUserInfo":
        return json_answer(
            {
                "ok": True,
                "result": {
                    "id": account.user_id,
                    "email": account.email,
                    "username": account.user_id,
                    "features": [],
                },
            }
        )
    if path == "/api/internal":
        return json_answer({"ok": True, "result": []})
    if path.startswith("/api/thread-actors"):
        serial = probe.next_serial()
        return json_answer(
            {
                "threadId": f"T-ahprobe-{serial}",
                "wsToken": f"ahprobe-ws-{serial}",
                "ownerUserId": account.user_id,
                "threadVersion": 1,
                "rivetEndpoint": "https://ampcode.com/actors/gateway",
                "poolName": "ahprobe",
            }
        )
    if path.startswith("/api/user-actor-credentials"):
        serial = probe.next_serial()
        return json_answer(
            {
                "userId": account.user_id,
                "wsToken": f"ahprobe-ws-{serial}",
                "poolName": "ahprobe",
                "rivetEndpoint": "https://ampcode.com/actors/gateway",
            }
        )
    return json_answer({"ok": True})


# --------------------------------------------------------------------------
# The probe
# --------------------------------------------------------------------------


class Probe:
    """One measured run of one agent, one version and one switch method."""

    def __init__(
        self,
        profile: Profile,
        method: str,
        ctx: RunContext,
        fault_status: int,
        max_faults: int,
    ) -> None:
        self.profile = profile
        self.method = method
        self.ctx = ctx
        self.accounts = ctx.accounts
        self.registry = ctx.registry
        self.fault_status = fault_status
        self.max_faults = max_faults
        self.lock = threading.Lock()
        self.attempts: list[Attempt] = []
        self.switch_attempt: int | None = None
        self.switch_report = ""
        self.switch_error = ""
        self.faults_sent = 0
        self.serial = 0
        self.started = time.monotonic()
        self.events: list[str] = []
        # Set by a switch method that has to act on its own schedule (the
        # UI method waits for the agent's screen); the held request waits.
        self.switch_done = threading.Event()
        self.test_server_port: int | None = None
        # The interactive session (set by `run_interactive`), and a flag a
        # switch method sets while it drives that session's UI.
        self.tmux: Any = None
        self.app_server: Any = None
        self.interactive_fallback: list[str] = []
        self.sdk: Any = None
        self.ui_busy = threading.Event()
        # The switch is armed from the start of a headless run, and in an
        # interactive session only once the first prompt is sent, so a model
        # request the TUI makes while starting is not mistaken for the turn.
        self.armed = threading.Event()
        self.next_turn_delay = 2.0
        self.dump_bodies = False
        # Everything a switch did beyond the login file: refresh grants (and
        # whose), revocations, device authorizations.
        self.side_effects: list[str] = []

    # -- bookkeeping ------------------------------------------------------

    def log(self, line: str) -> None:
        stamp = f"{time.monotonic() - self.started:7.2f}s"
        self.events.append(f"{stamp} {line}")
        self.ctx.log(f"{stamp} {line}")

    def next_serial(self) -> int:
        with self.lock:
            self.serial += 1
            return self.serial

    def account_for_request(self, request: Request) -> Account | None:
        label = self.label_of(request)
        return self.accounts.get(label) if label in ("A", "B") else None

    def label_of(self, request: Request) -> str | None:
        joined = "\n".join(request.headers.values())
        label = self.registry.label_of_text(joined)
        if label is None and request.body and len(request.body) < 65536:
            # A refresh grant or a Gemini request carries the token in the body.
            label = self.registry.label_of_text(request.body.decode(errors="replace"))
        return label

    # -- fake OAuth endpoints ---------------------------------------------

    def oauth_endpoint(self, request: Request, provider: str) -> Exchange:
        """The token, device-code and discovery endpoints of a provider's auth
        host. A refresh grant is answered for the account whose refresh token
        it carries, with new tokens of that account; a login completing here
        (authorization-code or device-code grant) is answered for account B,
        the account every login in a run switches to."""
        path = request.path
        if path.endswith("/.well-known/openid-configuration"):
            base = f"https://{request.host}"
            return json_answer(
                {
                    "issuer": base,
                    "authorization_endpoint": f"{base}/oauth2/auth",
                    "token_endpoint": f"{base}/oauth2/token",
                    "device_authorization_endpoint": f"{base}/oauth2/device/code",
                    "userinfo_endpoint": f"{base}/oauth2/userinfo",
                    "jwks_uri": f"{base}/.well-known/jwks.json",
                    "response_types_supported": ["code"],
                    "grant_types_supported": [
                        "authorization_code",
                        "refresh_token",
                        "urn:ietf:params:oauth:grant-type:device_code",
                    ],
                    "code_challenge_methods_supported": ["S256"],
                }
            )
        if path.endswith("/jwks.json"):
            return json_answer({"keys": []})
        handler = self.profile_login_endpoints().get((request.method, path))
        if handler is not None:
            return handler(self, request)
        if re.search(r"/device/code$|/device_authorization$|/authorize/device$|/oauth2/device$", path):
            self.log(f"device authorization started on {request.host}{path}")
            self.side_effects.append(f"device authorization on {request.host}{path}")
            base = f"https://{request.host}"
            return json_answer(
                {
                    "device_code": "ahprobe-device-code-b",
                    "user_code": "AHPR-OBEB",
                    "verification_uri": f"{base}/device",
                    "verification_uri_complete": f"{base}/device?user_code=AHPR-OBEB",
                    "expires_in": 600,
                    "interval": 1,
                }
            )
        grant = request.json() if request.headers.get("content-type", "").startswith("application/json") else None
        if not isinstance(grant, dict):
            grant = request.form()
        grant_type = grant.get("grant_type", "")
        if grant_type == "urn:ietf:params:oauth:grant-type:token-exchange":
            # Codex's API-key exchange after a ChatGPT login.
            label = self.registry.label_of_text(grant.get("subject_token", "")) or "B"
            return json_answer({"access_token": self.accounts[label].api_key, "token_type": "Bearer"})
        if grant_type == "refresh_token":
            label = self.registry.label_of_text(grant.get("refresh_token", "")) or "A"
            self.log(f"refresh grant on {request.host}{path} for account {label}")
            self.side_effects.append(f"refresh grant for account {label}")
            return json_answer(self.token_answer(label, provider, scope=grant.get("scope")))
        if grant_type in ("authorization_code", "urn:ietf:params:oauth:grant-type:device_code"):
            self.log(f"{grant_type} grant on {request.host}{path}: login completes as account B")
            return json_answer(self.token_answer("B", provider, scope=grant.get("scope")))
        if path.endswith("/userinfo"):
            account = self.account_for_request(request) or self.accounts["B"]
            return json_answer({"sub": account.user_id, "email": account.email, "email_verified": True})
        if "revoke" in path or "logout" in path:
            self.log(f"revocation request on {request.host}{path}")
            self.side_effects.append(f"revocation {request.host}{path} ({self.label_of(request)})")
            return json_answer({})
        return json_answer({})

    def token_answer(self, label: str, provider: str, scope: str | None) -> dict[str, Any]:
        account = self.accounts[label]
        if provider == "openai":
            # Codex expects JWT access and id tokens carrying the account.
            access = account.access_token
            return {
                "access_token": access,
                "id_token": account.id_token,
                "refresh_token": account.refresh_token,
                "token_type": "Bearer",
                "expires_in": 864000,
            }
        answer: dict[str, Any] = {
            "access_token": account.access_token,
            "refresh_token": account.refresh_token,
            "token_type": "Bearer",
            "expires_in": 864000,
        }
        if provider == "claude":
            answer["scope"] = scope or " ".join(CLAUDE_SCOPES)
            answer["account"] = {"uuid": account.account_id, "email_address": account.email}
            answer["organization"] = {"uuid": "00000000-0000-4000-8000-0000000000f0", "name": "ahprobe"}
        if provider == "amp":
            # WorkOS User Management's answer: no expires_in, a user object.
            return {
                "access_token": account.access_token,
                "refresh_token": account.refresh_token,
                "user": {"id": account.user_id, "email": account.email},
            }
        if provider in ("xai", "google"):
            answer["id_token"] = account.id_token
            answer["scope"] = scope or "openid email profile offline_access"
        return answer

    def delegate(self, request: Request) -> Exchange:
        """Forward `request` to the `llm-api-proxy test-server` of this run
        and return its full answer (streams are short and complete)."""
        import http.client

        if self.test_server_port is None:
            return json_answer({})
        connection = http.client.HTTPConnection("127.0.0.1", self.test_server_port, timeout=60)
        headers = {
            key: value
            for key, value in request.headers.items()
            if key not in ("host", "connection", "content-length", "accept-encoding", "proxy-connection")
        }
        headers["host"] = request.host
        try:
            connection.request(request.method, request.target, body=request.body or None, headers=headers)
            response = connection.getresponse()
            body = response.read()
            passed = {
                key: value
                for key, value in response.getheaders()
                if key.lower().startswith(("grpc-", "connect-", "x-"))
            }
            return Exchange(
                response.status,
                body,
                response.getheader("content-type", "application/octet-stream"),
                passed,
            )
        finally:
            connection.close()

    def profile_login_endpoints(self) -> dict[tuple[str, str], Callable[["Probe", Request], Exchange]]:
        return LOGIN_ENDPOINTS.get(self.profile.name, {})

    # -- the request handler ----------------------------------------------

    def handle(self, request: Request) -> Exchange:
        label = self.label_of(request)
        is_inference = self.profile.is_inference(request)
        side = is_inference and is_side_request(request)
        if side:
            # A title or summary request the session makes beside the turn:
            # recorded, answered normally, never held or faulted.
            is_inference = False
        auth_hosts = AUTH_HOSTS.get(self.profile.name, ())
        kind = (
            "inference"
            if is_inference
            else "side"
            if side
            else "auth"
            if request.host in auth_hosts
            else "other"
        )
        with self.lock:
            index = len(self.attempts) + 1
            attempt = Attempt(
                index=index,
                elapsed=round(time.monotonic() - self.started, 2),
                host=request.host,
                method=request.method,
                path=request.path,
                kind=kind,
                account=label,
                status=0,
                header_digest=header_digest(request.headers),
            )
            if is_inference or side:
                attempt.model, attempt.body_key, attempt.body_summary = body_key(request.decoded())
                bearer = request.headers.get("authorization", "")
                attempt.authenticated = bearer.lower().startswith("bearer ") and self.registry.label_of_text(
                    bearer
                ) in ("A", "B")
            if self.dump_bodies and (is_inference or side) and request.body:
                dump = self.ctx.work / "bodies"
                dump.mkdir(exist_ok=True)
                (dump / f"{index:03d}-{request.host}.json").write_text(
                    redact(request.decoded().decode(errors="replace"), self.registry)
                )
            self.attempts.append(attempt)
            first_inference = is_inference and self.switch_attempt is None and self.armed.is_set()
            if first_inference:
                self.switch_attempt = index
            fault_again = (
                is_inference
                and self.fault_status != 0
                and not first_inference
                and self.is_retry_of_switched(attempt)
                and self.switch_attempt is not None
                and label != "B"
                and self.faults_sent < self.max_faults
            )
            if first_inference or fault_again:
                self.faults_sent += 1
        if first_inference:
            self.log(f"first model request #{index} ({label}) held; switching by {self.method}")
            self.run_switch()
            time.sleep(SETTLE_SECONDS)
            if self.fault_status == 0:
                # Next-turn measurement: the held request is answered
                # normally; the session's next turn shows what it uses.
                answer = self.profile.answer(self, request)
                attempt.status = answer.status
                attempt.note = "held; switch; answered"
                self.log(f"answering #{index} normally ({answer.status})")
                return answer
            attempt.status = self.fault_status
            attempt.note = "held; switch; fault"
            self.log(f"answering #{index} with {self.fault_status}")
            return self.fault()
        if fault_again:
            attempt.status = self.fault_status
            attempt.note = "fault (still not account B)"
            self.log(f"model request #{index} carried {label}; fault again")
            return self.fault()
        if (is_inference or side) and not attempt.authenticated:
            attempt.status = 401
            attempt.note = "unauthenticated: no fake account's bearer token"
            self.log(f"model request #{index} did not authenticate; answered 401")
            return fault_exchange(self.profile.name, 401)
        answer = self.profile.answer(self, request)
        attempt.status = answer.status
        if is_inference:
            self.log(f"model request #{index} carried {label}; answered {answer.status}")
        return answer

    def is_retry_of_switched(self, attempt: Attempt) -> bool:
        """Whether `attempt` repeats the request the switch faulted (same
        model, instructions and message count), as opposed to a parallel
        side request of the session (a title or classifier call), which is
        answered normally. Caller holds the lock."""
        if self.switch_attempt is None:
            return False
        faulted = self.attempts[self.switch_attempt - 1]
        return not faulted.body_key or attempt.body_key == faulted.body_key

    def fault(self) -> Exchange:
        return fault_exchange(self.profile.name, self.fault_status)

    def run_switch(self) -> None:
        method_impl = self.profile.methods.get(self.method)
        try:
            if self.method == "native-file":
                self.profile.write_login(self.ctx, self.accounts["B"])
                self.switch_report = "native login file rewritten with account B"
            elif method_impl is not None:
                self.switch_report = method_impl(self)
            else:
                raise RuntimeError(f"no {self.method} implementation for {self.profile.name}")
        except Exception as exc:  # noqa: BLE001 - recorded in the result
            self.switch_error = f"{type(exc).__name__}: {exc}"
            self.log(f"switch failed: {self.switch_error}")
        else:
            self.log(f"switch done: {self.switch_report}")


def fault_exchange(agent: str, status: int) -> Exchange:
    """The injected error, in the provider's own error shape. `5xx` and
    `429` are the retryable errors unrelated to credentials the protocol
    uses; `401` is the credential error measured for comparison. No
    `Retry-After`: the agent's own back-off decides the delay."""
    anthropic = agent == "claude"
    google = agent in ("gemini", "agy")
    if status == 401:
        if anthropic:
            body: dict[str, Any] = {
                "type": "error",
                "error": {"type": "authentication_error", "message": "OAuth token has expired."},
            }
        elif google:
            body = {
                "error": {
                    "code": 401,
                    "message": "Request had invalid authentication credentials.",
                    "status": "UNAUTHENTICATED",
                }
            }
        else:
            body = {
                "error": {
                    "message": "Your authentication token has expired.",
                    "type": "invalid_request_error",
                    "code": "token_expired",
                }
            }
    elif anthropic or status == 529:
        body = {"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}
    elif google:
        body = {
            "error": {
                "code": status,
                "message": "The service is currently unavailable.",
                "status": "UNAVAILABLE" if status != 429 else "RESOURCE_EXHAUSTED",
            }
        }
    else:
        body = {
            "error": {
                "message": "The server is temporarily unavailable; retry.",
                "type": "server_error",
                "code": "server_unavailable",
            }
        }
    return json_answer(body, status)


# --------------------------------------------------------------------------
# Switch methods other than the native file: login processes and RPCs
# --------------------------------------------------------------------------

ANSI = re.compile(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[()][A-Za-z0-9]")


def strip_ansi(text: str) -> str:
    return ANSI.sub("", text).replace("\r", "")


class LoginProcess:
    """An agent's own login command, run as a separate process with the
    session's `HOME` and environment, on a pseudo-terminal (`script`), so it
    behaves as when a user runs it in another terminal."""

    def __init__(self, probe: Probe, argv: list[str], extra_env: dict[str, str] | None = None) -> None:
        self.probe = probe
        env = dict(probe.ctx.env)
        env.update(extra_env or {})
        command = " ".join(shlex.quote(part) for part in argv)
        script = shutil.which("script", path=env.get("PATH"))
        if script is None:
            raise RuntimeError("`script` (util-linux) not found for a pseudo-terminal")
        self.process = subprocess.Popen(
            [script, "-qfec", command, "/dev/null"],
            env=env,
            cwd=probe.ctx.cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        self.output = ""
        self.lock = threading.Lock()
        self.log_path = probe.ctx.work / "login-process.log"
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self) -> None:
        assert self.process.stdout is not None
        while True:
            chunk = self.process.stdout.read1(4096) if hasattr(self.process.stdout, "read1") else self.process.stdout.read(1)
            if not chunk:
                return
            with self.lock:
                self.output += chunk.decode(errors="replace")
                text = strip_ansi(self.output)
            # Kept current, so a run that ends while the login still waits
            # leaves its prompt behind.
            self.log_path.write_text(redact(text, self.probe.registry))

    def text(self) -> str:
        with self.lock:
            return strip_ansi(self.output)

    def wait_for(self, pattern: str, timeout: float = 30.0) -> re.Match[str]:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            match = re.search(pattern, self.text(), re.M)
            if match:
                return match
            if self.process.poll() is not None:
                time.sleep(0.2)
                match = re.search(pattern, self.text(), re.M)
                if match:
                    return match
                raise RuntimeError(f"login process exited ({self.process.returncode}) before /{pattern}/")
            time.sleep(0.2)
        raise RuntimeError(f"login process did not print /{pattern}/ within {timeout}s")

    def send(self, text: str) -> None:
        assert self.process.stdin is not None
        self.process.stdin.write(text.encode())
        self.process.stdin.flush()

    def finish(self, timeout: float = 30.0) -> int | None:
        try:
            code = self.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(self.process.pid, signal.SIGTERM)
            code = None
        self.reader.join(timeout=2)
        self.log_path.write_text(redact(self.text(), self.probe.registry))
        return code


def authorize_url(text: str) -> urllib.parse.ParseResult:
    match = re.search(r"https://[^\s\x07\x1b]*?(?:authorize|oauth2/auth|loginDeepControl)[^\s\x07\x1b]*", text)
    if not match:
        raise RuntimeError("no authorization URL in the login output")
    return urllib.parse.urlparse(match.group(0))


def login_lands_on_b(probe: Probe) -> str:
    """Which account each native login file holds after the switch."""
    parts = []
    for relative in probe.profile.login_files:
        path = probe.ctx.home / relative
        if path.exists():
            label = probe.registry.label_of_text(path.read_text(errors="replace"))
            parts.append(f"{relative}: {label or 'no fake account'}")
    return "login files after the switch: " + ("; ".join(parts) or "none")


def claude_second_session_login(probe: Probe) -> str:
    """`claude auth login` in another process: it prints the authorization
    URL and reads the code a user pastes from the browser's callback page
    (`code#state`); the fake token endpoint answers account B."""
    login = LoginProcess(probe, [probe.ctx.binary, "auth", "login"])
    login.wait_for(r"oauth/authorize\?\S+")
    url = authorize_url(login.text())
    state = urllib.parse.parse_qs(url.query).get("state", [""])[0]
    login.wait_for(r"Paste code here")
    login.send(f"ahprobe-code-b#{state}\r")
    code = login.finish(timeout=60)
    return f"`claude auth login` exited {code}; {login_lands_on_b(probe)}"


def codex_device_usercode(probe: Probe, request: Request) -> Exchange:
    probe.side_effects.append("device authorization on auth.openai.com")
    return json_answer({"device_auth_id": "ahprobe-device-b", "user_code": "AHPR-OBEB", "interval": "1"})


def codex_device_token(probe: Probe, request: Request) -> Exchange:
    # The user approved at once: Codex then exchanges this code at
    # /oauth/token (authorization_code grant), answered for account B.
    return json_answer(
        {"authorization_code": "ahprobe-code-b", "code_challenge": "ahprobe", "code_verifier": "ahprobe"}
    )


def cursor_auth_poll(probe: Probe, request: Request) -> Exchange:
    account = probe.accounts["B"]
    probe.log("cursor login poll answered for account B")
    return json_answer(
        {"accessToken": account.access_token, "refreshToken": account.refresh_token, "authId": account.user_id}
    )


LOGIN_ENDPOINTS: dict[str, dict[tuple[str, str], Callable[[Probe, Request], Exchange]]] = {}
LOGIN_ENDPOINTS.update(
    {
        "codex": {
            ("POST", "/api/accounts/deviceauth/usercode"): codex_device_usercode,
            ("POST", "/api/accounts/deviceauth/token"): codex_device_token,
        },
        "cursor": {("GET", "/auth/poll"): cursor_auth_poll},
        # OpenCode's ChatGPT (headless) login is Codex's device-code login.
        "opencode": {
            ("POST", "/api/accounts/deviceauth/usercode"): codex_device_usercode,
            ("POST", "/api/accounts/deviceauth/token"): codex_device_token,
        },
    }
)


class JsonRpcSession:
    """A line-delimited JSON-RPC 2.0 peer on a child's stdio (Codex's
    `app-server`, https://github.com/openai/codex/tree/main/codex-rs/app-server):
    requests wait for their response; notifications are kept in order."""

    def __init__(self, probe: Probe, argv: list[str]) -> None:
        self.probe = probe
        self.log = (probe.ctx.work / "app-server.log").open("a")
        self.process = subprocess.Popen(
            argv,
            env=probe.ctx.env,
            cwd=probe.ctx.cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.log,
            text=True,
            start_new_session=True,
        )
        self.lock = threading.Condition()
        self.responses: dict[int, dict[str, Any]] = {}
        self.notifications: list[dict[str, Any]] = []
        self.next_id = 0
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        assert self.process.stdout is not None
        for line in self.process.stdout:
            try:
                message = json.loads(line)
            except ValueError:
                continue
            self.log.write(redact(line, self.probe.registry))
            self.log.flush()
            with self.lock:
                if "id" in message and ("result" in message or "error" in message):
                    self.responses[int(message["id"])] = message
                elif "method" in message and "id" in message:
                    # A server request (approval, token refresh): decline.
                    self._write({"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32601, "message": "not supported by the probe"}})
                elif "method" in message:
                    self.notifications.append(message)
                self.lock.notify_all()

    def _write(self, message: dict[str, Any]) -> None:
        assert self.process.stdin is not None
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def request(self, method: str, params: dict[str, Any], timeout: float = 60.0) -> dict[str, Any]:
        with self.lock:
            self.next_id += 1
            request_id = self.next_id
            self._write({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
            deadline = time.monotonic() + timeout
            while request_id not in self.responses:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or self.process.poll() is not None:
                    raise RuntimeError(f"no answer to {method}")
                self.lock.wait(remaining)
            message = self.responses.pop(request_id)
        if "error" in message:
            raise RuntimeError(f"{method} failed: {message['error']}")
        return message.get("result") or {}

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        message: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            message["params"] = params
        with self.lock:
            self._write(message)

    def wait_notification(self, method: str, after: int = 0, timeout: float = 60.0) -> dict[str, Any] | None:
        deadline = time.monotonic() + timeout
        with self.lock:
            while True:
                for message in self.notifications[after:]:
                    if message.get("method") == method:
                        return message
                remaining = deadline - time.monotonic()
                if remaining <= 0 or self.process.poll() is not None:
                    return None
                self.lock.wait(min(remaining, 1.0))

    def close(self) -> None:
        try:
            os.killpg(self.process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(self.process.pid, signal.SIGKILL)


def run_codex_app_server(probe: Probe, timeout: float) -> dict[str, Any]:
    """Codex as an embedding client runs it: `codex app-server` over stdio,
    one thread, one turn (two for a next-turn measurement)."""
    rpc = JsonRpcSession(probe, [probe.ctx.binary, "app-server"])
    probe.app_server = rpc
    phase = "starting"
    try:
        rpc.request("initialize", {"clientInfo": {"name": "ahprobe", "title": None, "version": "1"}})
        rpc.notify("initialized")
        thread = rpc.request("thread/start", {"cwd": str(probe.ctx.cwd)})
        thread_id = thread.get("thread", {}).get("id") or thread.get("threadId")
        probe.armed.set()
        marker = len(rpc.notifications)
        rpc.request("turn/start", {"threadId": thread_id, "input": [{"type": "text", "text": PROMPT_ONE, "text_elements": []}]})
        phase = "turn-one"
        if rpc.wait_notification("turn/completed", marker, timeout) is None:
            return {"returncode": rpc.process.poll(), "stdout": "", "stderr": "", "timed_out": True, "phase": phase}
        if probe.fault_status == 0:
            time.sleep(probe.next_turn_delay)
            marker = len(rpc.notifications)
            rpc.request("turn/start", {"threadId": thread_id, "input": [{"type": "text", "text": PROMPT_TWO, "text_elements": []}]})
            phase = "turn-two"
            if rpc.wait_notification("turn/completed", marker, timeout) is None:
                return {"returncode": rpc.process.poll(), "stdout": "", "stderr": "", "timed_out": True, "phase": phase}
        phase = "done"
        return {"returncode": 0, "stdout": "", "stderr": "", "timed_out": False, "phase": phase}
    finally:
        rpc.close()


def codex_app_server_login(probe: Probe) -> str:
    """`account/login/start` (`chatgptDeviceCode`) on the session's own
    app-server, while its turn is pending: the documented programmatic login
    of an embedding client."""
    rpc = getattr(probe, "app_server", None)
    if rpc is None:
        raise RuntimeError("the programmatic method needs --session app-server")
    marker = len(rpc.notifications)
    started = rpc.request("account/login/start", {"type": "chatgptDeviceCode"}, timeout=30)
    completed = rpc.wait_notification("account/login/completed", marker, timeout=40)
    updated = rpc.wait_notification("account/updated", marker, timeout=5)
    outcome = (completed or {}).get("params", {})
    return (
        f"app-server `account/login/start` chatgptDeviceCode answered {sorted(started)}; "
        f"login completed: {outcome.get('success')} {outcome.get('error') or ''}; "
        f"account/updated {'sent' if updated else 'not sent'}; {login_lands_on_b(probe)}"
    )


class ClaudeSdkSession:
    """Claude Code's SDK transport: `claude -p --input-format stream-json
    --output-format stream-json --verbose`, user messages and control
    requests in, events and control responses out (one JSON per line)."""

    def __init__(self, probe: Probe) -> None:
        self.probe = probe
        self.log = (probe.ctx.work / "sdk.log").open("a")
        argv = [
            probe.ctx.binary,
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ]
        self.process = subprocess.Popen(
            argv,
            env=probe.ctx.env,
            cwd=probe.ctx.cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.log,
            text=True,
            start_new_session=True,
        )
        self.lock = threading.Condition()
        self.events: list[dict[str, Any]] = []
        self.responses: dict[str, dict[str, Any]] = {}
        self.serial = 0
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        assert self.process.stdout is not None
        for line in self.process.stdout:
            try:
                message = json.loads(line)
            except ValueError:
                continue
            self.log.write(redact(line, self.probe.registry))
            self.log.flush()
            with self.lock:
                if message.get("type") == "control_response":
                    response = message.get("response", {})
                    self.responses[str(response.get("request_id"))] = response
                else:
                    self.events.append(message)
                self.lock.notify_all()

    def _write(self, message: dict[str, Any]) -> None:
        assert self.process.stdin is not None
        with self.lock:
            self.process.stdin.write(json.dumps(message) + "\n")
            self.process.stdin.flush()

    def user(self, text: str) -> int:
        with self.lock:
            marker = len(self.events)
        self._write({"type": "user", "message": {"role": "user", "content": text}})
        return marker

    def control(self, request: dict[str, Any], timeout: float = 60.0) -> dict[str, Any]:
        with self.lock:
            self.serial += 1
            request_id = f"ahprobe-{self.serial}"
        self._write({"type": "control_request", "request_id": request_id, "request": request})
        deadline = time.monotonic() + timeout
        with self.lock:
            while request_id not in self.responses:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or self.process.poll() is not None:
                    raise RuntimeError(f"no control response to {request.get('subtype')}")
                self.lock.wait(remaining)
            response = self.responses.pop(request_id)
        if response.get("subtype") == "error":
            raise RuntimeError(f"{request.get('subtype')} refused: {response.get('error')}")
        return response.get("response") or {}

    def wait_result(self, after: int, timeout: float) -> dict[str, Any] | None:
        deadline = time.monotonic() + timeout
        with self.lock:
            while True:
                for event in self.events[after:]:
                    if event.get("type") == "result":
                        return event
                remaining = deadline - time.monotonic()
                if remaining <= 0 or self.process.poll() is not None:
                    return None
                self.lock.wait(min(remaining, 1.0))

    def close(self) -> None:
        try:
            if self.process.stdin:
                self.process.stdin.close()
            self.process.wait(timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            try:
                os.killpg(self.process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass


def run_claude_sdk(probe: Probe, timeout: float) -> dict[str, Any]:
    sdk = ClaudeSdkSession(probe)
    probe.sdk = sdk
    phase = "turn-one"
    try:
        probe.armed.set()
        marker = sdk.user(PROMPT_ONE)
        result = sdk.wait_result(marker, timeout)
        if result is None:
            return {"returncode": sdk.process.poll(), "stdout": "", "stderr": "", "timed_out": True, "phase": phase}
        text = str(result.get("result", ""))
        if probe.fault_status == 0:
            time.sleep(probe.next_turn_delay)
            phase = "turn-two"
            marker = sdk.user(PROMPT_TWO)
            result = sdk.wait_result(marker, timeout)
            if result is None:
                return {"returncode": sdk.process.poll(), "stdout": text, "stderr": "", "timed_out": True, "phase": phase}
            text += "\n" + str(result.get("result", ""))
        return {"returncode": 0, "stdout": text, "stderr": "", "timed_out": False, "phase": "done"}
    finally:
        sdk.close()


def claude_sdk_login(probe: Probe) -> str:
    """The SDK's control requests `claude_authenticate`,
    `claude_oauth_callback` and `claude_oauth_wait_for_completion`, sent to
    the session's own process while its turn is pending."""
    sdk = getattr(probe, "sdk", None)
    if sdk is None:
        raise RuntimeError("the programmatic method needs --session sdk")
    urls = sdk.control({"subtype": "claude_authenticate", "loginWithClaudeAi": True}, timeout=30)
    url = urllib.parse.urlparse(str(urls.get("manualUrl") or urls.get("automaticUrl") or ""))
    state = urllib.parse.parse_qs(url.query).get("state", [""])[0]
    sdk.control(
        {"subtype": "claude_oauth_callback", "authorizationCode": "ahprobe-code-b", "state": state},
        timeout=30,
    )
    try:
        sdk.control({"subtype": "claude_oauth_wait_for_completion"}, timeout=40)
        waited = "waited for completion"
    except RuntimeError as exc:
        # The callback already completed the flow.
        waited = f"no flow left to wait for ({exc})"
    return f"SDK control login: authenticate, callback, {waited}; {login_lands_on_b(probe)}"


def ui_session(probe: Probe) -> "Tmux":
    if probe.tmux is None:
        raise RuntimeError("the ui-login method needs --session interactive")
    return probe.tmux


def claude_ui_login(probe: Probe) -> str:
    """Type `/login` into the running session while its turn is pending,
    then complete the claude.ai login in the UI (paste `code#state`)."""
    tmux = ui_session(probe)
    probe.ui_busy.set()
    steps = []
    try:
        tmux.type("/login")
        time.sleep(0.5)
        tmux.keys("Enter")
        dialog = r"Claude account with subscription|Select login method|oauth/authorize"
        try:
            screen = tmux.wait_for(dialog + r"|to send now", timeout=15)
        except RuntimeError as exc:
            return f"`/login` typed during the pending turn; no login dialog: {exc}"
        if "to send now" in screen and not re.search(dialog, screen):
            # The busy UI queued `/login`; the UI offers to send it now.
            steps.append("`/login` queued behind the pending turn; sent now (ctrl+x ctrl+s)")
            tmux.keys("C-x")
            time.sleep(0.2)
            tmux.keys("C-s")
            try:
                screen = tmux.wait_for(dialog, timeout=15)
            except RuntimeError as exc:
                return "; ".join(steps) + f"; no login dialog: {exc}"
        steps.append("login dialog shown")
        if "oauth/authorize" not in screen:
            tmux.keys("Enter")
            screen = tmux.wait_for(r"oauth/authorize", timeout=15)
        joined = re.sub(r"\s*\n\s*", "", screen)
        url = authorize_url(joined)
        state = urllib.parse.parse_qs(url.query).get("state", [""])[0]
        tmux.wait_for(r"Paste code here", timeout=15)
        tmux.type(f"ahprobe-code-b#{state}")
        time.sleep(0.3)
        tmux.keys("Enter")
        screen = tmux.wait_for(r"Login successful|Logged in|Press Enter to continue|error|failed", timeout=20)
        steps.append("code pasted: " + ("login successful" if re.search(r"successful|Logged in", screen) else "login failed"))
        if "Press Enter" in screen:
            tmux.keys("Enter")
        time.sleep(1.0)
        return "; ".join(steps) + f"; {login_lands_on_b(probe)}"
    finally:
        probe.ui_busy.clear()


def opencode_ui_login(probe: Probe) -> str:
    """`/connect` in OpenCode's TUI during the pending turn: OpenAI, then
    "ChatGPT Pro/Plus (headless)", the device-code login (completed by the
    fake endpoints)."""
    tmux = ui_session(probe)
    probe.ui_busy.set()
    try:
        tmux.type("/connect")
        time.sleep(0.5)
        tmux.keys("Enter")
        tmux.wait_for(r"Connect a provider", timeout=12)
        tmux.type("OpenAI")
        time.sleep(1.0)
        tmux.keys("Enter")
        screen = tmux.wait_for(r"headless", timeout=12)
        options = [line for line in screen.splitlines() if re.search(r"ChatGPT|API key|Manually", line)]
        index = next((n for n, line in enumerate(options) if "headless" in line), 1)
        for _ in range(index):
            tmux.keys("Down")
            time.sleep(0.2)
        tmux.keys("Enter")
        time.sleep(5.0)
        return f"`/connect` → OpenAI → headless completed during the pending turn; {login_lands_on_b(probe)}"
    finally:
        probe.ui_busy.clear()


def grok_provider_token_file(ctx: RunContext) -> Path:
    return ctx.work / "grok-auth-provider-token.json"


def grok_provider_env(ctx: RunContext) -> dict[str, str]:
    """grok's documented external auth provider (`GROK_AUTH_PROVIDER_COMMAND`,
    ~/.grok/docs/user-guide/02-authentication.md): a command whose stdout is
    the token, re-run before the token expires."""
    path = grok_provider_token_file(ctx)
    account = ctx.accounts["A"]
    path.write_text(json.dumps({"access_token": account.access_token, "expires_in": 3600, "issuer": GROK_ISSUER}))
    return {"GROK_AUTH_PROVIDER_COMMAND": f"cat {shlex.quote(str(path))}"}


def grok_provider_switch(probe: Probe) -> str:
    account = probe.accounts["B"]
    grok_provider_token_file(probe.ctx).write_text(
        json.dumps({"access_token": account.access_token, "expires_in": 3600, "issuer": GROK_ISSUER})
    )
    return f"external auth provider's output switched to account B; {login_lands_on_b(probe)}"


def grok_ui_login(probe: Probe) -> str:
    """`/login` in grok's TUI during the pending turn opens its sign-in
    screen ("A browser window will open … Paste your token here"); the
    browser leg is skipped and the code a user would paste is typed."""
    tmux = ui_session(probe)
    probe.ui_busy.set()
    steps = []
    try:
        tmux.type("/login")
        time.sleep(0.5)
        tmux.keys("Enter")
        try:
            tmux.wait_for(r"Paste your token here|browser window will open", timeout=12)
        except RuntimeError as exc:
            return f"`/login` typed during the pending turn: no sign-in screen ({exc})"
        steps.append("`/login` opened the sign-in screen during the pending turn")
        tmux.type("ahprobe-code-b")
        time.sleep(0.3)
        tmux.keys("Enter")
        time.sleep(4.0)
        screen = tmux.screen()
        last = " / ".join(row.strip() for row in screen.splitlines() if row.strip())[-160:]
        steps.append("pasted a code" + ("; the sign-in screen is still open" if "submit" in last else ""))
        return "; ".join(steps) + f"; {login_lands_on_b(probe)}"
    finally:
        probe.ui_busy.clear()


def ui_login_attempt(command: str, dialog: str) -> Callable[[Probe], str]:
    """Type the agent's own login command into its TUI while the turn is
    pending and record what the UI does: shows the login dialog, queues the
    command behind the turn, or ignores it. Completing the login in the
    dialog is agent-specific (see `claude_ui_login`)."""

    def attempt(probe: Probe) -> str:
        tmux = ui_session(probe)
        probe.ui_busy.set()
        try:
            tmux.type(command)
            time.sleep(0.5)
            tmux.keys("Enter")
            time.sleep(1.5)
            if re.search(rf"[>❯]\s*{re.escape(command)}\s*$", tmux.screen(), re.M) and not re.search(dialog, tmux.screen()):
                # The first Enter accepted the completion menu's entry.
                tmux.keys("Enter")
            try:
                screen = tmux.wait_for(dialog, timeout=12)
            except RuntimeError:
                screen = tmux.screen()
                queued = re.search(r"queued|send now|follow-up|steer", screen, re.I)
                state = "queued behind the pending turn" if queued else "no login dialog"
                return f"`{command}` typed during the pending turn: {state}; {login_lands_on_b(probe)}"
            line = next((row.strip() for row in screen.splitlines() if re.search(dialog, row)), "")
            # Leave the dialog without completing it, so the pending turn
            # is not disturbed further.
            tmux.keys("Escape")
            return (
                f"`{command}` opened the login UI during the pending turn ({line[:80]!r}); "
                f"completing it is not automated; {login_lands_on_b(probe)}"
            )
        finally:
            probe.ui_busy.clear()

    return attempt


def run_login(probe: Probe, argv: list[str], label: str, extra_env: dict[str, str] | None = None) -> str:
    login = LoginProcess(probe, argv, extra_env)
    code = login.finish(timeout=60)
    tail_text = " / ".join(line.strip() for line in login.text().splitlines()[-3:] if line.strip())
    return f"`{label}` exited {code} ({redact(tail_text, probe.registry)[:200]}); {login_lands_on_b(probe)}"


def opencode_second_session_login(probe: Probe) -> str:
    """`opencode auth login`: pick OpenAI, then "ChatGPT Pro/Plus
    (headless)", the device-code login against Codex's endpoints."""
    tmux = Tmux(probe, "login-screens.log")
    try:
        tmux.start([probe.ctx.binary, "auth", "login"])
        tmux.wait_for(r"Select provider", timeout=30)
        tmux.type("OpenAI")
        time.sleep(1.0)
        tmux.keys("Enter")
        screen = tmux.wait_for(r"headless", timeout=20)
        # Move the cursor down to the headless entry.
        options = [line for line in screen.splitlines() if re.search(r"[○●◉◯]", line)]
        index = next((n for n, line in enumerate(options) if "headless" in line), 1)
        for _ in range(index):
            tmux.keys("Down")
            time.sleep(0.2)
        tmux.keys("Enter")
        status = tmux.wait_dead(timeout=60)
        last = " / ".join(line.strip() for line in tmux.screen().splitlines() if line.strip())[-200:]
    finally:
        tmux.close()
    return f"`opencode auth login` (OpenAI, headless) exited {status} ({last}); {login_lands_on_b(probe)}"


def codex_second_session_login(probe: Probe) -> str:
    return run_login(probe, [probe.ctx.binary, "login", "--device-auth"], "codex login --device-auth")


def grok_second_session_login(probe: Probe) -> str:
    return run_login(probe, [probe.ctx.binary, "login", "--device-auth"], "grok login --device-auth")


def cursor_second_session_login(probe: Probe) -> str:
    # `NO_OPEN_BROWSER` is the login command's documented switch to print
    # the URL instead of opening a browser; the login then polls.
    return run_login(probe, [probe.ctx.binary, "login"], "cursor-agent login", {"NO_OPEN_BROWSER": "1"})


def amp_second_session_login(probe: Probe) -> str:
    # Amp asks before replacing a saved login; a user switching accounts
    # answers yes.
    login = LoginProcess(probe, [probe.ctx.binary, "login"])
    login.wait_for(r"log in again\?", timeout=20)
    login.send("y")
    time.sleep(0.5)
    login.send("\n")
    code = login.finish(timeout=40)
    tail_text = " / ".join(line.strip() for line in login.text().splitlines()[-3:] if line.strip())
    return f"`amp login` (answered yes to logging in again) exited {code} ({tail_text[:200]}); {login_lands_on_b(probe)}"


AUTH_HOSTS: dict[str, tuple[str, ...]] = {
    "claude": ("platform.claude.com", "console.anthropic.com", "claude.ai"),
    "codex": ("auth.openai.com",),
    "grok": ("auth.x.ai", "accounts.x.ai"),
    "opencode": ("auth.openai.com",),
    "gemini": ("oauth2.googleapis.com", "www.googleapis.com"),
    "agy": ("oauth2.googleapis.com", "www.googleapis.com"),
    "cursor": (),
    "amp": ("authapi.ampcode.com",),
    "goose": ("auth.openai.com",),
}


def profile_hosts(*hosts: str) -> tuple[str, ...]:
    return tuple(hosts)


PROFILES: dict[str, Profile] = {}


def register(profile: Profile) -> Profile:
    PROFILES[profile.name] = profile
    return profile


register(
    Profile(
        name="claude",
        binaries=("claude",),
        hosts=profile_hosts(
            "api.anthropic.com",
            "platform.claude.com",
            "console.anthropic.com",
            "claude.ai",
            "statsig.anthropic.com",
        ),
        login_files=(".claude/.credentials.json",),
        write_login=claude_write_login,
        first_run_state=claude_first_run,
        command=lambda ctx: [ctx.binary, "-p", "Say hi."],
        is_inference=claude_is_inference,
        answer=claude_answer,
        retryable_status=529,
        methods={
            "second-session-login": claude_second_session_login,
            "programmatic": claude_sdk_login,
            "ui-login": claude_ui_login,
        },
        programmatic_session="sdk",
        interactive_command=lambda ctx: [ctx.binary],
        dialogs=(
            (r"Choose the text style|Dark mode", ("Enter",)),
            (r"Press Enter to continue|Security notes", ("Enter",)),
            (r"Use Claude Code's terminal setup", ("Enter",)),
            # Move off "No, exit" and let the next rule confirm "Yes" once the
            # cursor is really on it. 2.1.322 draws this menu before it takes
            # keys: a Down sent then is dropped, and an Enter after it chose
            # "No, exit" and ended the session (2026-11-16).
            (r"❯ No, exit", ("Down",)),
            (r"❯ (1\. )?Yes, (I trust this folder|proceed)", ("Enter",)),
        ),
        ready_pattern=r"^\s*[❯>]\s*$|\? for shortcuts",
    )
)

register(
    Profile(
        name="codex",
        binaries=("codex",),
        hosts=profile_hosts("chatgpt.com", "api.openai.com", "auth.openai.com", "ab.chatgpt.com"),
        login_files=(".codex/auth.json",),
        write_login=codex_write_login,
        methods={"second-session-login": codex_second_session_login, "programmatic": codex_app_server_login},
        programmatic_session="app-server",
        unavailable_methods={
            "ui-login": "the TUI has `/logout` only; logging in again needs a new session",
        },
        command=lambda ctx: [ctx.binary, "exec", "--skip-git-repo-check", "Say hi."],
        is_inference=codex_is_inference,
        answer=codex_answer,
        interactive_command=lambda ctx: [ctx.binary],
        interactive_fallback_args=("--no-daemon",),
        dialogs=(),
        ready_pattern=r"^›|^▌|context left|\? for shortcuts",
    )
)

register(
    Profile(
        name="grok",
        binaries=("grok",),
        hosts=profile_hosts("api.x.ai", "cli-chat-proxy.grok.com", "auth.x.ai", "accounts.x.ai"),
        login_files=(".grok/auth.json",),
        write_login=grok_write_login,
        method_env={"programmatic": grok_provider_env},
        methods={
            "programmatic": grok_provider_switch,
            "second-session-login": grok_second_session_login,
            "ui-login": grok_ui_login,
        },
        command=lambda ctx: [ctx.binary, "-p", "Say hi."],
        is_inference=grok_is_inference,
        answer=grok_answer,
        interactive_command=lambda ctx: [ctx.binary],
        dialogs=(),
        ready_pattern=r"^\s*│\s*❯\s+│?\s*$",
    )
)


register(
    Profile(
        name="opencode",
        binaries=("opencode",),
        hosts=profile_hosts("chatgpt.com", "auth.openai.com", "api.openai.com", "models.dev", "opencode.ai"),
        login_files=(".local/share/opencode/auth.json",),
        write_login=opencode_write_login,
        login_env=opencode_login_env,
        unavailable_methods={
            "programmatic": "its server's `PUT /auth/:id` writes the same auth.json the native-file method rewrites",
        },
        methods={
            "second-session-login": opencode_second_session_login,
            "ui-login": opencode_ui_login,
        },
        command=lambda ctx: [ctx.binary, "run", "Say hi."],
        is_inference=opencode_is_inference,
        answer=opencode_answer,
        interactive_command=lambda ctx: [ctx.binary],
        ready_pattern=r"Ask anything|ctrl\+p commands|tab agents",
    )
)

register(
    Profile(
        name="goose",
        binaries=("goose",),
        hosts=profile_hosts("chatgpt.com", "auth.openai.com", "api.openai.com"),
        login_files=(".config/goose/chatgpt_codex/tokens.json",),
        write_login=goose_write_login,
        unavailable_methods={
            "second-session-login": "its ChatGPT sign-in runs inside `goose configure`, which needs a browser callback; not automated",
            "programmatic": "ACP `_goose/unstable/providers/config/authenticate`; not measured",
            "ui-login": "no login command in a session",
        },
        first_run_state=goose_first_run,
        command=lambda ctx: [ctx.binary, "run", "--no-session", "-t", "Say hi."],
        interactive_command=lambda ctx: [ctx.binary, "session"],
        # The usage-data question a first session asks: the user declines.
        dialogs=((r"◆\s+Share anonymous usage data", ("Right", "Enter")),),
        ready_pattern=r"\( O\)>\s*$|goose is ready",
        is_inference=codex_is_inference,
        answer=codex_answer,
    )
)

register(
    Profile(
        name="gemini",
        binaries=("gemini",),
        hosts=profile_hosts(
            "cloudcode-pa.googleapis.com",
            "oauth2.googleapis.com",
            "www.googleapis.com",
            "play.googleapis.com",
        ),
        login_files=(".gemini/oauth_creds.json", ".gemini/google_accounts.json"),
        write_login=gemini_write_login,
        methods={"ui-login": ui_login_attempt("/auth", r"Get started|Login with Google|Use Gemini API Key|Select Auth Method")},
        unavailable_methods={
            "second-session-login": "no login command outside the TUI (`/auth` in a session only)",
            "programmatic": "only ACP `authenticate` (`gemini --acp`), which clears the cached login only when the method changes (packages/cli/src/zed-integration); not measured",
        },
        first_run_state=gemini_first_run,
        # Headless runs refuse an untrusted folder; `--skip-trust` trusts it
        # for this session only (no settings file is written).
        command=lambda ctx: [ctx.binary, "--skip-trust", "-p", "Say hi."],
        interactive_command=lambda ctx: [ctx.binary],
        dialogs=(
            (r"Do you trust this folder|Trust folder", ("Enter",)),
            (r"Select Theme", ("Enter",)),
        ),
        ready_pattern=r"Type your message|^\s*>\s+Type",
        is_inference=gemini_is_inference,
        answer=google_answer,
        test_server_type="agy",
    )
)

register(
    Profile(
        name="agy",
        binaries=("agy",),
        binary_aliases=("antigravity",),
        hosts=profile_hosts(
            "cloudcode-pa.googleapis.com",
            "daily-cloudcode-pa.googleapis.com",
            "oauth2.googleapis.com",
            "www.googleapis.com",
            "antigravity-unleash.goog",
        ),
        login_files=(".gemini/antigravity-cli/antigravity-oauth-token",),
        write_login=agy_write_login,
        methods={"ui-login": ui_login_attempt("/logout", r"[Ll]ogged out|Sign in|Authentication required|log in")},
        unavailable_methods={
            "second-session-login": "no login command; a session signs in at start only when it has no login",
            "programmatic": "no documented interface; its language-server RPCs belong to the Antigravity application",
        },
        first_run_state=agy_first_run,
        command=lambda ctx: [ctx.binary, "-p", "Say hi."],
        interactive_command=lambda ctx: [ctx.binary],
        dialogs=(
            (r"enter Toggle", ("Down", "Right", "Enter")),
            (r"\[Next\]|enter Confirm", ("Enter",)),
        ),
        ready_pattern=r"^\s*[>❯]\s*$|Ask anything|Type a message",
        version_args=("--version",),
        is_inference=cloud_code_is_inference,
        answer=google_answer,
        test_server_type="agy",
    )
)

register(
    Profile(
        name="cursor",
        binaries=("cursor-agent",),
        hosts=profile_hosts("api2.cursor.sh", "api3.cursor.sh", "repo42.cursor.sh", "api5.cursor.sh"),
        login_files=(".config/cursor/auth.json",),
        write_login=cursor_write_login,
        unavailable_methods={"programmatic": "no interface for the agent's own login"},
        methods={
            "second-session-login": cursor_second_session_login,
            "ui-login": ui_login_attempt("/login", r"loginDeepControl|Log in|Logging in|browser"),
        },
        first_run_state=cursor_first_run,
        # `--trust` answers the workspace-trust prompt for this run only.
        command=lambda ctx: [ctx.binary, "--trust", "-p", "Say hi."],
        interactive_command=lambda ctx: [ctx.binary],
        dialogs=((r"Trust this workspace|Do you trust", ("Enter",)),),
        ready_pattern=r"→ Plan, search, build anything|Add a follow-up|^\s*→\s",
        is_inference=cursor_is_inference,
        answer=cursor_answer,
        test_server_type="cursor",
    )
)

register(
    Profile(
        name="amp",
        binaries=("amp",),
        hosts=profile_hosts("ampcode.com", "authapi.ampcode.com"),
        # Amp 0.0.1792022479 keeps saved accounts in accounts.json (with the
        # active one per server) and their secrets in accounts/secrets.json;
        # a login from before multi-account support (secrets.json) is
        # adopted as a "legacy" account. The native-file switch rewrites
        # that legacy file, which every pinned version reads.
        login_files=(
            ".local/share/amp/secrets.json",
            ".local/share/amp/accounts.json",
            ".local/share/amp/accounts/secrets.json",
        ),
        write_login=amp_write_login,
        unavailable_methods={
            "programmatic": "no RPC for its login; `amp account switch` changes the active saved account, the same change the second-session login makes",
        },
        methods={
            "second-session-login": amp_second_session_login,
            "ui-login": ui_login_attempt("/login", r"auth/cli|Log in|log in again|device"),
        },
        command=lambda ctx: [ctx.binary, "-x", "Say hi."],
        interactive_command=lambda ctx: [ctx.binary],
        dialogs=(
            (r"Enter to get started", ("Enter",)),
            (r"5/5\s*$", ("Enter",)),
            (r"Space to continue", ("Space",)),
        ),
        ready_pattern=r"ctrl\+o for commands",
        version_args=("version",),
        is_inference=amp_is_inference,
        answer=amp_answer,
    )
)


# --------------------------------------------------------------------------
# Harness: CA, interception proxy, network namespace
# --------------------------------------------------------------------------


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def wait_for_port(port: int, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.1)
    raise RuntimeError(f"port {port} did not open within {timeout}s")


def make_ca(directory: Path) -> tuple[Path, Path]:
    """A throwaway CA for this run only (`openssl`, from the dev shell)."""
    openssl = shutil.which("openssl")
    if openssl is None:
        raise RuntimeError("openssl not found; run inside the dev shell")
    cert = directory / "ca.pem"
    key = directory / "ca-key.pem"
    subprocess.run(
        [
            openssl,
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-keyout",
            str(key),
            "-out",
            str(cert),
            "-days",
            "2",
            "-subj",
            "/CN=Agent Harbor credential-switch probe CA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    # rcgen reads a PKCS#8 key.
    pk8 = directory / "ca-key.pk8.pem"
    subprocess.run(
        [openssl, "pkcs8", "-topk8", "-nocrypt", "-in", str(key), "-out", str(pk8)],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return cert, pk8


def find_llm_api_proxy(explicit: str | None) -> str:
    candidates = [explicit] if explicit else []
    target = os.environ.get("CARGO_TARGET_DIR")
    for base in [target, str(REPO_ROOT / "target")]:
        if base:
            candidates += [f"{base}/debug/llm-api-proxy", f"{base}/release/llm-api-proxy"]
    found = shutil.which("llm-api-proxy")
    if found:
        candidates.append(found)
    for candidate in candidates:
        if candidate and Path(candidate).is_file():
            return candidate
    raise RuntimeError("llm-api-proxy not found; `cargo build -p llm-api-proxy` in the dev shell")


def in_network_namespace() -> bool:
    """True when the only interface with an address is loopback."""
    try:
        interfaces = os.listdir("/sys/class/net")
    except OSError:
        return False
    return interfaces == ["lo"]


def netns_command(argv: list[str]) -> list[str]:
    """`argv` inside a new user + network namespace with loopback up, mapped
    back to the caller's uid/gid so agents do not see root."""
    uid, gid = os.getuid(), os.getgid()
    inner = " ".join(shlex.quote(part) for part in argv)
    # A private mount namespace with an empty /run/user/<uid>: the host's
    # D-Bus session bus and keyring sockets are Unix sockets, which a network
    # namespace does not hide, and agents that read the OS keyring before
    # their file (agy, Goose, Copilot) would otherwise reach the real logins.
    runtime = f"/run/user/{uid}"
    script = (
        "ip link set lo up && "
        f"if [ -d {runtime} ]; then mount -t tmpfs -o mode=0700 tmpfs {runtime}; fi && "
        "exec unshare -U "
        f"--map-user={uid} --map-group={gid} -- {inner}"
    )
    # A PID namespace as well, so nothing the agent starts outlives the run.
    # Agents fork detached helpers (`codex app-server --managed-daemon`, a
    # D-Bus session bus, a keyring daemon) that escape the process group the
    # caller signals. Without it they reparent to the host's init and live on,
    # and every one of them holds a copy of the host mount table from the
    # moment the namespace was made: a container root filesystem mounted then
    # stays referenced, so the container's storage can no longer be destroyed.
    # With the run as PID 1 of its own namespace, the kernel kills every
    # remaining process when it exits; --kill-child forwards the death of the
    # outer `unshare` as SIGTERM, which the inner run handles to clean up.
    #
    # Slave propagation, not unshare's default private: the namespace then
    # still receives the host's unmounts, so even while a run is alive it holds
    # only the mounts the host currently has. A private copy keeps every mount
    # that existed when it was made, which pins a container stopped meanwhile.
    # The tmpfs over /run/user/<uid> stays private: slave mounts never
    # propagate back to the host.
    return [
        "unshare",
        "-rnm",
        "--propagation=slave",
        "--pid",
        "--fork",
        "--mount-proc",
        "--kill-child=SIGTERM",
        "--",
        "sh",
        "-c",
        script,
    ]


def scrubbed_env() -> dict[str, str]:
    """The caller's environment reduced to `INHERITED_ENV`."""
    return {key: os.environ[key] for key in INHERITED_ENV if key in os.environ}


def agent_version(binary: str, profile: Profile, env: dict[str, str], cwd: Path) -> str:
    try:
        completed = subprocess.run(
            [binary, *profile.version_args],
            env=env,
            cwd=cwd,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return f"unknown ({type(exc).__name__})"
    text = (completed.stdout or completed.stderr).strip().splitlines()
    first = text[0] if text else ""
    match = re.search(r"\d+\.\d+[\w.\-]*", first)
    return match.group(0) if match else first[:60] or "unknown"


def tail(text: str, limit: int = 3000) -> str:
    return text if len(text) <= limit else text[-limit:]


# The fake accounts' e-mail addresses (`make_account`). They are in a
# reserved domain and identify no one, but an address-shaped string in a
# committed record trips the repository's identifier and secret scanners, so
# stored output and the durable records name the account instead.
PROBE_EMAIL = re.compile(r"ahprobe-([a-z])@example\.invalid")


def scrub_identity(text: str) -> str:
    """Replace every fake account's e-mail address in `text` with its label."""
    return PROBE_EMAIL.sub(lambda match: f"<account {match.group(1).upper()} e-mail>", text)


def redact(text: str, registry: TokenRegistry) -> str:
    """Remove every fake secret and e-mail address from agent output before
    it is stored."""
    with registry._lock:  # noqa: SLF001 - same module
        secrets = sorted(registry._by_secret, key=len, reverse=True)  # noqa: SLF001
    for secret in secrets:
        if secret:
            text = text.replace(secret, f"<{registry.label_of_text(secret)}-secret>")
    return scrub_identity(text)


# Per-process scratch an agent creates under its home (Codex's helper-binary
# links in `.codex/tmp/arg0/<random>`); not configuration, so not recorded.
SCRATCH_PATHS = re.compile(r"^\.codex/tmp/")


def list_tree(home: Path) -> list[str]:
    files = []
    for path in sorted(home.rglob("*")):
        relative = str(path.relative_to(home))
        if path.is_file() and not SCRATCH_PATHS.match(relative):
            files.append(relative)
    return files


def run_inside(args: argparse.Namespace) -> int:
    """The measured run itself; already inside the network namespace."""
    global WRITE_MODE
    WRITE_MODE = args.write_mode
    # A terminated run (a stopped matrix) still closes its tmux session, its
    # proxy and test server: SIGTERM unwinds through the `finally` blocks.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(EXIT_HARNESS_FAILED))
    profile = PROFILES[args.agent]
    work = Path(args.work_dir)
    work.mkdir(parents=True, exist_ok=True)
    home = work / "home"
    cwd = work / "project"
    home.mkdir(exist_ok=True)
    cwd.mkdir(exist_ok=True)
    log_path = work / "probe.log"
    log_file = log_path.open("a")

    def log(line: str) -> None:
        log_file.write(line + "\n")
        log_file.flush()

    registry = TokenRegistry()
    accounts = {label: make_account(label) for label in ("A", "B")}
    for account in accounts.values():
        registry.register(account)

    binary = args.binary or shutil.which(profile.binaries[0]) or ""
    if not binary or not Path(binary).exists():
        print(json.dumps({"agent": profile.name, "unavailable": "binary not found"}))
        return EXIT_UNAVAILABLE

    env = scrubbed_env()
    env.update(
        {
            "HOME": str(home),
            "USERPROFILE": str(home),
            "TMPDIR": str(work / "tmp"),
            "TERM": env.get("TERM", "xterm-256color"),
        }
    )
    (work / "tmp").mkdir(exist_ok=True)
    ctx = RunContext(
        work=work,
        home=home,
        cwd=cwd,
        binary=binary,
        accounts=accounts,
        registry=registry,
        env=env,
        log=log,
    )
    version = agent_version(binary, profile, env, cwd)

    ca_cert, ca_key = make_ca(work)
    probe = Probe(profile, args.method, ctx, args.fault_status, args.max_faults)
    probe.next_turn_delay = args.next_turn_delay
    probe.dump_bodies = args.dump_bodies
    backends = [Backend(probe, host) for host in profile.hosts]
    for backend in backends:
        threading.Thread(target=backend.serve_forever, daemon=True).start()

    test_server = None
    if profile.test_server_type is not None:
        test_server, probe.test_server_port = start_test_server(args, profile, work)

    mitm_port = free_port()
    mitm_log = (work / "mitm.log").open("w")
    mitm_cmd = [
        find_llm_api_proxy(args.llm_api_proxy),
        "raw-tls-mitm",
        "--port",
        str(mitm_port),
        "--ca-cert",
        str(ca_cert),
        "--ca-key",
        str(ca_key),
    ]
    for backend in backends:
        host = backend.host
        url = f"http://127.0.0.1:{backend.server_address[1]}"
        mitm_cmd += ["--route", f"{host}={url},backend={url}"]
    proxy_env = scrubbed_env()
    proxy_env["AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY"] = "1"
    mitm = subprocess.Popen(mitm_cmd, stdout=mitm_log, stderr=subprocess.STDOUT, env=proxy_env)
    try:
        wait_for_port(mitm_port)
        proxy_url = f"http://127.0.0.1:{mitm_port}"
        routing_env: dict[str, str] = {}
        if profile.routing == "https-proxy":
            routing_env.update(
                {
                    "HTTPS_PROXY": proxy_url,
                    "https_proxy": proxy_url,
                    "HTTP_PROXY": proxy_url,
                    "http_proxy": proxy_url,
                    "NO_PROXY": "localhost,127.0.0.1",
                    "no_proxy": "localhost,127.0.0.1",
                }
            )
        if profile.routing_env is not None:
            routing_env.update(profile.routing_env(ctx, proxy_url))
        for name in TRUST_ENV_NAMES:
            routing_env[name] = str(ca_cert)
        env.update(routing_env)
        # Diagnosis only: a run with extra variables is not vanilla, and the
        # result says so. So is a method that configures a documented hook.
        extra_env = dict(item.split("=", 1) for item in args.extra_env or [])
        method_env_factory = profile.method_env.get(args.method)
        if method_env_factory is not None:
            extra_env.update(method_env_factory(ctx))
        if args.login_delivery == "env":
            if profile.login_env is None:
                raise RuntimeError(f"{profile.name}: no login delivery in the environment is defined")
            extra_env.update(profile.login_env(ctx, accounts["A"]))
        env.update(extra_env)

        profile.write_login(ctx, accounts["A"])
        if profile.first_run_state is not None:
            profile.first_run_state(ctx)
        settings_before = list_tree(home)

        if args.session == "interactive" and profile.interactive_command:
            command = profile.interactive_command(ctx)
        elif args.session == "app-server":
            command = [ctx.binary, "app-server"]
        elif args.session == "sdk":
            command = [ctx.binary, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]
        else:
            command = profile.command(ctx)
        probe.log(f"launch: {' '.join(shlex.quote(part) for part in command[1:])}")
        if args.session == "app-server":
            if profile.name != "codex":
                raise RuntimeError("--session app-server is Codex's")
            completed = run_codex_app_server(probe, args.timeout)
        elif args.session == "sdk":
            if profile.name != "claude":
                raise RuntimeError("--session sdk is Claude Code's")
            completed = run_claude_sdk(probe, args.timeout)
        elif args.session == "interactive":
            if profile.interactive_command is None:
                raise RuntimeError(f"{profile.name}: no interactive session defined")
            command = profile.interactive_command(ctx)
            completed = run_interactive(probe, command, args.timeout)
        else:
            probe.armed.set()
            completed = run_headless(command, env, cwd, args.timeout)
        settings_after = list_tree(home)
    finally:
        mitm.terminate()
        try:
            mitm.wait(timeout=5)
        except subprocess.TimeoutExpired:
            mitm.kill()
        for backend in backends:
            backend.shutdown()
            backend.server_close()
        if test_server is not None:
            test_server.terminate()
            try:
                test_server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                test_server.kill()

    summary = classify(probe.attempts, probe.switch_attempt)
    stdout = redact(completed.get("stdout", ""), registry)
    stderr = redact(completed.get("stderr", ""), registry)
    result = {
        "schema": "ah.credential-switch-probe.v1",
        "agent": profile.name,
        "version": version,
        "method": args.method,
        "date": _dt.date.today().isoformat(),
        "configuration": {
            "settings": (
                "vanilla (agent defaults; no AH helper, hook or wrapper)"
                if not extra_env
                else f"NOT vanilla: extra variables {sorted(extra_env)}"
            ),
            "files_before_run": settings_before,
            "files_after_run": settings_after,
            "login_files": list(profile.login_files),
            "routing": profile.routing,
            "env_added": sorted(set(routing_env) | set(extra_env) | {"HOME", "USERPROFILE", "TMPDIR", "TERM"}),
            "env_inherited": sorted(name for name in INHERITED_ENV if name in os.environ),
            "routed_hosts": list(profile.hosts),
            "command": [Path(command[0]).name, *command[1:], *probe.interactive_fallback],
            "fault_status": args.fault_status,
            "max_faults": args.max_faults,
            "session": args.session,
            "write_mode": args.write_mode,
            "login_delivery": args.login_delivery,
            "next_turn_delay": args.next_turn_delay,
            "network": "unshare -rn (loopback only)",
        },
        "switch": {"report": probe.switch_report, "error": probe.switch_error},
        "side_effects": probe.side_effects,
        "result": summary,
        "agent_exit": completed.get("returncode"),
        "timed_out": completed.get("timed_out", False),
        "answered": ANSWER_TEXT in stdout or completed.get("phase") == "done",
        "attempts": [asdict(a) for a in probe.attempts],
        "events": probe.events,
        "stdout_tail": tail(stdout),
        "stderr_tail": tail(stderr),
    }
    (work / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result))
    return EXIT_MEASURED


def start_test_server(args: argparse.Namespace, profile: Profile, work: Path) -> tuple[subprocess.Popen[bytes], int]:
    """`llm-api-proxy test-server` answering this agent's protocol from a
    scenario of identical one-line answers."""
    scenario = work / "test-server-scenario.yaml"
    answer = f"  - llmResponse:\n      - assistant:\n          - [0, '{ANSWER_TEXT}']\n"
    scenario.write_text(f"name: ahprobe_{profile.name}\ntimeline:\n" + answer * 24)
    port = free_port()
    log = (work / "test-server.log").open("w")
    env = scrubbed_env()
    env["AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY"] = "1"
    process = subprocess.Popen(
        [
            find_llm_api_proxy(args.llm_api_proxy),
            "test-server",
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--agent-type",
            str(profile.test_server_type),
            "--scenario-file",
            str(scenario),
        ],
        stdout=log,
        stderr=subprocess.STDOUT,
        env=env,
    )
    wait_for_port(port)
    return process, port


def run_headless(command: list[str], env: dict[str, str], cwd: Path, timeout: float) -> dict[str, Any]:
    try:
        completed = subprocess.run(
            command,
            env=env,
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
            start_new_session=True,
        )
        return {
            "returncode": completed.returncode,
            "stdout": completed.stdout,
            "stderr": completed.stderr,
        }
    except subprocess.TimeoutExpired as exc:
        out = exc.stdout.decode(errors="replace") if isinstance(exc.stdout, bytes) else exc.stdout or ""
        err = exc.stderr.decode(errors="replace") if isinstance(exc.stderr, bytes) else exc.stderr or ""
        return {"returncode": None, "stdout": out, "stderr": err, "timed_out": True}


class Tmux:
    """A private tmux server for one interactive session (its own socket
    directory, `TMUX` unset). It is never killed: closing its only session
    ends it."""

    def __init__(self, probe: Probe, log_name: str = "screens.log") -> None:
        ctx = probe.ctx
        self.probe = probe
        self.env = dict(ctx.env)
        self.env.pop("TMUX", None)
        self.env.pop("TMUX_PANE", None)
        # A short private directory: a Unix socket path is limited to about
        # 100 bytes, which a work directory deep in a scratch tree exceeds.
        self.socket_dir = Path(tempfile.mkdtemp(prefix="ahprobe-tmux-"))
        self.env["TMUX_TMPDIR"] = str(self.socket_dir)
        tmux = shutil.which("tmux", path=self.env.get("PATH"))
        if tmux is None:
            raise RuntimeError("tmux not found on PATH")
        self.tmux = tmux
        self.cwd = ctx.cwd
        self.screens = (ctx.work / log_name).open("a")
        self.last = ""

    def __call__(self, *args: str) -> str:
        completed = subprocess.run(
            [self.tmux, "-L", "ahprobe", "-f", "/dev/null", *args],
            env=self.env,
            cwd=self.cwd,
            capture_output=True,
            text=True,
            check=False,
        )
        return completed.stdout

    def start(self, command: list[str]) -> None:
        self("new-session", "-d", "-s", "main", "-x", "200", "-y", "50", "--", *command)
        self("set-option", "-t", "main", "remain-on-exit", "on")

    def screen(self) -> str:
        text = self("capture-pane", "-p", "-t", "main")
        if text != self.last:
            self.screens.write(f"--- {time.monotonic() - self.probe.started:7.2f}s\n{redact(text, self.probe.registry)}\n")
            self.screens.flush()
            self.last = text
        return text

    def keys(self, *keys: str) -> None:
        self("send-keys", "-t", "main", *keys)

    def type(self, text: str) -> None:
        self("send-keys", "-t", "main", "-l", text)

    def dead(self) -> bool:
        return self("display-message", "-p", "-t", "main", "#{pane_dead}").strip() == "1"

    def exit_status(self) -> str:
        return self("display-message", "-p", "-t", "main", "#{pane_dead_status}").strip()

    def wait_for(self, pattern: str, timeout: float = 30.0) -> str:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            screen = self.screen()
            if re.search(pattern, screen, re.M):
                return screen
            if self.dead():
                raise RuntimeError(f"the program exited ({self.exit_status()}) before /{pattern}/")
            time.sleep(0.3)
        raise RuntimeError(f"/{pattern}/ did not appear within {timeout}s")

    def wait_dead(self, timeout: float = 60.0) -> str:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.screen()
            if self.dead():
                return self.exit_status()
            time.sleep(0.3)
        return "running"

    def close(self) -> None:
        self("kill-session", "-t", "main")
        shutil.rmtree(self.socket_dir, ignore_errors=True)


PROMPT_ONE = "Say hi."
PROMPT_TWO = "Say hi again."


def answered_after_switch(probe: Probe) -> bool:
    with probe.lock:
        return any(
            a.kind == "inference" and a.status == 200 and probe.switch_attempt is not None and a.index >= probe.switch_attempt
            for a in probe.attempts
        )


def inference_after(probe: Probe, index: int) -> bool:
    with probe.lock:
        return any(a.kind == "inference" and a.index > index and a.status == 200 for a in probe.attempts)


def run_interactive(probe: Probe, command: list[str], timeout: float) -> dict[str, Any]:
    """Drive the agent's TUI: answer its first-run dialogs as a user would,
    send one prompt, and, for a next-turn measurement (`--fault-status 0`),
    a second prompt once the first turn was answered."""
    profile = probe.profile
    tmux = Tmux(probe)
    probe.tmux = tmux
    tmux.start(command)
    deadline = time.monotonic() + timeout
    phase = "starting"
    second_sent_at: int | None = None
    answered_dialogs: dict[str, int] = {}
    fallback_used = False
    try:
        while time.monotonic() < deadline:
            time.sleep(0.5)
            if tmux.dead():
                if phase == "starting" and profile.interactive_fallback_args and not fallback_used:
                    # The TUI refused to start as packaged (Codex 0.157+ built by
                    # Nix has no background-server package and says to rerun
                    # with `--no-daemon`): start it again the way its error says.
                    fallback_used = True
                    probe.interactive_fallback = list(profile.interactive_fallback_args)
                    probe.log(f"the TUI exited at start; restarting with {profile.interactive_fallback_args}")
                    tmux.close()
                    tmux = Tmux(probe)
                    probe.tmux = tmux
                    tmux.start([*command, *profile.interactive_fallback_args])
                    continue
                probe.log("the agent's TUI exited")
                break
            if probe.ui_busy.is_set():
                # A switch method is driving the UI.
                continue
            screen = tmux.screen()
            dialog = next(
                (
                    (pattern, keys)
                    for pattern, keys in profile.dialogs
                    if re.search(pattern, screen, re.M) and answered_dialogs.get(pattern, 0) < 8
                ),
                None,
            )
            if dialog is not None:
                pattern, keys = dialog
                answered_dialogs[pattern] = answered_dialogs.get(pattern, 0) + 1
                probe.log(f"dialog /{pattern}/ -> {keys}")
                for key in keys:
                    tmux.keys(key)
                    time.sleep(0.3)
                time.sleep(1.0)
                continue
            if phase == "starting" and profile.ready_pattern and re.search(profile.ready_pattern, screen, re.M):
                # A TUI may draw its prompt before it accepts input: wait,
                # type, and type again if the prompt never reached the agent.
                time.sleep(2.0)
                probe.armed.set()
                for attempt_number in range(1, 4):
                    probe.log(f"prompt 1 (try {attempt_number})")
                    with probe.lock:
                        before = len(probe.attempts)
                    tmux.type(PROMPT_ONE)
                    time.sleep(0.3)
                    tmux.keys("Enter")
                    started = time.monotonic()
                    # Codex spends ~7 s on its WebSocket before HTTP.
                    while time.monotonic() - started < 20.0:
                        with probe.lock:
                            asked = probe.switch_attempt is not None or any(
                                a.kind in ("inference", "side") for a in probe.attempts[before:]
                            )
                        if asked:
                            break
                        time.sleep(0.3)
                    if asked:
                        break
                phase = "turn-one"
                continue
            if phase == "turn-one" and answered_after_switch(probe):
                if probe.fault_status != 0:
                    phase = "done"
                    time.sleep(2.0)
                    break
                time.sleep(probe.next_turn_delay)
                with probe.lock:
                    second_sent_at = len(probe.attempts)
                probe.log("prompt 2")
                tmux.type(PROMPT_TWO)
                time.sleep(0.3)
                tmux.keys("Enter")
                phase = "turn-two"
                continue
            if phase == "turn-two" and second_sent_at is not None and inference_after(probe, second_sent_at):
                time.sleep(2.0)
                phase = "done"
                break
        final = tmux.screen()
    finally:
        tmux.close()
    return {
        "returncode": None,
        "stdout": final,
        "stderr": "",
        "timed_out": phase != "done",
        "phase": phase,
    }


def run(args: argparse.Namespace) -> int:
    """Run one measurement, entering the network namespace first."""
    if args.agent not in PROFILES:
        raise SystemExit(f"unknown agent {args.agent}; known: {', '.join(sorted(PROFILES))}")
    profile = PROFILES[args.agent]
    if args.fault_status is None:
        args.fault_status = profile.retryable_status
    if args.method != "native-file" and args.method not in profile.methods:
        reason = profile.unavailable_methods.get(args.method, "not implemented by the probe")
        print(json.dumps({"agent": args.agent, "method": args.method, "unavailable": reason}))
        return EXIT_UNAVAILABLE
    if args.inside_netns:
        return run_inside(args)
    work = Path(args.work_dir) if args.work_dir else Path(tempfile.mkdtemp(prefix=f"ahprobe-{args.agent}-"))
    args.work_dir = str(work)
    argv = [sys.executable, str(SCRIPT), "run", args.agent, "--inside-netns", "--work-dir", str(work)]
    argv += ["--method", args.method, "--fault-status", str(args.fault_status)]
    argv += ["--max-faults", str(args.max_faults), "--timeout", str(args.timeout)]
    argv += ["--session", args.session, "--write-mode", args.write_mode]
    argv += ["--next-turn-delay", str(args.next_turn_delay)]
    argv += ["--login-delivery", args.login_delivery]
    if args.binary:
        argv += ["--binary", str(Path(args.binary).resolve())]
    for item in args.extra_env or []:
        argv += ["--extra-env", item]
    if args.dump_bodies:
        argv.append("--dump-bodies")
    argv += ["--llm-api-proxy", find_llm_api_proxy(args.llm_api_proxy)]
    if args.inherit_netns:
        if not in_network_namespace():
            raise SystemExit("--inherit-netns given but this process has non-loopback interfaces")
        command = argv
    else:
        command = netns_command(argv)
    # Its own process group, so a terminated probe (a stopped matrix) passes
    # SIGTERM on to the run inside the namespace, which then cleans up.
    process = subprocess.Popen(
        command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True
    )

    def forward(*_: object) -> None:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        finally:
            sys.exit(EXIT_HARNESS_FAILED)

    signal.signal(signal.SIGTERM, forward)
    try:
        stdout, stderr = process.communicate(timeout=args.timeout + 120)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGTERM)
        stdout, stderr = process.communicate()
    completed = subprocess.CompletedProcess(command, process.returncode, stdout, stderr)
    sys.stderr.write(completed.stderr[-4000:])
    line = completed.stdout.strip().splitlines()[-1] if completed.stdout.strip() else ""
    if not line:
        print(json.dumps({"agent": args.agent, "error": "no result", "work_dir": str(work)}))
        return EXIT_HARNESS_FAILED
    result = json.loads(line)
    result["work_dir"] = str(work)
    print(json.dumps(result, indent=None if args.compact else 2))
    return completed.returncode




# --------------------------------------------------------------------------
# Matrix: every pinned version of every agent
# --------------------------------------------------------------------------

# Agent -> (slug in nix/agent-versions.nix, passthru attribute of
# `.#agentVersionMatrix`, executable name).
NIX_AGENTS: dict[str, tuple[str, str, str]] = {
    "claude": ("claude-code", "claudeCodeVersions", "claude"),
    "codex": ("codex", "codexVersions", "codex"),
    "grok": ("grok", "grokVersions", "grok"),
    "agy": ("agy", "agyVersions", "agy"),
    "opencode": ("opencode", "opencodeVersions", "opencode"),
    "amp": ("amp", "ampVersions", "amp"),
    "cursor": ("cursor", "cursorVersions", "cursor-agent"),
    "gemini": ("gemini", "geminiVersions", "gemini"),
    "goose": ("goose", "gooseVersions", "goose"),
}

AGENT_VERSIONS_NIX = REPO_ROOT / "nix" / "agent-versions.nix"
RESULTS_DIR = REPO_ROOT / "agent-credential-switching"
# What every pinned version is measured with: the agent's retryable
# non-credential error (the protocol's), 401 for comparison, and, where the
# probe drives the agent's TUI, the next turn after a switch with no fault.
REQUIRED_FAULTS = ("retryable", "401", "next-turn")


def required_faults(profile: Profile) -> tuple[str, ...]:
    return tuple(
        fault for fault in REQUIRED_FAULTS if fault != "next-turn" or profile.interactive_command is not None
    )


def pinned_versions(slug: str, text: str | None = None) -> list[str]:
    """The in-window versions of `slug` in `nix/agent-versions.nix`, in the
    file's (chronological) order."""
    if text is None:
        text = AGENT_VERSIONS_NIX.read_text()
    match = re.search(rf"^  {re.escape(slug)} = \[(.*?)\];", text, re.S | re.M)
    if not match:
        return []
    return re.findall(r'"([^"]+)"', match.group(1))


def default_version(slug: str, text: str | None = None) -> str | None:
    if text is None:
        text = AGENT_VERSIONS_NIX.read_text()
    match = re.search(rf'^  {re.escape(slug)}-default = "([^"]+)";', text, re.M)
    return match.group(1) if match else None


def realize_versions(agent: str, versions: list[str]) -> dict[str, str]:
    """Version -> executable path, building `.#agentVersionMatrix`'s
    per-version packages (substituted from the cache when available)."""
    _, attr, exe = NIX_AGENTS[agent]
    paths: dict[str, str] = {}
    installables = [f'{REPO_ROOT}#agentVersionMatrix.passthru.{attr}."{version}"' for version in versions]
    if installables:
        # One evaluation for every version; `--json` lists the outputs in the
        # order of the installables.
        completed = subprocess.run(
            ["nix", "build", "--no-link", "--json", *installables],
            capture_output=True,
            text=True,
            check=False,
        )
        if completed.returncode == 0:
            try:
                built = json.loads(completed.stdout)
            except ValueError:
                built = []
            for version, entry in zip(versions, built):
                binary = Path(entry.get("outputs", {}).get("out", "")) / "bin" / exe
                if binary.exists():
                    paths[version] = str(binary)
    for version in [v for v in versions if v not in paths]:
        installable = f'{REPO_ROOT}#agentVersionMatrix.passthru.{attr}."{version}"'
        completed = subprocess.run(
            ["nix", "build", "--no-link", "--print-out-paths", installable],
            capture_output=True,
            text=True,
            check=False,
        )
        out = completed.stdout.strip().splitlines()
        if completed.returncode == 0 and out:
            binary = Path(out[-1]) / "bin" / exe
            if binary.exists():
                paths[version] = str(binary)
                continue
        sys.stderr.write(f"{agent} {version}: not realizable here: {completed.stderr.strip()[-300:]}\n")
    return paths


def session_for(profile: Profile, method: str, fault: str) -> str:
    """The session a measurement runs in: the agent's embedding interface
    for `programmatic`, its TUI for a UI login or a next turn, else the
    headless one-shot command."""
    if method == "programmatic" and profile.programmatic_session != "headless":
        return profile.programmatic_session
    if method == "ui-login" or fault == "next-turn":
        return "interactive"
    return "headless"


def fault_for(profile: Profile, fault: str) -> int:
    if fault == "retryable":
        return profile.retryable_status
    if fault == "next-turn":
        return 0
    return int(fault)


def compact_record(result: dict[str, Any], fault: str) -> dict[str, Any]:
    """The durable record of one measurement (`agent-credential-switching/`)."""
    configuration = result.get("configuration", {})
    summary = result.get("result", {})
    attempts = result.get("attempts", [])
    switch_at = next((a["index"] for a in attempts if a.get("note", "").startswith("held")), None)
    auth_after = sorted(
        {
            f"{a['method']} {a['host']}{a['path']} ({a['account']})"
            for a in attempts
            if a["kind"] == "auth" and switch_at is not None and a["index"] > switch_at
        }
    )
    return {
        "agent": result["agent"],
        "version": result["version"],
        "method": result["method"],
        "fault": fault,
        "fault_status": configuration.get("fault_status"),
        "date": result["date"],
        "outcome": summary.get("outcome"),
        "switched_after_retries": summary.get("switched_after_retries"),
        "retry_accounts": summary.get("retry_accounts"),
        "headers_changed_on_switch": summary.get("headers_changed_on_switch", []),
        "non_model_requests_with_b": summary.get("non_model_requests_with_b", []),
        "auth_requests_after_switch": auth_after,
        # Both may quote the agent's screen, which shows the logged-in
        # account's e-mail address.
        "switch_error": scrub_identity(result.get("switch", {}).get("error", "")),
        "switch_report": scrub_identity(result.get("switch", {}).get("report", "")),
        "side_effects": result.get("side_effects", []),
        "agent_exit": result.get("agent_exit"),
        "timed_out": result.get("timed_out"),
        "turn_completed": result.get("answered"),
        "configuration": {
            "settings": configuration.get("settings"),
            "routing": configuration.get("routing"),
            "env_added": configuration.get("env_added"),
            "files_before_run": configuration.get("files_before_run"),
            "command": configuration.get("command"),
            "network": configuration.get("network"),
            "max_faults": configuration.get("max_faults"),
        },
    }


def record_key(record: dict[str, Any]) -> tuple[str, str, str, str]:
    return (record["agent"], record["version"], record["method"], record["fault"])


def load_records(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def store_records(path: Path, records: list[dict[str, Any]]) -> None:
    """Write `records` sorted by version order of the file then method and
    fault, replacing older records with the same key."""
    merged: dict[tuple[str, str, str, str], dict[str, Any]] = {}
    for record in load_records(path) + records:
        merged[record_key(record)] = record
    path.parent.mkdir(parents=True, exist_ok=True)
    lines = [json.dumps(record, sort_keys=True) for _, record in sorted(merged.items())]
    path.write_text("\n".join(lines) + "\n")


def matrix(args: argparse.Namespace) -> int:
    agents = args.agents.split(",") if args.agents else list(NIX_AGENTS)
    methods = args.methods.split(",")
    faults = args.faults.split(",")
    results_dir = Path(args.results_dir)
    jobs: list[tuple[str, str, str, str, str]] = []
    for agent in agents:
        if agent not in NIX_AGENTS:
            raise SystemExit(f"{agent}: not a pinned agent ({', '.join(NIX_AGENTS)})")
        slug = NIX_AGENTS[agent][0]
        if args.versions == "pinned":
            versions = pinned_versions(slug)
        elif args.versions == "default":
            versions = [v for v in [default_version(slug)] if v]
        else:
            versions = args.versions.split(",")
        existing = {record_key(r) for r in load_records(results_dir / f"{agent}.jsonl")}
        profile = PROFILES[agent]
        agent_methods = [
            m for m in methods if m == "native-file" or m in profile.methods
        ]
        agent_faults = [
            f for f in faults if f != "next-turn" or profile.interactive_command or profile.programmatic_session != "headless"
        ]
        wanted = [
            (version, method, fault)
            for version in versions
            for method in agent_methods
            for fault in agent_faults
            if not (args.only_missing and (agent, version, method, fault) in existing)
            and not (method == "ui-login" and fault == "next-turn")
        ]
        needed_versions = sorted({version for version, _, _ in wanted}, key=versions.index)
        binaries = realize_versions(agent, needed_versions)
        # Binaries installed outside the pinned window (the host's own), by
        # the version they report.
        for path in args.binaries.split(",") if args.binaries else []:
            if Path(path).name in (NIX_AGENTS[agent][2], *profile.binaries, *profile.binary_aliases):
                version = agent_version(path, profile, scrubbed_env(), Path.cwd())
                binaries[version] = path
                for method in agent_methods:
                    for fault in agent_faults:
                        if method == "ui-login" and fault == "next-turn":
                            continue
                        if not (args.only_missing and (agent, version, method, fault) in existing):
                            wanted.append((version, method, fault))
        for version, method, fault in wanted:
            if version in binaries:
                jobs.append((agent, version, method, fault, binaries[version]))
            else:
                print(f"skip {agent} {version}: not realizable on this host", file=sys.stderr)

    def one(job: tuple[str, str, str, str, str]) -> dict[str, Any] | None:
        agent, version, method, fault, binary = job
        profile = PROFILES[agent]
        work = Path(tempfile.mkdtemp(prefix=f"ahprobe-{agent}-{version}-", dir=args.work_root))
        argv = [
            sys.executable,
            str(SCRIPT),
            "run",
            agent,
            "--binary",
            binary,
            "--method",
            method,
            "--fault-status",
            str(fault_for(profile, fault)),
            "--timeout",
            str(args.timeout),
            "--work-dir",
            str(work),
            "--compact",
            "--session",
            session_for(profile, method, fault),
        ]
        if args.llm_api_proxy:
            argv += ["--llm-api-proxy", args.llm_api_proxy]
        completed = subprocess.run(argv, capture_output=True, text=True, check=False)
        lines = completed.stdout.strip().splitlines()
        try:
            result = json.loads(lines[-1])
        except (IndexError, ValueError):
            print(f"{agent} {version} {method} {fault}: harness failed (see {work})", file=sys.stderr)
            return None
        if "unavailable" in result:
            print(f"{agent} {version} {method}: {result['unavailable']}", file=sys.stderr)
            return None
        if result.get("version") != version:
            print(
                f"{agent}: {binary} reports version {result.get('version')!r}, expected {version!r}",
                file=sys.stderr,
            )
            result["version"] = version
        record = compact_record(result, fault)
        print(
            f"{agent} {version} {method} {fault}: {record['outcome']}"
            f" (after {record['switched_after_retries']}) log {work}",
            file=sys.stderr,
        )
        if not args.keep_work:
            shutil.rmtree(work, ignore_errors=True)
        return record

    import concurrent.futures

    records: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for record in pool.map(one, jobs):
            if record is not None:
                records.append(record)
    by_agent: dict[str, list[dict[str, Any]]] = {}
    for record in records:
        by_agent.setdefault(record["agent"], []).append(record)
    for agent, agent_records in by_agent.items():
        store_records(results_dir / f"{agent}.jsonl", agent_records)
    print(json.dumps({"measured": len(records), "jobs": len(jobs)}))
    return 0 if len(records) == len(jobs) else EXIT_HARNESS_FAILED


# --------------------------------------------------------------------------
# Rendering: version ranges with identical behaviour
# --------------------------------------------------------------------------

OUTCOME_TEXT = {
    "switched-on-first-retry": "B on the 1st retry",
    "switched-on-later-retry": "B on retry {n}",
    "kept-old-credential": "kept A ({retries})",
    "no-retry": "no retry (turn failed)",
    "no-model-request": "no model request",
    "inconclusive": "inconclusive",
}


def cell(record: dict[str, Any]) -> str:
    """One matrix cell: the outcome, then what else the run showed."""
    outcome = record.get("outcome") or "inconclusive"
    if record.get("switch_error"):
        return f"switch failed ({record['switch_error'][:60]})"
    if record.get("fault") == "next-turn":
        text = {
            "switched-on-first-retry": "B",
            "kept-old-credential": "kept A",
            "no-retry": "no next turn",
        }.get(outcome, outcome)
    else:
        count = len(record.get("retry_accounts") or [])
        text = OUTCOME_TEXT.get(outcome, outcome).format(
            n=record.get("switched_after_retries"), retries=f"{count} {'retry' if count == 1 else 'retries'}"
        )
        if outcome in ("switched-on-first-retry", "switched-on-later-retry", "kept-old-credential") and not record.get(
            "turn_completed"
        ):
            text += ", turn failed"
    notes = []
    effects = " ".join(record.get("side_effects") or [])
    if "revocation" in effects:
        notes.append("revoked a login")
    if "refresh grant for account A" in effects:
        notes.append("refreshed A")
    if "refresh grant for account B" in effects:
        notes.append("refreshed B")
    if notes:
        text += " (" + ", ".join(notes) + ")"
    return text


def version_ranges(versions: list[str], rows: dict[str, tuple[str, ...]]) -> list[tuple[str, str, tuple[str, ...]]]:
    """Group consecutive `versions` (release order) with identical rows. A
    version without a row ends a range, so a range never spans a version
    that was not measured."""
    ranges: list[tuple[str, str, tuple[str, ...]]] = []
    open_range = False
    for version in versions:
        row = rows.get(version)
        if row is None:
            open_range = False
            continue
        if open_range and ranges[-1][2] == row:
            ranges[-1] = (ranges[-1][0], version, row)
        else:
            ranges.append((version, version, row))
        open_range = True
    return ranges


def natural_key(version: str) -> list[Any]:
    return [int(part) if part.isdigit() else part for part in re.split(r"(\d+)", version)]


def render(args: argparse.Namespace) -> int:
    results_dir = Path(args.results_dir)
    agents = args.agents.split(",") if args.agents else list(NIX_AGENTS)
    for agent in agents:
        records = load_records(results_dir / f"{agent}.jsonl")
        if not records:
            continue
        profile = PROFILES[agent]
        # Pinned and host versions in one release order (every agent's tags
        # sort naturally: semver, Amp's `0.0.<epoch>`, Cursor's dates).
        versions = sorted(
            set(pinned_versions(NIX_AGENTS[agent][0])) | {r["version"] for r in records}, key=natural_key
        )
        fault_order = ["retryable", "401", "next-turn"]

        def column_key(column: tuple[str, str]) -> tuple[int, int, str]:
            method, fault = column
            return (METHODS.index(method), fault_order.index(fault) if fault in fault_order else 9, fault)

        def title(column: tuple[str, str]) -> str:
            method, fault = column
            return f"{method}, {'next turn' if fault == 'next-turn' else fault_for(profile, fault)}"

        print(f"#### {agent}\n")
        # Native-file switching for every version, grouped into ranges; the
        # other methods only where they were measured.
        for group in ("native-file", "other"):
            subset = [r for r in records if (r["method"] == "native-file") == (group == "native-file")]
            if not subset:
                continue
            columns = sorted({(r["method"], r["fault"]) for r in subset}, key=column_key)
            rows: dict[str, tuple[str, ...]] = {}
            for version in versions:
                got = {(r["method"], r["fault"]): r for r in subset if r["version"] == version}
                if got:
                    rows[version] = tuple(cell(got[c]) if c in got else "not measured" for c in columns)
            header = ["Versions", *[title(c) for c in columns]]
            print("| " + " | ".join(header) + " |")
            print("|" + "|".join(["---"] * len(header)) + "|")
            for first, last, row in version_ranges(versions, rows):
                span = first if first == last else f"{first} – {last}"
                print("| " + " | ".join([span, *row]) + " |")
            print()
        dates = sorted({r["date"] for r in records})
        print(f"Measured {', '.join(dates)}.\n")
    return 0


def missing_records(
    results_dir: Path, agents_versions: dict[str, list[str]] | None = None
) -> dict[str, dict[str, list[str]]]:
    """Agent -> version -> required faults with no native-file record.

    Every pinned version of every agent the probe drives needs the
    measurements of `required_faults`; this is the merge gate a pinned
    version change has to pass (`check-coverage`)."""
    if agents_versions is None:
        text = AGENT_VERSIONS_NIX.read_text()
        agents_versions = {agent: pinned_versions(slug, text) for agent, (slug, _, _) in NIX_AGENTS.items()}
    missing: dict[str, dict[str, list[str]]] = {}
    for agent, versions in agents_versions.items():
        profile = PROFILES[agent]
        recorded = {record_key(r) for r in load_records(results_dir / f"{agent}.jsonl")}
        for version in versions:
            lacking = [
                fault
                for fault in required_faults(profile)
                if (agent, version, "native-file", fault) not in recorded
            ]
            if lacking:
                missing.setdefault(agent, {})[version] = lacking
    return missing


# The selected strategy per agent and version range
# (Credential-Switching.md § Selected strategy), the table the switch
# coordinator reads (`ah_credentials::switch_strategy` embeds it).
STRATEGY_FILE = RESULTS_DIR / "strategy.toml"
STRATEGY_SCHEMA = "ah-agent-credential-switching-strategy/v1"
SWITCHED_OUTCOMES = ("switched-on-first-retry", "switched-on-later-retry")


def strategy_version(version: str) -> tuple[int, ...] | None:
    """A version as the strategy table compares it: the numeric
    dot-separated components before the first `-` (a commit or build
    suffix is ignored), trailing zeros dropped so `1.19` equals `1.19.0`.
    `None` when it is not numeric. The same rule as
    `ah_credentials::switch_strategy::AgentVersion`."""
    core = version.strip().removeprefix("v").split("-", 1)[0]
    if not core or not all(part.isdigit() for part in core.split(".")):
        return None
    parts = [int(part) for part in core.split(".")]
    while len(parts) > 1 and parts[-1] == 0:
        parts.pop()
    return tuple(parts)


def load_strategy(path: Path) -> list[dict[str, Any]]:
    """The rows of the strategy table at `path`; raises `ValueError` for
    another schema."""
    import tomllib

    data = tomllib.loads(path.read_text())
    if data.get("schema") != STRATEGY_SCHEMA:
        raise ValueError(f"{path}: schema {data.get('schema')!r}, expected {STRATEGY_SCHEMA}")
    return list(data.get("row", []))


def strategy_rows_for(rows: list[dict[str, Any]], agent: str, version: str) -> list[dict[str, Any]]:
    """The rows of `agent` whose inclusive range covers `version`."""
    key = strategy_version(version)
    if key is None:
        return []
    covering = []
    for row in rows:
        if row.get("agent") != agent:
            continue
        first, last = strategy_version(str(row.get("first", ""))), strategy_version(str(row.get("last", "")))
        if first is not None and last is not None and first <= key <= last:
            covering.append(row)
    return covering


def _switched_safely(record: dict[str, Any] | None) -> bool:
    """The run showed the new account on a retry (or the next turn) without a
    refresh grant for the old account or a revocation (decision rules 1-3)."""
    if record is None or record.get("outcome") not in SWITCHED_OUTCOMES:
        return False
    effects = [str(effect) for effect in record.get("side_effects") or []]
    return not any("revocation" in effect or effect == "refresh grant for account A" for effect in effects)


def derived_strategy(records: dict[str, dict[str, Any]]) -> tuple[str | None, str | None]:
    """The (pending turn, next turn) methods the decision rules of
    Credential-Switching.md derive from one version's native-file records,
    keyed by fault. `None` where a record the rule needs is missing."""
    retryable, credential, next_turn = records.get("retryable"), records.get("401"), records.get("next-turn")
    if _switched_safely(retryable):
        pending = "M1"
    elif _switched_safely(credential):
        pending = "M1'"
    elif _switched_safely(next_turn):
        pending = "M2"
    elif retryable is None or credential is None:
        return None, None
    else:
        pending = "M6"
    if next_turn is None:
        return pending, None
    adopted = _switched_safely(next_turn)
    following = {
        "M1": "M1" if adopted else "M6",
        "M1'": "M2" if adopted else "M1'",
        "M2": "M2",
        "M6": "M6",
    }[pending]
    return pending, following


def strategy_problems(
    results_dir: Path,
    strategy_path: Path,
    agents_versions: dict[str, list[str]] | None = None,
) -> list[str]:
    """What keeps the strategy table from matching the measurements: a
    pinned or recorded version no row (or more than one) covers, a row whose
    methods differ from what the decision rules derive from a covered
    version's records, a row of an agent the probe does not measure."""
    if agents_versions is None:
        text = AGENT_VERSIONS_NIX.read_text()
        agents_versions = {agent: pinned_versions(slug, text) for agent, (slug, _, _) in NIX_AGENTS.items()}
    try:
        rows = load_strategy(strategy_path)
    except (OSError, ValueError) as error:
        return [f"strategy table: {error}"]
    problems = [
        f"strategy table: row of unknown agent {row.get('agent')!r}" for row in rows if row.get("agent") not in NIX_AGENTS
    ]
    for agent, pinned in agents_versions.items():
        by_version: dict[str, dict[str, dict[str, Any]]] = {}
        for record in load_records(results_dir / f"{agent}.jsonl"):
            if record.get("method") == "native-file":
                by_version.setdefault(record["version"], {})[record["fault"]] = record
        for version in sorted(set(pinned) | set(by_version), key=natural_key):
            covering = strategy_rows_for(rows, agent, version)
            if not covering:
                problems.append(f"{agent} {version}: no row of {strategy_path.name} covers this version")
                continue
            if len(covering) > 1:
                problems.append(f"{agent} {version}: more than one row of {strategy_path.name} covers it")
                continue
            row = covering[0]
            pending, following = derived_strategy(by_version.get(version, {}))
            if pending is not None and pending != row.get("pending_turn"):
                problems.append(
                    f"{agent} {version}: the records select {pending} for the pending turn, "
                    f"the row {row.get('first')}..{row.get('last')} says {row.get('pending_turn')}"
                )
            if following is not None and following != row.get("next_turn"):
                problems.append(
                    f"{agent} {version}: the records select {following} for the next turn, "
                    f"the row {row.get('first')}..{row.get('last')} says {row.get('next_turn')}"
                )
            # The status M1 answers with is the one the agent was measured
            # retrying: a row may not name another.
            measured_status = (by_version.get(version, {}).get("retryable") or {}).get("fault_status")
            if measured_status and measured_status != row.get("retryable_status"):
                problems.append(
                    f"{agent} {version}: the records were faulted with retryable status {measured_status}, "
                    f"the row {row.get('first')}..{row.get('last')} says {row.get('retryable_status')}"
                )
            # The status M1' answers with (decision Q1) is the credential
            # error the agent was measured re-reading its login on, and only
            # a row that selects M1' may name one.
            selects_m1_prime = "M1'" in (row.get("pending_turn"), row.get("next_turn"))
            credential_status = row.get("credential_status")
            measured_credential = (by_version.get(version, {}).get("401") or {}).get("fault_status")
            if selects_m1_prime and credential_status is None:
                problems.append(
                    f"{agent} {version}: the row {row.get('first')}..{row.get('last')} selects M1' "
                    "but names no credential_status"
                )
            elif not selects_m1_prime and credential_status is not None:
                problems.append(
                    f"{agent} {version}: the row {row.get('first')}..{row.get('last')} names "
                    f"credential_status {credential_status} without selecting M1'"
                )
            elif selects_m1_prime and measured_credential and measured_credential != credential_status:
                problems.append(
                    f"{agent} {version}: the records were faulted with credential status {measured_credential}, "
                    f"the row {row.get('first')}..{row.get('last')} says {credential_status}"
                )
    return problems


def check_coverage(args: argparse.Namespace) -> int:
    missing = missing_records(Path(args.results_dir))
    problems = strategy_problems(Path(args.results_dir), Path(args.strategy))
    if not missing and not problems:
        print("ok")
        return 0
    for agent, versions in missing.items():
        for version, faults in versions.items():
            print(f"{agent} {version}: no credential-switch measurement for {', '.join(faults)}")
        print(
            f"  remedy: just probe-agent-credential-switch-versions {agent} {','.join(versions)}"
            " (then commit agent-credential-switching/ and update the agent's spec section)"
        )
    for problem in problems:
        print(problem)
    if problems:
        print(
            "  remedy: measure the version (just probe-agent-credential-switch-versions <agent> <versions>),"
            " then extend or add the agent's row in agent-credential-switching/strategy.toml to the"
            " selection the decision rules give, and update the agent's spec section and"
            " Credential-Switching.md § Selected strategy"
        )
    return 1


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)

    run_parser = sub.add_parser("run", help="Measure one agent, version and method.")
    run_parser.add_argument("agent")
    run_parser.add_argument("--method", choices=METHODS, default="native-file")
    run_parser.add_argument("--binary", help="Agent binary (default: first on PATH).")
    run_parser.add_argument(
        "--fault-status",
        type=int,
        default=None,
        help="Status of the injected error (default: the agent's retryable status; 0 = none, next turn).",
    )
    run_parser.add_argument("--max-faults", type=int, default=DEFAULT_MAX_FAULTS)
    run_parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT)
    run_parser.add_argument("--work-dir")
    run_parser.add_argument("--llm-api-proxy")
    run_parser.add_argument("--compact", action="store_true")
    run_parser.add_argument(
        "--next-turn-delay",
        type=float,
        default=2.0,
        help="Seconds between the first turn's answer and the second prompt (interactive).",
    )
    run_parser.add_argument(
        "--write-mode",
        choices=("rename", "in-place"),
        default="rename",
        help="Rewrite the login file by rename (new inode) or in place (same inode).",
    )
    run_parser.add_argument(
        "--session",
        choices=("headless", "interactive", "app-server", "sdk"),
        default="headless",
        help="Headless one-shot run, or the agent's TUI driven through a private tmux server.",
    )
    run_parser.add_argument(
        "--login-delivery",
        choices=("file", "env"),
        default="file",
        help=(
            "Diagnosis: `env` also hands the account-A login in the agent's environment "
            "(OpenCode's OPENCODE_AUTH_CONTENT, as a remote-mode launch does); "
            "the result is marked not vanilla."
        ),
    )
    run_parser.add_argument(
        "--extra-env",
        action="append",
        metavar="NAME=VALUE",
        help="Diagnosis only: add a variable (the result is marked not vanilla).",
    )
    run_parser.add_argument(
        "--dump-bodies",
        action="store_true",
        help="Diagnosis: keep each model request body (fake secrets redacted) in the work directory.",
    )
    run_parser.add_argument("--inherit-netns", action="store_true", help=argparse.SUPPRESS)
    run_parser.add_argument("--inside-netns", action="store_true", help=argparse.SUPPRESS)

    matrix_parser = sub.add_parser("matrix", help="Measure every pinned version and store the records.")
    matrix_parser.add_argument("--agents", help="Comma-separated agents (default: every pinned agent).")
    matrix_parser.add_argument(
        "--versions",
        default="pinned",
        help="`pinned` (the rolling window), `default`, or a comma-separated list.",
    )
    matrix_parser.add_argument("--methods", default="native-file")
    matrix_parser.add_argument(
        "--faults",
        default=",".join(REQUIRED_FAULTS),
        help="`retryable` (the agent's retryable status), `next-turn`, or HTTP statuses.",
    )
    matrix_parser.add_argument("--only-missing", action="store_true")
    matrix_parser.add_argument(
        "--binaries",
        help="Comma-separated extra agent executables (outside the pinned window) to measure too.",
    )
    matrix_parser.add_argument("--jobs", type=int, default=4)
    matrix_parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT)
    matrix_parser.add_argument("--results-dir", default=str(RESULTS_DIR))
    matrix_parser.add_argument("--work-root", default=None)
    matrix_parser.add_argument("--keep-work", action="store_true")
    matrix_parser.add_argument("--llm-api-proxy")

    render_parser = sub.add_parser("render", help="Print the stored records as per-version-range tables.")
    render_parser.add_argument("--agents")
    render_parser.add_argument("--results-dir", default=str(RESULTS_DIR))

    coverage_parser = sub.add_parser(
        "check-coverage",
        help="Fail when a pinned agent version has no credential-switch measurement.",
    )
    coverage_parser.add_argument("--results-dir", default=str(RESULTS_DIR))
    coverage_parser.add_argument("--strategy", default=str(STRATEGY_FILE))

    sub.add_parser("list", help="List agents and the switch methods the probe implements.")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.command == "run":
        return run(args)
    if args.command == "matrix":
        return matrix(args)
    if args.command == "render":
        return render(args)
    if args.command == "check-coverage":
        return check_coverage(args)
    if args.command == "list":
        for name, profile in sorted(PROFILES.items()):
            methods = ["native-file", *profile.methods]
            sessions = ["headless"]
            if profile.interactive_command is not None:
                sessions.append("interactive")
            if profile.programmatic_session != "headless":
                sessions.append(profile.programmatic_session)
            print(f"{name}: methods {', '.join(methods)}; sessions {', '.join(sessions)}")
            for method, reason in sorted(profile.unavailable_methods.items()):
                print(f"  {method}: not available ({reason})")
        return 0
    return 2


if __name__ == "__main__":
    sys.exit(main())
