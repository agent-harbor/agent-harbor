#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""One warm agent session, spoken to as an LLM.

Starts a third-party agent's ACP adapter once (claude-code-acp, codex-acp,
`gemini --acp`, ...), opens a single session and keeps it for the whole
run, so each spoken turn is one `session/prompt` on an agent that is
already loaded. The session is exposed as:

- POST /v1/chat/completions  (OpenAI shape; "stream": true for SSE chunks)
- POST /v1/messages          (Anthropic shape, non-streaming)
- POST /v1/brain/events      (the conductor's thinking partner: events in,
                              an optional short note out, streamed as NDJSON
                              events with "stream": true; an "amends" request
                              supersedes one in flight; see Brain.submit())
- POST /v1/brain/cancel      (stop a /v1/brain/events request; Brain.cancel())
- POST /v1/brain/verdict     (a prepared call's final verdict as Markdown text,
                              written by the call server into the call record;
                              the brain writes nothing; Brain.verdict())
- POST /v1/brain/item        (an inbox call moves to its next item: its brief,
                              in the same session or a fresh one; Brain.item())
- POST /v1/brain/session     (a fresh session made ahead for the next item;
                              Brain.prepare_session())
- GET  /v1/brain/trace       (each request's events, ACP trace and latency
                              breakdown; Brain.trace(), telemetry.py; and
                              the warm-up turn's outcome, "warmup")

Only the user messages after the last assistant reply are sent: the agent
session already holds the conversation. A request that arrives while the agent is still
answering cancels that turn (barge-in).

Standard library only; see README.md.
"""

import argparse
import itertools
import json
import os
import queue
import re
import shlex
import subprocess
import sys
import threading
import time
import urllib.parse
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import responder as live
import telemetry

AGENTS = {
    "claude": ["claude-code-acp"],
    "codex": ["codex-acp"],
    "gemini": ["gemini", "--acp"],
    "opencode": ["opencode", "acp"],
    "goose": ["goose", "acp"],
}

VOICE_INSTRUCTIONS = (
    "You are now being spoken to by voice, through Agent Harbor's voice mode. "
    "Everything you write is read aloud by a speech synthesizer. For the rest "
    "of this session: answer in one to three short, natural spoken sentences; "
    "no Markdown, lists, code blocks, headings or emoji; say numbers and paths "
    "the way a person would say them. The user's words come from speech "
    "recognition and may contain mistakes; if a request is unclear, ask a short "
    "clarifying question. If something takes real work, say briefly what you "
    "will do, then do it, then summarise the outcome in a sentence or two. "
    "Reply to this message with just: Ready."
)

THINKER_INSTRUCTIONS = (
    "From now on in this session you are not spoken to directly any more. You are the silent thinking "
    "partner in a live voice conversation. A fast speech-to-speech model, the talker, named {name}, talks "
    "with the user in real time; it cannot see the workspace or use tools. You receive updates as text: "
    "what the user said (from speech recognition, which can contain mistakes) and what the talker actually "
    "said. For each update, decide whether there is real work for you: anything about the user's workspace, "
    "code, repositories, files, branches, builds or tasks, any fact the talker could not know or got wrong, "
    "anything that needs looking up or thinking. If there is, do the work with your tools, then reply with "
    "one line: NOTE: followed by the finding or answer in one or two short spoken sentences (at most about "
    "40 words; summarise long lists), which the "
    "talker will say to the user in its own voice (no Markdown, lists or paths read character by character; "
    "speak to the user, not to the talker). If the talker already handled it (greetings, small talk, "
    "something it answered correctly), or there is nothing useful to add, reply with exactly: NOTHING. "
    "Do not repeat what the talker or your earlier notes already told the user. If the user changed the "
    "subject or cancelled a request, drop the old work."
)

# A prepared call (specs/Voice-Channel.md, "The Prepared Call"): the
# thinking assistant's first prompt carries the call brief in full (Manager
# Thinking Assistant Contract), and it reports a decision the user confirmed
# after its read-back (Live Responder Prompt Contract, the decision contract)
# on a DECISION: line, apart from the note the talker speaks.
CALL_BRIEF = (
    "This conversation is a prepared call: the agent called the user about one situation. The talker has a "
    "summary of the call brief below; you have all of it. Answer from the brief when it settles a question, "
    "and look up in the workspace what it does not. The brief:\n\n{brief}\n\n"
    "When the user decides one of the brief's questions, the talker reads the decision back and asks for an "
    "OK. Only after the user has confirmed that read-back (OK, yes, correct), add one line to your reply: "
    "DECISION: followed by the confirmed decision in one sentence. Never write DECISION: before the user's "
    "OK, and never for a decision the user did not make.\n\n"
    # The verdict of the staged call's window 2 (2026-11-26): the operator
    # found PR numbers and the like meaningless on a voice channel.
    "Your notes are heard, not read: phrase each NOTE in plain words, saying what a finding means for the "
    "decision and why it matters, not the identifiers behind it. Leave out pull request and issue numbers, "
    "commit hashes and revisions, file names and paths, task, milestone and question ids, configuration keys "
    "and host names, unless the user asked for that identifier; then give it exactly. Use the project's own "
    "terms freely: the terms of its glossary and the names its specs give to components, requirements and "
    "milestones are words the user knows.\n\n"
    # Question 5, S3 (ii) (the operator, 2026-11-26): one mind; "let me check" is kept.
    "When the talker has told the user \"Let me check\" or \"Let me think about this\", that is a promise you "
    "must answer: reply with a NOTE that answers the question, or, when you cannot find it, a NOTE that says "
    "so plainly. Never answer NOTHING to a promised check."
)

# The inbox call (specs/Voice-Channel.md § The Inbox Voice Mode, approved
# 2026-11-26): the long arm tells the one session of each next item; the
# reset arm's fresh session per item may read the earlier items' transcripts
# on demand, and is not primed with them.
ITEM_SWITCH = (
    "The call moves on to item {n}: the earlier item is finished. Its brief, which replaces the earlier one "
    "for everything from now on:\n\n{brief}"
)
HISTORY_NOTE = (
    "This call has already covered other items. Their transcripts are in the file {path}. Read it only if the "
    "user refers back to them; do not treat their facts as this item's."
)

# The call's final verdict (the operator's addendum of 2026-11-26: "The
# thinking agent should be asked to write down the final verdict of the
# conversation to a file"). The brain answers it as text and writes nothing:
# the call server keeps it as verdict.md in the call record
# (../conductor/call_record.py), so the brain stays read-only everywhere.
VERDICT_PROMPT = (
    "The call has ended. Write the conversation's final verdict, from everything you know about this call, "
    "for the user to confirm before anything is acted on. Reply with the verdict only, as Markdown, with "
    "these sections in this order:\n\n"
    "# Verdict\n"
    "## Question\nthe question the call was about, in plain words.\n"
    "## Decision\nthe decision the user reached, in plain words, then the exact option of the brief it "
    "corresponds to (its label and text); or \"No decision\" and why.\n"
    "## Reasoning\nthe reasons the user gave, in their words where you can.\n"
    "## Conditions and follow-ups\nany condition the user put on it, and what must happen next and by whom.\n"
    "## Still open\nwhat the call left undecided or unknown.\n"
    "## Confidence\nhow sure you are that you understood the user (high, medium or low), with the turns "
    "that support it, by turn number.\n\n"
    "Use only what was said on the call and what the brief and the workspace hold; never invent a decision. "
    "Do not write any files and do not run any tools for this: your reply is the verdict.\n\n"
    "The call's transcript (from speech recognition, which can contain mistakes):\n{transcript}\n\n"
    "Decisions the user confirmed after a read-back:\n{decisions}\n\n"
    "Promised on the call and not answered (list each under Still open):\n{open}"
)


def verdict_prompt(transcript, decisions, open_items=()):
    """VERDICT_PROMPT with the call's transcript ([{"role", "turn", "text"}]), confirmed decisions and
    the checks promised on the call that found nothing ([{"turn", "question"}])."""
    lines = []
    for e in transcript:
        who = "User" if e.get("role") == "user" else "Agent"
        text = str(e.get("text") or "").replace('"', "'")
        lines.append(f'{who} (turn {e.get("turn")}): "{text}"')
    said = [f"- turn {d.get('turn')}: {d.get('text')}" for d in decisions if d.get("text")]
    still = [f"- turn {o.get('turn')}: {o.get('question')}" for o in open_items]
    return VERDICT_PROMPT.format(transcript="\n".join(lines) or "(nothing was said)",
                                 decisions="\n".join(said) or "(none)", open="\n".join(still) or "(none)")

# Tool kinds the agent may use without asking (ACP ToolKind values).
SAFE_KINDS = {"read", "search", "fetch", "think"}
# Claude Code tools not offered to the agent unless --allow-all: the editing
# tools, and the shell. _answer_agent_request refuses every command anyway,
# and an agent that was offered the shell kept trying it: in the first five
# turns of 2026-11-03 it ran into the refusal once or twice per turn and answered "I
# couldn't check" instead of reading the files it was allowed to read.
DENIED_TOOLS = ("Bash", "Write", "Edit", "MultiEdit", "NotebookEdit")


def log(message):
    print(f"[brain {time.strftime('%H:%M:%S')}] {message}", file=sys.stderr, flush=True)


# A provider usage-limit refusal: the agent's account may not run the model
# now, so the turn's text is the provider's notice, not an answer.
#
# The structured signal: claude-agent-acp (0.52.0, dist/acp-agent.js,
# runConsumer and errorKindData) fails a turn the Claude Agent SDK classed as
# failed with a JSON-RPC internal error (-32603, "Internal error: <the
# result text>") whose `data` is {"errorKind": <the SDK's
# SDKAssistantMessage.error>}; sdk.d.ts (claude-agent-sdk 0.3.191) types that
# 'authentication_failed' | 'oauth_org_not_allowed' | 'billing_error' |
# 'rate_limit' | 'overloaded' | ... . The SDK has no separate kind for the
# subscription's usage limit: "rate_limit" covers it and any API rate limit
# that outlasted Claude Code's own retries. Both are treated as the limit:
# either way the turn failed and an immediate retry would fail too, so the
# brain bench stops rather than measuring on ("overloaded" is not one).
LIMIT_ERROR_KINDS = {"rate_limit"}
# The fallback, for an adapter that sends no errorKind: Claude Code's own
# notice, which it also streams as the turn's text (agent_message_chunk).
# Seen on 2026-11-12 (Claude Code 2.1.272 via claude-agent-acp 0.52.0, the
# account at its weekly limit), for the warm-up and every thinker turn, with
# stopReason "error" and the same text after "Internal error: ":
#   "You've hit your weekly limit · resets Nov 13 at 8pm (Europe/Sofia)"
# Anchored at the start of the text, so an answer that only mentions a limit
# does not match; "usage limit reached" is the older wording (Claude Code
# lists it among its own sign-in and quota failures).
LIMIT_TEXT = re.compile(r"\s*(?:internal error:\s*)?(?:you(?:'|\u2019)ve (?:hit|reached) your\b[^.\n]{0,40}?\blimit"
                        r"|(?:claude (?:ai )?)?usage limit reached)", re.IGNORECASE)
LIMIT_RESETS = re.compile(r"\bresets?\s+(?:at\s+|on\s+)?(?P<when>[^\n|]+?)\s*$", re.IGNORECASE)


def usage_limit(text=None, error_kind=None, error_message=None):
    """The provider's usage-limit refusal in one turn's outcome, or None:
    {"source": "error_kind" | "text", "error_kind", "message", "resets"}.

    `text` is the turn's reply text, `error_kind` the ACP error's
    data.errorKind and `error_message` its message. "resets" is the reset
    time as the provider wrote it ("Nov 13 at 8pm (Europe/Sofia)"), or None."""
    candidates = [t.strip() for t in (error_message, text) if isinstance(t, str) and t.strip()]
    matched = next((t for t in candidates if LIMIT_TEXT.match(t)), None)
    if error_kind not in LIMIT_ERROR_KINDS and matched is None:
        return None
    message = matched or (candidates[0] if candidates else "")
    message = re.sub(r"^internal error:\s*", "", message, flags=re.IGNORECASE)
    resets = LIMIT_RESETS.search(message)
    return {"source": "error_kind" if error_kind in LIMIT_ERROR_KINDS else "text", "error_kind": error_kind,
            "message": message, "resets": resets.group("when") if resets else None}


# An account refusal: the provider refused the turn because of the account
# itself, not because of its usage now. Of the Claude Agent SDK's failure
# kinds above: "authentication_failed" (the credentials are not accepted),
# "oauth_org_not_allowed" (the account's organization has disabled Claude
# subscription access for Claude Code) and "billing_error". Seen on
# 2026-11-17 (m1-mini, Claude Code 2.1.272 via claude-agent-acp 0.52.0, the
# account chosen by Agent Harbor's local account selection): the warm-up and
# every turn failed in about half a second with errorKind
# "oauth_org_not_allowed" and the text
#   "Your organization has disabled Claude subscription access for Claude
#    Code · Use an Anthropic API key instead, or ask your admin to enable
#    access"
# As with the usage limit, the turn's text is the provider's notice, not an
# answer, and no retry on that account clears it; unlike it, there is no
# reset time.
ACCOUNT_ERROR_KINDS = {"authentication_failed", "oauth_org_not_allowed", "billing_error"}
# The fallback without an errorKind: the organization notice above, anchored
# at the start of the text as LIMIT_TEXT is.
ACCOUNT_TEXT = re.compile(r"\s*(?:internal error:\s*)?your organi[sz]ation has disabled claude subscription access",
                          re.IGNORECASE)


def account_refusal(text=None, error_kind=None, error_message=None):
    """The provider's refusal of the account in one turn's outcome, or None:
    {"kind": "account", "source": "error_kind" | "text", "error_kind",
    "message", "resets": None}; the arguments are usage_limit()'s."""
    candidates = [t.strip() for t in (error_message, text) if isinstance(t, str) and t.strip()]
    matched = next((t for t in candidates if ACCOUNT_TEXT.match(t)), None)
    if error_kind not in ACCOUNT_ERROR_KINDS and matched is None:
        return None
    message = matched or (candidates[0] if candidates else "")
    message = re.sub(r"^internal error:\s*", "", message, flags=re.IGNORECASE)
    return {"kind": "account", "source": "error_kind" if error_kind in ACCOUNT_ERROR_KINDS else "text",
            "error_kind": error_kind, "message": message, "resets": None}


def turn_refusal(text=None, error_kind=None, error_message=None):
    """The provider's refusal of one turn, or None: an account refusal
    (account_refusal(), "kind" "account") or a usage-limit refusal
    (usage_limit(), "kind" "usage_limit"). Either way the turn failed and
    its text is a notice, not an answer. An errorKind of the account's is
    read as that, whatever the text says."""
    if error_kind not in ACCOUNT_ERROR_KINDS:
        found = usage_limit(text, error_kind, error_message)
        if found:
            return dict(found, kind="usage_limit")
    return account_refusal(text, error_kind, error_message)


def turn_limit(turn, text):
    """turn_refusal() of a finished Turn whose reply text is `text`."""
    error = turn.error or {}
    return turn_refusal(text, error.get("kind"), error.get("message"))


class Turn:
    """One `session/prompt`: its reply text and a timestamped trace.

    `chunks` yields the reply's text chunks, then None when the prompt's
    result arrives. `trace` records, as they happen, the prompt being sent,
    every session/update the adapter sends for it, every permission request
    and its answer, a cancel, and the result (telemetry.breakdown() reads
    it). `listeners` are called with each trace entry as it is recorded.
    """

    def __init__(self, text):
        self.text = text
        self.chunks = queue.Queue()
        self.trace = []
        self.listeners = []
        self.stop_reason = None
        # The prompt's JSON-RPC error, if it failed: {"code", "message",
        # "kind": the adapter's data.errorKind (usage_limit())}.
        self.error = None
        self.ended = threading.Event()

    def note(self, what, **data):
        entry = {"t": time.time(), "what": what, **data}
        self.trace.append(entry)
        for listener in list(self.listeners):
            listener(entry)
        return entry

    def text_chunks(self):
        return iter(self.chunks.get, None)


class AcpAgent:
    """A minimal ACP client over the agent's stdio
    (https://agentclientprotocol.com/protocol/overview)."""

    def __init__(self, command, cwd, allow_all, env=None, agent="claude"):
        self.allow_all = allow_all
        self.agent = agent
        self.proc = subprocess.Popen(
            command,
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=sys.stderr,
            text=True,
            bufsize=1,
        )
        self.ids = itertools.count(1)
        self.pending = {}
        self.write_lock = threading.Lock()
        # Held for a whole turn: one session/prompt at a time (the adapter
        # would queue a second one behind the first).
        self.turn_lock = threading.Lock()
        self.current = None  # the Turn in flight
        self.session_id = None
        self.warmup = None  # the warm-up turn's outcome (start())
        # Set when the agent's output has ended (_read_loop): a request still
        # waiting then fails at once instead of after its timeout, so a brain
        # whose agent dies while starting (ah-acp-agent.sh with no access
        # point) exits promptly.
        self.exited = threading.Event()
        threading.Thread(target=self._read_loop, daemon=True).start()

    # -- JSON-RPC plumbing ------------------------------------------------
    def _send(self, message):
        with self.write_lock:
            self.proc.stdin.write(json.dumps(message) + "\n")
            self.proc.stdin.flush()

    def request(self, method, params, timeout=300):
        request_id = next(self.ids)
        reply = queue.Queue(maxsize=1)
        self.pending[request_id] = reply
        self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        deadline = time.time() + timeout
        try:
            while True:
                # The read loop delivers every reply before it sets `exited`,
                # so a reply that came is in the queue by then.
                exited = self.exited.is_set()
                try:
                    message = reply.get(timeout=0 if exited else min(0.5, max(0.0, deadline - time.time())))
                    break
                except queue.Empty:
                    if exited:
                        raise RuntimeError(f"{method}: the agent process exited") from None
                    if time.time() >= deadline:
                        raise
        finally:
            self.pending.pop(request_id, None)
        if "error" in message:
            raise RuntimeError(f"{method}: {message['error']}")
        return message.get("result")

    def request_async(self, method, params, on_done):
        request_id = next(self.ids)
        reply = queue.Queue(maxsize=1)
        self.pending[request_id] = reply

        def wait():
            message = reply.get()
            self.pending.pop(request_id, None)
            on_done(message)

        threading.Thread(target=wait, daemon=True).start()
        self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})

    def _read_loop(self):
        for line in self.proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                log(f"agent wrote non-JSON: {line[:200]}")
                continue
            if "method" in message and "id" in message:
                self._answer_agent_request(message)
            elif "method" in message:
                self._notification(message)
            elif message.get("id") in self.pending:
                self.pending[message["id"]].put(message)
        log("agent process exited")
        self.exited.set()
        current = self.current
        if current is not None:
            self._end_turn(current, {"error": {"message": "agent process exited"}})

    def _answer_agent_request(self, message):
        received = time.time()
        method, params = message["method"], message.get("params", {})
        if method == "session/request_permission":
            tool = params.get("toolCall", {})
            kind = tool.get("kind")
            options = params.get("options", [])
            wanted = ("allow_once", "allow_always") if (self.allow_all or kind in SAFE_KINDS) else ("reject_once",)
            chosen = next((o for o in options if o.get("kind") in wanted), None)
            if chosen is None:
                outcome = {"outcome": "cancelled"}
            else:
                outcome = {"outcome": "selected", "optionId": chosen["optionId"]}
            log(f"permission {tool.get('title', kind)!r} ({kind}) -> {chosen and chosen.get('kind')}")
            self._send({"jsonrpc": "2.0", "id": message["id"], "result": {"outcome": outcome}})
            current = self.current
            if current is not None:
                current.note("permission", kind=kind, title=tool.get("title"),
                             decision=chosen and chosen.get("kind"), answer_secs=time.time() - received)
        else:
            self._send({
                "jsonrpc": "2.0",
                "id": message["id"],
                "error": {"code": -32601, "message": f"{method} is not supported by the voice brain"},
            })

    def _notification(self, message):
        if message["method"] != "session/update":
            return
        update = message.get("params", {}).get("update", {})
        current = self.current
        if current is None:
            return
        kind = update.get("sessionUpdate")
        if kind == "agent_message_chunk":
            content = update.get("content", {})
            if content.get("type") == "text" and content.get("text"):
                current.note("text", chars=len(content["text"]))
                current.chunks.put(content["text"])
        elif kind == "tool_call":
            current.note("tool_call", id=update.get("toolCallId"), title=update.get("title"),
                         kind=update.get("kind"), status=update.get("status"))
        elif kind == "tool_call_update":
            current.note("tool_update", id=update.get("toolCallId"), status=update.get("status"),
                         title=update.get("title"))
        elif kind == "agent_thought_chunk":
            current.note("thought")
        else:
            current.note(kind or "update")

    def _end_turn(self, turn, reply):
        if turn.ended.is_set():
            return
        result = reply.get("result") or {}
        turn.stop_reason = result.get("stopReason") or ("error" if "error" in reply else None)
        error = reply.get("error")
        if isinstance(error, dict):
            data = error.get("data") if isinstance(error.get("data"), dict) else {}
            turn.error = {"code": error.get("code"), "message": error.get("message"), "kind": data.get("errorKind")}
        turn.note("prompt_result", stop_reason=turn.stop_reason, usage=result.get("usage"),
                  error=(turn.error or {}).get("message"), error_kind=(turn.error or {}).get("kind"))
        if self.current is turn:
            self.current = None
        turn.ended.set()
        turn.chunks.put(None)
        self.turn_lock.release()

    # -- session ------------------------------------------------------------
    def start(self, cwd):
        started = time.time()
        self.request("initialize", {
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": False, "writeTextFile": False}, "terminal": False},
        })
        self.session_id = self.new_session(cwd)
        log(f"session {self.session_id} ready in {time.time() - started:.1f}s")
        turn = self.open_turn(VOICE_INSTRUCTIONS)
        warm = "".join(turn.text_chunks()).strip()
        # Kept for GET /v1/brain/trace: a warm-up the provider refused (for
        # its usage limit, or the account itself: turn_refusal) means every
        # turn of this session will be refused too (the brain bench stops on
        # it before measuring anything).
        self.warmup = {"secs": round(time.time() - started, 3), "text": warm, "stop_reason": turn.stop_reason,
                       "error": turn.error, "limit": turn_limit(turn, warm)}
        log(f"warmed up in {time.time() - started:.1f}s: {warm[:80]!r}")
        refused = self.warmup["limit"]
        if refused and refused["kind"] == "account":
            log(f"the provider refused the warm-up for the account ({refused['error_kind'] or 'its notice'}): "
                "every turn of this session will be refused")
        elif refused:
            log(f"the provider refused the warm-up for its usage limit (resets {refused['resets']}): "
                "every turn will be refused until then")

    def new_session(self, cwd):
        """A new ACP session in `cwd`, read-only as the first one (session/new); its id.

        The inbox call's reset arm asks for one per item (Voice-Channel.md §
        The Inbox Voice Mode): same agent process, a fresh context."""
        params = {"cwd": cwd, "mcpServers": []}
        if self.agent == "claude" and not self.allow_all:
            # The read-only default: the shell and the editing tools are not
            # offered at all (claude-agent-acp passes _meta.claudeCode.options
            # through to the Claude Agent SDK), and _answer_agent_request
            # refuses anything but reading anyway.
            params["_meta"] = {"claudeCode": {"options": {"disallowedTools": list(DENIED_TOOLS)}}}
        return self.request("session/new", params)["sessionId"]

    def cancel(self):
        if self.session_id:
            self._send({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.session_id}})

    def cancel_turn(self, turn):
        """Cancel `turn` if it is the one in flight (session/cancel cancels
        whatever runs, so a late cancel must not hit the next turn)."""
        if turn is None or turn.ended.is_set() or self.current is not turn:
            return False
        turn.note("cancel_sent")
        self.cancel()
        return True

    def open_turn(self, text, listeners=()):
        """Send one prompt and return its Turn at once (the caller reads
        turn.text_chunks()). Waits while another turn holds the session.

        `listeners` (Turn.listeners) are attached before the prompt is sent:
        the agent's first session/update can arrive, on the reader thread,
        before this call returns, so a listener the caller attached
        afterwards would miss it (a "working" event lost, and a client
        waiting for it hangs)."""
        if self.current is not None:
            # Barge-in: the user spoke again before the last answer finished.
            self.cancel()
        self.turn_lock.acquire()
        turn = Turn(text)
        turn.listeners.extend(listeners)
        self.current = turn
        turn.note("prompt_sent", chars=len(text))
        self.request_async(
            "session/prompt",
            {"sessionId": self.session_id, "prompt": [{"type": "text", "text": text}]},
            lambda reply: self._end_turn(turn, reply),
        )
        return turn

    def turn(self, text):
        """Send one prompt; yield reply text chunks until the turn ends."""
        yield from self.open_turn(text).text_chunks()


