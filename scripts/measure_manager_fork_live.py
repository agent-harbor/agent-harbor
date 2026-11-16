#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Measure the Manager session mechanisms against a REAL provider (milestone M12).

Each mechanism serves one Manager journal and answers the same Manager events
(specs/Manager-Agent.md § How a Manager Session Is Made):

- `continue-forward`: the reference (operator, 2026-11-14). A baseline session is fed
  the journal with real turns, and answers each event itself as its next turn, with no
  fork. It reads the cache as well as any mechanism can, so every other mechanism is
  judged against it.
- `fresh-spawn`: a fresh `-p` session per event gets the preamble, the whole journal
  so far and the event, in one message.
- `native-fork`: a baseline fed with real turns (each feed answered by the model);
  each event is a fork of the baseline: Claude Code `--resume <id> --fork-session
  --no-session-persistence`, Codex `exec fork <id> --ephemeral`.
- `proxy-fed-baseline`: as `native-fork`, but the baseline's feed turns are answered by
  a locally run llm-api-proxy built with the TEST-ONLY `manager-feed-poc` feature
  (crates/llm-api-proxy/src/manager_feed_poc.rs), so no feed reaches the provider.
  `proxy-fed-baseline-warm` sends each feed with `max_tokens: 1` before answering it, so
  that the provider writes a cache entry. `proxy-fed-continue-forward` is
  `continue-forward` with proxy-answered feeds.
- `proxy-fed-baseline-prod`: the same flow on the PRODUCTION feed stage (FM-AREQ36,
  crates/llm-api-proxy/src/manager_feed.rs) of a stock proxy, launched as the Manager
  host launches it: `raw-tls-mitm-launch --manager-feed <ManagerFeedSpec JSON>`, role
  `baseline` for the baseline and its feeds and `fork` for each fork, one state
  directory per run (`<out>/feed-state`), the production fork margin. The stage
  answers every request of the baseline's own conversation (recognised by its
  `X-Claude-Code-Session-Id`, never by content) and warms a feed turn by itself when
  the next fork would fall outside the provider's lookback; its warm calls are read
  from each call's `<call>/mitm/synthesized-turns.jsonl`. Claude Code only.
- `session-file-reconstruction` and `session-file-seeding`: feeds appended to Claude
  Code's own session file (run_session_file).

`--normalize` adds prefix normalization on the local path: the same TEST-ONLY build
rewrites a fork's unstable prefix details back to its baseline's
(crates/llm-api-proxy/src/manager_prefix_norm_poc.rs). agy's in-process fork and rewind
are measured by scripts/measure_manager_fork_agy.py.

Paths:

- `fleet`: the agent runs under `ah <agent> --name <run name> --`, through the fleet
  LLM proxy and its account selection. The hub's `llm_usage` events of each launch are
  collected after the run (tools/usage_events.py beside the output, or --usage-reader).
- `local`: the agent runs under `llm-api-proxy raw-tls-mitm-launch`, which forwards to
  the provider with the agent's own login. Claude Code reaches it through
  ANTHROPIC_BASE_URL. Usage comes from the agent's own JSON output, which reports
  the provider's usage of every request.
- `fleet-local`: as `fleet`, `ah codex --account <name>`, but `ah` runs this
  script in place of Codex (`AH_CODEX_BINARY`), which starts the local proxy between
  Codex and `ah`'s relay:

      codex exec -> local llm-api-proxy (feed stage) -> ah relay -> fleet proxy -> ChatGPT

  `AH_CODEX_DISABLE_WEBSOCKETS=1` makes `ah` launch Codex on its HTTP-only ChatGPT
  provider (crates/ah-agents/src/codex.rs, `configure_no_websocket_provider`): the
  built-in provider speaks Responses over a WebSocket, which the feed stage does not
  read. Codex reaches the local proxy through HTTPS_PROXY, and trusts it through
  CODEX_CA_CERTIFICATE (`--inject-codex-ca`); the proxy reaches `ah`'s relay through
  the HTTPS_PROXY and CA `ah` prepared. `native-fork` on this path is the proxy-fed baseline's: the
  WebSocket transport sends deltas (`previous_response_id`), so the `fleet` native-fork row
  is a different wire. Usage comes from Codex's own `--json` output.

Nothing here reads, stores or prints a credential: the agents use their own logins, or
the fleet proxy's.

Usage:
  measure_manager_fork_live.py run --agent claude --mechanism native-fork --path fleet --out DIR
  measure_manager_fork_live.py report DIR...
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import shutil
import subprocess
import sys
import time
import uuid
from pathlib import Path
from typing import Any

FEED_MARKER = "MANAGER-JOURNAL-ENTRY"
SEED_ENTRIES = 12  # the default; --journal-entries sets a run's
EVENTS = 4
FEEDS_BETWEEN_EVENTS = 2
CLAUDE_MODEL = "claude-sonnet-5-5"

PREAMBLE = (
    "You are the Manager of a fleet of coding agents. You keep a journal of what the "
    "agents report. Journal entries arrive in messages marked "
    f"{FEED_MARKER}; reply to such a message with the single word: Noted. "
    "When asked a question, answer from the journal only, in at most two sentences. "
    "Never use tools, never read files, never run commands."
)

