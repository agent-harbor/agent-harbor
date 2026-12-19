# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The claim gate: a deterministic check of each sentence the talker is about to speak.

specs/Voice-Channel.md § Live Responder Prompt Contract: the live responder "must not state
facts about the user's work ... that are neither in the brief, nor elsewhere in its prompt,
nor in a finding", and "the call engine enforces this delegation contract; it does not rely
on the talker following its prompt". This module is one candidate for how the engine does
that, the deterministic option; which mechanism the engine uses is an open operator
decision, and nothing here is wired into the call path yet.

A sentence's *claims* are the things in it that can be checked word for word:

- identifiers: words with a digit, an underscore, "::", a slash, a dot inside them, or
  a hex form ("vuc-r2", "session_resume", "v0.6.18", "0x80070020");
- names: capitalised words that do not start the sentence, CamelCase or all-caps words
  anywhere ("Alice", "RenameGuard", "HRESULT"). A plain capitalised word that starts the
  sentence is not taken for a name: without a dictionary "Alice approved it" cannot be
  told from "Unfortunately, it failed";
- figures: numbers, in digits or words ("4,800", "five", "four thousand eight hundred");
  "one" alone is a pronoun, and "first" and "second" are words, not figures;
- dates: a month with its day ("December 3rd", "the third of December"), a weekday.

A claim is *backed* when the sources carry it: the same identifier or name (ignoring
case), the same number (14:08 backs 1408; "5" backs "five"; 4,812 does not back 4,800),
the same month and day (2026-12-03 backs "December 3rd"), the same weekday. The sources
are everything the talker was given: its instructions, the brief item, the findings, the
user's turns, and its own earlier replies (which passed the gate).

A sentence with an unbacked claim is not spoken: the first one in a reply becomes the
acknowledgement ("Let me check."), which promises a check the call keeps (call_mode.PROMISE
and FOLLOW_UP); later ones are dropped. A reply carries at most one acknowledgement.

