# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The engine's side of reviewing a call's verdicts (VCP-M1j).

- specs/Voice-Channel.md § The Inbox Voice Mode: "The verdict, by surface" and
  "Moving between items" (approved 2026-11-30 by ZK, call-surfaces q4);
- specs/Voice-Read-Back.md § What Is Read Back, "A call's verdict";
- the rules this implements, the operator's two answers of 2026-12-12 to call-demo's
  read-back questions (approved 2026-12-12 by ZK; agents a688de5a7, Voice-Channel.md §
  Moving between items): "back" to a confirmed verdict reopens the item, and a
  delegated verdict is read back once as "Recorded: …";
- Voice-Read-Back.md's wording of the delegated rule, approved 2026-12-16 by ZK
  (call-demo q21; voice-mgr's transcript m4:/Users/zahary/.claude/projects/-Users-zahary-ah-voice-campaign/b0fa0530-ffcd-4c80-9aad-f22e64105a39.jsonl,
  line 50916).

The hub chooses how verdicts are reviewed, because only it knows the surface and
the user's settings. Its `prepare` carries `review` (ReviewSettings). The engine
reads a verdict back in the short form (read_back_text), parses the user's spoken
answer (parse_verdict_answer) and the inbox commands (parse_inbox_command), and
keeps each verdict's state in a VerdictLedger. The ledger gives the `verdict_state`
frames the hub gets. Nothing here relays a decision: that stays the hub's.

Standard library only; the clock is injected so the 10 s undo is testable.
"""

from __future__ import annotations

import re
import time
from dataclasses import dataclass

from verdict_fields import section

REVIEW_MODES = ("per_item", "at_end")
ADVANCE_MODES = ("auto", "command", "both")
ACTIONS = ("confirm", "discard", "later", "undo", "change")
UNDO_SECS = 10.0  # Voice-Read-Back.md: "undo" within 10 s reverses a confirm or a discard
AUTO_ADVANCE_SECS = 3.0  # Voice-Channel.md § Moving between items: `auto` opens the next item after 3 s

# Voice-Read-Back.md § Configuration's default confirm words, and § Answering a
# Read-Back's polite fillers (the VUC-R3 parser's, ../readback/answers.py: OK
# commits only when the whole utterance is confirm words and fillers).
CONFIRM_WORDS = ("ok", "okay", "yes", "correct", "go ahead")
FILLERS = ("please", "thanks", "thank you")


@dataclass(frozen=True)
class ReviewSettings:
    """How this call's verdicts are reviewed: `prepare`'s optional "review"."""

    verdict_review: str = "at_end"  # [voice.inbox_mode] verdict_review
    read_back: bool = False  # the hub's choice, from the surface and read_back_verdicts
    advance: str = "command"  # [voice.inbox_mode] advance

    @classmethod
    def from_prepare(cls, raw) -> "ReviewSettings":
        """The settings `raw` names; ValueError naming the first bad one. None: the defaults."""
        if raw is None:
            return cls()
        if not isinstance(raw, dict):
            raise ValueError("review must be an object")
        review = raw.get("verdict_review", "at_end")
        if review not in REVIEW_MODES:
            raise ValueError(f"review.verdict_review must be one of {', '.join(REVIEW_MODES)}")
        read_back = raw.get("read_back", False)
        if not isinstance(read_back, bool):
            raise ValueError("review.read_back must be true or false")
        advance = raw.get("advance", "command")
        if advance not in ADVANCE_MODES:
            raise ValueError(f"review.advance must be one of {', '.join(ADVANCE_MODES)}")
        return cls(review, read_back, advance)


# -- what is read back --------------------------------------------------------------

_SENTENCE = re.compile(r"(.+?[.!?])(?:\s|$)", re.DOTALL)
_EMPTY = re.compile(r"^(?:none|nothing|n/?a|no conditions?|nothing (?:else|open))\b[.\s]*$", re.IGNORECASE)


def _first_sentence(text: str) -> str:
    text = " ".join((text or "").split())
    m = _SENTENCE.match(text)
    return (m.group(1) if m else text).strip()


def _lines(body: str | None) -> list[str]:
    """A section's entries, one sentence each: its bullets, or its text; "None." is none."""
    if not body:
        return []
    entries = [re.sub(r"^\s*(?:[-*+]|\d+[.)])\s+", "", line).strip() for line in body.splitlines()]
    entries = [e for e in entries if e] if any(re.match(r"^\s*(?:[-*+]|\d+[.)])\s", ln)
                                              for ln in body.splitlines()) else [" ".join(body.split())]
    out = []
    for entry in entries:
        sentence = _first_sentence(entry)
        if sentence and not _EMPTY.match(sentence):
            out.append(sentence if sentence[-1] in ".!?" else sentence + ".")
    return out


