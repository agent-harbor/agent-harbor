<!-- cspell:disable -->

# VA-P1b pre-registration: C6, a spotter trained on more than one voice

Plan: VA-P1 of
[2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).
Spec: [Voice-Apps.md](../../../specs/Voice-Apps.md) → The Trigger Pipeline, The rolling buffer.
It is the second follow-up that [results/va-p1-2026-11-30.md](results/va-p1-2026-11-30.md) § Next
names. VA-P1's corpus, measures and thresholds stay as [preregistration.md](preregistration.md)
fixes them (thresholds approved as a ranking 2026-11-29 by ZK). C5's recipe
([c5-training.md](c5-training.md)) is the base, and every difference from it is listed here. This
file is committed before any clip is generated.

**Status:** approved by the principles council (question of 2026-12-24). Nothing below runs before that
approval.

**Amended 2026-12-24, before approval and before any run:** the pinned voice configurations showed
that `uk_UA-ukrainian_tts`'s third speaker is the validation voice tetiana, and that this model
reads letters and has no `ъ`. Its speaker 2 is left out, and a clip needing any missing symbol is
dropped (§ Voices). The counts follow.

**Amended again 2026-12-24, before approval and before any run:** § Training states C6's full
training environment and commands, which C5's run directory records. It says how the last step's
exit status is judged. § CPU cost uses C5's recorded times in place of guesses.

## Question

C5, openWakeWord trained on one synthetic voice (Piper `bg_BG-dimitar`), scored 0.96 on its own
held-out clips and 0 of 76 on the corpus's voice (Daria). Does a model trained on several voices
carry over to a voice it has not heard, with the word inside a sentence, well enough to meet the
approved thresholds?

## Voices, licence-checked 2026-12-24

Piper has one Bulgarian voice, dimitar. The others are Russian and Ukrainian Piper voices speaking
Bulgarian. For the espeak voices the text is phonemised by espeak-ng's `bg` voice, and the phonemes
go to each voice's model. `uk_UA-ukrainian_tts` reads letters instead of phonemes, so it is given
the Bulgarian text itself. The licences are those in each voice's `MODEL_CARD` in
[rhasspy/piper-voices](https://huggingface.co/rhasspy/piper-voices). Every file is pinned to one
revision of that repository by its sha256, in [c6/voices.json](c6/voices.json).

| Voice                        | Speaker used         | Licence    | Role       |
| ---------------------------- | -------------------- | ---------- | ---------- |
| `bg_BG-dimitar-medium`       | its one              | CC0        | training   |
| `ru_RU-denis-medium`         | its one              | CC0        | training   |
| `ru_RU-natasha-medium`       | its one              | CC BY 4.0  | training   |
| `uk_UA-lada-medium`          | its one              | Apache-2.0 | training   |
| `uk_UA-ukrainian_tts-medium` | lada (0), mykyta (1) | CC0        | training   |
| `ru_RU-dmitri-medium`        | its one              | CC0        | validation |
| `uk_UA-tetiana-high`         | its one              | Apache-2.0 | validation |

That makes six training speakers, from five people: lada is in two models, which are counted
apart. **`uk_UA-ukrainian_tts` speaker 2 is tetiana, the validation voice, so it is never used**:
training on it would leak the validation speaker into training.

**Not used:** `ru_RU-irina-medium` (its licence is unknown) and `ru_RU-ruslan-medium` (CC BY-NC-SA,
non-commercial). Daria, the corpus's voice, is never used for training or validation, so the test
voice stays unseen. natasha's CC BY 4.0 attribution is recorded with the model.

**Recorded speakers** (people, not TTS) are a later step, on the operator's word. They are not part
of this run.

### Phonemes and the intelligibility gate

- A Bulgarian phoneme (or, for `uk_UA-ukrainian_tts`, a letter) missing from a voice's map is
  never mapped to another one. A clip that needs one anywhere is dropped, and each voice's count of
  dropped clips is reported. `uk_UA-ukrainian_tts` has no `ъ`, so its clips of "пансионът", and
  every clip whose text holds `ъ`, are dropped.
- **Gate, before any training:** each candidate voice and speaker renders 40 clips of the word
  alone (its four inflections, at the random settings below). Parakeet (C2's recogniser)
  transcribes each clip, and the speaker is kept when VA-P1a's match M1 (`[пб][аъ]нси`, after
  transliteration) accepts at least 20 of the 40. A speaker that fails is dropped from its role
  and reported. If both validation speakers fail, the run stops here and is reported.

## Training data

- **Positives:** 1,000 clips per training speaker (6,000 for six speakers). Each is one of the four
  inflections ("пансион", "пансиона", "пансионът", "пансиони") at the end of a carrier phrase of
  0.5 to 3 s, because openWakeWord scores a 1.28 s window that ends at the word. C5's carriers were
  short phrases; these are longer, because the corpus puts the word after a stretch of speech.
- **Near-miss negatives:** 600 clips per training speaker (3,600), with C5's rule: no word of the
  corpus's S set and no word with the stem "пенси", "пасианс" or "павилион", checked at start-up
  against the manifest. The S set stays a test the model was not tuned on.
- **Continuation negatives:** 300 clips per training speaker of carrier speech with no trigger, so
  that speech around the word is not itself learnt as the trigger.
- **The texts** are new and written for this run. They share no sentence with the corpus or with
  C5's clips, and the generator checks that against both at start-up.
- **Random settings,** per clip: `length_scale` 0.75–1.3, `noise_scale` 0.4–0.9, `noise_w`
  0.5–1.0, seed 20261224.
- **Published negatives and augmentation:** as C5 (openWakeWord's ACAV100M features, its room
  impulse responses, background noise and gain). The corpus's babble is never used.

## Training

openWakeWord 0.6.0's `train.py`, with the defaults that `c5/prepare_training.py` writes into its
config: the small DNN head on the frozen melspectrogram and embedding models, 50,000 steps, layer
size 32, negative weight 1,500. The only changes from C5's config are the model's name, the voices,
the clip counts and the carriers above (`c6/prepare_training.py`).

**The training environment** is C5's, as its run recorded it (its setup script, kept with the run
outside the repository): Python 3.11 with `openwakeword==0.6.0`, `torch==2.4.1+cpu`,
`torchaudio==2.4.1+cpu`, `onnx==1.14.0`, `numpy<2`, `scipy<1.15`, `pyarrow<17`, `datasets<3`,
`setuptools<81`, `speechbrain<1`, `audiomentations<1`, `torch-audiomentations<1`, `acoustics<1`,
`torchinfo<2`, `torchmetrics<1`, `pyyaml`, `mutagen`, `pronouncing` and `soundfile`. The resolved
versions are recorded with the run. Clips are generated in a separate environment with
`piper-tts==1.9.2` (`c6/voices.json`).

