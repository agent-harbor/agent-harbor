# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The real call engine for the hub's bridge test (voice_engine_conductor.rs, VCP-M1b).

Runs the voice prototypes' conductor (PoC/voice-mode/conductor/call_server.py) with its
engine endpoint on, as a hub would reach it, and its default talker, the cascade, on
call-demo's local stubs (tests/test_cascade.py's Stubs: speech-to-text, chat and TTS
answering over HTTP, no GPU and no network). The bearer token is the test's own, from a
dev-credentials directory the test makes (dev_credentials.py), never a real secret.

    python conductor_engine.py <conductor dir> <port file> <credentials dir>

Writes the call server's port to <port file> once it answers, and stops the call server
when it is stopped itself (SIGTERM, SIGINT or stdin closing).
"""

import asyncio
import os
import signal
import socket
import sys
import urllib.request
from pathlib import Path


def die_with_parent() -> None:
    """In the call server's child process: be killed when this launcher dies, so a test that is
    killed (its kill_on_drop, a timeout) leaves no call server behind.
    https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html"""
    if sys.platform.startswith("linux"):
        import ctypes  # noqa: PLC0415 - Linux only

        ctypes.CDLL("libc.so.6", use_errno=True).prctl(1, signal.SIGTERM)  # PR_SET_PDEATHSIG = 1


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


async def main(conductor: Path, port_file: Path, credentials: Path) -> int:
    sys.path[:0] = [str(conductor), str(conductor / "tests")]
    from test_cascade import Stubs  # noqa: PLC0415 - the conductor's own stubs, imported by path

    async with Stubs(heard="Which test failed?", reply="It was the upload test. Hold the branch?") as stubs:
        base = str(stubs.server.make_url("")).rstrip("/")
        port = free_port()
        env = dict(os.environ, AGENT_HARBOR_VOICE_CREDENTIALS_DIR=str(credentials), PYTHONUNBUFFERED="1")
        server = await asyncio.create_subprocess_exec(
            sys.executable, str(conductor / "call_server.py"),
            "--port", str(port), "--engine",
            # The cascade (the engine's default) needs no Realtime talker; the flag is required.
            "--talker", "ws://127.0.0.1:9/unused",
            "--stt", base, "--llm", f"{base}/v1", "--tts", f"{base}/v1",
            # The call is prepared while it rings (the engine's warming, the hub's engineReady);
            # only the periodic keep-warm is off, since the Realtime talker above is a dummy.
            "--brain", "none", "--records", "none", "--keep-warm-every", "0",
            "--sample-hosts", "", "--sample-http", "",
            cwd=str(conductor), env=env, preexec_fn=die_with_parent,
        )
        try:
            for _ in range(300):
                if server.returncode is not None:
                    return server.returncode or 1
                try:
                    urllib.request.urlopen(f"http://127.0.0.1:{port}/call-demo/health", timeout=1).close()
                    break
                except OSError:
                    await asyncio.sleep(0.1)
            else:
                return 1
            port_file.write_text(str(port))
            stop = asyncio.Event()
            loop = asyncio.get_running_loop()
            for sig in (signal.SIGTERM, signal.SIGINT):
                loop.add_signal_handler(sig, stop.set)
            loop.add_reader(sys.stdin.fileno(), lambda: stop.set() if not sys.stdin.read(1) else None)
            waiter = asyncio.ensure_future(server.wait())
            stopper = asyncio.ensure_future(stop.wait())
            await asyncio.wait({waiter, stopper}, return_when=asyncio.FIRST_COMPLETED)
            return 0 if stop.is_set() else (server.returncode or 1)
        finally:
            if server.returncode is None:
                server.terminate()
                try:
                    await asyncio.wait_for(server.wait(), 10)
                except TimeoutError:
                    server.kill()


if __name__ == "__main__":
    sys.exit(asyncio.run(main(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]))))
