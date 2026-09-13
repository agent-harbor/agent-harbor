---
title: Voice Local Backends Milestones
status: Draft
last_updated: 2026-05-18
---

<!-- cspell:words ASR TTS VAD WER CER RTF PipeWire piper Kokoro whisper onnx Parakeet Nemotron sherpa hotplug -->

# Voice Local Backends Milestones

## Current State

The current local voice implementation is an initial input-only path:

- `crates/ah-voice` records audio through CPAL and encodes/decodes WAV.
- `TranscriptionProvider` exists but only returns a plain `String`.
- `WhisperLocalProvider` exists behind the `local-whisper` feature.
- Domain correction exists and has focused unit tests.
- `ah task --voice-input` and `--voice-prompt-file` can call the Whisper path
  when the binary is built with `local-whisper`.
- TTS is stubbed.
- Neural VAD, streaming ASR, a provider registry, benchmark reports, and spoken
  command fixtures are not implemented.

## Effort Estimate

The local backend stack is medium-to-large work because it touches library
architecture, dependencies, model management, CLI/REST integration, tests, and
resource budgets.

Estimated implementation effort:

- **Local MVP**: 3-5 engineer-weeks.
  Covers backend contracts, fixture backends, hardened Whisper ASR, Piper/system
  TTS, clean synthetic TTS-to-ASR integration tests, and a basic benchmark
  report.
- **Production-ready local stack**: 6-10 engineer-weeks.
  Adds neural VAD, streaming ASR, stronger model management, Tier-1 budget
  validation, REST/CLI/UI integration, and provisioned model-backed CI lanes.
- **Ongoing maintenance**: provider/model updates, benchmark corpus expansion,
  and platform-specific audio validation.

The work should be milestone-driven. Each milestone must land with automated
tests that exercise behavior through public library/CLI/REST boundaries, not
only private helpers.

## Milestone L1 - Backend Contracts And Registry

**Goal:** Introduce stable local backend abstractions without changing user
behavior.

Scope:

- Add `AsrBackend`, `StreamingAsrBackend`, `TtsBackend`, `VadBackend`, and
  `VoicePipeline` contracts.
- Replace the plain-string transcription result with structured transcript data:
  text, segments, language, confidence where available, timing, and backend id.
- Add backend capability structs and config parsing.
- Add deterministic `fixture-asr`, `fixture-tts`, and `fixture-vad` backends.
- Keep `TranscriptionProvider` compatibility temporarily where existing code
  still depends on it.

Required tests:

- Contract tests shared by all fixture backends.
- Config parsing tests for valid, missing, and unsupported backend ids.
- Regression test proving existing `ah task --voice-prompt-file` behavior still
  works through the compatibility path.
- No ignored tests and no environment-dependent microphone requirement.

## Milestone L2 - Synthetic Audio Fixtures And Metrics

**Goal:** Stop relying only on sine-wave fixtures for voice processing evidence
without blocking development on a hand-recorded speech corpus.

Scope:

- Add deterministic clean synthetic voice fixture generation through local or
  fixture TTS.
- Generate test WAVs for:
  - `Harbor, please ...` leader stripping.
  - project terms such as AgentHarborFS, ACP, MCP, Slint, ZFS, and WebUI.
  - feedback responses and manager task kickoff prompts.
- Add WER, CER, domain-term recovery, and latency metric helpers.
- Add JSON evidence output for fixture runs.
- Track a future real-spoken corpus as a production-hardening goal, not as a
  blocker for the local MVP.

Required tests:

- Synthetic fixture generation test: phrase manifest -> deterministic WAV
  artifacts with stable hashes when using `fixture-tts`.
- Fixture integrity test: duration, sample rate, channels, and hash manifest.
- TTS-to-ASR integration test using clean generated audio where the configured
  ASR backend is available, with fixture-backed CI coverage by default.
- Metric tests with known transcript/reference pairs.
- Domain correction integration test showing raw ASR-like text improves on
  project terms.
- Leader phrase tests covering accept, reject, punctuation, and whitespace.

## Milestone L3 - Hardened Whisper Local ASR

**Goal:** Make the current Whisper backend a registry-backed local ASR provider.

Scope:

- Wrap `WhisperLocalProvider` as an `AsrBackend`.
- Support model selection, cache location, language, prompt/context hints, and
  deterministic errors for missing models.
- Add segment/timing extraction when available from `whisper-rs`.
- Pin model metadata in a manifest with checksum and source URL.
- Keep tiny/base models as developer-friendly defaults; larger models remain
  opt-in.

Required tests:

- Unit tests for model manifest, cache path, missing model errors, and option
  parsing.
- Integration test using generated clean voice audio and either configured
  fixture models in default CI or the provisioned real-model lane in
  `just test-voice-local-models`; no ignored tests or environment-variable skip
  gates.
- CLI test for `ah voice transcribe --backend whisper-local --file ...`.
- `ah task --voice-prompt-file` integration test using mock task manager and
  verifying the transcribed prompt is the launched task content.

## Milestone L4 - Local TTS Baseline

**Goal:** Replace TTS stubs with usable local synthesis.

Scope:

- Add `ah voice synthesize` and `ah voice voices`.
- Implement `system-tts` where a platform command/backend is available.
- Implement `piper` as the deterministic local baseline, gated by runtime
  availability and model config.
- Add content adaptation for code blocks, long URLs, tables, and noisy logs.
- Persist synthesized audio artifacts for benchmarks and debugging.

Required tests:

- Fixture TTS contract tests.
- `ah voice voices` test that reports configured voices without requiring audio
  hardware.
