// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Backend contracts for local voice processing.

use crate::Result;
use crate::leader::{LeaderPhraseConfig, LeaderPhraseResult};
use crate::privacy::VoicePrivacyConfig;
use crate::transcript::Transcript;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Audio container or sample representation understood by voice backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    /// WAV container.
    Wav,
    /// Raw 32-bit floating point PCM samples.
    PcmF32,
    /// Raw signed 16-bit integer PCM samples.
    PcmI16,
}

/// Audio input passed to ASR and VAD backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInput {
    /// Audio bytes in the declared format.
    pub data: Vec<u8>,
    /// Audio format.
    pub format: AudioFormat,
    /// Sample rate when known without decoding the container.
    pub sample_rate_hz: Option<u32>,
    /// Channel count when known without decoding the container.
    pub channels: Option<u16>,
    /// Deterministic fixture id used by fixture backends and contract tests.
    pub fixture_id: Option<String>,
}

impl AudioInput {
    /// Build WAV audio input.
    pub fn wav(data: impl Into<Vec<u8>>) -> Self {
        Self {
            data: data.into(),
            format: AudioFormat::Wav,
            sample_rate_hz: None,
            channels: None,
            fixture_id: None,
        }
    }

    /// Attach a fixture id to this input.
    pub fn with_fixture_id(mut self, fixture_id: impl Into<String>) -> Self {
        self.fixture_id = Some(fixture_id.into());
        self
    }
}

/// Audio returned by TTS backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioOutput {
    /// Audio bytes in the declared format.
    pub data: Vec<u8>,
    /// Audio format.
    pub format: AudioFormat,
    /// Output sample rate.
    pub sample_rate_hz: u32,
    /// Output channel count.
    pub channels: u16,
    /// Audio duration in milliseconds.
    pub duration_ms: u64,
    /// Backend id that produced this audio.
    pub backend_id: String,
}

/// ASR backend capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrCapabilities {
    pub backend_id: String,
    pub languages: Vec<String>,
    pub streaming: bool,
    pub segment_timestamps: bool,
    pub word_timestamps: bool,
    pub confidence: bool,
    pub requires_model: bool,
    pub deterministic: bool,
}

/// TTS backend capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtsCapabilities {
    pub backend_id: String,
    pub voices: Vec<String>,
    pub output_formats: Vec<AudioFormat>,
    pub requires_model: bool,
    pub deterministic: bool,
}

/// Runtime availability for a backend or configured voice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BackendAvailability {
    Available,
    Unavailable { reason: String },
}

impl BackendAvailability {
    /// Return whether the backend is available for immediate use.
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }
}

/// A configured TTS voice with runtime availability metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsVoiceInfo {
    pub backend_id: String,
    pub voice_id: Option<String>,
    pub name: String,
    pub language: Option<String>,
    pub availability: BackendAvailability,
    pub requires_model: bool,
    pub deterministic: bool,
}

/// VAD backend capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VadCapabilities {
    pub backend_id: String,
    pub streaming: bool,
    pub segment_timestamps: bool,
    pub confidence: bool,
    pub requires_model: bool,
    pub deterministic: bool,
}

/// Pipeline capabilities for composed voice workflows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoicePipelineCapabilities {
    pub pipeline_id: String,
    pub asr_backend_id: String,
    pub tts_backend_id: Option<String>,
    pub vad_backend_id: Option<String>,
}

/// ASR options common to local backends.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AsrOptions {
    pub language: Option<String>,
    pub prompt: Option<String>,
}

/// Streaming ASR options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrStreamOptions {
    pub language: Option<String>,
    pub prompt: Option<String>,
    pub max_buffered_chunks: usize,
    pub max_buffered_audio_bytes: usize,
}

impl Default for AsrStreamOptions {
    fn default() -> Self {
        Self {
            language: None,
            prompt: None,
            max_buffered_chunks: 4,
            max_buffered_audio_bytes: 1024 * 1024,
        }
    }
}

/// TTS options common to local backends.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TtsOptions {
    pub voice: Option<String>,
    pub sample_rate_hz: Option<u32>,
}

