#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Measure agy's (Antigravity's) Manager mechanisms against the REAL provider
(milestone M12; specs/Manager-Agent.md, How a Manager Session Is Made: agy in-process
fork, agy rewind, fresh spawn and prefix normalization).

One `agy acp` instance holds a baseline conversation fed the Manager journal (the
same journal and events as scripts/measure_manager_fork_live.py), and every event
is answered in one of two modes:

- `agy-fork` (agy in-process fork): the language server's `ForkConversation` copies the baseline, the copy
  is opened with ACP `session/load` and asked the event's question, and is then
  deleted (`DeleteCascadeTrajectory`).
- `continue-forward`: the reference; the baseline answers each event as its own next
  turn and keeps it (specs/Manager-Agent.md § Continue forward).
- `agy-rewind`: the baseline itself is asked, then rolled back to the step before
  the question (`RevertToCascadeStep`, `conversationOnly`).

`--normalize` adds prefix normalization: the locally run proxy, built with the TEST-ONLY
`manager-feed-poc` feature, rewrites a fork's `Conversation ID` back to the
baseline's (crates/llm-api-proxy/src/manager_prefix_norm_poc.rs).

How agy reaches the provider. The run is launched as `ah agy --account <name>`,
so agy runs with the account Agent Harbor selected for it, through the fleet
proxy, with a held login (the fleet proxy puts the credential in). `ah` runs this
script in place of agy (`AH_ANTIGRAVITY_BINARY`), inside the HOME, relay and CA
it prepared. The script then starts the local proxy, whose upstream is the
Cloud Code endpoint reached through `ah`'s relay, and agy with
`--cloud_code_endpoint` pointing at the local proxy:

    agy acp -> local llm-api-proxy (prefix normalization) -> ah relay -> fleet proxy -> Cloud Code

Usage figures are agy's own: every model step of a conversation's trajectory
(`GetCascadeTrajectory`) carries the provider's `ModelUsageStats` (input, cache
read and cache write tokens), and each step is counted once, by its response ID,
across the baseline and its forks.

Nothing here reads, stores or prints a credential. The account name is read from
a file and passed to `ah` only.

Usage:
  measure_manager_fork_agy.py run --mechanism agy-fork [--normalize] --account-file F --out DIR
  measure_manager_fork_agy.py run --mechanism fresh-spawn --account-file F --proxy-bin BIN --out DIR
  measure_manager_fork_agy.py report DIR...
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
from measure_manager_fork_live import (  # noqa: E402
    EVENTS,
    FEEDS_BETWEEN_EVENTS,
    PREAMBLE,
    SEED_ENTRIES,
    event_question,
    journal_entry,
)

CLOUD_CODE = "https://daily-cloudcode-pa.googleapis.com"
CONFIG_ENV = "MFP_AGY_CONFIG"
TURN_TIMEOUT = 300
PORT_LINE = "Language server listening on random port at "


# --------------------------------------------------------------------------- outer


def find_usage(value: Any) -> dict[str, Any] | None:
    """The first object in agy's print-mode JSON that carries token counts."""
    if isinstance(value, dict):
        if any(k in value for k in ("cache_read_tokens", "cacheReadTokens", "input_tokens", "inputTokens")):
            return value
        for child in value.values():
            found = find_usage(child)
            if found is not None:
                return found
    elif isinstance(value, list):
        for child in value:
            found = find_usage(child)
            if found is not None:
                return found
    return None


def usage_field(usage: dict[str, Any], *names: str) -> int:
    return next((int(usage[n] or 0) for n in names if n in usage), 0)


