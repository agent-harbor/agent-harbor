---
title: Voice Local Backends Status
status: Complete
last_updated: 2026-05-20
---

<!-- cspell:words fontconfig AgentHarborFS WebUI WebRTC webrtc Slint ZFS BLAKE3 ASR TTS VAD ONNX WER CER ggml Piper piper espeak pico2wave Sherpa Zipformer bzip hotplug Lessac addlicense unskipped Nemotron nemotron Parakeet parakeet Kokoro kokoro Kitten kitten -->

# Voice Local Backends Status

Tracks implementation progress for
[Voice Local Backends Milestones](../../../milestones/Voice-Local-Backends.milestones.md).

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

## Post-L10 Manager Voice Descriptor Metadata Slice

Completed on 2026-05-20.

Implemented:

- Added `GET /api/v1/manager/voice-descriptors` as deterministic REST metadata
  for future MCP and UI wiring. This is not a full MCP server implementation.
- The descriptor response covers manager voice context resources, prompt
  templates, and tool/intervention surfaces, including consent and mutating
  flags, without embedding private workspace, task, channel, desktop, or call
  state.
- Added REST client types and a typed client method for the descriptor endpoint.

Changed files for this slice:

- `crates/ah-rest-server/src/handlers/manager_thinking.rs`
- `crates/ah-rest-server/src/server.rs`
- `crates/ah-rest-server/tests/manager_thinking.rs`
- `js-libs/rest-client/src/client.ts`
- `js-libs/rest-client/src/index.ts`
- `js-libs/rest-client/src/types.ts`
- `js-libs/rest-client/tests/types.test.ts`
- `js-libs/rest-client/tests/voice-calls.test.ts`
- `specs/REST-Service/API.md`
- `specs/Voice-Channel.md`
- `milestones/Voice-Local-Backends.status.md`
- `tests/unified-e2e/complete-rest-coverage.yaml`

Verification commands:

- `cargo fmt -p ah-rest-server --check`: passed.
- `yarn --cwd js-libs/rest-client build`: passed.
- `yarn --cwd js-libs/rest-client test:run tests/voice-calls.test.ts tests/types.test.ts`:
  passed, 75 tests.
- `just test-rust-single manager_voice_descriptors_are_deterministic_bounded_and_private_free`:
  passed, 1 test.
- `just test-complete-rest-e2e verify_complete_rest_coverage_matrix`: passed,
  2 tests.
- `git diff --check`: passed.
- `prek run --files ...`: clippy, cspell, eslint, Markdown lint, prettier,
  cargo fmt, and other preceding hooks passed; the SPDX hook failed because it
  checks `git diff --exit-code` against intentionally modified, unstaged files.
- `just lint-rust`: passed.

## Post-L10 Live Manager Orchestration Prompt Slice

Completed on 2026-05-20.

Implemented:

- Strengthened the deterministic live-manager voice prompt so the live
  responder is explicitly latency-first, keeps its own reasoning minimal, asks
  clarification/fallback questions for unclear audio or vague requests, and
  delegates repository inspection, active task discovery, and broader context
  gathering to asynchronous Manager Thinking Assistants.
- Added prompt contracts for call-specific to-do/context-file maintenance,
  treating that file as a UI context resource, REST/API ground-truth discovery
  across active Harbor workspaces/projects/tasks/sessions/channels/surfaces,
  frequent ranked assistant reports, stale or missing report visibility,
  consent-gated mutations/context exposure, and interruption state alignment
  with what the user actually heard.
- Updated REST prompt snapshot coverage so both the LLM system prompt path and
  `/voice/calls/{callId}/context` expose the strengthened orchestration
  contract.
- Updated the public Voice Channel spec with research-grounded implementation
  expectations for precise realtime prompting, low-latency spoken turns,
  asynchronous orchestrator-workers, MCP-style REST resources/prompts/tools,
  graceful clarification/fallback, and transport-qualified interruption
  behavior.

Changed files for this slice:

- `crates/ah-voice/src/manager_voice.rs`
- `crates/ah-rest-server/tests/voice.rs`
- `specs/Voice-Channel.md`
- `milestones/Voice-Local-Backends.status.md`

Verification commands:

- `cargo fmt --package ah-voice --package ah-rest-server --check`: passed.
- `just test-rust-package ah-voice manager_voice`: passed with 6 tests passed.
- `just test-rust-package ah-rest-server voice`: passed with 19 tests passed.
- `git diff --check`: passed.
- `just lint-rust`: passed.
- `prek run --files crates/ah-voice/src/manager_voice.rs crates/ah-rest-server/tests/voice.rs specs/Voice-Channel.md milestones/Voice-Local-Backends.status.md`:
  passed after staging only these four files for the staged-change hooks.

## Post-L10 WebUI TTS Preview Slice

Completed on 2026-05-19.

Implemented:

- Added `POST /api/v1/voice/tts/preview`, which reads
  `AH_VOICE_REST_CONFIG` when present and otherwise uses fixture defaults,
  validates the configured TTS backend and voice, bounds preview text/sample
  rate, applies existing speech content adaptation by default, and returns
  base64 WAV preview audio with content type, backend id, voice id, byte count,
  sample rate, duration, and BLAKE3 hash.
- The preview endpoint uses the TTS-only registry path and does not initialize
  ASR, VAD, microphone capture, or audio output devices.
- Added typed REST client request/response support for TTS preview and rebuilt
  the generated client `dist` files.
- Refactored the WebUI browser audio playback helper so assistant call audio
  still only plays validated `assistantAudio` events while preview playback can
  play real preview audio payloads through the same object URL cleanup and
  unsupported-browser handling.
- Added a `Preview voice` control to the WebUI TTS selection panel. The settings
  voice tab calls the preview endpoint for the selected engine/voice, plays the
  returned audio, surfaces loading/error state, and does not start or finalize a
  manager voice call.

Changed files for this slice:

- `crates/ah-rest-server/src/handlers/voice.rs`
- `crates/ah-rest-server/src/server.rs`
- `crates/ah-rest-server/tests/voice.rs`
- `js-libs/rest-client/src/client.ts`
- `js-libs/rest-client/src/index.ts`
- `js-libs/rest-client/src/types.ts`
- `js-libs/rest-client/dist/client.d.ts`
- `js-libs/rest-client/dist/client.d.ts.map`
- `js-libs/rest-client/dist/client.js`
- `js-libs/rest-client/dist/client.js.map`
- `js-libs/rest-client/dist/index.d.ts`
- `js-libs/rest-client/dist/index.d.ts.map`
- `js-libs/rest-client/dist/index.js.map`
- `js-libs/rest-client/dist/types.d.ts`
- `js-libs/rest-client/dist/types.d.ts.map`
- `js-libs/rest-client/tests/types.test.ts`
- `js-libs/rest-client/tests/voice-calls.test.ts`
- `webui/app/src/lib/voice/assistant-audio-playback.ts`
- `webui/app/src/lib/voice/__tests__/assistant-audio-playback.test.ts`
- `webui/app/src/routes/(app)/settings.tsx`
- `webui/app/src/routes/(app)/__tests__/settings.test.tsx`
- `webui/app/src/components/task-details/__tests__/VoicePanel.test.tsx`
- `webui/shared/src/components/task-details/VoicePanel.tsx`
- `milestones/Voice-Local-Backends.status.md`

Remaining gaps:

- CLI `ah voice say` and `just voice-samples` already exist; this slice only
  adds REST/WebUI preview for the selected local TTS engine and voice.
- Preview playback is complete payload playback, not low-latency WebRTC
  audio-output streaming.
- True barge-in, upstream manager interruption, and transport-specific
  Telegram/Slack voice channel adapters remain pending.

## Post-L10 WebUI Browser REST Chunk Streaming Slice

Completed on 2026-05-19.

Implemented:

- Added a WebUI browser audio module that requests microphone access only after
  the user explicitly starts a settings voice call, captures mono PCM through
  Web Audio APIs, and emits bounded base64 PCM WAV chunks for the persistent
  REST voice-call endpoint.
- Added a pure mono PCM16 WAV encoder with unit coverage for RIFF/WAVE headers,
  data length, sample-rate fields, and sample clipping.
- Wired the settings voice tab to open the REST call first, start browser
  capture second, stream each completed WAV chunk through
  `POST /api/v1/voice/calls/{callId}/chunks`, flush a final buffered `last`
  chunk on stop, release browser audio resources, and finalize the call exactly
  once through either that terminal chunk response or the existing call finalize
  endpoint when there is no final buffered chunk.
- If browser capture fails after the REST call opens, the WebUI now finalizes
  the just-opened call and shows an error state instead of leaking the session.
- The settings transcript is populated only from returned REST `userTurn` and
  `assistantAudio` event text. Assistant audio playback is not implemented in
  this slice; receiving assistant-audio metadata from REST is surfaced as call
  state/transcript text only.
- Added focused WebUI tests with a mocked capture controller covering explicit
  start gating, chunk sequencing and payloads, returned event rendering, capture
  failure cleanup, and stop/finalization behavior.

Changed files for this slice:

- `webui/app/src/lib/voice/audio-capture.ts`
- `webui/app/src/lib/voice/__tests__/audio-capture.test.ts`
- `webui/app/src/routes/(app)/settings.tsx`
- `webui/app/src/routes/(app)/__tests__/settings.test.tsx`
- `milestones/Voice-Local-Backends.status.md`

Remaining gaps:

- This is REST WAV chunk streaming from the browser, not a WebRTC transport.
  WebRTC media transport remains pending.
- Browser playback for assistant audio returned by REST was completed in the
  follow-up WebUI assistant audio playback slice below. Low-latency WebRTC
  audio output streaming, true barge-in, and manager interrupt propagation are
  still pending.
- Transport-specific Telegram and Slack voice/call adapters remain pending.

## Post-L10 WebUI Assistant Audio Playback Slice

Completed on 2026-05-19.

Implemented:

- Added a WebUI assistant-audio playback helper that decodes real
  `assistantAudio` REST event payloads (`audioBase64` plus `contentType`),
  plays them through browser `Audio` object URLs, queues playback requests
  deterministically, and revokes object URLs on completion, stop, or disposal.
- The helper treats missing payloads and unsupported browser media/object-URL
  APIs as no-op playback results, so playback failures do not break an active
  persistent manager call.
- Wired the settings voice tab to play assistant audio returned in REST chunk
  and finalize response `events` while continuing to render returned event text
  into the transcript.
- Stop call and component cleanup now stop assistant playback and release
  playback resources. The existing interrupt action now stops current assistant
  playback and moves the UI to an interrupted state without stopping microphone
  capture or closing the REST call.
- Added focused unit coverage for the playback helper and settings route
  coverage for start/chunk/finalize assistant-audio playback, interruption, stop
  cleanup, and playback failure isolation.

Changed files for this slice:

- `webui/app/src/lib/voice/assistant-audio-playback.ts`
- `webui/app/src/lib/voice/__tests__/assistant-audio-playback.test.ts`
- `webui/app/src/routes/(app)/settings.tsx`
- `webui/app/src/routes/(app)/__tests__/settings.test.tsx`
- `milestones/Voice-Local-Backends.status.md`

Remaining gaps:

- This is playback of complete audio payloads returned by REST responses, not
  low-latency WebRTC audio-output streaming.
- Interrupt currently stops local browser playback only; true barge-in,
  upstream manager interruption, and communication-channel adapters remain
  pending.
- Transport-specific Telegram and Slack voice/call adapters remain pending.

## Post-L10 WebUI Persistent Voice Call Controls Slice

Completed on 2026-05-19.

Implemented:

- Added typed REST client support for persistent voice-call start, JSON WAV
  chunk push, reconnect, and finalize endpoints.
- Updated the WebUI settings voice tab with an explicit start/stop control that
  opens and closes REST persistent call sessions using the current saved voice
  preferences: selected TTS voice, leader/wake phrase, WebUI audio mode/source,
  first-turn leader enforcement only for always-on mode, and settings-route
  WebUI source context.
