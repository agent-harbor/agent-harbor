# Wake name and voice ID

Results on choosing a Manager name (which names work as wake words, the
developer's own voice, "Harbor" and "PA") are in
[name-selection.md](name-selection.md); `./rank-names.sh Name1,Name2,…` ranks
new candidates the same way.
This harness measures the two "is it for me?" stages of always-on voice mode
(specs/Slint-Tier1-Launcher-PRD.md, "Always-On Leader Keyword"). You address
the agent by a configurable name with nothing in front of it ("Harbor, run the
tests", "Jarvis, what's the weather"), and only your own voice gets acted on.

```
mic ─▶ stage 1: keyword spotter, always on, tuned for high recall
         │ hit
         ▼
       stage 2, run only on that one utterance:
         a. onset rule: the name opens the utterance (keyword time − VAD speech onset ≤ 0.5 s)
         b. optional ASR confirmation: the transcript's first word is the name (fuzzy)
         c. speaker verification against your enrolled voice profile
```

Everything runs locally with sherpa-onnx (Rust, `src/`), plus openWakeWord
(Python) as a reference dedicated wake-word model. Models, the venv,
recordings and raw results go under `~/.cache/agent-harbor/voice-poc/`.

## 1. Record yourself

```bash
cd PoC/voice-mode/wake-and-voice-id
./record.sh                       # about 41 prompts, about 10 minutes
```

The first run sets up a uv Python 3.11 venv from Nix. macOS then asks whether
your terminal app may use the microphone; allow it. If you said no, every take
reports "digital silence". Fix it in System Settings › Privacy & Security ›
Microphone and restart the terminal.

For each prompt: press **Enter**, read the prompt aloud, and stop talking.
Recording ends by itself after about 1.3 s of silence (2 s for the long
passages), or you can press Enter. Then press **Enter** to keep the take,
**r** to retake it, **l** to listen to it, **s** to skip, or **q** to quit.
Quitting is safe because the session resumes where it stopped: rerun with
`--session <name>`. A "..." in a prompt means pause briefly. The style hints
(quickly, quietly, from arm's length) matter, because they make up the hard
half of the positives.

| section   | count | what                                                                                                                                        |
| --------- | ----- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| positive  | 11    | the name first, in varied styles: normal, pause after the name, fast, slow, quiet, from arm's length, casual, very short                    |
| near_miss | 11    | "Harper, …", "Hardware is …", "Harvard …", "Arbor Day …", "Barber shop …", plus "the harbor"/"harbour" mid-sentence and after a filler word |
| neutral   | 11    | ordinary desk talk, including "Run the tests and tell me what broke" with no name                                                           |
| enroll    | 3     | about 10 s passages that build your voice profile                                                                                           |
| reference | 5     | "Hey Jarvis, …" and "Jarvis, …", for the openWakeWord comparison                                                                            |

Files: `~/.cache/agent-harbor/voice-poc/recordings/<session>/user-<kind>-NN.wav`
(16 kHz mono) plus `manifest.jsonl`, which holds one JSON line per take with
`file, speaker, kind, name, style, text`. Other options:

```bash
./record.sh --name Jarvis                  # prompts for a different name (near-misses are generic for unknown names)
./record.sh --session S --speaker guest --sections impostor
                                           # a second person in the same session: 11 short prompts, impostor trials
./record.sh --list-devices; ./record.sh --device 1
./record.sh --fake-voice Samantha --auto --out /tmp/x
                                           # no microphone: `say -o` files streamed through the same capture code
```

To get impostor trials you can also play one of your own takes, or someone
else's voice, through the speakers while recording as `--speaker replay`.
Speaker verification is not expected to reject a replay of _your_ voice. That
case needs liveness detection, which is out of scope here.

## 2. Evaluate

```bash
./evaluate.sh ~/.cache/agent-harbor/voice-poc/recordings/<session>   # writes report-<session>.md here
./evaluate.sh <dir> --quick          # 3 thresholds instead of the 7×2 sweep
./evaluate.sh <dir> --lead 0.6       # onset-rule tolerance
./evaluate.sh --synthetic            # regenerate the synthetic set and evaluate it
```

On first use the script downloads the models (about 550 MB) into
`~/.cache/agent-harbor/voice-poc/wake-and-voice-id/models/`. It builds the
`wakeid` evaluator with the repository's Rust toolchain (this directory's
`.envrc` layers the repository's shell under `./flake.nix`), runs
it, and then runs `report.py`. When you evaluate your own set, the synthetic
voices (`recordings/synthetic`) are added automatically as speaker-ID
impostors; pass `--no-synthetic` to leave them out. A set with about 40 files
takes a few minutes. The full synthetic set (328 files, 8 voices) takes about
13 minutes, most of it the keyword-spotter sweep.

What gets measured:

- **Keyword spotters**:
  - `gigaspeech-3.3M`: BPE tokens; any spelling works through the unigram
    tokenizer in `src/tok.rs`.
  - `zh-en-3M-2025-12-20`: the newer model in the kws-models release, using
    ARPAbet phones from its CMUdict lexicon. A name missing from the lexicon
    cannot be spotted without adding a pronunciation.
  - Each is swept over threshold (0.05 to 0.40) × boost score (1, 2) and run
    on every file in 100 ms chunks, the way it would stream from the mic.
  - The `zh-en` model also has a chunk-8 variant, which is lower latency.
- **Onset rule**: Silero VAD finds the speech segments. A hit counts only if
  its first keyword token falls within `--lead` seconds of the start of its
  segment, so "Harbor" after a pause still counts.
- **ASR confirmation**: whisper tiny.en (sherpa-onnx, int8) transcribes the
  first 1.5 s of the segment. The first word must be within a Levenshtein
  ratio of 0.8 of the name. The report also sweeps that ratio.
- **openWakeWord** `hey_jarvis` v0.1, ONNX: max score per file at thresholds
  0.3/0.5/0.7.
- **Speaker verification**: every `*.onnx` in `models/speaker/`. For each
  target, the profile is the mean of its L2-normalized enrollment embeddings,
  and a trial is the cosine similarity against every non-enrollment utterance.
  Results are reported as EER, plus the threshold at EER and the threshold at
  1% FAR together with the FRR it costs. All targets share one threshold.
  "Wake utterances" means only the positive prompts, which is what stage 2
  actually sees.
- **CPU** is single-threaded inference, measured on a 30-file sample with
  nothing else running. Sizes are the ONNX files on disk.

## How to read the report

- **positives hit / FA (false accepts)**: the share of utterances where the
  stage fires. For positives that should be about 100%; for everything else it
  should be about 0%.
- **raw → rule → +ASR**: the same spotter config after each stage-2 filter.
  Stage 1 can afford false hits if stage 2 removes them. It cannot afford
  misses, because nothing later recovers them.
- **near-miss FA after the rule**: the false accepts that remain because the
  name, or a word that rhymes with it, _opens_ the utterance. Speaker
  verification does not help here when it is you saying "Harper, …".
- **EER** (equal error rate) is the threshold at which you are rejected as
  often as an impostor is accepted. For a personal assistant, the **thr @ FAR
  1%** column is the more useful one: it is the threshold that lets 1% of
  impostor utterances through, and the FRR beside it is how often you would
  have to repeat yourself.
- **hit reported after name onset**: the delay from the start of the name to
  when the spotter fires, which is roughly the name's length plus about 0.3 s.

## Current results: synthetic set

There are 8 macOS `say` voices: Samantha, Daniel, Karen, Moira, Rishi, Tessa,
Eddy (US) and Flo (UK). Each has 11 positives, 11 near-misses, 11 neutral
utterances, 3 enrollment passages and 5 Jarvis references. Background noise is
added at −60 dBFS, or −50/−45 dBFS for two of the voices. The full tables are
in [report-synthetic.md](report-synthetic.md).

**Wake name "Harbor"** (88 positives, 240 negatives, of which 88 are near-misses), best config per model:

| model            | size   | config (boost/thr) | positives: raw → rule → +ASR | near-miss FA: raw → rule → +ASR | other negatives FA                      | CPU (1 thread)       |
| ---------------- | ------ | ------------------ | ---------------------------- | ------------------------------- | --------------------------------------- | -------------------- |
| gigaspeech-3.3M  | 6.0 MB | 1.0 / 0.15         | 97% → 97% → 62%              | 38% → 10% → 0%                  | 0% (neutral, other name, long passages) | 17 ms per s of audio |
| zh-en-3M chunk16 | 5.4 MB | 2.0 / 0.10         | 89% → 89% → 61%              | 35% → 9% → 0%                   | 0%                                      | 17 ms per s of audio |
| zh-en-3M chunk8  | 5.4 MB | 2.0 / 0.15         | 84% → 84% → 59%              | 35% → 11% → 0%                  | 0%                                      | 19 ms per s of audio |

- The onset rule removes every mid-sentence hit: "the harbor", "harbour" and
  "Honestly, harbor seals" go from 24/32 to 0/32. On positives, the gap
  between the keyword and the speech onset has a median of 0.13 s and a
  maximum of 0.32 s. On mid-sentence hits it is about 0.6 to 1.0 s.
- The false accepts that remain open the utterance: "Harper, …" (5/8),
  "Harvard …" (3/8) and "Barber shop …" (1/8).
- ASR confirmation removes all of those, but whisper tiny.en mishears the
  name on accented voices ("Haba", "Harder", "However"), so it also drops 38%
  of real positives. Tessa keeps only 1 of 11; Samantha keeps all of hers.
  Lowering the match ratio to 0.5 keeps 77% of positives and lets 8% of
  near-misses back through.
- The spotter fires about 0.7 s after the name starts.

**Wake name "Jarvis"** (16 positives of the form "Jarvis, …"): gigaspeech
hits 81%, and zh-en chunk16 (boost 2.0, threshold 0.15) hits 94%, with 0
false accepts in 288 negatives. **openWakeWord `hey_jarvis`** (3.7 MB,
26 ms per s of audio in Python) hits 24/24 "Hey Jarvis, …" at any threshold,
and "Jarvis, …" without the "hey" 13/16 at 0.3 or 9/16 at 0.5, also with 0
false accepts. It is a strong detector, but only for the phrase it was trained
on.

**Speaker verification** (8 targets, each against the 7 other voices as impostors; 304 target and 2128 impostor trials):

| model                             | size    | EER  | EER (wake utterances only) | thr @ EER | thr @ FAR 1% → FRR | target / impostor mean | ms per utterance (1 thread) |
| --------------------------------- | ------- | ---- | -------------------------- | --------- | ------------------ | ---------------------- | --------------------------- |
| NeMo TitaNet-small                | 40.3 MB | 0.7% | 0.9%                       | 0.64      | 0.63 → 1%          | 0.86 / 0.25            | **36**                      |
| 3D-Speaker CAM++ zh/en advanced   | 28.3 MB | 0.7% | 0.9%                       | 0.68      | 0.68 → 1%          | 0.86 / 0.35            | 49                          |
| 3D-Speaker ERes2Net (en VoxCeleb) | 26.5 MB | 0.7% | 0.8%                       | 0.60      | 0.59 → 0%          | 0.83 / 0.23            | 136                         |
| 3D-Speaker ERes2NetV2 (zh-cn)     | 71.4 MB | 1.9% | 3.1%                       | 0.73      | 0.74 → 3%          | 0.88 / 0.48            | 334                         |
| WeSpeaker ResNet34 (en VoxCeleb)  | 26.5 MB | 3.9% | 4.9%                       | 0.81      | 0.84 → 10%         | 0.91 / 0.62            | 182                         |

- The closest impostor pair is Karen and Samantha, the same voice family
  with Australian and US accents. Under TitaNet they score about 0.60 mean and
  0.71 at most against each other.
- WeSpeaker ResNet34, which the earlier prototype used, compresses everything
  into 0.6 to 0.9. That is why the prototype saw "0.90 vs 0.81–0.84".
- The two English VoxCeleb CAM++ exports, `wespeaker_en_voxceleb_CAM++` and
  `3dspeaker_speech_campplus_sv_en_voxceleb_16k`, are excluded. Under
  sherpa-onnx 1.13.2 and 1.13.8 they give different speakers 0.85 to 0.98 even
  on sherpa's own reference clips (fangjun, leijun, liudehua). The zh-cn and
  zh/en CAM++ exports separate those same clips correctly. The broken files
  sit in `models/speaker-broken/`, and the reference clips are in
  `models/sv-test-wavs/`.

**Caveats.**

- TTS voices are far more consistent than a person on different days, at
  different distances, with a cold, or with a fan running. Real EERs will be
  higher, and real thresholds will need to be lower.
- The impostors are TTS voices, not people.
- The near-miss prompts are tailored to "Harbor".
- Trial counts are small: one near-miss prompt is 8 trials.
- Recording your own set is what makes these numbers meaningful.

## Recommendations (pending your own recordings)

1. **Stage 1:** use `gigaspeech-3.3M` at boost 1.0 and threshold about
   0.15, then retune on your recordings. It is 6 MB and costs about 1.7% of
   one core. It takes any name through BPE, and on the synthetic set it had
   the best recall for "Harbor".
   - The `zh-en` phone model did better on "Jarvis" but worse on "Harbor".
     It also needs a lexicon or G2P entry for every custom name.
   - If recall on your own voice is short, running both spotters and taking
     the union is cheap.
   - Keep the trailing-silence behavior in mind: a hit arrives about 0.7 s
     after the name starts.
2. **Stage 2a, onset rule: adopt it.** Use 0.5 s from the VAD onset; 0.3 s
   also works on this data. It is free and removes every mid-sentence false
   accept.
3. **Stage 2b, ASR confirmation: not as a hard gate with whisper tiny.en.**
   It costs 150 ms on one thread and 103 MB, and it removed the last 10% of
   near-misses at a 38% recall cost. Better options:
   - **(a)** Reuse the transcript the main STT produces for the command
     anyway, and drop the turn if its first word is clearly a different word.
     This costs nothing extra and does not block the wake.
   - **(b)** Accept the residual "Harper, …" class.
   - **(c)** Try a stronger ASR (whisper base.en, moonshine) only if (a) is
     not possible. Check the ASR row in your own report first; on Samantha,
     a US voice, the gate cost nothing.
4. **Stage 2c, speaker verification: switch from WeSpeaker ResNet34 to NeMo
   TitaNet-small**. It is the most accurate here and the fastest at 36 ms per
   utterance, with 40 MB on disk. 3D-Speaker CAM++ zh/en advanced is the
   alternative: 28 MB, 49 ms, the same EER.
   - Enroll from about 30 s of speech.
   - Start the threshold near the 1%-FAR value from your own report, which
     was about 0.6 on the synthetic set.
   - Consider adapting the profile slowly with high-confidence accepted
     utterances.
   - It runs once per wake hit, so the cost is negligible.
5. **A dedicated wake-word model** (openWakeWord) is the reference for
   quality on a fixed phrase. It hit 100% of "Hey Jarvis" with no false
   accepts, but it **cannot do arbitrary names without training**. A custom
   name means one training run per name:
   - Synthesize thousands to tens of thousands of positive clips with Piper
     TTS across many voices.
   - Generate adversarial near-miss phrases.
   - Augment with room impulse responses and noise.
   - Train the small classifier head on openWakeWord's frozen embedding model
     against its precomputed negative features (about 2,000 h).
   - This takes roughly an hour on a GPU (the project ships a Colab
     notebook) and produces a model of about 1 MB.
   - Single-word, two-syllable names like "Harbor" are at the hard end; the
     project recommends 3 to 4 syllables.
   - It suits a fixed product name, not a name each user configures at
     runtime. The open-vocabulary KWS plus the onset rule covers that case.

## What the user needs to do

1. Run `cd ~/ah/dev/agent-harbor/PoC/voice-mode/wake-and-voice-id && ./record.sh`
   in a terminal, allow microphone access, and read the 41 prompts. That takes
   about 10 minutes in a quiet room at your normal desk distance. The session
   directory is printed at the start and the end.
2. Optional: ask someone else to run `./record.sh --session <same session> --speaker guest --sections impostor`.
3. Run `./evaluate.sh ~/.cache/agent-harbor/voice-poc/recordings/<session>`
   and read `report-<session>.md`.

## Files

| file                        | role                                                                                                                                                                                        |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `record.sh`, `record.py`    | guided recorder (PortAudio via sounddevice), silence auto-stop, retake, manifest; `--fake-voice` test mode                                                                                  |
| `make-synthetic.sh`         | builds `recordings/synthetic` from 8 `say` voices through the recorder's fake mode (files only)                                                                                             |
| `evaluate.sh`               | downloads models, builds and runs `wakeid`, then runs `report.py`                                                                                                                           |
| `src/main.rs`, `src/tok.rs` | `wakeid`: VAD, KWS sweep, whisper confirmation and speaker embeddings in sherpa-onnx 1.13 (Rust); the unigram (Viterbi) and lexicon tokenizers. `wakeid tok NAME` prints the keyword tokens |
| `report.py`                 | metrics, openWakeWord pass, `report-<set>.md`                                                                                                                                               |
| `report-synthetic.md`       | current synthetic-set report                                                                                                                                                                |
