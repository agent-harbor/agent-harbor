# Bulgarian TTS bake-off (VUC-B1): results of the measured runs

<!-- cspell:ignore fishaudio GPTQ bakeoff BgTTS Daria dimitar supertonic omnivoice Zonos Higgs prereg autotuning Marlin -->

Five candidates were measured from 1 to 3 December 2026. The operator's blind listening test is
not done yet, so the MOS columns, the ranking by MOS and his choice are still open. There is no
pass/fail bar: the operator chooses, and the selection rule below is only a recommendation.

**Basis:**

- **Pre-registration:** `preregistration.md` at `aec6cd7875`, approved by ZK on 2026-12-01. Every
  measured run records it, both as its pre-registration commit and as its head.
- **Figures:** they come from the export `2026-12-03-bg-tts-bakeoff.json` and its rendering
  `2026-12-03-bg-tts-bakeoff.md`, next to this file. `check_bakeoff_results.py` recomputes every
  figure from the raw records and prints `valid`.
- **Changes to the export:** the export is the one made on 2026-12-03, with two changes.
  - The file list of the copy to the listening device is withheld until the listening test is
    done, because its hashes would tell which candidate made each blind clip. Its stage, count
    (83 files) and verification stay.
  - The lock-owner lines no longer name the session that held the lock. No figure uses either.

## What was measured

Each candidate read the 100 texts, and no synthesis failed. The GPU candidates ran on the speech
GPU executor's second card. Supertonic and BgTTS ran in their own containers on the same host's
CPUs, and Piper through the call demo's Bulgarian TTS service.

| Model                            | Where                    | Measured     | Host load (1 min) during the run |
| -------------------------------- | ------------------------ | ------------ | -------------------------------- |
| Supertonic 3                     | CPU, 4 threads           | 12-01 14:02Z | median 58, max 69                |
| BgTTS-38M-V2 (baseline)          | CPU                      | 12-01 14:12Z | median 44, max 49                |
| Piper `bg_BG-dimitar` (baseline) | CPU, call demo's service | 12-01 15:25Z | median 71, max 75                |
| Higgs TTS 3 4B                   | GPU, 13 GB cap           | 12-02 23:33Z | median 44, max 50                |
| OmniVoice-BG                     | GPU, 8 GB cap            | 12-02 23:43Z | median 20, max 22                |

OmniVoice also read the 20 stress texts with the key's stress marks, so it made 120 syntheses.
That set is secondary and is never pooled.

**Not measured:**

- **ZONOS3-Mini:** not measured. It does not fit the shared 24 GB card beside the service that
  lives on it.
  - It needs about 15 GB at load, and about 16 GB of host RAM while loading.
  - In the development windows on 2026-12-01 it reached 22.76 GB while loading its second
    decoder head, and the 22 GB watchdog stopped it.
  - A run with no safe margin was not allowed. A run on a card with 16 GB or more free stays
    possible, in a quiet window.
- **Drama 3 (int4):** not measured. There were 3 development clips only, through the operator's
  own server, and those are never exported.
  - Development real-time factor was 9.0-12.6, 24-38 s per short sentence, at host load 130-200.
  - The measured run's first warm-up request was still unanswered after about 1.5 h, so the run
    was stopped and wrote no raw record. The server then went down.
  - A later window is possible if the operator wants one; the pre-registration covers it
    unchanged.

## Intelligibility and speed

Round trip: the speech service's Whisper large-v3, language `bg`, with the glossary prompt.
Intervals are 95 % bootstrap over texts (10,000 draws).

| Model        | CER, 80 non-stress texts | WER, all | Glossary-term recall (`mixed`) | First audio, median  | RTF, median (p10-p90) | Peak GPU memory (card total) |
| ------------ | ------------------------ | -------- | ------------------------------ | -------------------- | --------------------- | ---------------------------- |
| Supertonic   | **0.056** (0.031-0.083)  | 0.098    | 0.53                           | 4.9 s (whole clip)   | 1.34 (0.76-2.22)      | CPU                          |
| OmniVoice-BG | 0.064 (0.037-0.092)      | 0.110    | 0.53                           | 1.1 s (whole clip)   | 0.42 (0.25-0.76)      | 10,033 MiB                   |
| BgTTS        | 0.075 (0.051-0.102)      | 0.165    | 0.67                           | 3.3 s (whole clip)   | 1.13 (0.57-3.58)      | CPU                          |
| Higgs        | 0.076 (0.048-0.106)      | 0.118    | 0.57                           | **0.41 s, streamed** | **0.34** (0.28-0.46)  | 20,651 MiB                   |
| Piper        | 0.112 (0.076-0.148)      | 0.200    | 0.29                           | 1.2 s (whole clip)   | 0.41 (0.31-0.63)      | CPU                          |

**Paired against BgTTS (CER, non-stress texts):**

- Only Piper is worse with an interval that excludes 0: +0.036 (0.001-0.073).
- The intervals of Supertonic (−0.019), OmniVoice (−0.011) and Higgs (+0.001) include 0.

