# Bulgarian TTS bake-off: pre-registration

<!-- cspell:disable -->

Status: approved 2026-12-01 by ZK (relayed by voice-mgr), with Drama 3 included as a quantized
candidate and the audio copied to the listening device. The harness and its tests are written
next, and the commit that adds them with this file is the pre-registration commit. Every export records that commit's SHA, and the checker refuses an
export whose pre-registered files changed after it.

Governing text: the operator's request of 2026-11-30, relayed by voice-mgr
(`voice-mgr-to-vuc-2026-11-30-bg-tts-bakeoff.md`): run the newer Bulgarian TTS models against
BgTTS, after checking each model's claims. His 2026-11-26 Bulgarian test
(`../bulgarian/preregistration.md`) found BgTTS and the Bulgarian voice the weakest part of the
cascade.

**No pass/fail threshold.** The report gives every figure with a 95 % interval, plus the
selection rule's result (§ Selection), and the operator chooses. The winner becomes a configured
TTS choice: the spec names no model, and his choice goes in his dotfiles.

## Candidates

Each model was checked against its own card or repository on 2026-11-30. Where the third-party
research's claims differed, the card's wording is used here.

| Id           | Model (revision)                                                                                                                                                                                                                                                                                                                                        | Bulgarian, per its own card                                                                                        | Licence of the weights                                                                          | Product use                                                                                                              | Where it runs                         |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ | ------------------------------------- |
| `zonos`      | `Zyphra/ZONOS3-Mini` @ `2921b8821772`                                                                                                                                                                                                                                                                                                                   | `bg` among 43 languages; no Bulgarian metric                                                                       | Apache-2.0 (the GitHub README says MIT for the code)                                            | yes                                                                                                                      | one 24 GB GPU (about 9 GB of weights) |
| `omni-bg`    | `preslaff/omnivoice-bg` @ `363776bde771`, on `k2-fsa/OmniVoice` @ `3fc979d1cd72`                                                                                                                                                                                                                                                                        | Bulgarian fine-tune on audiobooks; stress has to be marked (vowel + U+0301), the model doesn't infer it; no metric | card says Apache-2.0, but its base model's weights are **CC-BY-NC**, so treat as non-commercial | no                                                                                                                       | one GPU (0.6B)                        |
| `higgs`      | `bosonai/higgs-tts-3-4b` @ `239f63fb7b02`                                                                                                                                                                                                                                                                                                               | `bg` in the "WER/CER under 5" tier; no Bulgarian figure                                                            | Boson Higgs TTS 3 Research and Non-Commercial License                                           | no                                                                                                                       | one GPU (9.3 GB bf16)                 |
| `supertonic` | `Supertone/supertonic-3` @ `3cadd1ee6394`                                                                                                                                                                                                                                                                                                               | `bg` among 31 languages; no metric                                                                                 | OpenRAIL-M (commercial use allowed, with use restrictions)                                      | yes                                                                                                                      | CPU (ONNX, 99M)                       |
| `bgtts`      | `beleata74/BgTTS-38M-V2` @ `3f6ca06b`, the call demo's pin (byte-identical to the 2026-11-26 test's `didodo11` copy @ `37027a82`), run by that test's `../bulgarian/tts.py` BgTTS class, which clones the Daria reference                                                                                                                               | Bulgarian only                                                                                                     | Apache-2.0                                                                                      | demo only (training data undocumented, D1.8)                                                                             | CPU                                   |
| `piper`      | Piper `bg_BG-dimitar` medium, the D1.8 pin                                                                                                                                                                                                                                                                                                              | Bulgarian                                                                                                          | voice CC0 data, MIT; engine GPL-3.0                                                             | yes (own process)                                                                                                        | CPU                                   |
| `drama`      | Fish Audio Drama 3, `fishaudio/drama-3-int4` @ `a6f588691a13` (Fish Audio's own int4 GPTQ-Marlin quantization of `fishaudio/drama-3`), served by the operator's own SGLang-Omni setup (`sglang-omni` @ `24b313c5f96a`; at the run, `drama3-2x3090-tp1.yaml`: the TTS engine alone on one card, CUDA graphs off, preprocessing and vocoder on the other) | "83 languages" without a list; `bg` only in the original card's metadata tags                                      | Fish Audio Community License                                                                    | restricted: commercial use only under US$500k annual revenue, with attribution, and outputs can't train other TTS models | see § Drama 3                         |

`bgtts` and `piper` are the two Bulgarian cascades the call demo already offers, so they are the
baselines. `piper` goes through the call demo's Bulgarian TTS service. `bgtts` doesn't, because
that service clones Piper's dimitar and takes no reference, so it runs the earlier test's class
with the shared Daria reference, as every cloning candidate does.

### Drama 3 (included 2026-12-01 by ZK; server changed the same day)

- **The original doesn't fit as published.** Its weights are about 41.5 GB: FP8 experts, which
  Ampere cards have no native support for, and bf16 for the rest.
- **This bake-off uses the operator's own Drama 3 server, not its own** (ZK, 2026-12-01,
  relayed by voice-mgr).
  - An agent of the operator's runs `fishaudio/drama-3-int4` on SGLang-Omni across both
    cards of the LLM GPU executor. At the run its config is `drama3-2x3090-tp1.yaml`: the TTS
    engine alone on one card (CUDA graphs off), preprocessing and vocoder on the other. The
    config's sha256 goes in the export.
  - The bake-off runs no fit stage and starts, stops or changes nothing for it.
  - Its setup is read-only for this bake-off.