TASKS = [
    "auth-token-refresh", "ci-cache-eviction", "webui-session-list", "proxy-usage-feed",
    "macos-sandbox-eperm", "codex-fork-key", "agy-language-server", "tui-status-row",
    "fleet-archive-import", "anti-halt-detection",
]
STATES = ["started", "blocked", "needs review", "tests failing", "tests passing", "landed",
          "waiting for CI", "asked a question"]
DETAILS = [
    "The agent rebased onto agents and resolved two conflicts in the session store.",
    "Clippy reported an unused import after the refactor; the agent fixed it.",
    "The e2e suite timed out on the macOS runner; a retry is queued behind two jobs.",
    "The reviewer asked for a spec amendment before the code lands.",
    "The proxy returned 529 overloaded twice; the account selector switched accounts.",
    "A flaky snapshot test was quarantined with an issue filed in the specs repo.",
    "The agent measured a 41 percent cache-read share on the second fork.",
    "Disk on the build host dropped under ten gigabytes; the agent paused builds.",
    "The operator approved the milestone and asked for a report by the evening.",
    "Two agents edited the same file; the manager must decide which change wins.",
]


def journal_entry(index: int) -> str:
    """Journal entry `index` (1-based): deterministic, about 300 tokens."""
    rng = random.Random(index * 7919)
    task = TASKS[rng.randrange(len(TASKS))]
    state = STATES[rng.randrange(len(STATES))]
    lines = [f"{FEED_MARKER} {index:02d}: task {task} is {state}."]
    for _ in range(6):
        lines.append(DETAILS[rng.randrange(len(DETAILS))])
    lines.append(f"Elapsed on this task: {rng.randrange(5, 240)} minutes; "
                 f"commits: {rng.randrange(0, 9)}; open questions: {rng.randrange(0, 4)}.")
    return " ".join(lines)


EVENT_QUESTIONS = [
    "Event: an agent asks whether it may land now. Which tasks are blocked, per the journal?",
    "Event: CI finished. Which task most recently reported failing tests, and what is next?",
    "Event: the operator asks for a status. Which tasks have landed so far?",
    "Event: an agent reports low disk. Which journal entry first mentioned disk space?",
]


def event_question(event: int) -> str:
    return EVENT_QUESTIONS[event % len(EVENT_QUESTIONS)] + " Do not use tools."


# --------------------------------------------------------------------------- runners