- The settings call-state display is now backed by REST start/finalize
  responses. No microphone chunks are sent from the WebUI yet, and transcript or
  assistant-audio content is not presented as live media output.

Remaining gaps:

- Browser microphone capture and REST WAV chunk streaming were completed in the
  follow-up WebUI browser REST chunk streaming slice above. WebRTC transport,
  low-latency audio playback/barge-in, and transport-specific Slack/Telegram
  adapters remain pending.

## Post-L10 WebUI Voice Preferences Persistence Slice

Completed on 2026-05-19.

Implemented:

- Added structured `voice_preferences` to the existing user preferences REST
  contract. The object stores WebUI voice audio mode, selected TTS engine and
  voice, leader phrase, wake phrase, screen context mode, and an explicit
  always-on enabled flag.
- Updated `PUT /api/v1/user/preferences` merge behavior so partial nested
  `voice_preferences` updates merge field-by-field without clearing unrelated
  voice or non-voice preferences.
- Updated the REST client and WebUI settings voice tab so voice preferences are
  loaded from `/api/v1/user/preferences` and user changes are persisted back
  through `updateUserPreferences({ voice_preferences: ... })`.
- Saved TTS engine/voice ids are validated against discovered configured
  backends before being applied. Invalid saved selections fall back to the API
  default or first available backend without writing the normalization back
  during load.

Remaining gaps:

- Persisted WebUI voice preferences are still settings defaults only; they are
  not yet wired into live voice-call start requests or desktop/Tier-1 voice
  runtime configuration.
- Preference save failures keep the settings UI usable with local state, but no
  inline save error indicator is shown yet.

## Post-L10 WebUI Configured TTS Selection Slice

Completed on 2026-05-19.

Implemented:

- Added `GET /api/v1/voice/tts/backends`, which reads
  `AH_VOICE_REST_CONFIG` when present and reports configured TTS engines,
  runtime availability/degraded reason, and voices through the existing
  TTS-only voice registry path. When no runtime config is present, the endpoint
  returns the deterministic fixture TTS default.
- The endpoint intentionally does not build the persistent voice-call pipeline,
  instantiate ASR/VAD models, synthesize audio, or touch microphone/audio
  devices.
- Added typed REST client support and updated the WebUI settings voice tab to
  fetch TTS engine data via `apiClient`. The tab uses a deterministic fixture
  fallback only while loading or after fetch failure.
- Added focused REST and WebUI tests that prove configured engines are surfaced
  and unavailable backends remain visibly degraded.

Changed files for this slice:

- `crates/ah-rest-server/src/handlers/voice.rs`
- `crates/ah-rest-server/src/server.rs`
- `crates/ah-rest-server/tests/voice.rs`
- `js-libs/rest-client/src/client.ts`
- `js-libs/rest-client/src/index.ts`
- `js-libs/rest-client/src/types.ts`
- `js-libs/rest-client/dist/client.d.ts`
- `js-libs/rest-client/dist/client.d.ts.map`
- `js-libs/rest-client/dist/client.js`
- `js-libs/rest-client/dist/client.js.map`
- `js-libs/rest-client/dist/index.d.ts`
- `js-libs/rest-client/dist/index.d.ts.map`
- `js-libs/rest-client/dist/index.js.map`
- `js-libs/rest-client/dist/types.d.ts`
- `js-libs/rest-client/dist/types.d.ts.map`
- `js-libs/rest-client/tests/types.test.ts`
- `webui/app/src/routes/(app)/settings.tsx`
- `webui/app/src/routes/(app)/__tests__/settings.test.tsx`
- `milestones/Voice-Local-Backends.status.md`

## Post-L10 VMC6 Deterministic Synthetic Audio Call Slice

Completed on 2026-05-19.

Implemented:

- Wired the persistent REST voice-call LLM responder to send the assembled
  bounded live-manager voice prompt as the Anthropic `system` prompt. Scripted
  responders remain unchanged, and stored call metadata still keeps the
  live-manager prompt context for `/voice/calls/{callId}/context`.
- Added `assistantReports` support to `VoiceCallStartRequest`, mapping request
  entries to `LiveManagerVoiceAssistantReportSummary` and applying the same
  prompt-context item limits and string bounds used for source context.
- Added deterministic REST integration coverage for a WebRTC/WebUI call using
  fixture ASR/VAD/TTS plus a local Anthropic-shaped capture server. The test
  proves assistant audio is emitted and the captured LLM request includes the
  response contract, source/task context, assistant report finding, and
  consent/privacy clauses in the `system` prompt.
- Added deterministic Telegram call coverage proving origin metadata is carried
  into the live call context while recent thread/channel history and
  consent-gated source context are redacted without channel-history consent.
- Added deterministic desktop always-on coverage proving the leader phrase
  starts the call, desktop app context is disclosed, screen/window details are
  redacted without explicit activation, and a spoken hang-up phrase ends the
  session with `userRequested`.
- Added deterministic manager-thinking coverage linked to a live call id:
  reports persist to durable context and memory files, denied interventions are
  audited without consent, and explicitly consented `pauseTask` interventions
  are applied through the task pause lifecycle and linked back to the call.

Remaining:

- The real-model unified E2E remains complementary coverage for the local audio
  loop. It was not run for this deterministic synthetic call slice.

Follow-up:

- Added first supported manager-thinking mutating intervention:
  consented, non-dry-run `pauseTask` requests targeting `ah://tasks/{task_id}`
  now reuse the existing task pause lifecycle. The endpoint rejects
  query/fragment/nested task targets and only treats consent as authorization
  when the intervention declares that consent is required. The VMC6 regression
  test seeds a running task session, proves denied, dry-run, malformed-target,
  and consent-flag-without-consent-requirement attempts do not mutate it, then
  proves explicit consent pauses the session and keeps the intervention audit
  linked to the live call.

Changed files for this slice:

- `crates/ah-rest-server/src/handlers/voice.rs`
- `crates/ah-rest-server/tests/voice.rs`
- `milestones/Voice-Local-Backends.status.md`

Verification commands:

- `cargo fmt -p ah-rest-server --check`: passed.
- `just test-rust-single vmc6`: passed with 4 tests passed, 0 ignored.
- `just test-rust-package ah-rest-server voice`: passed with 13 tests passed.
- `git diff --check`: passed.
- `prek run --files crates/ah-rest-server/src/handlers/voice.rs crates/ah-rest-server/tests/voice.rs milestones/Voice-Local-Backends.status.md`:
  passed after staging the intended VMC6 Rust and status files.

## Post-L10 VMC5 Desktop Disclosure Surface Slice

Completed on 2026-05-19.

Implemented:

- Added model-backed Tier-1 desktop disclosure state for microphone capture
  mode/state, screen-context mode, current app/window/screen target labels,
  recent capture events, and retained capture artifacts.
- Wired real `AudioEntryEvent::State`, `AudioEntryEvent::Error`, and
  `AudioEntryEvent::Sent` events into the launcher model while preserving the
  existing tray audio overlay updates.
- Added a compact Slint disclosure surface to the 800x600 launcher with
  separate stop controls for microphone capture and screen context, recent event
  rows, and retained artifact delete controls.
- Added an audio stop command that cancels active hold-to-talk capture and stops
  the always-on leader listener. The UI stop action sends this command when the
  runtime audio controller is bound.
- Added screen-context stop and artifact-delete actions in the model/UI. Screen
  capture itself remains future backend work; this slice discloses and clears
  state without pretending that screenshot/OCR or vision capture is already
  connected.
- Added deterministic Tier-1 tests for model state transitions, audio-event UI
  sync, stop actions, screen-context disclosure, and retention-policy delete
  eligibility.

Remaining:

- Connect the screen/window metadata, screenshot/OCR, and vision-summary modes
  to a real desktop capture backend and platform permission flow.
- Feed actual active app/window/screen names into the disclosure model instead
  of the current test/visual-capture injection path.
- Extend artifact retention policy from this local delete-eligibility model to
  the shared voice artifact policy once the cross-surface policy storage is in
  place.

Verification commands:

- `cargo fmt --package ah-tier1`: passed.
- `cargo fmt --package ah-tier1 --check`: passed.
- `just test-rust-package ah-tier1 desktop_audio_disclosure_tracks_audio_events_and_retained_wav_artifact`:
  passed; 1 test passed, 66 skipped by filter.
- `just test-rust-package ah-tier1 desktop_disclosure_ui_syncs_audio_events_and_stop_command_callback`:
  passed; 1 test passed, 66 skipped by filter.
- `just test-rust-package ah-tier1 desktop_stop_actions_clear_audio_and_screen_context_disclosure`:
  passed; 1 test passed, 66 skipped by filter.
- `just test-rust-package ah-tier1 desktop_artifact_delete_respects_retention_policy`:
  passed; 1 test passed, 66 skipped by filter.
- `just test-rust-package ah-tier1 desktop_disclosure_ui_syncs_screen_stop_and_artifact_delete_callbacks`:
  passed; 1 test passed, 66 skipped by filter.
- `just test-rust-package ah-tier1`: passed; 67 tests passed, 0 skipped.
  Re-run after the review fix also passed with 67 tests passed, 0 skipped.
- `prek run --files crates/ah-tier1/src/view_model.rs crates/ah-tier1/src/audio.rs crates/ah-tier1/src/lib.rs crates/ah-tier1/ui/launcher.slint crates/ah-tier1/tests/hotkey_smoke.rs milestones/Voice-Local-Backends.status.md`:
  first failed on `clippy::type_complexity` for the hidden launcher disclosure
  test tuple; fixed by factoring the return type into
  `DesktopDisclosureSnapshotForTest`. The same run then passed clippy, cspell,
  Markdown linting, prettier, and cargo fmt, but failed the `spdx-addlicense`
  hook because that hook checks for unstaged diffs after running addlicense.

## Post-L10 Persistent Voice Call Clarification

Completed on 2026-05-19.

Implemented:

- Added `ah_voice::VoiceCallSession`, a transport-neutral persistent voice call
  core. A call session accepts ordered WAV chunks, keeps a streaming VAD session
  open, closes utterances on silence/max-duration policy, transcribes each
  utterance through the shared voice pipeline, sends recognized turns to a
  pluggable Manager Agent responder, synthesizes assistant replies through the
  configured TTS backend, and emits ordered `UserTurn`, `AssistantAudio`, and
  `Ended` events.
- Added explicit call source metadata for always-on desktop input, the future
  WebRTC bridge, Slack, Telegram, and custom channel bridges.
- Added first-turn leader phrase support for always-on calls: the leader phrase
  starts the persistent call and is stripped before Manager Agent delivery;
  follow-up turns do not require the leader phrase.
- Added end-of-conversation policy support for user phrases such as "end call",
  "hang up", "goodbye", and "that's all", plus Manager Agent controlled
  completion through `VoiceCallAgentReply::ending`.
- Added deterministic unit coverage proving that a persistent call streams
  multiple user turns to the responder, returns synthesized assistant audio for
  each turn, strips the first-turn leader phrase, preserves call source metadata,
  and closes on either Manager Agent completion or user end phrase.
- Updated [Voice Channel](../../../specs/Voice-Channel.md) and the unified E2E design document
  to make the persistent-call contract explicit and to distinguish it from the
  current harness-level audio capture E2E.

Changed files for the clarification:

- `crates/ah-voice/src/call.rs`
- `crates/ah-voice/src/lib.rs`
- `specs/Voice-Channel.md`
- `milestones/Voice-Local-Backends.status.md`
- `tests/unified-e2e/Unified-E2E-Test-Design.md`

Verification commands run for the clarification:

- `scripts/run-test-suite.sh bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="/home/zahary/blocksense/agent-harbor/3" CARGO_PROFILE_DEV_DEBUG=0 cargo nextest run -p ah-voice --profile single -E "test(/persistent_call/)"'`
  - Result: passed; 2 tests passed, 0 ignored. Nextest reported 88 skipped
    because the command intentionally filtered to the new persistent-call tests.
