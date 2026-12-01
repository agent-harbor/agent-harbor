# VA-P6 pre-registration: household speaker gating

Plan: VA-P6 of [2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).
Spec: [Voice-Apps.md § Speaker Gating](../../../specs/Voice-Apps.md#speaker-gating), which proposes
the margin of 0.10 that this bench measures.

**Draft: the thresholds below await approval.** Nothing in the household's set is scored before
they are approved and committed with the approver's initials.

## Question

When a household enrolls several voices, can the gate tell its members apart on the phone that
hears them, keep television out, and say "not sure who" rather than pick the wrong person?

## The gate

As [`p6_gate.py`](p6_gate.py) scores it, frozen with this file:

- **Model:** NeMo TitaNet-small through sherpa-onnx, one thread (the model Voice Activation's
  enrollment names), pinned by its SHA-256.
- **Profile:** the mean of the L2-normalised embeddings of a member's three enrollment passages.
- **Per-speaker threshold** (MN-Q6): the lowest of the member's five say-it scores against their
  own profile, minus 0.05, kept within 0.30–0.70.
- **Decision:** the best-matching member is identified only when their score reaches their
  threshold and the second-best member's score is at least the margin lower. Otherwise the answer
  is "not sure who", which fails every gate.

## Test set: H, the household's own takes

[`p6/recording-bg.md`](p6/recording-bg.md) is the sheet. The members are the people the operator
enrolls (the pilot site in the operator's dotfiles). Speaker folders carry labels, never names.

- **Each member:** three enrollment passages and five say-it takes, in one session. Then 20 test
  phrases in a later session: 10 near the phone and 10 from across the room.
- **Television:** 40 short stretches of television or radio speech, recorded by the same phone.
  The operator chooses what plays. These are the non-members.
- **The recorder:** the endpoint phone that will hear the game, not a desk microphone (operator,
  2026-11-28). Each recording run is approved by the operator by name.
- **A child** records only with the operator's explicit consent. The child's takes, and every
  embedding, stay on the host the operator names. Only per-take scores leave it.

## Measures (on H's test takes only)

- **Per member:** identified as themselves; "not sure" (a false reject); identified as another
  member (a confusion), naming which. Each comes with a Wilson interval, near and far separately
  and together.
- **Television:** stretches identified as any member.
- **The margin:** each of 0, 0.05, 0.10, 0.15 and 0.20 is reported. Only 0.10 is gated.
- **The scores:** each member's mean score against every profile, and the calibrated thresholds.

## Thresholds (proposed, at margin 0.10)

| Measure                          | Threshold                  |
| -------------------------------- | -------------------------- |
| confusions between members       | 0, over all members' takes |
| false rejects, each member       | ≤ 4 of 20                  |
| television identified as members | ≤ 1 of 40                  |

- **Confusions** are held to zero: a confusion lets a child start an app restricted to a parent.
  A false reject only costs a repeat.
- **If 0.10 fails but another margin passes,** that is reported, not gated. The margin goes back
  to the spec as a proposal.
- **If only the far takes fail,** VA-P6 is still scored as failing, and the report says so.

## What has been seen

- **The harness was checked on a synthetic household** ([`p6_fixture.py`](p6_fixture.py)):
  - four members and five visitors, all macOS `say` voices, one of them a member's voice
    resampled 1.2× as a stand-in for a child;
  - at margin 0.10, two of 80 member takes came back "not sure", there were no confusions, and one
    of 100 visitor takes was let in.
- **It says nothing about real voices.** Its five say-it takes are near-identical, so every
  threshold sat at the 0.70 cap. Real takes vary more.
- **No household take exists yet.**

## Load

Embedding 212 takes took under a minute on one CPU thread. No GPU is used and no lock is taken.
