<!-- cspell:disable -->

# VA-P2c pre-registration: a verifier agent that reasons enough, fast enough

A follow-up to [VA-P2](results/va-p2-2026-11-30.md), chosen by ZK on 2026-11-30. Plan: VA-P2 of
[2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).

**The thresholds below were approved 2026-12-01 by ZK** (voice-apps q11). Nothing is scored
against the fresh items' labels before the freeze commit, which fixes the rules and settings.

## Question

In VA-P2 the home model judged intention well only when it reasoned (39 of 40, 1–3 of 36 wrong),
but then took 20–27 s (p90). Without reasoning it took about 1.3 s and let later intentions
through. Is there a setting or a model that keeps most of the accuracy within 1.5 s?

## Candidates

The agent's prompt, input and output are VA-P2's, unchanged, and temperature is 0.

- **A: the same home model, with its reasoning capped.** The cap is `thinking_budget_tokens` per request (64, 128 or 256),
  which the home server supports (inference-node, 2026-11-30).
- **B: a small reasoning model.** Not run: inference-node reports (2026-11-30) that no separate model
  fits beside the home model on its GPUs today, and that the home model is itself a mixture of
  experts with about 3B active parameters. B stays a later option.
- **C: the reasoning-off home model with a few labelled examples in the prompt** (few-shot). The
  examples are written for this file and are not development or test items.

The development set (VA-P1's corpus transcripts, large-v3, clean) picks each candidate's setting: the
budget for A and the examples for C. Its figures are reported as development figures
only.

## Settings, chosen on the development set and frozen in this commit

The code is in [`p2c_bench.py`](p2c_bench.py). Development figures on VA-P1's clean large-v3
transcripts (96 items; reported, not gated):

| Candidate        | "start now" (of 40) | others (of 36) | S (of 20) | p90    | tokens |
| ---------------- | ------------------- | -------------- | --------- | ------ | ------ |
| A, budget 64     | 31                  | 3              | 0         | 3.31 s | 168    |
| A, budget 128    | 23                  | 1              | 0         | 3.61 s | 228    |
| A, budget 256    | 35                  | 4              | 0         | 4.91 s | 343    |
| C, five examples | 38                  | 0              | 0         | 0.76 s | 35     |

- **A is frozen at budget 64,** its fastest. No budget comes within 1.5 s on development, so A is
  expected to fail the latency threshold on F. It is scored anyway, as pre-registered.
- **C is frozen with the five examples in `p2c_bench.py`** (`FEW_SHOT`): two starts, a promise for
  the evening, a question about later, and a guesthouse. None is a development or test item.

## Test set

**F**, shared with [VA-P2b](p2b-preregistration.md): the operator's 30 "start now" and 30 other
items, as large-v3 transcripts. Each candidate, at its chosen setting, is scored on F **once**.

## Measures (on F)

For each candidate:

- `real` verdicts on the 30 "start now" items and on the 30 others, with Wilson intervals;
- agent latency p50 and p90 (request wall time);
- tokens per verdict, and errors.

## Thresholds (approved 2026-12-01 by ZK, voice-apps q11)

A candidate is **viable**, as the agent alone on F's large-v3 transcripts, when all of these hold:

| Measure              | Threshold  |
| -------------------- | ---------- |
| "start now" accepted | ≥ 27 of 30 |
| other uses accepted  | ≤ 1 of 30  |
| agent latency p90    | ≤ 1.5 s    |

- **The ranking:** viable candidates rank by p90.
- **The deployed verifier** pairs the best of VA-P2b's rules and this agent as rules-then-agent.
  That combination is measured on F too, and reported, not gated.

## Load

One request at a time on a shared executor, with a warning to voice-mgr before any GPU lock. B needs
inference-node to serve a model; nothing is installed on an executor without its owner.