class Runner:
    """Runs one agent invocation on a path and returns its parsed result."""

    def __init__(self, agent: str, path: str, mechanism: str, out: Path, args: argparse.Namespace):
        self.agent, self.path, self.mechanism, self.out, self.args = agent, path, mechanism, out, args
        self.work = out / "work"
        self.work.mkdir(parents=True, exist_ok=True)
        if not (self.work / ".git").exists():
            subprocess.run(["git", "init", "-q"], cwd=self.work, check=False)
        self.calls: list[dict[str, Any]] = []
        self.run_id = uuid.uuid4().hex[:8]

    def feed_spec(self, role: str, agent_args: list[str]) -> str | None:
        """The production feed stage's spec for one call of `proxy-fed-baseline-prod`, as
        the Manager host builds it (ah_domain_types::manager_feed_launch::to_feed_spec):
        role `fork` for a fork, else `baseline`; the conversation the call starts or
        resumes; the run's one state directory. None for every other mechanism."""
        if self.mechanism not in PROD_FED:
            return None
        conversation = next((agent_args[i + 1] for i, arg in enumerate(agent_args[:-1])
                             if arg in ("--session-id", "--resume")), None)
        if conversation is None:
            raise RuntimeError(f"{role}: no conversation in the agent arguments")
        state_dir = self.out / "feed-state"
        state_dir.mkdir(parents=True, exist_ok=True)
        return json.dumps({"role": "fork" if role.startswith("fork") else "baseline",
                           "baseline_conversation": conversation,
                           "state_dir": str(state_dir),
                           "fork_margin_blocks": PROD_FORK_MARGIN_BLOCKS})

    def wrapper(self, name: str, call_dir: Path,
                feed_spec: str | None = None) -> tuple[list[str], dict[str, str]]:
        env = clean_env()
        if self.path == "fleet-local":
            command, extra = self.fleet_local_wrapper(name, call_dir, feed_spec)
            return command, {**env, **extra}
        if self.path == "fleet":
            # The caller's own HOME: a resumed or forked session must find the
            # baseline's session file, which an isolated HOME per launch loses.
            pin = []
            if self.args.account_file:
                # One account for every launch of a run: the provider's cache is per
                # account, and the fleet proxy otherwise picks one per launch.
                pin = ["--account", Path(self.args.account_file).read_text().strip()]
            return ["ah", self.agent, "--name", name, "--home-isolation", "host",
                    "--no-sandbox", *pin, "--"], env
        proxy = self.args.proxy_bin
        command = [proxy, "raw-tls-mitm-launch", "--out-dir", str(call_dir / "mitm"),
                   "--origin", "192.0.2.1:443", "--inherit-child-stdio",
                   "--agent", self.agent]
        if self.args.shim:
            command += ["--shim", self.args.shim]
        if self.agent == "claude":
            command += ["--route", "127.0.0.1=https://api.anthropic.com",
                        "--inject-node-extra-ca", "--inject-curl-ca",
                        "--child-env-template", "ANTHROPIC_BASE_URL={mitm_url}"]
        else:
            raise SystemExit(f"local path not wired for {self.agent}")
        if feed_spec:
            command += ["--manager-feed", feed_spec]
        if self.mechanism in PROXY_FED:
            env["AH_TEST_MANAGER_FEED_MARKER"] = FEED_MARKER
            env["AH_TEST_MANAGER_FEED_LEDGER"] = str(self.out / "feed-ledger.jsonl")
            if self.mechanism == "proxy-fed-baseline-warm":
                env["AH_TEST_MANAGER_FEED_WARM"] = "1"
        if self.args.normalize:
            # Prefix normalization: one state file across the run's proxy processes stands
            # in for the one proxy instance that sees the baseline and its forks.
            env["AH_TEST_MANAGER_NORMALIZE"] = "1"
            env["AH_TEST_MANAGER_NORMALIZE_LEDGER"] = str(self.out / "normalize-ledger.jsonl")
            env["AH_TEST_MANAGER_NORMALIZE_STATE"] = str(self.out / "normalize-state.json")
        return command + ["--", self.agent], env

    def fleet_local_wrapper(self, name: str, call_dir: Path,
                            feed_spec: str | None) -> tuple[list[str], dict[str, str]]:
        """`ah <agent> --account` with this script as the agent (module docs, `fleet-local`)."""
        real = shutil.which(self.agent)
        if not real:
            raise SystemExit(f"{self.agent} is not on PATH")
        config = {"agent": self.agent, "binary": str(Path(real).resolve()), "proxy_bin": str(Path(self.args.proxy_bin).resolve()),
                  "call_dir": str(call_dir), "feed": self.mechanism in PROXY_FED,
                  "ledger": str(self.out / "feed-ledger.jsonl"), "normalize": self.args.normalize,
                  "normalize_ledger": str(self.out / "normalize-ledger.jsonl"),
                  "normalize_state": str(self.out / "normalize-state.json"),
                  "manager_feed": feed_spec}
        config_path = call_dir / "codex-shim.json"
        config_path.write_text(json.dumps(config, indent=2))
        shim = self.out / f"{self.agent}-shim.sh"
        if not shim.exists():
            shim.write_text(f"#!/bin/sh\nexec {sys.executable} {Path(__file__).resolve()} "
                            f"{self.agent}-inner \"$@\"\n")
            shim.chmod(0o755)
        # No `--account` by default: `ah codex` cannot name a fleet Codex account
        # (issues/2026-11-14-ah-codex-cannot-name-a-fleet-codex-account-and-ah-codex-disable-websockets-does-nothing-for-a-held-login.org),
        # so the hub picks one per launch, as it did for the fleet B row.
        pin = (["--account", Path(self.args.account_file).read_text().strip()]
               if self.args.account_file else [])
        if self.agent == "codex":
            env = {"AH_CODEX_BINARY": str(shim), "AH_CODEX_DISABLE_WEBSOCKETS": "1"}
        else:
            env = {"AH_CLAUDE_BINARY": str(shim)}
        env[CODEX_SHIM_CONFIG_ENV] = str(config_path)
        return ["ah", self.agent, "--name", name, "--home-isolation", "host", "--no-sandbox",
                *pin, "--"], env

    def call(self, role: str, agent_args: list[str]) -> dict[str, Any]:
        index = len(self.calls)
        name = f"mfp-{SHORT[self.mechanism]}-{self.agent}-{self.path}-{self.run_id}-{index:02d}-{role}".lower()
        call_dir = self.out / f"call-{index:02d}-{role}"
        call_dir.mkdir(parents=True, exist_ok=True)
        wrapper, env = self.wrapper(name, call_dir, self.feed_spec(role, agent_args))
        command = wrapper + agent_args
        started = time.time()
        with open(call_dir / "stdout.log", "wb") as stdout, open(call_dir / "stderr.log", "wb") as stderr:
            proc = subprocess.run(command, cwd=self.work, env=env, stdout=stdout, stderr=stderr,
                                  timeout=self.args.call_timeout, check=False)
        wall_ms = int((time.time() - started) * 1000)
        result = parse_agent_output(self.agent, (call_dir / "stdout.log").read_text(errors="replace"))
        record = {"index": index, "role": role, "name": name, "exit": proc.returncode,
                  "wall_ms": wall_ms, "started_ms": int(started * 1000), **result}
        self.calls.append(record)
        with open(self.out / "calls.jsonl", "a") as ledger:
            ledger.write(json.dumps(record) + "\n")
        print(f"  {role:10s} exit={proc.returncode} wall={wall_ms}ms "
              f"read={record.get('cache_read')} write={record.get('cache_write')} "
              f"input={record.get('input')} reply={str(record.get('reply'))[:60]!r}", flush=True)
        if proc.returncode != 0:
            raise RuntimeError(f"{role} failed (exit {proc.returncode}); see {call_dir}")
        return record


CODEX_SHIM_CONFIG_ENV = "MFP_CODEX_SHIM_CONFIG"
CHATGPT = "https://chatgpt.com"
SHIM_PROVIDER = "mfp_chatgpt_http"


