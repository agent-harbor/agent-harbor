// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice processing for Agent Harbor.
//!
//! Provides audio recording, transcription, and domain error correction.
//! The crate serves every voice surface; `specs/Voice-Backend-System.md`
//! § Crate Architecture (`ah-voice`) describes it.

pub mod ambient_commit;
pub mod artifacts;
pub mod backend;
pub mod benchmark;
pub mod bundled;
pub mod call;
pub mod capture;
pub mod channel;
pub mod config;
pub mod content;
pub mod correction;
pub mod fixtures;
/// Speech-to-text and text-to-speech over a self-hosted OpenAI-compatible
/// audio server (Voice-Backend-System.md § Self-Hosted Server Backends).
#[cfg(feature = "openai-audio-http")]
pub mod http_backends;
pub mod kokoro_speakers;
pub mod leader;
pub mod manager_call;
pub mod manager_voice;
pub mod metrics;
pub mod model_manager;
pub mod pipeline;
pub mod privacy;
pub mod real_corpus;
#[cfg(feature = "realtime-ws")]
pub mod realtime_ws;
pub mod recorder;
pub mod registry;
pub mod resource_budget;
pub mod sherpa_onnx_offline;
pub mod sherpa_onnx_streaming;
pub mod sherpa_onnx_tts;
pub mod synthetic;
pub mod transcript;
pub mod transcription;
pub mod tts;
pub mod vad;
pub mod whisper_local;