def message_text(message):
    content = message.get("content")
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return " ".join(part.get("text", "") for part in content if part.get("type") == "text")
    return ""


def last_user_text(messages):
    """The user's words since the last assistant reply.

    Turn detection can split one spoken request in two ("Never mind." then
    "what time is it?"); clients then send both unanswered user messages,
    and the agent must hear them together.
    """
    trailing = []
    for message in reversed(messages):
        if message.get("role") != "user":
            break
        trailing.append(message_text(message).strip())
    return " ".join(text for text in reversed(trailing) if text)


def conversation(messages):
    """The request's user/assistant turns as alternating text messages."""
    out = []
    for message in messages:
        role = message.get("role")
        if role not in ("user", "assistant"):
            continue  # the client's own system prompt; the responder has its own
        text = message_text(message).strip()
        if not text:
            continue
        if out and out[-1]["role"] == role:
            out[-1]["content"] += " " + text
        else:
            out.append({"role": role, "content": text})
    while out and out[0]["role"] != "user":
        out.pop(0)
    return out


_DECISION = re.compile(r"^\s*DECISION:[ \t]*(.*?)\s*$", re.IGNORECASE | re.MULTILINE)


def parse_decision(raw):
    """The confirmed decision in a thinker reply ("DECISION: ..."), or None."""
    match = _DECISION.search(raw or "")
    return (match.group(1).strip() or None) if match else None