- **The window:**
  - voice-mgr arranges it with that agent, once the server is up (`127.0.0.1:8091` on that
    executor).
  - The texts go through its `/v1/audio/speech` endpoint, one request at a time. The port
    listens only on the executor's loopback.
  - **Where the client runs (amended 2026-12-01).** It runs on the build workstation, through
    an ssh tunnel to that loopback port, because a measured run needs the git checkout that
    holds the pre-registration commit. The tunnel's own round trip (`/health`, 10 times) is
    measured and reported beside the timings. It is milliseconds against syntheses of seconds.
  - **The lock is the Drama agent's, not the bake-off's.** That executor's gpu lock is held by
    the operator's Drama agent while its server is up, and the bake-off, as a client, never
    takes it.
  - **Before rendering**, I ask voice-mgr, who checks with the operator that the agent isn't
    mid-render.
  - **What the client refuses:** it runs only with that go (the path to voice-mgr's go file),
    and only if the lock's owner, printed by a command since the lock lives on the build
    workstation, is still the Drama agent. The owner and the go file are recorded in the
    export.
  - `drama` is the last candidate run.
- **Request settings:**
  - `response_format: wav`;
  - `temperature` 1.0 and `top_p` 0.9 (the operator's client's defaults);
  - no seed, because the endpoint takes none.
  - The server returns the whole WAV, so time to first audio is the whole synthesis, marked
    "not streaming".
- **Voice:** it clones the shared Daria reference (§ Voice), passed as `references`
  (`audio_path` and `text`). The reference WAV is copied into the bake-off's own directory on
  that executor.
- **Recorded in the export:** the server's `/health` reply, the int4 revision and the
  SGLang-Omni commit. Each weight file's sha256 is checked read-only against the cache it
  serves from; if they can't be read, the export says so.
- **Results are for the int4 quantization**, named in every figure, not for the original
  weights.
- **Bulgarian is unverified:** the cards list no languages. If its round trip on `mono` comes
  back above 0.5 CER, the model is reported as not speaking Bulgarian.

**Every model is fetched by revision**, and each weight file's sha256 is recorded in
`pins.json`, committed with the pre-registration before any measured call. A weight that
doesn't match refuses the run. Checkpoints load without unpickling code (`weights_only=True` or
safetensors). Each GPU model runs in its own container with only the inference stack its card
names, built from pinned requirements.

## Voice

**Models that clone a voice** (`zonos`, `omni-bg`, `higgs`, `bgtts`, `drama`) all clone the same
reference: macOS Daria saying `Добър ден. Това е кратък пример на моя глас за настройка на
модела.` (outside the corpus), with its transcript. This is the 2026-11-26 test's reference, so
no real person's voice is used.

**`supertonic` and `piper`** use their own Bulgarian preset voices:

- `supertonic`: its first preset voice;
- `piper`: dimitar.

**Known limitation:** a synthetic reference voice caps how natural the cloned voices can sound.
The listening session judges the result as heard.

## Corpus (100 texts per candidate)

