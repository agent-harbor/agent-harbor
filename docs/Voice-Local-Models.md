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