- `cargo fmt --package ah-voice --check`
  - Result: passed.
- `scripts/run-test-suite.sh cargo clippy -p ah-voice --all-features -- -D warnings`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: passed; 90 tests passed, 0 skipped.
- `SKIP=clippy prek run --files crates/ah-voice/src/call.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/sherpa_onnx_streaming.rs specs/Voice-Channel.md milestones/Voice-Local-Backends.status.md tests/unified-e2e/Unified-E2E-Test-Design.md`
  - Result: non-clippy hooks passed except the existing SPDX fail-on-change
    hook, which reported the current unstaged Rust diffs even though the files
    already contain SPDX headers. Package-level `ah-voice --all-features`
    clippy was used for that clarification pass; the later REST bridge
    verification includes a full `prek run clippy --all-files` pass.

## Post-L10 Persistent Voice Call REST Bridge

Completed on 2026-05-19.

Implemented:

- Added a bounded REST voice-call session store to `ah-rest-server` and wired it
  into server state.
- Added `POST /api/v1/voice/calls`,
  `POST /api/v1/voice/calls/{callId}/chunks`, and
  `DELETE /api/v1/voice/calls/{callId}`.
- The chunk endpoint accepts raw WAV uploads or JSON base64 WAV chunks, pushes
  them into `ah_voice::VoiceCallSession`, and returns camelCase REST events for
  completed user turns, assistant audio, and call termination.
- Added deterministic scripted-responder support for REST tests and an
  Anthropic-compatible LLM proxy responder so the persistent call can use the
  unified mock LLM server or a future browser-backed LLM proxy without changing
  the call core.
- Reworked the `voice-audio-dialogue` unified E2E from a manual
  transcribe/LLM/synthesize harness into a persistent REST call test. The test
  synthesizes user audio with Piper, feeds multiple turns into one call id,
  lets the REST call responder query the mock LLM, captures REST-generated
  assistant WAV audio, and transcribes the captured audio with local Whisper.
- The real-model unified E2E disables first-turn leader enforcement because
  Whisper tiny can drop the synthetic "Harbor please" leader words. The
  deterministic REST bridge test still verifies always-on leader stripping and
  default always-on calls remain leader-required unless explicitly configured
  otherwise.

Changed files for the REST bridge:

- `crates/ah-rest-server/src/dependencies.rs`
- `crates/ah-rest-server/src/handlers/voice.rs`
- `crates/ah-rest-server/src/mock_dependencies.rs`
- `crates/ah-rest-server/src/server.rs`
- `crates/ah-rest-server/src/state.rs`
- `crates/ah-rest-server/tests/voice.rs`
- `specs/Voice-Channel.md`
- `milestones/Voice-Local-Backends.status.md`
- `tests/unified-e2e/Unified-E2E-Test-Design.md`
- `tests/unified-e2e/tests/voice_audio_channels.rs`

Verification commands run for the REST bridge:

- `just test-rust-package ah-rest-server voice_call_bridge_streams_turns_and_returns_assistant_audio`
  - Result: passed; 1 test passed, 474 skipped by the explicit filter.
- `just test-unified-voice-audio e2e_mock_llm_voice_dialogue_captures_and_transcribes_agent_audio`
  - Result: passed; 1 real local-model persistent-call E2E passed, 0 skipped.
- `scripts/run-test-suite.sh cargo clippy -p ah-rest-server --test voice -- -D warnings`
  - Result: passed.
- `scripts/run-test-suite.sh cargo clippy -p unified-e2e --features local-voice-models --test voice_audio_channels -- -D warnings`
  - Result: passed.
- `scripts/run-test-suite.sh cargo clippy -p ah-voice --all-features -- -D warnings`
  - Result: passed.
- `prek run clippy --all-files`
  - Result: passed.
- `cargo fmt --package ah-rest-server --package ah-voice --package unified-e2e --check`
  - Result: passed.
- `git diff --check`
  - Result: passed.

Remaining integration work:

- Wire concrete media transports in front of the REST/core call primitive:
  Slack/Telegram call or voice-message adapters, the Agent Harbor WebRTC bridge,
  and the desktop always-on listener.
- Add transport-specific E2E once those bridges exist. The current unified E2E
  validates the persistent HTTP chunk bridge and real local audio models, but it
  intentionally does not require a WebRTC media stack or OS speaker loopback.

## Post-L10 VMC5 WebUI Surface Slice

Completed on 2026-05-19.

Implemented:

- Updated the shared WebUI voice view model to use the VMC5 persistent-call
  state vocabulary: `idle`, `connecting`, `listening`, `user-speaking`,
  `thinking`, `assistant-speaking`, `interrupted`, `reconnecting`, `ended`, and
  `error`.
- Kept legacy `processing` and `speaking` WebUI status values only as component
  boundary compatibility and mapped them to `thinking` and
  `assistant-speaking`.
- Replaced the WebUI screen-context `live-window` mode with the spec
  `vision-summary` mode.
- Added render-ready leader/wake phrase state and explicit always-on leader and
  wake phrase inputs in the VoicePanel.
- Expanded the WebUI VoicePanel surface for push-to-talk, hold-to-talk,
  always-on audio, TTS engine/voice selection, transcript history, assistant
  findings, call state, permission prompts, screen-context controls, stop and
  interruption actions, and keyboard-visible focus state.
- Restored the app VoicePanel and voice view-model re-export shims to the
  `@agent-harbor/webui-shared/...` package-alias convention.
- Added focused Vitest coverage for the voice view model, VoicePanel controls,
  and the settings voice tab.

Changed files for the WebUI slice:

- `webui/shared/src/viewmodel/voice-vm.ts`
- `webui/shared/src/components/task-details/VoicePanel.tsx`
- `webui/app/src/routes/(app)/settings.tsx`
- `webui/app/src/components/task-details/VoicePanel.stories.tsx`
- `webui/app/src/stories/SettingsPage.stories.tsx`
- `webui/app/src/viewmodel/__tests__/voice-vm.test.ts`
- `webui/app/src/components/task-details/__tests__/VoicePanel.test.tsx`
- `webui/app/src/routes/(app)/__tests__/settings.test.tsx`
- `milestones/Voice-Local-Backends.status.md`