/// VAD options common to local backends.
#[derive(Debug, Clone, PartialEq)]
pub struct VadOptions {
    pub threshold: f32,
    pub min_speech_ms: u64,
    pub pre_roll_ms: u64,
    pub post_roll_ms: u64,
    pub silence_timeout_ms: u64,
    pub max_segment_ms: u64,
}

impl Default for VadOptions {
    fn default() -> Self {
        Self {
            threshold: 0.01,
            min_speech_ms: 0,
            pre_roll_ms: 0,
            post_roll_ms: 0,
            silence_timeout_ms: 250,
            max_segment_ms: 60_000,
        }
    }
}

/// A speech segment detected by VAD.
#[derive(Debug, Clone, PartialEq)]
pub struct VadSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub confidence: Option<f32>,
}

/// VAD result.
#[derive(Debug, Clone, PartialEq)]
pub struct VadResult {
    pub backend_id: String,
    pub speech_detected: bool,
    pub segments: Vec<VadSegment>,
    pub audio_duration_ms: u64,
}

/// One decoded audio chunk passed to a streaming VAD session.
#[derive(Debug, Clone, PartialEq)]
pub struct VadStreamChunk {
    pub samples: Vec<f32>,
    pub sample_rate_hz: u32,
    pub sequence: u64,
    pub end_of_input: bool,
}

/// Why a streaming VAD segment was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VadSegmentEndReason {
    SilenceTimeout,
    MaxDuration,
    EndOfInput,
}

/// Evidence emitted with each streaming VAD segment decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VadSegmentEvidence {
    pub threshold: String,
    pub speech_samples: usize,
    pub pre_roll_samples: usize,
    pub post_roll_samples: usize,
    pub trailing_silence_samples: usize,
    pub min_speech_samples: usize,
    pub silence_timeout_samples: usize,
    pub max_segment_samples: usize,
}

/// A speech segment closed by a streaming VAD session.
#[derive(Debug, Clone, PartialEq)]
pub struct VadClosedSegment {
    pub segment: VadSegment,
    pub samples: Vec<f32>,
    pub sample_rate_hz: u32,
    pub audio_start_sample: usize,
    pub audio_end_sample: usize,
    pub speech_start_sample: usize,
    pub speech_end_sample: usize,
    pub peak_amplitude: f32,
    pub reason: VadSegmentEndReason,
    pub evidence: VadSegmentEvidence,
}

/// A rejected candidate segment, usually a short false start.
#[derive(Debug, Clone, PartialEq)]
pub struct VadDiscardedSegment {
    pub speech_start_sample: usize,
    pub speech_end_sample: usize,
    pub speech_samples: usize,
    pub reason: String,
    pub evidence: VadSegmentEvidence,
}

/// Streaming VAD output for one pushed chunk.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VadStreamOutput {
    pub backend_id: String,
    pub sequence: u64,
    pub next_sequence: u64,
    pub open_segment: bool,
    pub closed_segments: Vec<VadClosedSegment>,
    pub discarded_segments: Vec<VadDiscardedSegment>,
}

/// Streaming ASR transcript event with stable ordering metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct AsrStreamTranscriptEvent {
    pub sequence: u64,
    pub event_index: u64,
    pub transcript: Transcript,
}

/// Streaming ASR event.
#[derive(Debug, Clone, PartialEq)]
pub enum AsrStreamEvent {
    Partial(AsrStreamTranscriptEvent),
    Final(AsrStreamTranscriptEvent),
}

impl AsrStreamEvent {
    /// Return the input chunk sequence that produced this event.
    pub fn sequence(&self) -> u64 {
        match self {
            Self::Partial(event) | Self::Final(event) => event.sequence,
        }
    }

    /// Return the monotonically increasing stream event index.
    pub fn event_index(&self) -> u64 {
        match self {
            Self::Partial(event) | Self::Final(event) => event.event_index,
        }
    }

    /// Return the transcript carried by this event.
    pub fn transcript(&self) -> &Transcript {
        match self {
            Self::Partial(event) | Self::Final(event) => &event.transcript,
        }
    }

    /// Return whether this event is final.
    pub fn is_final(&self) -> bool {
        matches!(self, Self::Final(_))
    }
}

/// Input options for a composed voice pipeline turn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoicePipelineOptions {
    pub asr: AsrOptions,
    pub vad: VadOptions,
    pub correction: VoiceCorrectionOptions,
    pub required_leader: Option<LeaderPhraseConfig>,
    pub artifact_dir: Option<PathBuf>,
    pub privacy: VoicePrivacyConfig,
}