The gate's limits: a claim in plain words with no identifier, figure, name or date
("it usually takes a few hours") passes, and so does a plain name that starts a sentence. It costs a few regular expressions per sentence
and needs no model.
"""

from __future__ import annotations

import re
from dataclasses import dataclass, field
from typing import Callable

MONTHS = ("january", "february", "march", "april", "may", "june", "july", "august",
          "september", "october", "november", "december")
WEEKDAYS = ("monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday")

UNITS = {w: i for i, w in enumerate(
    "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen "
    "fifteen sixteen seventeen eighteen nineteen".split())}
TENS = {w: 10 * i for i, w in enumerate("_ _ twenty thirty forty fifty sixty seventy eighty ninety".split()) if i >= 2}
SCALES = {"hundred": 100, "thousand": 1000, "million": 1_000_000, "billion": 1_000_000_000}
ORDINALS = {"first": 1, "second": 2, "third": 3, "fourth": 4, "fifth": 5, "sixth": 6, "seventh": 7,
            "eighth": 8, "ninth": 9, "tenth": 10, "eleventh": 11, "twelfth": 12, "thirteenth": 13,
            "fourteenth": 14, "fifteenth": 15, "sixteenth": 16, "seventeenth": 17, "eighteenth": 18,
            "nineteenth": 19, "twentieth": 20, "thirtieth": 30}
# Words that are not figures on their own: "one" is a pronoun ("which one"), and "first"
# and "second" are order and time words. After a month they are still a date's day.
NOT_FIGURES = {"one", "first", "second"}

# A token: a run of letters and digits, joined by the characters identifiers carry.
_TOKEN = re.compile(r"\w(?:[\w.:/#'’\-]|,(?=\d{3}\b))*", re.UNICODE)  # 4,812 is one word
_TRAIL = ".:,;-/#'’"
_HEX = re.compile(r"(?=[0-9a-f]*[a-f])(?=[0-9a-f]*\d)[0-9a-f]{7,40}")
_NUMBER = re.compile(r"\d[\d,]*(?:\.\d+)?")  # 4,812; 600; 0.5
_ORDINAL_DIGITS = re.compile(r"(\d{1,2})(?:st|nd|rd|th)", re.IGNORECASE)
_TIME = re.compile(r"\d{1,2}:\d{2}")
_ISO_DATE = re.compile(r"\b(\d{4})-(\d{2})-(\d{2})\b")
_CONTRACTED_I = re.compile(r"i(?:['’](?:m|ll|d|ve))?", re.IGNORECASE)


@dataclass(frozen=True)
class Claim:
    """One checkable thing a sentence states, as it was written."""

    text: str
    kind: str  # "identifier" | "name" | "figure" | "date"
    value: object = None  # figure: the number; date: (month, day) | ("month", m) | ("weekday", w)


def _tokens(text: str) -> list[tuple[str, int]]:
    """The words of `text` with trailing punctuation off and a possessive's "'s" removed,
    each with its index among the words."""
    out = []
    for m in _TOKEN.finditer(text):
        tok = m.group(0).rstrip(_TRAIL)
        if tok.lower().endswith(("'s", "’s")):
            tok = tok[:-2]
        if tok:
            out.append(tok)
    return list(zip(out, range(len(out))))


def _is_identifier(tok: str) -> bool:
    if _HEX.fullmatch(tok.lower()) or "_" in tok or "::" in tok or "/" in tok:
        return True
    if any(ch.isdigit() for ch in tok) and any(ch.isalpha() for ch in tok):
        return not _ORDINAL_DIGITS.fullmatch(tok)  # "3rd" is a figure or a date's day
    if any(ch.isdigit() for ch in tok) and re.search(r"\d[.:\-/]\d.*[.:\-/]", tok):
        return True  # 0.19.2, 2026-12-03 written out with its separators
    return bool(re.search(r"[A-Za-z]\.[A-Za-z]", tok))  # deploy.sh, x.y


def _is_name(tok: str, first: bool) -> bool:
    letters = tok.replace("-", "").replace("'", "").replace("’", "")
    if not letters.isalpha() or _CONTRACTED_I.fullmatch(tok):
        return False
    if len(letters) > 1 and letters.isupper():
        return True  # HRESULT, UTC
    if any(ch.isupper() for ch in letters[1:]) and any(ch.islower() for ch in letters):
        return True  # RenameGuard, GitHub
    return letters[0].isupper() and not first


def _number_value(tok: str) -> float | None:
    if m := _ORDINAL_DIGITS.fullmatch(tok):
        return int(m.group(1))
    if _NUMBER.fullmatch(tok):
        try:
            return float(tok.replace(",", ""))
        except ValueError:
            return None
    return None


def _word_number(words: list[str]) -> tuple[int, int] | None:
    """The number spelt by the words at the head of `words` ("four thousand eight hundred",
    "twenty-four", "eighteenth"), and how many words it takes; None if they spell none."""
    total, current, used = 0, 0, 0
    for w in words:
        w = w.lower()
        parts = w.split("-")
        if len(parts) == 2 and parts[0] in TENS and (parts[1] in UNITS or parts[1] in ORDINALS):
            current += TENS[parts[0]] + UNITS.get(parts[1], ORDINALS.get(parts[1], 0))
        elif w in UNITS:
            current += UNITS[w]
        elif w in TENS:
            current += TENS[w]
        elif w in ORDINALS and used == 0 or (w in ORDINALS and used and words[used - 1].lower() in TENS):
            current += ORDINALS[w]
            used += 1
            break
        elif w in SCALES and used:
            if SCALES[w] == 100:
                current *= 100
            else:
                total += current * SCALES[w]
                current = 0
        elif w == "and" and used and words[used - 1].lower() in SCALES:
            pass
        else:
            break
        used += 1
    while used and words[used - 1].lower() == "and":
        used -= 1
    return (total + current, used) if used else None


def claims_in(sentence: str) -> list[Claim]:
    """The identifiers, names, figures and dates `sentence` states, in order."""
    toks = [t for t, _ in _tokens(sentence)]
    out: list[Claim] = []
    first = next((i for i, t in enumerate(toks) if any(ch.isalpha() for ch in t)), 0)
    i = 0
    while i < len(toks):
        tok, low = toks[i], toks[i].lower()
        nxt = toks[i + 1].lower() if i + 1 < len(toks) else ""
        # Dates: "December 3rd", "December 3", "the third of December", a weekday.
        if low in MONTHS:
            day = _day_at(toks, i + 1)
            if day:
                value, n = day
                out.append(Claim(" ".join(toks[i:i + 1 + n]), "date", (MONTHS.index(low) + 1, value)))
                i += 1 + n
                continue
            if tok[0].isupper():
                out.append(Claim(tok, "date", ("month", MONTHS.index(low) + 1)))
            i += 1
            continue
        if low in WEEKDAYS:
            out.append(Claim(tok, "date", ("weekday", WEEKDAYS.index(low))))
            i += 1
            continue
        day = _day_at(toks, i)
        if day and len(toks) > i + day[1] + 1 and toks[i + day[1]].lower() == "of" \
                and toks[i + day[1] + 1].lower() in MONTHS:
            n = day[1] + 2
            month = MONTHS.index(toks[i + day[1] + 1].lower()) + 1
            out.append(Claim(" ".join(toks[i:i + n]), "date", (month, day[0])))
            i += n
            continue
        if _TIME.fullmatch(tok):  # 14:08, the same figure as "1408"
            out.append(Claim(tok, "figure", float(tok.replace(":", ""))))
        elif _is_identifier(tok):
            out.append(Claim(tok, "identifier"))
        elif (value := _number_value(tok)) is not None:
            out.append(Claim(tok, "figure", value))
        elif (spelt := _word_number(toks[i:])) is not None:
            value, n = spelt
            text = " ".join(toks[i:i + n])
            if not (n == 1 and low in NOT_FIGURES) and not (low == "one" and nxt not in SCALES):
                out.append(Claim(text, "figure", value))
            i += n
            continue
        elif _is_name(tok, i == first):
            out.append(Claim(tok, "name"))
        i += 1
    return out


def _day_at(toks: list[str], i: int) -> tuple[int, int] | None:
    """A day of the month at toks[i] ("3rd", "3", "third", "twenty-first"), with its length."""
    if i >= len(toks):
        return None
    if (v := _number_value(toks[i])) is not None and v == int(v) and 1 <= v <= 31 and "," not in toks[i]:
        return int(v), 1
    spelt = _word_number(toks[i:])
    if spelt and 1 <= spelt[0] <= 31:
        return spelt
    return None


@dataclass
class Backing:
    """What the talker's sources carry, ready to check claims against."""

    words: set[str] = field(default_factory=set)  # every word and identifier, lower case
    numbers: set[float] = field(default_factory=set)
    days: set[tuple[int, int]] = field(default_factory=set)  # (month, day)
    months: set[int] = field(default_factory=set)
    weekdays: set[int] = field(default_factory=set)

    @classmethod
    def of(cls, *sources: str) -> "Backing":
        b = cls()
        for text in sources:
            b.add(text)
        return b

    def add(self, text: str) -> None:
        """Take in one more source (a finding, the user's turn, a reply that was spoken)."""
        text = text or ""
        for tok, _ in _tokens(text):
            low = tok.lower()
            self.words.add(low)
            self.words.add(low.lstrip("v") if re.match(r"v\d", low) else low)
            for piece in re.split(r"[^\w]+", low):
                if piece:
                    self.words.add(piece)
            for segment in low.split("/"):  # a path backs its file and directory names
                if segment:
                    self.words.add(segment)
            # A number backs a figure only as a number of its own: the 18 in v0.6.18 or
            # the 5 in vuc-e5 does not back "eighteen" or "five".
            if (v := _number_value(tok)) is not None:
                self.numbers.add(v)
        for y, m, d in _ISO_DATE.findall(text):
            self.numbers.update((float(y), float(int(d))))  # "in 2026", "on the 3rd"
            if 1 <= int(m) <= 12:
                self.days.add((int(m), int(d)))
                self.months.add(int(m))
        for c in claims_in(text):  # spelt numbers, times (14:08 is 1408, as it is said) and dates
            if c.kind == "figure":
                self.numbers.add(c.value)
            elif c.kind == "date":
                kind, v = c.value
                if kind == "weekday":
                    self.weekdays.add(v)
                elif kind == "month":
                    self.months.add(v)
                else:
                    self.days.add(c.value)
                    self.months.add(kind)

    def backs(self, claim: Claim) -> bool:
        if claim.kind == "figure":
            return claim.value in self.numbers
        if claim.kind == "date":
            kind, v = claim.value
            if kind == "weekday":
                return v in self.weekdays
            if kind == "month":
                return v in self.months
            return claim.value in self.days
        low = claim.text.lower()
        return low in self.words or (re.match(r"v\d", low) is not None and low[1:] in self.words)

    def unbacked(self, sentence: str) -> list[Claim]:
        """The claims in `sentence` that no source carries."""
        return [c for c in claims_in(sentence) if not self.backs(c)]


