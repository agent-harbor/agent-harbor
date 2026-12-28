<!-- cspell:disable -->

# VA-P1a pre-registration: a looser text match and partial transcripts, on C2 and C4

Plan: VA-P1 of
[2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).
Spec: [Voice-Apps.md](../../../specs/Voice-Apps.md) → The Trigger Pipeline, The rolling buffer,
Endpoints too slow for a spotter. It is the first follow-up that
[results/va-p1-2026-11-30.md](results/va-p1-2026-11-30.md) § Next names. VA-P1's corpus, measures
and thresholds stay as [preregistration.md](preregistration.md) fixes them (thresholds approved as a
ranking 2026-11-29 by ZK). This file adds two things to measure, and it is committed
before any of them is scored.

**Status:** approved by the principles council (question of 2026-12-24). Nothing below runs before that
approval.

## Question

Can C2 (Silero + Parakeet on the endpoint), or C4 (Silero on the endpoint, large-v3 on the hub),
meet the approved thresholds when:

1. the text match accepts the common mistranscriptions of "пансион", and
2. the recogniser also transcribes the open segment while it grows, so that a hit can land near
   the word instead of at the segment's end?

VA-P1 found both losses: the misses were mostly the word mistranscribed
([va-p1-2026-11-29.md](results/va-p1-2026-11-29.md) § What the misses show), and scoring within
±1.0 s of the word cost the recognisers up to 24 points against any-hit recall.

## What has been seen already

The match variants below were drawn from the misses listed in va-p1-2026-11-29.md (Parakeet:
"Сион", "Сенсион", "бансионът", "Вмесион", "pansión"; whisper small: "пенсион", "пънсион"). They
were chosen after the stored transcripts were seen, on the same corpus they are scored on. No
variant has been scored on S or U, and no partial transcript exists yet. So a configuration that
passes here is a **candidate for confirmation**, not a result: it needs a fresh set (new sentences,
separately pre-registered) before it replaces C2 as the interim spotter in VA-P3.

## Corpus

VA-P1's, unchanged (preregistration.md § Corpus): sets P, I, W, S and U, with P, I, W and S also
mixed with babble at 10, 5 and 0 dB.

- **Rescoring (arm F)** reads the stored rows. They were made on the corpus whose hash is
  `34c7134b…`, before the 2026-12-12 revision of four U items (U0228, U0714, U0762, U0849). The
  scorer checks them against the manifest of the pre-registration commit they name, as now.
- **New runs (arm R)** use the current corpus (`9b074e46…`, the manifest in this commit). The
  first command of every run is `fixture.py --check`, and the run refuses on any hash mismatch.
- The four revised U items are reported on their own as well, so the two corpora can be compared.

## Candidates and arms

| Id   | Recogniser                             | Transcripts                                                          | Needs a new run                                    |
| ---- | -------------------------------------- | -------------------------------------------------------------------- | -------------------------------------------------- |
| C2-F | Silero + Parakeet TDT int8, as VA-P1   | each VAD segment's final transcript, stored                          | no                                                 |
| C4-F | Silero + large-v3 on the hub, as VA-P1 | each VAD segment's final transcript, stored                          | no                                                 |
| C2-R | the same as C2                         | the final transcript plus the partial transcripts within the segment | yes, on a CPU executor                             |
| C4-R | the same as C4                         | the final transcript plus the partial transcripts within the segment | yes, on the GPU executor that serves the STT model |

C4 stays the baseline: it is reported and not judged viable (preregistration.md).

**Stored rows that arm F rescores:**

- C2: `results/va-p1-2026-11-29-run-c1-c2-c3.json`, candidate `c2`;
- C4: `results/va-p1-2026-11-30-run-c4.json`, candidate `c4`.

In both, every item of every condition has one VAD segment: 1,269 segments (981 clean, 96 per
SNR). The rescoring reads each segment's `text`; the hit time stays the segment's end, and the
latency is its stored `compute_s`.

**Segments that arm R runs again:** all 1,269, for both C2 and C4, because a partial hit can add a
false accept on S or a false alarm on U as well as a recall. Each segment's final transcript is
made again in the same run, so a run's rows all come from one corpus and one host.

## Partial transcripts (arm R), fixed here

- Inside an open VAD segment, the recogniser transcribes the audio from the segment's start to
  0.8 s, then to 1.3 s, 1.8 s, … every 0.5 s while the segment is open. When the segment closes,
  its final transcript is made as in VA-P1. With the stored segment lengths that is 5,905 partial
  transcripts over 11,731 s of prefix audio, besides the 1,269 finals.