/// Domain correction settings for a composed voice pipeline turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceCorrectionOptions {
    pub vocabulary: Vec<String>,
    pub known_corrections: Vec<(String, String)>,
}

/// Output from a composed voice pipeline turn.
#[derive(Debug, Clone, PartialEq)]
pub struct VoicePipelineOutput {
    pub transcript: Transcript,
    pub corrected_transcript: String,
    pub command_text: Option<String>,
    pub leader: Option<LeaderPhraseResult>,
    pub vad: Option<VadResult>,
    pub artifacts: VoicePipelineArtifacts,
}

/// Persisted artifact identifiers emitted by a composed voice pipeline turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoicePipelineArtifacts {
    pub input_audio_id: Option<String>,
    pub turn_metadata_id: Option<String>,
    pub tts_audio_ids: Vec<String>,
}

/// Speech-to-text backend.
#[async_trait]
pub trait AsrBackend: Send + Sync {
    /// Stable backend id.
    fn id(&self) -> &str;

    /// Backend capability declaration.
    fn capabilities(&self) -> AsrCapabilities;

    /// Runtime availability without loading model weights. Model-backed
    /// backends should return structured unavailable metadata when runtime or
    /// model files are missing.
    fn availability(&self) -> BackendAvailability {
        BackendAvailability::Available
    }

    /// Transcribe one complete audio input.
    async fn transcribe(&self, input: AudioInput, options: AsrOptions) -> Result<Transcript>;
}

/// Streaming speech-to-text backend.
#[async_trait]
pub trait StreamingAsrBackend: AsrBackend {
    /// Start a bounded streaming ASR session.
    async fn start_stream(&self, options: AsrStreamOptions) -> Result<Box<dyn AsrStream>>;
}

/// A streaming ASR session.
#[async_trait]
pub trait AsrStream: Send {
    /// Push one audio chunk and return any transcript events emitted by the
    /// backend for that chunk.
    async fn push_audio(&mut self, input: AudioInput) -> Result<Vec<AsrStreamEvent>>;

    /// Finish the stream and return final transcript events.
    async fn finish(&mut self) -> Result<Vec<AsrStreamEvent>>;

    /// Cancel the stream. Implementations must release buffered audio and make
    /// later push/finish calls fail deterministically.
    async fn cancel(&mut self) -> Result<()>;
}

/// Text-to-speech backend.
#[async_trait]
pub trait TtsBackend: Send + Sync {
    /// Stable backend id.
    fn id(&self) -> &str;

    /// Backend capability declaration.
    fn capabilities(&self) -> TtsCapabilities;

    /// Runtime availability without synthesizing audio or touching audio
    /// hardware. Model-backed backends should return structured unavailable
    /// metadata here when binaries or model files are missing.
    fn availability(&self) -> BackendAvailability {
        BackendAvailability::Available
    }

    /// Configured voices exposed by this backend.
    fn voices(&self) -> Vec<TtsVoiceInfo> {
        let capabilities = self.capabilities();
        capabilities
            .voices
            .iter()
            .map(|voice| TtsVoiceInfo {
                backend_id: capabilities.backend_id.clone(),
                voice_id: Some(voice.clone()),
                name: voice.clone(),
                language: None,
                availability: self.availability(),
                requires_model: capabilities.requires_model,
                deterministic: capabilities.deterministic,
            })
            .collect()
    }

    /// Synthesize text into audio.
    async fn synthesize(&self, text: &str, options: TtsOptions) -> Result<AudioOutput>;
}

/// Voice activity detection backend.
#[async_trait]
pub trait VadBackend: Send + Sync {
    /// Stable backend id.
    fn id(&self) -> &str;

    /// Backend capability declaration.
    fn capabilities(&self) -> VadCapabilities;

    /// Runtime availability without loading model weights.
    fn availability(&self) -> BackendAvailability {
        BackendAvailability::Available
    }

    /// Detect speech segments in a complete audio input.
    async fn detect(&self, input: AudioInput, options: VadOptions) -> Result<VadResult>;

