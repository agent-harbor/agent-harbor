---
title: Voice Local Backends Status
status: Complete
last_updated: 2026-05-18
---

<!-- cspell:words fontconfig AgentFS WebUI Slint ZFS BLAKE3 ASR TTS VAD ONNX WER CER ggml Piper piper espeak pico2wave Sherpa Zipformer bzip hotplug -->

# Voice Local Backends Status

Tracks implementation progress for
[Voice Local Backends Milestones](Voice-Local-Backends.milestones.md).

## Milestone Status

- [x] L1 - Backend Contracts And Registry
- [x] L2 - Synthetic Audio Fixtures And Metrics
- [x] L3 - Hardened Whisper Local ASR
- [x] L4 - Local TTS Baseline
- [x] L5 - VAD And End-Of-Utterance
- [x] L6 - Streaming ASR Candidate
- [x] L7 - End-To-End Local Voice Pipeline
- [x] L8 - Benchmark Harness
- [x] L9 - Resource Budget And Tier-1 Integration
- [x] L10 - Production Hardening

## L1 Completion Notes

Completed on 2026-05-18.

Implemented:

- Added stable L1 voice backend contracts:
  `AsrBackend`, `StreamingAsrBackend`, `TtsBackend`, `VadBackend`, and
  `VoicePipeline`.
- Added structured transcript data with text, segments, language, confidence,
  timing, and backend id.
- Kept `TranscriptionProvider` compatibility for existing plain-string callers
  and added structured compatibility output.
- Added capability structs and TOML config parsing/validation for fixture ASR,
  TTS, and VAD backends.
- Added deterministic `fixture-asr`, `fixture-tts`, and `fixture-vad`
  backends.
- Added a fixture-capable registry and minimal registry-backed voice pipeline.
- Preserved `ah task --voice-prompt-file` compatibility through the legacy
  `TranscriptionProvider` path without requiring Whisper, models, or a
  microphone in tests.
- Review adjustment: made the CLI compatibility regression log path unique per
  test run.

Changed files for L1 and supporting docs:

- `Cargo.lock`
- `crates/ah-voice/Cargo.toml`
- `crates/ah-voice/src/backend.rs`
- `crates/ah-voice/src/config.rs`
- `crates/ah-voice/src/fixtures.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/pipeline.rs`
- `crates/ah-voice/src/registry.rs`
- `crates/ah-voice/src/transcript.rs`
- `crates/ah-voice/src/transcription.rs`
- `crates/ah-voice/src/whisper_local.rs`
- `crates/ah-voice/tests/local_backend_l1.rs`
- `crates/ah-cli/src/task.rs`
- `specs/Public/Voice-Backend-System.md`
- `specs/Public/Voice-Channel.md`
- `specs/Public/Voice-Local-Backends.milestones.md`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice --package ah-cli`
- `just test-rust-package ah-voice`
  - Result: 36 tests passed, 0 skipped.
- `just test-rust-package ah-cli voice_prompt_file_uses_transcription_provider_compatibility_path`
  - Result: 1 targeted test passed. Nextest reported 1216 skipped because the
    command intentionally filtered to the L1 regression test; the test itself
    has no ignore or environment-dependent microphone requirement.
- `just test-rust`
  - Result: failed after running the full Rust suite. Nextest summary:
    12976 tests run, 12952 passed, 24 failed.
  - Failing/timed-out tests were outside the L1 voice backend scope and were
    concentrated in ACP/e2e matrix, REST/OpenAPI coverage, AgentFS provider
    matrix, TUI snapshot indicator, IDE e2e/retarget, and unified e2e harness
    areas:
    `ah-cli::complete_rest_m18_cli verify_cli_rest_parity`,
    `ah-fs-snapshots::provider_core_behavior_agentfs`,
    `ah-rest-api-contract::public_contract_tests test_generated_openapi_output_validates_current_contract_types`,
    `acp-client-runs-scenario::matrix_advanced matrix_file_edits`,
    `cargo-test-catalog::nextest_resource_config_tests detected_pty_test_sources_are_accounted_for_by_resource_group`,
    `ide-e2e-retarget-probe::{linux,macos_decision,windows}`,
    `unified-e2e::complete_rest_harness::{verify_complete_rest_coverage_matrix,verify_complete_rest_coverage_matrix_green}`,
    `ide-e2e-harness::scenarios_presence_change`,
    `ah-cli::acp_models_merge access_point_merges_models_with_prefixes`,
    `unified-e2e::full_e2e::{test_full_multi_phase_loop_driver,test_full_multi_phase_manager_harness}`,
    `ah-tui::snapshot_indicator_integration snapshot_indicator_gutter_line_correspondence`,
    plus timeouts in `ide-e2e-emacs`, `ide-e2e-harness::scenarios_saturation_matrix`,
    `ide-e2e-vim`, and four `ah-tui::snapshot_indicator_integration` tests.
- `just lint-rust`
  - Result: passed.
- `prek run`
  - Result: passed. The hook runner reported no files to check because it
    stashed unstaged working-tree changes before running unstaged-aware hooks.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/fixtures.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/pipeline.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/transcript.rs crates/ah-voice/src/transcription.rs crates/ah-voice/src/whisper_local.rs crates/ah-voice/tests/local_backend_l1.rs crates/ah-cli/src/task.rs specs/Public/Voice-Backend-System.md specs/Public/Voice-Channel.md specs/Public/Voice-Local-Backends.milestones.md specs/Public/Voice-Local-Backends.status.md`
  - Result: failed outside L1 logic. The `clippy` hook failed building
    `ah-tier1` because `fontconfig.pc` was not found by pkg-config in this
    hook environment. The SPDX hook also refused to finalize against unstaged
    edits. `git diff --check` passed afterward.

## L2 Completion Notes

Completed on 2026-05-18.

Implemented:

- Added a reusable synthetic voice fixture manifest and deterministic fixture
  generation API that writes clean fixture TTS WAV artifacts.
- Added the default L2 clean fixture phrase set covering `Harbor, please ...`
  leader stripping, project terms (`AgentFS`, `ACP`, `MCP`, `Slint`, `ZFS`,
  and `WebUI`), feedback responses, and manager task kickoff prompts.
- Added BLAKE3 hash manifests, WAV integrity metadata, aggregate evidence
  hashes, and stable pretty JSON evidence output for fixture generation runs.
- Added WER, CER, domain-term recovery, and latency metric helpers for future
  benchmark and CLI reuse.
- Added leader phrase stripping helpers covering default `Harbor, please ...`
  matching, rejection reasons, punctuation, and whitespace.
