<!-- cspell:disable -->

# VA-P2 pre-registration: the verifier for "пансион"

Plan: VA-P2 of
[2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).
Spec: [Voice-Apps.md](../../../specs/Voice-Apps.md) → The verifier.

**The thresholds below were approved 2026-11-30 by ZK** (voice-apps q9): rules-then-agent on clean
large-v3 transcripts, at least 36 of 40, at most 2 of 36, agent latency p90 at most 1.5 s. Nothing
was scored against the labels before this commit, and every run names it.

## Question

Once the spotter has heard "пансион", can the verifier tell "start the game now" from every other
use of the word, from the transcript alone, fast enough for a natural start? The three modes of
Voice-Apps.md § The verifier are compared:

- `rules` alone;
- `agent` alone;
- `rules-then-agent`, the default for a `phrase` trigger.

## Inputs

- **Labels:** VA-P1's frozen corpus (`corpora/va-p1-manifest.json`, commit 05477795bb).
  - **P** (40): the game starts now. The right verdict is `real`.
  - **I** (16): later, a question, the past, a negation. The right verdict is `not`.
  - **W** (20): the word as a noun (a guesthouse). The right verdict is `not`.
  - **S** (20): sound-alikes. The right verdict is `not`.

  The verifier only ever sees what the spotter passes, so P, I and W are the cases that matter. S
  is reported, not gated.

- **Transcripts:** the verifier reads the transcript of each item's excerpt, which here is the whole
  item, since every item is one utterance of 10 s or less.
  - **large-v3 (`language=bg`):** the transcripts C4 already produced
    (`results/va-p1-2026-11-30-run-c4.json`): the item's segment texts joined in order.
  - **turbo (`language=bg`):** the same items through the same voice-stt with
    `whisper-large-v3-turbo`, made under the GPU executor's lock, sequentially.
  - **Conditions:** clean, SNR 10 dB and SNR 5 dB.

## The verifier under test (fixed here; written in voice-apps question 2 § 3.4, 2026-11-27)

The rules and the prompt are copied verbatim from question 2 § 3.4. That text predates the corpus
results, so the verifier is not tuned on this test. Nothing in it changes after this file is
committed.

- **Normalisation:** lower-case, punctuation removed, whitespace collapsed.
- **Rules,** checked in order:
  1. `reject`: `пансион(а|ът)? (в|на) [а-я]` (the word followed by a place). The original's `[А-Я]`
     becomes `[а-я]` because the text is lower-cased first.
  2. `accept`: `(започваме|почваме|хайде да играем|да играем) .{0,20}(играта на )?пансион`.
  3. Otherwise there is no match. In `rules` mode that is `not`; in `rules-then-agent` mode the agent
     decides.
- **The minimum STT confidence** is not applied, because voice-stt's segment confidences aren't
  stored in the C4 rows.
- **The agent:**
  - **Model:** the home Qwen served on a GPU executor (D16; the host is in the operator's
    dotfiles), at temperature 0, one request at a time, 10 s timeout. A timeout or an error is
    `not`.
  - **System prompt:** question 2's sentence verbatim, "Is the speaker starting the family game
    Пансион now? Not talking about a boarding house, not quoting the TV.", followed by the output
    format Voice-Apps.md fixes: "Answer only with JSON: {"verdict": "real" or "not",
    "confidence": 0-1, "reason": "…"}". A reply that isn't that JSON counts as `not`.
  - **User message:** the transcript, the time "18:00" and the room label "office".
  - The model, its version and the request settings are recorded with the run.

## The agent's reasoning (decided 2026-11-30 by ZK, voice-apps q10)

The home model reasons before it answers unless that is turned off, and the pre-registration above
didn't say which. With reasoning on, one call took 9.3 s and hit the 10 s timeout. The operator
chose:

- **The gated arm: reasoning off** (`chat_template_kwargs: {"enable_thinking": false}`), 10 s
  timeout. The thresholds are unchanged.
- **Reported, not gated: reasoning on,** with a 30 s timeout.

Both arms run in both agent modes, on both transcript sources.

**Disclosed:** before this choice, while timing calls, I sent one labelled item, question 2's example
"искаш ли после да играем на пансион" (an I item). Reasoning on answered `not` (right); reasoning off
answered `real` (wrong), three times out of three. No other item was seen in agent mode before the
runs.

## Measures

For each mode × transcript source × condition:

- **Sensitivity:** `real` verdicts on P / 40.
- **False accepts on I ∪ W:** `real` verdicts on I and W / 36, also reported for I and W separately.
- **Accepts on S:** `real` verdicts on S / 20.
- **Agent latency** (agent and rules-then-agent): request wall time, as p50 and p90.
- **Agent cost per verdict:** prompt and completion tokens, and the GPU-seconds the server reports.
  The home model has no per-token price.

Rates come with 95 % Wilson intervals. `check_p2_results.py` recomputes every figure from the stored
per-item verdicts.

## Thresholds (approved 2026-11-30 by ZK)

`rules-then-agent` on clean large-v3 transcripts is **viable** when all of these hold:

| Measure                | Threshold         |
| ---------------------- | ----------------- |
| sensitivity on P       | ≥ 0.90 (36 of 40) |
| false accepts on I ∪ W | ≤ 2 of 36         |
| agent latency p90      | ≤ 1.5 s           |

- Every other cell (the other modes, turbo, the noisy conditions) is reported and ranked, not gated.
- As with VA-P1, a viable verifier ranks first; the operator's voice in the room decides
  deployment.

## What is not tested here

- A child's voice, far-field audio and the operator's real phrasing.
- The verifier's input when the spotter misfires on speech it shouldn't hear: that is VA-P3's
  pipeline.
- Prompt injection through the transcript. The agent runs with no tools, under the app's execution
  profile (Voice-Apps.md § The verifier).