def strip_decision(raw):
    """The reply without its DECISION: line, for parse_note."""
    return _DECISION.sub("", raw or "").strip()


def parse_note(raw):
    """The note in a thinker reply ("NOTE: ..."), or None for "NOTHING"."""
    text = raw.strip()
    upper = text.upper()
    if "NOTE:" in upper:
        note = text[upper.index("NOTE:") + 5:].strip()
        return note or None
    if not text or upper.rstrip(".! ").endswith("NOTHING") or upper.startswith("NOTHING"):
        return None
    # No marker: a short reply is still a finding; a long one is the agent thinking aloud.
    return text if len(text) <= 400 else None


SCREEN_WHEN = {"speech_start": "when the user began speaking", "focus_change": "after the user switched windows",
               "start": "when the conversation started"}


def describe_screen(e):
    """A screen reading from the conductor (its README.md "Screen context"),
    in full: the fields, every identifier and the visible text."""
    when = SCREEN_WHEN.get(e.get("trigger"), "just now")
    parts = [f"(The user's screen {when}, read from the front window"
             f"{' (' + ', '.join(e['sources']) + ')' if e.get('sources') else ''}; use it to resolve \"this\", "
             "file names and misheard identifiers:"]
    for label, key in (("app", "app"), ("window", "window"), ("focus", "focus"), ("selection", "selection")):
        if e.get(key):
            parts.append(f"{label}: {e[key]}")
    if e.get("identifiers"):
        parts.append("identifiers: " + " ".join(e["identifiers"]))
    if e.get("text"):
        parts.append("visible text:\n" + e["text"])
    if e.get("errors"):
        parts.append("not read: " + "; ".join(f"{k}: {v}" for k, v in e["errors"].items()))
    return "\n".join(parts) + ")"


