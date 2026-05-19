// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persistent voice-call session orchestration.
//!
//! This module is transport-neutral. Slack/Telegram calls, a WebRTC bridge, and
//! always-on desktop capture can all feed audio chunks into the same session and
//! consume the same assistant-audio events.

use crate::{
    AudioInput, AudioOutput, LeaderPhraseConfig, Result, VadBackend, VadClosedSegment, VadOptions,
    VadStream, VadStreamChunk, VoiceCorrectionOptions, VoiceError, VoicePipeline,
    VoicePipelineArtifacts, backend::TtsOptions, pipeline::BackendVoicePipeline,
    recorder::AudioRecorder,
};
use async_trait::async_trait;
use std::{collections::VecDeque, path::PathBuf, sync::Arc};

/// External source that opened a persistent voice call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum VoiceCallSource {
    AlwaysOn,
    #[default]
    WebRtcBridge,
    Slack,
    Telegram,
    Other(String),
}

/// Policy for recognizing user intent to end a persistent voice call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallEndPolicy {
    pub user_end_phrases: Vec<String>,
}

impl VoiceCallEndPolicy {
    /// Return whether the transcript contains a configured end phrase.
    pub fn user_requested_end(&self, text: &str) -> bool {
        let normalized = normalize_phrase(text);
        self.user_end_phrases
            .iter()
            .map(|phrase| normalize_phrase(phrase))
            .any(|phrase| !phrase.is_empty() && normalized.contains(&phrase))
    }
}

impl Default for VoiceCallEndPolicy {
    fn default() -> Self {
        Self {
            user_end_phrases: vec![
                "end call".to_string(),
                "hang up".to_string(),
                "goodbye".to_string(),
                "that is all".to_string(),
                "that's all".to_string(),
                "conversation complete".to_string(),
            ],
        }
    }
}

/// Runtime options for one persistent voice call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceCallOptions {
    pub source: VoiceCallSource,
    pub vad: VadOptions,
    pub correction: VoiceCorrectionOptions,
    pub required_leader_on_first_turn: Option<LeaderPhraseConfig>,
    pub tts: TtsOptions,
    pub artifact_dir: Option<PathBuf>,
    pub end_policy: VoiceCallEndPolicy,
}

/// One audio chunk sent over a persistent voice call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallAudioChunk {
    pub wav_audio: Vec<u8>,
    pub sequence: Option<u64>,
    pub end_of_input: bool,
}

impl VoiceCallAudioChunk {
    pub fn wav(wav_audio: impl Into<Vec<u8>>) -> Self {
        Self {
            wav_audio: wav_audio.into(),
            sequence: None,
            end_of_input: false,
        }
    }

    pub fn end(mut self) -> Self {
        self.end_of_input = true;
        self
    }
}

/// User turn delivered to the manager-side responder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallTurnInput {
    pub call_id: String,
    pub turn_index: u64,
    pub source: VoiceCallSource,
    pub transcript: String,
    pub corrected_transcript: String,
    pub command_text: String,
    pub user_requested_end: bool,
}

/// Text response returned by the manager-side responder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallAgentReply {
    pub text: String,
    pub end_call: bool,
}

impl VoiceCallAgentReply {
    pub fn continuing(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            end_call: false,
        }
    }

    pub fn ending(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            end_call: true,
        }
    }
}

/// Pluggable manager-agent side of a persistent voice call.
#[async_trait]
pub trait VoiceCallResponder: Send {
    async fn respond(&mut self, turn: VoiceCallTurnInput) -> Result<VoiceCallAgentReply>;
}

#[async_trait]
impl<T> VoiceCallResponder for Box<T>
where
    T: VoiceCallResponder + ?Sized,
{
    async fn respond(&mut self, turn: VoiceCallTurnInput) -> Result<VoiceCallAgentReply> {
        self.as_mut().respond(turn).await
    }
}

/// Deterministic responder for tests and mock-call harnesses.
#[derive(Debug, Clone)]
pub struct ScriptedVoiceCallResponder {
    replies: VecDeque<VoiceCallAgentReply>,
}

impl ScriptedVoiceCallResponder {
    pub fn new(replies: impl IntoIterator<Item = VoiceCallAgentReply>) -> Self {
        Self {
            replies: replies.into_iter().collect(),
        }
    }
}