def cmd_run_spawn(args: argparse.Namespace) -> int:
    """Fresh spawn: one `agy -p` process per event, launched through `ah` with the
    account pinned. The prompt is the preamble, the whole journal so far and the
    event, as in measure_manager_fork_live.py's fresh spawn. agy's JSON result
    reports the provider's usage; no local proxy is needed."""
    out = Path(args.out).resolve()
    (out / "work").mkdir(parents=True, exist_ok=True)
    account = Path(args.account_file).read_text().strip()
    journal = [journal_entry(i) for i in range(1, args.journal_entries + 1)]
    next_entry = args.journal_entries + 1
    meta = {"agent": "agy", "mechanism": "fresh-spawn", "path": "fleet", "seed_entries": args.journal_entries,
            "events": EVENTS, "feeds_between": FEEDS_BETWEEN_EVENTS, "model": args.model,
            "started": time.strftime("%Y-%m-%dT%H:%M:%S%z")}
    (out / "meta.json").write_text(json.dumps(meta, indent=2))
    print(f"run A agy -> {out}", flush=True)
    for event in range(EVENTS):
        if event:
            for _ in range(FEEDS_BETWEEN_EVENTS):
                journal.append(journal_entry(next_entry))
                next_entry += 1
        prompt = "\n\n".join([PREAMBLE, "Journal:", *journal, event_question(event)])
        extra = ["--model", args.model] if args.model else []
        name = f"mfp-a-agy-{int(time.time())}-{event}"
        started = time.time()
        with open(out / f"event{event}.stdout.json", "wb") as stdout, \
                open(out / f"event{event}.stderr.log", "wb") as stderr:
            proc = subprocess.run(["ah", "agy", "--name", name, "--account", account,
                                   "--home-isolation", "host", "--no-sandbox", "--",
                                   "-p", prompt, "--output-format", "json", *extra],
                                  cwd=out / "work", stdout=stdout, stderr=stderr,
                                  stdin=subprocess.DEVNULL, timeout=TURN_TIMEOUT, check=False)
        wall_ms = int((time.time() - started) * 1000)
        text = (out / f"event{event}.stdout.json").read_text(errors="replace")
        start = text.find("{")
        data = json.loads(text[start:]) if start >= 0 else {}
        usage = find_usage(data) or {}
        read = usage_field(usage, "cache_read_tokens", "cacheReadTokens", "cache_read_input_tokens")
        write = usage_field(usage, "cache_write_tokens", "cacheWriteTokens", "cache_creation_input_tokens")
        inp = usage_field(usage, "input_tokens", "inputTokens")
        record = {"index": event, "role": f"event{event}", "exit": proc.returncode, "wall_ms": wall_ms,
                  "reply": str(data.get("result") or data.get("response") or "")[:200],
                  # As in ACP's usage, agy's input count is taken as the uncached
                  # part; the raw usage object is kept to check that reading.
                  "input": inp, "cache_read": read, "cache_write": write,
                  "prompt_tokens": inp + read + write, "models": [str(args.model)], "usage": usage}
        with open(out / "calls.jsonl", "a") as ledger:
            ledger.write(json.dumps(record) + "\n")
        print(f"  event{event} exit={proc.returncode} wall={wall_ms}ms read={read} write={write} "
              f"input={inp}", flush=True)
        if proc.returncode != 0:
            return 1
    return 0


def cmd_run(args: argparse.Namespace) -> int:
    if args.mechanism == "fresh-spawn":
        return cmd_run_spawn(args)
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    (out / "work").mkdir(exist_ok=True)
    real_agy = shutil.which("agy")
    if not real_agy:
        raise SystemExit("agy is not on PATH")
    config = {"mechanism": args.mechanism, "normalize": args.normalize, "out": str(out),
              "proxy_bin": str(Path(args.proxy_bin).resolve()), "agy": real_agy,
              "model": args.model, "journal_entries": args.journal_entries}
    (out / "config.json").write_text(json.dumps(config, indent=2))
    shim = out / "agy-shim.sh"
    shim.write_text(f"#!/bin/sh\nexec {sys.executable} {Path(__file__).resolve()} inner \"$@\"\n")
    shim.chmod(0o755)
    account = Path(args.account_file).read_text().strip()
    env = dict(os.environ)
    env["AH_ANTIGRAVITY_BINARY"] = str(shim)
    env[CONFIG_ENV] = str(out / "config.json")
    name = f"mfp-{args.mechanism}{'-pn' if args.normalize else ''}-agy-{int(time.time())}".lower()
    print(f"run {args.mechanism}{' +prefix-normalization' if args.normalize else ''} agy -> {out}", flush=True)
    with open(out / "ah.stdout.log", "wb") as stdout, open(out / "ah.stderr.log", "wb") as stderr:
        proc = subprocess.run(["ah", "agy", "--name", name, "--account", account,
                               "--home-isolation", "host", "--no-sandbox", "--", "acp"],
                              cwd=out / "work", env=env, stdout=stdout, stderr=stderr,
                              stdin=subprocess.DEVNULL, timeout=args.timeout, check=False)
    status = out / "status.json"
    result = json.loads(status.read_text()) if status.exists() else {"error": "the inner run wrote no status"}
    print(f"ah exit={proc.returncode} inner={result}", flush=True)
    return 0 if proc.returncode == 0 and result.get("ok") else 1


