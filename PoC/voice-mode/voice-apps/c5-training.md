<!-- cspell:disable -->

# VA-P1 C5: the openWakeWord model's training recipe

C5 is pre-registered in [preregistration.md](preregistration.md) § Candidates (commit 05477795bb)
as "openWakeWord, a custom model trained only on Piper `bg_BG-dimitar` synthetic clips (never
Daria, so the test voice is unseen)". It is measured because C1 failed its thresholds
([results/va-p1-2026-11-29.md](results/va-p1-2026-11-29.md)).

This file fixes how the model is trained, and how it is run on the corpus, before any training
starts. It is committed before the first training step, and the run names this commit as well as
the pre-registration's. Nothing here changes preregistration.md, its corpus, its measures or its
thresholds.

## Training data

- **Positives: Piper `bg_BG-dimitar-medium` only.** The voice is from
  [rhasspy/piper-voices](https://huggingface.co/rhasspy/piper-voices); its model card names a CC0
  dataset and Piper 1.5 or later. About 5,000 clips are generated. Each clip is one of the four
  inflections ("пансион", "пансиона", "пансионът", "пансиони"), alone or at the end of a short
  carrier phrase, because openWakeWord scores a 1.28 s window that ends at the word. The carrier
  phrases are written for this file and share no sentence with the corpus. Speaking rate
  (`length_scale` 0.75–1.3), `noise_scale` (0.4–0.9) and `noise_w` (0.5–1.0) are drawn at random
  with seed 20261130.
- **Negatives:**
  - openWakeWord's published negative features: about 2,000 hours from ACAV100M
    (`openwakeword_features_ACAV100M_2000_hrs_16bit.npy`), and its validation set for false alarms
    per hour (`validation_set_features.npy`);
  - about 3,000 dimitar clips of near-miss words. **No word that appears in the corpus's S set, and
    no word with the stem "пенси", "пасианс" or "павилион", is used**, so the S set stays a test
    the model was not tuned on. Examples: "панорама", "панделка", "пенсне", "мисия", "позиция",
    "сезони", "бензин", "Сион".
- **Augmentation:** openWakeWord's own pipeline (room impulse responses from the MIT IR survey,
  background noise from its published sets, gain), as its `train.py` does by default. The corpus's
  babble noise is never used for training.

## Training

- openWakeWord's `train.py` (Apache-2.0, a pinned release), with its default small DNN head on its
  frozen melspectrogram and embedding models. Steps, layer size and the negative weight stay at
  the defaults of that release; the false-alarm target is 0.5 per hour on its validation set.
- **Where:** a CPU executor, run niced and under a memory cap. The host is in the operator's
  dotfiles (docs/home-voice-devices.md § The VA-P1 bench's hosts).

## Running it on the corpus

- **The operating threshold** is chosen on openWakeWord's validation set only: the lowest score at
  which false alarms stay at or below 0.5 per hour. It is fixed before the model sees any corpus
  item, and it is recorded in the run file.
- **Detection:** the audio is streamed in 80 ms frames, as openWakeWord expects. A hit is a frame
  whose score reaches the threshold, and a second hit within 1.0 s of the last one is dropped. The
  hit time is the end of that frame.
- **Rows:** `p1_bench.py`'s format, candidate "c5", scored by `check_p1_results.py` with the same
  measures and thresholds as C1–C4.
- **Cost:** as in preregistration.md § Method notes, over all of U.

## What is reported

The model file and its SHA-256, the generated clip counts, the threshold and how it was found, the
openWakeWord and Piper versions, and the per-item rows. The model is ours to keep.
