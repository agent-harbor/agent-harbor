<!-- cspell:words pyannote Zosia Zuzana -->

# VA-P6 pre-registration: household speaker gating

Plan: VA-P6 of [2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).
Spec: [Voice-Apps.md § Speaker Gating](../../../specs/Voice-Apps.md#speaker-gating), which proposes
the margin of 0.10 that this bench measures.

**The thresholds below were approved 2026-12-01 by ZK** (voice-apps q13), with scoring on m4.
Nothing in the household's set was scored before this commit.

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
H is built in two phases (ZK, q13):

- **Phase 1, now:**
  - `adult1` is the operator, from the 30 Bulgarian sentences he recorded earlier on a headset.
    [`p6_import.py`](p6_import.py) splits them by sentence number only: s01–s06 joined in pairs as
    the three enrollment passages, s07–s11 as the say-it takes, s12–s30 as 19 test takes. They
    are not the endpoint phone, and all come from one session, so phase 1 is optimistic about
    false rejects.
  - The television stretches, which the operator records.
  - Phase 1 has one member, so it cannot show a confusion or test the margin. Its gated measures
    are `adult1`'s false rejects and the television.
- **Phase 2, later:** the other members enroll when everything is ready. They use the sheet
  below, or the diarization path.

The rest of this section is the sheet's protocol, which phase 2 follows.

- **Each member:** three enrollment passages and five say-it takes, in one session. Then 20 test
  phrases in a later session: 10 near the phone and 10 from across the room.
- **Television:** 40 short stretches of television or radio speech, recorded by the same phone.
  The operator chooses what plays. These are the non-members.
- **The recorder:** the endpoint phone that will hear the game, not a desk microphone (operator,
  2026-11-28). Each recording run is approved by the operator by name.
- **A child** records only with the operator's explicit consent.
- **The host is m4** (ZK, q13). Every take and every embedding stays there. Only per-take
  scores leave it.

### The diarization path (an option for phase 2)

The operator records ambient living-room audio himself, on the endpoint phone.
[`p6_diarize.py`](p6_diarize.py) then:

1. finds the speakers in it (pyannote segmentation 3.0 plus TitaNet-small, clustered);
2. writes each speaker's pieces to its own folder on m4.

The operator listens to the folders himself. He renames each one he recognises to a label, and
deletes every piece in it that belongs to someone else. Then the folder's pieces, in time order,
become three enrollment passages, five say-it takes and up to 20 test takes. Nothing is chosen
by score.

On a synthetic room of three voices, the clusters were only 75–85 % one speaker, so the pruning
is required. Test takes from a conversation are not the trigger phrases of the sheet, and the
report says which path each member came from.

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
| false rejects, each member       | ≤ 20 % of their test takes |
| television identified as members | ≤ 1 of 40                  |

- **False rejects:** ≤ 20 % is the approved 4 of 20. For phase 1's 19 test takes, that is
  ≤ 3 of 19.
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
- **No household take had been scored at this commit.** For phase 1, only the durations of the
  30 sentences were read, which is how the split was chosen.
- **The synthetic visitors** (Zosia, Zuzana, Lana, Laura, Grandpa) are also scored against H's
  profiles as extra non-members. They are reported, not gated.

## Load

Embedding 212 takes took under a minute on one CPU thread. No GPU is used and no lock is taken.
