# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""When a partial transcript is stable, and how a final transcript differs
from it (README.md, "Early partials").

The brain may start working on a partial transcript before the user's turn
ends (--brain-early). Two rules decide what happens:

- **Stable** (prefix stability). Partials re-transcribe the turn's audio so
  far every --stt-partials seconds (0.5 s in the bench). A partial is stable
  when it and the `agree` - 1 partials before it (default agree = 2: it and
  the one before) only ever grew: each begins with every word of the one
  before it, after normalize(), so recognition revised nothing it had
  already written ("which branch is the plant" then "which branch is the
  platform" is a revision, not growth). Equal partials count as growth. It
  must also have at least `min_words` words (default 3). Measured on m4
  (2026-11-03): Smart Turn ends a short question 0.26 s after the end of
  speech, before the next partial could repeat the last one, so the stricter
  rule "the last two partials are equal" never fired; prefix stability fires
  on the partial that covers the end of speech (+0.05 s), and also on a
  fragment while the user is still speaking, which the final transcript then
  "extends" (below).
- **Differs.** When the final transcript arrives it is compared with the
  partial the brain got, after normalize():
  - "same": equal, or equal once spaces are removed ("plat form" and
    "platform"). Case, punctuation, apostrophes and filler words are not a
    difference. The early request stands and its answer is used.
  - "extends": the partial's words are a strict prefix of the final's: the
    user went on after the pause. The in-flight request is amended: stopped
    and re-asked with the full words, the agent told that it may reuse what it
    found for the partial.
  - "differs": anything else (a word changed, or the partial had words the
    final does not): the partial was misheard. The in-flight request is
    cancelled and the brain restarts on the final words, told to drop its
    work on the partial.
  Every word that is not a filler counts: "repo" and "repos", or "platform"
  and "infra", are a meaningful difference, because the brain's answer could
  depend on it.
"""

import re

# Hesitation words speech recognition writes out; they carry no request.
# Not "ah" or "eh": "AH" is how users say Agent Harbor.
FILLERS = frozenset({"um", "uh", "er", "erm", "hmm", "hm", "mm", "mhm"})

SAME, EXTENDS, DIFFERS = "same", "extends", "differs"


def words(text):
    """The words of a transcript for comparison: lower case, letters and
    digits only, apostrophes dropped ("repo's" is "repos"), fillers removed."""
    flat = re.sub(r"[^a-z0-9' ]+", " ", (text or "").lower()).replace("'", "")
    return [w for w in flat.split() if w not in FILLERS]


def normalize(text):
    """Transcript text for comparison (words() joined by single spaces)."""
    return " ".join(words(text))


def stable(texts, agree=2, min_words=3):
    """True when the last of `texts` (a turn's partials, in order) is stable:
    it and the `agree` - 1 before it each begin with every word of the one
    before, and it has at least `min_words` words (the module docstring's
    "stable" rule)."""
    if agree < 1 or len(texts) < agree:
        return False
    last = [words(t) for t in texts[-agree:]]
    if len(last[-1]) < max(1, min_words):
        return False
    return all(b[: len(a)] == a for a, b in zip(last, last[1:]))


def change(partial, final):
    """How the final transcript relates to the partial the brain got:
    SAME, EXTENDS or DIFFERS (the module docstring's "differs" rule)."""
    p, f = words(partial), words(final)
    if p == f or "".join(p) == "".join(f):
        return SAME
    if p and len(f) > len(p) and f[: len(p)] == p:
        return EXTENDS
    return DIFFERS
