<!-- cspell:disable -->

# VA-P2b pre-registration: verifier rules that know intention

A follow-up to [VA-P2](results/va-p2-2026-11-30.md), chosen by ZK on 2026-11-30. Plan: VA-P2 of
[2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).

**The thresholds below were approved 2026-12-01 by ZK** (voice-apps q11). Nothing is scored
against the fresh items' labels before the freeze commit, which fixes the rules and settings.

## Question

VA-P2's rules accepted 20 of 40 "start now" items, and they also accept a later or asked intention
("искаш ли после да играем на пансион?"). Can rules that reject intention and know more ways of
starting reach the thresholds on items they have never seen?

## Development and test are kept apart

- **Development set: VA-P1's corpus** (P, I, W, S). Its labels and VA-P2's results have been seen,
  so the new rules are written and tuned on it. Its figures are reported as development figures
  only, never against the thresholds.
- **Test set F: fresh items, written by the operator,** in his own words, as he'd say them at home.
  - **30 "start now"** (the game begins with this sentence).
  - **15 intention:** later, a question, the past, a negation, a wish.
  - **15 noun:** the guesthouse, a place, a story about a stay.

  He sends them as text, and I don't read them before the rules are frozen. A script reads them only
  after the freeze commit, which this file names when it is committed. Each item is also spoken with
  macOS `say -o`, voice Daria, at 190 wpm, and transcribed by large-v3 (`language=bg`) under the GPU
  lock, so the rules see real transcription errors. Both forms are scored: the text as written, and
  the transcript.

## The rules under test (frozen in this commit)

They are in [`p2b_rules.py`](p2b_rules.py), written and tuned on the development set and frozen in
the commit that carries this sentence, before F was read. Checked in order:

- **No trigger** (no "пансион" stem) → `not`.
- **A place after the trigger** ("в", "на" or "до" + a word) → `not`.
- **An intention that isn't now** → `not`: a question mark, a time word ("после", "утре",
  "довечера", "вечера", "вчера", "тогава", "след", "кога", "първо", …), a past form ("играхме", …),
  a negation ("не", "няма", …), a wish or a condition ("искаш ли", "може ли", "дали", "ако"), or
  "ще" without "сега".
- **A present-tense start cue** ("започ…", "почв…", "почн…", "давай…", "хайде", "време е",
  "сядай…", "към играта", "сега", "всички по местата") → `real`.
- **Otherwise** → `not`.

**Development figures** (VA-P1's corpus, reported, not gated). Clean large-v3: 38 of 40 "start now"
accepted, 0 of 56 others. At 10 dB: 36 and 0; at 5 dB: 24 and 0. Clean turbo: 34 and 0. The two
clean misses are one start that the transcriber turned into a question ("започваме ли … ?").

## Measures (on F)

For each of {text, large-v3 transcript}:

- `real` verdicts on the 30 "start now" items;
- `real` verdicts on the 30 others (and on intention and noun apart);
- with 95 % Wilson intervals.

Also reported, not gated: rules-then-agent with VA-P2's agent (reasoning off) on F, and every figure
on the development set.

## Thresholds (approved 2026-12-01 by ZK, voice-apps q11)

Rules alone, on the large-v3 transcripts of F, are **viable** when both hold:

| Measure              | Threshold  |
| -------------------- | ---------- |
| "start now" accepted | ≥ 27 of 30 |
| other uses accepted  | ≤ 1 of 30  |

The text-as-written cells are reported beside them, to show how much transcription costs.

## What is not tested

His real voice and room. The items are his words, read by a synthetic voice. A child's phrasing.
