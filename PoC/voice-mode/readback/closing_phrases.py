# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The closing-phrase detector of a dictation (VUC-R6;
specs/Voice-Read-Back.md § When the Read-Back Comes → Closing phrases, and
§ Configuration).

A dictation ends when the user says a closing phrase of one of three kinds:

  end            `end_commands`       ("go", "go ahead", "done", "that's it")
  go_ahead_now   `immediate_phrases`  ("go ahead right away", ...)
  confirm_first  `review_phrases`     ("ask for confirmation before sending", ...)

A phrase counts only when (the spec's three rules):

1. it stands alone at the end of the utterance: the closing words are
   exactly the phrase, optionally followed by one "it" or "this";
2. it follows a pause of at least `end_command_pause_ms`;
3. no speech follows it for `end_command_hold_ms`.

Nothing is decided until the hold has passed, and the longest phrase that
matches the closing words wins, so "go ahead" followed within the hold by
"right away" is "go ahead right away" (go ahead now), never the plain end
command.

Inputs. The detector does not measure silence itself: it takes the
silences as a speech/silence detector measured them, already qualified.

- `pauses`: the silences at least `end_command_pause_ms` long, as
  `Silence(start, end)` in seconds of audio (`end` is where speech resumed,
  `None` while it has not);
- `holds`: the silences at least `end_command_hold_ms` long, the same way.
  A hold's decision time is `start + hold_ms / 1000`: the moment the hold
  has passed;
- `words`: the STT's timed words (`Word(text, start, end)`, seconds of
  audio). Words are placed by their end: a word follows a silence when it
  ends more than PLACE_SECS after the silence begins. An STT's word
  timestamps are coarser than a VAD's silence timing, and Whisper's are
  lopsided: it gives the silence before a word to that word ("Go" from
  1.74 to 2.96 s for speech at 2.76-3.34 s, VUC-R6 development check), while
  a word's end stays within about 0.1 s of the speech's (and may be early
  by up to ~0.3 s, which only keeps it on the right side).

`spans_to_silences()` turns plain speech spans (start, end) into qualified
silences for callers that have spans rather than a detector per threshold.

Decisions the spec leaves open, taken here (and reported with VUC-R6):

- The start of the dictation counts as a pause: a dictation that is only
  "done" ends, with empty text.
- A hold that passes without a closing phrase makes the words before it
  dictated text for good: the closing words of a later hold start after it
  (a tail never spans a silence the hold has already passed over).
- A phrase may begin at the start of the speech after the previous hold
  only when that hold's silence was also a pause (when `pause_ms` >
  `hold_ms`, a hold silence need not be one).
- Several phrases matching the same closing words cannot happen (no phrase
  is in two lists); several tails matching different phrases are settled
  by the longest phrase, in words, not counting a trailing "it"/"this".
- With `override_phrases = false`, a go-ahead-now or confirm-first phrase
  acts as a plain end command (Voice-Read-Back.md § Going Ahead or Waiting
  for OK): the kind is "end", the phrase is still reported.

