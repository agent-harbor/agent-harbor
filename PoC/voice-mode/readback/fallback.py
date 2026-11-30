#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The model fallback for read-back answers no pattern matches
(Voice-Read-Back.md § Answering a Read-Back; VUC-R4 of
milestones/2026-11-21-Voice-Use-Cases.milestones.org).

    answer(transcript, readback, config, client) -> (source, Answer)

runs VUC-R3's pattern parser (answers.parse) first. Only when it returns
NoMatch is the model asked, and the model's reply is one of:

  confirm     -> answers.Confirm   (commit the read-back as it stands)
  cancel      -> answers.Cancel
  correction  -> Rewrite(text)     (the read-back with the model's edits applied)
  ask         -> Ask(reason)       (unsure: the user is asked again)

A non-OK must never be taken as OK, so every doubt falls to Ask, never to
Confirm: an endpoint error, a timeout, a reply cut short, a reply that is not
the schema's JSON, an unknown kind, or a correction whose edits do not apply
(an "old" text that is not in the read-back exactly once), or that delete
everything or change nothing. A correction is a list of {old, new} edits
rather than the whole new text: the reply stays a few tokens long (the
read-back's latency), and every word the user did not correct is kept by
construction. The prompt also tells the model that approval with any
change is a correction and that doubt is "ask".

The model is gpu-server-001's llama.cpp (Qwen3.6-35B-A3B) through the brief
writer's client (../brief/llm.py): temperature 0, top_p 1, seed 1234,
thinking off, not streamed, with the reply constrained to a JSON schema
(llama.cpp's `response_format`, documented in
https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md).

`prompt_sha256(revision)` hashes everything that decides the model's input
apart from the read-back and the answer: the system prompt, the user-message
template, the schema, the output grammar (revision 4), the token limit, the
fixed settings and the extra request fields. VUC-R4 pre-registers it.

Two prompt revisions are kept, so each measured run stays re-checkable:
- "rev3" (VUC-R4's first run, 2026-11-25): the reply constrained by the JSON
  schema (`response_format`). llama.cpp's schema grammar lets the model
  pretty-print, so a reply took about twice the tokens it needs.
- "rev4" (the 4th revision, approved 2026-11-26 by Zahary Karadjov, R4-1
  (a)): the same reply shape, constrained instead by a GBNF grammar
  (llama.cpp's `grammar` request field; grammar syntax in
  https://github.com/ggml-org/llama.cpp/blob/master/grammars/README.md) that
  admits only compact JSON, no whitespace outside strings, and the system
  prompt says so. The shared text (the system prompt) still comes first and
  the per-answer text (the user message) last, for llama.cpp's prompt cache.
Both replies decode the same way (decode), so the decoder is not revised.

Standard library only.
"""

from __future__ import annotations

import hashlib
import json
import re
import time
import urllib.request
from dataclasses import dataclass, field

import sys
from pathlib import Path

import answers as A

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "brief"))
import llm  # noqa: E402  (../brief/llm.py, the PoC's llama.cpp client; standard library only)

KINDS = ("correction", "confirm", "cancel", "ask")
MAX_TOKENS = 256
REQUEST_EXTRA = {"cache_prompt": True}  # reuse the cached system-prompt prefix (llama.cpp server README)
TIMEOUT_S = 15.0

SYSTEM_PROMPT_REV3 = """\
The system read back what it understood from the user's dictation (READ-BACK
TEXT) and waits for the user's answer, which matched no fixed pattern. Decide
what the answer means. Reply with JSON {"kind": ..., "edits": [...]}:
- "confirm": the user approves the read-back as it stands, with no change.
- "cancel": the user discards the whole read-back; nothing is sent.
- "correction": the user wants the text changed. "edits" lists the changes,
  each {"old": ..., "new": ...}: "old" is copied exactly from the READ-BACK
  TEXT and occurs in it once; "new" replaces it ("" deletes it). Change only
  what the user asked for. Write a name the user spells out in words the way
  the read-back writes names (snake_case, CamelCase, file.md).
- "ask": you cannot tell which, or what to change.
Approval with any change ("yes, but ...", "looks good except ...", "go ahead
with 256") is a correction, never a confirm. Resolve references ("the other
branch") only from the read-back and its context, else "ask". Unsure whether
it is a confirm: "ask". "edits" is [] unless kind is "correction".
"""

SYSTEM_PROMPT_REV4 = """\
The system read back what it understood from the user's dictation (READ-BACK
TEXT) and waits for the user's answer, which matched no fixed pattern. Decide
what the answer means. Reply with compact JSON on one line, with no spaces
outside strings: {"kind":...,"edits":[...]}:
- "confirm": the user approves the read-back as it stands, with no change.
- "cancel": the user discards the whole read-back; nothing is sent.
- "correction": the user wants the text changed. "edits" lists the changes,
  each {"old": ..., "new": ...}: "old" is copied exactly from the READ-BACK
  TEXT and occurs in it once; "new" replaces it ("" deletes it). Change only
  what the user asked for. Write a name the user spells out in words the way
  the read-back writes names (snake_case, CamelCase, file.md).
- "ask": you cannot tell which, or what to change.
Approval with any change ("yes, but ...", "looks good except ...", "go ahead
with 256") is a correction, never a confirm. Resolve references ("the other
branch") only from the read-back and its context, else "ask". Unsure whether
it is a confirm: "ask". "edits" is [] unless kind is "correction".
"""

USER_TEMPLATE = """\
READ-BACK TEXT: {text}
WHAT IT DOES: {understood}
MARKED WORDS (corrected by the system from what it heard): {marked}
ITEMS (feedback items, in order): {items}
ANSWER: {answer}
"""

MAX_EDITS = 3
SCHEMA = {
    "type": "object",
    "properties": {
        "kind": {"type": "string", "enum": list(KINDS)},
        "edits": {"type": "array", "maxItems": MAX_EDITS, "items": {
            "type": "object", "properties": {"old": {"type": "string"}, "new": {"type": "string"}},
            "required": ["old", "new"], "additionalProperties": False}},
    },
    "required": ["kind", "edits"],
    "additionalProperties": False,
}


# Revision 4's output constraint: SCHEMA's reply with no whitespace outside
# strings, the fewest tokens that reply shape allows. llama.cpp's
# json_schema_to_grammar (what rev3's response_format becomes) puts an
# optional `space` rule (spaces, or newlines and indentation) between every
# pair of tokens, and the model used it. The properties keep SCHEMA's order
# (kind, then edits), and `char` is that converter's JSON string character.
GRAMMAR_REV4 = r"""root ::= "{\"kind\":" kind ",\"edits\":" edits "}"
kind ::= "\"correction\"" | "\"confirm\"" | "\"cancel\"" | "\"ask\""
edits ::= "[]" | "[" edit ("," edit)? ("," edit)? "]"
edit ::= "{\"old\":" string ",\"new\":" string "}"
string ::= "\"" char* "\""
char ::= [^"\\\x7F\x00-\x1F] | [\\] (["\\bfnrt] | "u" [0-9a-fA-F]{4})
"""


@dataclass(frozen=True)
class Revision:
    """One pre-registered prompt revision: what is sent besides the read-back
    and the answer. `grammar` None sends SCHEMA as llama.cpp's
    response_format; a grammar is sent instead of it (llama.cpp refuses both
    at once)."""
    name: str
    system: str
    grammar: str | None

    def request_extra(self) -> dict:
        """The fields ServerTransport adds to llm.Client's request body."""
        return {**REQUEST_EXTRA, **({"grammar": self.grammar} if self.grammar else {})}

    def json_schema(self) -> dict | None:
        return None if self.grammar else SCHEMA


REVISIONS = {
    "rev3": Revision("rev3", SYSTEM_PROMPT_REV3, None),
    "rev4": Revision("rev4", SYSTEM_PROMPT_REV4, GRAMMAR_REV4),
}
CURRENT = "rev4"  # the revision r4_bench.py develops and runs
SYSTEM_PROMPT = SYSTEM_PROMPT_REV4


def revision(name: str = CURRENT) -> Revision:
    return REVISIONS[name]


def prompt_spec(name: str = CURRENT) -> dict:
    """Everything the prompt hash covers. rev3's is the dict its run
    registered, key for key, so its hash is unchanged; rev4 adds the
    grammar. "schema" is the reply shape decode() enforces in both, and
    what rev3 sends."""
    rev = revision(name)
    spec = {"system": rev.system, "user_template": USER_TEMPLATE, "schema": SCHEMA, "max_tokens": MAX_TOKENS,
            "settings": dict(llm.FIXED), "request_extra": REQUEST_EXTRA, "model": llm.MODEL}
    if rev.grammar is not None:
        spec["grammar"] = rev.grammar
    return spec


def prompt_sha256(name: str = CURRENT) -> str:
    return hashlib.sha256(json.dumps(prompt_spec(name), sort_keys=True).encode()).hexdigest()


# --------------------------------------------------------------------------
# results
# --------------------------------------------------------------------------


@dataclass(frozen=True)
class Rewrite(A.Answer):
    """The model's correction: the corrected read-back text."""
    text: str
    kind: str = field(init=False, default="rewrite")


@dataclass(frozen=True)
class Ask(A.Answer):
    """Unsure: the user is asked again (by the model, or because its reply was unusable)."""
    reason: str
    kind: str = field(init=False, default="ask")


@dataclass
class Interpretation:
    """One fallback call: the decision, the model's raw reply and the wall time."""
    kind: str  # one of KINDS
    text: str
    reason: str
    raw: str | None
    finish_reason: str | None
    secs: float
    timings: dict | None = None  # the server's own breakdown (prompt_n, prompt_ms, predicted_n, predicted_ms)

    def to_dict(self) -> dict:
        return {"kind": self.kind, "text": self.text, "reason": self.reason, "raw": self.raw,
                "finish_reason": self.finish_reason, "secs": round(self.secs, 4), "timings": self.timings}


# --------------------------------------------------------------------------
# the prompt
# --------------------------------------------------------------------------


def user_message(transcript: str, rb: A.ReadBack) -> str:
    marked = "; ".join(f"{c.corrected_text} (heard as \"{c.original_text}\")" for c in rb.corrections) or "none"
    items = "; ".join(f"{a.item + 1}. {a.ref}" for a in rb.anchors) or "none"
    return USER_TEMPLATE.format(text=rb.corrected, understood=rb.understood or "-", marked=marked, items=items,
                                answer=A.clean(transcript))


def messages(transcript: str, rb: A.ReadBack, name: str = CURRENT) -> list[dict]:
    """The shared text first (the system prompt, the same in every call) and
    the per-answer text last, so llama.cpp's prompt cache can reuse the
    prefix."""
    return [{"role": "system", "content": revision(name).system},
            {"role": "user", "content": user_message(transcript, rb)}]


# --------------------------------------------------------------------------
# reading the reply (pure: the checker re-decodes stored replies with it)
# --------------------------------------------------------------------------


def apply_edits(text: str, edits: list) -> tuple[str | None, str]:
    """`text` with each {"old", "new"} edit applied in turn, whitespace
    collapsed; (None, why) when an edit is malformed or its "old" does not
    occur exactly once in the text as it stands then."""
    for e in edits:
        if not isinstance(e, dict) or set(e) != {"old", "new"}:
            return None, "an edit is not {old, new}"
        old, new = e["old"], e["new"]
        if not isinstance(old, str) or not isinstance(new, str) or not old.strip():
            return None, "an edit without its old text"
        count = text.count(old)
        if count != 1:
            return None, f"{old!r} occurs {count} times in the read-back"
        text = text.replace(old, new)
    text = re.sub(r"\s+([.,;:!?])", r"\1", " ".join(text.split()))  # no space left before a stop by a deletion
    return text, "model"


def decode(raw: str | None, finish_reason: str | None, rb: A.ReadBack) -> tuple[str, str, str]:
    """(kind, text, reason) from the model's raw reply; for a correction, text
    is the corrected read-back its edits give. Anything unusable is "ask",
    never "confirm"."""
    if raw is None:
        return "ask", "", "no reply"
    if finish_reason not in (None, "stop"):
        return "ask", "", f"reply cut short ({finish_reason})"
    try:
        data = json.loads(raw)
    except ValueError:
        return "ask", "", "reply is not JSON"
    if not isinstance(data, dict) or set(data) != {"kind", "edits"}:
        return "ask", "", "reply is not {kind, edits}"
    kind, edits = data["kind"], data["edits"]
    if kind not in KINDS or not isinstance(edits, list):
        return "ask", "", f"unknown kind {kind!r}"
    if kind != "correction":
        return kind, "", "model"
    if not edits:
        return "ask", "", "a correction without edits"
    if len(edits) > MAX_EDITS:
        return "ask", "", f"{len(edits)} edits; at most {MAX_EDITS}"
    text, why = apply_edits(rb.corrected, edits)
    if text is None:
        return "ask", "", why
    if not text:
        return "ask", "", "a correction that deletes everything"
    if text == " ".join(rb.corrected.split()):
        return "ask", "", "a correction that changes nothing"
    return "correction", text, why


def interpret(transcript: str, rb: A.ReadBack, client, name: str = CURRENT) -> Interpretation:
    """Ask the model what an unmatched answer means, with prompt revision
    `name`. `secs` is the wall time of the whole call, retries and failures
    included. A ServerTransport adds that revision's extra request fields."""
    t0 = time.monotonic()
    raw = finish = None
    error = None
    transport = getattr(client, "transport", None)
    rev = revision(name)
    if isinstance(transport, ServerTransport):
        transport.last_timings = None
        transport.extra = rev.request_extra()
    try:
        reply = client.chat(messages(transcript, rb, name), MAX_TOKENS, json_schema=rev.json_schema())
        raw, finish = reply.text, reply.finish_reason
    except Exception as e:  # noqa: BLE001 - any failure of the call is an "ask", never a commit
        error = f"{type(e).__name__}: {e}"[:300]
    secs = time.monotonic() - t0
    timings = transport.last_timings if isinstance(transport, ServerTransport) else None
    if error is not None:
        return Interpretation("ask", "", f"endpoint: {error}", None, None, secs, timings)
    kind, text, reason = decode(raw, finish, rb)
    return Interpretation(kind, text, reason, raw, finish, secs, timings)


def to_answer(it: Interpretation) -> A.Answer:
    if it.kind == "confirm":
        return A.Confirm()
    if it.kind == "cancel":
        return A.Cancel()
    if it.kind == "correction":
        return Rewrite(it.text)
    return Ask(it.reason)


def answer(transcript: str, rb: A.ReadBack, config: A.Config, client, name: str = CURRENT) -> tuple[str, A.Answer]:
    """The answer to a pending read-back: the pattern parser's ("patterns"),
    or, when it matches nothing, the model's ("model")."""
    parsed = A.parse(transcript, rb, config)
    if not isinstance(parsed, A.NoMatch):
        return "patterns", parsed
    return "model", to_answer(interpret(transcript, rb, client, name))


def apply(rb: A.ReadBack, ans: A.Answer) -> A.ReadBack:
    """The read-back an answer leads to. A Rewrite replaces the text; a marked
    word it keeps verbatim stays marked, the others are now the user's own
    words. The other answers are answers.apply's."""
    if isinstance(ans, Rewrite):
        kept = tuple(A.Correction(c.original_text, c.corrected_text, c.confidence, c.source, c.original_span)
                     for c in rb.corrections if len(A.find_spans(ans.text, c.corrected_text)) == 1)
        return A.ReadBack(rb.id, ans.text, kept, rb.understood, rb.anchors, rb.destination)
    return A.apply(rb, ans)


class ServerTransport:
    """llm.Client's transport for the real server: adds the revision's extra
    fields (`extra`, set by interpret; REQUEST_EXTRA by default) to the body
    and keeps the reply's `timings` (llama.cpp's per-request breakdown)."""

    def __init__(self, base: str, timeout: float):
        self.base, self.timeout = base.rstrip("/"), timeout
        self.extra: dict = dict(REQUEST_EXTRA)
        self.last_timings: dict | None = None

    def __call__(self, body: dict) -> dict:
        request = urllib.request.Request(f"{self.base}/v1/chat/completions",
                                         data=json.dumps({**body, **self.extra}).encode(),
                                         headers={"content-type": "application/json"})
        with urllib.request.urlopen(request, timeout=self.timeout) as reply:
            data = json.load(reply)
        t = data.get("timings") if isinstance(data, dict) else None
        if isinstance(t, dict):
            self.last_timings = {k: (round(v, 2) if isinstance(v, float) else v) for k, v in t.items()
                                 if k in ("cache_n", "prompt_n", "prompt_ms", "predicted_n", "predicted_ms")}
        return data


def default_client(timeout: float = TIMEOUT_S):
    """The llama.cpp client with no retries: a failed call is an "ask" at once,
    and its latency is the user's."""
    return llm.Client(timeout=timeout, retries=0, transport=ServerTransport(llm.DEFAULT_BASE, timeout))
