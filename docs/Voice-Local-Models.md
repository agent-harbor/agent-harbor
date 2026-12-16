# Local Voice Models

<!-- cspell:words ggml ggerganov rhasspy Lessac lessac zipformer Zipformer Nemotron nemotron Parakeet parakeet Kokoro kokoro Kitten kitten nemo -->

Agent Harbor keeps local ASR/TTS model binaries out of git and provisions them
into `resources/voice-models`.

## Provisioning

Download and validate the default local backend model cache:

```sh
just voice-models
```

Optional larger comparison profiles are available when evaluating competing
local engines:

```sh
scripts/provision-voice-local-models.py --profile nvidia-asr
scripts/provision-voice-local-models.py --profile competing-tts
```

Run the mandatory real local TTS-to-ASR regression lane:

```sh
just test-voice-local-models
```

That target downloads the `real-loop` profile, then runs the `ah-voice` tests
that synthesize speech through Piper and transcribe the generated audio through
the local Whisper backend. The tests do not use environment variables to enable
or skip the lane. If the cache is incomplete, they fail with the provisioning
command that fixes it.

## Cache Layout

- `resources/voice-models/whisper/ggml-tiny.bin`
- `resources/voice-models/whisper/ggml-base.bin`
- `resources/voice-models/piper/voices/en_US-lessac-medium.onnx`
- `resources/voice-models/piper/voices/en_US-lessac-medium.onnx.json`
- `resources/voice-models/sherpa/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17/`
- `resources/voice-models/sherpa/nvidia/sherpa-onnx-nemotron-speech-streaming-en-0.6b-80ms-int8-2026-04-25/`
- `resources/voice-models/sherpa/nvidia/sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-streaming-240ms/`
- `resources/voice-models/sherpa/nvidia/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8/`
- `resources/voice-models/sherpa/tts/kokoro-int8-multi-lang-v1_1/`
- `resources/voice-models/sherpa/tts/kitten-nano-en-v0_8-int8/`

The checked-in runtime config is `configs/voice/local-models.toml`.

## Kokoro Voices

A Kokoro model selects its voice by speaker ID, and each Kokoro release
numbers its speakers differently. A voice name or `speaker_id` therefore
names a speaker only within the release of the configured `model`:

| Release | Model directories                                       | Speakers | English voices (speaker ID)                                | Default voice  |
| ------- | ------------------------------------------------------- | -------- | ---------------------------------------------------------- | -------------- |
| v1.1    | `kokoro-multi-lang-v1_1`, `kokoro-int8-multi-lang-v1_1` | 103      | `af_maple` (0), `af_sol` (1), `bf_vale` (2)                | `af_maple` (0) |
| v1.0    | `kokoro-multi-lang-v1_0`, `kokoro-int8-multi-lang-v1_0` | 54       | 0-27 (`af_*`, `am_*`, `bf_*`, `bm_*`), e.g. `af_heart` (3) | `af_heart` (3) |

The shipped profile uses the v1.1 int8 model with `af_maple` (speaker 0).
v1.1 has no `af_heart`: its speaker 3 is the Chinese voice `zf_001`. The
names come from each model's own `speaker_names` ONNX metadata; the full
tables are in `crates/ah-voice/src/kokoro_speakers.rs` and on the sherpa-onnx
[v1.1](https://k2-fsa.github.io/sherpa/onnx/tts/all/Chinese-English/kokoro-multi-lang-v1_1.html)
and
[v1.0](https://k2-fsa.github.io/sherpa/onnx/tts/pretrained_models/kokoro.html#map-between-speaker-id-and-speaker-name)
pages.

To change the voice, set `voice` and `speaker_id` to the same speaker of the
model's release, or set only `voice` and let the backend look up its speaker
ID. A model directory with another name resolves voice names against the
v1.0 table. When the shipped model moves to a new release, add that release's
table to `kokoro_speakers.rs` first. The test
`cargo test -p ah-voice --test kokoro_speaker_map` fails while the shipped
config names a model that no table claims, or a voice and speaker ID that
disagree with its table.

## Samples and Playback

Synthesize and play a sentence with the default fixture backend:

```sh
ah voice say "Agent Harbor voice playback is ready."
```

For local models, pass the same backend/runtime/model/voice options as
`ah voice synthesize`. Use `--no-play` for automation, or
`--player-command` to select an explicit local audio player command.

Generate one WAV sample per configured TTS backend:

```sh
just voice-samples
```

The target reads `configs/voice/local-models.toml`, writes WAV files under
`.ah/voice-samples`, and records a JSON report that marks unavailable backends
as skipped instead of failing the whole run.

## Sources

- Whisper GGML models are pinned from `ggerganov/whisper.cpp` on Hugging Face.
- Piper Lessac medium is pinned from `rhasspy/piper-voices`; Hugging Face lists
  `en_US-lessac-medium.onnx` and its JSON sidecar under the Lessac medium voice.
- Sherpa ONNX streaming uses the English Zipformer 20M archive from the
  `k2-fsa/sherpa-onnx` ASR model releases; the archive contains encoder,
  decoder, joiner, tokens, and sample WAV files.
- NVIDIA ASR comparison profiles use Sherpa ONNX exports from the same
  `k2-fsa/sherpa-onnx` ASR model release: Nemotron Speech streaming, Parakeet
  unified streaming, and Parakeet TDT offline transducer.
- Higher-quality local TTS comparison profiles use Sherpa ONNX Kokoro and
  Kitten exports from the `k2-fsa/sherpa-onnx` TTS model release.
- On Nix-managed Linux, the Piper executable comes from `pkgs.piper-tts` in the
  dev shell. The provisioner can also cache the upstream generic Linux runtime
  with `just voice-models --profile generic-linux-runtime`, but that binary is
  not used by the Nix test lane because generic dynamically linked Linux
  archives do not run directly on NixOS.