def cmd_codex_inner(argv: list[str]) -> int:
    """Run as Codex by `ah` (`fleet-local`): Codex under the local proxy.

    Records which transport `ah` chose (the HTTP-only provider and the disabled
    WebSocket features; variable names and auth.json keys only, never a value) in
    the call's transport.json. The feed stage cannot read the WebSocket transport,
    so when `ah` did not choose the HTTP-only provider the shim chooses an
    equivalent one."""
    config = json.loads(Path(os.environ[CODEX_SHIM_CONFIG_ENV]).read_text())
    if not argv or argv[0] in ("--version", "-V", "--help", "-h"):
        os.execv(config["binary"], [config["binary"], *argv])
    call_dir = Path(config["call_dir"])
    joined = " ".join(argv)
    transport = {"http_provider": "model_provider=\"agent_harbor_openai_http\"" in joined,
                 "websockets_disabled": "responses_websockets" in argv and "responses_websockets_v2" in argv,
                 "account_id_env": "AH_CODEX_CHATGPT_ACCOUNT_ID" in os.environ,
                 "subcommand": next((a for a in argv if a in ("exec", "resume", "fork")), None),
                 # Names only: which credential variables and auth file ah prepared.
                 "env_names": sorted(k for k in os.environ if any(t in k for t in ("OPENAI", "CODEX", "CHATGPT"))),
                 "codex_home": "CODEX_HOME" in os.environ,
                 "relay_env": sorted(k for k in ("HTTPS_PROXY", "https_proxy", "SSL_CERT_FILE") if k in os.environ)}
    auth = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex") / "auth.json"
    try:
        login = json.loads(auth.read_text())
        transport["auth_json_keys"] = sorted(login.keys())
        # Which ChatGPT account served the call, as a short hash only: the fleet
        # proxy keeps a conversation's continuations on the account that served
        # it (decision Q119), and this shows that it did.
        account = (login.get("tokens") or {}).get("account_id") or login.get("chatgpt_account_id") or ""
        transport["account_hash"] = hashlib.sha256(account.encode()).hexdigest()[:10] if account else None
    except (OSError, ValueError, AttributeError):
        transport["auth_json_keys"] = None
        transport["account_hash"] = None
    (call_dir / "transport.json").write_text(json.dumps(transport, indent=2))
    # `ah` adds its HTTP-only provider only when it can read a ChatGPT access token
    # from the auth.json it reads; for a login the fleet holds it does not (measured
    # 2026-11-14, codex 0.167.1), and Codex would fall back to the WebSocket. Then the
    # shim selects the equivalent provider itself: a custom provider never uses the
    # WebSocket (`supports_websockets` defaults to false), and `requires_openai_auth`
    # makes Codex send the auth.json login, which the fleet proxy replaces.
    if not transport["http_provider"]:
        argv = ["-c", f"model_providers.{SHIM_PROVIDER}={{ name = \"MFP ChatGPT HTTP\", "
                f"base_url = \"{CHATGPT}/backend-api/codex\", wire_api = \"responses\", "
                "requires_openai_auth = true }",
                "-c", f"model_provider=\"{SHIM_PROVIDER}\"", *argv]
    transport["provider"] = "ah" if transport["http_provider"] else SHIM_PROVIDER
    (call_dir / "transport.json").write_text(json.dumps(transport, indent=2))
    env = dict(os.environ)
    shim_env(env, config)
    # The relay's CA: `ah` hands it to Codex as CODEX_CA_CERTIFICATE (the MITM
    # replaces that with its own CA for the child), and to other agents as SSL_CERT_FILE.
    relay_ca = os.environ.get("SSL_CERT_FILE") or os.environ.get("CODEX_CA_CERTIFICATE", "")
    command = [config["proxy_bin"], "raw-tls-mitm-launch", "--out-dir", str(call_dir / "mitm"),
               "--origin", "192.0.2.1:443", "--inherit-child-stdio", "--agent", "codex",
               "--inject-codex-ca", "--route", f"chatgpt.com={CHATGPT}"]
    if relay_ca:
        command += ["--upstream-ca-cert", relay_ca]
    for assignment in ("HTTPS_PROXY=http://{mitm_addr}", "https_proxy=http://{mitm_addr}",
                       "NO_PROXY=localhost,127.0.0.1,::1", "no_proxy=localhost,127.0.0.1,::1"):
        command += ["--child-env-template", assignment]
    command += ["--", config["binary"], *argv]
    os.execve(command[0], command, env)
    return 0  # not reached