def _lower_first(s: str) -> str:
    return s[:1].lower() + s[1:] if s[:2] != s[:2].upper() else s


def read_back_text(verdict: str, *, confidence: dict | None, delegated: bool, revision: bool = False) -> str:
    """The short form of Voice-Read-Back.md § What Is Read Back: the question in a few
    words, the decision, then each condition and open item in one sentence each; a
    low confidence first; ending "Confirm, change, or discard?". A delegated verdict
    is read once as "Recorded: …", with no question (the operator, 2026-12-12). A reopened item's
    new verdict (`revision`) is reviewed as a change to the confirmed one: "Change the decision to
    …?" (Voice-Channel.md § Moving between items, approved 2026-12-12 by ZK)."""
    question = _first_sentence(section(verdict, "question") or "").rstrip("?.! ")
    decision = _first_sentence(section(verdict, "decision") or "")
    if decision and decision[-1] not in ".!?":
        decision += "."
    if delegated:
        return f"Recorded: {decision} Say undo to take it back."
    parts = []
    if confidence and confidence.get("level") == "low":
        parts.append("I'm not sure I understood this one.")
    if revision and decision:  # with no decision to change to, it is read in full
        parts.append(f"Change the decision to {_lower_first(decision.rstrip('.!? '))}?")
        return " ".join(parts)
    parts.append(f"On {_lower_first(question)}: {decision}" if question else decision)
    # section() keeps the rest of the heading line, so the prompt's full name comes first.
    conditions = section(verdict, "conditions and follow-ups")
    parts += _lines(conditions if conditions is not None else section(verdict, "conditions"))
    still_open = _lines(section(verdict, "still open"))
    if still_open:
        parts.append("Still open: " + " ".join(_lower_first(s) for s in still_open))
    parts.append("Confirm, change, or discard?")
    return " ".join(p for p in parts if p)


# -- the user's answer ---------------------------------------------------------------

def _key(text: str) -> str:
    """The utterance's words, lower case, without edge punctuation."""
    return " ".join(re.sub(r"[^\w'\s]", " ", (text or "").lower()).split())


def _only(key: str, phrases: tuple[str, ...]) -> bool:
    """Whether `key` is one of `phrases` and polite fillers, nothing else."""
    rest = key
    for filler in sorted(FILLERS, key=len, reverse=True):
        rest = re.sub(rf"(?:^|\s){re.escape(filler)}(?=\s|$)", " ", rest)
    rest = " ".join(rest.split())
    return rest in phrases


def _confirm_only(key: str) -> bool:
    """Confirm words and fillers only (Voice-Read-Back.md § Answering a Read-Back)."""
    rest = key
    saw = False
    words = sorted(CONFIRM_WORDS + FILLERS, key=len, reverse=True)
    while rest:
        for w in words:
            if rest == w or rest.startswith(w + " "):
                saw |= w not in FILLERS
                rest = rest[len(w):].strip()
                break
        else:
            return False
    return saw


_DISCARD = ("discard", "discard it", "discard this", "discard this one", "drop it", "drop this", "drop this one")
_LATER = ("later", "ask me later", "later please", "not now", "leave it for later", "leave it", "maybe later")
_UNDO = ("undo", "undo that", "undo it", "take it back", "take that back")
_CHANGE = re.compile(r"^(?:no[,.]?\s+)?(?:change\b|replace\b|make it\b|not\s+\S|it should be\b|instead\b|"
                     r"actually\b)", re.IGNORECASE)