def describe(events, stopped=None):
    """The lines of a thinker prompt for conductor events (Brain.think).

    stopped: (partial, change) when this request amends one whose turn was
    stopped in flight, so the agent knows its work on the partial was cut
    short and whether to reuse it.
    """
    lines = []
    for e in events:
        kind = e.get("type")
        if kind == "conversation_start":
            lines.append("(A new voice conversation has started: the user has not heard anything said in "
                         "earlier conversations, so answer again what they ask again.)")
        elif kind == "user" and e.get("partial"):
            # --brain-early: a stable partial transcript, sent before the user's turn ended
            lines.append(f'User (partial transcript, they may still be speaking): "{e.get("text", "")}"')
        elif kind == "user" and e.get("corrects") and e.get("change") == "extends":
            lines.append(f'User (final transcript; they went on after the partial "{e["corrects"]}"): '
                         f'"{e.get("text", "")}"')
        elif kind == "user" and e.get("corrects"):
            lines.append(f'User (final transcript; the partial "{e["corrects"]}" was wrong): '
                         f'"{e.get("text", "")}"')
        elif kind == "user":
            lines.append(f'User: "{e.get("text", "")}"')
        elif kind == "talker":
            cut = " (the user interrupted it here)" if e.get("interrupted") else ""
            lines.append(f'Talker: "{e.get("text", "")}"{cut}')
        elif kind == "talker_interrupted":
            lines.append(f'(The user interrupted the talker; they heard only: "{e.get("heard", "")}")')
        elif kind == "screen":
            lines.append(describe_screen(e))
        elif kind == "note":
            fate = {"spoken": "was spoken to the user",
                    "withdrawn": "was withdrawn before the user heard it: it answered a misheard partial"}.get(
                e.get("status"), "was interrupted by the user")
            lines.append(f'(Your note "{e.get("text", "")}" {fate}.)')
    if stopped is not None:
        partial, change = stopped
        if change == "extends":
            lines.append(f'(Your work on the partial "{partial}" was stopped so that you hear the whole request; '
                         "reuse what you already found if it still applies.)")
        else:
            lines.append(f'(Your work on the partial "{partial}" was stopped; drop it and answer the final '
                         "words.)")
    return lines