**The `mixed` set carries most of the error for every candidate.** Its CER is 0.14-0.27, against
0.07 or less on the Bulgarian-only sets. The English glossary terms come back from STT in Cyrillic
as often as not: 9 terms for BgTTS, up to 27 for Piper. So term recall measures the STT as much as
the voice.

**Stress** is not scored by STT, since both readings of each pair are spelled alike. With stress
marks, OmniVoice reaches CER 0.017 on the stress texts, against 0.021 without them.

## Selection (the pre-registered rule; MOS pending)

**Eligible:** CER on the non-stress texts no worse than BgTTS's + 0.02, and median RTF under 1.

| Model        | Eligible | Why not           | Licence group                                                 |
| ------------ | -------- | ----------------- | ------------------------------------------------------------- |
| Higgs        | yes      | —                 | research / non-commercial                                     |
| OmniVoice-BG | yes      | —                 | non-commercial (CC-BY-NC base)                                |
| Supertonic   | no       | RTF 1.34          | product (OpenRAIL-M)                                          |
| BgTTS        | no       | RTF 1.13          | demo / research (the export's group; the model is Apache-2.0) |
| Piper        | no       | CER 0.112 > 0.095 | product (MIT, CC0 voice data, GPL engine)                     |

- **The ranking of the eligible candidates by mean MOS** waits for the operator's ratings.
- **No candidate in the product group is eligible.** Supertonic misses only on speed.

**A caveat on the RTF cut, for the operator's reading:**

- Supertonic and BgTTS ran on the CPU while the host was at load 44-69. Supertonic's development
  calls at 4 threads gave an RTF of about 0.6-1.
- So their "not eligible" reflects a busy shared host as much as the model.
- A CPU re-run in a quiet window would settle it, but only if the operator asks: the
  pre-registration fixes the measured run as it is.

## Licence notes, corrected from the model cards

Three notes of the pre-registration's candidate table are wrong or incomplete. A Proposed amendment
corrects them; until it is approved, this report names them.

1. **The Drama 3 int4 build** (`fishaudio/drama-3-int4`) is not Fish Audio's own quantization.
   Its card calls it unofficial and credits AK: round-to-nearest, stored in GPTQ format.
2. **Drama 3's licence** (Fish Audio Community License) also forbids three things:
   - a hosted TTS or voice-cloning service without a separate licence;
   - cloning a real person's voice without consent;
   - removing watermarks.

   It also forbids using outputs to train any other speech or foundation model, not only TTS
   models. The shared Daria reference is a synthetic voice, so no real voice was cloned.

3. **Piper's MIT** is the licence of the piper-voices repository. The voice's own card names only
   its CC0 training data. The engine is GPL-3.0.

## The listening test (pending)

- **What is ready:** 60 blind clips, 12 for each measured candidate, and the rating sheet are on
  the operator's listening device. The copy was verified (83 files, with an optional page of
  OmniVoice's 20 stress-marked clips).
- **Waiting:** his MOS, stress and feeling ratings, and his two picks.
- **After he rates:** `bench.py ratings` reads them, the export is made again with the ratings and
  the key, and the labelled clips and the key follow.

## Amendments to the pre-registration

- **`5abc9884e3`** (2026-12-03, ZK), § Listening: the sheet has 12 clips for each measured
  candidate, 60 in this round, because ZONOS and Drama have no measured runs. Before it, the text
  covered only Drama missing (72 clips). It changes no figure. The measured runs, made before it,
  name `aec6cd7875`.
- **The licence corrections above:** Proposed 2026-12-28, not yet approved.

## Incidents and deviations

- **Higgs, 12-01 20:54Z:** the 16 GB host-RAM guard stopped the container 4 min after loading,
  before any text, because other builds on the host took the memory.
- **Higgs, 12-02 14:26Z:** "not ready" after the bench's 50 min wait. Torch.compile autotuning
  was still running at load 42-60.
- **The local driver's readiness check had a bug.** It compared `true\n200` with `true200`, so it
  never saw the server ready. The bug was fixed at 12-02 23:31Z, and the measured run then went on
  against the same container under the same lock. The driver is a local script: neither the bench
  nor any pre-registered file changed.
- **Image check:** before OmniVoice's run, the image's server, serving and pin files were compared
  with `aec6cd7875`. They match, except `pins.json`'s ZONOS entry, which gained its second head
  later. OmniVoice's entry is identical.
- **The export's validity check** used to compare the pre-registered files in the current work
  tree. So an approved amendment, or any later change to a shared file, refused the export. The
  draft export was therefore made from a checkout of `aec6cd7875` itself. Since 2026-12-28 the
  export and the checker compare those files at the head each run recorded. That repairs the check
  and changes no rule.

## Still open

- The operator's ratings, then the MOS columns, the ranking and his two picks.
- The labelled clips and the key, after he rates.
- The licence amendment's approval.
- ZONOS on a card with room for it, and Drama in a later window, only if the operator asks.
- His choice of backend, recorded in his dotfiles. A winner that is not one of the backends
  Voice-Backend-System.md names needs a spec amendment, for his approval.
