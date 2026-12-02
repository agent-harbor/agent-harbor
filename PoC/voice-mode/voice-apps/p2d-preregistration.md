<!-- cspell:disable -->

# VA-P2d pre-registration: a request to start now is a start

A follow-up to [VA-P2b and VA-P2c on F](results/va-p2f-2026-12-01.md), chosen by ZK on 2026-12-02.
Plan: VA-P2 of [2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).

**The thresholds below were approved 2026-12-02 by ZK** (voice-apps q14). The rules and the agent
were frozen at 351c13b653, before the new test set G was drafted.

## Question

On F, half the starts were requests to the device ("пусни пансиона", "може ли … сега?"), and both
the rules and the agents missed most of them. Once a request to start now counts as a start, can
the rules, or the fast few-shot agent, reach the thresholds on items they have never seen?

## What counts as a start

**A start** is a sentence that makes the game begin now. That is an announcement ("започваме
пансион"), a request ("пусни пансиона"), or a polite question that asks for the game now ("може ли
да играем на пансион сега?").

**Not a start:**

- playing later, in the past, or under a condition;
- a refusal or a negation, including a refused request ("не пускай пансиона");
- a question about the game;
- "пансион" as a guesthouse or a place;
- the television.

## Development data (both seen, reported only)

- **VA-P1's corpus**, as large-v3 transcripts (clean, 10 dB and 5 dB).
- **F**: its 60 items, as written and as large-v3 transcripts. F was a test set for VA-P2b/P2c
  and is development data here.

## The candidates (frozen in this commit)

The rules are in [`p2d_rules.py`](p2d_rules.py). Following F's misses, they add:

- requests ("пусни" and its forms, including the transcriber's misspellings of it seen in F);
- "искам", "нека" and "айде";
- a polite question that asks for the game now ("може ли …" with "сега" or a start verb);
- "ако обичаш" read as politeness, not as a condition.

Everything else is VA-P2b's order of checks, unchanged.

**The agent is arm C**, in [`p2d_agent.py`](p2d_agent.py): the home model with reasoning off, at
temperature 0.

- **Prompt:** VA-P2's, with the definition of a start above added.
- **Examples:** eight written for that file and in no development or test set. Three are starts
  (an announcement, a request, a polite question). Five are not (a condition, a question about
  later, a refused request, an invitation for tomorrow, a guesthouse).
- **Outages:** if the home model's server goes down, the agent waits and asks the same item
  again, so an outage is never scored. A timeout (10 s) counts as `not`.

**Development figures** (reported, not gated):

| Candidate | VA-P1 corpus, clean: starts / others / S | F as written | F, large-v3 | p90    |
| --------- | ---------------------------------------- | ------------ | ----------- | ------ |
| rules     | 38/40, 0/36, 0/20                        | 30/30, 0/30  | 28/30, 0/30 |        |
| agent C   | 40/40, 0/36, 0/20                        |              | 27/30, 0/30 | 1.23 s |

- **The rules were written against F's misses,** so their F figures are optimistic by
  construction.
- **The rules' two misses on F's transcripts** are transcription errors no rule can fix: "Пенсион"
  for "Пансион", and "Истин" for "Искам".
- **On the VA-P1 corpus with babble,** the rules accepted 36 of 40 starts at 10 dB and 24 of 40 at
  5 dB, with 0 others at each.

## Test set G

A fresh agent, blind to these rules and examples, drafts it after this commit is pushed. It is the
same arrangement as F, and the operator decides whether to edit it.

- **30 starts.** At least 12 are requests or polite questions, and at least 12 are announcements.
- **30 others.** At least 8 are intentions (later, past, a condition), at least 6 are negations or
  refused requests, and at least 8 are the guesthouse or a place.
- **The file:** one sentence per line, tagged `S` or `O`, sent as text. Its sha256 is recorded
  before it is read.
- **Rendering:** each sentence is spoken with macOS `say -o` (voice Daria, 190 wpm, never played)
  and transcribed by large-v3 under the gpu2 lock.

## Measures (on G)

For the rules on {text as written, large-v3 transcript}, and for the agent on the transcript:

- `real` on the 30 starts and on the 30 others, with Wilson intervals;
- for the agent, latency p50 and p90, tokens per verdict, errors and pauses.

Reported, not gated: rules-then-agent, both ways as on F (both must accept; either may accept).

## Thresholds (approved 2026-12-02 by ZK, voice-apps q14)

A candidate is **viable**, on G's large-v3 transcripts, when all of these hold:

| Measure                   | Threshold  |
| ------------------------- | ---------- |
| starts accepted           | ≥ 27 of 30 |
| other uses accepted       | ≤ 1 of 30  |
| agent latency p90 (agent) | ≤ 1.5 s    |

These are VA-P2b's and VA-P2c's thresholds, unchanged.

## What is not tested

His real voice and room, and a child's phrasing. The items are an agent's words, read by a
synthetic voice.
