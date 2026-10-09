// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VoiceChannel: CommunicationChannel implementation for voice interaction.
//!
//! Wraps the ah-voice recording and transcription pipeline as a communication
//! channel. Input: record → transcribe → correct → ChannelMessage. Output:
//! TTS (stubbed for future implementation).

#[cfg(not(feature = "local-whisper"))]
use crate::VoiceError;
use crate::correction::DomainErrorCorrector;

/// Voice channel for spoken interaction with Agent Harbor.
///
/// Primarily an input channel — the user speaks, and the system transcribes
/// and corrects the text. Output (TTS) is stubbed for future work.
pub struct VoiceChannel {
    #[cfg_attr(not(feature = "local-whisper"), allow(dead_code))]
    corrector: Option<DomainErrorCorrector>,
}

impl VoiceChannel {
    /// Create a new voice channel without domain correction.
    pub fn new() -> Self {
        Self { corrector: None }
    }

    /// Create a voice channel with domain correction vocabulary.
    pub fn with_corrector(corrector: DomainErrorCorrector) -> Self {
        Self {
            corrector: Some(corrector),
        }
    }

    /// Record audio, transcribe, and apply domain correction.
    /// Returns the corrected transcript as a string.
    pub fn receive_voice(&self, duration_secs: f32) -> crate::Result<String> {
        let recorder = crate::recorder::AudioRecorder::new();
        let wav_data = recorder.record_duration(duration_secs)?;

        // Transcription requires a model — check if available. Use whichever
        // model the installed package bundled (falling back to tiny for
        // developer builds that download into the per-user cache).
        let model_path =
            crate::model_manager::ensure_model(crate::model_manager::default_local_model())?;

        // We need the local-whisper feature for actual transcription
        #[cfg(feature = "local-whisper")]
        {
            use crate::transcription::TranscriptionProvider;
            let provider = crate::whisper_local::WhisperLocalProvider::new(&model_path)?;
            let raw_text = provider.transcribe(&wav_data)?;

            let corrected = if let Some(ref corrector) = self.corrector {
                corrector.correct(&raw_text)
            } else {
                raw_text
            };

            Ok(corrected)
        }

        #[cfg(not(feature = "local-whisper"))]
        {
            let _ = model_path;
            let _ = wav_data;
            Err(VoiceError::Transcription(
                "Voice transcription requires the 'local-whisper' feature".to_string(),
            ))
        }
    }
}

impl Default for VoiceChannel {
    fn default() -> Self {
        Self::new()
    }
}

/// CommunicationChannel implementation (requires ah-core dependency).
#[cfg(feature = "communication-channel")]
mod channel_impl {
    use super::*;
    use ah_core::communication::{
        ChannelCapabilities, ChannelError, ChannelMessage, ChannelStatus, CommunicationChannel,
        MessageId,
    };

    impl CommunicationChannel for VoiceChannel {
        fn channel_type(&self) -> &str {
            "voice"
        }

        fn capabilities(&self) -> ChannelCapabilities {
            ChannelCapabilities {
                rich_content: false,
                real_time: true,
                threading: false,
                file_attachments: false,
                annotation: false,
                interactive_html: false,
                variant_comparison: false,
                // `send` is a TTS stub and spoken answers are not bound to
                // feedback requests, so a request cannot be answered here.
                inline_reply: false,
            }
        }

        fn status(&self) -> ChannelStatus {
            // Voice is available if audio device is accessible
            // For now, always report Connected (actual check would probe cpal)
            ChannelStatus::Connected
        }

        fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
            // TTS output — stubbed for future implementation
            tracing::info!(
                channel = "voice",
                urgency = ?message.urgency,
                "Voice output (TTS not yet implemented): {}",
                message.content
            );
            Ok(message.id.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::correction::DomainErrorCorrector;

    #[test]
    fn test_voice_channel_default() {
        let channel = VoiceChannel::new();
        assert!(channel.corrector.is_none());
    }

    #[test]
    fn test_voice_channel_with_corrector() {
        let corrector = DomainErrorCorrector::new(vec!["AgentHarborFS".to_string()]);
        let channel = VoiceChannel::with_corrector(corrector);
        assert!(channel.corrector.is_some());
    }

    #[cfg(feature = "communication-channel")]
    #[test]
    fn test_voice_channel_capabilities() {
        use ah_core::communication::CommunicationChannel;
        let channel = VoiceChannel::new();
        let caps = channel.capabilities();
        assert!(caps.real_time);
        assert!(!caps.rich_content);
        assert!(!caps.threading);
        assert_eq!(channel.channel_type(), "voice");
    }

    #[cfg(feature = "communication-channel")]
    #[test]
    fn test_voice_channel_send_stub() {
        use ah_core::communication::{ChannelMessage, CommunicationChannel, MessageId, Urgency};
        let channel = VoiceChannel::new();
        // TTS is stubbed — should succeed without error
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Hello from Agent Harbor".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };
        assert!(channel.send(&msg).is_ok());
    }
}