    /// Start a streaming VAD session for decoded audio chunks.
    fn start_stream(&self, sample_rate_hz: u32, options: VadOptions) -> Result<Box<dyn VadStream>>;
}

/// A streaming VAD session.
pub trait VadStream: Send + Sync {
    /// Push one decoded audio chunk and return any segment decisions.
    fn push_chunk(&mut self, chunk: VadStreamChunk) -> Result<VadStreamOutput>;

    /// Finish the stream and close any open segment.
    fn finish(&mut self) -> Result<VadStreamOutput>;
}

/// Composed voice pipeline contract.
#[async_trait]
pub trait VoicePipeline: Send + Sync {
    /// Stable pipeline id.
    fn id(&self) -> &str;

    /// Pipeline capability declaration.
    fn capabilities(&self) -> VoicePipelineCapabilities;

    /// Run one complete voice prompt through the configured pipeline.
    async fn transcribe_prompt(
        &self,
        input: AudioInput,
        options: VoicePipelineOptions,
    ) -> Result<VoicePipelineOutput>;
}

/// What a dialogue backend offers (Voice-Backend-System.md § Provider
/// contracts, `DialogueBackend`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DialogueCapabilities {
    pub backend_id: String,
    /// Whether the session takes the user's speech as PCM16 audio.
    pub audio_input: bool,
    /// Whether the session answers with audio.
    pub audio_output: bool,
    /// Whether the session takes typed user messages.
    pub text_input: bool,
    /// The sample rate of the PCM16 audio in both directions.
    pub sample_rate_hz: Option<u32>,
    /// The backend's conversation context, in tokens.
    pub context_tokens: Option<u64>,
}

/// Options for one dialogue session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DialogueSessionOptions {
    /// The system instructions the session starts with.
    pub instructions: Option<String>,
    /// The voice the assistant answers in.
    pub voice: Option<String>,
}

/// A reference to a stored audio artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioArtifactRef(pub String);

/// The unified event stream of a dialogue session (Voice-Backend-System.md).
#[derive(Debug, Clone, PartialEq)]
pub enum DialogueEvent {
    SessionStarted {
        backend_id: String,
    },
    UserTranscriptDelta {
        text: String,
    },
    UserTranscriptFinal {
        text: String,
        confidence: Option<f32>,
    },
    AssistantTextDelta {
        text: String,
    },
    AssistantTextFinal {
        text: String,
    },
    AssistantAudioStarted,
    /// One chunk of the assistant's speech: mono PCM16 little-endian.
    AssistantAudioDelta {
        pcm16: Vec<u8>,
        sample_rate_hz: u32,
    },
    AssistantAudioEnded {
        audio_ref: Option<AudioArtifactRef>,
    },
    ToolCallRequested {
        tool_name: String,
        arguments: serde_json::Value,
    },
    PermissionRequired {
        reason: String,
    },
    UsageLimitObserved {
        message: String,
        reset_hint: Option<String>,
    },
    BackendDegraded {
        reason: String,
    },
    SessionEnded,
}

/// One open dialogue session. Sends and reads are interleaved by the caller:
/// it sends the user's turn, then reads events until the response is done.
#[async_trait]
pub trait DialogueSession: Send {
    /// Appends the user's speech: mono PCM16 little-endian at the session's
    /// sample rate.
    async fn push_audio(&mut self, pcm16: &[u8]) -> Result<()>;
    /// Ends the user's spoken turn and asks for a response.
    async fn commit_audio(&mut self) -> Result<()>;
    /// Sends a typed user message and asks for a response.
    async fn send_text(&mut self, text: &str) -> Result<()>;
    /// Cancels the response in progress (barge-in).
    async fn cancel_response(&mut self) -> Result<()>;
    /// The next event, or `None` once the session has ended.
    async fn next_event(&mut self) -> Result<Option<DialogueEvent>>;
    /// Closes the session.
    async fn close(&mut self) -> Result<()>;
}

/// A full voice-dialogue backend (Voice-Backend-System.md).
#[async_trait]
pub trait DialogueBackend: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> DialogueCapabilities;
    /// Whether the backend can be used now, checked without the network.
    fn availability(&self) -> BackendAvailability;
    async fn open_session(
        &self,
        options: DialogueSessionOptions,
    ) -> Result<Box<dyn DialogueSession>>;
}