- **One worker, as on an endpoint:** a transcription starts when its audio is available and the
  previous one has finished. A hit's time is the moment the transcription that matched
  finishes. Compute times are measured, not estimated.
- **One hit per segment:** the first transcription of a segment that matches, partial or final, is
  the segment's hit. Later matches in the same segment are not counted again.
- C4-R sends each partial as its own request to the hub's STT, as VAD-forward mode would. That is
  about 7,200 requests, sequential, under the lock on the GPU executor; VA-P1's 1,269 took 11 min.

## Text matches, fixed here

Before matching, the transcript is lowercased and NFC-normalised. Latin letters are
transliterated to Cyrillic (a→а, e→е, n→н, p→п, s→с, i→и, o→о, b→б), and diacritics are dropped
first (ó→o). A transcript matches when any of these finds a hit:

| Id  | Match                                                                                           | Accepts, of the misses seen                 |
| --- | ----------------------------------------------------------------------------------------------- | ------------------------------------------- |
| M0  | `панси`, VA-P1's stem, with no transliteration: the control                                     | none                                        |
| M1  | `[пб][аъ]нси`                                                                                   | бансионът, пънсион, pansión                 |
| M3  | M1, or a word of four or more letters whose first seven are within edit distance 2 of `пансион` | also Сенсион, пенсион, but also пенсионер   |
| M2  | `[пб][аъе]нси`, the example in va-p1-2026-11-30.md § Next                                       | also пенсион, but also пенсия and пенсионер |

M2 and M3 may fail S, which holds "пенсия" and "пенсионер". M2 is measured because § Next names
it, and M3 because it is the only variant that accepts Parakeet's "Сенсион".

## Measures

VA-P1's, unchanged (preregistration.md § Measures): recall on P ∪ I ∪ W within ±1.0 s of the word
by the stored forced alignment (`results/va-p1-2026-11-30-align.json`), clean and per SNR; false
accepts on S; false alarms per hour on U; latency from the word's end to the hit, p10, median and
p90; rates with 95 % Wilson intervals. Every figure is computed by `check_p1_results.py`, extended
to apply a match to stored segment texts and to read arm R's partial rows.

**Cost (C2-R only):** CPU seconds per audio second over all of U, with peak memory, one thread, as
in preregistration.md § Method notes. Partials need about three times VA-P1's decoding, so C2's
6.4 % of one core may approach the 25 % threshold. It is measured on the CPU executor that runs
arm R, for both C2-F's configuration and C2-R's, so the ratio carries over to the m4 figure. If
the campaign's manager can route a measurement on m4, that figure is the one judged; otherwise the
verdict on cost is marked "measured on a stand-in".

## Threshold rule, fixed before any scoring

- Each of the 16 configurations (C2 and C4, F and R, M0 to M3) is checked against
  preregistration.md § Proposed thresholds, unchanged: recall clean ≥ 0.90, recall at 5 dB ≥ 0.80,
  false accepts on S ≤ 2 of 20, false alarms on U ≤ 2 per hour, latency p90 ≤ 1.5 s, CPU on the
  target ≤ 25 % of one core. C4's rows are reported, not judged.
- Every configuration is reported, viable or not.
- **If more than one C2 configuration is viable, the one named is** the strictest match (in the
  order M1, M3, M2), then arm F before arm R, since it costs less.
- **If none is viable,** the configurations are ranked by clean recall among those with S ≤ 2 and
  U ≤ 2 per hour, as a guide for the next step and not as a pass.
- **Controls:** C2-F and C4-F with M0 must reproduce `va-p1-2026-11-30-scores.json` exactly (C2
  clean recall 0.671, C4 0.711). If they do not, the scorer is wrong, and nothing else is reported
  until it is fixed. The scorer's extension is written test-first: a planted segment text
  "бансионът" must score as a miss under M0 and as a hit under M1, and a planted "пенсия" a miss
  under M1 and M3 and a hit under M2.

## Order and hosts

1. Arm F (C2-F, C4-F): rescoring only, no audio, on any host.
2. C2-R: one run on a CPU executor, under a memory cap, after the corpus check.
3. C4-R: one run against the hub's STT under the GPU executor's lock, routed by the campaign's
   manager.

Which hosts these are is in the operator's dotfiles. The results go to `results/va-p1a-<date>.md`
with their run and score files.

## What is not done

The thresholds, the corpus, the alignment and the ±1.0 s window do not change. No other
recogniser is run (C1, C3 and C5 are not re-run). No microphone is opened, nothing is played, and
no device in the home is touched. No endpoint code changes. The approved verifier (VA-P2) is not
re-scored here.