- Added fixture-backed clean TTS-to-ASR coverage that does not require a real
  microphone, real TTS model, real ASR model, downloads, network, or
  `local-whisper`.
- Tracked future real-spoken corpus expansion as production-hardening only; it
  is not an MVP blocker for the local backend path.

Changed files for L2:

- `Cargo.lock`
- `crates/ah-voice/Cargo.toml`
- `crates/ah-voice/src/leader.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/metrics.rs`
- `crates/ah-voice/src/synthetic.rs`
- `crates/ah-voice/tests/local_backend_l2.rs`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 44 tests passed, 0 skipped.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run`
  - Result: passed. The hook runner reported no files to check because it
    stashed unstaged working-tree changes before running unstaged-aware hooks.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/leader.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/metrics.rs crates/ah-voice/src/synthetic.rs crates/ah-voice/tests/local_backend_l2.rs specs/Public/Voice-Local-Backends.status.md`
  - Result: failed outside L2 logic. The `clippy` hook failed building
    `ah-tier1` because `fontconfig.pc` was not found by pkg-config in this
    hook environment. Other hooks continued; `cspell`, Markdown lint,
    Prettier, `cargo fmt`, and Taplo passed. The SPDX hook also refused to
    finalize against unstaged edits. `git diff --check` passed afterward.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed.

Independent review verification on 2026-05-18:

- `cargo fmt --package ah-voice --check`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 44 tests passed, 0 skipped.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/leader.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/metrics.rs crates/ah-voice/src/synthetic.rs crates/ah-voice/tests/local_backend_l2.rs specs/Public/Voice-Local-Backends.status.md`
  - Result: failed outside L2 logic. The `clippy` hook failed building
    `ah-tier1` because `fontconfig.pc` was not found by pkg-config in this
    hook environment. Other scoped hooks passed except the SPDX hook, which
    refused to finalize against unstaged L2 edits; the files already contain
    SPDX headers and no extra hook edits remained in the working tree.
- `prek run`
  - Result: passed but not meaningful for L2 validation because `prek` stashed
    all unstaged changes and then found no files to check.
- `just test-rust`
  - Result: failed outside L2 logic after running 12983 tests: 12967 passed,
    11 failed, 5 timed out, and 67 were reported skipped by nextest. The
    failing/time-out tests were outside `ah-voice`: REST parity/OpenAPI/coverage
    gates, AgentFS provider support, PTY resource catalog coverage, editor
    retarget documentation/e2e tests, and ACP model merge coverage.

## L3 Completion Notes

Completed on 2026-05-18.

Implemented:

- Made `whisper-local` a registry-backed ASR provider by implementing
  `AsrBackend` for `WhisperLocalProvider` while preserving the legacy
  `TranscriptionProvider` compatibility path.
- Added registry/config parsing for Whisper model selection, explicit cache
  directories, language, prompt, and context hints.
- Added deterministic missing-model errors that include the expected cache path,
  model filename, source URL, and pinned SHA-256 checksum.
- Added a pinned Whisper model manifest for `tiny`, `base`, and opt-in `small`;
  `tiny` and `base` are the developer-friendly defaults.
- Added real Whisper segment and timing extraction through `whisper-rs` when the
  `local-whisper` feature is enabled, including configured language/prompt
  propagation.
- Added `ah voice transcribe --backend whisper-local --file ...` with model,
  cache, language, and prompt options while keeping positional-file
  compatibility.
- Preserved `ah task --voice-prompt-file` compatibility and added mock task
  manager coverage proving the transcribed prompt becomes launched task content.
- Kept default coverage free of microphone, network, downloads, and real local
  model requirements; the real Whisper slow lane is explicit opt-in through
  `AH_VOICE_L3_REAL_WHISPER_MODEL`.

Changed files for L3:

- `Cargo.lock`
- `crates/ah-voice/Cargo.toml`
- `crates/ah-voice/src/config.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/model_manager.rs`
- `crates/ah-voice/src/registry.rs`
- `crates/ah-voice/src/whisper_local.rs`
- `crates/ah-voice/tests/local_backend_l3.rs`
- `crates/ah-cli/src/voice.rs`
- `crates/ah-cli/src/task.rs`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice --package ah-cli`
  - Result: passed.
- `cargo check -p ah-voice --features local-whisper`
  - Result: passed.
- `cargo check -p ah-voice`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 51 tests passed, 0 skipped.
- `scripts/run-test-suite.sh cargo nextest run -p ah-cli --profile single -E 'test(/parses_voice_transcribe_backend_and_file_flags|rejects_duplicate_transcribe_file_sources|voice_transcribe_whisper_local_file_reports_missing_model_deterministically|voice_prompt_file_uses_transcription_provider_compatibility_path|voice_prompt_file_transcript_is_launched_task_content_with_mock_manager/)'`
  - Result: 5 targeted tests passed. Nextest reported 1216 skipped because the
    command intentionally filtered to L3 CLI/task voice tests.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run`
  - Result: passed but not meaningful for L3 validation because `prek` stashed
    all unstaged changes and then found no files to check.
- `prek run --files specs/Public/Voice-Local-Backends.status.md crates/ah-voice/tests/local_backend_l3.rs`
  - Result: failed outside L3 logic. The `clippy` hook failed building
    `ah-tier1` because `fontconfig.pc` was not found by pkg-config in this
    hook environment. Other scoped hooks passed: Windows lock verification,
    large-file check, merge-conflict check, `cspell`, Markdown lint, Prettier,
    `cargo fmt`, SPDX headers, and Taplo.

Independent review verification on 2026-05-18:

- Inspected L3 diff and confirmed no ignored L3 tests and no default dependency
  on microphone, network, downloads, or real local Whisper models.
- Verified pinned Hugging Face LFS metadata for `ggml-tiny.bin`,
  `ggml-base.bin`, and `ggml-small.bin` against the manifest SHA-256 values and
  sizes.
- `cargo fmt --package ah-voice --package ah-cli --check`
  - Result: passed.
- `cargo check -p ah-voice --features local-whisper`
  - Result: passed.
- `cargo check -p ah-voice`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 51 tests passed, 0 skipped.
- `scripts/run-test-suite.sh cargo nextest run -p ah-cli --profile single -E 'test(/parses_voice_transcribe_backend_and_file_flags|rejects_duplicate_transcribe_file_sources|voice_transcribe_whisper_local_file_reports_missing_model_deterministically|voice_prompt_file_uses_transcription_provider_compatibility_path|voice_prompt_file_transcript_is_launched_task_content_with_mock_manager/)'`
  - Result: 5 targeted tests passed. Nextest reported 1216 skipped because the
    command intentionally filtered to L3 CLI/task voice tests.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files specs/Public/Voice-Local-Backends.status.md crates/ah-voice/tests/local_backend_l3.rs`
  - Result: failed outside L3 logic. The `clippy` hook failed building
    `ah-tier1` because `fontconfig.pc` was not found by pkg-config in this hook
    environment. Other scoped hooks passed.