def cmd_claude_inner(argv: list[str]) -> int:
    """Run as Claude Code by `ah` (`fleet-local`): Claude Code under the local proxy.

    `ah` points Claude Code at its relay with HTTPS_PROXY and the relay's CA with
    NODE_EXTRA_CA_CERTS. The local proxy takes Claude Code's requests on
    ANTHROPIC_BASE_URL, applies the feed stage and prefix normalization, and
    forwards to api.anthropic.com through that relay, so every mechanism runs on
    the account `ah` pinned and the request bodies are captured
    (`<call>/mitm/requests.jsonl`)."""
    config = json.loads(Path(os.environ[CODEX_SHIM_CONFIG_ENV]).read_text())
    if not argv or argv[0] in ("--version", "-v", "--help", "-h"):
        os.execv(config["binary"], [config["binary"], *argv])
    env = dict(os.environ)
    shim_env(env, config)
    relay_ca = os.environ.get("NODE_EXTRA_CA_CERTS") or os.environ.get("SSL_CERT_FILE", "")
    command = [config["proxy_bin"], "raw-tls-mitm-launch", "--out-dir", str(Path(config["call_dir"]) / "mitm"),
               "--origin", "192.0.2.1:443", "--inherit-child-stdio", "--agent", "claude",
               "--route", "127.0.0.1=https://api.anthropic.com", "--inject-node-extra-ca",
               "--inject-curl-ca", "--child-env-template", "ANTHROPIC_BASE_URL={mitm_url}"]
    if relay_ca:
        command += ["--upstream-ca-cert", relay_ca]
    if config.get("manager_feed"):
        command += ["--manager-feed", config["manager_feed"]]
    command += ["--", config["binary"], *argv]
    os.execve(command[0], command, env)
    return 0  # not reached


def shim_env(env: dict[str, str], config: dict[str, Any]) -> None:
    """The test-only stages' variables for the proxy a shim starts."""
    if config["feed"]:
        env["AH_TEST_MANAGER_FEED_MARKER"] = FEED_MARKER
        env["AH_TEST_MANAGER_FEED_LEDGER"] = config["ledger"]
    if config.get("normalize"):
        # One state file across the run's proxy processes stands in for the one
        # proxy instance that sees the baseline and all its forks.
        env["AH_TEST_MANAGER_NORMALIZE"] = "1"
        env["AH_TEST_MANAGER_NORMALIZE_LEDGER"] = config["normalize_ledger"]
        env["AH_TEST_MANAGER_NORMALIZE_STATE"] = config["normalize_state"]


# Variables a parent session leaks into its children: its own proxy relay and CA,
# its Claude Code session identity, provider overrides and Agent Harbor session
# context. A Manager host would not pass them, and a child Claude Code that
# inherits `CLAUDE_CODE_SESSION_ID` or `HTTPS_PROXY` is not the agent under test.
LEAKED_PREFIXES = ("CLAUDE_CODE_", "ANTHROPIC_", "AH_", "CODEX_")
LEAKED_NAMES = {"HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY",
                "all_proxy", "NO_PROXY", "no_proxy", "NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE",
                "CURL_CA_BUNDLE", "NODE_OPTIONS", "CLAUDECODE"}


def clean_env() -> dict[str, str]:
    return {key: value for key, value in os.environ.items()
            if key not in LEAKED_NAMES and not key.startswith(LEAKED_PREFIXES)}


def parse_agent_output(agent: str, text: str) -> dict[str, Any]:
    """The agent's own report of its run: per-request provider usage and the reply."""
    if agent == "claude":
        for line in reversed(text.splitlines()):
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                data = json.loads(line)
            except json.JSONDecodeError:
                continue
            if data.get("type") != "result" and "session_id" not in data:
                continue
            requests = [
                {"input": it.get("input_tokens"), "cache_read": it.get("cache_read_input_tokens"),
                 "cache_write": it.get("cache_creation_input_tokens"), "output": it.get("output_tokens")}
                for it in (data.get("usage") or {}).get("iterations") or []
            ]
            usage = data.get("usage") or {}
            return {"session_id": data.get("session_id"), "reply": data.get("result"),
                    "agent_ms": data.get("duration_ms"), "api_ms": data.get("duration_api_ms"),
                    "input": usage.get("input_tokens"),
                    "cache_read": usage.get("cache_read_input_tokens"),
                    "cache_write": usage.get("cache_creation_input_tokens"),
                    "output": usage.get("output_tokens"), "requests": requests,
                    "cost_usd": data.get("total_cost_usd")}
        return {"parse_error": "no claude result object"}
    if agent == "codex":
        thread, reply, turns = None, None, []
        for line in text.splitlines():
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            kind = event.get("type")
            if kind == "thread.started":
                thread = event.get("thread_id")
            elif kind == "item.completed" and (event.get("item") or {}).get("type") == "agent_message":
                reply = event["item"].get("text")
            elif kind == "turn.completed":
                turns.append(event.get("usage") or {})
        total_input = sum(t.get("input_tokens") or 0 for t in turns)
        cached = sum(t.get("cached_input_tokens") or 0 for t in turns)
        return {"session_id": thread, "reply": reply, "input": total_input - cached,
                "cache_read": cached, "cache_write": None,
                "prompt_tokens": total_input,
                "output": sum(t.get("output_tokens") or 0 for t in turns), "requests": turns}
    raise SystemExit(f"unknown agent {agent}")


# --------------------------------------------------------------------------- mechanisms

MECHANISMS = ["continue-forward", "proxy-fed-continue-forward", "fresh-spawn", "native-fork",
              "proxy-fed-baseline", "proxy-fed-baseline-warm", "proxy-fed-baseline-prod",
              "session-file-reconstruction", "session-file-seeding"]
