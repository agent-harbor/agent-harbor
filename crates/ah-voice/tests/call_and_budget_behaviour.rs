// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour of the persistent voice call (`call.rs`), the two-turn mock manager audio call
//! (`manager_call.rs`), the live-manager voice prompt (`manager_voice.rs`) and the resource
//! budget report (`resource_budget.rs`): every closed call utterance and both manager-call user
//! turns go through the configured domain-term correction, a call persists each user turn's
//! audio and metadata in its artifact directory, the live-manager prompt text states each
//! permission of the call's consent scope, and a budget phase is displayed under the id the
//! JSON report gives it. These tests were added to kill surviving cargo-mutants mutants in
//! those four modules.

use ah_voice::pipeline::BackendVoicePipeline;
use ah_voice::{
    AudioInput, AudioRecorder, BenchmarkMeasurementMode, FixedBenchmarkResourceSampler,
    FixtureAsrBackend, FixtureTtsBackend, FixtureVadBackend, LiveManagerVoiceBackendLocation,
    LiveManagerVoiceBackendSelection, LiveManagerVoiceCallContext, LiveManagerVoiceCallLifecycle,
    LiveManagerVoiceCallSource, LiveManagerVoiceConsentPolicy, LiveManagerVoiceConsentScope,
    LiveManagerVoicePromptContext, ManagerAudioCallOptions, ScriptedVoiceCallResponder, VadOptions,
    VoiceCallAgentReply, VoiceCallAssistantAudioEvent, VoiceCallAudioChunk, VoiceCallEvent,
    VoiceCallOptions, VoiceCallResponder, VoiceCallSession, VoiceCallTurnInput,
    VoiceCallUserTurnEvent, VoiceConfig, VoiceCorrectionOptions, VoiceError,
    VoiceResourceBudgetOptions, VoiceResourceBudgetPhase, assemble_live_manager_voice_prompt,
    run_mock_manager_audio_call, run_voice_resource_budget_with_sampler,
};
use async_trait::async_trait;
use std::collections::{BTreeSet, VecDeque};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-call-budget");
        create_dir_all(&dir).expect("create test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

/// Sample rate of every fixture WAV in this file.
const SAMPLE_RATE_HZ: u32 = 16_000;
/// 100 ms of speech: every sample is above the call's VAD threshold.
const SPEECH_SAMPLES: usize = 1_600;
/// 50 ms of silence: longer than the call's 20 ms silence timeout, so it closes the utterance.
const SILENCE_SAMPLES: usize = 800;
/// Constant amplitude of the fixture speech (the call's VAD threshold is 0.02).
const SPEECH_AMPLITUDE: f32 = 0.2;

/// The canonical ASR mistake of Voice-Transcription.md § Stage 2 ("agent office" heard for the
/// domain term "AgentHarborFS"), configured as a known correction.
fn agent_office_correction() -> VoiceCorrectionOptions {
    VoiceCorrectionOptions {
        vocabulary: Vec::new(),
        known_corrections: vec![("agent office".to_string(), "AgentHarborFS".to_string())],
    }
}

// ---------------------------------------------------------------------------------------------
// Persistent voice call (`call.rs`)
// ---------------------------------------------------------------------------------------------

/// Streaming VAD settings that close an utterance after 20 ms of silence.
fn call_vad_options() -> VadOptions {
    VadOptions {
        threshold: 0.02,
        silence_timeout_ms: 20,
        ..VadOptions::default()
    }
}

/// One WAV call chunk of `samples` constant-amplitude samples.
fn call_chunk(samples: usize, amplitude: f32) -> VoiceCallAudioChunk {
    let wav = AudioRecorder::encode_wav(&vec![amplitude; samples], SAMPLE_RATE_HZ)
        .expect("encode fixture call chunk");
    VoiceCallAudioChunk::wav(wav)
}

/// One log line per call event, without the audio payload.
fn describe(event: &VoiceCallEvent) -> String {
    match event {
        VoiceCallEvent::UserTurn(turn) => format!(
            "user turn {}: transcript={:?} corrected={:?} command={:?} audio_bytes={} \
             artifacts={:?}",
            turn.turn_index,
            turn.transcript,
            turn.corrected_transcript,
            turn.command_text,
            turn.audio_bytes,
            turn.artifact_ids
        ),
        VoiceCallEvent::AssistantAudio(reply) => format!(
            "assistant audio {}: text={:?} audio_bytes={} artifacts={:?}",
            reply.turn_index,
            reply.text,
            reply.audio.data.len(),
            reply.artifact_ids
        ),
        VoiceCallEvent::Ended(ended) => format!("ended: {ended:?}"),
    }
}

/// Speak one utterance into the call: a voiced chunk, which must leave the utterance open, then
/// trailing silence, which closes it. Returns the events of the closing chunk.
async fn speak_one_utterance<R: VoiceCallResponder>(
    call: &mut VoiceCallSession<R>,
    log: &mut TestLog,
) -> Vec<VoiceCallEvent> {
    let while_speaking = call
        .push_chunk(call_chunk(SPEECH_SAMPLES, SPEECH_AMPLITUDE))
        .await
        .expect("push voiced call chunk");
    assert!(
        while_speaking.is_empty(),
        "an utterance must stay open while speech continues: {while_speaking:?}, log={}",
        log.path.display()
    );
    let events = call
        .push_chunk(call_chunk(SILENCE_SAMPLES, 0.0))
        .await
        .expect("push the trailing silence that closes the utterance");
    for event in &events {
        log.record(describe(event));
    }
    events
}

fn expect_user_turn<'a>(event: &'a VoiceCallEvent, log: &TestLog) -> &'a VoiceCallUserTurnEvent {
    match event {
        VoiceCallEvent::UserTurn(turn) => turn,
        other => panic!(
            "expected a user-turn event, got {}, log={}",
            describe(other),
            log.path.display()
        ),
    }
}

