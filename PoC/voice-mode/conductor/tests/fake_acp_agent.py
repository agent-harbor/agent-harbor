#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A scripted ACP agent on stdio, for test_brain_amend.py (and the brain
bench's provider-limit tests, latency/tests/test_brain_limit.py).

It speaks the part of the Agent Client Protocol that brain.py's AcpAgent
uses (https://agentclientprotocol.com/protocol/overview): `initialize`,
`session/new`, `session/prompt` (answered with `session/update`
notifications: a tool call, its completion and the reply text, then the
prompt's result) and the `session/cancel` notification (the prompt in
flight ends at once with stopReason "cancelled" and no text).

What it answers comes from a JSON script (FAKE_ACP_SCRIPT, a path):

    {"rules": [{"match": "infra", "reply": "NOTE: ...", "gate": "infra"}],
     "default": "NOTHING"}

The first rule whose `match` occurs (case-insensitively) in the last quoted
words of the prompt's last "User" line wins: for a correction that is the
final transcript, not the partial it corrects. A rule with a `gate` waits,
after announcing its tool call, until the file FAKE_ACP_GATES/<gate> exists
(the test releases it) or the prompt is cancelled. A rule with a
`cancel_gate` also holds a cancelled prompt's result until
FAKE_ACP_GATES/<cancel_gate> exists, as a real agent takes a while to wind
a turn down after session/cancel. A rule with a `delay` (seconds) holds
its tool call that long before completing it (the latency bench's browser
tests, latency/tests/test_brain_browser.py: a note a set time after the
question), unless the prompt is cancelled. The voice warm-up prompt
("Reply to this message with just: Ready.") is answered "Ready." at once.

With "limit": {"text", "on": "warmup" | "thinker", "error_kind"} in the
script, the prompts it names (the warm-up, or every prompt after it) fail as
claude-agent-acp 0.52.0 fails a turn the Claude Agent SDK refused for the
account's usage limit (dist/acp-agent.js, runConsumer: the text streamed as an
agent_message_chunk, then a JSON-RPC internal error, code -32603, message
"Internal error: <text>", data {"errorKind": <error_kind>}; no data when
error_kind is null, as an adapter without errorKind sends). Seen so on
2026-11-12 with the text "You've hit your weekly limit · resets ...".
"on": "all" fails the warm-up and every prompt after it, as a refusal of
the account itself does (seen 2026-11-17: errorKind "oauth_org_not_allowed",
"Your organization has disabled Claude subscription access for Claude Code
..."); "status_code" (default 429) is the api_error event's status.

When brain.py runs with --trace (OTEL_EXPORTER_OTLP_LOGS_ENDPOINT set, as
telemetry.claude_code_env sets it for Claude Code), each prompt also posts
the OpenTelemetry log event Claude Code would: an api_request for an
answered prompt, an api_error with status 429 for a refused one (as the
2026-11-12 brain traces recorded), so brain.py's breakdown has model
telemetry.

Every prompt, cancel and result is appended to FAKE_ACP_LOG (JSON lines),
so the test can see what the brain sent and when it cancelled.
"""

import json
import os
import re
import sys
import threading
import time
import urllib.request

SCRIPT = json.load(open(os.environ["FAKE_ACP_SCRIPT"])) if os.environ.get("FAKE_ACP_SCRIPT") else {"rules": []}
GATES = os.environ.get("FAKE_ACP_GATES", ".")
LOG = os.environ.get("FAKE_ACP_LOG")

write_lock = threading.Lock()
state = {"active": None, "cancelled": set(), "tool": 0}
state_lock = threading.Lock()


def send(message):
    with write_lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()


def record(**entry):
    if LOG:
        with write_lock, open(LOG, "a") as f:
            f.write(json.dumps(dict(entry, t=time.time())) + "\n")


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": body}})


def otel(name, **attrs):
    """Post one Claude Code log event to brain.py's receiver (--trace only)."""
    endpoint = os.environ.get("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT")
    if not endpoint:
        return
    attributes = [{"key": "event.name", "value": {"stringValue": name}}] + [
        {"key": k, "value": {"intValue": str(v)} if isinstance(v, int) else {"stringValue": str(v)}}
        for k, v in attrs.items()]
    body = {"resourceLogs": [{"scopeLogs": [{"logRecords": [
        {"timeUnixNano": str(int(time.time() * 1e9)), "body": {"stringValue": f"claude_code.{name}"},
         "attributes": attributes}]}]}]}
    req = urllib.request.Request(endpoint, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    urllib.request.urlopen(req, timeout=10).read()


def choose(text):
    """The script rule for this prompt, or None (the default reply)."""
    users = [line for line in text.splitlines() if line.startswith("User")]
    if not users:
        return None
    quoted = re.findall(r'"([^"]*)"', users[-1])
    words = (quoted[-1] if quoted else users[-1]).lower()
    return next((r for r in SCRIPT.get("rules", []) if r["match"].lower() in words), None)


def cancelled(request_id):
    with state_lock:
        return request_id in state["cancelled"]


def prompt(request_id, params):
    session = params["sessionId"]
    text = "".join(p.get("text", "") for p in params.get("prompt", []))
    record(event="prompt", id=request_id, text=text, session=session)
    limit = SCRIPT.get("limit")
    warmup = "Reply to this message with just: Ready." in text
    if limit and (limit.get("on") == "all" or (limit.get("on") == "thinker") != warmup):
        refuse(request_id, session, limit)
        return
    if warmup:
        reply, rule = "Ready.", None
    else:
        rule = choose(text)
        reply = rule["reply"] if rule else SCRIPT.get("default", "NOTHING")
    if rule is not None:
        with state_lock:
            state["tool"] += 1
            tool = f"tool-{state['tool']}"
        update(session, {"sessionUpdate": "tool_call", "toolCallId": tool, "title": f"Read {rule['match']}",
                         "kind": "read", "status": "pending"})
        gate = rule.get("gate")
        deadline = time.time() + 60
        while gate and not os.path.exists(os.path.join(GATES, gate)) and not cancelled(request_id):
            if time.time() > deadline:
                break
            time.sleep(0.01)
        held_until = time.time() + float(rule.get("delay") or 0)
        while time.time() < held_until and not cancelled(request_id):
            time.sleep(0.01)
        if not cancelled(request_id):
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": tool, "status": "completed"})
    stop = "cancelled" if cancelled(request_id) else "end_turn"
    hold = rule.get("cancel_gate") if rule is not None and stop == "cancelled" else None
    deadline = time.time() + 60
    while hold and not os.path.exists(os.path.join(GATES, hold)) and time.time() < deadline:
        time.sleep(0.01)
    if stop == "end_turn":
        update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
        otel("api_request", model="fake", duration_ms=20, ttft_ms=10, query_source="sdk")
    with state_lock:
        if state["active"] == request_id:
            state["active"] = None
    record(event="result", id=request_id, stop_reason=stop)
    send({"jsonrpc": "2.0", "id": request_id, "result": {"stopReason": stop}})


def refuse(request_id, session, limit):
    """The turn refused (the usage limit, or the account), as claude-agent-acp relays it."""
    otel("api_error", model="fake", status_code=limit.get("status_code", 429), duration_ms=20, query_source="sdk")
    update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": limit["text"]}})
    error = {"code": -32603, "message": f"Internal error: {limit['text']}"}
    if limit.get("error_kind"):
        error["data"] = {"errorKind": limit["error_kind"]}
    with state_lock:
        if state["active"] == request_id:
            state["active"] = None
    record(event="result", id=request_id, stop_reason="error", limit=True)
    send({"jsonrpc": "2.0", "id": request_id, "error": error})


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        message = json.loads(line)
        method = message.get("method")
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": message["id"], "result": {"protocolVersion": 1, "agentCapabilities": {}}})
        elif method == "session/new":
            # Each session/new is a new session (the inbox call's reset arm asks for one per item).
            with state_lock:
                state["sessions"] = state.get("sessions", 0) + 1
                sid = "fake-session" if state["sessions"] == 1 else f"fake-session-{state['sessions']}"
            record(event="session_new", meta=message.get("params", {}).get("_meta"), session=sid)
            send({"jsonrpc": "2.0", "id": message["id"], "result": {"sessionId": sid}})
        elif method == "session/prompt":
            # Active from the moment it is read, so a cancel that follows it on
            # stdin always finds it.
            with state_lock:
                state["active"] = message["id"]
            threading.Thread(target=prompt, args=(message["id"], message["params"]), daemon=True).start()
        elif method == "session/cancel":
            with state_lock:
                active = state["active"]
                if active is not None:
                    state["cancelled"].add(active)
            record(event="cancel", active=active)
        elif "id" in message and method is not None:
            send({"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32601, "message": method}})


if __name__ == "__main__":
    main()
