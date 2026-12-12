# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The scripted model of this test: `llm-api-proxy test-server` playing a scenario file.

The test needs a REAL Claude Code to call given tools, in order, whether or not
it was offered them, which a real model cannot be made to do deterministically
(and a test must not call a paid, networked model). So the model's turns are a
scenario (specs/Scenario-Format.md) played by this repository's own mock
provider, `llm-api-proxy test-server`. This module only writes the scenario
and reads the server's request log; every answer is the server's.

Each tool call is sent as written (`verbatim`), under the id `toolu_NNNN`
(NNNN its index), with `status: any` (the test judges each outcome itself), in
a turn of its own; the last turn is a text answer. `${prompt_between:…}`
placeholders read values from the live prompt (`CWD`, the working directory
Claude Code states). A request Claude Code sends again is answered with the
same turn (`server.replayRetries`).
"""

from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import time
from pathlib import Path

# The working directory Claude Code states in its environment section.
CWD = "${prompt_between:Primary working directory: |\n}"


def scenario(name: str, calls: list[dict], final_text: str = "done") -> dict:
    """The scenario for `calls` ({"name": TOOL, "input": {...}}), then `final_text`."""
    timeline: list[dict] = []
    for index, call in enumerate(calls):
        # An empty response before each call (after the first, a tool-round
        # boundary for Claude Code, which the server accepts only between two
        # calls) gives it a turn of its own: the server bundles consecutive
        # tool calls into one response otherwise.
        boundary = {"_meta": {"toolRoundBoundaryFor": ["claude"]}} if index else {}
        timeline += [{"llmResponse": [], **boundary},
                     {"agentToolUse": {"toolName": call["name"], "toolCallId": f"toolu_{index:04d}",
                                       "verbatim": True, "status": "any", "args": call.get("input", {})}}]
    timeline.append({"llmResponse": [{"assistant": [{"relativeTime": 0, "content": final_text}]}]})
    return {"name": name, "server": {"mode": "mock", "llmApiStyle": "anthropic", "replayRetries": True},
            "timeline": timeline}


def find_proxy(explicit: str | None, ah: str | None) -> str | None:
    """The llm-api-proxy binary: `explicit`, else $LLM_API_PROXY, else the one
    built beside `ah` (cargo puts both in one target directory), else PATH."""
    for candidate in (explicit, os.environ.get("LLM_API_PROXY"),
                      str(Path(ah).parent / "llm-api-proxy") if ah else None):
        if candidate and os.access(candidate, os.X_OK):
            return candidate
    return shutil.which("llm-api-proxy")


class ScenarioModel:
    """One test server on a free port, playing one scenario, logging to `directory`."""

    def __init__(self, proxy: str, directory: Path, document: dict):
        directory.mkdir(parents=True, exist_ok=True)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            self.port = sock.getsockname()[1]
        self.scenario = directory / "scenario.json"
        self.scenario.write_text(json.dumps(document, indent=1))  # JSON is YAML
        self.log = directory / "requests.jsonl"
        self.out = (directory / "server.log").open("w")
        self.proc = subprocess.Popen(
            [proxy, "test-server", "--host", "127.0.0.1", "--port", str(self.port), "--scenario-file",
             str(self.scenario), "--agent-type", "claude", "--request-log", str(self.log), "--log-body",
             "--log-responses", "--minimize-logs"],
            stdout=self.out, stderr=subprocess.STDOUT)
        deadline = time.time() + 30
        while True:
            with socket.socket() as sock:
                sock.settimeout(1)
                if sock.connect_ex(("127.0.0.1", self.port)) == 0:
                    break
            if self.proc.poll() is not None or time.time() > deadline:
                self.stop()
                raise RuntimeError(f"llm-api-proxy test-server did not start: {(directory / 'server.log').read_text()[-1500:]}")
            time.sleep(0.2)

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(10)
        self.out.close()

    def request_bodies(self) -> list[dict]:
        """The body of each request the server received, once each, in order
        (the server records a request when it observes it and when it plays it)."""
        bodies: dict[str, dict] = {}
        if self.log.exists():
            for line in self.log.read_text(errors="replace").splitlines():
                try:
                    entry = json.loads(line)
                except ValueError:
                    continue
                if entry.get("type") == "request":
                    bodies.setdefault(str(entry.get("request_id")), entry.get("body") or {})
        return list(bodies.values())