fn expect_assistant_audio<'a>(
    event: &'a VoiceCallEvent,
    log: &TestLog,
) -> &'a VoiceCallAssistantAudioEvent {
    match event {
        VoiceCallEvent::AssistantAudio(reply) => reply,
        other => panic!(
            "expected an assistant-audio event, got {}, log={}",
            describe(other),
            log.path.display()
        ),
    }
}

/// Manager-side responder that records each turn the call delivers to it and answers from a
/// script, so a test can check what the manager agent was told.
struct RecordingResponder {
    received: Arc<Mutex<Vec<VoiceCallTurnInput>>>,
    replies: VecDeque<VoiceCallAgentReply>,
}

impl RecordingResponder {
    fn new(
        received: Arc<Mutex<Vec<VoiceCallTurnInput>>>,
        replies: impl IntoIterator<Item = VoiceCallAgentReply>,
    ) -> Self {
        Self {
            received,
            replies: replies.into_iter().collect(),
        }
    }
}

#[async_trait]
impl VoiceCallResponder for RecordingResponder {
    async fn respond(&mut self, turn: VoiceCallTurnInput) -> ah_voice::Result<VoiceCallAgentReply> {
        self.received.lock().expect("lock recorded responder turns").push(turn);
        self.replies.pop_front().ok_or_else(|| {
            VoiceError::Transcription("recording responder is out of replies".to_string())
        })
    }
}