class Request:
    """One /v1/brain/events request, from arrival to its "done" event.

    state: queued (waiting for the session) -> running -> completed, or
    superseded (an amend replaced it), cancelled (/v1/brain/cancel) or failed.
    `out` carries the protocol events of README.md "The brain protocol" to
    the HTTP handler that streams them.
    """

    def __init__(self, rid, events, amends=None, change=None):
        self.id = rid
        self.events = events
        self.amends = amends
        self.change = change
        self.state = "queued"
        self.received = time.time()
        self.turn = None
        self.note = None
        self.decision = None  # a confirmed decision (DECISION:), on a prepared call
        self.raw = ""
        self.stopped = None  # (partial, change): the running turn this one stopped, directly or via a queued amend
        self.superseded_by = None
        self.carried = []  # context events taken over from the queued request this one amended
        self.error = None
        self.out = queue.Queue()
        self.log = []  # every protocol event sent, with its time

    def emit(self, event, **data):
        message = {"event": event, "id": self.id, "t": round(time.time(), 4), **data}
        self.log.append(message)
        self.out.put(message)
        return message

    def stream(self):
        """Protocol events until (and including) "done"."""
        while True:
            message = self.out.get()
            yield message
            if message["event"] == "done":
                return


FINISHED = ("completed", "superseded", "cancelled", "failed")


def carried_context(events):
    """The events of a queued request that an amend supersedes which the
    amend must still deliver (Brain.submit): all but its user words. Those
    are the partial (or an earlier correction of it) that the amend's final
    transcript replaces; a user event that is neither is another turn's
    final words, which nothing replaces, so it is kept."""
    return [e for e in events if not (e.get("type") == "user" and (e.get("partial") or e.get("corrects")))]


def inherit_stop(stopped, change):
    """Request.stopped for an amend of a queued request that had itself
    stopped a running turn (Brain.submit). stopped: that request's
    (partial, change), the partial being the words the stopped turn worked
    on; change: this amend's "change" against the queued request's words.
    The agent may reuse its work only if every step went on from the words
    before ("extends" twice); otherwise it drops it ("differs")."""
    partial, before = stopped
    return partial, "extends" if before == "extends" and change == "extends" else "differs"


def workspace_facts(cwd, when=None):
    """Facts the brain can answer from without a tool call (--prefetch-facts):
    the workspace's repositories and the branch each is on, read from each
    checkout's .git/HEAD (no git process, nothing written)."""
    repos = []
    for name in sorted(os.listdir(cwd)):
        path = os.path.join(cwd, name)
        if name.startswith(".") or not os.path.isdir(path):
            continue
        dirs = [(name, path)]
        if not os.path.exists(os.path.join(path, ".git")):
            # one level down: third-party/<agent> clones
            dirs = [(f"{name}/{sub}", os.path.join(path, sub)) for sub in sorted(os.listdir(path))
                    if os.path.exists(os.path.join(path, sub, ".git"))]
        for label, repo in dirs:
            branch = head_branch(repo)
            if branch is not None:
                repos.append(f"{label} (on {branch})")
    stamp = time.strftime("%H:%M", time.localtime(when or time.time()))
    return (f"Workspace facts, read at {stamp} (they may have changed since; check if it matters): the workspace "
            f"{cwd} holds {len(repos)} repositories: " + ", ".join(repos) + ".")


def head_branch(repo):
    """The branch checked out in `repo` from its .git/HEAD; "a detached HEAD"
    when it is a commit; None when `repo` is not a git checkout."""
    git = os.path.join(repo, ".git")
    try:
        if os.path.isfile(git):
            with open(git) as f:
                pointer = f.read().strip()
            if not pointer.startswith("gitdir:"):
                return None
            git = os.path.join(repo, pointer[len("gitdir:"):].strip())
        with open(os.path.join(git, "HEAD")) as f:
            head = f.read().strip()
    except OSError:
        return None
    return head[len("ref: refs/heads/"):] if head.startswith("ref: refs/heads/") else "a detached HEAD"