# The TEST-ONLY `manager-feed-poc` stage's mechanisms.
PROXY_FED = ("proxy-fed-baseline", "proxy-fed-baseline-warm", "proxy-fed-continue-forward")
# The production stage's (`--manager-feed`).
PROD_FED = ("proxy-fed-baseline-prod",)
# ah_domain_types::manager_feed::DEFAULT_FORK_MARGIN_BLOCKS, which the Manager host
# always passes.
PROD_FORK_MARGIN_BLOCKS = 5
# Short forms for run and session names, which the hub limits in length.
SHORT = {"continue-forward": "cf", "proxy-fed-continue-forward": "pcf", "fresh-spawn": "fs",
         "native-fork": "nf", "proxy-fed-baseline": "pf", "proxy-fed-baseline-warm": "pfw",
         "proxy-fed-baseline-prod": "pfp",
         "session-file-reconstruction": "sfr", "session-file-seeding": "sfs"}


def claude_args(prompt: str, *extra: str) -> list[str]:
    return ["-p", prompt, "--output-format", "json", "--model", CLAUDE_MODEL, *extra]


def codex_args(sub: list[str], prompt: str) -> list[str]:
    return ["exec", *sub, "--json", "--skip-git-repo-check", prompt]


def run_mechanism(runner: Runner) -> None:
    agent, mechanism = runner.agent, runner.mechanism
    seed_entries = runner.args.journal_entries
    journal = [journal_entry(i) for i in range(1, seed_entries + 1)]
    next_entry = seed_entries + 1
    if mechanism == "fresh-spawn":
        for event in range(EVENTS):
            if event:
                for _ in range(FEEDS_BETWEEN_EVENTS):
                    journal.append(journal_entry(next_entry))
                    next_entry += 1
            prompt = "\n\n".join([PREAMBLE, "Journal:", *journal, event_question(event)])
            if agent == "claude":
                runner.call(f"event{event}", claude_args(prompt, "--no-session-persistence"))
            else:
                runner.call(f"event{event}", codex_args(["--ephemeral", "--sandbox", "read-only"], prompt))
        return
    if mechanism.startswith("session-file"):
        run_session_file(runner, journal, next_entry, seed_in_file=mechanism == "session-file-seeding")
        return
    # The rest: a baseline fed the journal; each event is a fork of it, or, continuing
    # forward, the baseline's own next turn.
    forward = mechanism.endswith("continue-forward")
    seed = "\n\n".join([PREAMBLE, "Journal:", *journal])
    if agent == "claude":
        session = str(uuid.uuid4())
        runner.call("baseline", claude_args(seed, "--session-id", session))
    else:
        base = runner.call("baseline", codex_args(["--sandbox", "read-only"], seed))
        session = base["session_id"]
    for event in range(EVENTS):
        if event:
            for _ in range(FEEDS_BETWEEN_EVENTS):
                entry = journal_entry(next_entry)
                next_entry += 1
                if agent == "claude":
                    runner.call("feed", claude_args(entry, "--resume", session))
                else:
                    runner.call("feed", codex_args(["resume", session], entry))
        question = event_question(event)
        if forward:
            # The event becomes part of the baseline's conversation, as an
            # interactive Manager session's would.
            if agent == "claude":
                runner.call(f"event{event}", claude_args(question, "--resume", session))
            else:
                runner.call(f"event{event}", codex_args(["resume", session], question))
        elif agent == "claude":
            runner.call(f"fork{event}", claude_args(question, "--resume", session, "--fork-session",
                                                    "--no-session-persistence"))
        else:
            runner.call(f"fork{event}", codex_args(["fork", session, "--ephemeral"], question))


def claude_session_file(work: Path, session: str) -> Path:
    """Claude Code's session file for `session` started in `work`: under
    ~/.claude/projects/, in a directory named after the working directory with
    every character outside [A-Za-z0-9] replaced by `-`."""
    name = "".join(c if c.isalnum() else "-" for c in str(work))
    return Path.home() / ".claude" / "projects" / name / f"{session}.jsonl"


def append_fed_turn(path: Path, entry: str) -> None:
    """The session-file mechanisms' feed: append one journal entry to the baseline's own session
    file as a user turn with the fixed reply, without a model call.

    The two entries are cloned from the file's own records, so every field the
    agent writes is present: the user entry from the last user prompt, the reply
    from the last assistant text entry. Each clone gets a new uuid and is chained
    to the previous record by `parentUuid`, as the agent chains its own turns."""
    rows = [json.loads(line) for line in path.read_text().splitlines() if line.strip()]
    chained = [r for r in rows if r.get("uuid")]
    user = next(r for r in reversed(rows) if r.get("type") == "user"
                and isinstance((r.get("message") or {}).get("content"), str))
    reply = next(r for r in reversed(rows) if r.get("type") == "assistant"
                 and any(b.get("type") == "text" for b in r["message"]["content"]))
    now = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime())
    user = json.loads(json.dumps(user))
    user.update(uuid=str(uuid.uuid4()), parentUuid=chained[-1]["uuid"], timestamp=now,
                promptId=str(uuid.uuid4()))
    user["message"]["content"] = entry
    if isinstance(user.get("turnPosition"), dict):
        user["turnPosition"]["turnIndex"] = int(user["turnPosition"].get("turnIndex") or 0) + 1
    reply = json.loads(json.dumps(reply))
    reply.update(uuid=str(uuid.uuid4()), parentUuid=user["uuid"], timestamp=now,
                 requestId=f"req_mfp_{uuid.uuid4().hex[:20]}")
    reply.pop("requestRef", None)
    reply["message"]["id"] = f"msg_mfp_{uuid.uuid4().hex[:20]}"
    reply["message"]["content"] = [{"type": "text", "text": "Noted."}]
    with open(path, "a") as session_file:
        session_file.write(json.dumps(user) + "\n" + json.dumps(reply) + "\n")