@dataclass(frozen=True)
class VerdictAnswer:
    action: str  # confirm | discard | later | undo | change | doubt
    text: str | None = None  # the user's words, for a change


def parse_verdict_answer(utterance: str) -> VerdictAnswer:
    """The user's answer to a verdict read back. Confirm, discard, later and undo count
    only as the whole utterance; a correction is the user's words, for the thinking
    assistant to amend the verdict with; anything else is doubt, which is asked about
    once and never confirms or discards."""
    key = _key(utterance)
    if not key:
        return VerdictAnswer("doubt")
    if _only(key, _UNDO):
        return VerdictAnswer("undo")
    if _only(key, _DISCARD):
        return VerdictAnswer("discard")
    if _only(key, _LATER):
        return VerdictAnswer("later")
    if _confirm_only(key):
        return VerdictAnswer("confirm")
    if _CHANGE.match((utterance or "").strip()):
        return VerdictAnswer("change", (utterance or "").strip())
    return VerdictAnswer("doubt")


# -- the inbox commands --------------------------------------------------------------

_COMMANDS = {
    "next": ("next", "next item", "next one", "move on", "go on", "next question"),
    "back": ("go back", "back", "previous item", "previous one", "the previous item", "back to the previous item"),
    "skip": ("skip", "skip this one", "skip this", "skip it", "skip this item"),
    "end": ("end", "stop the inbox", "that's all", "that is all", "end the inbox"),
    "wait": ("wait", "hold on", "wait a moment", "hold on a moment"),
}


def parse_inbox_command(utterance: str) -> str | None:
    """next, back, skip, end or wait (Voice-Channel.md § Moving between items), only
    when the whole utterance is the command and polite fillers; else None, and the
    words go to the conversation ("next, but tell Alice first")."""
    key = _key(utterance)
    for command, phrases in _COMMANDS.items():
        if key and _only(key, phrases):
            return command
    return None


# -- each verdict's state ------------------------------------------------------------

@dataclass
class _Entry:
    text: str
    state: str  # to_confirm | confirmed | discarded | later | delegated
    delegated: bool
    # The verdict that stands while a revision of it (a reopened item's new verdict) is under
    # review, and its fields; None when there is no revision, so a discard discards `text`.
    standing: str | None = None
    fields: dict | None = None  # the verdict's review fields (confidence, delegated), as written
    standing_fields: dict | None = None
    reopened: bool = False
    undo_until: float | None = None
    # (state, standing, text, fields, standing_fields) an undo goes back to
    before_undoable: tuple | None = None