class Brain:
    """The agent, optionally behind a live responder."""

    def __init__(self, agent, responder, name, cwd, telemetry=None, facts=False, brief=None):
        self.agent = agent
        self.brief = brief  # a prepared call's brief (Markdown), for the first prompt
        self.responder = responder
        self.cwd = cwd
        self.telemetry = telemetry
        self.facts = facts
        self.lock = threading.Lock()  # one think() turn at a time
        self.req_lock = threading.Lock()  # guards every Request's state
        self.requests = {}  # id -> Request (the most recent MAX_REQUESTS)
        self.thinker_primed = False
        # The inbox call (item()): the current item, each item's session, a session
        # prepared ahead for the next one, the next item's brief for the long arm's
        # one session, and the earlier items' transcripts on file for a fresh one.
        self.item_n = None
        self.item_sessions = {}
        self.spare_session = None
        self.pending_item = None
        self.history = None
        repos = sorted(d for d in os.listdir(cwd) if os.path.isdir(os.path.join(cwd, d)) and not d.startswith("."))
        self.system = live.system_prompt(name, cwd, repos)

    MAX_REQUESTS = 500

    def prepare_session(self):
        """POST /v1/brain/session: a fresh session, made now for the next item of
        an inbox call, so switching to it does not wait for session/new."""
        started = time.time()
        with self.lock:  # never while a turn runs: open_turn would cancel it
            self.spare_session = self.agent.new_session(self.cwd)
        return {"status": "completed", "session": self.spare_session, "elapsed": round(time.time() - started, 3)}

    def item(self, body):
        """POST /v1/brain/item: the inbox call moves to item `n`, with its brief.

        body: {"n", "brief", "fresh": bool, "history"?: path}. Fresh (the
        reset arm): a new session (the one prepared ahead, if any), primed with
        this brief and told where the earlier items' transcripts are. Not fresh
        (the long arm, and every call's first item): the same session; from the
        second item on, the next update tells it the call moved on."""
        started = time.time()
        n, brief = body.get("n"), (body.get("brief") or "").strip() or None
        with self.lock:
            if body.get("fresh"):
                sid, self.spare_session = self.spare_session, None
                self.agent.session_id = sid or self.agent.new_session(self.cwd)
                self.thinker_primed = False
                self.brief, self.history, self.pending_item = brief, body.get("history"), None
            elif self.item_n is None or not self.thinker_primed:
                self.brief = brief  # not primed yet: the first prompt carries it
            else:
                self.pending_item = (n, brief)
            self.item_n = n
            self.item_sessions[n] = self.agent.session_id
        return {"status": "completed", "session": self.agent.session_id, "elapsed": round(time.time() - started, 3)}

    def think(self, events, name):
        """One conductor update in, (note or None, raw reply) out (the
        non-streaming form of submit())."""
        req = self.submit({"events": events, "name": name})
        done = [m for m in req.stream()][-1]
        return done.get("note"), done.get("raw", "")

    def submit(self, body):
        """Accept one /v1/brain/events body; the request runs on its own
        thread and its events go to Request.out.

        body: {"id"?, "name"?, "events": [...], "amends"?: <request id>,
        "change"?: "extends" | "differs"}. Events: {"type":
        "conversation_start"}, {"type": "user", "text", "partial"?,
        "corrects"?, "change"?}, {"type": "talker", "text", "interrupted"?},
        {"type": "talker_interrupted", "heard"}, {"type": "note", "text",
        "status": "spoken" | "interrupted" | "withdrawn"}, {"type": "screen",
        "trigger", "app", "window", "focus", "selection", "identifiers",
        "text", "sources", "errors"} (describe_screen).

        With "amends", the request it names is superseded: if it is still
        queued it never runs, if it is running its turn is cancelled
        (session/cancel) and it ends with status "superseded" and no note,
        and this request's prompt says so. If it already finished, nothing
        is cancelled; the "accepted" event reports its state ("completed")
        so the client knows its answer is stale.

        A queued target never reaches the agent, so the context it carried
        (screen readings, what the talker said, note fates, a conversation
        start: everything but the user words this request corrects) would be
        lost: it is carried over into this request, ahead of its own events
        (carried_context). That includes what the target itself carried, so
        a chain of amends of queued requests delivers every event once. If
        the target had itself stopped a running turn (Request.stopped), the
        agent has not yet been told so, and this request tells it
        (inherit_stop). A running target's prompt was already sent, so
        nothing is carried from it. Either way each event reaches the agent
        once: the target and this request are decided under req_lock, and
        _run checks the state under the same lock before it prompts.
        """
        rid = str(body.get("id") or uuid.uuid4().hex)
        req = Request(rid, list(body.get("events", [])), body.get("amends"), body.get("change"))
        target_state = None
        with self.req_lock:
            if rid in self.requests:
                raise ValueError(f"request id {rid!r} is already in use")
            self.requests[rid] = req
            while len(self.requests) > self.MAX_REQUESTS:
                self.requests.pop(next(iter(self.requests)))
            target = self.requests.get(req.amends) if req.amends else None
            if req.amends and target is None:
                target_state = "unknown"
            elif target is not None:
                target_state = target.state
                if target.state in ("queued", "running"):
                    partial = next((e.get("corrects") for e in req.events if e.get("corrects")), None)
                    target.state = "superseded"
                    target.superseded_by = rid
                    if target_state == "queued":
                        req.carried = carried_context(target.events)
                        req.events = req.carried + req.events
                        if target.stopped is not None:
                            # The target itself amended a running request: the
                            # agent was never told that turn was stopped, so
                            # this request tells it instead (inherit_stop).
                            req.stopped = inherit_stop(target.stopped, req.change)
                    if target_state == "running":
                        req.stopped = (partial or "", req.change)
                        self.agent.cancel_turn(target.turn)
        accepted = {"amends": {"id": req.amends, "state": target_state}} if req.amends else {}
        req.emit("accepted", **accepted)
        threading.Thread(target=self._run, args=(req, body.get("name", "Harbor")), daemon=True).start()
        return req

    def cancel(self, rid):
        """POST /v1/brain/cancel: stop request `rid` if it has not finished.
        Returns {"id", "state": its state now, "cancelled": whether this call
        stopped it}. A request that already finished keeps its state
        ("completed", ...), and its answer is the client's to discard."""
        with self.req_lock:
            req = self.requests.get(rid)
            if req is None:
                return {"id": rid, "state": "unknown", "cancelled": False}
            if req.state in FINISHED:
                return {"id": rid, "state": req.state, "cancelled": False}
            was = req.state
            req.state = "cancelled"
            if was == "running":
                self.agent.cancel_turn(req.turn)
            return {"id": rid, "state": "cancelled", "cancelled": True}

    def verdict(self, body):
        """POST /v1/brain/verdict: the call's final verdict (VERDICT_PROMPT) as text.

        body: {"transcript": [{"role", "turn", "text"}], "decisions": [{"turn", "text"}], "name"?}.
        Asked in the same session, after any running update (the lock), so
        the agent answers with all it learned on the call; a session never
        primed (no update reached it) gets the thinker instructions and the
        brief first, as _prompt gives them. Returns {"status": "completed" |
        "failed", "verdict", "elapsed", "error"?}. Nothing is written."""
        started = time.time()
        prompt = verdict_prompt(list(body.get("transcript") or []), list(body.get("decisions") or []),
                                list(body.get("open") or []))
        n = body.get("item")
        if n is not None:
            # An inbox call: one verdict per item, asked in that item's own session.
            prompt = (f"This verdict is for item {n} of the call only: the question of that item's brief, "
                      f"and what was said while it was discussed.\n\n") + prompt
        try:
            with self.lock:
                current = self.agent.session_id
                session = self.item_sessions.get(n, current)
                if session == current and self.thinker_primed and self.pending_item is not None \
                        and self.pending_item[0] == n:
                    # The long arm's next item, not yet told to the session (no update
                    # on it came, window 4b): this verdict tells it, once, as _prompt would.
                    pn, pbrief = self.pending_item
                    self.pending_item = None
                    prompt = ITEM_SWITCH.format(n=pn, brief=pbrief or "(none)") + "\n\n" + prompt
                if session == current and not self.thinker_primed:
                    if self.brief:
                        prompt = CALL_BRIEF.format(brief=self.brief.strip()) + "\n\n" + prompt
                    prompt = THINKER_INSTRUCTIONS.format(name=body.get("name", "Harbor")) + "\n\n" + prompt
                    self.thinker_primed = True
                self.agent.session_id = session
                try:
                    turn = self.agent.open_turn(prompt)
                    text = "".join(turn.text_chunks()).strip()
                finally:
                    self.agent.session_id = current
        except Exception as e:  # noqa: BLE001 - reported to the caller, which records it
            log(f"verdict failed: {e}")
            return {"status": "failed", "verdict": "", "error": str(e), "elapsed": round(time.time() - started, 3)}
        return {"status": "completed", "verdict": text, "elapsed": round(time.time() - started, 3)}

    def _prompt(self, req, name):
        lines = describe(req.events, req.stopped)
        if self.facts and any(e.get("type") == "conversation_start" for e in req.events):
            lines.insert(0, f"({workspace_facts(self.cwd)})")
        prompt = "[voice conversation update]\n" + "\n".join(lines) + "\n\nReply with NOTE: ... or NOTHING."
        if self.pending_item is not None and self.thinker_primed:
            n, brief = self.pending_item
            self.pending_item = None
            prompt = ITEM_SWITCH.format(n=n, brief=brief or "(none)") + "\n\n" + prompt
        if not self.thinker_primed:
            if self.history:
                prompt = HISTORY_NOTE.format(path=self.history) + "\n\n" + prompt
            if self.brief:
                prompt = CALL_BRIEF.format(brief=self.brief.strip()) + "\n\n" + prompt
            prompt = THINKER_INSTRUCTIONS.format(name=name) + "\n\n" + prompt
            self.thinker_primed = True
        return prompt

    def _progress(self, req, entry):
        """Turn trace entries the client sees as "working" events (not
        findings): tool calls starting and finishing."""
        if entry["what"] == "tool_call":
            req.emit("working", tool=entry.get("title"), kind=entry.get("kind"), status="started")
        elif entry["what"] == "tool_update" and entry.get("status") in ("completed", "failed"):
            req.emit("working", tool=entry.get("title"), status=entry["status"])

    def _run(self, req, name):
        try:
            with self.lock:
                with self.req_lock:
                    if req.state != "queued":
                        return  # superseded or cancelled while it waited; finally reports it
                    req.state = "running"
                    prompt = self._prompt(req, name)
                # The listener goes in with the prompt, not after it: the
                # agent's tool_call can be recorded before open_turn returns.
                turn = self.agent.open_turn(prompt, listeners=[lambda entry: self._progress(req, entry)])
                with self.req_lock:
                    req.turn = turn
                    if req.state != "running":
                        # Superseded or cancelled between the two locks: its
                        # cancel found no turn to stop, so stop it now.
                        self.agent.cancel_turn(turn)
                req.raw = "".join(turn.text_chunks()).strip()
        except Exception as e:  # report it as the request's outcome rather than hang the client
            log(f"request {req.id} failed: {e}")
            with self.req_lock:
                req.state = "failed"
            req.error = str(e)
        finally:
            with self.req_lock:
                if req.state == "running":
                    req.state = "completed"
                    req.decision = parse_decision(req.raw)
                    req.note = parse_note(strip_decision(req.raw))
                state, note = req.state, req.note if req.state == "completed" else None
                decision = req.decision if req.state == "completed" else None
            if decision:
                req.emit("decision", decision=decision)
            if note:
                req.emit("note", note=note)
            stop = req.turn.stop_reason if req.turn is not None else None
            req.emit("done", status=state, note=note, decision=decision, raw=req.raw, elapsed=round(time.time() - req.received, 3),
                     stop_reason=stop, superseded_by=req.superseded_by, error=req.error)

    def trace(self, rid=None):
        """GET /v1/brain/trace: each request's protocol events, its turn's ACP
        trace and the latency breakdown (telemetry.breakdown)."""
        with self.req_lock:
            reqs = [self.requests[rid]] if rid in self.requests else ([] if rid else list(self.requests.values()))
        out = []
        for req in reqs:
            turn = req.turn
            records = []
            if turn is not None and self.telemetry is not None and turn.trace:
                end = next((e["t"] for e in turn.trace if e["what"] == "prompt_result"), time.time())
                records = self.telemetry.between(turn.trace[0]["t"], end)
            entry = {
                "id": req.id, "state": req.state, "amends": req.amends, "change": req.change,
                "carried_events": len(req.carried),
                "stopped": None if req.stopped is None else {"partial": req.stopped[0], "change": req.stopped[1]},
                "received": req.received, "events": req.log, "note": req.note, "raw": req.raw,
                "turn": None if turn is None else {"trace": turn.trace, "stop_reason": turn.stop_reason},
                "telemetry": records, "breakdown": None, "prefetched_facts": self.facts,
            }
            try:
                entry["breakdown"] = None if turn is None else telemetry.breakdown(turn.trace, records)
            except Exception as e:  # one malformed record must not cost the whole trace
                entry["breakdown_error"] = f"{type(e).__name__}: {e}"
            out.append(entry)
        return out

    def respond(self, messages, text):
        """Yield the spoken reply to the user's latest words, `text`."""
        if self.responder is None:
            yield from self.agent.turn(text)
            return
        started = time.time()
        task, said = None, False
        # One responder generation at a time: an interrupted turn's generator
        # stops at its next chunk, so the next turn waits only briefly.
        with self.lock:
            first = None
            prefill = live.ROUTE if self.responder.prefills else ""
            reply = self.responder.stream(self.system, conversation(messages), prefill=prefill)
            if prefill:
                reply = itertools.chain([prefill], reply)
            for kind, value in live.split_decision(reply):
                if first is None:
                    first = time.time() - started
                    log(f"responder first output in {first:.2f}s")
                if kind == "agent":
                    task = value
                    log(f"responder hands to the agent: {task!r}")
                else:
                    said = True
                    yield value
        if task is None:
            return
        if not said:
            yield "Let me check."
        yield " "
        agent_started = time.time()
        first_agent = None
        for piece in self.agent.turn(f"{task}\n\n(The user said: \"{text}\")"):
            if first_agent is None:
                first_agent = time.time() - agent_started
                log(f"agent first words {first_agent:.2f}s after the hand-off")
            yield piece


