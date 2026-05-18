---
title: Voice Local Backends Status
status: In Progress
last_updated: 2026-05-18
---

<!-- cspell:words fontconfig AgentFS WebUI Slint ZFS BLAKE3 ASR TTS WER CER -->

# Voice Local Backends Status

Tracks implementation progress for
[Voice Local Backends Milestones](Voice-Local-Backends.milestones.md).

## Milestone Status

- [x] L1 - Backend Contracts And Registry
- [x] L2 - Synthetic Audio Fixtures And Metrics
- [ ] L3 - Hardened Whisper Local ASR
- [ ] L4 - Local TTS Baseline
- [ ] L5 - VAD And End-Of-Utterance
- [ ] L6 - Streaming ASR Candidate
- [ ] L7 - End-To-End Local Voice Pipeline
- [ ] L8 - Benchmark Harness
- [ ] L9 - Resource Budget And Tier-1 Integration
- [ ] L10 - Production Hardening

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

No L3 or later milestone work is marked complete.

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

## Open Follow-Ups

- Track the unrelated full-suite failures and the `prek --files` fontconfig hook
  environment issue separately; neither failure is caused by L1/L2 voice
  backend code.
- Expand from deterministic clean fixture audio to a real-spoken corpus during
  production hardening; this is not an MVP blocker.
- L3 should wrap the existing Whisper provider as a registry-backed
  `AsrBackend` with model manifest and missing-model error coverage.