def run_session_file(runner: Runner, journal: list[str], next_entry: int, seed_in_file: bool) -> None:
    """Session-file reconstruction, on the agent's own file: the baseline is one real turn, which
    makes Claude Code write its session file with its own environment records;
    each feed is appended to that file (append_fed_turn), at no token cost; each
    event is a process fork of the file, as in B.

    `seed_in_file` (session-file seeding): the real turn carries only the preamble, and the
    journal itself is appended to the file as one fed turn. Claude Code encodes
    its environment message differently in a session's first request than in a
    resume (specs/Manager-Agent.md § Prefix normalization), so a seed sent in the first request is
    written to the cache once there and once more by the first fork. With the
    seed in the file, only resumes carry it, and the first fork writes it once."""
    if runner.agent != "claude":
        raise SystemExit("the session-file mechanisms are wired for Claude Code only")
    session = str(uuid.uuid4())
    first = PREAMBLE if seed_in_file else "\n\n".join([PREAMBLE, "Journal:", *journal])
    runner.call("baseline", claude_args(first, "--session-id", session))
    path = claude_session_file(runner.work, session)
    if not path.exists():
        raise RuntimeError(f"the baseline wrote no session file at {path}")
    if seed_in_file:
        append_fed_turn(path, "\n\n".join(["Journal:", *journal]))
    for event in range(EVENTS):
        if event:
            for _ in range(FEEDS_BETWEEN_EVENTS):
                append_fed_turn(path, journal_entry(next_entry))
                next_entry += 1
        runner.call(f"fork{event}", claude_args(event_question(event), "--resume", session,
                                                "--fork-session", "--no-session-persistence"))


def cmd_run(args: argparse.Namespace) -> int:
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    runner = Runner(args.agent, args.path, args.mechanism, out, args)
    mechanism = args.mechanism + ("+prefix-normalization" if args.normalize else "")
    meta = {"agent": args.agent, "mechanism": mechanism, "path": args.path, "run_id": runner.run_id,
            "seed_entries": args.journal_entries, "events": EVENTS, "feeds_between": FEEDS_BETWEEN_EVENTS,
            "started": time.strftime("%Y-%m-%dT%H:%M:%S%z")}
    (out / "meta.json").write_text(json.dumps(meta, indent=2))
    print(f"run {mechanism} {args.agent} {args.path} -> {out}", flush=True)
    try:
        run_mechanism(runner)
    except (RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"FAILED: {error}", flush=True)
        return 1
    return 0


# Anthropic price multipliers relative to base input, Sonnet 5.5, 1-hour cache writes
# (Claude Code writes `ephemeral_1h`): specs/3rd-Party-Agents/Prompt-Caching.md, the
# provider table, citing https://docs.anthropic.com/en/docs/build-with-claude/prompt-caching.
ANTHROPIC_WRITE_1H = 2.0
ANTHROPIC_READ_SONNET_5_5 = 0.05
# OpenAI: cached input at 0.1x of input on the GPT-5 family, and no cache-write
# charge (https://openai.com/api/pricing/). Codex reports no cache writes.
OPENAI_READ = 0.1
OPENAI_WRITE = 0.0


