#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The answer-pattern parser of Voice-Read-Back.md § Answering a Read-Back
(VUC-R3, milestones/2026-11-21-Voice-Use-Cases.milestones.org).

While a read-back is pending, an utterance's transcript is parsed as an
answer to it, not as new content:

  OK, or a configured synonym          -> Confirm
  "not X, Y" / "change X to Y" /
  "it's Y" (the last marked word)      -> Replace
  "spell it: B M two five"             -> Spell (the last marked word)
  "drop the second one"                -> DropItem      (feedback only)
  "the last one is about line 140"     -> ReanchorItem  (feedback only)
  "scratch that", then new text        -> Scratch
  cancel                               -> Cancel
  several readings                     -> Ambiguous (asked about once)
  nothing matches                      -> NoMatch   (to the model fallback, VUC-R4)

`parse(transcript, readback, config)` is pure: it reads the transcript text
and the pending ReadBack (the spec's record, § The ReadBack Record) and
returns one typed result. `apply(readback, result)` gives the read-back
text a Replace, Spell, DropItem or Scratch leads to.

Decisions the spec leaves open, made here and reported with the milestone:
- OK commits only when the whole utterance is confirm words
  (`confirm_words`, default ["ok", "yes", "correct", "go ahead"]) and polite
  fillers ("please", "thanks", "thank you"). "OK, but drop the second one"
  is the item operation; "OK, and add a test" is NoMatch, never a commit:
  a doubtful answer must not commit (§ Committing: nothing without OK).
- A leading "no"/"nope" or confirm word before a correction is dropped:
  "No, not X, Y" is the replacement.
- X in "not X, Y" and "change X to Y" is found in the read-back text with
  case, spacing and punctuation ignored ("acp session" finds AcpSession).
  Several occurrences: the marked one (a correction's span) if exactly one
  is marked, else Ambiguous. None: NoMatch. When STT drops the comma ("not
  X Y"), the split is the one whose X occurs in the text; several such
  splits are Ambiguous.
- "it's Y" with Y a confirm word or "fine"/"right"/"good" ("it's fine",
  "it's correct") is Ambiguous: approval or a replacement by that word.
- Cancel is the whole utterance: "cancel", "cancel that", "never mind",
  "forget it", "abort". "Cancel the build" is NoMatch.
- Spelled letters are upper case unless the spelling starts with "lower
  case"; number words and digits become digits; "underscore", "dash" or
  "hyphen", "dot", "slash" and "space" become _ - . / and a space.
- Item positions: first..tenth, 1st.., "number N", "item N", "last",
  "second to last"; "that one" is Ambiguous unless there is one item.
  Item operations on a read-back without anchors are NoMatch.

Standard library only.
"""

from __future__ import annotations

import re
from dataclasses import asdict, dataclass, field

DEFAULT_CONFIRM_WORDS = ("ok", "yes", "correct", "go ahead")  # Voice-Read-Back.md § Configuration
FILLERS = ("please", "thanks", "thank you")
CANCEL_PHRASES = ("cancel", "cancel that", "cancel it", "cancel this", "never mind", "nevermind", "forget it",
                  "abort")
APPROVAL_LIKE = ("fine", "right", "good", "all right", "alright")


# --------------------------------------------------------------------------
# the pending read-back (Voice-Read-Back.md § The ReadBack Record)
# --------------------------------------------------------------------------


@dataclass(frozen=True)
class Correction:
    """Voice-Transcription.md § Stage 2's Correction. `span` is the corrected
    text's [start, end) in CorrectionResult.corrected (the spec records only
    `original_span`; see corrected_span)."""
    original_text: str
    corrected_text: str
    confidence: float = 1.0
    source: str = "vocabulary"
    original_span: tuple[int, int] | None = None
    span: tuple[int, int] | None = None


@dataclass(frozen=True)
class Anchor:
    """Voice-Dictation-Intents.md § Anchoring Feedback's Anchor."""
    item: int
    ref: str
    source: str = "cursor"


@dataclass(frozen=True)
class ReadBack:
    id: str
    corrected: str  # CorrectionResult.corrected
    corrections: tuple[Correction, ...] = ()
    understood: str = ""
    anchors: tuple[Anchor, ...] = ()
    destination: str = "session_input"


@dataclass(frozen=True)
class Config:
    confirm_words: tuple[str, ...] = DEFAULT_CONFIRM_WORDS


# --------------------------------------------------------------------------
# results
# --------------------------------------------------------------------------


@dataclass(frozen=True)
class Answer:
    kind: str = field(init=False, default="")

    def to_dict(self) -> dict:
        return asdict(self)


@dataclass(frozen=True)
class Confirm(Answer):
    kind: str = field(init=False, default="confirm")


@dataclass(frozen=True)
class Cancel(Answer):
    kind: str = field(init=False, default="cancel")


@dataclass(frozen=True)
class Replace(Answer):
    """Replace the read-back text's [start, end) (`target` as it stands there) by `replacement`."""
    target: str
    start: int
    end: int
    replacement: str
    form: str  # "not" | "change" | "its"
    kind: str = field(init=False, default="replace")


@dataclass(frozen=True)
class Spell(Answer):
    """Replace the read-back text's [start, end) (the last marked word) by `spelled`."""
    target: str
    start: int
    end: int
    spelled: str
    kind: str = field(init=False, default="spell")


@dataclass(frozen=True)
class DropItem(Answer):
    item: int  # 0-based position in ReadBack.anchors
    kind: str = field(init=False, default="drop_item")


@dataclass(frozen=True)
class ReanchorItem(Answer):
    item: int
    line: int | None
    about: str | None
    kind: str = field(init=False, default="reanchor_item")


@dataclass(frozen=True)
class Scratch(Answer):
    new_text: str | None  # None: the user dictates the new text next
    kind: str = field(init=False, default="scratch")


@dataclass(frozen=True)
class Ambiguous(Answer):
    form: str
    reason: str
    kind: str = field(init=False, default="ambiguous")


@dataclass(frozen=True)
class NoMatch(Answer):
    reason: str
    kind: str = field(init=False, default="no_match")


# --------------------------------------------------------------------------
# text helpers
# --------------------------------------------------------------------------

EDGE_PUNCT = " \t\n.,;:!?\"'()[]{}"


def clean(s: str) -> str:
    """Whitespace collapsed, edge punctuation stripped, curly apostrophes made straight."""
    s = s.replace("’", "'").replace("‘", "'")
    return " ".join(s.split()).strip(EDGE_PUNCT)


def phrase_key(s: str) -> str:
    """Lower case, every run of non-alphanumerics a single space ("O.K." -> "o k")."""
    return " ".join(re.sub(r"[^a-z0-9']+", " ", s.lower().replace("'", "'")).split())


def alnum_key(s: str) -> str:
    """Only the letters and digits, lower case: "Acp Session" and "AcpSession" are one key."""
    return re.sub(r"[^a-z0-9]", "", s.lower())


def normalize_ok(key: str) -> str:
    """okay / o k / o.k. / ok. -> ok."""
    key = re.sub(r"\bo k\b", "ok", key)
    return re.sub(r"\bokay\b", "ok", key)


def words_with_spans(text: str) -> list[tuple[str, int, int]]:
    """The text's whitespace-separated words, edge punctuation off, with their spans."""
    out = []
    for m in re.finditer(r"\S+", text):
        w = m.group()
        lead = len(w) - len(w.lstrip(EDGE_PUNCT))
        core = w.strip(EDGE_PUNCT)
        if core:
            out.append((core, m.start() + lead, m.start() + lead + len(core)))
    return out


def find_spans(text: str, phrase: str) -> list[tuple[int, int]]:
    """Every run of whole words of `text` whose alnum_key is the phrase's."""
    key = alnum_key(phrase)
    if not key:
        return []
    words = words_with_spans(text)
    spans = []
    for i in range(len(words)):
        acc = ""
        for j in range(i, len(words)):
            acc += alnum_key(words[j][0])
            if acc == key:
                spans.append((words[i][1], words[j][2]))
                break
            if not key.startswith(acc):
                break
    return spans


def corrected_span(rb: ReadBack, c: Correction) -> tuple[int, int] | None:
    """Where a correction's corrected text stands in the read-back text: its
    `span` if given, else the corrected_text's only occurrence."""
    if c.span is not None:
        return c.span
    spans = find_spans(rb.corrected, c.corrected_text)
    return spans[0] if len(spans) == 1 else None


def marked_spans(rb: ReadBack) -> list[tuple[int, int]]:
    """The marked words' spans, in text order."""
    return sorted(s for s in (corrected_span(rb, c) for c in rb.corrections) if s is not None)


# --------------------------------------------------------------------------
# numbers, positions and spelling
# --------------------------------------------------------------------------

UNITS = {"zero": 0, "oh": 0, "one": 1, "two": 2, "three": 3, "four": 4, "five": 5, "six": 6, "seven": 7,
         "eight": 8, "nine": 9, "ten": 10, "eleven": 11, "twelve": 12, "thirteen": 13, "fourteen": 14,
         "fifteen": 15, "sixteen": 16, "seventeen": 17, "eighteen": 18, "nineteen": 19}
TENS = {"twenty": 20, "thirty": 30, "forty": 40, "fifty": 50, "sixty": 60, "seventy": 70, "eighty": 80, "ninety": 90}
ORDINALS = {"first": 1, "second": 2, "third": 3, "fourth": 4, "fifth": 5, "sixth": 6, "seventh": 7, "eighth": 8,
            "ninth": 9, "tenth": 10}
NUMBER_WORDS = set(UNITS) | set(TENS) | {"hundred", "thousand", "and", "a"}


def words_to_int(words: list[str]) -> int | None:
    """A cardinal from digits ("140") or words ("one hundred and forty", "a hundred forty"); else None."""
    if len(words) == 1 and words[0].isdigit():
        return int(words[0])
    if not words or any(w not in NUMBER_WORDS for w in words) or words in (["a"], ["and"]):
        return None
    total, cur = 0, 0
    for w in words:
        if w in UNITS:
            cur += UNITS[w]
        elif w in TENS:
            cur += TENS[w]
        elif w == "a":
            cur += 1
        elif w == "hundred":
            cur = max(cur, 1) * 100
        elif w == "thousand":
            total += max(cur, 1) * 1000
            cur = 0
    return total + cur


def item_position(phrase: str, count: int) -> int | Ambiguous | None:
    """A 0-based item index from "the second one", "the last item", "number 2", "item two",
    "the 2nd", "second to last"; Ambiguous for "that one" with several items; None if no position."""
    p = phrase_key(phrase)
    if p in ("that one", "this one", "that", "this", "it", "that item", "this item"):
        return 0 if count == 1 else Ambiguous("item", f"'{phrase}' with {count} items")
    p = re.sub(r"^the\s+", "", p)
    p = re.sub(r"\s+(one|item|point|comment|note|bit)$", "", p).strip()
    if p == "last":
        return count - 1
    if p in ("second to last", "next to last", "penultimate"):
        return count - 2
    if p in ORDINALS:
        return ORDINALS[p] - 1
    m = re.fullmatch(r"(\d+)(st|nd|rd|th)", p)
    if m:
        return int(m.group(1)) - 1
    m = re.fullmatch(r"(?:number|item|point|comment|no)\s+(.+)", p)
    if m:
        n = words_to_int(m.group(1).split())
        return None if n is None else n - 1
    return None


SPELL_SYMBOLS = {"underscore": "_", "dash": "-", "hyphen": "-", "minus": "-", "dot": ".", "period": ".",
                 "point": ".", "slash": "/", "space": " ", "colon": ":"}


def spell_out(s: str) -> str | None:
    """The string spelled in s ("B M two five" -> "BM25"); None if a token is not a letter,
    a number, or a symbol word."""
    lower = False
    toks = re.findall(r"[A-Za-z0-9]+", s.replace("'", ""))
    if len(toks) >= 2 and [t.lower() for t in toks[:2]] == ["lower", "case"]:
        lower, toks = True, toks[2:]
    elif toks and toks[0].lower() in ("lowercase", "small"):
        lower, toks = True, toks[1:]
    if not toks:
        return None
    out = []
    i = 0
    while i < len(toks):
        t, tl = toks[i], toks[i].lower()
        if tl in ("capital", "upper", "uppercase", "big") and i + 1 < len(toks) and len(toks[i + 1]) == 1:
            out.append(toks[i + 1].upper())
            i += 2
            continue
        if tl == "double" and i + 1 < len(toks) and len(toks[i + 1]) == 1 and toks[i + 1].isalpha():
            ch = toks[i + 1].lower() if lower else toks[i + 1].upper()
            out.append(ch * 2)
            i += 2
            continue
        if len(t) == 1 and t.isalpha():
            out.append(t.lower() if lower else t.upper())
        elif t.isdigit():
            out.append(t)
        elif tl in UNITS and UNITS[tl] < 10:
            out.append(str(UNITS[tl]))  # "two five" -> "25", digit by digit
        elif tl in UNITS:
            out.append(str(UNITS[tl]))  # a teen: "fifteen" -> "15"
        elif tl in TENS:
            nxt = toks[i + 1].lower() if i + 1 < len(toks) else ""
            if nxt in UNITS and 0 < UNITS[nxt] < 10:
                out.append(str(TENS[tl] + UNITS[nxt]))  # "twenty five" -> "25"
                i += 2
                continue
            out.append(str(TENS[tl]))
        elif tl in SPELL_SYMBOLS:
            out.append(SPELL_SYMBOLS[tl])
        elif re.fullmatch(r"[A-Z0-9]{2,8}", t) or (lower and t.isalpha() and len(t) <= 8):
            out.append(t.lower() if lower else t)  # STT often joins spelled letters: "B M two five" -> "BM25"
        else:
            return None
        i += 1
    return "".join(out)


# --------------------------------------------------------------------------
# the parser
# --------------------------------------------------------------------------


def confirm_only(key: str, confirm_words: tuple[str, ...]) -> bool:
    """True when the phrase key is nothing but confirm words and fillers."""
    phrases = sorted({normalize_ok(phrase_key(w)) for w in confirm_words} | set(FILLERS), key=len, reverse=True)
    rest = normalize_ok(key)
    if not rest:
        return False
    saw_confirm = False
    while rest:
        for ph in phrases:
            if rest == ph or rest.startswith(ph + " "):
                saw_confirm |= ph not in FILLERS
                rest = rest[len(ph):].strip()
                break
        else:
            return False
    return saw_confirm


def resolve_target(rb: ReadBack, phrase: str) -> tuple[int, int] | Ambiguous | None:
    spans = find_spans(rb.corrected, phrase)
    if len(spans) == 1:
        return spans[0]
    if not spans:
        return None
    marked = [s for s in spans if s in marked_spans(rb)]
    if len(marked) == 1:
        return marked[0]
    return Ambiguous("replace", f"'{phrase}' occurs {len(spans)} times in the read-back")


def replacement(rb: ReadBack, x: str, y: str, form: str) -> Answer:
    x, y = clean(x), clean(y)
    if not x or not y:
        return NoMatch(f"'{form}' without both a target and a replacement")
    span = resolve_target(rb, x)
    if span is None:
        return NoMatch(f"'{x}' is not in the read-back")
    if isinstance(span, Ambiguous):
        return span
    return Replace(rb.corrected[span[0]:span[1]], span[0], span[1], y, form)


def split_replacement(rb: ReadBack, body: str, form: str, seps: tuple[str, ...]) -> Answer:
    """X and Y of a replacement whose separator may be missing or ambiguous:
    the splits at each separator (or, failing those, at each word) whose X is
    in the read-back."""
    words = body.split()
    candidates = []
    for i in range(1, len(words)):
        if words[i].lower() in seps:
            candidates.append((" ".join(words[:i]), " ".join(words[i + 1:])))
    if not candidates and "" in seps:
        candidates = [(" ".join(words[:i]), " ".join(words[i:])) for i in range(1, len(words))]
    found = [(x, y) for x, y in candidates if clean(y) and resolve_target(rb, clean(x)) is not None]
    if len(found) > 1:
        # prefer the split whose X is exactly a marked word ("not ACP bridge ACP adapter")
        marked = [(x, y) for x, y in found if resolve_target(rb, clean(x)) in marked_spans(rb)]
        found = marked if len(marked) == 1 else found
    if len(found) == 1:
        return replacement(rb, *found[0], form)
    if len(found) > 1:
        return Ambiguous("replace", f"{len(found)} ways to split '{body}'")
    if len(candidates) == 1:
        return replacement(rb, *candidates[0], form)
    return NoMatch(f"no target of '{body}' is in the read-back")


def last_marked(rb: ReadBack) -> tuple[int, int] | None:
    spans = marked_spans(rb)
    return spans[-1] if spans else None


RE_SCRATCH = re.compile(r"^(?:scratch|strike|erase|delete) (?:that|this|it)(?:[\s,.;:!-]+(?P<rest>.*))?$", re.I | re.S)
RE_SPELL = re.compile(r"^(?:spell it|spelled|spelling|it's spelled|it is spelled|its spelled)[\s,.;:-]+(?P<s>.+)$", re.I)
RE_CHANGE = re.compile(r"^(?:change|replace) (?P<body>.+)$", re.I)
RE_NOT = re.compile(r"^not (?P<body>.+)$", re.I)
RE_ITS = re.compile(r"^(?:it's|it is|its) (?P<y>.+)$", re.I)
RE_DROP = re.compile(r"^(?:drop|delete|remove|skip|cut) (?P<pos>.+?)$", re.I)
RE_ABOUT = re.compile(r"^(?P<pos>.+?) (?:is|was|should be) (?:about|on|at|for) (?P<what>.+)$", re.I)
RE_MOVE = re.compile(r"^(?:move|anchor|attach) (?P<pos>.+?) to (?P<what>.+)$", re.I)
RE_LEAD = re.compile(r"^(?:no|nope|nah|yes|ok|okay|correct|but|and|well|so|um|uh)\b[\s,.;:!-]*(?P<rest>.+)$", re.I)


def parse_item_op(rb: ReadBack, text: str) -> Answer | None:
    """Drop or re-anchor a feedback item; None if the text is not an item operation."""
    m = RE_DROP.match(text)
    about = RE_ABOUT.match(text) or RE_MOVE.match(text)
    if m:
        pos_text = m.group("pos")
    elif about:
        pos_text = about.group("pos")
    else:
        return None
    if not re.search(r"\b(one|item|point|comment|note|last|first|second|third|fourth|fifth|number|\d+(st|nd|rd|th))\b",
                     pos_text, re.I):
        return None
    if not rb.anchors:
        return NoMatch("an item operation on a read-back without items")
    pos = item_position(pos_text, len(rb.anchors))
    if isinstance(pos, Ambiguous):
        return pos
    if pos is None:
        return None
    if not 0 <= pos < len(rb.anchors):
        return NoMatch(f"item {pos + 1} of {len(rb.anchors)}")
    if m:
        return DropItem(pos)
    what = clean(about.group("what"))
    lm = re.fullmatch(r"(?:line|l) (?P<n>.+)", what, re.I)
    if lm:
        n = words_to_int(phrase_key(lm.group("n")).split())
        if n is not None:
            return ReanchorItem(pos, n, None)
    return ReanchorItem(pos, None, what)


def parse(transcript: str, rb: ReadBack, config: Config = Config()) -> Answer:
    """The answer a transcript gives to the pending read-back."""
    text = clean(transcript)
    if not text:
        return NoMatch("empty")
    return _parse(text, rb, config, depth=0)


def _parse(text: str, rb: ReadBack, config: Config, depth: int) -> Answer:
    key = phrase_key(text)
    if key in CANCEL_PHRASES or key in {f"{p} please" for p in CANCEL_PHRASES} or key in {f"no {p}" for p in CANCEL_PHRASES}:
        return Cancel()
    if confirm_only(key, config.confirm_words):
        return Confirm()
    m = RE_SCRATCH.match(text)
    if m:
        rest = clean(m.group("rest") or "")
        return Scratch(rest or None)
    m = RE_SPELL.match(text)
    if m:
        spelled = spell_out(m.group("s"))
        if spelled is None:
            return NoMatch(f"cannot spell '{m.group('s')}'")
        span = last_marked(rb)
        if span is None:
            return NoMatch("'spell it' with no marked word")
        return Spell(rb.corrected[span[0]:span[1]], span[0], span[1], spelled)
    op = parse_item_op(rb, text)
    if op is not None:
        return op
    m = RE_CHANGE.match(text)
    if m:
        seps = ("with",) if text.lower().startswith("replace") else ("to", "into")
        return split_replacement(rb, m.group("body"), "change", seps)
    m = RE_NOT.match(text)
    if m:
        body = m.group("body")
        parts = re.split(r",\s*|\s+but\s+|;\s*", body, maxsplit=1)
        if len(parts) == 2:
            y = re.sub(r"^(?:it's|it is|its)\s+", "", parts[1].strip(), flags=re.I)
            return replacement(rb, parts[0], y, "not")
        return split_replacement(rb, body, "not", ("",))
    m = RE_ITS.match(text)
    if m:
        y = clean(m.group("y"))
        yk = normalize_ok(phrase_key(y))
        if confirm_only(yk, config.confirm_words) or yk in APPROVAL_LIKE:
            return Ambiguous("its", f"'it's {y}': approval or a replacement by '{y}'")
        span = last_marked(rb)
        if span is None:
            return NoMatch("'it's Y' with no marked word")
        return Replace(rb.corrected[span[0]:span[1]], span[0], span[1], y, "its")
    m = RE_LEAD.match(text)
    if m and depth < 2:
        inner = _parse(clean(m.group("rest")), rb, config, depth + 1)
        if not isinstance(inner, (Confirm, NoMatch)):
            return inner
    return NoMatch("no answer pattern")


# --------------------------------------------------------------------------
# applying an answer
# --------------------------------------------------------------------------


def apply(rb: ReadBack, ans: Answer) -> ReadBack:
    """The read-back an answer leads to (the next round's): Replace and Spell
    rewrite their span, DropItem removes the anchor (items after it move up),
    ReanchorItem rewrites the anchor's line or ref, Scratch replaces the text.
    Other answers leave it as it is."""
    if isinstance(ans, (Replace, Spell)):
        new = ans.replacement if isinstance(ans, Replace) else ans.spelled
        text = rb.corrected[:ans.start] + new + rb.corrected[ans.end:]
        delta = len(new) - (ans.end - ans.start)
        kept = []
        for c in rb.corrections:
            s = corrected_span(rb, c)
            if s is None or s[1] <= ans.start:
                kept.append(c)
            elif s[0] >= ans.end:
                kept.append(Correction(c.original_text, c.corrected_text, c.confidence, c.source, c.original_span,
                                       (s[0] + delta, s[1] + delta)))
            # a correction inside the replaced span is now the user's own text: no longer marked
        return ReadBack(rb.id, text, tuple(kept), rb.understood, rb.anchors, rb.destination)
    if isinstance(ans, DropItem):
        anchors = tuple(Anchor(i, a.ref, a.source) for i, a in enumerate(a for j, a in enumerate(rb.anchors)
                                                                         if j != ans.item))
        return ReadBack(rb.id, rb.corrected, rb.corrections, rb.understood, anchors, rb.destination)
    if isinstance(ans, ReanchorItem):
        old = rb.anchors[ans.item]
        if ans.line is not None:
            file = old.ref.split(":", 1)[0]
            ref = f"{file}:{ans.line}"
        else:
            ref = ans.about or old.ref
        anchors = tuple(Anchor(a.item, ref, "voice") if i == ans.item else a for i, a in enumerate(rb.anchors))
        return ReadBack(rb.id, rb.corrected, rb.corrections, rb.understood, anchors, rb.destination)
    if isinstance(ans, Scratch):
        return ReadBack(rb.id, ans.new_text or "", (), rb.understood, (), rb.destination)
    return rb