- `ah voice synthesize --backend fixture-tts` produces valid WAV.
- Piper/system tests run only when the backend is configured, but the contract
  test must not be ignored; it should report unavailable as a structured skip in
  benchmark output, not as a passing unit test.
- Content adaptation golden tests.

## Milestone L5 - VAD And End-Of-Utterance

**Goal:** Replace threshold-only always-on segmentation with a reusable VAD
backend.

Scope:

- Add `VadBackend` and streaming chunk APIs.
- Keep deterministic threshold VAD as a simple backend.
- Add a neural VAD candidate, preferably ONNX-backed, behind an optional feature.
- Implement end-of-utterance decisions with pre-roll, post-roll, max duration,
  and silence timeout.
- Use the same VAD in REST, hold-to-talk diagnostics, always-on mode, and
  benchmarks.

Required tests:

- Chunked streaming VAD tests with speech/silence fixture sequences.
- False-start and long-silence regression tests.
- Always-on REST test that closes exactly one spoken segment and transcribes that
  segment, not the trailing silence.
- Max-duration and oversized-segment tests.
- No microphone-dependent CI path.

## Milestone L6 - Streaming ASR Candidate

**Goal:** Add one real streaming local ASR backend for interactive manager calls.

Scope:

- Integrate one candidate runtime behind optional feature/config:
  `sherpa-onnx`, Nemotron streaming, Parakeet, or another locally runnable model
  selected after a dependency/license check.
- Emit partial and final transcript events.
- Support cancellation, backpressure, and bounded buffers.
- Provide clear unavailable errors when model/runtime files are absent.

Required tests:

- Fixture streaming ASR backend contract tests.
- Backpressure and cancellation tests.
- Partial/final transcript ordering tests.
- Provisioned model-backed integration lane with explicit artifact logs and
  metrics.

## Milestone L7 - End-To-End Local Voice Pipeline

**Goal:** Run a complete local voice turn through capture/file input, ASR,
correction, intent routing, TTS, and task launch.

Scope:

- Add `VoicePipeline` composition over ASR, VAD, correction, TTS, and artifact
  storage.
- Make `ah task --voice-prompt-file` use the registry-backed pipeline.
- Add manager audio-call draft support using local ASR/TTS and mock manager
  responses first.
- Preserve Tier-1's rule: resident idle state must not load ASR/TTS models.

Required tests:

- CLI e2e: generated/spoken WAV -> leader stripping -> mock task launch.
- REST e2e: upload WAV -> transcript/correction metadata -> artifact ids.
- Manager-call e2e: two spoken user turns and two assistant TTS turns produce a
  confirmed `TaskDraft`.
- Failure e2e: missing model, silent input, rejected leader, and TTS unavailable.

## Milestone L8 - Benchmark Harness

**Goal:** Let us compare local backends in practice with repeatable reports.

Scope:

- Implement `ah voice bench`.
- Run suites over ASR, TTS, VAD, and full pipeline backends.
- Emit JSON and Markdown reports.
- Include RSS, CPU, thread, FD, latency, WER/CER, domain recovery, TTS RTF, and
  availability.
- Make reports stable enough to commit as artifacts in review runs.

Required tests:

- Benchmark parser/config tests.
- Fixture backend benchmark golden JSON test.
- Markdown summary snapshot test.
- Failure-report test proving unavailable models are reported as unavailable, not
  silently passed.

## Milestone L9 - Resource Budget And Tier-1 Integration

**Goal:** Prove local backends do not regress resident daemon budgets.

Scope:

- Keep model loading out of Tier-1 baseline hidden state.
- Measure hold-to-talk idle, active capture, always-on, ASR loaded, TTS loaded,
  and full local manager call.
- Add explicit budget docs and diagnostics.
- Wire Slint/WebUI backend selection to health/availability data without loading
  heavy models until requested.

Required tests:

- Diagnostic measurement target that records RSS/CPU/thread/FD deltas.
- Unit test proving backend health checks do not instantiate model-heavy
  providers.
- Tier-1 regression test for hold-to-talk path handoff to `ah task`.
- UI view-model tests for backend availability, selected backend, and degraded
  state.

## Milestone L10 - Production Hardening

**Goal:** Make the local stack reliable enough for daily use.

Scope:

- Add a small hand-curated real-spoken command corpus under
  `tests/fixtures/voice/real/` to cover microphone noise, accents, pauses,
  clipping, room echo, and awkward project-term pronunciation. This corpus is
  intentionally not a blocker for the local MVP.
- Device selection and hotplug behavior.
- Better model download UX and checksum validation.
- Structured logs with audio artifact hashes, not raw private transcript spam.
- Privacy controls for saved audio and transcript retention.
- Platform-specific validation for Linux first, then macOS and Windows.

Required tests:

- Privacy config tests for audio/transcript retention.
- Real-spoken corpus integrity and benchmark reporting tests.
- Model checksum and corrupt-cache tests.
- Device-unavailable/no-permission tests through fake capture backends.
- Platform diagnostic tests where real devices are available.

## Definition Of Done

Local backend support is complete when:

- At least one local ASR backend, one local TTS backend, one VAD backend, and the
  fixture backends pass the shared contract suites.
- `ah task --voice-prompt-file` and the manager audio call use the registry-backed
  pipeline.
- Tests include clean synthetic voice command fixtures, not only tones/silence.
- Real-spoken fixtures are tracked as production hardening and do not block the
  local MVP.
- Benchmarks produce JSON and Markdown evidence for every configured backend.
- The default Tier-1 resident daemon still stays within the existing memory
  budget when voice is idle.
- All slow/model-backed tests are available through explicit provisioning test
  targets, while the default CI path still has meaningful fixture-backed
  integration coverage.