@dataclass(frozen=True)
class Held:
    """A sentence the gate did not let through, and the claims that held it."""

    sentence: str
    claims: list[Claim]


class ReplyGate:
    """Gates one reply, sentence by sentence, as the cascade speaks it.

    `ack` is the acknowledgement in the call's language; `promised(sentence)` says whether a
    sentence already promises a check (Language.promised in call_mode)."""

    def __init__(self, backing: Backing, ack: str, promised: Callable[[str], bool]):
        self.backing, self.ack, self.promised = backing, ack, promised
        self.acknowledged = False  # this reply already carries an acknowledgement
        self.held: list[Held] = []

    @property
    def promised_check(self) -> bool:
        """The reply promised a check (the talker's own words or the gate's acknowledgement)."""
        return self.acknowledged

    def say(self, sentence: str) -> str | None:
        """What to speak for `sentence`: itself, the acknowledgement, or nothing."""
        claims = self.backing.unbacked(sentence)
        if claims:
            self.held.append(Held(sentence, claims))
            if self.acknowledged:
                return None
            self.acknowledged = True
            return self.ack
        if self.promised(sentence):
            if self.acknowledged:
                return None  # one acknowledgement per reply
            self.acknowledged = True
        return sentence


@dataclass(frozen=True)
class Gated:
    spoken: list[str]
    promised_check: bool
    held: list[Held]


def gate_reply(sentences: list[str], backing: Backing, ack: str, promised: Callable[[str], bool]) -> Gated:
    """A whole reply through the gate (ReplyGate), for tests and offline checks."""
    gate = ReplyGate(backing, ack, promised)
    spoken = [s for s in (gate.say(x) for x in sentences) if s is not None]
    return Gated(spoken, gate.promised_check, gate.held)
