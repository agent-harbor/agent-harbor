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
    default_host: str
    ca_support: str
    ca_envs: tuple[str, ...]
    redirector: str


AGENTS: dict[str, AgentSpec] = {
    "claude": AgentSpec(
        name="claude",
        binaries=("claude",),
        default_host="api.anthropic.com",
        ca_support="Node runtime; NODE_EXTRA_CA_CERTS is expected to work.",
        ca_envs=("node",),
        redirector="node",
    ),
    "codex": AgentSpec(
        name="codex",
        binaries=("codex",),
        default_host="chatgpt.com",
        ca_support="Best effort; Codex trust-store behavior depends on the installed release/auth mode.",
        ca_envs=("node", "curl"),
        redirector="native",
    ),
    "opencode": AgentSpec(
        name="opencode",
        binaries=("opencode", "opencode-local"),
        default_host="api.openai.com",
        ca_support="Best effort; set AH_MITM_HOST/ROUTE to the provider actually configured for OpenCode.",
        ca_envs=("node", "curl"),
        redirector="native",
    ),
    "cursor": AgentSpec(
        name="cursor",
        binaries=("cursor-agent",),
        default_host="api2.cursor.sh",
        ca_support="Best effort; Cursor CLI CA injection support is not guaranteed.",
        ca_envs=("node", "curl"),
        redirector="native",
    ),
}


class HarnessError(RuntimeError):
    """Raised for actionable harness configuration failures."""


def env_first(*names: str) -> str | None:
    for name in names:
        value = os.environ.get(name)
        if value:
            return value
    return None


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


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


def agent_command(spec: AgentSpec, binary: str, prompt: str) -> list[str]:
    override = env_first("AH_MITM_AGENT_CMD")
    if override:
        return shlex.split(override)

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


def resolve_origin(route_host: str) -> str:
    explicit = env_first("ORIGIN", "AH_MITM_ORIGIN")
    if explicit:
        return explicit

    port = int(env_first("AH_MITM_ORIGIN_PORT") or "443")
    infos = socket.getaddrinfo(route_host, port, type=socket.SOCK_STREAM)
    ipv4 = [info for info in infos if info[0] == socket.AF_INET]
    selected = (ipv4 or infos)[0][4]
    return f"{selected[0]}:{selected[1]}"


def find_file(candidates: Iterable[Path]) -> Path | None:
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return None


def find_llm_api_proxy() -> str:
    override = env_first("LLM_API_PROXY", "AH_LLM_API_PROXY_BIN")
    if override:
        return override
    root = repo_root()
    found = find_file(
        [
            root / "target" / "debug" / "llm-api-proxy",
            root / "target" / "release" / "llm-api-proxy",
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

    root = repo_root()
    suffix = shim_suffix()
    candidates: list[Path] = []
    for directory in [
        root / "target" / "debug" / "deps",
        root / "target" / "release" / "deps",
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


def node_redirect_rules(origin: str, route_host: str, target: str) -> str:
    rules = [f"{origin}={target}"]
    origin_port = origin.rsplit(":", 1)[1] if ":" in origin else "443"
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


def run_ah(
    spec: AgentSpec,
    command: Sequence[str],
    outdir: Path,
    route: str,
    origin: str,
    dry_run: bool,
) -> int:
    llm_api_proxy = find_llm_api_proxy()
    cmd = [
        llm_api_proxy,
        "raw-tls-mitm-launch",
        "--origin",
        origin,
        "--out-dir",
        str(outdir),
        "--route",
        route,
        *ah_ca_flags(spec),
    ]
    if upstream_ca := env_first("AH_MITM_UPSTREAM_CA_CERT"):
        cmd.extend(["--upstream-ca-cert", upstream_ca])

    extra: dict[str, object] = {
        "ca_support": spec.ca_support,
        "redirector": spec.redirector,
    }
    if spec.redirector not in {"node", "native"}:
        raise HarnessError(f"unsupported redirector for {spec.name}: {spec.redirector}")

    if spec.redirector == "node":
        node_shim = find_node_connect_shim()
        cmd.extend(["--node-connect-shim", str(node_shim)])
        extra["node_connect_shim"] = str(node_shim)
    else:
        shim = find_shim(required=False)
        if shim:
            cmd.extend(["--shim", str(shim)])
            extra["command_trace_shim"] = str(shim)

    if spec.redirector == "native" and not any(part == "--shim" for part in cmd):
        shim = find_shim(required=True)
        cmd.extend(["--shim", str(shim)])
        extra["command_trace_shim"] = str(shim)

    cmd.extend(["--", *command])
    write_plan(
        outdir,
        agent=spec.name,
        mode="ah",
        command=cmd,
        route=route,
        origin=origin,
        extra=extra,
    )
    if dry_run:
        print(" ".join(shlex.quote(part) for part in cmd))
        return 0
    return subprocess.run(cmd, timeout=child_timeout()).returncode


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
            ),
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
    origin: str,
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
    redirect_rule = f"{origin}={LOCAL_HOST}:{port}"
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
        origin=origin,
        extra={
            "redirect_rule": redirect_rule,
            "redirector": spec.redirector,
            "mitmproxy_command": mitm_cmd,
            "route_host": route_host,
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

        child_env = os.environ.copy()
        child_env["AH_CMDTRACE_ENABLED"] = "0"
        child_env["AH_MITMPROXY_CONNECT_OUT_DIR"] = str(outdir)
        inject_process_ca(child_env, ca_path, spec)
        if spec.redirector == "node":
            node_shim = find_node_connect_shim()
            child_env["AH_NODE_CONNECT_REDIRECTS"] = node_redirect_rules(
                origin, route_host, f"{LOCAL_HOST}:{port}"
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
    origin: str | None = None
    rc = 1
    try:
        binary = which_agent(spec)
        prompt = env_first("AH_MITM_PROMPT") or PROMPT
        command = agent_command(spec, binary, prompt)
        route_host, route = parse_route(spec)
        if args.mode in {"ah", "mitmproxy-connect"}:
            origin = resolve_origin(route_host)

        print(f"agent: {spec.name}")
        print(f"mode: {args.mode}")
        print(f"route: {route}")
        if origin:
            print(f"origin redirect: {origin}")
        print(f"capture output directory: {outdir}")
        if args.mode == "ah":
            print(f"plaintext request/response logs: {outdir / 'plaintext'}")
        print(f"CA support: {spec.ca_support}")

        if args.mode == "ah":
            rc = run_ah(spec, command, outdir, route, origin or "", args.dry_run)
        elif args.mode == "mitmproxy-local":
            rc = run_mitmproxy_local(spec, command, outdir, route, args.dry_run)
        elif args.mode == "mitmproxy-connect":
            rc = run_mitmproxy_connect(
                spec, command, outdir, route, origin or "", args.dry_run
            )
        else:
            raise HarnessError(f"unsupported mode: {args.mode}")
    except (HarnessError, OSError, subprocess.SubprocessError, socket.gaierror) as exc:
        print(f"error: {exc}", file=sys.stderr)
        rc = 1
    finally:
        if outdir.exists():
            print(f"capture output directory: {outdir}")
    return rc


if __name__ == "__main__":
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    raise SystemExit(main())
