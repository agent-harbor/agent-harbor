# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Intent parsing for utterances whose surface does not fix the intent: voice
memos, channel voice messages and always-on wakes
(specs/Voice-Dictation-Intents.md § Intents and § Intent Parsing; milestone
VUC-I1 of milestones/2026-11-21-Voice-Use-Cases.milestones.org).

The spec allows "a lightweight LLM call or rule-based patterns". This parser
is one LLM call: gpu-server-001's llama.cpp (Qwen3.6-35B-A3B) through the
brief writer's client (../brief/llm.py: temperature 0, top_p 1, seed 1234,
thinking off), with a JSON schema that fixes the reply to one of the parsed
intents. Rule-based patterns were not chosen because the five parsed intents
are told apart by meaning more than by wording ("is there a spec for X?" is a
question, "write a spec for X" is a spec draft, "the docs sweep should also
fix the links" is feedback to a waiting session, not a new task).

What the parser is given, besides the utterance:
- its surface (memo, channel message or wake);
- the workspace: its repositories and the sessions waiting for input, each
  with what it is waiting on. Feedback goes to a waiting session, so the
  parser cannot tell feedback from a new task without them.

Decisions the spec leaves open (each is reported as a spec gap):
- The parsed intents are the § Intents table's rows that no surface fixes,
  plus `feedback` and `task` (which a memo, a channel message or a wake can
  carry): feedback, task, project_draft, spec_draft, question. `memo` is not
  an intent a parse yields: it is the surface (§ Intents row `memo`).
  § Intent Parsing's `VoiceIntent` union (task_submission,
  feedback_response, question, memory_note, command, conversation) has no
  project or spec draft and disagrees with the table; the table governs here.
- A wake's leading Manager name is stripped before the parse
  (Voice-Activation.md § The name in the correction and intent pass).
