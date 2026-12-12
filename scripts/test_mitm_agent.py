#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Manual MITM smoke-test harness for third-party coding agents.

This intentionally runs real agents only when invoked directly by a developer.
It never installs a global CA. Trust is injected into the child process with
runtime-specific environment variables where supported.
"""

from __future__ import annotations

import argparse
import json
import os
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, Sequence
from urllib.parse import urlparse

from mitmproxy_local_capture import (
    LocalCaptureConfig,
    MitmproxyLocalCaptureError,
    run_with_mitmproxy_local_capture,
)


SUPPORTED_MODES = {"ah", "mitmproxy-local", "mitmproxy-connect"}
PROMPT = "Say hi."
LOCAL_HOST = "127.0.0.1"


@dataclass(frozen=True)
class AgentSpec:
    name: str
    binaries: tuple[str, ...]
    ah_command: str
    default_host: str
    ca_support: str
    ca_envs: tuple[str, ...]
    redirector: str
    preserve_home_by_default: bool = False


@dataclass(frozen=True)
class CaptureStats:
    capture_events: int
    capture_bytes: int
    plaintext_files: int
    plaintext_bytes: int
    mitmproxy_flows: int
    mitmproxy_plaintext_bytes: int

    @property
    def captured_plaintext(self) -> bool:
        return (
            self.capture_events > 0
            or self.plaintext_files > 0
            or self.mitmproxy_flows > 0
        )


AGENTS: dict[str, AgentSpec] = {
    "claude": AgentSpec(
        name="claude",
        binaries=("claude",),
        ah_command="claude",
        default_host="api.anthropic.com",
        ca_support="Node runtime; NODE_EXTRA_CA_CERTS is expected to work.",
        ca_envs=("node",),
        redirector="native",
    ),
    "codex": AgentSpec(
        name="codex",
        binaries=("codex",),
        ah_command="codex",
        default_host="chatgpt.com",
        ca_support="Codex Rust runtime; CODEX_CA_CERTIFICATE is expected to work on current releases.",
        ca_envs=("node", "curl", "codex"),
        redirector="native",
    ),
    "opencode": AgentSpec(
        name="opencode",
        binaries=("opencode", "opencode-local"),
        ah_command="opencode",
        default_host="opencode.ai",
        ca_support="Best effort; set AH_MITM_HOST/ROUTE to the provider actually configured for OpenCode.",
        ca_envs=("node", "curl"),
        redirector="native",
    ),
    "cursor": AgentSpec(
        name="cursor",
        binaries=("cursor-agent",),
        ah_command="cursor",
        default_host="api2.cursor.sh",
        ca_support="Best effort; Cursor CLI CA injection support is not guaranteed.",
        ca_envs=("node", "curl"),
        redirector="native",
    ),
    "gemini": AgentSpec(
        name="gemini",
        binaries=("gemini",),
        ah_command="gemini",
        default_host="cloudcode-pa.googleapis.com",
        ca_support="Best effort; Gemini CLI endpoint and CA behavior depend on auth mode.",
        ca_envs=("node",),
        redirector="node",
    ),
    "grok": AgentSpec(
        name="grok",
        binaries=("grok",),
        ah_command="grok",
        default_host="cli-chat-proxy.grok.com",
        ca_support="Grok Build Rust runtime; native connect redirect plus SSL_CERT_FILE/CURL_CA_BUNDLE are expected. Do not use the Node shim.",
        ca_envs=("curl",),
        redirector="native",
    ),
    "agy": AgentSpec(
        name="agy",
        binaries=("agy",),
        ah_command="agy",
        default_host="antigravity.googleapis.com",
        ca_support="AntiGravity Rust runtime; SSL_CERT_FILE/CURL_CA_BUNDLE are expected.",
        ca_envs=("curl",),
        redirector="native",
    ),
    "minimax-code": AgentSpec(
        name="minimax-code",
        binaries=("mcode",),
        ah_command="minimax-code",
        # A Token Plan key's inference host (global; China is
        # api.minimaxi.com). specs/3rd-Party-Agents/MiniMax-Code.md § Hosts.
        default_host="api.minimax.io",
        ca_support="Node runtime; NODE_EXTRA_CA_CERTS (or SSL_CERT_FILE) is measured to work.",
        ca_envs=("node",),
        redirector="native",
    ),
}

AGENT_SPECS = AGENTS


class HarnessError(RuntimeError):
    """Raised for actionable harness configuration failures."""


def env_first(*names: str) -> str | None:
    for name in names:
        value = os.environ.get(name)
        if value:
            return value
    return None


def macos_keychain_secret(service: str, account: str | None = None) -> str | None:
    if sys.platform != "darwin":
        return None
    command = [
        "/usr/bin/security",
        "find-generic-password",
    ]
    if account:
        command.extend(["-a", account])
    command.extend(
        [
            "-s",
            service,
            "-w",
        ]
    )
    try:
        result = subprocess.run(
            command,
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if result.returncode != 0:
        return None
    secret = result.stdout.strip()
    return secret or None


def project_claude_keychain_credentials(env: dict[str, str], outdir: Path) -> None:
    secret = macos_keychain_secret("Claude Code-credentials")
    if not secret:
        return
    try:
        payload = json.loads(secret)
    except json.JSONDecodeError:
        return
    if not isinstance(payload, dict) or not isinstance(payload.get("claudeAiOauth"), dict):
        return
    credentials_path = outdir / "claude-code-credentials.json"
    credentials_path.write_text(secret)
    credentials_path.chmod(0o600)
    env["AH_CLAUDE_CREDENTIALS_JSON_FILE"] = str(credentials_path)


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def target_dir() -> Path:
    override = os.environ.get("CARGO_TARGET_DIR")
    return Path(override) if override else (repo_root() / "target")


def timestamp() -> str:
    return time.strftime("%Y-%m-%dT%H_%M_%S")


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run a tiny real-agent prompt through a manual MITM capture mode."
    )
    parser.add_argument("agent", choices=sorted(AGENTS), help="Agent to launch.")
    parser.add_argument(
        "mode",
        nargs="?",
        default="ah",
        choices=sorted(SUPPORTED_MODES),
        help="Capture mode. Default: ah.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print the command and routing plan without launching the agent.",
    )
    return parser.parse_args()


def which_agent(spec: AgentSpec) -> str:
    override = env_first("AH_MITM_AGENT_BIN")
    if override:
        return override
    for binary in spec.binaries:
        resolved = shutil.which(binary)
        if resolved:
            return resolved
    raise HarnessError(
        f"{spec.name} binary not found in PATH. Tried: {', '.join(spec.binaries)}"
    )


def which_ah() -> str:
    override = env_first("AH_MITM_AH_BIN", "AH_BIN")
    if override:
        return override

    target = target_dir()
    found = find_file(
        [
            target / "debug" / "ah",
            target / "release" / "ah",
        ]
    )
    if found:
        return str(found)

    resolved = shutil.which("ah")
    if resolved:
        return resolved

    raise HarnessError("ah binary not found. Build it with: cargo build -p ah")


def model_env_var(spec: AgentSpec) -> str:
    """The per-agent model override variable, e.g. ``MINIMAX_CODE_MODEL``.

    Agent names may contain ``-``, which is not valid in an environment
    variable name, so it maps to ``_``.
    """
    return f"{spec.name.upper().replace('-', '_')}_MODEL"


def ah_agent_command(spec: AgentSpec, prompt: str) -> list[str]:
    command = [
        which_ah(),
        spec.ah_command,
        "--non-interactive",
        "--no-record",
        "--no-viewer",
        "--no-sandbox",
        "--working-copy",
        "in-place",
        "--fs-snapshots",
        "disable",
    ]
    model = env_first(model_env_var(spec), "AH_MITM_MODEL")
    home_isolation = env_first("AH_MITM_HOME_ISOLATION")
    normalized_home_isolation = home_isolation.strip().lower() if home_isolation else ""
    host_home_isolation = normalized_home_isolation in {
        "host",
        "none",
        "false",
        "0",
        "off",
        "disabled",
    }
    if spec.name == "cursor" and host_home_isolation and model is None:
        model = "auto"
    if model:
        command.extend(["--model", model])
    if home_isolation:
        normalized = normalized_home_isolation
        if host_home_isolation:
            command.extend(["--home-isolation", "host"])
        elif normalized in {"isolated", "true", "1", "on", "enabled"}:
            command.extend(["--home-isolation", "isolated"])
        else:
            raise HarnessError(
                "AH_MITM_HOME_ISOLATION must be one of: isolated, host"
            )
    command.append(prompt)
    preserve_home = env_first("AH_MITM_PRESERVE_HOME", "AH_MITM_USE_REAL_HOME")
    if preserve_home == "1" or (preserve_home is None and spec.preserve_home_by_default):
        home = Path.home()
        command.extend(["--", f"HOME={home}"])
        xdg_config_home = os.environ.get("XDG_CONFIG_HOME") or str(home / ".config")
        command.append(f"XDG_CONFIG_HOME={xdg_config_home}")
    return command


def smoke_process_env(outdir: Path) -> dict[str, str]:
    env = os.environ.copy()
    if env_first("AH_MITM_ISOLATE_AH_HOME") != "0":
        env["AH_HOME"] = str(outdir / "ah-home")
    enable_connect_debug(env, outdir)
    return env


def connect_debug_enabled() -> bool:
    return env_first("AH_MITM_CONNECT_DEBUG") != "0"


def enable_connect_debug(env: dict[str, str], outdir: Path) -> None:
    if not connect_debug_enabled():
        return
    env.setdefault("AH_NODE_CONNECT_REDIRECT_DEBUG", "1")
    env.setdefault(
        "AH_NODE_CONNECT_REDIRECT_LOG",
        str(outdir / "node-connect-redirect.log"),
    )
    env.setdefault("AH_CMDTRACE_CONNECT_REDIRECT_DEBUG", "1")
    env.setdefault(
        "AH_CMDTRACE_CONNECT_REDIRECT_LOG",
        str(outdir / "native-connect-redirect.log"),
    )


def agent_command(spec: AgentSpec, binary: str | None, prompt: str) -> list[str]:
    override = env_first("AH_MITM_AGENT_CMD")
    if override:
        return shlex.split(override)

    if env_first("AH_MITM_DIRECT_AGENT") != "1":
        return ah_agent_command(spec, prompt)

    if binary is None:
        binary = which_agent(spec)

    if spec.name == "claude":
        command = [binary, "--print"]
        if env_first("AH_MITM_UNRESTRICTED") == "1":
            command.append("--dangerously-skip-permissions")
        if model := env_first("CLAUDE_MODEL", "AH_MITM_MODEL"):
            command.extend(["--model", model])
        command.append(prompt)
        return command

    if spec.name == "codex":
        command = [binary, "exec", "--full-auto"]
        if model := env_first("CODEX_MODEL", "AH_MITM_MODEL"):
            command.extend(["--model", model])
        command.append(prompt)
        return command

    if spec.name == "opencode":
        command = [binary, "run", "--title", ""]
        if model := env_first("OPENCODE_MODEL", "AH_MITM_MODEL"):
            command.extend(["--model", model])
        command.extend(["--", prompt])
        return command

    if spec.name == "cursor":
        command = [binary, "--print", "--trust"]
        if model := env_first("CURSOR_MODEL", "AH_MITM_MODEL"):
            command.extend(["--model", model])
        command.append(prompt)
        return command

    if spec.name == "gemini":
        command = [binary]
        if model := env_first("GEMINI_MODEL", "AH_MITM_MODEL"):
            command.extend(["--model", model])
        command.extend(["-p", prompt])
        return command

    if spec.name == "grok":
        command = [
            binary,
            "-p",
            prompt,
            "--no-subagents",
            "--max-turns",
            env_first("GROK_MAX_TURNS", "AH_GROK_MAX_TURNS", "AH_MITM_MAX_TURNS") or "1",
            "--output-format",
            "plain",
            "--always-approve",
        ]
        if model := env_first("GROK_MODEL", "AH_MITM_MODEL"):
            command.extend(["-m", model])
        return command

    if spec.name == "minimax-code":
        # One non-interactive turn with every tool allowed (spec § CLI).
        command = [binary, "exec", "--permission", "full", "--output-format", "text"]
        if model := env_first("MINIMAX_CODE_MODEL", "AH_MITM_MODEL"):
            command.extend(["--model", model])
        command.append(prompt)
        return command

    raise HarnessError(f"unsupported agent: {spec.name}")


def out_dir(agent: str, mode: str) -> Path:
    base = Path(env_first("AH_MITM_OUT_BASE") or repo_root() / ".mitmproxy" / "agent-smoke")
    return base / agent / f"{timestamp()}-{mode}"


def parse_route(spec: AgentSpec) -> tuple[str, str]:
    route = env_first("ROUTE", "AH_MITM_ROUTE")
    host = env_first("AH_MITM_HOST", "MITM_HOST")
    if route:
        route_host, sep, upstream = route.partition("=")
        if not sep or not route_host or not upstream:
            raise HarnessError(
                f"invalid ROUTE={route!r}; expected host=https://upstream"
            )
        return route_host, route

    route_host = host or spec.default_host
    upstream = env_first("AH_MITM_UPSTREAM") or f"https://{route_host}"
    return route_host, f"{route_host}={upstream}"


def resolve_origins(route_host: str) -> list[str]:
    explicit = env_first("ORIGIN", "AH_MITM_ORIGIN")
    if explicit:
        origins = [origin.strip() for origin in explicit.split(",") if origin.strip()]
        if not origins:
            raise HarnessError(
                "invalid empty ORIGIN/AH_MITM_ORIGIN; expected host:port"
            )
        return origins

    port = int(env_first("AH_MITM_ORIGIN_PORT") or "443")
    infos = socket.getaddrinfo(route_host, port, type=socket.SOCK_STREAM)
    ipv4 = [info for info in infos if info[0] == socket.AF_INET]
    ordered = ipv4 + [info for info in infos if info[0] != socket.AF_INET]
    origins: list[str] = []
    seen: set[str] = set()
    for info in ordered:
        selected = info[4]
        origin = f"{selected[0]}:{selected[1]}"
        if ":" in selected[0] and not selected[0].startswith("["):
            origin = f"[{selected[0]}]:{selected[1]}"
        if origin not in seen:
            seen.add(origin)
            origins.append(origin)
    if not origins:
        raise HarnessError(f"no socket addresses resolved for {route_host}")
    return origins


def find_file(candidates: Iterable[Path]) -> Path | None:
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return None


def find_llm_api_proxy() -> str:
    override = env_first("LLM_API_PROXY", "AH_LLM_API_PROXY_BIN")
    if override:
        return override
    target = target_dir()
    found = find_file(
        [
            target / "debug" / "llm-api-proxy",
            target / "release" / "llm-api-proxy",
        ]
    )
    if found:
        return str(found)
    resolved = shutil.which("llm-api-proxy")
    if resolved:
        return resolved
    raise HarnessError(
        "llm-api-proxy not found. Build it with: cargo build -p llm-api-proxy"
    )


def shim_suffix() -> str:
    if sys.platform == "darwin":
        return ".dylib"
    if sys.platform.startswith("linux"):
        return ".so"
    return ".dll"


def find_shim(required: bool = True) -> Path | None:
    override = env_first("AH_COMMAND_TRACE_SHIM", "AH_MITM_SHIM")
    if override:
        return Path(override)

    target = target_dir()
    suffix = shim_suffix()
    candidates: list[Path] = []
    for directory in [
        target / "debug" / "deps",
        target / "release" / "deps",
    ]:
        if directory.is_dir():
            candidates.extend(
                sorted(
                    path
                    for path in directory.iterdir()
                    if path.name.startswith("libah_command_trace_shim")
                    and path.name.endswith(suffix)
                    and path.is_file()
                )
            )
    if candidates:
        return candidates[0]
    if required:
        raise HarnessError(
            "command-trace shim not found. Build it with: cargo build -p ah-command-trace-shim"
        )
    return None


def find_node_connect_shim() -> Path:
    path = Path(__file__).with_name("ah_node_connect_redirect.cjs")
    if not path.is_file():
        raise HarnessError(f"Node connect redirect shim not found: {path}")
    return path


def write_plan(
    outdir: Path,
    *,
    agent: str,
    mode: str,
    command: Sequence[str],
    route: str,
    origin: str | None,
    extra: dict[str, object] | None = None,
) -> None:
    outdir.mkdir(parents=True, exist_ok=True)
    payload = {
        "agent": agent,
        "mode": mode,
        "command": list(command),
        "route": route,
        "origin": origin,
        "prompt": env_first("AH_MITM_PROMPT") or PROMPT,
        "notes": [
            "Manual smoke test; not intended for CI.",
            "No global CA is installed.",
        ],
    }
    if extra:
        payload.update(extra)
    (outdir / "harness.json").write_text(json.dumps(payload, indent=2) + "\n")


def ah_ca_flags(spec: AgentSpec) -> list[str]:
    flags: list[str] = []
    if "node" in spec.ca_envs:
        flags.append("--inject-node-extra-ca")
    if "curl" in spec.ca_envs:
        flags.append("--inject-curl-ca")
    return flags


def inject_process_ca(env: dict[str, str], ca_path: Path, spec: AgentSpec) -> None:
    ca = str(ca_path)
    if "node" in spec.ca_envs:
        env["NODE_EXTRA_CA_CERTS"] = ca
    if "curl" in spec.ca_envs:
        env["CURL_CA_BUNDLE"] = ca
        env["SSL_CERT_FILE"] = ca
        env["REQUESTS_CA_BUNDLE"] = ca
        env["GIT_SSL_CAINFO"] = ca


def prepend_node_options(env: dict[str, str], shim: Path) -> None:
    require = f"--require={shim}"
    existing = env.get("NODE_OPTIONS")
    env["NODE_OPTIONS"] = require if not existing else f"{require} {existing}"


def node_redirect_rules(origins: Sequence[str], route_host: str, target: str) -> str:
    rules = [f"{origin}={target}" for origin in origins]
    first_origin = origins[0] if origins else ""
    origin_port = first_origin.rsplit(":", 1)[1] if ":" in first_origin else "443"
    normalized_host = route_host.strip().rstrip(".")
    rules.append(f"{normalized_host}:{origin_port}={target}")
    if origin_port != "443":
        rules.append(f"{normalized_host}:443={target}")
    return ",".join(rules)


def prepend_env_path(env: dict[str, str], name: str, path: Path) -> None:
    existing = env.get(name)
    env[name] = str(path) if not existing else f"{path}:{existing}"


def inject_shim(env: dict[str, str], shim: Path) -> None:
    if sys.platform == "darwin":
        prepend_env_path(env, "DYLD_INSERT_LIBRARIES", shim)
    elif sys.platform.startswith("linux"):
        prepend_env_path(env, "LD_PRELOAD", shim)
    else:
        raise HarnessError("connect-shim modes are supported only on macOS/Linux")


def wait_for_port(port: int, timeout_s: float = 15.0) -> bool:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        with socket.socket() as sock:
            sock.settimeout(0.2)
            try:
                sock.connect((LOCAL_HOST, port))
                return True
            except OSError:
                time.sleep(0.05)
    return False


def wait_for_path(path: Path, timeout_s: float = 15.0) -> bool:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if path.exists():
            return True
        time.sleep(0.05)
    return path.exists()


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind((LOCAL_HOST, 0))
        return int(sock.getsockname()[1])


def terminate(proc: subprocess.Popen[bytes]) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=3)


def child_timeout() -> float | None:
    value = env_first("AH_MITM_TIMEOUT")
    if not value:
        return 120.0
    if value == "0":
        return None
    return float(value)


def output_snippet_limit() -> int:
    value = env_first("AH_MITM_OUTPUT_SNIPPET_BYTES")
    if not value:
        return 4096
    return max(0, int(value))


def read_file_bytes(path: Path) -> bytes:
    try:
        return path.read_bytes()
    except FileNotFoundError:
        return b""


def decode_snippet(data: bytes, limit: int) -> str:
    if limit and len(data) > limit:
        prefix = data[:limit].decode("utf-8", errors="replace").rstrip()
        return f"{prefix}\n... truncated {len(data) - limit} byte(s)"
    return data.decode("utf-8", errors="replace").rstrip()


def print_log_snippet(label: str, path: Path) -> None:
    data = read_file_bytes(path)
    if not data:
        print(f"{label}: <empty>")
        return
    snippet = decode_snippet(data, output_snippet_limit())
    print(f"{label}:")
    for line in snippet.splitlines() or [""]:
        print(f"  {line}")


def count_ndjson(path: Path) -> tuple[int, int]:
    try:
        size = path.stat().st_size
    except FileNotFoundError:
        return 0, 0

    count = 0
    with path.open("rb") as handle:
        for line in handle:
            if line.strip():
                count += 1
    return count, size


def iter_regular_files(root: Path) -> Iterable[Path]:
    if not root.is_dir():
        return
    for path in root.rglob("*"):
        if path.is_file():
            yield path


def inside(path: Path, parent: Path) -> bool:
    try:
        path.relative_to(parent)
        return True
    except ValueError:
        return False


def capture_stats(outdir: Path) -> CaptureStats:
    capture_events, capture_bytes = count_ndjson(outdir / "captures.ndjson")

    plaintext_dir = outdir / "plaintext"
    plaintext_files = list(iter_regular_files(plaintext_dir))
    plaintext_bytes = sum(path.stat().st_size for path in plaintext_files)

    mitmproxy_files: list[Path] = []
    mitmproxy_flow_dirs: set[Path] = set()
    for path in iter_regular_files(outdir):
        if inside(path, plaintext_dir) or inside(path, outdir / "mitmproxy-state"):
            continue
        if path.name == "request.json":
            mitmproxy_flow_dirs.add(path.parent)
        if path.name.startswith(("request.", "response.")):
            mitmproxy_files.append(path)

    return CaptureStats(
        capture_events=capture_events,
        capture_bytes=capture_bytes,
        plaintext_files=len(plaintext_files),
        plaintext_bytes=plaintext_bytes,
        mitmproxy_flows=len(mitmproxy_flow_dirs),
        mitmproxy_plaintext_bytes=sum(path.stat().st_size for path in mitmproxy_files),
    )


def print_run_summary(outdir: Path, rc: int) -> CaptureStats:
    print(f"child exit code: {rc}")
    print_log_snippet("agent stdout", outdir / "child.stdout.log")
    stderr = read_file_bytes(outdir / "child.stderr.log")
    if stderr:
        print_log_snippet("agent stderr", outdir / "child.stderr.log")

    stats = capture_stats(outdir)
    print("capture summary:")
    print(
        f"  captures.ndjson: {stats.capture_events} event(s), "
        f"{stats.capture_bytes} byte(s)"
    )
    print(
        f"  plaintext directory: {stats.plaintext_files} file(s), "
        f"{stats.plaintext_bytes} byte(s), path: {outdir / 'plaintext'}"
    )
    print(
        f"  mitmproxy flow dumps: {stats.mitmproxy_flows} flow(s), "
        f"{stats.mitmproxy_plaintext_bytes} request/response byte(s)"
    )
    if stats.captured_plaintext:
        print("capture status: captured plaintext observed")
    else:
        print("capture status: no captured plaintext observed")
    return stats


def run_ah(
    spec: AgentSpec,
    command: Sequence[str],
    outdir: Path,
    route: str,
    origins: Sequence[str],
    dry_run: bool,
) -> int:
    extra: dict[str, object] = {
        "ca_support": spec.ca_support,
        "redirector": "agent-harbor-internal",
    }

    write_plan(
        outdir,
        agent=spec.name,
        mode="ah",
        command=list(command),
        route=route,
        origin=",".join(origins),
        extra={**extra, "origins": list(origins)},
    )
    if dry_run:
        print(" ".join(shlex.quote(part) for part in command))
        return 0
    env = smoke_process_env(outdir)
    env["AH_REQUEST_CAPTURE"] = "required"
    env["AH_REQUEST_CAPTURE_OUT_DIR"] = str(outdir)
    env["AH_REQUEST_CAPTURE_ROUTE"] = route
    env["AH_REQUEST_CAPTURE_ORIGINS"] = ",".join(origins)
    if upstream_ca := env_first("AH_MITM_UPSTREAM_CA_CERT"):
        env["AH_REQUEST_CAPTURE_UPSTREAM_CA_CERT"] = upstream_ca
    if spec.name == "claude":
        project_claude_keychain_credentials(env, outdir)
    elif spec.name == "cursor":
        env["AH_CURSOR_PROJECT_KEYCHAIN_CREDENTIALS"] = "1"
        if token := macos_keychain_secret("cursor-access-token", account="cursor-user"):
            env["CURSOR_AUTH_TOKEN"] = token
            env["AH_CURSOR_FORCE_FILE_CREDENTIALS"] = "1"
    elif spec.name == "codex":
        # Keep the Codex smoke test on the same provider path as a normal `ah codex`
        # launch. Forcing the internal HTTP-only provider is useful for debugging
        # WebSocket behavior, but it changes Codex startup semantics and can leave
        # recent Codex releases stuck in ChatGPT plugin/connector bootstrap before
        # the actual inference request is made.
        disable_websockets = env_first("AH_MITM_CODEX_DISABLE_WEBSOCKETS")
        if disable_websockets and disable_websockets.lower() not in {
            "0",
            "false",
            "no",
            "off",
        }:
            env["AH_CODEX_DISABLE_WEBSOCKETS"] = "1"
        else:
            env.pop("AH_CODEX_DISABLE_WEBSOCKETS", None)
    elif spec.name == "gemini":
        env["GEMINI_CLI_TRUST_WORKSPACE"] = "true"
    elif spec.name == "grok":
        env.setdefault("AH_GROK_MAX_TURNS", "1")
    elif spec.name == "minimax-code":
        # The smoke runs as a global account. No launch path carries the
        # account's region to the adapter yet, and without one the adapter
        # fails closed and sets no MAVIS_REGION (mcode then means China), but
        # it keeps an inherited one (specs/3rd-Party-Agents/MiniMax-Code.md
        # § Known issues and quirks).
        env.setdefault("MAVIS_REGION", "en")
    return subprocess.run(
        command, timeout=child_timeout(), env=env, stdin=subprocess.DEVNULL
    ).returncode


def run_mitmproxy_local(
    spec: AgentSpec,
    command: Sequence[str],
    outdir: Path,
    route: str,
    dry_run: bool,
) -> int:
    confdir = outdir / "mitmproxy-state"
    write_plan(
        outdir,
        agent=spec.name,
        mode="mitmproxy-local",
        command=command,
        route=route,
        origin=None,
        extra={"ca_support": spec.ca_support},
    )
    if dry_run:
        print(" ".join(shlex.quote(part) for part in command))
        return 0
    try:
        result = run_with_mitmproxy_local_capture(
            command,
            LocalCaptureConfig(
                confdir=confdir,
                outdir=outdir,
                child_timeout_s=child_timeout(),
                ssl_insecure=env_first("AH_MITM_SSL_INSECURE") == "1",
                inject_node_extra_ca="node" in spec.ca_envs,
            ),
            env=smoke_process_env(outdir),
            cwd=repo_root(),
        )
    except MitmproxyLocalCaptureError as exc:
        print(f"mitmproxy-local failed: {exc}", file=sys.stderr)
        return 1
    (outdir / "child.stdout.log").write_bytes(result.stdout)
    (outdir / "child.stderr.log").write_bytes(result.stderr)
    sys.stdout.buffer.write(result.stdout)
    sys.stderr.buffer.write(result.stderr)
    return result.returncode


def run_mitmproxy_connect(
    spec: AgentSpec,
    command: Sequence[str],
    outdir: Path,
    route: str,
    origins: Sequence[str],
    dry_run: bool,
) -> int:
    mitmdump = shutil.which(env_first("MITMDUMP", "AH_MITMDUMP") or "mitmdump")
    if not mitmdump:
        raise HarnessError("mitmdump not found in PATH")
    if spec.redirector not in {"node", "native"}:
        raise HarnessError(f"unsupported redirector for {spec.name}: {spec.redirector}")
    shim = find_shim(required=True) if spec.redirector == "native" else None

    route_host, upstream = route.split("=", 1)
    upstream_url = urlparse(upstream)
    if upstream_url.scheme not in {"http", "https"} or not upstream_url.netloc:
        raise HarnessError(f"invalid upstream URL in ROUTE={route!r}")

    port = int(env_first("AH_MITM_PORT") or free_port())
    confdir = outdir / "mitmproxy-state"
    confdir.mkdir(parents=True, exist_ok=True)
    ca_path = confdir / "mitmproxy-ca-cert.pem"
    redirect_rule = ",".join(
        f"{origin}={LOCAL_HOST}:{port}" for origin in origins
    )
    mitm_cmd = [
        mitmdump,
        "--mode",
        f"reverse:{upstream}",
        "--listen-host",
        LOCAL_HOST,
        "--listen-port",
        str(port),
        "--set",
        f"confdir={confdir}",
        "-s",
        str(Path(__file__).with_name("mitm_dump_addon.py")),
        "--quiet",
    ]
    write_plan(
        outdir,
        agent=spec.name,
        mode="mitmproxy-connect",
        command=command,
        route=route,
        origin=",".join(origins),
        extra={
            "redirect_rule": redirect_rule,
            "redirector": spec.redirector,
            "mitmproxy_command": mitm_cmd,
            "route_host": route_host,
            "origins": list(origins),
            "ca_support": spec.ca_support,
        },
    )
    if dry_run:
        print("mitmproxy:", " ".join(shlex.quote(part) for part in mitm_cmd))
        print("child:", " ".join(shlex.quote(part) for part in command))
        return 0

    mitm_env = os.environ.copy()
    mitm_env["MITM_DUMP_OUTDIR"] = str(outdir)
    mitm = subprocess.Popen(
        mitm_cmd,
        stdout=open(outdir / "mitmdump.stdout.log", "wb"),
        stderr=open(outdir / "mitmdump.stderr.log", "wb"),
        env=mitm_env,
    )
    try:
        if not wait_for_port(port):
            raise HarnessError(f"mitmdump did not open {LOCAL_HOST}:{port}")
        if not wait_for_path(ca_path):
            raise HarnessError(f"mitmproxy CA was not created: {ca_path}")

        child_env = smoke_process_env(outdir)
        child_env["AH_CMDTRACE_ENABLED"] = "0"
        child_env["AH_MITMPROXY_CONNECT_OUT_DIR"] = str(outdir)
        inject_process_ca(child_env, ca_path, spec)
        if spec.redirector == "node":
            node_shim = find_node_connect_shim()
            child_env["AH_NODE_CONNECT_REDIRECTS"] = node_redirect_rules(
                origins, route_host, f"{LOCAL_HOST}:{port}"
            )
            prepend_node_options(child_env, node_shim)
        else:
            child_env["AH_CMDTRACE_CONNECT_REDIRECTS"] = redirect_rule
            assert shim is not None
            inject_shim(child_env, shim)

        with open(outdir / "child.stdout.log", "wb") as stdout, open(
            outdir / "child.stderr.log", "wb"
        ) as stderr:
            child = subprocess.Popen(
                command,
                stdin=subprocess.DEVNULL,
                stdout=stdout,
                stderr=stderr,
                env=child_env,
            )
            try:
                return child.wait(timeout=child_timeout())
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                print(
                    f"child timed out after AH_MITM_TIMEOUT={child_timeout()}s",
                    file=sys.stderr,
                )
                return 124
    finally:
        terminate(mitm)


def main() -> int:
    args = parse_args()
    spec = AGENTS[args.agent]
    outdir = out_dir(spec.name, args.mode)
    outdir.mkdir(parents=True, exist_ok=True)
    route_host = "<unresolved>"
    origins: list[str] = []
    rc = 1
    try:
        prompt = env_first("AH_MITM_PROMPT") or PROMPT
        binary = which_agent(spec) if env_first("AH_MITM_DIRECT_AGENT") == "1" else None
        command = agent_command(spec, binary, prompt)
        route_host, route = parse_route(spec)
        if args.mode in {"ah", "mitmproxy-connect"}:
            origins = resolve_origins(route_host)

        print(f"agent: {spec.name}")
        print(f"mode: {args.mode}")
        print(f"route: {route}")
        if origins:
            print(f"origin redirects: {', '.join(origins)}")
        print(f"capture output directory: {outdir}")
        if args.mode == "ah":
            print(f"plaintext request/response logs: {outdir / 'plaintext'}")
        print(f"CA support: {spec.ca_support}")

        if args.mode == "ah":
            rc = run_ah(spec, command, outdir, route, origins, args.dry_run)
        elif args.mode == "mitmproxy-local":
            rc = run_mitmproxy_local(spec, command, outdir, route, args.dry_run)
        elif args.mode == "mitmproxy-connect":
            rc = run_mitmproxy_connect(
                spec, command, outdir, route, origins, args.dry_run
            )
        else:
            raise HarnessError(f"unsupported mode: {args.mode}")
    except (HarnessError, OSError, subprocess.SubprocessError, socket.gaierror) as exc:
        print(f"error: {exc}", file=sys.stderr)
        rc = 1
    finally:
        if outdir.exists():
            if not args.dry_run:
                stats = print_run_summary(outdir, rc)
                if (
                    rc == 0
                    and not stats.captured_plaintext
                    and env_first("AH_MITM_ALLOW_EMPTY_CAPTURE") != "1"
                ):
                    print(
                        "error: child succeeded but no plaintext was captured "
                        "(set AH_MITM_ALLOW_EMPTY_CAPTURE=1 to allow this)",
                        file=sys.stderr,
                    )
                    rc = 1
            print(f"capture output directory: {outdir}")
    return rc


if __name__ == "__main__":
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    raise SystemExit(main())