# --------------------------------------------------------------------------- inner


class Acp:
    """A minimal ACP client over an agent's stdio (JSON-RPC 2.0, one message per line,
    https://agentclientprotocol.com/protocol/overview)."""

    def __init__(self, proc: subprocess.Popen, log: Path):
        self.proc, self.log = proc, open(log, "a")
        self.next_id, self.pending, self.text = 1, {}, {}
        self.lock = threading.Lock()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        for raw in self.proc.stdout:
            line = raw.decode(errors="replace").strip()
            if not line:
                continue
            self.log.write(line[:4000] + "\n")
            self.log.flush()
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if "id" in message and "method" in message:
                self._answer_request(message)
            elif "id" in message:
                with self.lock:
                    slot = self.pending.get(message["id"])
                if slot is not None:
                    slot["message"] = message
                    slot["event"].set()
            elif message.get("method") == "session/update":
                params = message.get("params") or {}
                update = params.get("update") or {}
                if update.get("sessionUpdate") == "agent_message_chunk":
                    content = update.get("content") or {}
                    if content.get("type") == "text":
                        self.text.setdefault(params.get("sessionId"), []).append(content.get("text", ""))

    def _answer_request(self, message: dict[str, Any]) -> None:
        # The Manager's sessions never use tools; a permission request is refused.
        if message["method"] == "session/request_permission":
            options = (message.get("params") or {}).get("options") or []
            reject = next((o for o in options if "reject" in (o.get("kind") or "")), None)
            outcome = ({"outcome": "selected", "optionId": reject["optionId"]} if reject
                       else {"outcome": "cancelled"})
            self._send({"jsonrpc": "2.0", "id": message["id"], "result": {"outcome": outcome}})
        else:
            self._send({"jsonrpc": "2.0", "id": message["id"],
                        "error": {"code": -32601, "message": "not supported by the measurement"}})

    def _send(self, message: dict[str, Any]) -> None:
        self.proc.stdin.write((json.dumps(message) + "\n").encode())
        self.proc.stdin.flush()

    def call(self, method: str, params: dict[str, Any], timeout: float = 60) -> dict[str, Any]:
        with self.lock:
            ident = self.next_id
            self.next_id += 1
            slot = {"event": threading.Event(), "message": None}
            self.pending[ident] = slot
        self._send({"jsonrpc": "2.0", "id": ident, "method": method, "params": params})
        if not slot["event"].wait(timeout):
            raise RuntimeError(f"ACP {method}: no answer in {timeout}s")
        message = slot["message"]
        if "error" in message:
            raise RuntimeError(f"ACP {method}: {message['error']}")
        return message.get("result") or {}

    def prompt(self, session: str, text: str) -> str:
        self.text[session] = []
        self.call("session/prompt", {"sessionId": session, "prompt": [{"type": "text", "text": text}]},
                  timeout=TURN_TIMEOUT)
        return "".join(self.text.get(session, []))