def codex_per_call(calls: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Codex reports a resumed or forked thread's usage cumulatively: a resume
    continues the thread's totals and a fork starts from its parent's. Return each
    call's own share: a baseline or feed call minus the baseline thread's total before
    it, a fork minus the total of the thread it was forked from."""
    keys = ("cache_read", "input", "output", "prompt_tokens")
    thread = dict.fromkeys(keys, 0)
    result = []
    for call in calls:
        own = dict(call)
        for key in keys:
            own[key] = (call.get(key) or 0) - thread[key]
        if not call["role"].startswith("fork"):
            thread = {key: call.get(key) or 0 for key in keys}
        result.append(own)
    return result


def fed_upstream(call: dict[str, Any]) -> bool:
    """Whether the agent reports provider usage for a call (Codex: `prompt_tokens`,
    Claude Code: input and cache tokens). A feed a stage answered reports none."""
    return any(call.get(key) for key in ("prompt_tokens", "input", "cache_read", "cache_write"))


def summarize(run: Path) -> dict[str, Any]:
    meta = json.loads((run / "meta.json").read_text())
    calls = [json.loads(line) for line in (run / "calls.jsonl").read_text().splitlines()]
    mechanism = meta.get("mechanism") or meta["option"]
    if meta["agent"] == "codex" and mechanism not in ("fresh-spawn", "A"):
        calls = codex_per_call(calls)
    def total(rows: list[dict[str, Any]], key: str) -> int:
        return sum(row.get(key) or 0 for row in rows)
    events = [c for c in calls if c["role"].startswith(("fork", "event"))]
    upkeep = [c for c in calls if not c["role"].startswith(("fork", "event"))]
    warm = []
    ledger = run / "feed-ledger.jsonl"
    if ledger.exists():
        warm = [json.loads(line).get("warm_call") or {} for line in ledger.read_text().splitlines()]
        warm = [w.get("usage") or {} for w in warm if w]
    # The production stage's ledger, one per call's proxy: its warm calls.
    for stage_ledger in sorted(run.glob("call-*/mitm/synthesized-turns.jsonl")):
        for line in stage_ledger.read_text().splitlines():
            record = json.loads(line)
            if record.get("kind") == "manager_feed_turn" and (record.get("warm_call") or {}).get("usage"):
                warm.append(record["warm_call"]["usage"])
    write_price, read_price = ((OPENAI_WRITE, OPENAI_READ) if meta["agent"] == "codex"
                               else (ANTHROPIC_WRITE_1H, ANTHROPIC_READ_SONNET_5_5))
    def equivalent(rows: list[dict[str, Any]], extra: list[dict[str, Any]]) -> float:
        value = sum((r.get("input") or 0) + write_price * (r.get("cache_write") or 0)
                    + read_price * (r.get("cache_read") or 0) for r in rows)
        value += sum((w.get("input_tokens") or 0)
                     + ANTHROPIC_WRITE_1H * (w.get("cache_creation_input_tokens") or 0)
                     + ANTHROPIC_READ_SONNET_5_5 * (w.get("cache_read_input_tokens") or 0)
                     for w in extra)
        return value
    return {
        "mechanism": mechanism, "journal": meta.get("seed_entries"),
        **{k: meta[k] for k in ("agent", "path")},
        "upkeep_input": total(upkeep, "input"),
        # Feed calls the agent reports no model usage for: answered by a feed stage.
        "fed_locally": len([c for c in upkeep if c["role"] == "feed" and not fed_upstream(c)]),
        "events": len(events),
        "event_read": total(events, "cache_read"), "event_write": total(events, "cache_write"),
        "event_input": total(events, "input"),
        "event_wall_ms_avg": int(total(events, "wall_ms") / max(len(events), 1)),
        "event_read_share": round(total(events, "cache_read")
                                  / max(total(events, "cache_read") + total(events, "cache_write")
                                        + total(events, "input"), 1), 3),
        "upkeep_calls": len(upkeep), "upkeep_read": total(upkeep, "cache_read"),
        "upkeep_write": total(upkeep, "cache_write"),
        "warm_calls": len(warm),
        "warm_read": sum(w.get("cache_read_input_tokens") or 0 for w in warm),
        "warm_write": sum(w.get("cache_creation_input_tokens") or 0 for w in warm),
        "equiv_events": round(equivalent(events, [])),
        "equiv_per_event": round(equivalent(events, []) / max(len(events), 1)),
        "equiv_total": round(equivalent(calls, warm)),
    }


def cmd_report(args: argparse.Namespace) -> int:
    rows = [summarize(Path(run)) for run in args.runs]
    columns = list(rows[0].keys()) if rows else []
    print("| " + " | ".join(columns) + " |")
    print("|" + "---|" * len(columns))
    for row in rows:
        print("| " + " | ".join(str(row[c]) for c in columns) + " |")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    run = sub.add_parser("run")
    run.add_argument("--agent", choices=["claude", "codex"], required=True)
    run.add_argument("--mechanism", choices=MECHANISMS, required=True)
    run.add_argument("--journal-entries", type=int, default=SEED_ENTRIES,
                     help="journal entries in the seed (12; about 200 is production-sized)")
    run.add_argument("--path", choices=["fleet", "local", "fleet-local"], required=True)
    run.add_argument("--out", required=True)
    run.add_argument("--proxy-bin", default="target/debug/llm-api-proxy")
    run.add_argument("--shim", default=None)
    run.add_argument("--call-timeout", type=int, default=600)
    run.add_argument("--normalize", action="store_true",
                     help="local path: the proxy's prefix normalization (manager-feed-poc build)")
    run.add_argument("--account-file", default=None,
                     help="fleet path: a file naming the account every launch uses (never printed)")
    report = sub.add_parser("report")
    report.add_argument("runs", nargs="+")
    if sys.argv[1:2] == ["codex-inner"]:
        return cmd_codex_inner(sys.argv[2:])
    if sys.argv[1:2] == ["claude-inner"]:
        return cmd_claude_inner(sys.argv[2:])
    args = parser.parse_args()
    if args.command == "report":
        return cmd_report(args)
    if args.command == "run":
        if args.mechanism in PROXY_FED and args.path == "fleet":
            parser.error("the proxy-fed mechanisms need the local proxy: path local or fleet-local (the feed stage is test-only)")
        if args.mechanism in PROD_FED and (args.path == "fleet" or args.agent != "claude"):
            parser.error("proxy-fed-baseline-prod runs Claude Code under a local stock proxy: path local or fleet-local")
        if args.normalize and args.path == "fleet":
            parser.error("--normalize needs the local proxy: path local or fleet-local (the stage is test-only)")
        return cmd_run(args)
    return 2


if __name__ == "__main__":
    sys.exit(main())