def make_handler(brain):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):
            pass

        def _json(self, status, body):
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            path, _, query = self.path.partition("?")
            if path.rstrip("/").endswith("/models"):
                self._json(200, {"object": "list", "data": [{"id": "harbor", "object": "model", "owned_by": "agent-harbor"}]})
            elif path.rstrip("/").endswith("/brain/trace"):
                params = urllib.parse.parse_qs(query)
                self._json(200, {"requests": brain.trace((params.get("id") or [None])[0]),
                                 "warmup": getattr(brain.agent, "warmup", None)})
            else:
                self._json(404, {"error": "not found"})

        def do_POST(self):
            length = int(self.headers.get("Content-Length", 0))
            body = json.loads(self.rfile.read(length) or b"{}")
            if self.path.rstrip("/").endswith("/brain/events"):
                self._brain_events(body)
                return
            if self.path.rstrip("/").endswith("/brain/cancel"):
                result = brain.cancel(str(body.get("id", "")))
                log(f"cancel {result}")
                self._json(200, result)
                return
            if self.path.rstrip("/").endswith("/brain/item"):
                result = brain.item(body)
                log(f"item {body.get('n')} ({'fresh session' if body.get('fresh') else 'same session'}) "
                    f"in {result['elapsed']}s")
                self._json(200, result)
                return
            if self.path.rstrip("/").endswith("/brain/session"):
                result = brain.prepare_session()
                log(f"session {result['session']} prepared in {result['elapsed']}s")
                self._json(200, result)
                return
            if self.path.rstrip("/").endswith("/brain/verdict"):
                result = brain.verdict(body)
                log(f"verdict {result['status']} in {result['elapsed']}s")
                self._json(200, result)
                return
            text = last_user_text(body.get("messages", []))
            started = time.time()
            if not text.strip():
                # Turn detection can end a "turn" on noise that transcribes to
                # nothing. An error here makes clients (Pipecat) give up on the
                # LLM for good, so answer with an empty reply instead.
                log("empty user turn: replying with nothing")
                text = None
            else:
                log(f"user: {text!r}")
            if self.path.endswith("/chat/completions"):
                self._openai(body, text, started)
            elif self.path.endswith("/messages"):
                reply = "".join(brain.respond(body.get("messages", []), text) if text is not None else iter(()))
                log(f"reply in {time.time() - started:.2f}s: {reply!r}")
                self._json(200, {
                    "id": f"msg_{uuid.uuid4().hex}",
                    "type": "message",
                    "role": "assistant",
                    "model": "harbor",
                    "content": [{"type": "text", "text": reply}],
                    "stop_reason": "end_turn",
                })
            else:
                self._json(404, {"error": "not found"})

        def _brain_events(self, body):
            """One request; with "stream": true its events as NDJSON lines
            (application/x-ndjson, one JSON object per line, flushed as each
            happens), else only the final one as before."""
            log(f"conductor events{' (amends ' + str(body['amends']) + ')' if body.get('amends') else ''}: "
                f"{json.dumps(body.get('events', []))[:300]}")
            try:
                req = brain.submit(body)
            except ValueError as e:
                self._json(409, {"error": str(e)})
                return
            if not body.get("stream"):
                done = list(req.stream())[-1]
                log(f"thinker {done['status']} in {done['elapsed']:.2f}s: {done['raw'][:200]!r} -> note {done['note']!r}")
                self._json(200, {"id": req.id, "status": done["status"], "note": done["note"], "raw": done["raw"],
                                 "elapsed": done["elapsed"]})
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/x-ndjson")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            try:
                for message in req.stream():
                    data = (json.dumps(message) + "\n").encode()
                    self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
                    self.wfile.flush()
                    if message["event"] == "done":
                        log(f"thinker {message['status']} in {message['elapsed']:.2f}s: {message['raw'][:200]!r} "
                            f"-> note {message['note']!r}")
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError):
                # The conductor went away: the request runs on (its turn
                # holds the session), its answer goes nowhere.
                log(f"request {req.id}: the client hung up")

        def _openai(self, body, text, started):
            completion_id = f"chatcmpl-{uuid.uuid4().hex}"

            def chunk(delta, finish=None):
                return {
                    "id": completion_id,
                    "object": "chat.completion.chunk",
                    "created": int(time.time()),
                    "model": "harbor",
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
                }

            def pieces():
                return brain.respond(body.get("messages", []), text) if text is not None else iter(())

            if not body.get("stream"):
                reply = "".join(pieces())
                self._json(200, {
                    "id": completion_id,
                    "object": "chat.completion",
                    "created": int(time.time()),
                    "model": "harbor",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}],
                })
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()

            def send(payload):
                data = f"data: {payload}\n\n".encode()
                self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
                self.wfile.flush()

            first = None
            reply = []
            try:
                send(json.dumps(chunk({"role": "assistant", "content": ""})))
                for piece in pieces():
                    if first is None:
                        first = time.time() - started
                    reply.append(piece)
                    send(json.dumps(chunk({"content": piece})))
                send(json.dumps(chunk({}, "stop")))
                send("[DONE]")
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError):
                # The client hung up (barge-in): stop the agent's turn too.
                brain.agent.cancel()
            log(f"reply first chunk {first if first is None else round(first, 2)}s, "
                f"total {time.time() - started:.2f}s: {''.join(reply)!r}")

    return Handler


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--agent", choices=sorted(AGENTS), default="claude")
    parser.add_argument("--cwd", default=os.path.expanduser("~/ah/dev"), help="workspace the agent works in")
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--responder", default="local",
                        help="live responder in front of the agent: local[:mlx-model], anthropic[:model], "
                             "openai:model[@base-url], a fleet preset (gpu-server-001, llm-proxy), "
                             "or none (the agent answers every turn itself)")
    parser.add_argument("--name", default="Harbor", help="the Manager's name, as the responder calls itself")
    parser.add_argument("--model", help="model for the agent, e.g. haiku or sonnet (Claude: ANTHROPIC_MODEL)")
    parser.add_argument("--allow-all", action="store_true",
                        help="let the agent edit files and run commands without asking (default: read-only tools only)")
    parser.add_argument("--trace", action="store_true",
                        help="Claude Code: receive its OpenTelemetry log events (model requests, tools) on a local "
                             "port, for the latency breakdown in GET /v1/brain/trace (telemetry.py)")
    parser.add_argument("--prefetch-facts", action="store_true",
                        help="tell the thinker, at each conversation start, the workspace's repositories and their "
                             "branches (read from .git/HEAD), so it can answer those without a tool call")
    parser.add_argument("--brief", metavar="PATH",
                        help="a prepared call's brief (Markdown): the thinker's first prompt carries it in full, "
                             "and it reports confirmed decisions (DECISION:)")
    parser.add_argument("--agent-command", help="run this ACP agent command instead of --agent's (tests: a scripted "
                                                "agent)")
    parser.add_argument("--port-file", help="write the port actually bound here once serving (with --port 0)")
    args = parser.parse_args()

    env = dict(os.environ)
    if args.model:
        # Claude Code reads its model from ANTHROPIC_MODEL; other adapters
        # take their own settings.
        env["ANTHROPIC_MODEL"] = args.model
    receiver = None
    if args.trace:
        receiver = telemetry.OtlpLogReceiver()
        env.update(telemetry.claude_code_env(receiver.endpoint))
        log(f"telemetry receiver on {receiver.endpoint}")
    command = shlex.split(args.agent_command) if args.agent_command else AGENTS[args.agent]
    agent = AcpAgent(command, args.cwd, args.allow_all, env, agent=args.agent)
    responder = None if args.responder == "none" else live.make_responder(args.responder)
    if responder is not None:
        started = time.time()
        warm = "".join(responder.stream("Reply with one word.", [{"role": "user", "content": "Ready?"}], max_tokens=4))
        log(f"live responder {args.responder} ({responder.model_id}) warm in {time.time() - started:.1f}s: {warm.strip()!r}")
    agent.start(args.cwd)
    brief = open(args.brief).read() if args.brief else None
    brain = Brain(agent, responder, args.name, args.cwd, telemetry=receiver, facts=args.prefetch_facts, brief=brief)
    server = ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(brain))
    port = server.server_address[1]
    log(f"{args.agent} brain on http://127.0.0.1:{port}/v1 (cwd {args.cwd}, "
        f"{'all tools' if args.allow_all else 'read-only tools'}, responder {args.responder}"
        f"{', prefetched facts' if args.prefetch_facts else ''}{', trace' if args.trace else ''})")
    if args.port_file:
        with open(args.port_file + ".tmp", "w") as f:
            f.write(str(port))
        os.replace(args.port_file + ".tmp", args.port_file)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        agent.proc.terminate()


if __name__ == "__main__":
    main()
