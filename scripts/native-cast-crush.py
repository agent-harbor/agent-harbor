#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A native-TUI cast of Crush (specs/WebUI-Testing-Architecture.md, "Native casts").

Crush has no adapter in ah-agents and no `AgentType` in the native-TUI runner,
so scripts/record-native-casts.sh records it with this direct PTY driver: Crush
runs in a 120x40 PTY with a scratch HOME whose crush.json names two OpenAI-
compatible providers, both the deterministic scenario proxy (the large model
serves the scenario; the small one, which Crush asks for a session title, a
second proxy so the title never consumes a scripted turn). No credentials:
the key is a placeholder. Every PTY chunk is written as an asciicast v2 output
event at the time it was read, and every key sent as an input event.

Usage: native-cast-crush.py --workdir DIR --port N --title-port N --out CAST
                            --kind session|idle --prompt TEXT [--wait SECS]
"""
import argparse
import fcntl
import json
import os
import pty
import select
import signal
import struct
import termios
import time

COLS, ROWS = 120, 40

# Terminal queries Crush makes at start-up, and a terminal's answers: without
# them it waits for each one to time out.
REPLIES = [
    (b"\x1b[6n", b"\x1b[1;1R"),
    (b"\x1b[c", b"\x1b[?62;22c"),
    (b"\x1b]11;?", b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\"),
    (b"\x1b]10;?", b"\x1b]10;rgb:cdcd/d6d6/f4f4\x1b\\"),
]


def write_config(home: str, port: int, title_port: int) -> None:
    def provider(name: str, port: int, model: str) -> dict:
        return {
            "name": name,
            "type": "openai-compat",
            "base_url": f"http://127.0.0.1:{port}/v1",
            "api_key": "test-session",
            "models": [{"id": model, "name": name, "context_window": 200000,
                        "default_max_tokens": 8000}],
        }

    config = {
        "providers": {
            "scenario": provider("Scenario model", port, "gpt-5"),
            "titles": provider("Title model", title_port, "gpt-5-mini"),
        },
        "models": {
            "large": {"model": "gpt-5", "provider": "scenario"},
            "small": {"model": "gpt-5-mini", "provider": "titles"},
        },
        # Nothing reaches the network but the two proxies, and no language
        # server (rust-analyzer would build the workspace).
        "options": {
            "disable_provider_auto_update": True,
            "disable_default_providers": True,
            "disable_metrics": True,
            "disable_notifications": True,
            "auto_lsp": False,
        },
    }
    directory = os.path.join(home, ".config", "crush")
    os.makedirs(directory, exist_ok=True)
    with open(os.path.join(directory, "crush.json"), "w", encoding="utf-8") as f:
        json.dump(config, f, indent=2)


class Pty:
    def __init__(self, workdir: str):
        home = workdir
        env = {
            "HOME": home,
            "PATH": os.environ["PATH"],
            "TERM": "xterm-256color",
            "COLORTERM": "truecolor",
            "LANG": "C.UTF-8",
            "XDG_CONFIG_HOME": os.path.join(home, ".config"),
            "XDG_DATA_HOME": os.path.join(home, ".local/share"),
            "XDG_CACHE_HOME": os.path.join(home, ".cache"),
            "XDG_STATE_HOME": os.path.join(home, ".local/state"),
            "TMPDIR": os.environ.get("TMPDIR", os.path.join(home, ".cache")),
            "CRUSH_DISABLE_METRICS": "1",
            "CRUSH_DISABLE_PROVIDER_AUTO_UPDATE": "1",
            "DO_NOT_TRACK": "1",
        }
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(workdir)
            os.execvpe("crush", ["crush", "--yolo"], env)
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
        os.kill(pid, signal.SIGWINCH)
        self.pid, self.fd = pid, fd
        self.t0 = time.monotonic()
        self.events: list = []
        self.carry = b""
        self.alive = True

    def now(self) -> float:
        return round(time.monotonic() - self.t0, 6)

    def pump(self, seconds: float) -> None:
        end = time.monotonic() + seconds
        while self.alive and time.monotonic() < end:
            ready, _, _ = select.select([self.fd], [], [], 0.02)
            if not ready:
                continue
            try:
                data = os.read(self.fd, 65536)
            except OSError:
                data = b""
            if not data:
                self.alive = False
                break
            stamp = self.now()
            for query, answer in REPLIES:
                if query in data:
                    os.write(self.fd, answer)
            data = self.carry + data
            # Keep an incomplete UTF-8 sequence for the next chunk.
            cut = len(data)
            for back in range(1, min(4, len(data)) + 1):
                byte = data[-back]
                if byte & 0xC0 == 0xC0:  # a lead byte
                    need = 2 if byte < 0xE0 else 3 if byte < 0xF0 else 4
                    if back < need:
                        cut = len(data) - back
                    break
                if byte < 0x80:
                    break
            self.carry = data[cut:]
            self.events.append([stamp, "o", data[:cut].decode("utf-8", "replace")])

    def keys(self, text: str, per_key: float = 0.0) -> None:
        for ch in text:
            self.events.append([self.now(), "i", ch])
            os.write(self.fd, ch.encode())
            self.pump(per_key)

    def stop(self) -> None:
        try:
            os.kill(self.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            os.waitpid(self.pid, 0)
        except ChildProcessError:
            pass


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--workdir", required=True)
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--title-port", type=int, required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--kind", choices=["session", "idle"], required=True)
    ap.add_argument("--prompt", required=True)
    ap.add_argument("--wait", type=float, default=40.0)
    a = ap.parse_args()

    write_config(a.workdir, a.port, a.title_port)
    started = time.time()
    p = Pty(a.workdir)
    # First run in a project: Crush offers to write an AGENTS.md; decline.
    p.pump(5)
    p.keys("n")
    if a.kind == "idle":
        p.pump(8)
        p.keys(a.prompt, 0.045)
        p.pump(3)
    else:
        p.pump(2)
        p.keys(a.prompt, 0.02)
        p.pump(0.5)
        p.keys("\r")
        # The turn has ended when the screen has been still for a while (the
        # spinner draws while it runs); --wait bounds it.
        deadline = time.monotonic() + a.wait
        p.pump(5)
        while p.alive and time.monotonic() < deadline:
            seen = len(p.events)
            p.pump(5)
            if len(p.events) == seen:
                break
    # Quit like a person: ctrl+c, then confirm.
    p.keys("\x03")
    p.pump(1.5)
    p.keys("y")
    p.pump(3)
    p.stop()

    header = {"version": 2, "width": COLS, "height": ROWS, "timestamp": int(started),
              "title": "crush", "env": {"TERM": "xterm-256color"}}
    with open(a.out, "w", encoding="utf-8") as f:
        f.write(json.dumps(header) + "\n")
        for event in p.events:
            f.write(json.dumps(event) + "\n")
    print(f"native-cast: crush {a.kind}: {len(p.events)} events, {p.events[-1][0]:.1f}s")


if __name__ == "__main__":
    main()