| Set        | Texts                                                                               | Source                                                  |
| ---------- | ----------------------------------------------------------------------------------- | ------------------------------------------------------- |
| `mono`     | 30 Bulgarian sentences about workspace work                                         | B-mono, `../bulgarian/corpora/bg-fixture-manifest.json` |
| `everyday` | 6 everyday Bulgarian sentences                                                      | `../bulgarian/realvoice/sentences.tsv`, s01-s06         |
| `mixed`    | 24 sentences with English glossary terms (`Read-Back`, `Landing queue`, `merge`, …) | `sentences.tsv`, s07-s30, terms in `terms.json`         |
| `question` | 10 questions                                                                        | `corpus/questions-emotions.tsv`, new                    |
| `emotion`  | 10 lines, each with an intended feeling                                             | `corpus/questions-emotions.tsv`, new                    |
| `stress`   | 20 carrier sentences, 10 minimal pairs                                              | `../bulgarian/stress/stress-pairs.json`                 |

- **Text as written.** Every candidate gets the text as written: plain text, with no stress
  marks, style tags or emotion tokens, because that is what the chat model hands a TTS.
- **`omni-bg`'s secondary condition.** It also gets the 20 stress sentences with the key's
  stress marks. This shows what the model could do with an accent-placing step, which we don't
  have. It is reported separately and never pooled.
- **The new lines** (questions and emotions) were written by an agent, not a native speaker. The
  operator may strike or reword any of them before approval.

## Objective measures

**Round-trip intelligibility (headline):**

- Each WAV is resampled to 16 kHz mono with the 2026-11-26 test's `afconvert` arguments.
- It is then run through voice-stt with the adopted Bulgarian setting: Whisper large-v3,
  `language=bg`, the glossary prompt (`talker_prompts_bg.BG_STT_GLOSSARY`).
- **Measures:**
  - CER (headline) and WER, using the 2026-11-26 normaliser, pooled per set and over all 100;
  - on `mixed`, term recall and terms returned in Cyrillic, by `realvoice.term_outcomes`.
- **Failures:** a synthesis with no audio, or one that fails twice, scores as an empty
  transcript.
- **Caveat:** Whisper restores words a listener might miss, so this measures what a machine
  understands, not how natural the voice sounds.

**Stress:**

- STT can't tell stress apart, because both readings are spelled alike.
- So the stress check is the operator's rating of the stress clips (§ Listening). This uses the
  2026-11-26 rating sheet, and he may strike a pair that isn't a true minimal pair.
- No automatic stress score is reported.

**Speed:**

- **Time to first audio:**
  - Measured from sending the request to the first audio byte.
  - For streaming models (`zonos`, `higgs`, and `omni-bg` if its server streams), the request is
    made through the model's documented streaming server.
  - For the others it is the whole synthesis, marked "not streaming".
- **Real-time factor:** synthesis wall time divided by output duration.
- **Reporting:**
  - median, p10 and p90 of each;
  - one request at a time, after 3 unrecorded warm-ups;
  - the host's 1-minute load, and for GPU models the peak GPU memory from `nvidia-smi`, recorded
    at the start, every 25 syntheses and at the end.
- **Seeds:** where the stack takes a seed, it is 20261130 plus the synthesis index. Otherwise
  sampling is left to the stack and noted.
- **Other settings:** each model's card recommendation, written into `pins.json`.

**Intervals:**

- 95 % percentile bootstrap over texts, 10,000 draws, seed 20261130.
- Paired differences against `bgtts` (CER over the 80 non-stress texts, term recall over
  `mixed`) resample the same texts for both candidates.

## Where it runs