#[async_trait]
impl VoiceCallResponder for ScriptedVoiceCallResponder {
    async fn respond(&mut self, _turn: VoiceCallTurnInput) -> Result<VoiceCallAgentReply> {
        self.replies.pop_front().ok_or_else(|| {
            VoiceError::Transcription("scripted voice-call responder is out of replies".to_string())
        })
    }
}

/// Why a persistent voice call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCallEndReason {
    ClientClosed,
    UserRequested,
    AgentCompleted,
    IdleTimeout,
    MaxDuration,
    TransportReconnectFailed,
    TransportLost,
}

/// Stable state snapshot for transport adapters and REST bridges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallState {
    pub call_id: String,
    pub next_sequence: u64,
    pub completed_turns: u64,
    pub closed: bool,
    pub terminal_reason: Option<VoiceCallEndReason>,
}

/// Event emitted by a persistent voice call session.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceCallEvent {
    UserTurn(VoiceCallUserTurnEvent),
    AssistantAudio(VoiceCallAssistantAudioEvent),
    Ended(VoiceCallEndedEvent),
}

/// A finalized user utterance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallUserTurnEvent {
    pub call_id: String,
    pub turn_index: u64,
    pub source: VoiceCallSource,
    pub transcript: String,
    pub corrected_transcript: String,
    pub command_text: String,
    pub audio_bytes: usize,
    pub audio_blake3: String,
    pub sample_rate_hz: u32,
    pub user_requested_end: bool,
    pub artifact_ids: Vec<String>,
}

/// Assistant speech synthesized for the call transport to play or forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallAssistantAudioEvent {
    pub call_id: String,
    pub turn_index: u64,
    pub text: String,
    pub audio: AudioOutput,
    pub artifact_ids: Vec<String>,
}

/// Terminal event for a call session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallEndedEvent {
    pub call_id: String,
    pub reason: VoiceCallEndReason,
    pub completed_turns: u64,
}

/// Transport-neutral persistent voice call.
pub struct VoiceCallSession<R> {
    call_id: String,
    pipeline: BackendVoicePipeline,
    vad_backend: Arc<dyn VadBackend>,
    vad_stream: Option<Box<dyn VadStream>>,
    responder: R,
    options: VoiceCallOptions,
    sample_rate_hz: Option<u32>,
    next_chunk_sequence: u64,
    next_turn_index: u64,
    closed: bool,
    terminal_reason: Option<VoiceCallEndReason>,
}