Pure and standard library only: the bench (r6_bench.py) and the checker
(check_closing_phrase_results.py) both call `decide_stream`, so a stored
run recomputes exactly.
"""

from __future__ import annotations

import re
from dataclasses import dataclass, field
from typing import Callable, Iterable, Sequence

KINDS = ("end", "go_ahead_now", "confirm_first")
NONE = "none"
TRAILING = ("it", "this")  # the only extra word a phrase may carry, at its end
PLACE_SECS = 0.1  # a word ending later than this after a silence's start is after the silence

# specs/Voice-Read-Back.md § Configuration (approved 2026-11-24).
DEFAULT_END_COMMANDS = ("go", "go ahead", "done", "that's it")
DEFAULT_IMMEDIATE_PHRASES = ("go ahead right away", "go ahead without confirmation", "go ahead without confirming",
                             "do it right away", "no need to confirm")
DEFAULT_REVIEW_PHRASES = ("ask for confirmation before sending", "ask for confirmation before executing",
                          "ask for confirmation first", "ask me before sending", "confirm with me first")
# end_command_pause_ms / end_command_hold_ms: 200 / 1200 since VUC-R6 (the
# spec's 400 / 800 gave false ends on the R6 corpus). R6's corpus, bench and
# checker never take these defaults: they sweep explicit values.
DEFAULT_PAUSE_MS = 200
DEFAULT_HOLD_MS = 1200

_APOSTROPHES = str.maketrans({"’": "'", "‘": "'", "`": "'"})
_NOT_WORD = re.compile(r"[^a-z0-9' ]+")


class ConfigError(ValueError):
    """The phrase lists or the timings are not usable (checked on load)."""


def normalize(text: str) -> list[str]:
    """The words of `text`, lower-cased, without punctuation (apostrophes
    kept, so "that's" stays one word; hyphens split, so "right-away" is two)."""
    t = text.lower().translate(_APOSTROPHES).replace("-", " ")
    t = _NOT_WORD.sub(" ", t)
    return [w.strip("'") for w in t.split() if w.strip("'")]


@dataclass(frozen=True)
class Config:
    """`[voice.readback]`'s closing-phrase keys. `Config.load(table)` reads a
    parsed TOML table; the constructor checks the lists either way."""

    end_commands: tuple[str, ...] = DEFAULT_END_COMMANDS
    immediate_phrases: tuple[str, ...] = DEFAULT_IMMEDIATE_PHRASES
    review_phrases: tuple[str, ...] = DEFAULT_REVIEW_PHRASES
    end_command_pause_ms: int = DEFAULT_PAUSE_MS
    end_command_hold_ms: int = DEFAULT_HOLD_MS
    override_phrases: bool = True
    # phrase words -> (kind, the phrase as configured); built by __post_init__
    table: dict = field(default_factory=dict, compare=False, repr=False)

    def __post_init__(self):
        for name in ("end_command_pause_ms", "end_command_hold_ms"):
            v = getattr(self, name)
            if isinstance(v, bool) or not isinstance(v, int) or v <= 0:
                raise ConfigError(f"{name} must be a positive integer of milliseconds, not {v!r}")
        seen: dict[tuple[str, ...], tuple[str, str]] = {}
        for kind, key in zip(KINDS, ("end_commands", "immediate_phrases", "review_phrases")):
            phrases = getattr(self, key)
            if isinstance(phrases, str) or not isinstance(phrases, (list, tuple)):
                raise ConfigError(f"{key} must be a list of phrases, not {phrases!r}")
            object.__setattr__(self, key, tuple(phrases))
            for p in phrases:
                if not isinstance(p, str):
                    raise ConfigError(f"{key}: {p!r} is not a string")
                words = tuple(normalize(p))
                if not words:
                    raise ConfigError(f"{key}: {p!r} has no words")
                if words in seen and seen[words][0] != kind:
                    raise ConfigError(f"{p!r} is in {key} and also, as {seen[words][1]!r}, in the "
                                      f"{seen[words][0]} list: no phrase may appear in two lists")
                seen.setdefault(words, (kind, p))
        object.__setattr__(self, "table", seen)

    @classmethod
    def load(cls, table: dict) -> "Config":
        """From a parsed `[voice.readback]` table; unknown keys are ignored
        (they belong to the rest of the read-back), missing ones default."""
        keys = ("end_commands", "immediate_phrases", "review_phrases", "end_command_pause_ms",
                "end_command_hold_ms", "override_phrases")
        return cls(**{k: table[k] for k in keys if k in table})

    @property
    def pause_secs(self) -> float:
        return self.end_command_pause_ms / 1000

    @property
    def hold_secs(self) -> float:
        return self.end_command_hold_ms / 1000

    def match(self, words: Sequence[str]) -> tuple[str, str, int] | None:
        """(kind, phrase, phrase length in words) when `words` (normalized)
        are exactly a phrase, or a phrase and one trailing "it"/"this"."""
        w = tuple(words)
        hit = self.table.get(w)
        if hit is None and len(w) > 1 and w[-1] in TRAILING:
            hit = self.table.get(w[:-1])
            w = w[:-1]
        if hit is None:
            return None
        return hit[0], hit[1], len(w)


@dataclass(frozen=True)
class Word:
    text: str
    start: float
    end: float


@dataclass(frozen=True)
class Silence:
    """A silence as a detector measured it: from the end of speech to where
    speech resumed (`end` None: not yet, or never)."""

    start: float
    end: float | None = None


@dataclass(frozen=True)
class Decision:
    kind: str  # one of KINDS, or NONE
    decision_time: float | None = None  # audio s: the hold has passed (None: no decision)
    phrase: str | None = None  # the configured phrase that matched
    closing_words: str = ""  # what was said, normalized ("ask me before sending it")
    text: str = ""  # the dictation without the closing phrase
    hold_index: int | None = None  # which hold decided it
    phrase_start: float | None = None  # audio s: where the closing words begin (after their pause)
    phrase_end: float | None = None  # audio s: the end of speech the hold followed

    def as_dict(self) -> dict:
        return {"kind": self.kind, "decision_time": _r(self.decision_time), "phrase": self.phrase,
                "closing_words": self.closing_words, "text": self.text, "hold_index": self.hold_index,
                "phrase_start": _r(self.phrase_start), "phrase_end": _r(self.phrase_end)}


def _r(x):
    return None if x is None else round(x, 4)


def spans_to_silences(spans: Iterable[tuple[float, float]], min_secs: float, stream_end: float | None = None,
                      ) -> list[Silence]:
    """The silences at least `min_secs` long between speech spans (sorted
    (start, end) in seconds), and after the last span when the stream runs
    at least `min_secs` past it (`stream_end`), or always when it is None
    (the stream is over and silent)."""
    spans = sorted(spans)
    out = []
    for (_, e), (s, _) in zip(spans, spans[1:]):
        if s - e >= min_secs - 1e-9:
            out.append(Silence(e, s))
    if spans:
        last = spans[-1][1]
        if stream_end is None or stream_end - last >= min_secs - 1e-9:
            out.append(Silence(last, None))
    return out


def _after(w: Word, s: Silence) -> bool:
    """Whether word `w` comes after silence `s` began (see PLACE_SECS)."""
    return w.end > s.start + PLACE_SECS


def _phrase_kind(cfg: Config, kind: str) -> str:
    return kind if cfg.override_phrases else "end"


def match_at_hold(words: Sequence[Word], pauses: Sequence[Silence], hold: Silence, after: Silence | None,
                  cfg: Config) -> Decision | None:
    """Whether the hold `hold` ends the dictation: the closing words are the
    speech after a pause (or after the previous hold `after`, or the start)
    up to `hold`, and the longest phrase among them wins. None: no phrase."""
    upto = [w for w in words if not _after(w, hold)]  # the words before the hold
    # Candidate starts: the silence each begins after (None: the dictation's
    # start), and where its speech begins. They are the previous hold's
    # silence when it is also a pause, and every pause inside the run.
    starts: list[tuple[Silence | None, float]] = []
    if after is None:
        starts.append((None, 0.0))
    for p in pauses:
        if p.end is None or p.end > hold.start + 1e-9:
            continue  # not over before the hold began: the hold's own silence, or later
        if after is not None and p.start < (after.end if after.end is not None else 1e18) and p.end > after.start:
            starts.append((after, p.end))  # the previous hold's silence, which is also a pause
        elif after is None or (after.end is not None and p.start >= after.end - 1e-9):
            starts.append((p, p.end))
    best: tuple[int, float, Decision] | None = None
    for sil, begin in starts:
        tail = [w for w in upto if sil is None or _after(w, sil)]
        toks = [t for w in tail for t in normalize(w.text)]
        if not toks:
            continue
        m = cfg.match(toks)
        if m is None:
            continue
        kind, phrase, n = m
        before = [w for w in upto if sil is not None and not _after(w, sil)]
        d = Decision(kind=_phrase_kind(cfg, kind), decision_time=hold.start + cfg.hold_secs, phrase=phrase,
                     closing_words=" ".join(toks), text=" ".join(w.text.strip() for w in before).strip(),
                     phrase_start=begin, phrase_end=hold.start)
        key = (n, float("inf") if sil is None else -sil.start)
        if best is None or key > best[:2]:
            best = (key[0], key[1], d)
    return None if best is None else best[2]


def decide_stream(holds: Sequence[Silence], pauses: Sequence[Silence], words_for: Callable[[int], Sequence[Word]],
                  cfg: Config) -> Decision:
    """The first hold, in time order, at which a closing phrase stands; the
    words at hold i are `words_for(i)` (a live system has a newer transcript
    at each hold). Decision(NONE) with every word as text when none does."""
    holds = sorted(holds, key=lambda h: h.start)
    pauses = sorted(pauses, key=lambda p: p.start)
    prev = None
    words: Sequence[Word] = ()
    for i, h in enumerate(holds):
        words = words_for(i)
        d = match_at_hold(words, pauses, h, prev, cfg)
        if d is not None:
            return Decision(**{**d.__dict__, "hold_index": i})
        prev = h
    return Decision(NONE, text=" ".join(w.text.strip() for w in words).strip())


def decide(words: Sequence[Word], pauses: Sequence[Silence], holds: Sequence[Silence], cfg: Config | None = None,
           ) -> Decision:
    """`decide_stream` with one transcript for the whole dictation."""
    ws = sorted(words, key=lambda w: w.start)
    return decide_stream(holds, pauses, lambda _i: ws, cfg or Config())


def decide_spans(words: Sequence[Word], spans: Iterable[tuple[float, float]], cfg: Config | None = None,
                 stream_end: float | None = None) -> Decision:
    """From plain speech spans: the pauses and holds are their silences at
    least `end_command_pause_ms` / `end_command_hold_ms` long."""
    cfg = cfg or Config()
    spans = list(spans)
    return decide(words, spans_to_silences(spans, cfg.pause_secs, stream_end),
                  spans_to_silences(spans, cfg.hold_secs, stream_end), cfg)