class LanguageServer:
    """agy's in-process language server (Connect-JSON over local HTTP), as
    crates/ah-agents/src/agent_fork/agy.rs drives it."""

    def __init__(self, log: Path, wait: float = 60):
        deadline = time.time() + wait
        while True:
            port = None
            if log.exists():
                for line in log.read_text(errors="replace").splitlines():
                    if PORT_LINE in line and line.rstrip().endswith("for HTTP"):
                        port = int(line.split(PORT_LINE, 1)[1].split()[0])
            if port:
                break
            if time.time() > deadline:
                raise RuntimeError(f"no language-server port in {log}")
            time.sleep(0.3)
        self.base = f"http://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService"
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def call(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        request = urllib.request.Request(f"{self.base}/{method}", data=json.dumps(params).encode(),
                                         headers={"Content-Type": "application/json",
                                                  "Connect-Protocol-Version": "1"})
        with self.opener.open(request, timeout=60) as response:
            return json.loads(response.read() or b"{}")

    def steps(self, cascade: str) -> list[Any]:
        trajectory = self.call("GetCascadeTrajectory", {"cascadeId": cascade})
        return ((trajectory.get("trajectory") or {}).get("steps")) or []


def usage_records(value: Any) -> list[dict[str, Any]]:
    """Every `ModelUsageStats`-shaped object in a trajectory: one per model call."""
    found = []
    if isinstance(value, dict):
        if "responseId" in value and any(k in value for k in ("inputTokens", "cacheReadTokens")):
            found.append(value)
        for child in value.values():
            found.extend(usage_records(child))
    elif isinstance(value, list):
        for child in value:
            found.extend(usage_records(child))
    return found


class Inner:
    def __init__(self, config: dict[str, Any]):
        self.config = config
        self.out = Path(config["out"])
        self.work = self.out / "work"
        self.seen: set[str] = set()
        self.calls: list[dict[str, Any]] = []

    def start(self) -> None:
        mitm = self.out / "mitm"
        bundle = self.out / "ca-bundle.pem"
        # The local proxy's upstream goes through ah's relay: HTTPS_PROXY and the
        # relay's CA come from the environment ah prepared.
        relay_ca = os.environ.get("SSL_CERT_FILE", "")
        env = dict(os.environ)
        if self.config["normalize"]:
            env["AH_TEST_MANAGER_NORMALIZE"] = "1"
            env["AH_TEST_MANAGER_NORMALIZE_LEDGER"] = str(self.out / "normalize-ledger.jsonl")
        child = (
            f'cat "{relay_ca}" "{mitm}/ca.pem" > "{bundle}" && '
            f'export SSL_CERT_FILE="{bundle}" NO_PROXY="127.0.0.1,localhost" no_proxy="127.0.0.1,localhost" && '
            f'exec "{self.config["agy"]}" acp --cloud_code_endpoint "$MFP_MITM_URL" '
            f'--disable-telemetry --dangerously-skip-permissions --log-file "{self.out}/agy.log"'
        )
        command = [self.config["proxy_bin"], "raw-tls-mitm-launch", "--out-dir", str(mitm),
                   "--origin", "192.0.2.1:443", "--inherit-child-stdio", "--agent", "agy",
                   "--route", f"127.0.0.1={CLOUD_CODE}",
                   "--child-env-template", "MFP_MITM_URL={mitm_url}"]
        if relay_ca:
            command += ["--upstream-ca-cert", relay_ca]
        command += ["--", "sh", "-c", child]
        self.proc = subprocess.Popen(command, cwd=self.work, env=env, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE,
                                     stderr=open(self.out / "agy-stderr.log", "wb"))
        self.acp = Acp(self.proc, self.out / "acp.log")
        init = self.acp.call("initialize", {"protocolVersion": 1, "clientCapabilities": {}}, timeout=120)
        (self.out / "acp-initialize.json").write_text(json.dumps(init, indent=2))
        # agy starts its language server with the first session, so the port is
        # read after `session/new` (as the mock harness does).
        self.server: LanguageServer | None = None

    def new_session(self) -> str:
        result = self.acp.call("session/new", {"cwd": str(self.work), "mcpServers": []}, timeout=120)
        (self.out / "acp-session-new.json").write_text(json.dumps(result, indent=2))
        session = result["sessionId"]
        if self.server is None:
            self.server = LanguageServer(self.out / "agy.log")
        model = self.config.get("model")
        if model:
            self.acp.call("session/set_model", {"sessionId": session, "modelId": model})
        return session

    def record(self, role: str, cascade: str, started: float, reply: str) -> None:
        wall_ms = int((time.time() - started) * 1000)
        records = [r for r in usage_records(self.server.steps(cascade)) if r["responseId"] not in self.seen]
        self.seen.update(r["responseId"] for r in records)
        def total(key: str) -> int:
            return sum(int(r.get(key) or 0) for r in records)
        read, write, inp = total("cacheReadTokens"), total("cacheWriteTokens"), total("inputTokens")
        record = {"index": len(self.calls), "role": role, "cascade": cascade, "exit": 0,
                  "wall_ms": wall_ms, "reply": reply,
                  # agy's inputTokens is the uncached part of the prompt (it
                  # equals ACP's usage.inputTokens, which excludes the cache read).
                  "prompt_tokens": inp + read + write, "cache_read": read, "cache_write": write,
                  "input": inp,
                  "models": sorted({str(r.get("model")) for r in records}),
                  "requests": [{k: r.get(k) for k in ("model", "inputTokens", "cacheReadTokens",
                                                       "cacheWriteTokens", "outputTokens")}
                               for r in records]}
        self.calls.append(record)
        with open(self.out / "calls.jsonl", "a") as ledger:
            ledger.write(json.dumps(record) + "\n")
        print(f"  {role:10s} wall={wall_ms}ms read={read} write={write} prompt={inp} "
              f"reply={reply[:60]!r}", file=sys.stderr, flush=True)

    def turn(self, role: str, session: str, text: str) -> str:
        started = time.time()
        reply = self.acp.prompt(session, text)
        self.record(role, session, started, reply)
        return reply

    def run(self) -> None:
        mechanism = self.config["mechanism"]
        seed_entries = self.config.get("journal_entries") or SEED_ENTRIES
        journal = [journal_entry(i) for i in range(1, seed_entries + 1)]
        next_entry = seed_entries + 1
        baseline = self.new_session()
        self.turn("baseline", baseline, "\n\n".join([PREAMBLE, "Journal:", *journal]))
        for event in range(EVENTS):
            if event:
                for _ in range(FEEDS_BETWEEN_EVENTS):
                    self.turn("feed", baseline, journal_entry(next_entry))
                    next_entry += 1
            question = event_question(event)
            if mechanism == "agy-fork":
                started = time.time()
                steps = len(self.server.steps(baseline))
                forked = self.server.call("ForkConversation", {
                    "sourceCascadeId": baseline, "forkAtStepIndex": steps - 1,
                    "targetForkWorkspace": "FORK_TARGET_CURRENT_WORKSPACE",
                    "sourceWorkspaceUris": [self.work.as_uri()]})
                fork = forked["newCascadeId"]
                # The fork's copied steps carry the parent's usage records; count
                # only the fork's own calls.
                self.seen.update(r["responseId"] for r in usage_records(self.server.steps(fork)))
                self.acp.call("session/load", {"sessionId": fork, "cwd": str(self.work), "mcpServers": []},
                              timeout=120)
                if self.config.get("model"):
                    # A loaded conversation starts on agy's default model, not the
                    # one its source was set to (measured on agy 1.5.5).
                    self.acp.call("session/set_model", {"sessionId": fork, "modelId": self.config["model"]})
                reply = self.acp.prompt(fork, question)
                self.record(f"fork{event}", fork, started, reply)
                self.server.call("DeleteCascadeTrajectory", {"cascadeId": fork})
            elif mechanism == "continue-forward":
                # The reference (specs/Manager-Agent.md § Continue forward): the
                # baseline answers the event as its own next turn and keeps it.
                self.turn(f"event{event}", baseline, question)
            else:
                steps = len(self.server.steps(baseline))
                started = time.time()
                reply = self.acp.prompt(baseline, question)
                self.record(f"rewind{event}", baseline, started, reply)
                # The revert keeps every step up to and including `stepIndex`
                # (measured on agy 1.5.5), so the last step before the question.
                self.server.call("RevertToCascadeStep", {"cascadeId": baseline, "stepIndex": steps - 1,
                                                         "conversationOnly": True})
                after = len(self.server.steps(baseline))
                if after != steps:
                    raise RuntimeError(f"rewind left {after} steps, expected {steps}")

    def stop(self) -> None:
        try:
            self.proc.stdin.close()
            self.proc.wait(timeout=20)
        except Exception:  # noqa: BLE001 - best effort; the process is ours
            self.proc.terminate()


def cmd_inner(argv: list[str]) -> int:
    if argv[:1] == ["--version"] or "--version" in argv:
        real = json.loads(Path(os.environ[CONFIG_ENV]).read_text())["agy"]
        return subprocess.run([real, "--version"], check=False).returncode
    config = json.loads(Path(os.environ[CONFIG_ENV]).read_text())
    out = Path(config["out"])
    (out / "inner-args.txt").write_text(" ".join(argv))
    inner = Inner(config)
    status: dict[str, Any] = {"ok": False}
    try:
        inner.start()
        inner.run()
        status = {"ok": True, "calls": len(inner.calls)}
    except Exception as error:  # noqa: BLE001 - reported in status.json
        status = {"ok": False, "error": f"{type(error).__name__}: {error}"[:2000], "calls": len(inner.calls)}
    finally:
        inner.stop()
        meta = {"agent": "agy", "mechanism": config["mechanism"] + ("+prefix-normalization" if config["normalize"] else ""),
                "path": "fleet+local-proxy", "seed_entries": config.get("journal_entries") or SEED_ENTRIES, "events": EVENTS,
                "feeds_between": FEEDS_BETWEEN_EVENTS, "model": config.get("model"),
                "started": time.strftime("%Y-%m-%dT%H:%M:%S%z")}
        (out / "meta.json").write_text(json.dumps(meta, indent=2))
        (out / "status.json").write_text(json.dumps(status))
    return 0 if status["ok"] else 1


# --------------------------------------------------------------------------- report


def summarize(run: Path) -> dict[str, Any]:
    meta = json.loads((run / "meta.json").read_text())
    calls = [json.loads(line) for line in (run / "calls.jsonl").read_text().splitlines()]
    for call in calls:
        # Recomputed from the raw per-request records, whatever the recorder's
        # arithmetic was: uncached input, cache read and cache write.
        requests = call.get("requests") or []
        if requests:
            call["input"] = sum(int(r.get("inputTokens") or 0) for r in requests)
            call["cache_read"] = sum(int(r.get("cacheReadTokens") or 0) for r in requests)
            call["cache_write"] = sum(int(r.get("cacheWriteTokens") or 0) for r in requests)
            call["prompt_tokens"] = call["input"] + call["cache_read"] + call["cache_write"]
    events = [c for c in calls if c["role"].startswith(("fork", "rewind", "event"))]
    upkeep = [c for c in calls if c not in events]
    def total(rows: list[dict[str, Any]], key: str) -> int:
        return sum(row.get(key) or 0 for row in rows)
    prompt = total(events, "prompt_tokens")
    return {"mechanism": meta.get("mechanism") or meta["option"], "agent": "agy", "models": sorted({m for c in calls for m in c["models"]}),
            "events": len(events), "event_read": total(events, "cache_read"),
            "event_write": total(events, "cache_write"), "event_uncached": total(events, "input"),
            "event_prompt": prompt, "event_read_share": round(total(events, "cache_read") / max(prompt, 1), 3),
            "event_wall_ms_avg": int(total(events, "wall_ms") / max(len(events), 1)),
            "upkeep_read": total(upkeep, "cache_read"), "upkeep_write": total(upkeep, "cache_write"),
            "upkeep_uncached": total(upkeep, "input")}


def cmd_report(args: argparse.Namespace) -> int:
    rows = [summarize(Path(run)) for run in args.runs]
    columns = list(rows[0].keys()) if rows else []
    print("| " + " | ".join(columns) + " |")
    print("|" + "---|" * len(columns))
    for row in rows:
        print("| " + " | ".join(str(row[c]) for c in columns) + " |")
    return 0


def main() -> int:
    if sys.argv[1:2] == ["inner"]:
        return cmd_inner(sys.argv[2:])
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    run = sub.add_parser("run")
    run.add_argument("--mechanism", choices=["continue-forward", "fresh-spawn", "agy-fork", "agy-rewind"],
                     required=True)
    run.add_argument("--journal-entries", type=int, default=SEED_ENTRIES,
                     help="journal entries in the seed (12; about 200 is production-sized)")
    run.add_argument("--normalize", action="store_true")
    run.add_argument("--account-file", required=True, help="a file naming the agy account (never printed)")
    run.add_argument("--out", required=True)
    run.add_argument("--proxy-bin", required=True)
    run.add_argument("--model", default=None, help="an ACP model id; agy's default when omitted")
    run.add_argument("--timeout", type=int, default=3600)
    report = sub.add_parser("report")
    report.add_argument("runs", nargs="+")
    args = parser.parse_args()
    return cmd_run(args) if args.command == "run" else cmd_report(args)


if __name__ == "__main__":
    sys.exit(main())