/// Every regular file directly under `dir` with its bytes, sorted by path.
fn artifact_files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = std::fs::read_dir(dir)
        .expect("list the artifact dir")
        .map(|entry| entry.expect("read an artifact dir entry").path())
        .filter(|path| path.is_file())
        .map(|path| {
            let bytes = std::fs::read(&path).expect("read an artifact file");
            (path, bytes)
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// Voice-Channel.md (call transport contract, step 4): each closed utterance of a persistent call
/// goes through the shared voice pipeline, domain correction included. The user-turn event and
/// the turn handed to the manager-side responder both carry the corrected text, on a follow-up
/// turn as well as on the first.
// Kills: call.rs:421 delete field correction (VoiceCallSession::process_closed_segments)
#[tokio::test]
async fn call_session_corrects_domain_terms_in_every_user_turn() {
    let mut log = TestLog::new("call_session_corrects_domain_terms_in_every_user_turn");
    let asr = FixtureAsrBackend::with_transcript_sequence([
        "please check agent office status".to_string(),
        "restart the agent office mount".to_string(),
    ]);
    let pipeline = BackendVoicePipeline::new(
        "call-correction",
        Arc::new(asr),
        Some(Arc::new(FixtureTtsBackend::default())),
        None,
    );
    let received = Arc::new(Mutex::new(Vec::new()));
    let responder = RecordingResponder::new(
        Arc::clone(&received),
        [
            VoiceCallAgentReply::continuing("Checking it."),
            VoiceCallAgentReply::continuing("Restarting it."),
        ],
    );
    let mut call = VoiceCallSession::new(
        "call-correction",
        pipeline,
        Arc::new(FixtureVadBackend::default()),
        responder,
        VoiceCallOptions {
            vad: call_vad_options(),
            correction: agent_office_correction(),
            ..VoiceCallOptions::default()
        },
    );

    let expected = [
        (
            1,
            "please check agent office status",
            "please check AgentHarborFS status",
        ),
        (
            2,
            "restart the agent office mount",
            "restart the AgentHarborFS mount",
        ),
    ];
    for (turn_index, heard, corrected) in expected {
        let events = speak_one_utterance(&mut call, &mut log).await;
        assert_eq!(
            events.len(),
            2,
            "a closed utterance yields a user turn and the assistant audio, log={}",
            log.path.display()
        );
        let turn = expect_user_turn(&events[0], &log);
        assert_eq!(turn.turn_index, turn_index, "log={}", log.path.display());
        assert_eq!(turn.transcript, heard, "log={}", log.path.display());
        assert_eq!(
            turn.corrected_transcript,
            corrected,
            "the user turn must carry the corrected transcript, log={}",
            log.path.display()
        );
        assert_eq!(
            turn.command_text,
            corrected,
            "without a leader phrase the command is the corrected transcript, log={}",
            log.path.display()
        );
    }

    let received = received.lock().expect("lock recorded responder turns");
    log.record(format!("responder received={received:?}"));
    let told = received
        .iter()
        .map(|turn| {
            (
                turn.turn_index,
                turn.transcript.as_str(),
                turn.corrected_transcript.as_str(),
                turn.command_text.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        told,
        vec![
            (
                1,
                "please check agent office status",
                "please check AgentHarborFS status",
                "please check AgentHarborFS status",
            ),
            (
                2,
                "restart the agent office mount",
                "restart the AgentHarborFS mount",
                "restart the AgentHarborFS mount",
            ),
        ],
        "the manager-side responder must be told the corrected text, log={}",
        log.path.display()
    );
}

/// Voice-Channel.md (call transport contract, step 4): the artifact policy applies to each closed
/// utterance of a call. With an artifact directory and the default privacy policy, the user
/// turn reports two artifacts (its input audio and its turn metadata), the utterance's exact WAV
/// bytes are on disk, and the turn metadata records the transcript
/// (`VoicePrivacyConfig::save_transcripts` is on by default).
// Kills: call.rs:425 delete field artifact_dir (VoiceCallSession::process_closed_segments)
#[tokio::test]
async fn call_session_persists_each_user_turn_in_the_artifact_dir() {
    let mut log = TestLog::new("call_session_persists_each_user_turn_in_the_artifact_dir");
    let artifact_dir = tempfile::tempdir().expect("create the call artifact dir");
    let pipeline = BackendVoicePipeline::new(
        "call-artifacts",
        Arc::new(FixtureAsrBackend::with_default_text(
            "summarize the open tasks",
        )),
        Some(Arc::new(FixtureTtsBackend::default())),
        None,
    );
    let responder =
        ScriptedVoiceCallResponder::new([VoiceCallAgentReply::continuing("Two tasks are open.")]);
    let mut call = VoiceCallSession::new(
        "call-artifacts",
        pipeline,
        Arc::new(FixtureVadBackend::default()),
        responder,
        VoiceCallOptions {
            vad: call_vad_options(),
            artifact_dir: Some(artifact_dir.path().to_path_buf()),
            ..VoiceCallOptions::default()
        },
    );

    let events = speak_one_utterance(&mut call, &mut log).await;
    assert_eq!(
        events.len(),
        2,
        "a closed utterance yields a user turn and the assistant audio, log={}",
        log.path.display()
    );
    let turn = expect_user_turn(&events[0], &log);
    let reply = expect_assistant_audio(&events[1], &log);
    assert_eq!(
        turn.artifact_ids.len(),
        2,
        "the user turn must report its input audio and turn metadata artifacts, log={}",
        log.path.display()
    );
    assert_eq!(
        reply.artifact_ids.len(),
        1,
        "the assistant audio must report its TTS audio artifact, log={}",
        log.path.display()
    );
    let distinct_ids = turn
        .artifact_ids
        .iter()
        .chain(&reply.artifact_ids)
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        distinct_ids.len(),
        3,
        "every artifact must have its own id, log={}",
        log.path.display()
    );

    let files = artifact_files(artifact_dir.path());
    for (path, bytes) in &files {
        log.record(format!(
            "artifact file {} ({} bytes)",
            path.display(),
            bytes.len()
        ));
    }
    let utterance_audio = files
        .iter()
        .find(|(_, bytes)| blake3::hash(bytes).to_hex().to_string() == turn.audio_blake3);
    let Some((audio_path, audio_bytes)) = utterance_audio else {
        panic!(
            "the user utterance's WAV (blake3 {}) must be in the artifact dir, log={}",
            turn.audio_blake3,
            log.path.display()
        );
    };
    assert_eq!(
        audio_bytes.len(),
        turn.audio_bytes,
        "{} must hold the whole utterance, log={}",
        audio_path.display(),
        log.path.display()
    );
    let metadata = files
        .iter()
        .filter_map(|(_, bytes)| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        .collect::<Vec<_>>();
    assert_eq!(
        metadata.len(),
        1,
        "the user turn must leave exactly one turn-metadata document, log={}",
        log.path.display()
    );
    let records_transcript = metadata[0].as_object().is_some_and(|fields| {
        fields.values().any(|value| value.as_str() == Some(turn.transcript.as_str()))
    });
    assert!(
        records_transcript,
        "the turn metadata must record the transcript {:?}: {}, log={}",
        turn.transcript,
        metadata[0],
        log.path.display()
    );
}

// ---------------------------------------------------------------------------------------------
// Two-turn mock manager audio call (`manager_call.rs`)
// ---------------------------------------------------------------------------------------------

/// A short voiced WAV that the fixture ASR answers by `fixture_id`.
fn speech_input(fixture_id: &str) -> AudioInput {
    let samples = vec![SPEECH_AMPLITUDE; SPEECH_SAMPLES];
    let wav = AudioRecorder::encode_wav(&samples, SAMPLE_RATE_HZ).expect("encode speech WAV");
    AudioInput::wav(wav).with_fixture_id(fixture_id)
}

/// `run_mock_manager_audio_call` runs both user turns through the pipeline with the call's
/// `ManagerAudioCallOptions::correction`: the task description, taken from the first turn, and
/// the recorded confirmation, the second turn, both carry the corrected domain term.
// Kills: manager_call.rs:65 delete field correction (first user turn)
// Kills: manager_call.rs:88 delete field correction (second user turn)
#[tokio::test]
async fn manager_call_corrects_domain_terms_in_both_user_turns() {
    let mut log = TestLog::new("manager_call_corrects_domain_terms_in_both_user_turns");
    let asr = FixtureAsrBackend::with_default_text("unused")
        .with_fixture_transcript("turn-1", "draft an agent office smoke test")
        .with_fixture_transcript("turn-2", "confirm the agent office draft");
    let pipeline = BackendVoicePipeline::new(
        "manager-call-correction",
        Arc::new(asr),
        Some(Arc::new(FixtureTtsBackend::default())),
        Some(Arc::new(FixtureVadBackend::default())),
    );

    let draft = run_mock_manager_audio_call(
        &pipeline,
        speech_input("turn-1"),
        speech_input("turn-2"),
        ManagerAudioCallOptions {
            correction: agent_office_correction(),
            ..ManagerAudioCallOptions::default()
        },
    )
    .await
    .expect("the manager call confirms the draft");
    log.record(format!("draft={draft:?}"));

    assert_eq!(
        draft.description,
        "draft an AgentHarborFS smoke test",
        "the task description must come from the corrected first turn, log={}",
        log.path.display()
    );
    assert_eq!(
        draft.user_turns,
        vec![
            "draft an AgentHarborFS smoke test".to_string(),
            "confirm the AgentHarborFS draft".to_string(),
        ],
        "both user turns must be recorded corrected, log={}",
        log.path.display()
    );
    assert!(draft.confirmed, "log={}", log.path.display());
}

// ---------------------------------------------------------------------------------------------
// Live-manager voice prompt (`manager_voice.rs`)
// ---------------------------------------------------------------------------------------------

/// The six permissions of a live call's consent scope.
const CONSENT_SCOPE_PERMISSIONS: [&str; 6] = [
    "read_call_context",
    "read_source_context",
    "expose_context_outside_call",
    "mutate_tasks_or_sessions",
    "launch_or_stop_agents",
    "use_screen_or_channel_context",
];

/// A consent scope that grants exactly the named permissions.
fn scope_granting(granted: &[&str]) -> LiveManagerVoiceConsentScope {
    LiveManagerVoiceConsentScope {
        read_call_context: granted.contains(&"read_call_context"),
        read_source_context: granted.contains(&"read_source_context"),
        expose_context_outside_call: granted.contains(&"expose_context_outside_call"),
        mutate_tasks_or_sessions: granted.contains(&"mutate_tasks_or_sessions"),
        launch_or_stop_agents: granted.contains(&"launch_or_stop_agents"),
        use_screen_or_channel_context: granted.contains(&"use_screen_or_channel_context"),
    }
}

/// A fixed WebRTC call context whose only varying input is the consent scope.
fn prompt_context(scope: LiveManagerVoiceConsentScope) -> LiveManagerVoicePromptContext {
    LiveManagerVoicePromptContext {
        call: LiveManagerVoiceCallContext {
            call_id: "consent-scope-call".to_string(),
            source: LiveManagerVoiceCallSource::WebRtcBridge {
                client_id: Some("browser-1".to_string()),
            },
            lifecycle: LiveManagerVoiceCallLifecycle::Listening,
            locale: Some("en-US".to_string()),
            participant: None,
            channel: None,
        },
        backends: LiveManagerVoiceBackendSelection {
            asr_backend_id: "fixture-asr".to_string(),
            asr_backend_location: LiveManagerVoiceBackendLocation::Local,
            asr_language: Some("en-US".to_string()),
            tts_backend_id: "fixture-tts".to_string(),
            tts_backend_location: LiveManagerVoiceBackendLocation::Local,
            tts_language: Some("en-US".to_string()),
            vad_backend_id: Some("fixture-vad".to_string()),
            live_responder_backend_id: None,
            supports_reasoning_controls: true,
        },
        consent: LiveManagerVoiceConsentPolicy {
            policy_id: "consent-scope-policy".to_string(),
            scope,
            standing_authorizations: Vec::new(),
            required_confirmations: Vec::new(),
        },
        source_context: Vec::new(),
        assistant_reports: Vec::new(),
    }
}

/// The lines of `text` that `baseline` does not contain, to log what a change altered.
fn lines_not_in<'a>(text: &'a str, baseline: &str) -> Vec<&'a str> {
    text.lines()
        .filter(|line| !baseline.lines().any(|known| known == *line))
        .collect()
}

/// VMC1 (Voice-Channel.md): the live-manager prompt is assembled deterministically from the call
/// state, consent scope included, and the live responder learns what it may do only from the
/// prompt text. Granting any single permission of the scope must therefore change the text, and
/// each single grant must read differently from every other.
// Kills: manager_voice.rs:606 replace consent_scope_summary -> String with String::new()
#[test]
fn live_manager_prompt_text_states_each_consent_scope_permission() {
    let mut log = TestLog::new("live_manager_prompt_text_states_each_consent_scope_permission");
    let denied_scope = scope_granting(&[]);
    let denied = assemble_live_manager_voice_prompt(&prompt_context(denied_scope.clone()));
    log.record(format!("all permissions denied:\n{}", denied.text));
    assert_eq!(
        assemble_live_manager_voice_prompt(&prompt_context(denied_scope.clone())),
        denied,
        "prompt assembly must be deterministic, log={}",
        log.path.display()
    );

    let mut distinct_texts = BTreeSet::from([denied.text.clone()]);
    for permission in CONSENT_SCOPE_PERMISSIONS {
        let scope = scope_granting(&[permission]);
        assert_ne!(
            scope,
            denied_scope,
            "the test helper must grant {permission}, log={}",
            log.path.display()
        );
        let prompt = assemble_live_manager_voice_prompt(&prompt_context(scope.clone()));
        log.record(format!(
            "granting only {permission} changes: {:?}",
            lines_not_in(&prompt.text, &denied.text)
        ));
        assert_eq!(
            prompt.snapshot.consent.scope,
            scope,
            "log={}",
            log.path.display()
        );
        assert_ne!(
            prompt.text,
            denied.text,
            "granting only {permission} must change the prompt text, log={}",
            log.path.display()
        );
        assert!(
            distinct_texts.insert(prompt.text),
            "granting only {permission} must read differently from every other single grant, \
             log={}",
            log.path.display()
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Resource budget report (`resource_budget.rs`)
// ---------------------------------------------------------------------------------------------

/// Each budget phase, in report order, with the id the JSON budget report gives it.
const BUDGET_PHASE_IDS: [(VoiceResourceBudgetPhase, &str); 7] = [
    (
        VoiceResourceBudgetPhase::Tier1BaselineHidden,
        "tier1-baseline-hidden",
    ),
    (
        VoiceResourceBudgetPhase::HoldToTalkIdle,
        "hold-to-talk-idle",
    ),
    (VoiceResourceBudgetPhase::ActiveCapture, "active-capture"),
    (VoiceResourceBudgetPhase::AlwaysOn, "always-on"),
    (VoiceResourceBudgetPhase::AsrLoaded, "asr-loaded"),
    (VoiceResourceBudgetPhase::TtsLoaded, "tts-loaded"),
    (
        VoiceResourceBudgetPhase::FullLocalManagerCall,
        "full-local-manager-call",
    ),
];

/// A budget phase's `Display` is the stable phase id of the JSON report, so the Markdown report,
/// logs and the JSON artifact name a phase the same way.
// Kills: resource_budget.rs:140 replace VoiceResourceBudgetPhase::as_str -> &'static str with ""
#[test]
fn budget_phase_display_is_its_json_phase_id() {
    let mut log = TestLog::new("budget_phase_display_is_its_json_phase_id");
    for (phase, id) in BUDGET_PHASE_IDS {
        let json = serde_json::to_value(phase).expect("serialize a budget phase");
        let display = phase.to_string();
        log.record(format!("{phase:?}: json={json} display={display:?}"));
        assert_eq!(json.as_str(), Some(id), "log={}", log.path.display());
        assert_eq!(
            display,
            id,
            "Display must match the JSON phase id, log={}",
            log.path.display()
        );
    }
}

/// The Markdown budget report, which `ah voice budget` writes next to the JSON report, names
/// every measured phase by the id the JSON report gives it, so the two can be read side by side.
// Kills: resource_budget.rs:140 replace VoiceResourceBudgetPhase::as_str -> &'static str with ""
#[tokio::test]
async fn budget_markdown_names_every_phase_by_its_json_id() {
    let mut log = TestLog::new("budget_markdown_names_every_phase_by_its_json_id");
    let report = run_voice_resource_budget_with_sampler(
        &VoiceConfig::fixture_defaults(),
        VoiceResourceBudgetOptions {
            measurement_mode: BenchmarkMeasurementMode::Deterministic,
        },
        &FixedBenchmarkResourceSampler::deterministic(),
    )
    .await
    .expect("run the fixture resource budget");
    let json = report.to_json_pretty().expect("serialize the budget report");
    let markdown = report.to_markdown();
    log.record(&json);
    log.record(&markdown);

    let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse the budget JSON");
    let ids = parsed["phases"]
        .as_array()
        .expect("the budget JSON has a phases array")
        .iter()
        .map(|phase| phase["phase"].as_str().expect("a phase id is a string"))
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        BUDGET_PHASE_IDS.iter().map(|(_, id)| *id).collect::<Vec<_>>(),
        "log={}",
        log.path.display()
    );
    for id in ids {
        assert!(
            markdown.contains(&format!("`{id}`")),
            "the Markdown report must name phase {id}, log={}",
            log.path.display()
        );
    }
}