Verification commands run for the WebUI slice:

- `yarn workspace ah-webui-ssr-sidecar run test:run src/viewmodel/__tests__/voice-vm.test.ts src/components/task-details/__tests__/VoicePanel.test.tsx src/routes/\(app\)/__tests__/settings.test.tsx`
  - Result: passed; 24 tests passed across 3 files.
- `just webui-type-check`
  - Result: passed; built WebUI shared libraries and ran the app type-check.
- `prek run --files milestones/Voice-Local-Backends.status.md webui/shared/src/viewmodel/voice-vm.ts webui/shared/src/components/task-details/VoicePanel.tsx webui/app/src/components/task-details/VoicePanel.stories.tsx webui/app/src/routes/\(app\)/settings.tsx webui/app/src/stories/SettingsPage.stories.tsx webui/app/src/viewmodel/__tests__/voice-vm.test.ts webui/app/src/components/task-details/__tests__/VoicePanel.test.tsx webui/app/src/routes/\(app\)/__tests__/settings.test.tsx`
  - Result: passed; scoped hooks passed for the WebUI status, implementation,
    stories, and tests.

Remaining integration work:

- Desktop capture disclosure surfaces are not complete in this slice. Active
  microphone disclosure, desktop screen/window disclosure, current app/window
  naming, retained artifact events, and delete controls remain pending VMC5b.

## Post-L10 Clippy Cleanup

Completed on 2026-05-19.

Implemented:

- Fixed the full pre-commit clippy hook failure that remained after the
  real-model provisioning work. The prior `ah-tier1` `fontconfig.pc` lookup
  failure no longer reproduces in the dev shell, and the next actual clippy
  finding was corrected in the Sherpa ONNX L6 test helper by removing a
  `let_and_return` pattern without reintroducing temporary lifetime issues.

Changed files for the cleanup:

- `crates/ah-voice/tests/local_backend_l6.rs`
- `milestones/Voice-Local-Backends.status.md`

Verification commands run for the cleanup:

- `prek run clippy --all-files`
  - Result: passed.
- `scripts/run-test-suite.sh cargo clippy -p ah-voice --all-features -- -D warnings`
  - Result: passed.
- `cargo fmt --package ah-voice --package ah-rest-server --package unified-e2e --check`
  - Result: passed.
- `git diff --check`
  - Result: passed.

## Post-L10 Real-Model Provisioning Correction

Completed on 2026-05-18.

Implemented:

- Removed the remaining environment-variable gates for real local model tests
  and platform audio diagnostics.
- Added `scripts/provision-voice-local-models.py` to download and validate the
  pinned Whisper, Piper voice, and Sherpa ONNX assets in
  `resources/voice-models`.
- Added `configs/voice/local-models.toml` as the checked-in runtime config for
  provisioned local ASR/TTS/VAD backends.
- Added `just voice-models` and `just test-voice-local-models`; the latter
  provisions the real-loop cache and runs a Piper TTS to local Whisper ASR
  recognition regression without ignored tests or environment-variable skips.
- Added `pkgs.piper-tts` to the Linux dev shell so the test lane uses a
  Nix-compatible Piper runtime instead of a generic dynamically linked Linux
  archive.

Changed files for the correction:

- `Justfile`
- `configs/voice/local-models.toml`
- `crates/ah-voice/Cargo.toml`
- `crates/ah-voice/src/capture.rs`
- `crates/ah-voice/src/model_manager.rs`
- `crates/ah-voice/src/whisper_local.rs`
- `crates/ah-voice/tests/local_backend_l3.rs`
- `crates/ah-voice/tests/local_backend_l6.rs`
- `crates/ah-voice/tests/local_backend_l10.rs`
- `crates/ah-voice/tests/local_backend_real_models.rs`
- `docs/Voice-Local-Models.md`
- `nix/devshell.nix`
- `scripts/provision-voice-local-models.py`
- `milestones/Voice-Local-Backends.milestones.md`
- `milestones/Voice-Local-Backends.status.md`

Verification commands run for the correction:

- `python3 -m py_compile scripts/provision-voice-local-models.py`
  - Result: passed.
- `python3 scripts/provision-voice-local-models.py --profile local-backends`
  - Result: passed; downloaded and validated Whisper tiny/base, Piper Lessac
    medium, and Sherpa Zipformer assets in `resources/voice-models`.
- `python3 scripts/provision-voice-local-models.py --profile local-backends --check`
  - Result: passed.
- `just test-voice-local-models`
  - Result: passed; 2 model-backed tests ran, 2 passed, 0 ignored. Nextest
    reported 88 skipped because the target intentionally filters to the
    real-model regression lane.
- `cargo fmt --package ah-voice --check`
  - Result: passed.
- `just test-rust-package ah-voice`
  - Result: passed; 88 tests passed, 0 skipped.
- `just lint-rust`
  - Result: passed.
