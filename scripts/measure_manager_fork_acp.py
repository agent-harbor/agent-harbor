#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Measure the Manager's native fork over ACP `session/fork` against the REAL provider
(milestone M12; specs/Manager-Agent.md, How a Manager Session Is Made: native fork,
proxy-fed baseline and prefix normalization).

One ACP agent process holds a baseline session fed the Manager journal (the same
journal and events as scripts/measure_manager_fork_live.py).

- `continue-forward`: the reference (operator, 2026-11-14): the baseline answers each
  event itself as its next turn, with no fork. Every other mechanism is judged
  against it.
- `native-fork`: every event is a `session/fork` of the baseline (ACP unstable
  `session/fork`, https://agentclientprotocol.com/rfds/session-fork), asked the
  event's question; the baseline's feed turns are real model turns.
- `proxy-fed-baseline`: as `native-fork`, but the feed turns are answered by the locally run llm-api-proxy built with the
  TEST-ONLY `manager-feed-poc` feature (crates/llm-api-proxy/src/manager_feed_poc.rs),
  so no feed reaches the provider. Anthropic Messages agents only.
- `--normalize` adds prefix normalization (crates/llm-api-proxy/src/manager_prefix_norm_poc.rs).

The agent runs under `llm-api-proxy raw-tls-mitm-launch` with its own login:

    ACP agent -> local llm-api-proxy (feed stage, prefix normalization) -> provider

Token figures are the agent's own: the `usage` of each `session/prompt` result
(input, cache read and cache write tokens; ACP's PromptResponse usage).

Nothing here reads, stores or prints a credential.

Usage:
  measure_manager_fork_acp.py run --agent claude-code-acp --mechanism native-fork [--normalize] \
      [--journal-entries N] --proxy-bin BIN --out DIR
  measure_manager_fork_acp.py report DIR...
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
from measure_manager_fork_agy import Acp  # noqa: E402
from measure_manager_fork_live import (  # noqa: E402
    ANTHROPIC_READ_SONNET_5_5,
    ANTHROPIC_WRITE_1H,
    CLAUDE_MODEL,
    EVENTS,
    FEED_MARKER,
    FEEDS_BETWEEN_EVENTS,
    PREAMBLE,
    SEED_ENTRIES,
    clean_env,
    event_question,
    journal_entry,
)

# How each agent is started over ACP and reaches its provider through the local
# proxy. Only claude-code-acp has a login on the measuring host; goose and opencode
# are listed so that a run with a provider configured needs no code change.
AGENTS: dict[str, dict[str, Any]] = {
    "claude-code-acp": {
        "argv": ["claude-code-acp"],
        "proxy": ["--route", "127.0.0.1=https://api.anthropic.com", "--inject-node-extra-ca",
                  "--inject-curl-ca", "--child-env-template", "ANTHROPIC_BASE_URL={mitm_url}"],
        "env": {"ANTHROPIC_MODEL": CLAUDE_MODEL},
        "proxy_agent": "claude",
    },
    "goose": {
        "argv": ["goose", "acp"],
        "proxy": ["--route", "127.0.0.1=https://api.anthropic.com", "--inject-curl-ca",
                  "--child-env-template", "ANTHROPIC_HOST={mitm_url}"],
        "env": {"GOOSE_PROVIDER": "anthropic", "GOOSE_MODEL": CLAUDE_MODEL},
        "proxy_agent": "goose",
    },
    "opencode": {
        "argv": ["opencode", "acp"],
        "proxy": ["--route", "127.0.0.1=https://api.anthropic.com", "--inject-node-extra-ca",
                  "--child-env-template", "ANTHROPIC_BASE_URL={mitm_url}"],
        "env": {},
        "proxy_agent": "opencode",
    },
    # OpenCode on a fleet account, through `ah opencode` (its relay to the fleet
    # proxy, `--account` pinned from --account-file), without the local proxy:
    # `ah`'s relay must not run inside another MITM. Usage is OpenCode's own
    # (each `session/prompt` result).
    "opencode-fleet": {
        "argv": ["ah", "opencode", "--home-isolation", "host", "--no-sandbox",
                 "{account}", "--", "acp"],
        "proxy": None,
        "env": {},
        "proxy_agent": "opencode",
    },
}
TURN_TIMEOUT = 300

# claude-agent-acp merges `_meta.claudeCode.options` into the Claude Agent SDK's
# options (acp-agent.js, 0.52.0). `strictMcpConfig` keeps the session to the MCP
# servers the client names (none): the operator's own user-level servers connect
# a few turns in and add their tools to the head of the prompt, which rewrites the
# whole cache once at a moment that differs from session to session (measured
# 2026-11-15: a continue-forward feed read 0 and wrote 43,897 tokens).
SESSION_META = {"claudeCode": {"options": {"strictMcpConfig": True}}}


class Run:
    def __init__(self, args: argparse.Namespace):
        self.args = args
        self.out = Path(args.out).resolve()
        self.work = self.out / "work"
        self.work.mkdir(parents=True, exist_ok=True)
        if not (self.work / ".git").exists():
            subprocess.run(["git", "init", "-q"], cwd=self.work, check=False)
        self.calls: list[dict[str, Any]] = []

    def start(self) -> None:
        spec = AGENTS[self.args.agent]
        env = clean_env()
        env.update(spec["env"])
        if self.args.mechanism == "proxy-fed-baseline":
            env["AH_TEST_MANAGER_FEED_MARKER"] = FEED_MARKER
            env["AH_TEST_MANAGER_FEED_LEDGER"] = str(self.out / "feed-ledger.jsonl")
        if self.args.normalize:
            env["AH_TEST_MANAGER_NORMALIZE"] = "1"
            env["AH_TEST_MANAGER_NORMALIZE_LEDGER"] = str(self.out / "normalize-ledger.jsonl")
            env["AH_TEST_MANAGER_NORMALIZE_STATE"] = str(self.out / "normalize-state.json")
        if spec["proxy"] is None:
            account = (["--account", Path(self.args.account_file).read_text().strip()]
                       if self.args.account_file else [])
            argv = [part for arg in spec["argv"]
                    for part in (account if arg == "{account}" else [arg])]
            self.proc = subprocess.Popen(argv, cwd=self.work, env=env, stdin=subprocess.PIPE,
                                         stdout=subprocess.PIPE,
                                         stderr=open(self.out / "agent-stderr.log", "wb"))
            self.acp = Acp(self.proc, self.out / "acp.log")
            init = self.acp.call("initialize", {"protocolVersion": 1, "clientCapabilities": {}},
                                 timeout=180)
            (self.out / "acp-initialize.json").write_text(json.dumps(init, indent=2))
            return
        command = [str(Path(self.args.proxy_bin).resolve()), "raw-tls-mitm-launch",
                   "--out-dir", str(self.out / "mitm"), "--origin", "192.0.2.1:443",
                   "--inherit-child-stdio", "--agent", spec["proxy_agent"], *spec["proxy"]]
        if self.args.request_log:
            command += ["--request-log", str(self.out / "requests.jsonl")]
        if self.args.plaintext_artifacts:
            command += ["--plaintext-artifacts"]
        command += ["--", *spec["argv"]]
        self.proc = subprocess.Popen(command, cwd=self.work, env=env, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE,
                                     stderr=open(self.out / "agent-stderr.log", "wb"))
        self.acp = Acp(self.proc, self.out / "acp.log")
        init = self.acp.call("initialize", {"protocolVersion": 1, "clientCapabilities": {}},
                             timeout=120)
        (self.out / "acp-initialize.json").write_text(json.dumps(init, indent=2))

    def turn(self, role: str, session: str, text: str, started: float | None = None) -> str:
        started = started or time.time()
        self.acp.text[session] = []
        result = self.acp.call("session/prompt",
                               {"sessionId": session, "prompt": [{"type": "text", "text": text}]},
                               timeout=TURN_TIMEOUT)
        reply = "".join(self.acp.text.get(session, []))
        usage = result.get("usage") or {}
        record = {"index": len(self.calls), "role": role, "session": session,
                  "wall_ms": int((time.time() - started) * 1000), "reply": reply,
                  "stop": result.get("stopReason"),
                  "input": int(usage.get("inputTokens") or 0),
                  "cache_read": int(usage.get("cachedReadTokens") or 0),
                  "cache_write": int(usage.get("cachedWriteTokens") or 0),
                  "output": int(usage.get("outputTokens") or 0), "usage": usage}
        self.calls.append(record)
        with open(self.out / "calls.jsonl", "a") as ledger:
            ledger.write(json.dumps(record) + "\n")
        print(f"  {role:10s} wall={record['wall_ms']}ms read={record['cache_read']} "
              f"write={record['cache_write']} input={record['input']} reply={reply[:60]!r}",
              flush=True)
        return reply

    def run(self) -> None:
        journal = [journal_entry(i) for i in range(1, self.args.journal_entries + 1)]
        next_entry = self.args.journal_entries + 1
        new = self.acp.call("session/new", {"cwd": str(self.work), "mcpServers": [],
                                            **self.session_meta()}, timeout=120)
        (self.out / "acp-session-new.json").write_text(json.dumps(new, indent=2))
        baseline = new["sessionId"]
        self.turn("baseline", baseline, "\n\n".join([PREAMBLE, "Journal:", *journal]))
        for event in range(EVENTS):
            if event:
                for _ in range(FEEDS_BETWEEN_EVENTS):
                    self.turn("feed", baseline, journal_entry(next_entry))
                    next_entry += 1
            if self.args.mechanism == "continue-forward":
                self.turn(f"event{event}", baseline, event_question(event))
                continue
            time.sleep(self.args.fork_delay)
            started = time.time()
            fork = self.acp.call("session/fork", {"sessionId": baseline, "cwd": str(self.work),
                                                  "mcpServers": [], **self.session_meta()},
                                 timeout=120)["sessionId"]
            self.turn(f"fork{event}", fork, event_question(event), started)

    def session_meta(self) -> dict[str, Any]:
        """The `_meta` of `session/new` and `session/fork`, for claude-code-acp."""
        return {"_meta": SESSION_META} if self.args.agent == "claude-code-acp" else {}

    def stop(self) -> None:
        try:
            self.proc.stdin.close()
            self.proc.wait(timeout=20)
        except Exception:  # noqa: BLE001 - best effort; the process is ours
            self.proc.terminate()


def cmd_run(args: argparse.Namespace) -> int:
    run = Run(args)
    mechanism = args.mechanism + ("+prefix-normalization" if args.normalize else "")
    meta = {"agent": args.agent, "mechanism": mechanism, "path": "local", "seed_entries": args.journal_entries,
            "events": EVENTS, "feeds_between": FEEDS_BETWEEN_EVENTS,
            "started": time.strftime("%Y-%m-%dT%H:%M:%S%z")}
    (run.out / "meta.json").write_text(json.dumps(meta, indent=2))
    print(f"run {mechanism} {args.agent} -> {run.out}", flush=True)
    status: dict[str, Any] = {"ok": False}
    try:
        run.start()
        run.run()
        status = {"ok": True, "calls": len(run.calls)}
    except Exception as error:  # noqa: BLE001 - reported in status.json
        status = {"ok": False, "error": f"{type(error).__name__}: {error}"[:2000],
                  "calls": len(run.calls)}
    finally:
        run.stop()
        (run.out / "status.json").write_text(json.dumps(status))
    print(f"status={status}", flush=True)
    return 0 if status["ok"] else 1


def summarize(run: Path) -> dict[str, Any]:
    meta = json.loads((run / "meta.json").read_text())
    calls = [json.loads(line) for line in (run / "calls.jsonl").read_text().splitlines()]
    events = [c for c in calls if c["role"].startswith(("fork", "event"))]
    upkeep = [c for c in calls if c not in events]

    def total(rows: list[dict[str, Any]], key: str) -> int:
        return sum(row.get(key) or 0 for row in rows)

    def equivalent(rows: list[dict[str, Any]]) -> float:
        return (total(rows, "input") + ANTHROPIC_WRITE_1H * total(rows, "cache_write")
                + ANTHROPIC_READ_SONNET_5_5 * total(rows, "cache_read"))

    prompt = total(events, "input") + total(events, "cache_read") + total(events, "cache_write")
    first = events[0] if events else {}
    return {"mechanism": meta.get("mechanism") or meta["option"], "agent": meta["agent"], "events": len(events),
            "event_read": total(events, "cache_read"), "event_write": total(events, "cache_write"),
            "event_uncached": total(events, "input"),
            "event_read_share": round(total(events, "cache_read") / max(prompt, 1), 3),
            "first_event": f"{first.get('cache_read')} / {first.get('cache_write')}",
            "upkeep_read": total(upkeep, "cache_read"), "upkeep_write": total(upkeep, "cache_write"),
            "equiv_events": round(equivalent(events)), "equiv_total": round(equivalent(calls)),
            "event_wall_ms_avg": int(total(events, "wall_ms") / max(len(events), 1))}


def cmd_report(args: argparse.Namespace) -> int:
    rows = [summarize(Path(run)) for run in args.runs]
    columns = list(rows[0].keys()) if rows else []
    print("| " + " | ".join(columns) + " |")
    print("|" + "---|" * len(columns))
    for row in rows:
        print("| " + " | ".join(str(row[c]) for c in columns) + " |")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    run = sub.add_parser("run")
    run.add_argument("--agent", choices=sorted(AGENTS), required=True)
    run.add_argument("--mechanism", choices=["continue-forward", "native-fork", "proxy-fed-baseline"],
                     required=True)
    run.add_argument("--normalize", action="store_true")
    run.add_argument("--journal-entries", type=int, default=SEED_ENTRIES,
                     help="journal entries the baseline is seeded with")
    run.add_argument("--proxy-bin", required=True)
    run.add_argument("--account-file", help="a file naming the fleet account (opencode-fleet)")
    run.add_argument("--out", required=True)
    run.add_argument("--request-log", action="store_true",
                     help="keep the proxy's request log (prompt bodies) in the run directory")
    run.add_argument("--fork-delay", type=float, default=0.0,
                     help="seconds to wait before each fork (cache-visibility experiments)")
    run.add_argument("--plaintext-artifacts", action="store_true",
                     help="keep each exchange's plaintext under the run's mitm/ directory")
    report = sub.add_parser("report")
    report.add_argument("runs", nargs="+")
    args = parser.parse_args()
    return cmd_run(args) if args.command == "run" else cmd_report(args)


if __name__ == "__main__":
    sys.exit(main())
