#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A scripted ACP agent on stdio, for test_brain_amend.py.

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
a turn down after session/cancel. The voice warm-up prompt
("Reply to this message with just: Ready.") is answered "Ready." at once.

Every prompt, cancel and result is appended to FAKE_ACP_LOG (JSON lines),
so the test can see what the brain sent and when it cancelled.
"""

import json
import os
import re
import sys
import threading
import time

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
    record(event="prompt", id=request_id, text=text)
    if "Reply to this message with just: Ready." in text:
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
        if not cancelled(request_id):
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": tool, "status": "completed"})
    stop = "cancelled" if cancelled(request_id) else "end_turn"
    hold = rule.get("cancel_gate") if rule is not None and stop == "cancelled" else None
    deadline = time.time() + 60
    while hold and not os.path.exists(os.path.join(GATES, hold)) and time.time() < deadline:
        time.sleep(0.01)
    if stop == "end_turn":
        update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
    with state_lock:
        if state["active"] == request_id:
            state["active"] = None
    record(event="result", id=request_id, stop_reason=stop)
    send({"jsonrpc": "2.0", "id": request_id, "result": {"stopReason": stop}})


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
            record(event="session_new", meta=message.get("params", {}).get("_meta"))
            send({"jsonrpc": "2.0", "id": message["id"], "result": {"sessionId": "fake-session"}})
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