impl<R> VoiceCallSession<R>
where
    R: VoiceCallResponder,
{
    pub fn new(
        call_id: impl Into<String>,
        pipeline: BackendVoicePipeline,
        vad_backend: Arc<dyn VadBackend>,
        responder: R,
        options: VoiceCallOptions,
    ) -> Self {
        Self {
            call_id: call_id.into(),
            pipeline,
            vad_backend,
            vad_stream: None,
            responder,
            options,
            sample_rate_hz: None,
            next_chunk_sequence: 0,
            next_turn_index: 1,
            closed: false,
            terminal_reason: None,
        }
    }

    /// Push one WAV chunk into the call. Any completed utterances are delivered
    /// to the responder immediately, and assistant audio is emitted in order.
    pub async fn push_chunk(&mut self, chunk: VoiceCallAudioChunk) -> Result<Vec<VoiceCallEvent>> {
        if self.closed {
            return Err(VoiceError::Recording(format!(
                "voice call {} is already closed",
                self.call_id
            )));
        }
        let actual_sequence = chunk.sequence.unwrap_or(self.next_chunk_sequence);
        if actual_sequence != self.next_chunk_sequence {
            return Err(VoiceError::Recording(format!(
                "voice call chunk sequence mismatch: expected {}, got {}",
                self.next_chunk_sequence, actual_sequence
            )));
        }

        let (samples, sample_rate_hz) = AudioRecorder::decode_wav(&chunk.wav_audio)?;
        if samples.is_empty() {
            return Err(VoiceError::Recording(
                "voice call chunk contains no samples".to_string(),
            ));
        }
        self.ensure_vad_stream(sample_rate_hz)?;

        let stream = self.vad_stream.as_mut().ok_or_else(|| {
            VoiceError::Recording("voice call VAD stream is not initialized".to_string())
        })?;
        let output = stream.push_chunk(VadStreamChunk {
            samples,
            sample_rate_hz,
            sequence: actual_sequence,
            end_of_input: chunk.end_of_input,
        })?;
        self.next_chunk_sequence = output.next_sequence;
        let mut events = self.process_closed_segments(output.closed_segments).await?;
        if chunk.end_of_input && !self.closed {
            events.extend(self.finish(VoiceCallEndReason::ClientClosed).await?);
        }
        Ok(events)
    }

    /// Finish the call and close any open utterance before emitting the terminal
    /// event.
    pub async fn finish(&mut self, reason: VoiceCallEndReason) -> Result<Vec<VoiceCallEvent>> {
        if self.closed {
            return Ok(Vec::new());
        }

        let mut events = if let Some(stream) = self.vad_stream.as_mut() {
            let output = stream.finish()?;
            self.process_closed_segments(output.closed_segments).await?
        } else {
            Vec::new()
        };
        if !self.closed {
            self.closed = true;
            self.terminal_reason = Some(reason);
            events.push(VoiceCallEvent::Ended(VoiceCallEndedEvent {
                call_id: self.call_id.clone(),
                reason,
                completed_turns: self.next_turn_index.saturating_sub(1),
            }));
        }
        Ok(events)
    }

    /// Close the call immediately without flushing an open VAD utterance.
    ///
    /// Transport adapters use this for terminal conditions such as timeout or
    /// transport loss, where the externally observed terminal reason must not be
    /// replaced by a responder-driven end reason from partially received audio.
    pub fn terminate(&mut self, reason: VoiceCallEndReason) -> Vec<VoiceCallEvent> {
        if self.closed {
            return Vec::new();
        }
        self.closed = true;
        self.terminal_reason = Some(reason);
        vec![VoiceCallEvent::Ended(VoiceCallEndedEvent {
            call_id: self.call_id.clone(),
            reason,
            completed_turns: self.next_turn_index.saturating_sub(1),
        })]
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn state(&self) -> VoiceCallState {
        VoiceCallState {
            call_id: self.call_id.clone(),
            next_sequence: self.next_chunk_sequence,
            completed_turns: self.next_turn_index.saturating_sub(1),
            closed: self.closed,
            terminal_reason: self.terminal_reason,
        }
    }

    pub fn next_sequence(&self) -> u64 {
        self.next_chunk_sequence
    }

    pub fn completed_turns(&self) -> u64 {
        self.next_turn_index.saturating_sub(1)
    }

    pub fn terminal_reason(&self) -> Option<VoiceCallEndReason> {
        self.terminal_reason
    }

    fn ensure_vad_stream(&mut self, sample_rate_hz: u32) -> Result<()> {
        if let Some(existing) = self.sample_rate_hz {
            if existing != sample_rate_hz {
                return Err(VoiceError::Recording(format!(
                    "voice call sample rate changed from {existing} to {sample_rate_hz}"
                )));
            }
            return Ok(());
        }

        self.vad_stream =
            Some(self.vad_backend.start_stream(sample_rate_hz, self.options.vad.clone())?);
        self.sample_rate_hz = Some(sample_rate_hz);
        Ok(())
    }

    async fn process_closed_segments(
        &mut self,
        segments: Vec<VadClosedSegment>,
    ) -> Result<Vec<VoiceCallEvent>> {
        let mut events = Vec::new();
        for segment in segments {
            if self.closed {
                break;
            }

            let turn_index = self.next_turn_index;
            self.next_turn_index += 1;
            let wav_audio = AudioRecorder::encode_wav(&segment.samples, segment.sample_rate_hz)?;
            let pipeline_output = self
                .pipeline
                .transcribe_prompt(
                    AudioInput::wav(wav_audio.clone()),
                    crate::VoicePipelineOptions {
                        correction: self.options.correction.clone(),
                        required_leader: (turn_index == 1)
                            .then(|| self.options.required_leader_on_first_turn.clone())
                            .flatten(),
                        artifact_dir: self.options.artifact_dir.clone(),
                        ..crate::VoicePipelineOptions::default()
                    },
                )
                .await?;
            let command_text = pipeline_output
                .command_text
                .clone()
                .unwrap_or_else(|| pipeline_output.corrected_transcript.clone());
            let user_requested_end = self.options.end_policy.user_requested_end(&command_text);
            let mut user_artifacts = Vec::new();
            collect_artifact_ids(&pipeline_output.artifacts, &mut user_artifacts);
            let user_turn = VoiceCallTurnInput {
                call_id: self.call_id.clone(),
                turn_index,
                source: self.options.source.clone(),
                transcript: pipeline_output.transcript.text.clone(),
                corrected_transcript: pipeline_output.corrected_transcript.clone(),
                command_text: command_text.clone(),
                user_requested_end,
            };
            events.push(VoiceCallEvent::UserTurn(VoiceCallUserTurnEvent {
                call_id: self.call_id.clone(),
                turn_index,
                source: self.options.source.clone(),
                transcript: pipeline_output.transcript.text,
                corrected_transcript: pipeline_output.corrected_transcript,
                command_text,
                audio_bytes: wav_audio.len(),
                audio_blake3: blake3::hash(&wav_audio).to_hex().to_string(),
                sample_rate_hz: segment.sample_rate_hz,
                user_requested_end,
                artifact_ids: user_artifacts,
            }));

            let reply = self.responder.respond(user_turn).await?;
            let (audio, tts_artifacts) = self
                .pipeline
                .synthesize_response(
                    &reply.text,
                    self.options.tts.clone(),
                    self.options.artifact_dir.clone(),
                )
                .await?;
            let mut assistant_artifacts = Vec::new();
            collect_artifact_ids(&tts_artifacts, &mut assistant_artifacts);
            events.push(VoiceCallEvent::AssistantAudio(
                VoiceCallAssistantAudioEvent {
                    call_id: self.call_id.clone(),
                    turn_index,
                    text: reply.text,
                    audio,
                    artifact_ids: assistant_artifacts,
                },
            ));

            if user_requested_end || reply.end_call {
                self.closed = true;
                self.terminal_reason = Some(if user_requested_end {
                    VoiceCallEndReason::UserRequested
                } else {
                    VoiceCallEndReason::AgentCompleted
                });
                events.push(VoiceCallEvent::Ended(VoiceCallEndedEvent {
                    call_id: self.call_id.clone(),
                    reason: self.terminal_reason.expect("terminal reason set"),
                    completed_turns: self.next_turn_index.saturating_sub(1),
                }));
            }
        }
        Ok(events)
    }
}

fn collect_artifact_ids(artifacts: &VoicePipelineArtifacts, out: &mut Vec<String>) {
    out.extend(artifacts.input_audio_id.iter().cloned());
    out.extend(artifacts.turn_metadata_id.iter().cloned());
    out.extend(artifacts.tts_audio_ids.iter().cloned());
}

fn normalize_phrase(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AsrBackend, AsrCapabilities, BackendAvailability, FixtureTtsBackend, FixtureVadBackend,
        Transcript, TranscriptSegment, TranscriptTiming, backend::AsrOptions,
    };
    use async_trait::async_trait;
    use std::sync::Mutex;

    const SAMPLE_RATE: u32 = 16_000;

    #[derive(Debug)]
    struct QueuedAsrBackend {
        transcripts: Mutex<VecDeque<String>>,
    }

    impl QueuedAsrBackend {
        fn new(transcripts: impl IntoIterator<Item = &'static str>) -> Self {
            Self {
                transcripts: Mutex::new(transcripts.into_iter().map(str::to_string).collect()),
            }
        }
    }

    #[async_trait]
    impl AsrBackend for QueuedAsrBackend {
        fn id(&self) -> &str {
            "queued-asr"
        }

        fn capabilities(&self) -> AsrCapabilities {
            AsrCapabilities {
                backend_id: self.id().to_string(),
                languages: vec!["en".to_string()],
                streaming: false,
                segment_timestamps: true,
                word_timestamps: false,
                confidence: true,
                requires_model: false,
                deterministic: true,
            }
        }

        fn availability(&self) -> BackendAvailability {
            BackendAvailability::Available
        }

        async fn transcribe(&self, _input: AudioInput, _options: AsrOptions) -> Result<Transcript> {
            let text =
                self.transcripts.lock().expect("transcript queue lock").pop_front().ok_or_else(
                    || VoiceError::Transcription("transcript queue empty".to_string()),
                )?;
            Ok(Transcript {
                text: text.clone(),
                segments: vec![TranscriptSegment {
                    text,
                    start_ms: Some(0),
                    end_ms: Some(1_000),
                    language: Some("en".to_string()),
                    confidence: Some(1.0),
                }],
                language: Some("en".to_string()),
                confidence: Some(1.0),
                timing: TranscriptTiming {
                    audio_duration_ms: Some(1_000),
                    processing_duration_ms: Some(1),
                },
                backend_id: self.id().to_string(),
            })
        }
    }

    #[tokio::test]
    async fn persistent_call_streams_user_turns_to_responder_and_returns_audio() {
        let pipeline = BackendVoicePipeline::new(
            "call-test",
            Arc::new(QueuedAsrBackend::new([
                "Harbor please draft dashboard smoke test",
                "please start it",
            ])),
            Some(Arc::new(FixtureTtsBackend::default())),
            None,
        );
        let responder = ScriptedVoiceCallResponder::new([
            VoiceCallAgentReply::continuing("I will draft it. Please confirm."),
            VoiceCallAgentReply::ending("Confirmed. Starting now."),
        ]);
        let mut call = VoiceCallSession::new(
            "call-1",
            pipeline,
            Arc::new(FixtureVadBackend::default()),
            responder,
            VoiceCallOptions {
                source: VoiceCallSource::AlwaysOn,
                vad: VadOptions {
                    threshold: 0.02,
                    silence_timeout_ms: 20,
                    ..VadOptions::default()
                },
                required_leader_on_first_turn: Some(LeaderPhraseConfig::default()),
                ..VoiceCallOptions::default()
            },
        );

        assert!(
            call.push_chunk(VoiceCallAudioChunk::wav(wav_bytes(1_600, 0.25)))
                .await
                .expect("voiced chunk")
                .is_empty()
        );
        let first_turn = call
            .push_chunk(VoiceCallAudioChunk::wav(wav_bytes(800, 0.0)))
            .await
            .expect("first silence closes segment");
        assert_eq!(first_turn.len(), 2);
        match &first_turn[0] {
            VoiceCallEvent::UserTurn(event) => {
                assert_eq!(event.command_text, "draft dashboard smoke test");
                assert_eq!(event.source, VoiceCallSource::AlwaysOn);
                assert!(!event.user_requested_end);
            }
            other => panic!("expected user turn, got {other:?}"),
        }
        match &first_turn[1] {
            VoiceCallEvent::AssistantAudio(event) => {
                assert_eq!(event.text, "I will draft it. Please confirm.");
                assert!(!event.audio.data.is_empty());
            }
            other => panic!("expected assistant audio, got {other:?}"),
        }

        assert!(
            call.push_chunk(VoiceCallAudioChunk::wav(wav_bytes(1_600, 0.25)))
                .await
                .expect("second voiced chunk")
                .is_empty()
        );
        let second_turn = call
            .push_chunk(VoiceCallAudioChunk::wav(wav_bytes(800, 0.0)))
            .await
            .expect("second silence closes segment");
        assert_eq!(second_turn.len(), 3);
        assert!(matches!(
            second_turn[2],
            VoiceCallEvent::Ended(VoiceCallEndedEvent {
                reason: VoiceCallEndReason::AgentCompleted,
                completed_turns: 2,
                ..
            })
        ));
        assert!(call.is_closed());
        let state = call.state();
        assert_eq!(state.next_sequence, 4);
        assert_eq!(state.completed_turns, 2);
        assert!(state.closed);
        assert_eq!(
            state.terminal_reason,
            Some(VoiceCallEndReason::AgentCompleted)
        );
    }

    #[tokio::test]
    async fn persistent_call_user_end_phrase_closes_after_reply() {
        let pipeline = BackendVoicePipeline::new(
            "call-test",
            Arc::new(QueuedAsrBackend::new(["that is all"])),
            Some(Arc::new(FixtureTtsBackend::default())),
            None,
        );
        let responder = ScriptedVoiceCallResponder::new([VoiceCallAgentReply::continuing(
            "I will end the call.",
        )]);
        let mut call = VoiceCallSession::new(
            "call-2",
            pipeline,
            Arc::new(FixtureVadBackend::default()),
            responder,
            VoiceCallOptions {
                vad: VadOptions {
                    threshold: 0.02,
                    silence_timeout_ms: 20,
                    ..VadOptions::default()
                },
                ..VoiceCallOptions::default()
            },
        );

        call.push_chunk(VoiceCallAudioChunk::wav(wav_bytes(1_600, 0.25)))
            .await
            .expect("voiced");
        let events = call
            .push_chunk(VoiceCallAudioChunk::wav(wav_bytes(800, 0.0)))
            .await
            .expect("silence closes");
        assert_eq!(events.len(), 3);
        assert!(matches!(
            events[0],
            VoiceCallEvent::UserTurn(VoiceCallUserTurnEvent {
                user_requested_end: true,
                ..
            })
        ));
        assert!(matches!(
            events[2],
            VoiceCallEvent::Ended(VoiceCallEndedEvent {
                reason: VoiceCallEndReason::UserRequested,
                completed_turns: 1,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn persistent_call_rejects_duplicate_chunk_without_duplicate_turn() {
        let pipeline = BackendVoicePipeline::new(
            "call-test",
            Arc::new(QueuedAsrBackend::new(["Harbor please draft it"])),
            Some(Arc::new(FixtureTtsBackend::default())),
            None,
        );
        let responder =
            ScriptedVoiceCallResponder::new([VoiceCallAgentReply::continuing("Drafted.")]);
        let mut call = VoiceCallSession::new(
            "call-3",
            pipeline,
            Arc::new(FixtureVadBackend::default()),
            responder,
            VoiceCallOptions {
                vad: VadOptions {
                    threshold: 0.02,
                    silence_timeout_ms: 20,
                    ..VadOptions::default()
                },
                required_leader_on_first_turn: Some(LeaderPhraseConfig::default()),
                ..VoiceCallOptions::default()
            },
        );

        call.push_chunk(VoiceCallAudioChunk {
            wav_audio: wav_bytes(1_600, 0.25),
            sequence: Some(0),
            end_of_input: false,
        })
        .await
        .expect("voiced");
        let events = call
            .push_chunk(VoiceCallAudioChunk {
                wav_audio: wav_bytes(800, 0.0),
                sequence: Some(1),
                end_of_input: false,
            })
            .await
            .expect("silence closes");
        assert_eq!(events.len(), 2);
        assert_eq!(call.completed_turns(), 1);
        assert_eq!(call.next_sequence(), 2);

        let err = call
            .push_chunk(VoiceCallAudioChunk {
                wav_audio: wav_bytes(800, 0.0),
                sequence: Some(1),
                end_of_input: false,
            })
            .await
            .expect_err("duplicate sequence rejected");
        assert!(
            err.to_string().contains("expected 2, got 1"),
            "unexpected error: {err}"
        );
        assert_eq!(call.completed_turns(), 1);
        assert_eq!(call.next_sequence(), 2);
    }

    #[tokio::test]
    async fn persistent_call_terminate_preserves_external_reason_with_open_utterance() {
        let pipeline = BackendVoicePipeline::new(
            "call-test",
            Arc::new(QueuedAsrBackend::new(["Harbor please draft it"])),
            Some(Arc::new(FixtureTtsBackend::default())),
            None,
        );
        let responder = ScriptedVoiceCallResponder::new([VoiceCallAgentReply::ending("Done.")]);
        let mut call = VoiceCallSession::new(
            "call-4",
            pipeline,
            Arc::new(FixtureVadBackend::default()),
            responder,
            VoiceCallOptions {
                vad: VadOptions {
                    threshold: 0.02,
                    silence_timeout_ms: 20,
                    ..VadOptions::default()
                },
                ..VoiceCallOptions::default()
            },
        );

        call.push_chunk(VoiceCallAudioChunk {
            wav_audio: wav_bytes(1_600, 0.25),
            sequence: Some(0),
            end_of_input: false,
        })
        .await
        .expect("voiced");
        let events = call.terminate(VoiceCallEndReason::IdleTimeout);

        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            VoiceCallEvent::Ended(VoiceCallEndedEvent {
                reason: VoiceCallEndReason::IdleTimeout,
                completed_turns: 0,
                ..
            })
        ));
        assert_eq!(call.next_sequence(), 1);
        assert_eq!(call.completed_turns(), 0);
        assert_eq!(
            call.terminal_reason(),
            Some(VoiceCallEndReason::IdleTimeout)
        );
    }

    #[test]
    fn call_end_reason_state_covers_vmc4_terminal_reasons() {
        let reasons = [
            VoiceCallEndReason::ClientClosed,
            VoiceCallEndReason::UserRequested,
            VoiceCallEndReason::AgentCompleted,
            VoiceCallEndReason::IdleTimeout,
            VoiceCallEndReason::MaxDuration,
            VoiceCallEndReason::TransportReconnectFailed,
            VoiceCallEndReason::TransportLost,
        ];
        assert_eq!(reasons.len(), 7);
    }

    fn wav_bytes(samples: usize, amplitude: f32) -> Vec<u8> {
        let sample_data = (0..samples)
            .map(|index| {
                let phase = (index as f32 / SAMPLE_RATE as f32) * 440.0 * std::f32::consts::TAU;
                phase.sin() * amplitude
            })
            .collect::<Vec<_>>();
        AudioRecorder::encode_wav(&sample_data, SAMPLE_RATE).expect("wav")
    }
}