- **GPU models:**
  - one at a time, on one free 24 GB GPU of a GPU executor (`drama`: the operator's server, § Drama 3);
  - under the speech GPU executor's gpu lock, owner `bgtts`; the bench refuses to run without
    the lock and never takes it itself;
  - which GPU was used is recorded in the export;
  - **Memory (voice-mgr, 2026-12-01).** The card they share also serves the speech-to-text
    service and an embedding endpoint that peaks at about 16 GB, so the memory free at a glance
    isn't free.
    - Each GPU model runs under a per-process PyTorch memory cap (`BAKEOFF_GPU_MEM_CAP_GB`,
      `servers/memcap/sitecustomize.py`), set to what voice-mgr says the card can spare. A
      model that needs more fails in its own process.
    - The card's memory is recorded from `nvidia-smi` throughout, since the cap doesn't cover
      the CUDA context.
    - **A model that fails its cap isn't run uncapped.** That covers `higgs` (9.3 GB of bf16
      weights) and possibly `zonos`, whose files are 11 GB, 8 GB of them its decoder
      checkpoint. For such a model, I report its peak to voice-mgr, measured in a development
      call or taken from its loaded weights, and wait for a go (cleared with main-manager), or
      use a published quantization if one exists, labelled as such.
    - **Placement (voice-mgr, 2026-12-01):**
      - The GPU models run on the speech GPU executor's second GPU.
      - Before each GPU model, I send voice-mgr a "ready" note naming the model and its cap.
        main-manager then checks the GPU and the embedding endpoint at that moment and gives
        its OK.
      - The caps (main-manager's terms) are 8 GB each for `omni-bg` and `zonos`, and 13 GB for
        `higgs`. `higgs` runs only if that check finds the card at 8 GB used or less.
      - **The watchdog.** During every GPU run, `servers/watchdog.sh` reads the card's used
        memory every 2 s.
        - Above 22 GB (a large embedding batch), it stops the bake-off's container first, and
          only that container. It never touches the embedding endpoint or any other service.
        - A stopped run is recorded as stopped, not scored. It restarts from its first text in
          a later window that main-manager clears.
        - The card's peak, from the watchdog, goes in the export.
  - voice-mgr is warned before each window, so main-manager knows.
- **CPU models** run on the speech GPU executor's CPU, beside the call demo's Bulgarian TTS
  service, under the same lock.
- **Containers:**
  - approving this pre-registration approves starting and removing the bake-off containers,
    and only them;
  - nothing already running is stopped or redeployed;
  - each container is removed after its run.
- **Development calls** (a few syntheses per model, to check the harness) are never exported.
- **Audio:** WAVs are written to disk and never played by any automated step.

## Listening (the operator's session)

The sheet:

- **Clips:** 12 texts per measured candidate, so 84 clips when all seven run. A candidate without
  a measured run has no clips. In this round `zonos` and `drama` weren't measured, so the sheet
  has 60 clips. _Approved 2026-12-03 by ZK (via voice-mgr)._ The texts:
  - 2 each from `everyday`, `question`, `emotion` and `stress`;
  - 4 from `mixed`, the 2 with the most glossary terms and 2 drawn with seed 20261130.
- **Order:** labels hidden, in an order drawn with seed 20261130. The key is kept in a separate
  file that he opens only after rating.
- **Ratings:**
  - every clip is rated for naturalness, 1-5 (MOS);
  - the stress clips also get "stress right / wrong / can't tell";
  - the emotion clips also get "the intended feeling heard: yes / partly / no";
  - at the end, he picks the two voices he would use for Bulgarian calls.
- **Not rated:**
  - `omni-bg`'s stress-marked clips go on a separate, optional page;
  - the 10 stress pairs for the other candidates beyond these clips stay unrated, unless he
    asks for them.

The bench writes the sheet and the clips. Only the operator plays them, in a session he runs.

**Copy to the listening device** (2026-12-01 by ZK). The audio goes to the desk device's
`~/Documents/bg-tts-bakeoff-2026-12/`, over scp. Nothing is played or built there.

- **First upload, `listening/`:**
  - the blind clips, named `c01.wav` onward (to `c84.wav` with all seven candidates);
  - the rating sheet.
- **After he has rated, `by-model/<candidate>/<text id>.wav`:**
  - every synthesized WAV, labelled;
  - the key, `listening-key.json`.
- **Why two steps:** the labelled set would reveal the blind clips. He can ask for it earlier.
- **Integrity:** the export records each copied file's sha256, and the copy is verified against
  them.

## Selection (a recommendation, not a decision)

1. **Eligible:**
   - candidates whose pooled CER over the 80 non-stress texts is no worse than `bgtts`'s plus
     0.02;
   - and whose median real-time factor is under 1 where they would run.
2. **Ranking:** eligible candidates are ranked by his mean MOS. A tie goes to the lower CER.
3. **Licences:**
   - the ranking is reported once over all candidates and once over those the product could
     ship (`zonos`, `supertonic`, `piper`);
   - `omni-bg`, `higgs` and `bgtts` stay demo or research choices;
   - `drama` is shown as licence-restricted.

## Outputs

- **Results:** `results/2026-MM-DD-bg-tts-bakeoff.{json,md}`.
  - Raw records, figures with intervals, and loads.
  - Each model's card link and licence, and this file's commit.
- **Checker:** `check_bakeoff_results.py` recomputes the summary from the raw records.
- **Audio:** the WAVs are never committed. They are kept on the build workstation and copied
  to the listening device (§ Listening), with their sha256 in the export.