**The commands,** in order, each in its own step (the same three that C5's run recorded):

```text
python -I -c "import openwakeword.utils as u; u.download_models()"
python -I -m openwakeword.train --training_config <work>/c6.yml --augment_clips
python -I -m openwakeword.train --training_config <work>/c6.yml --train_model
```

**The last step exits 1 after it writes the model.** `train.py` writes `pansion_c6.onnx`, then tries
a TFLite conversion that needs `onnx_tf`, which the environment does not hold. C5's training ended
the same way, and its `.onnx` is the model that was scored. So the step counts as done when
`pansion_c6.onnx` exists and the only error in its log is that `onnx_tf` import in
`convert_onnx_to_tflite`. Any other error fails the step. The exit status and the model's sha256 are
recorded either way. No TFLite model is made or used.

## The validation set and the threshold, fixed before the corpus

- **Validation positives:** 100 sentences per validation speaker (200), each with the word inside
  it. Each is rendered in two pieces, the sentence up to the word and the rest, and the pieces are
  joined with a gap of 50 to 150 ms. The word's end is then known exactly, and recall is scored
  with VA-P1's ±1.0 s window.
- **Validation negatives:** openWakeWord's validation features (10.7 h), as C5, plus 100 near-miss
  sentences per validation speaker under the rule above.
- **The operating threshold** is the lowest score at which false alarms on the validation features
  stay at or below **1.0 per hour**. C5 used 0.5 per hour and heard nothing; 1.0 is half the
  approved 2 per hour on U, a margin for speech the features do not cover. Validation recall and
  near-miss accepts at that threshold are reported, and C5's 0.5 per hour figure is reported
  beside them, but neither moves the threshold.
- The threshold is written to a file and committed before the model is streamed over any corpus
  item.

## Running it on the corpus

C5's detection, unchanged (c5-training.md § Running it on the corpus): 80 ms frames, a hit when a
frame reaches the threshold, a second hit within 1.0 s dropped, the hit at the frame's end. Rows in
`p1_bench.py`'s format with candidate `c6`, scored by `check_p1_results.py` with VA-P1's measures
and thresholds, against the current corpus (`9b074e46…`). The first command of the run is
`fixture.py --check`, which refuses on any hash mismatch.

## Threshold rule

C6 is viable when it meets every threshold in preregistration.md § Proposed thresholds, unchanged.
Its cost is measured as C5's was meant to be: CPU seconds per audio second over all of U, one
thread, on the CPU executor; on the small board only on the operator's word.

## CPU cost and limits

All of it runs on a CPU executor, under a memory cap of 16 GB and four threads.

| Step                     | Size                                     | Estimate              |
| ------------------------ | ---------------------------------------- | --------------------- |
| The gate                 | 320 word clips, 320 Parakeet transcripts | minutes               |
| Clip generation          | about 12,000 clips, about 7 h of audio   | under 1 h of CPU time |
| Augmentation             | about 12,000 clips                       | under 10 min          |
| 50,000 training steps    | as C5, a fixed number of steps           | under 1 h             |
| Threshold and the corpus | 10.7 h of features, then 981 items       | minutes               |

C5's run, on a CPU executor, recorded its wall times in its logs (not in the repository): 2 min 43 s
for augmenting 8,000 clips, then 38 min for the 50,000 steps. Its clip generation recorded no time.
The estimates above scale from those figures. This run records the wall and CPU time of every step
in the repository, and stops at 12 h of wall time.

## What is reported

The model file and its SHA-256, the voices and speakers used and dropped (the gate's counts, the
dropped clips), the clip counts, the threshold and its table, validation recall, the openWakeWord,
Piper and espeak-ng versions, the per-item rows and the cost. The results go to
`results/va-p1b-<date>.md`. The model is ours to keep, with natasha's attribution.

## What is not done

The thresholds, the corpus and the window do not change. No recorded voice, no microphone and no
playback; no device in the home is touched. No endpoint code changes. Daria is never trained on.