class VerdictLedger:
    """The state of each of a call's verdicts, by item number (None: a single call).

    to_confirm --confirm--> confirmed, --discard--> discarded, --later--> later;
    a delegated one is recorded as delegated. An undo within UNDO_SECS of a confirm,
    a discard or a delegated recording goes back to to_confirm. A confirmed item
    reopened with "back" keeps its verdict standing until a new one is confirmed: the
    new one is a revision, and discarding it leaves the confirmed one
    (`revision_discarded`)."""

    def __init__(self, clock=time.monotonic):
        self.clock = clock
        self.entries: dict = {}

    def _frame(self, n, state, **more) -> dict:
        return {"type": "verdict_state", "n": n, "state": state, **more}

    def written(self, n, text: str, *, delegated: bool, fields: dict | None = None) -> list[dict]:
        """Verdict `n` is written. For a reopened item it is the amended one."""
        old = self.entries.get(n)
        if old is not None and old.reopened:
            # The revision of a reopened item; a delegated one is recorded, with its undo,
            # as the first was (Voice-Channel.md § Moving between items). A confirmed or
            # delegated verdict stands while it is reviewed; a revision written over an
            # unanswered one keeps the verdict that already stands.
            if old.state in ("confirmed", "delegated"):
                old.standing, old.standing_fields = old.text, old.fields
            old.text, old.delegated, old.reopened, old.fields = text, delegated, False, fields
            old.state = "to_confirm"
            if delegated:
                self._record_delegated(old)
            return [self._frame(n, "amended", text=text, **(fields or {}))]
        entry = _Entry(text=text, state="to_confirm", delegated=delegated, fields=fields)
        if delegated:
            self._record_delegated(entry)
        self.entries[n] = entry
        return []

    def _record_delegated(self, entry):
        """A delegated verdict is recorded at once; an undo within UNDO_SECS makes it one to
        confirm (a reopened item's: its revision, with the verdict before still standing)."""
        entry.before_undoable = ("to_confirm", entry.standing, entry.text, entry.fields, entry.standing_fields)
        entry.state, entry.undo_until = "delegated", self.clock() + UNDO_SECS
        entry.standing = entry.standing_fields = None  # it is the verdict now, not a revision

    def amended(self, n, text: str, fields: dict) -> list[dict]:
        """The thinking assistant amended verdict `n` with the user's correction."""
        entry = self.entries[n]
        entry.text, entry.state, entry.undo_until, entry.fields = text, "to_confirm", None, fields
        return [self._frame(n, "amended", text=text, **fields)]

    def answer(self, n, action: str, text: str | None = None) -> list[dict]:
        """The user's answer to verdict `n`; the frames it sends (none when it changes nothing)."""
        if n not in self.entries:
            raise KeyError(n)
        if action not in ACTIONS:
            raise ValueError(f"action must be one of {', '.join(ACTIONS)}")
        entry = self.entries[n]
        if action == "undo":
            if entry.undo_until is None or self.clock() > entry.undo_until:
                return []
            entry.state, entry.standing, entry.text, entry.fields, entry.standing_fields = entry.before_undoable
            entry.undo_until = entry.before_undoable = None
            if entry.state == "confirmed":
                entry.state = "to_confirm"
            # The text is the verdict under review again (a discarded revision's, after its undo).
            return [self._frame(n, "undone", text=entry.text)]
        if action == "change":
            return []  # the caller has the verdict amended, then calls amended()
        if action == "later":
            entry.state, entry.undo_until = "later", None
            return [self._frame(n, "later")]
        entry.before_undoable = (entry.state, entry.standing, entry.text, entry.fields, entry.standing_fields)
        entry.undo_until = self.clock() + UNDO_SECS
        if action == "confirm":  # a revision confirmed is the verdict now
            entry.state, entry.standing, entry.standing_fields = "confirmed", None, None
            return [self._frame(n, "confirmed")]
        if entry.standing is not None:  # a reopened item's new verdict discarded: the old one stands
            text = entry.standing
            entry.state, entry.text, entry.fields = "confirmed", text, entry.standing_fields
            entry.standing = entry.standing_fields = None
            return [self._frame(n, "revision_discarded", text=text)]
        entry.state = "discarded"
        return [self._frame(n, "discarded")]

    def reopen(self, n) -> None:
        """"back" to item `n`: its confirmed verdict stands until a new one is confirmed."""
        entry = self.entries.get(n)
        if entry is not None:
            entry.reopened, entry.undo_until = True, None

    def state(self, n) -> str:
        return self.entries[n].state

    def text(self, n) -> str:
        return self.entries[n].text

    def standing(self, n) -> str | None:
        """The verdict that stands for `n`: the confirmed or delegated one (kept while a
        revision of it is reviewed), or None."""
        entry = self.entries[n]
        if entry.standing is not None:
            return entry.standing
        return entry.text if entry.state in ("confirmed", "delegated") else None

    def kept(self, n) -> tuple[str, str | None]:
        """What the call's record keeps for verdict `n`: the verdict that stands (the
        confirmed one while a revision of it is reviewed; otherwise the latest, even when
        discarded), and the revision under review, or None."""
        entry = self.entries[n]
        if entry.standing is not None and entry.state not in ("confirmed", "delegated"):
            return entry.standing, entry.text
        return entry.text, None

    def fields(self, n) -> dict | None:
        """The review fields of the verdict that is kept as verdict `n`'s outcome."""
        return self.entries[n].fields

    def revising(self, n) -> bool:
        """Whether verdict `n` is a reopened item's new one, reviewed as a change to the one
        that stands."""
        entry = self.entries[n]
        return entry.state == "to_confirm" and entry.standing is not None

    def pending(self):
        """The first verdict still to confirm (its read-back waits for an answer), or None."""
        return next((n for n, e in self.entries.items() if e.state == "to_confirm"), None)
