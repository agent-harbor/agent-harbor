#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Prototype harness for mitmproxy local-mode capture of spawned agents.

The harness keeps the target PID precise by first spawning a tiny paused Python
wrapper, starting `mitmdump --mode local:<pid>` against that wrapper PID, waiting
for the per-session mitmproxy CA file to exist, and only then releasing the
wrapper to `exec` the real agent.  The PID remains stable across `exec`, so
mitmproxy continues to capture the final agent process rather than a broad
process name such as `node`.
"""

from __future__ import annotations

import argparse
import os
import shutil
import signal
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping, Sequence


LOCAL_BYPASS = "localhost,127.0.0.1,::1"


class MitmproxyLocalCaptureError(RuntimeError):
    """Raised when local capture cannot be started safely."""


@dataclass(frozen=True)
class LocalCaptureConfig:
    """Configuration for one mitmproxy local-capture run."""

    confdir: Path
    outdir: Path
    mitmdump: str | None = None
    addon_path: Path | None = None
    flow_path: Path | None = None
    inject_node_extra_ca: bool = True
    inject_local_bypass: bool = True
    startup_timeout_s: float = 15.0
    ready_delay_s: float = 1.0
    child_timeout_s: float | None = None
    ssl_insecure: bool = False


@dataclass(frozen=True)
class LocalCaptureResult:
    """Completed local-capture process result and generated artifact paths."""

    returncode: int
    stdout: bytes
    stderr: bytes
    confdir: Path
    outdir: Path
    ca_path: Path
    flow_path: Path


def default_addon_path() -> Path:
    return Path(__file__).with_name("mitm_dump_addon.py")


def merge_no_proxy(existing: str | None, required: str = LOCAL_BYPASS) -> str:
    """Merge required loopback bypass entries into an existing NO_PROXY value."""

    seen: set[str] = set()
    merged: list[str] = []
    for chunk in (required, existing or ""):
        for part in chunk.split(","):
            value = part.strip()
            if value and value not in seen:
                seen.add(value)
                merged.append(value)
    return ",".join(merged)


def build_child_env(
    ca_path: Path,
    base_env: Mapping[str, str] | None = None,
    *,
    inject_node_extra_ca: bool = True,
    inject_local_bypass: bool = True,
) -> dict[str, str]:
    """Build the child environment used by Node-style third-party agents."""

    env = dict(base_env or os.environ)
    if inject_node_extra_ca:
        env["NODE_EXTRA_CA_CERTS"] = str(ca_path)
    if inject_local_bypass:
        merged = merge_no_proxy(env.get("NO_PROXY") or env.get("no_proxy"))
        env["NO_PROXY"] = merged
        env["no_proxy"] = merged
    return env


def _wait_for_path(path: Path, timeout_s: float) -> bool:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if path.exists():
            return True
        time.sleep(0.05)
    return path.exists()


def _terminate_process(proc: subprocess.Popen[bytes], timeout_s: float = 3.0) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=timeout_s)


def _paused_exec_wrapper_code() -> str:
    return (
        "import os,sys,time\n"
        "release=sys.argv[1]\n"
        "argv=sys.argv[2:]\n"
        "deadline=time.monotonic()+float(os.environ.get('AH_MITMPROXY_LOCAL_RELEASE_TIMEOUT','60'))\n"
        "while not os.path.exists(release):\n"
        "    if time.monotonic() > deadline:\n"
        "        print('timed out waiting for release file', file=sys.stderr)\n"
        "        sys.exit(124)\n"
        "    time.sleep(0.02)\n"
        "os.execvp(argv[0], argv)\n"
    )


def run_with_mitmproxy_local_capture(
    argv: Sequence[str],
    config: LocalCaptureConfig,
    *,
    env: Mapping[str, str] | None = None,
    cwd: str | os.PathLike[str] | None = None,
) -> LocalCaptureResult:
    """Run `argv` under mitmproxy local capture and return captured artifacts."""

    if not argv:
        raise ValueError("argv must not be empty")

    mitmdump = config.mitmdump or shutil.which("mitmdump")
    if not mitmdump:
        raise MitmproxyLocalCaptureError("mitmdump not found in PATH")

    addon_path = config.addon_path or default_addon_path()
    if not addon_path.exists():
        raise MitmproxyLocalCaptureError(f"mitmproxy dump addon not found: {addon_path}")

    confdir = config.confdir
    outdir = config.outdir
    flow_path = config.flow_path or (outdir / "flows.mitm")
    ca_path = confdir / "mitmproxy-ca-cert.pem"
    release_path = outdir / "release-child"

    confdir.mkdir(parents=True, exist_ok=True)
    outdir.mkdir(parents=True, exist_ok=True)
    try:
        release_path.unlink()
    except FileNotFoundError:
        pass

    child_env = build_child_env(
        ca_path,
        env,
        inject_node_extra_ca=config.inject_node_extra_ca,
        inject_local_bypass=config.inject_local_bypass,
    )
    child = subprocess.Popen(
        [sys.executable, "-c", _paused_exec_wrapper_code(), str(release_path), *argv],
        cwd=cwd,
        env=child_env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )

    stdout_log = open(outdir / "mitmdump.stdout.log", "wb")
    stderr_log = open(outdir / "mitmdump.stderr.log", "wb")
    mitm_env = dict(os.environ)
    mitm_env["MITM_DUMP_OUTDIR"] = str(outdir)
    mitm_cmd = [
        mitmdump,
        "--mode",
        f"local:{child.pid}",
        "--set",
        f"confdir={confdir}",
        "-s",
        str(addon_path),
        "-w",
        str(flow_path),
        "--quiet",
    ]
    if config.ssl_insecure:
        mitm_cmd.extend(["--set", "ssl_insecure=true"])

    mitm: subprocess.Popen[bytes] | None = None
    try:
        mitm = subprocess.Popen(
            mitm_cmd,
            stdout=stdout_log,
            stderr=stderr_log,
            env=mitm_env,
        )

        if not _wait_for_path(ca_path, config.startup_timeout_s):
            stderr_hint = ""
            if mitm.poll() is not None:
                stderr_log.flush()
                try:
                    stderr_hint = (outdir / "mitmdump.stderr.log").read_text(errors="replace")
                except OSError:
                    stderr_hint = ""
            raise MitmproxyLocalCaptureError(
                f"mitmproxy CA was not created before child release: {ca_path}\n{stderr_hint}"
            )
        if config.ready_delay_s > 0:
            time.sleep(config.ready_delay_s)

        release_path.write_text("release\n")
        stdout, stderr = child.communicate(timeout=config.child_timeout_s)
        return LocalCaptureResult(
            returncode=child.returncode,
            stdout=stdout,
            stderr=stderr,
            confdir=confdir,
            outdir=outdir,
            ca_path=ca_path,
            flow_path=flow_path,
        )
    except subprocess.TimeoutExpired:
        child.kill()
        stdout, stderr = child.communicate()
        raise MitmproxyLocalCaptureError(
            f"child timed out after {config.child_timeout_s}s; stdout={stdout!r}; stderr={stderr!r}"
        )
    finally:
        if mitm is not None:
            _terminate_process(mitm)
        if child.poll() is None:
            child.kill()
            child.wait()
        stdout_log.close()
        stderr_log.close()


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run a command under mitmproxy --mode local:<pid> with process-scoped CA env."
    )
    parser.add_argument("--confdir", required=True, type=Path)
    parser.add_argument("--outdir", required=True, type=Path)
    parser.add_argument("--mitmdump")
    parser.add_argument("--addon-path", type=Path)
    parser.add_argument("--flow-path", type=Path)
    parser.add_argument("--no-node-extra-ca", action="store_true")
    parser.add_argument("--no-local-bypass", action="store_true")
    parser.add_argument("--ssl-insecure", action="store_true")
    parser.add_argument("--timeout", type=float)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    command = args.command
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        print("missing command to run", file=sys.stderr)
        return 2

    config = LocalCaptureConfig(
        confdir=args.confdir,
        outdir=args.outdir,
        mitmdump=args.mitmdump,
        addon_path=args.addon_path,
        flow_path=args.flow_path,
        inject_node_extra_ca=not args.no_node_extra_ca,
        inject_local_bypass=not args.no_local_bypass,
        child_timeout_s=args.timeout,
        ssl_insecure=args.ssl_insecure,
    )
    try:
        result = run_with_mitmproxy_local_capture(command, config)
    except MitmproxyLocalCaptureError as exc:
        print(f"mitmproxy local capture failed: {exc}", file=sys.stderr)
        return 1

    sys.stdout.buffer.write(result.stdout)
    sys.stderr.buffer.write(result.stderr)
    return result.returncode


if __name__ == "__main__":
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    raise SystemExit(main())