pub use ambient_commit::{
    AMBIENT_COMMIT_TTL, AMBIENT_PRESENCE_WINDOW, AMBIENT_VOICE_READ_BACKS_IN_A_ROW,
    AmbientCommitGate, AmbientCommitRefusal, AmbientConfirmPolicy, AmbientConfirmation,
    AmbientConfirmationKind, AmbientDeviceId, AmbientProposeError, ConfirmInputProof,
    ConfirmedAmbientCommit, DisplayServer, InputOrigin, OnDeviceAction, OnDeviceConfirmControl,
    OnDeviceConfirmSurface, PeerProcess, PeerSandbox, PendingAmbientCommit, PersonInput,
    PersonInputSource, PlatformInputReport, READ_BACK_TAIL_GUARD, ReadBackNonce,
    ReadBackPlaybackError, SpeakerVerdict, is_confirm_utterance,
};
pub use artifacts::{VoiceArtifactKind, VoiceArtifactRecord, VoiceArtifactStore};
pub use backend::{
    AsrBackend, AsrCapabilities, AsrStreamEvent, AsrStreamOptions, AsrStreamTranscriptEvent,
    AudioFormat, AudioInput, AudioOutput, BackendAvailability, StreamingAsrBackend, TtsBackend,
    TtsCapabilities, TtsVoiceInfo, VadBackend, VadCapabilities, VadClosedSegment,
    VadDiscardedSegment, VadOptions, VadSegment, VadSegmentEndReason, VadSegmentEvidence,
    VadStream, VadStreamChunk, VadStreamOutput, VoiceCorrectionOptions, VoicePipeline,
    VoicePipelineArtifacts, VoicePipelineOptions, VoicePipelineOutput,
};
pub use benchmark::{
    BenchmarkMeasurementMode, BenchmarkResourceDelta, BenchmarkResourceReport,
    BenchmarkResourceSampler, BenchmarkResourceSnapshot, FixedBenchmarkResourceSampler,
    SystemBenchmarkResourceSampler, VoiceBenchmarkCase, VoiceBenchmarkConfig,
    VoiceBenchmarkOptions, VoiceBenchmarkReport, VoiceBenchmarkRunReport, VoiceBenchmarkSuite,
    run_voice_benchmark, run_voice_benchmark_with_sampler,
};
pub use bundled::{
    VOICE_MODELS_DIR_ENV, bundled_piper_executable, bundled_piper_voice_model,
    bundled_voice_models_dir, bundled_whisper_dir,
};
pub use call::{
    ScriptedVoiceCallResponder, VoiceCallAgentReply, VoiceCallAssistantAudioEvent,
    VoiceCallAudioChunk, VoiceCallEndPolicy, VoiceCallEndReason, VoiceCallEndedEvent,
    VoiceCallEvent, VoiceCallOptions, VoiceCallResponder, VoiceCallSession, VoiceCallSource,
    VoiceCallState, VoiceCallTurnInput, VoiceCallUserTurnEvent,
};
pub use capture::{
    AudioCaptureBackend, AudioCaptureDevice, AudioDeviceSelection, CaptureDeviceState,
    FakeAudioCaptureBackend, PlatformAudioDiagnostic, run_platform_audio_diagnostic,
};
pub use config::{NoteInboxPriority, VoiceConfig, VoiceNotesConfig};
pub use content::{ContentAdaptation, ContentAdaptationRule, adapt_tts_content};
pub use correction::DomainErrorCorrector;
pub use fixtures::{FixtureAsrBackend, FixtureTtsBackend, FixtureVadBackend};
pub use kokoro_speakers::{KOKORO_RELEASES, KokoroRelease};
pub use leader::{
    LeaderPhraseConfig, LeaderPhraseRejectReason, LeaderPhraseResult, strip_leader_phrase,
};
pub use manager_call::{
    ManagerAudioCallOptions, MockManagerCallScript, TaskDraft, run_mock_manager_audio_call,
};
pub use manager_voice::{
    LiveManagerVoiceAssistantReportStatus, LiveManagerVoiceAssistantReportSummary,
    LiveManagerVoiceBackendLocation, LiveManagerVoiceBackendSelection, LiveManagerVoiceCallContext,
    LiveManagerVoiceCallEndReason, LiveManagerVoiceCallLifecycle,
    LiveManagerVoiceCallLifecycleState, LiveManagerVoiceCallSource, LiveManagerVoiceCallState,
    LiveManagerVoiceChannelIdentity, LiveManagerVoiceConsentPolicy, LiveManagerVoiceConsentScope,
    LiveManagerVoiceParticipant, LiveManagerVoicePrompt, LiveManagerVoicePromptContext,
    LiveManagerVoicePromptSnapshot, LiveManagerVoiceSourceContextSummary,
    LiveManagerVoiceTranscriptSpeaker, LiveManagerVoiceTranscriptState,
    LiveManagerVoiceTranscriptTurn, LiveManagerVoiceTtsPlaybackState,
    assemble_live_manager_voice_prompt,
};
pub use metrics::{
    DomainTermRecoveryEntry, DomainTermRecoveryMetrics, ErrorRateMetrics, LatencyMetrics,
    character_error_rate, domain_term_recovery, latency_metrics, word_error_rate,
};
pub use model_manager::{CachedModelIntegrity, ModelDownloadInstructions};
pub use privacy::{VoiceArtifactLogEntry, VoicePrivacyConfig, VoiceRetentionPurgeReport};
pub use real_corpus::{
    RealCorpusCase, RealCorpusIntegrityReport, RealCorpusManifest, RealCorpusRecordingStatus,
    RealCorpusReport,
};
pub use recorder::AudioRecorder;
pub use registry::VoiceBackendRegistry;
pub use resource_budget::{
    VoiceBackendHealth, VoiceBackendHealthReport, VoiceBackendHealthRole,
    VoiceResourceBudgetOptions, VoiceResourceBudgetPhase, VoiceResourceBudgetPhaseReport,
    VoiceResourceBudgetReport, run_voice_resource_budget, run_voice_resource_budget_with_sampler,
};
pub use sherpa_onnx_offline::{
    NVIDIA_PARAKEET_TDT_ASR_ID, SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID,
    SherpaOnnxOfflineTransducerAsrBackend, SherpaOnnxOfflineTransducerAsrOptions,
};
pub use sherpa_onnx_streaming::{
    NVIDIA_NEMOTRON_STREAMING_ASR_ID, NVIDIA_PARAKEET_UNIFIED_STREAMING_ASR_ID,
    SHERPA_ONNX_STREAMING_ASR_ID, SherpaOnnxStreamingAsrBackend, SherpaOnnxStreamingAsrOptions,
};
pub use sherpa_onnx_tts::{
    KITTEN_TTS_ID, KOKORO_TTS_ID, SHERPA_ONNX_TTS_ID, SherpaOnnxTtsBackend, SherpaOnnxTtsOptions,
};
pub use synthetic::{
    FixtureArtifactEvidence, FixtureRunEvidence, SyntheticVoiceManifest, SyntheticVoicePhrase,
    SyntheticVoicePhraseCategory, WavFixtureIntegrity, generate_synthetic_voice_fixtures,
    inspect_wav_bytes,
};
pub use transcript::{Transcript, TranscriptSegment, TranscriptTiming};
pub use transcription::TranscriptionProvider;
pub use tts::{
    PIPER_TTS_ID, PiperTtsBackend, SYSTEM_TTS_ID, SynthesisArtifact, SystemTtsBackend,
    default_synthesis_artifact_path, persist_synthesis_artifact,
};
pub use vad::{ONNX_VAD_ID, OnnxVadBackend, THRESHOLD_VAD_ID, ThresholdVadBackend};

/// The `kind` of a backend entry served by a self-hosted OpenAI-compatible
/// audio server, by URL (Voice-Backend-System.md § Self-Hosted Server Backends).
pub const OPENAI_AUDIO_HTTP_KIND: &str = "openai-audio-http";
/// The configuration `kind` of a full voice-dialogue backend that speaks the
/// talker's Realtime-subset WebSocket protocol.
pub const REALTIME_WS_KIND: &str = "realtime-ws";

/// Errors from the voice processing pipeline.
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error("Audio recording error: {0}")]
    Recording(String),
    #[error("Transcription error: {0}")]
    Transcription(String),
    #[error("Model error: {0}")]
    Model(String),
    #[error("Configuration error: {0}")]
    Config(String),
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, VoiceError>;

/// Create a DomainErrorCorrector populated from a SemanticIndex's vocabulary.
#[cfg(feature = "semantic-index")]
pub async fn corrector_from_index(
    index: &impl ah_semantic_index::SemanticIndex,
) -> Result<DomainErrorCorrector> {
    let vocab = index
        .vocabulary()
        .await
        .map_err(|e| VoiceError::Transcription(format!("Failed to load vocabulary: {e}")))?;
    Ok(DomainErrorCorrector::new(vocab))
}