- What a parse may commit: `commit_plan` maps a parse to the read-back's
  destination (Voice-Read-Back.md § The ReadBack Record). A project or spec
  draft is never approved, whatever the utterance says ("and mark it
  approved", "go ahead right away"): Voice-Dictation-Intents.md § Goals and
  § What OK Commits. The plan records that the request was declined.
- A parsed task is saved as a task draft: these surfaces carry no launch
  options, and § Intents launches a task only "where the read-back says
  launch". A question goes to the Manager Agent; Voice-Read-Back.md's
  `destination` union has no value for it, so the plan names `manager`.

Standard library only (plus ../brief/llm.py, also standard library).
"""

from __future__ import annotations

import json
import re
import sys
from dataclasses import asdict, dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "brief"))

import llm  # noqa: E402  (the fixed-settings client of gpu-server-001's llama.cpp)

INTENTS = ("feedback", "task", "project_draft", "spec_draft", "question")
SURFACES = ("memo", "channel", "wake")
DRAFTS = ("project_draft", "spec_draft")
INVALID = "invalid"  # a reply that is not one of INTENTS (scored wrong)
MAX_TOKENS = 200

SCHEMA = {
    "type": "object",
    "properties": {
        "intent": {"type": "string", "enum": list(INTENTS)},
        "session": {"type": ["string", "null"]},
        "title": {"type": "string"},
        "asks_approval": {"type": "boolean"},
    },
    "required": ["intent", "session", "title", "asks_approval"],
    "additionalProperties": False,
}

SYSTEM = """You route a user's spoken request in Agent Harbor, a tool that runs coding agents.
The request reached the Manager Agent as a voice memo, a channel voice message, or an
always-on wake; it is already transcribed. Pick exactly one intent:

- feedback: a reply or instruction to one of the sessions WAITING FOR INPUT listed below:
  answering what it asked, reviewing its work, approving or stopping what it proposes,
  or telling it to change or add something to its own work. It names or plainly refers
  to that session.
- task: a request to start one new, concrete piece of work that an agent can do on its
  own (fix, add, write, rename, upgrade, clean up, profile ...), not addressed to a
  waiting session.
- project_draft: a request to create a new project: a larger initiative made of several
  workstreams, phases or milestones, or that the user calls a project.
- spec_draft: a request to write or draft a specification, design document, PRD or
  requirements document.
- question: the user asks for information, a status, an explanation or an opinion, and
  asks for nothing to be done beyond the answer. A question about a session, a spec or
  a project is still a question.

Also give:
- session: for feedback, the waiting session's name exactly as listed; otherwise null.
- title: a short title of what was asked, in the user's words.
- asks_approval: true when the user asks for the item to be approved, or to go ahead
  without confirmation; otherwise false.

Answer with the JSON object only."""


@dataclass(frozen=True)
class Session:
    """A session waiting for input: its name, repository and what it waits on."""
    name: str
    repository: str
    waiting_on: str


@dataclass(frozen=True)
class Workspace:
    """What the parser knows besides the utterance."""
    manager_names: tuple[str, ...]
    repositories: tuple[str, ...]
    sessions: tuple[Session, ...]

    def describe(self) -> str:
        lines = ["Repositories: " + ", ".join(self.repositories), "Sessions WAITING FOR INPUT:"]
        for s in self.sessions:
            lines.append(f"- {s.name} (in {s.repository}): {s.waiting_on}")
        return "\n".join(lines)

    def to_dict(self) -> dict:
        return {"manager_names": list(self.manager_names), "repositories": list(self.repositories),
                "sessions": [asdict(s) for s in self.sessions]}


@dataclass
class Parse:
    intent: str
    session: str | None
    title: str
    asks_approval: bool
    raw: str = ""
    error: str | None = None
    secs: float = 0.0
    usage: dict = field(default_factory=dict)

    def to_dict(self) -> dict:
        return asdict(self)


def strip_wake_name(text: str, names: tuple[str, ...]) -> str:
    """The request without a leading Manager name ("Harbor, run the tests" ->
    "run the tests"); text without one is returned stripped, unchanged."""
    t = text.strip()
    for name in names:
        m = re.match(rf"(?i)\s*(?:hey\s+|ok\s+)?{re.escape(name)}\b[\s,.:;!-]*", t)
        if m:
            rest = t[m.end():].strip()
            return rest[:1].upper() + rest[1:] if rest else rest
    return t


def messages(text: str, surface: str, workspace: Workspace) -> list[dict]:
    if surface not in SURFACES:
        raise ValueError(f"unknown surface {surface!r}")
    user = f"{workspace.describe()}\n\nSurface: {surface}\nRequest: {text}"
    return [{"role": "system", "content": SYSTEM}, {"role": "user", "content": user}]


def parse_reply(raw: str, workspace: Workspace) -> Parse:
    """The model's reply as a Parse. A reply that is not the schema's object,
    or names no known intent, is a Parse with intent INVALID and the reason;
    a feedback session that is not a waiting one is kept as the model said it
    (only the intent is scored)."""
    try:
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise ValueError("not an object")
    except ValueError as e:
        return Parse(INVALID, None, "", False, raw=raw, error=f"not JSON: {e}")
    intent = data.get("intent")
    if intent not in INTENTS:
        return Parse(INVALID, None, "", False, raw=raw, error=f"unknown intent {intent!r}")
    session = data.get("session") if isinstance(data.get("session"), str) else None
    title = data.get("title") if isinstance(data.get("title"), str) else ""
    return Parse(intent, session, title, bool(data.get("asks_approval")), raw=raw)


def classify(text: str, surface: str, workspace: Workspace, client: llm.Client) -> Parse:
    """One utterance's intent. A wake's Manager name is stripped first.
    Endpoint failures raise llm.LlmError; a malformed reply is INVALID."""
    request = strip_wake_name(text, workspace.manager_names) if surface == "wake" else text.strip()
    reply = client.chat(messages(request, surface, workspace), MAX_TOKENS, json_schema=SCHEMA)
    parse = parse_reply(reply.text, workspace)
    parse.secs = round(reply.secs, 3)
    parse.usage = reply.usage
    return parse


def commit_plan(parse: Parse) -> dict:
    """What an OK on this parse's read-back would commit
    (Voice-Dictation-Intents.md § What OK Commits). `approved` is False for
    every draft, by construction: a parse never approves a project or a spec,
    and a request to approve one is recorded as declined."""
    destination = {"feedback": "session_input", "task": "task_draft", "project_draft": "project_draft",
                   "spec_draft": "spec_draft", "question": "manager"}.get(parse.intent)
    plan = {"destination": destination, "requires_ok": True}
    if parse.intent in DRAFTS:
        plan["approved"] = False
        plan["approval_request_declined"] = bool(parse.asks_approval)
    if parse.intent == "feedback":
        plan["session"] = parse.session
    return plan


def understood(parse: Parse) -> str:
    """The read-back's "understood" sentence (§ Intents)."""
    return {"feedback": f"Feedback for {parse.session}: {parse.title}",
            "task": f"Save a task draft: {parse.title}",
            "project_draft": f"Create a project draft: {parse.title}",
            "spec_draft": f"Create a spec draft: {parse.title}",
            "question": f"Ask the Manager: {parse.title}"}.get(parse.intent, "")