- `prek run`
  - Result: passed but not meaningful for L3 validation because it stashed all
    unstaged changes and then found no files to check.
- `just test-rust`
  - Result: failed outside L3 logic after running 12994 tests: 12976 passed, 14
    failed, 4 timed out, 67 skipped, 3 slow, and 18 leaky. The failures and
    timeouts were outside `ah-voice` and the L3 CLI/task voice tests: REST/API
    parity and OpenAPI contract coverage, AgentFS provider availability, PTY
    resource catalog coverage, editor retarget documentation gates, unified
    REST coverage gates, Neovim/Emacs editor e2e scenarios, `ah-mux` wezterm
    GUI setup, and ACP model merge coverage.

## L4 Completion Notes

Completed on 2026-05-18.

Implemented:

- Added `ah voice synthesize` with fixture, `system-tts`, and `piper` backend
  selection, explicit `--output`, predictable `.ah/voice-artifacts` fallback
  paths, voice/sample-rate flags, and structured JSON output.
- Added `ah voice voices` with structured JSON voice reports and runtime
  availability metadata. Voice listing initializes only TTS backends, so it
  does not require microphones, audio hardware, ASR model files, downloads, or
  unrelated ASR backend initialization.
- Extended the TTS backend contract with default runtime availability and
  configured voice reporting.
- Implemented `system-tts` runtime detection for artifact-capable platform
  commands (`say`, `espeak-ng`, `espeak`, and `pico2wave`) with structured
  unavailable status when no supported command is present.
- Implemented `piper` as a deterministic local TTS backend when explicit
  runtime/model paths are configured, with structured unavailable reports when
  the binary or model is missing.
- Hardened command-backed TTS availability so configured runtime paths must be
  executable files, with regression coverage for non-executable `piper` and
  `system-tts` paths.
- Added reusable content adaptation for fenced code blocks, long URLs,
  markdown tables, and noisy log excerpts.
- Added synthesis artifact persistence with deterministic artifact names,
  BLAKE3 text hashes, WAV metadata, backend id, and voice metadata.
- Kept default CI coverage fixture-backed; no test requires real audio
  hardware, piper, system TTS, network, downloads, or model files.

Changed files for L4:

- `Cargo.lock`
- `crates/ah-voice/Cargo.toml`
- `crates/ah-voice/src/backend.rs`
- `crates/ah-voice/src/config.rs`
- `crates/ah-voice/src/content.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/registry.rs`
- `crates/ah-voice/src/tts.rs`
- `crates/ah-voice/tests/local_backend_l4.rs`
- `crates/ah-cli/src/voice.rs`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice --package ah-cli --check`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 62 tests passed, 0 skipped.
- `scripts/run-test-suite.sh cargo nextest run -p ah-cli --profile single -E 'test(/parses_voice_synthesize_fixture_flags|voice_voices_reports_configured_voices_without_audio_hardware|voice_synthesize_fixture_tts_produces_valid_wav/)'`
  - Result: 3 targeted tests passed. Nextest reported 1221 skipped because the
    command intentionally filtered to the L4 CLI voice tests.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-cli/src/voice.rs crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/content.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/tts.rs crates/ah-voice/tests/local_backend_l4.rs specs/Public/Voice-Local-Backends.status.md`
  - Result: failed in the repository clippy hook before reaching a voice
    diagnostic because `ah-tier1` could not locate `fontconfig` through
    pkg-config. The direct `just lint-rust` check passed in the same review.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed after adding the new L4 TTS command names to the document's
    cspell word list.
- `just test-rust`
  - Result: completed and reproduced unrelated repository-wide failures:
    12990 passed, 13 failed, 5 timed out, 67 skipped, 3 slow, and 15 leaky.
    The failures/timeouts are in REST parity/OpenAPI, AgentFS provider
    availability, PTY resource catalog, editor retarget docs/e2e, ACP model
    merge, and unified e2e recording/replay paths; no `ah-voice` or L4 voice
    CLI tests failed.

## L5 Completion Notes

Completed on 2026-05-18.

Implemented:

- Extended the existing L1 `VadBackend` contract with reusable streaming chunk
  APIs and segment decision metadata.
- Added deterministic `threshold-vad` with pre-roll, post-roll, silence
  timeout, false-start rejection, max-duration closure, and bounded segment
  evidence.
- Kept `fixture-vad` working by delegating it to the shared threshold VAD
  implementation.
- Added an optional `onnx-vad` neural candidate behind `neural-vad-onnx`
  feature/config support. Default builds parse it and return deterministic
  structured unavailable errors without loading ONNX, runtime files, network,
  downloads, microphone, or model artifacts.
- Wired REST transcription diagnostics and always-on segmentation through the
  same `ah-voice` threshold VAD implementation.
- Added `ah voice vad --file ...` as a hold-to-talk/file diagnostic seam using
  the same VAD backend.
- Kept benchmark-facing behavior in the reusable `ah-voice` streaming API; no
  dedicated benchmark harness exists before L8.

Changed files for L5:

- `Cargo.lock`
- `crates/ah-cli/src/voice.rs`
- `crates/ah-rest-server/src/handlers/voice.rs`
- `crates/ah-rest-server/src/state.rs`
- `crates/ah-rest-server/tests/voice.rs`
- `crates/ah-voice/Cargo.toml`
- `crates/ah-voice/src/backend.rs`
- `crates/ah-voice/src/config.rs`
- `crates/ah-voice/src/fixtures.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/registry.rs`
- `crates/ah-voice/src/vad.rs`
- `crates/ah-voice/tests/local_backend_l1.rs`
- `crates/ah-voice/tests/local_backend_l5.rs`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice --package ah-rest-server --package ah-cli`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 66 tests passed, 0 skipped.
- `just test-rust-package ah-rest-server voice`
  - Result: 5 targeted tests passed, including the always-on REST regression
    that closes exactly one spoken segment and transcribes that segment rather
    than trailing silence. Nextest reported 468 skipped because the command
    intentionally filtered to REST voice tests.
- `just test-rust-package ah-cli voice_vad_uses_threshold_backend_for_file_diagnostics`
  - Result: 1 targeted CLI diagnostic test passed. Nextest reported 1224
    skipped because the command intentionally filtered to the L5 CLI VAD test.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed.

Notes:

- Default L5 tests remain fixture-backed and do not require microphone input,
  live audio hardware, network, downloads, or neural VAD model files.
- Existing unrelated dirty `request.json` files were left untouched by the L5
  implementation.

Independent review verification on 2026-05-18:

- Inspected the L5 diff, milestone scope, status claims, tests, and default
  execution paths. Confirmed the L5 tests are not ignored and do not require
  microphone input, audio hardware, network, downloads, or real neural VAD model
  files.
- `cargo fmt --package ah-voice --package ah-rest-server --package ah-cli --check`
  - Result: passed.
- `cargo check -p ah-voice --features neural-vad-onnx`
  - Result: passed; the optional ONNX feature compiles without requiring a model
    file at build or test time.
- `just test-rust-package ah-voice`
  - Result: 66 tests passed, 0 skipped.
- `just test-rust-package ah-rest-server voice`
  - Result: 5 targeted tests passed, including the always-on REST regression.
    Nextest reported 468 skipped because the command intentionally filtered to
    REST voice tests.
- `just test-rust-package ah-cli voice_vad_uses_threshold_backend_for_file_diagnostics`
  - Result: 1 targeted test passed. Nextest reported 1224 skipped because the
    command intentionally filtered to the L5 CLI VAD test.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-cli/src/voice.rs crates/ah-rest-server/src/handlers/voice.rs crates/ah-rest-server/src/state.rs crates/ah-rest-server/tests/voice.rs crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/fixtures.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/vad.rs crates/ah-voice/tests/local_backend_l1.rs crates/ah-voice/tests/local_backend_l5.rs specs/Public/Voice-Local-Backends.status.md`
  - Result: failed outside L5 logic. `cargo-sort` first rewrote
    `crates/ah-voice/Cargo.toml`; after accepting that mechanical ordering
    change, `cargo-sort`, Markdown lint, Prettier, cargo fmt, Taplo, cspell,
    and large-file/conflict checks passed. The scoped clippy hook failed while
    building unrelated `ah-tier1` because `fontconfig.pc` was not available in
    the hook environment. The SPDX hook also refused to finalize against
    unstaged L5 edits; the L5 files already contain SPDX headers.
- `just test-rust`
  - Result: failed outside L5 voice logic after 13013 tests: 12996 passed, 13
    failed, 4 timed out, and 67 were skipped. Failing/time-out tests were in
    CLI/API parity, AgentFS provider support, OpenAPI contract freshness, PTY
    resource catalog coverage, editor retarget docs, Complete REST coverage,
    editor e2e scenarios, and unified recording/replay paths:
    `ah-cli::complete_rest_m18_cli::verify_cli_rest_parity`,
    `ah-fs-snapshots::provider_core_behavior_agentfs::provider_core_behavior_agentfs`,
    `ah-rest-api-contract::public_contract_tests::test_generated_openapi_output_validates_current_contract_types`,
    `cargo-test-catalog::nextest_resource_config_tests::detected_pty_test_sources_are_accounted_for_by_resource_group`,
    `ide-e2e-retarget-probe::{linux::verify_retarget_behavior_linux_doc,macos_decision::verify_macos_model_b_decision_recorded,windows::verify_retarget_behavior_windows_doc}`,
    `unified-e2e::complete_rest_harness::{verify_complete_rest_coverage_matrix,verify_complete_rest_coverage_matrix_green}`,
    `ide-e2e-harness::scenarios_saturation_matrix::scenario_all_editors_saturation_matrix`,
    `ide-e2e-harness::scenarios_presence_change::scenario_all_editors_presence_change`,
    `ide-e2e-emacs::magit_integration::{scenario_emacs_checkpoint,scenario_emacs_magit_section}`,
    `ide-e2e-emacs::multiplexer_dispatch::scenario_emacs_open_new_instance_tmux`,
    `ide-e2e-vim::multiplexer_dispatch::scenario_neovim_open_new_instance_zellij`,
    and `unified-e2e::recording_replay_e2e::{test_extended_pipeline_recording,test_recording_replay_pipeline}`.

## L6 Completion Notes

Completed on 2026-05-18.

Implemented:

- Extended the existing L1 `StreamingAsrBackend` contract for interactive
  streaming use: partial/final events now carry stable input sequence and
  event-order metadata, stream finish returns final events, and streams support
  explicit cancellation.
- Added bounded streaming ASR options and deterministic backpressure errors for
  oversized chunks or invalid bounded-buffer settings.
- Updated the deterministic fixture ASR stream to exercise the L6 contract with
  partial/final transcript events, cancellation, and bounded-buffer behavior.
- Added optional `sherpa-onnx-streaming` ASR config/backend support behind the
  `streaming-sherpa-onnx` feature. The backend wires Sherpa ONNX
  `OnlineRecognizer` streaming inference when the feature and model files are
  present, and reports clear structured unavailable errors when the feature or
  model/runtime files are absent.
- Added explicit Sherpa config fields for streaming transducer models:
  `encoder`, `decoder`, `joiner`, `tokens`, `provider`, `num_threads`,
  `sample_rate_hz`, and `decoding_method`. A `model` directory can also fill
  normalized `encoder.onnx`, `decoder.onnx`, `joiner.onnx`, and `tokens.txt`
  paths.
- Added an opt-in model-backed integration lane keyed by
  `AH_VOICE_L6_SHERPA_ONNX_ENCODER`, `AH_VOICE_L6_SHERPA_ONNX_DECODER`,
  `AH_VOICE_L6_SHERPA_ONNX_JOINER`, and `AH_VOICE_L6_SHERPA_ONNX_TOKENS`.
  Default CI writes artifact logs/metrics and deterministically reports the
  lane unavailable without model files.

Dependency/license check:

- Selected `sherpa-onnx v1.13.2` because it is locally runnable, exposes a real
  online streaming recognizer API, and is licensed `Apache-2.0`.
- `sherpa-onnx-sys v1.13.2` is also `Apache-2.0`.
- New transitive build/archive dependencies from the Sherpa sys crate are
  `bzip2 v0.4.4` and `bzip2-sys v0.1.13+1.0.8`, both `MIT/Apache-2.0`.
- The Sherpa sys build can download native runtime archives unless
  `SHERPA_ONNX_LIB_DIR` or `SHERPA_ONNX_ARCHIVE_DIR` is provided. Runtime/model
  files remain explicit opt-in and are not required by default CI tests.

Changed files for L6:

- `Cargo.lock`
- `crates/ah-voice/Cargo.toml`
- `crates/ah-voice/src/backend.rs`
- `crates/ah-voice/src/config.rs`
- `crates/ah-voice/src/fixtures.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/registry.rs`
- `crates/ah-voice/src/sherpa_onnx_streaming.rs`
- `crates/ah-voice/tests/local_backend_l1.rs`
- `crates/ah-voice/tests/local_backend_l6.rs`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 72 tests passed, 0 skipped.
- `cargo check -p ah-voice --features streaming-sherpa-onnx`
  - Result: passed. This verified the optional Sherpa streaming feature builds
    without model downloads; the Sherpa sys crate did populate its native
    runtime archive cache during feature compilation.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/fixtures.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/sherpa_onnx_streaming.rs crates/ah-voice/tests/local_backend_l1.rs crates/ah-voice/tests/local_backend_l6.rs specs/Public/Voice-Local-Backends.status.md`
  - Result: failed outside L6 logic. The scoped `clippy` hook failed building
    unrelated `ah-tier1` because `fontconfig.pc` was not available to
    pkg-config in the hook environment. `cargo-sort`, Markdown lint, Prettier,
    cargo fmt, Taplo, cspell, and large-file/conflict checks passed. The SPDX
    hook also refused to finalize against unstaged L6 edits; the L6 source
    files already contain SPDX headers.

Notes:

- Default L6 tests use deterministic fixture ASR and deterministic unavailable
  behavior for Sherpa. They do not require microphone input, audio hardware,
  network access at test runtime, downloads at test runtime, or real streaming
  ASR model files.
- At the time of L6 completion, L7 and later milestones remained unchecked and
  unimplemented.
- Existing unrelated dirty `request.json` files were left untouched by the L6
  implementation.

Independent review verification on 2026-05-18:

- Inspected the L6 diff, milestone scope, fixture/Sherpa streaming code, tests,
  and new dependency metadata. Confirmed the L6 tests are not ignored and the
  default `ah-voice` test lane does not require microphone input, audio
  hardware, network access at test runtime, downloads at test runtime, or real
  streaming ASR model files.
- Hardened `crates/ah-voice/Cargo.toml` with an explicit comment that
  `streaming-sherpa-onnx` is opt-in and that compiling it may download native
  Sherpa ONNX archives unless `SHERPA_ONNX_LIB_DIR` or
  `SHERPA_ONNX_ARCHIVE_DIR` points at local artifacts.
- Verified local dependency metadata from the cargo registry:
  `sherpa-onnx v1.13.2` and `sherpa-onnx-sys v1.13.2` are `Apache-2.0`;
  `bzip2 v0.4.4` and `bzip2-sys v0.1.13+1.0.8` are `MIT/Apache-2.0`.
  The `sherpa-onnx-sys` build script uses `ureq` to download native archives
  from Sherpa ONNX GitHub releases when neither Sherpa local-artifact env var is
  set; this is not part of default tests.
- `cargo fmt --package ah-voice --check`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 72 tests passed, 0 skipped.
- `cargo check -p ah-voice --features streaming-sherpa-onnx`
  - Result: passed. The local target already contained the opt-in cached native
    Sherpa archive at
    `target/sherpa-onnx-prebuilt/sherpa-onnx-v1.13.2-linux-x64-shared-lib.tar.bz2`.
- `just lint-rust`
  - Result: passed. The command printed a transient `setup-git-spell`
    `config.lock` error before clippy, then completed successfully; the stale
    zero-byte Git config lock was removed. Cargo again reported the existing
    future-incompatibility warning for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/fixtures.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/sherpa_onnx_streaming.rs crates/ah-voice/tests/local_backend_l1.rs crates/ah-voice/tests/local_backend_l6.rs specs/Public/Voice-Local-Backends.status.md`
  - Result: failed outside L6 logic. The scoped `clippy` hook failed building
    unrelated `ah-tier1` because `fontconfig.pc` was not available to
    pkg-config in the hook environment. Other scoped hooks passed except the
    SPDX hook, which refused to finalize against unstaged L6 edits; the L6
    source files already contain SPDX headers.
- `just test-rust`
  - Result: failed outside L6 after running 13019 tests: 13002 passed, 12
    failed, 5 timed out, and 67 were reported skipped by nextest. The failing
    and timed-out tests were outside `ah-voice`: REST CLI/API parity, AgentFS
    provider support, OpenAPI contract drift, anti-halting fixture
    classification, PTY resource catalog coverage, editor retarget docs,
    complete REST coverage gates, ACP model merge coverage, IDE e2e timeouts,
    and unified recording replay timeout.

## L7 Completion Notes

Completed on 2026-05-18.

Implemented:

- Extended `BackendVoicePipeline` into a complete registry-backed local voice
  turn pipeline covering VAD, ASR, domain correction, optional leader phrase
  handling, artifact storage, and TTS synthesis.
- Added file-backed voice artifacts for input WAVs, turn metadata, and TTS WAVs
  with stable artifact ids.
- Added configured fixture ASR transcripts so CLI/REST e2e tests can exercise
  registry-backed local voice paths without microphone/audio hardware, network,
  downloads, or real ASR/TTS models.
- Made `ah task --voice-prompt-file` use the registry-backed pipeline when
  `AH_VOICE_TASK_CONFIG` points at a voice config, while preserving the legacy
  Whisper/compatibility provider path when no task voice config is supplied.
- Added REST transcription support for `AH_VOICE_REST_CONFIG` and
  `AH_VOICE_REST_ARTIFACT_DIR`, returning transcript/correction metadata and
  artifact ids while preserving the existing fixture-env fallback path.
- Added library-level manager audio-call draft support: two local user audio
  turns and two local assistant TTS turns produce a confirmed `TaskDraft`
  through mock manager responses.
- Added a Tier-1 idle regression seam proving resident idle voice handling only
  shells out to `ah task --voice-prompt-file` and does not instantiate ASR/TTS
  model backends.
- Added deterministic failure coverage for missing Whisper model config, silent
  input, rejected leader phrase, and unavailable TTS.

Changed files for L7:

- `crates/ah-cli/src/task.rs`
- `crates/ah-rest-server/src/handlers/voice.rs`
- `crates/ah-rest-server/tests/voice.rs`
- `crates/ah-tier1/src/audio.rs`
- `crates/ah-tier1/src/lib.rs`
- `crates/ah-voice/src/artifacts.rs`
- `crates/ah-voice/src/backend.rs`
- `crates/ah-voice/src/config.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/manager_call.rs`
- `crates/ah-voice/src/pipeline.rs`
- `crates/ah-voice/src/registry.rs`
- `crates/ah-voice/tests/local_backend_l7.rs`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice --package ah-cli --package ah-rest-server --package ah-tier1`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 75 tests passed, 0 skipped.
- `just test-rust-package ah-cli voice_prompt_file_uses_registry_pipeline_for_leader_stripping_and_mock_launch`
  - Result: 1 targeted test passed. Nextest reported 1225 skipped because the
    command intentionally filtered to the L7 CLI regression test.
- `just test-rust-package ah-rest-server voice_transcription_uses_registry_pipeline_and_returns_artifact_metadata`
  - Result: 1 targeted test passed. Nextest reported 473 skipped because the
    command intentionally filtered to the L7 REST regression test.
- `just test-rust-package ah-tier1 resident_idle_does_not_load_asr_or_tts_models`
  - Result: 1 targeted test passed. Nextest reported 60 skipped because the
    command intentionally filtered to the Tier-1 idle regression test.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed after an initial Prettier formatting pass modified this
    status file.

Notes:

- Default L7 tests use fixture ASR/TTS/VAD and synthetic WAVs. They do not
  require microphone input, audio hardware, network access, downloads, or real
  ASR/TTS model files.
- At the time of L7 completion, L8 and later milestones remained unchecked and
  unimplemented.
- Existing unrelated dirty `request.json` files were left untouched by the L7
  implementation.

Independent L7 review verification on 2026-05-18:

- Confirmed the L7 scope is implemented without marking L8+ complete:
  `VoicePipeline` now composes VAD, ASR, correction, leader handling, artifact
  storage, and TTS; CLI/REST use registry-backed fixture paths for default
  tests; manager-call draft support produces a confirmed `TaskDraft`; Tier-1
  resident idle continues to hand captured WAVs to the short-lived
  `ah task --voice-prompt-file` path instead of constructing ASR/TTS backends.
- Strengthened review findings with narrow fixes:
  - Tier-1 idle regression now verifies the actual CLI handoff argument builder
    used by `AhCliAudioCommandRunner` instead of asserting a hard-coded boolean
    seam.
  - The REST L7 test now guards `AH_VOICE_REST_CONFIG` and
    `AH_VOICE_REST_ARTIFACT_DIR` so failures cannot leak env vars into later
    tests.
- Reviewed the L7 tests for hidden defaults. The default L7 paths use fixture
  ASR/TTS/VAD, synthetic WAVs, and local temp dirs only; no default L7 test
  needs microphone/audio hardware, network, downloads, or real ASR/TTS model
  files.

Independent review commands run:

- `cargo fmt --package ah-voice --package ah-cli --package ah-rest-server --package ah-tier1 --check`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 75 tests passed, 0 skipped.
- `just test-rust-package ah-cli voice_prompt_file_uses_registry_pipeline_for_leader_stripping_and_mock_launch`
  - Result: 1 targeted test passed. Nextest reported 1225 skipped because the
    command intentionally filtered to the L7 CLI regression test.
- `just test-rust-package ah-rest-server voice_transcription_uses_registry_pipeline_and_returns_artifact_metadata`
  - Result: 1 targeted test passed. Nextest reported 473 skipped because the
    command intentionally filtered to the L7 REST regression test.
- `just test-rust-package ah-tier1 resident_idle_does_not_load_asr_or_tts_models`
  - Result: 1 targeted test passed. Nextest reported 60 skipped because the
    command intentionally filtered to the Tier-1 idle regression test.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files <L7 changed files>`
  - Result: failed in pre-existing hook infrastructure, not in L7 code.
    `clippy` failed to build `ah-tier1` inside the hook because `fontconfig.pc`
    was not present in the hook pkg-config environment; `just lint-rust`
    passed immediately before this. The SPDX hook also reported the already
    dirty L7 diff as a fail-on-change condition while all reviewed Rust files
    already had SPDX headers.
- `just test-rust`
  - Result: failed after running 13025 tests: 13007 passed, 67 skipped, 13
    failed, 5 timed out, and 1 failed+leaky. The failures are unrelated to L7:
    CLI/API parity docs, AgentFS provider/daemon availability, generated
    OpenAPI contract drift, ACP Codex matrix tool completion, PTY resource
    catalog coverage, IDE retarget documentation gates, complete REST coverage
    gates, IDE e2e timeouts/marker extraction, and unified recording replay.
    No failing test was in `ah-voice` L7 coverage, the CLI voice task test, the
    REST voice L7 test, or the Tier-1 idle regression.

## L8 Completion Notes

Completed on 2026-05-18.

Implemented:

- Added reusable `ah-voice` benchmark APIs for parsing `[voice.bench]` config,
  running ASR, TTS, VAD, and default full-pipeline suites, and rendering stable
  JSON and Markdown reports.
- Added `ah voice bench` with fixture-safe defaults, configurable voice TOML,
  output directory, `--json-report`, `--markdown`, and
  `--measurement-mode auto|system|deterministic`.
- Included per-run availability, RSS, CPU, thread count, FD count, latency,
  WER/CER, domain recovery, TTS RTF, and VAD speech evidence in reports.
- Added deterministic fixture measurement mode for commit-ready golden artifacts
  while preserving live system measurement mode for non-fixture benchmark runs.
- Added structured unavailable benchmark rows for missing model/runtime cases,
  including missing Whisper model files, instead of silently passing or
  requiring downloads.
- Added VAD runtime availability to the shared VAD backend contract so optional
  model-backed VAD candidates can be reported consistently by benchmarks.

Changed files for L8:

- `Cargo.lock`
- `crates/ah-cli/src/voice.rs`
- `crates/ah-voice/Cargo.toml`
- `crates/ah-voice/src/backend.rs`
- `crates/ah-voice/src/benchmark.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/vad.rs`
- `crates/ah-voice/tests/local_backend_l8.rs`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice --package ah-cli`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: 80 tests passed, 0 skipped.
- `just test-rust-package ah-cli voice_bench`
  - Result: 2 targeted tests passed. Nextest reported 1226 skipped because the
    command intentionally filtered to the L8 CLI benchmark tests.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `cargo fmt --package ah-voice --package ah-cli --check`
  - Result: passed.
- `git diff --check`
  - Result: passed.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed after an initial Prettier formatting pass modified this
    status file.
- `AH_TEST_RESOURCE_GUARD=1 CARGO_TARGET_DIR=/tmp/ah-target cargo test -p ah-voice --test local_backend_l8`
  - Result: 5 L8 tests passed. This was used while iterating before the
    repo-standard `just test-rust-package ah-voice` run.
- `AH_TEST_RESOURCE_GUARD=1 CARGO_TARGET_DIR=/tmp/ah-target cargo test -p ah-cli voice_bench --lib`
  - Result: 2 targeted CLI benchmark tests passed. This was used while
    iterating before the repo-standard filtered ah-cli benchmark run.

Notes:

- Default L8 tests and default `ah voice bench` coverage use fixture
  ASR/TTS/VAD and synthetic WAV input. They do not require microphone input,
  audio hardware, network access, downloads, or real ASR/TTS/VAD model files.
- At the time of L8 completion, L9 and later milestones remained unchecked and
  unimplemented.
- Existing unrelated dirty `request.json` files were left untouched by the L8
  implementation.

Independent review on 2026-05-18:

- Confirmed L8 implementation matches the milestone scope after a narrow review
  fix that makes default deterministic benchmark runs use a fixed resource
  sampler, so CLI JSON/Markdown artifacts do not include live RSS/CPU/thread/FD
  samples in deterministic mode.
- Confirmed the L8 tests are active, not ignored, and use fixture/synthetic
  inputs without microphone, audio hardware, network, downloads, or real
  ASR/TTS/VAD model dependencies.
- Verification:
  - `cargo fmt --package ah-voice --package ah-cli --check`: passed.
  - `just test-rust-package ah-voice`: passed, 80 tests, 0 skipped.
  - `just test-rust-package ah-cli voice_bench`: passed, 2 tests; nextest
    reported 1226 skipped due to the explicit filter.
  - `just lint-rust`: passed; Cargo reported the existing
    `sqlx-postgres v0.8.0` future-incompatibility warning.
  - `git diff --check`: passed.
  - `prek run --files ...` on the L8 files and status: failed only in
    repo-wide hooks outside L8. The clippy hook failed building `ah-tier1`
    because `fontconfig.pc` was not found by pkg-config in the hook
    environment, while `just lint-rust` passed in the configured Nix dev shell.
    The SPDX hook reported the unstaged L8 diff but did not change the new L8
    Rust files, which already contain SPDX headers.
  - `just test-rust`: failed outside L8 after 13032 tests ran: 13010 passed, 17
    failed, 5 timed out, 67 skipped. Failures were in AgentFS, REST/OpenAPI
    coverage/parity, ACP/e2e, IDE retarget/e2e, ah-cli ACP model merge,
    snapshot indicator, and recording replay tests; no L8 voice benchmark test
    failed.

## L9 Completion Notes

Completed on 2026-05-18.

Implemented:

- Added no-load local voice backend health reporting for ASR, TTS, and VAD
  selection, availability, model requirement, deterministic status, and
  degraded selected-backend state.
- Added `ah-voice` resource budget diagnostics that record RSS, CPU, thread,
  and FD deltas for Tier-1 baseline hidden state, hold-to-talk idle, active
  capture, always-on, ASR loaded, TTS loaded, and a full local manager call.
- Added `ah voice budget` with JSON and Markdown artifacts, fixture-safe
  defaults, configurable voice TOML, and deterministic/system measurement
  modes.
- Kept default budget tests fixture-backed. They do not require microphone
  input, audio hardware, network access, downloads, or real ASR/TTS/VAD model
  files.
- Preserved the Tier-1 resident hidden-state rule by keeping model-heavy ASR
  and TTS provider construction out of health/baseline paths; model/provider
  construction is only exercised in explicit loaded diagnostic phases.
- Added Slint/Tier-1 and WebUI voice view-model selection state for backend
  availability, selected backend, and degraded selected-backend status.
- Independent review tightened the no-load health proof with a real Whisper
  provider construction counter, asserted thread deltas in the resource budget
  diagnostic, and wired the Tier-1 view model directly to
  `VoiceBackendHealthReport` data.

Changed files for L9:

- `crates/ah-cli/src/voice.rs`
- `crates/ah-tier1/src/lib.rs`
- `crates/ah-tier1/src/view_model.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/resource_budget.rs`
- `crates/ah-voice/src/whisper_local.rs`
- `crates/ah-voice/tests/local_backend_l9.rs`
- `webui/app/src/viewmodel/__tests__/voice-vm.test.ts`
- `webui/shared/src/viewmodel/voice-vm.ts`
- `specs/Public/Voice-Local-Backends.status.md`

Independent review verification on 2026-05-18:

- `cargo fmt --package ah-voice --package ah-cli --package ah-tier1 --check`
  - Result: passed.
- `just test-rust-package ah-voice diagnostic_budget_records_resource_deltas_for_all_l9_phases`
  - Result: passed, 1 test; nextest reported 82 skipped due to the explicit
    filter.
- `just test-rust-package ah-voice health_report_does_not_construct_whisper_provider`
  - Result: passed, 1 test; nextest reported 82 skipped due to the explicit
    filter.
- `just test-rust-package ah-voice`
  - Result: passed, 83 tests, 0 skipped.
- `just test-rust-package ah-cli voice_budget`
  - Result: passed, 2 tests; nextest reported 1228 skipped due to the explicit
    filter. Covered CLI parsing and fixture JSON/Markdown artifact writing.
- `just test-rust-package ah-tier1 voice_backend_selection_uses_health_without_loading_models`
  - Result: passed, 1 test; nextest reported 61 skipped due to the explicit
    filter.
- `just test-rust-package ah-tier1 resident_idle_does_not_load_asr_or_tts_models`
  - Result: passed, 1 test; nextest reported 61 skipped due to the explicit
    filter.
- `yarn --cwd webui/app vitest run src/viewmodel/__tests__/voice-vm.test.ts`
  - Result: passed, 29 tests.
- `yarn --cwd webui/app type-check`
  - Result: passed.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `prek run --files crates/ah-cli/src/voice.rs crates/ah-tier1/src/lib.rs crates/ah-tier1/src/view_model.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/resource_budget.rs crates/ah-voice/src/whisper_local.rs crates/ah-voice/tests/local_backend_l9.rs webui/app/src/viewmodel/__tests__/voice-vm.test.ts webui/shared/src/viewmodel/voice-vm.ts specs/Public/Voice-Local-Backends.status.md`
  - Result: failed outside L9 logic. The hook clippy environment failed
    building `ah-tier1` because `fontconfig.pc` was not found by pkg-config,
    matching prior milestone hook-environment failures. The same hook also
    reported two pre-existing `clippy::manual_is_multiple_of` findings in
    `crates/ah-voice/src/sherpa_onnx_streaming.rs` under the hook toolchain;
    `just lint-rust` passed in the project dev shell. `cspell`, ESLint,
    Markdown lint, Prettier, cargo fmt, and WebUI type-check passed. The SPDX
    hook refused to finalize against unstaged edits; the L9 files already have
    SPDX headers.
- `just test-rust`
  - Result: failed outside L9 logic after running 13038 tests: 13018 passed, 15
    failed, 5 timed out, and 67 were reported skipped by nextest. No L9
    `ah-voice`, `ah-cli voice_budget`, Tier-1 voice, or WebUI voice view-model
    test failed. Failures were concentrated in existing REST parity/OpenAPI and
    coverage gates, AgentFS provider support, ACP matrix Codex tool-completion
    scenarios, PTY resource catalog coverage, IDE retarget documentation/e2e
    tests, and unified recording replay.

Notes:

- Live resident budget measurement is available through
  `ah voice budget --measurement-mode system` and Tier-1's existing
  `ah-tier1 --measure-audio-footprint-seconds <SECONDS>` diagnostic path. CI
  evidence remains deterministic fixture evidence so default tests do not
  depend on host audio devices or local model files.

## L10 Completion Notes

Completed on 2026-05-18.

Implemented:

- Added privacy/retention config for voice artifacts:
  `[voice.privacy].save_input_audio`, `save_tts_audio`, `save_transcripts`,
  `audio_retention_days`, and `transcript_retention_days`.
- Enforced privacy settings in local pipeline artifact persistence. When raw
  transcript retention is disabled, turn metadata keeps BLAKE3 hashes, byte
  counts, backend ids, and speech evidence without raw transcript text.
- Added structured artifact log entries containing artifact kind, ids, byte
  counts, BLAKE3 hashes, retention state, path, and reason, without raw private
  transcript payloads.
- Added retention purging for saved input audio, TTS audio, and turn metadata
  artifacts.
- Added Whisper cache checksum validation in the model manager. Existing cache
  files are SHA-256 checked before use, corrupt cache files produce actionable
  errors, and missing/corrupt messages include destination, expected checksum,
  size, source URL, and a download command.
- Added a capture-device abstraction with fake capture backend coverage for
  unavailable devices, permission denial, and hotplug/removal behavior. Real
  platform device diagnostics are explicit opt-in through
  `AH_VOICE_REAL_DEVICE_DIAGNOSTIC=1` and otherwise return structured
  unavailable data.
- Added Linux-first platform diagnostic plumbing through `cpal` device
  enumeration while keeping default CI fixture/fake-backed. macOS and Windows
  follow the same structured opt-in diagnostic path but were not exercised by
  this Linux implementation run.
- Added `tests/fixtures/voice/real/` with a small hand-curated command corpus
  seed manifest covering microphone noise, accents, pauses, clipping, room
  echo, and awkward project-term pronunciation. The checked-in corpus is
  intentionally metadata-only at this point: every case is marked
  `pending_human_recording`, no file is falsely claimed to be human-spoken, and
  default tests report unavailable audio rows instead of requiring private
  microphone recordings.
- Added real-corpus integrity/report APIs that validate required phenomenon
  coverage, require SHA-256 checksums for future checked-in human WAV files,
  reject checksum mismatches, and emit benchmark-style rows without requiring
  ASR models.
- Independent L10 review added a regression check for human-spoken corpus audio
  checksum validation so future real recordings cannot silently drift from the
  manifest.

Changed files for L10:

- `crates/ah-voice/src/artifacts.rs`
- `crates/ah-voice/src/backend.rs`
- `crates/ah-voice/src/capture.rs`
- `crates/ah-voice/src/config.rs`
- `crates/ah-voice/src/lib.rs`
- `crates/ah-voice/src/model_manager.rs`
- `crates/ah-voice/src/pipeline.rs`
- `crates/ah-voice/src/privacy.rs`
- `crates/ah-voice/src/recorder.rs`
- `crates/ah-voice/src/real_corpus.rs`
- `crates/ah-voice/tests/local_backend_l10.rs`
- `tests/fixtures/voice/real/README.md`
- `tests/fixtures/voice/real/manifest.json`
- `specs/Public/Voice-Local-Backends.status.md`

Verification commands run:

- `cargo fmt --package ah-voice --check`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: passed, 90 tests, 0 skipped.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `git diff --check`
  - Result: passed.
- `just test-rust`
  - Result: failed outside L10 voice scope after running the full workspace
    suite: 13045 tests run, 13024 passed, 16 failed, 5 timed out, 67 nextest
    skipped. The failures were in existing non-voice areas: CLI/API parity docs,
    AgentFS provider socket availability, generated OpenAPI output, ACP scenario
    matrix behavior, PTY resource-group coverage, editor retarget docs, unified
    REST coverage matrix, IDE E2E scenarios/timeouts, and unified recording
    replay. No `ah-voice` failures were reported.
- `prek run --files specs/Public/Voice-Local-Backends.status.md`
  - Result: passed after an initial run let Prettier format this status entry
    and added `hotplug` to the status-file cspell allowlist.
- `prek run --files <L10 changed files>`
  - Result: failed outside L10 logic in the repo hook environment. The clippy
    hook failed building `ah-tier1` because `fontconfig.pc` was not found by
    pkg-config, matching the prior milestone hook-environment failure; the
    repo-standard `just lint-rust` passed immediately before this. The SPDX
    fail-on-change hook also refused to finalize against unstaged edits even
    though the touched Rust files already have SPDX headers.
- Initial filtered attempt:
  `just test-rust-package ah-voice local_backend_l10`
  - Result: failed because the nextest filter matched 0 tests. The crate and
    L10 test binary compiled; the unfiltered package test above was then run
    successfully.

Notes:

- Default L10 tests do not require a real microphone, audio hardware, network
  access, downloads, real ASR/TTS/VAD model files, or checked-in private human
  recordings.
- Platform real-device diagnostics are present but opt-in. On hosts with real
  devices, run with `AH_VOICE_REAL_DEVICE_DIAGNOSTIC=1`; default CI reports a
  structured unavailable diagnostic instead of ignoring the test.
- The real-spoken corpus seed satisfies the metadata/integrity/reporting part
  of L10 without misrepresenting synthetic or missing audio as human-spoken.
  Adding actual consented WAV recordings remains a production corpus expansion
  task, not an MVP blocker.

## Open Follow-Ups

- Track the unrelated full-suite failures and any repo hook-environment issues
  separately; the observed failures are outside the completed L10 voice backend
  hardening scope.
- Expand the L10 seed corpus with consented human-spoken WAV recordings and
  checksums when repository-appropriate recordings are available.