- `SKIP=clippy,spdx-addlicense prek run --files ...`
  - Result: passed for the changed files. The unskipped file-scoped hook run hit
    the existing `ah-tier1` fontconfig/pkg-config clippy hook failure and the
    known SPDX fail-on-change behavior on unstaged edits.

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
- `specs/Voice-Backend-System.md`
- `specs/Voice-Channel.md`
- `milestones/Voice-Local-Backends.milestones.md`
- `milestones/Voice-Local-Backends.status.md`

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
    concentrated in ACP/e2e matrix, REST/OpenAPI coverage, AgentHarborFS provider
    matrix, TUI snapshot indicator, IDE e2e/retarget, and unified e2e harness
    areas:
    `ah-cli::complete_rest_m18_cli verify_cli_rest_parity`,
    `ah-fs-snapshots::provider_core_behavior_agentharborfs`,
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
- `prek run --files milestones/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/fixtures.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/pipeline.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/transcript.rs crates/ah-voice/src/transcription.rs crates/ah-voice/src/whisper_local.rs crates/ah-voice/tests/local_backend_l1.rs crates/ah-cli/src/task.rs specs/Voice-Backend-System.md specs/Voice-Channel.md milestones/Voice-Local-Backends.milestones.md milestones/Voice-Local-Backends.status.md`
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
  leader stripping, project terms (`AgentHarborFS`, `ACP`, `MCP`, `Slint`, `ZFS`,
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
- `milestones/Voice-Local-Backends.status.md`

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
- `prek run --files milestones/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run`
  - Result: passed. The hook runner reported no files to check because it
    stashed unstaged working-tree changes before running unstaged-aware hooks.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/leader.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/metrics.rs crates/ah-voice/src/synthetic.rs crates/ah-voice/tests/local_backend_l2.rs milestones/Voice-Local-Backends.status.md`
  - Result: failed outside L2 logic. The `clippy` hook failed building
    `ah-tier1` because `fontconfig.pc` was not found by pkg-config in this
    hook environment. Other hooks continued; `cspell`, Markdown lint,
    Prettier, `cargo fmt`, and Taplo passed. The SPDX hook also refused to
    finalize against unstaged edits. `git diff --check` passed afterward.
- `prek run --files milestones/Voice-Local-Backends.status.md`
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
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/leader.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/metrics.rs crates/ah-voice/src/synthetic.rs crates/ah-voice/tests/local_backend_l2.rs milestones/Voice-Local-Backends.status.md`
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
    gates, AgentHarborFS provider support, PTY resource catalog coverage, editor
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
- Kept default coverage free of microphone and runtime network access. Real
  Whisper model coverage now uses the provisioned `resources/voice-models`
  cache via `scripts/provision-voice-local-models.py` and
  `just test-voice-local-models`, without an environment-variable skip gate.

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
- `milestones/Voice-Local-Backends.status.md`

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
- `prek run --files milestones/Voice-Local-Backends.status.md crates/ah-voice/tests/local_backend_l3.rs`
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
- `prek run --files milestones/Voice-Local-Backends.status.md crates/ah-voice/tests/local_backend_l3.rs`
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
    parity and OpenAPI contract coverage, AgentHarborFS provider availability, PTY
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
- `milestones/Voice-Local-Backends.status.md`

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
- `prek run --files Cargo.lock crates/ah-cli/src/voice.rs crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/content.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/tts.rs crates/ah-voice/tests/local_backend_l4.rs milestones/Voice-Local-Backends.status.md`
  - Result: failed in the repository clippy hook before reaching a voice
    diagnostic because `ah-tier1` could not locate `fontconfig` through
    pkg-config. The direct `just lint-rust` check passed in the same review.
- `prek run --files milestones/Voice-Local-Backends.status.md`
  - Result: passed after adding the new L4 TTS command names to the document's
    cspell word list.
- `just test-rust`
  - Result: completed and reproduced unrelated repository-wide failures:
    12990 passed, 13 failed, 5 timed out, 67 skipped, 3 slow, and 15 leaky.
    The failures/timeouts are in REST parity/OpenAPI, AgentHarborFS provider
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
- `milestones/Voice-Local-Backends.status.md`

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
- `prek run --files milestones/Voice-Local-Backends.status.md`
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
- `prek run --files milestones/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-cli/src/voice.rs crates/ah-rest-server/src/handlers/voice.rs crates/ah-rest-server/src/state.rs crates/ah-rest-server/tests/voice.rs crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/fixtures.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/vad.rs crates/ah-voice/tests/local_backend_l1.rs crates/ah-voice/tests/local_backend_l5.rs milestones/Voice-Local-Backends.status.md`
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
    CLI/API parity, AgentHarborFS provider support, OpenAPI contract freshness, PTY
    resource catalog coverage, editor retarget docs, Complete REST coverage,
    editor e2e scenarios, and unified recording/replay paths:
    `ah-cli::complete_rest_m18_cli::verify_cli_rest_parity`,
    `ah-fs-snapshots::provider_core_behavior_agentharborfs::provider_core_behavior_agentharborfs`,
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
- Added a provisioned model-backed integration lane keyed by the checked-in
  `resources/voice-models/sherpa/...` cache layout created by
  `scripts/provision-voice-local-models.py`. Default CI writes artifact
  logs/metrics and deterministically reports the lane unavailable without model
  files; provisioned runs do not depend on environment variables.

Dependency/license check:

- Selected `sherpa-onnx v1.13.2` because it is locally runnable, exposes a real
  online streaming recognizer API, and is licensed `Apache-2.0`.
- `sherpa-onnx-sys v1.13.2` is also `Apache-2.0`.
- New transitive build/archive dependencies from the Sherpa sys crate are
  `bzip2 v0.4.4` and `bzip2-sys v0.1.13+1.0.8`, both `MIT/Apache-2.0`.
- The Sherpa sys build can download native runtime archives unless
  `SHERPA_ONNX_LIB_DIR` or `SHERPA_ONNX_ARCHIVE_DIR` is provided. Runtime/model
  files are now provisioned through `scripts/provision-voice-local-models.py`
  when running the model-backed lane and are not required by default CI tests.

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
- `milestones/Voice-Local-Backends.status.md`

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
- `prek run --files milestones/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/fixtures.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/sherpa_onnx_streaming.rs crates/ah-voice/tests/local_backend_l1.rs crates/ah-voice/tests/local_backend_l6.rs milestones/Voice-Local-Backends.status.md`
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
  `streaming-sherpa-onnx` is feature-gated and that compiling it may download native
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
- `prek run --files milestones/Voice-Local-Backends.status.md`
  - Result: passed.
- `prek run --files Cargo.lock crates/ah-voice/Cargo.toml crates/ah-voice/src/backend.rs crates/ah-voice/src/config.rs crates/ah-voice/src/fixtures.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/registry.rs crates/ah-voice/src/sherpa_onnx_streaming.rs crates/ah-voice/tests/local_backend_l1.rs crates/ah-voice/tests/local_backend_l6.rs milestones/Voice-Local-Backends.status.md`
  - Result: failed outside L6 logic. The scoped `clippy` hook failed building
    unrelated `ah-tier1` because `fontconfig.pc` was not available to
    pkg-config in the hook environment. Other scoped hooks passed except the
    SPDX hook, which refused to finalize against unstaged L6 edits; the L6
    source files already contain SPDX headers.
- `just test-rust`
  - Result: failed outside L6 after running 13019 tests: 13002 passed, 12
    failed, 5 timed out, and 67 were reported skipped by nextest. The failing
    and timed-out tests were outside `ah-voice`: REST CLI/API parity, AgentHarborFS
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
- `milestones/Voice-Local-Backends.status.md`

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
- `prek run --files milestones/Voice-Local-Backends.status.md`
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
    CLI/API parity docs, AgentHarborFS provider/daemon availability, generated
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
- `milestones/Voice-Local-Backends.status.md`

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
- `prek run --files milestones/Voice-Local-Backends.status.md`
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
    failed, 5 timed out, 67 skipped. Failures were in AgentHarborFS, REST/OpenAPI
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
- `milestones/Voice-Local-Backends.status.md`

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
- `prek run --files crates/ah-cli/src/voice.rs crates/ah-tier1/src/lib.rs crates/ah-tier1/src/view_model.rs crates/ah-voice/src/lib.rs crates/ah-voice/src/resource_budget.rs crates/ah-voice/src/whisper_local.rs crates/ah-voice/tests/local_backend_l9.rs webui/app/src/viewmodel/__tests__/voice-vm.test.ts webui/shared/src/viewmodel/voice-vm.ts milestones/Voice-Local-Backends.status.md`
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
    coverage gates, AgentHarborFS provider support, ACP matrix Codex tool-completion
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
  platform device diagnostics now run whenever requested and return structured
  availability/error data without an environment-variable gate.
- Added Linux-first platform diagnostic plumbing through `cpal` device
  enumeration while keeping default CI fixture/fake-backed. macOS and Windows
  follow the same structured diagnostic shape but were not exercised by this
  Linux implementation run.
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
- `milestones/Voice-Local-Backends.status.md`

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
    AgentHarborFS provider socket availability, generated OpenAPI output, ACP scenario
    matrix behavior, PTY resource-group coverage, editor retarget docs, unified
    REST coverage matrix, IDE E2E scenarios/timeouts, and unified recording
    replay. No `ah-voice` failures were reported.
- `prek run --files milestones/Voice-Local-Backends.status.md`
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
- Platform real-device diagnostics are present and no longer hidden behind an
  environment variable. Hosts without available devices still report structured
  unavailable diagnostics instead of ignoring the test.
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

## NVIDIA ASR And Competing TTS Profiles

Completed on 2026-05-19.

Implemented:

- Added first-class ASR backend ids for NVIDIA-family Sherpa ONNX exports:
  `nvidia-nemotron-speech-streaming`, `nvidia-parakeet-unified-streaming`, and
  `nvidia-parakeet-tdt`.
- Added a Sherpa ONNX offline transducer ASR backend for Parakeet TDT-style
  models while preserving the existing streaming Sherpa backend for Nemotron and
  streaming Parakeet exports.
- Added a reusable Sherpa ONNX local TTS backend and model-profile ids for
  `kokoro`, `kitten`, and generic `sherpa-onnx-tts` configurations.
- Extended `configs/voice/local-models.toml` with optional NVIDIA ASR and
  Kokoro/Kitten TTS entries. They are configured but not selected as defaults.
- Extended `scripts/provision-voice-local-models.py` with pinned optional
  profiles:
  - `nvidia-asr`: Nemotron Speech streaming 80 ms int8, Parakeet unified
    streaming 240 ms int8, and Parakeet TDT v2 int8.
  - `competing-tts`: Kokoro int8 multilingual v1.1 and Kitten nano v0.8 int8.
- Kept the large NVIDIA archives out of the default `local-backends` profile so
  normal local setup and CI are not forced to download hundreds of MB of models.

Verification commands run:

- `cargo check -p ah-voice`
  - Result: passed.
- `cargo check -p ah-voice --all-features`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `just test-rust-single nvidia_asr_profiles_register_with_stable_backend_ids_without_model_downloads`
  - Result: passed, 1 test, 0 ignored.
- `just test-rust-single competing_sherpa_tts_profiles_register_without_model_downloads`
  - Result: passed, 1 test, 0 ignored.
- `just test-rust-package ah-voice`
  - Result: passed, 92 tests, 0 skipped.
- `./scripts/run-test-suite.sh cargo nextest run -p ah-voice --features sherpa-onnx-runtime --profile single -E 'test(/nvidia_asr_profiles_register_with_stable_backend_ids_without_model_downloads|competing_sherpa_tts_profiles_register_without_model_downloads/)'`
  - Result: passed, 2 tests, 0 ignored.
- `./scripts/run-test-suite.sh cargo clippy -p ah-voice --all-features -- -D warnings`
  - Result: passed.
- `python3 -m py_compile scripts/provision-voice-local-models.py`
  - Result: passed.
- `python3 scripts/provision-voice-local-models.py --help`
  - Result: passed and listed the new `nvidia-asr` and `competing-tts`
    profiles.
- `just lint-rust`
  - Result: passed. Cargo reported the existing future-incompatibility warning
    for `sqlx-postgres v0.8.0`.
- `prek run`
  - Result: passed, but all hooks were skipped because `prek` stashed the
    current unstaged working-tree changes and no staged files were present.
- `prek run cspell --files milestones/Voice-Local-Backends.status.md docs/Voice-Local-Models.md`
  - Result: passed.

Notes:

- The new automated tests deliberately verify registry/config/availability
  behavior without downloading large model archives. Real-model ASR/TTS quality
  comparison should be run explicitly with the optional provisioner profiles.
- The mandatory real local speech loop remains Piper TTS to Whisper ASR. The
  current test matrix covers all registered backend families at the contract and
  availability layers, but it does not yet run every optional large model in a
  real audio loop by default.


---

Archived milestone status record. See the [Org successor](../../../milestones/2026-11-21-Voice-Use-Cases.milestones.org) and the [migration inventory](README.md).
