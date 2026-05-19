// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Optional Sherpa ONNX streaming ASR backend.
//!
//! Sherpa ONNX is Apache-2.0 licensed and exposes an online recognizer for
//! local streaming ASR. See https://github.com/k2-fsa/sherpa-onnx and the Rust
//! API docs at https://docs.rs/sherpa-onnx/latest/sherpa_onnx/.

#[cfg(feature = "sherpa-onnx-runtime")]
use crate::backend::AudioFormat;
use crate::backend::{
    AsrBackend, AsrCapabilities, AsrOptions, AsrStream, AsrStreamOptions, AudioInput,
    BackendAvailability, StreamingAsrBackend,
};
#[cfg(feature = "sherpa-onnx-runtime")]
use crate::backend::{AsrStreamEvent, AsrStreamTranscriptEvent};
use crate::config::VoiceBackendDefinition;
#[cfg(feature = "sherpa-onnx-runtime")]
use crate::recorder::AudioRecorder;
use crate::transcript::Transcript;
#[cfg(feature = "sherpa-onnx-runtime")]
use crate::transcript::TranscriptSegment;
#[cfg(feature = "sherpa-onnx-runtime")]
use crate::transcript::TranscriptTiming;
use crate::{Result, VoiceError};
use async_trait::async_trait;
#[cfg(feature = "sherpa-onnx-runtime")]
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

pub const SHERPA_ONNX_STREAMING_ASR_ID: &str = "sherpa-onnx-streaming";
pub const NVIDIA_NEMOTRON_STREAMING_ASR_ID: &str = "nvidia-nemotron-speech-streaming";
pub const NVIDIA_PARAKEET_UNIFIED_STREAMING_ASR_ID: &str = "nvidia-parakeet-unified-streaming";

const DEFAULT_SAMPLE_RATE_HZ: u32 = 16_000;
const DEFAULT_PROVIDER: &str = "cpu";
const DEFAULT_DECODING_METHOD: &str = "greedy_search";

/// Configuration for Sherpa ONNX streaming transducer models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SherpaOnnxStreamingAsrOptions {
    pub backend_id: String,
    pub encoder: Option<PathBuf>,
    pub decoder: Option<PathBuf>,
    pub joiner: Option<PathBuf>,
    pub tokens: Option<PathBuf>,
    pub provider: String,
    pub num_threads: usize,
    pub sample_rate_hz: u32,
    pub decoding_method: String,
    pub language: Option<String>,
}

impl Default for SherpaOnnxStreamingAsrOptions {
    fn default() -> Self {
        Self {
            backend_id: SHERPA_ONNX_STREAMING_ASR_ID.to_string(),
            encoder: None,
            decoder: None,
            joiner: None,
            tokens: None,
            provider: DEFAULT_PROVIDER.to_string(),
            num_threads: 1,
            sample_rate_hz: DEFAULT_SAMPLE_RATE_HZ,
            decoding_method: DEFAULT_DECODING_METHOD.to_string(),
            language: Some("en".to_string()),
        }
    }
}

impl SherpaOnnxStreamingAsrOptions {
    /// Parse options from a registry backend definition.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Self {
        let mut options = Self {
            backend_id: definition.id.clone(),
            encoder: definition.encoder.clone(),
            decoder: definition.decoder.clone(),
            joiner: definition.joiner.clone(),
            tokens: definition.tokens.clone(),
            provider: definition.provider.clone().unwrap_or_else(|| DEFAULT_PROVIDER.to_string()),
            num_threads: definition.num_threads.unwrap_or(1).max(1),
            sample_rate_hz: definition.sample_rate_hz.unwrap_or(DEFAULT_SAMPLE_RATE_HZ),
            decoding_method: definition
                .decoding_method
                .clone()
                .unwrap_or_else(|| DEFAULT_DECODING_METHOD.to_string()),
            language: definition.language.clone().or_else(|| Some("en".to_string())),
        };

        if let Some(model_dir) = definition.model.as_deref().map(PathBuf::from) {
            options.encoder = options.encoder.or_else(|| Some(model_dir.join("encoder.onnx")));
            options.decoder = options.decoder.or_else(|| Some(model_dir.join("decoder.onnx")));
            options.joiner = options.joiner.or_else(|| Some(model_dir.join("joiner.onnx")));
            options.tokens = options.tokens.or_else(|| Some(model_dir.join("tokens.txt")));
        }

        options
    }

    fn availability(&self) -> BackendAvailability {
        #[cfg(not(feature = "sherpa-onnx-runtime"))]
        {
            BackendAvailability::Unavailable {
                reason: "Sherpa ONNX streaming ASR support is disabled; rebuild ah-voice with feature sherpa-onnx-runtime".to_string(),
            }
        }

        #[cfg(feature = "sherpa-onnx-runtime")]
        {
            for (label, path) in [
                ("encoder model", self.encoder.as_deref()),
                ("decoder model", self.decoder.as_deref()),
                ("joiner model", self.joiner.as_deref()),
                ("tokens file", self.tokens.as_deref()),
            ] {
                let Some(path) = path else {
                    return BackendAvailability::Unavailable {
                        reason: format!("Sherpa ONNX streaming ASR {label} path is not configured"),
                    };
                };
                if !path.is_file() {
                    return BackendAvailability::Unavailable {
                        reason: format!(
                            "Sherpa ONNX streaming ASR {label} not found: {}",
                            path.display()
                        ),
                    };
                }
            }

            BackendAvailability::Available
        }
    }
}

/// Sherpa ONNX streaming transducer backend.
#[derive(Debug, Clone)]
pub struct SherpaOnnxStreamingAsrBackend {
    options: SherpaOnnxStreamingAsrOptions,
}

impl SherpaOnnxStreamingAsrBackend {
    /// Create a backend from explicit options.
    pub fn new(options: SherpaOnnxStreamingAsrOptions) -> Self {
        Self { options }
    }

    /// Create a backend from validated voice config.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Self {
        Self::new(SherpaOnnxStreamingAsrOptions::from_backend_definition(
            definition,
        ))
    }

    /// Return the configured options.
    pub fn options(&self) -> &SherpaOnnxStreamingAsrOptions {
        &self.options
    }
}

#[async_trait]
impl AsrBackend for SherpaOnnxStreamingAsrBackend {
    fn id(&self) -> &str {
        &self.options.backend_id
    }

    fn capabilities(&self) -> AsrCapabilities {
        AsrCapabilities {
            backend_id: self.options.backend_id.clone(),
            languages: self.options.language.iter().cloned().collect(),
            streaming: true,
            segment_timestamps: true,
            word_timestamps: false,
            confidence: false,
            requires_model: true,
            deterministic: false,
        }
    }

    fn availability(&self) -> BackendAvailability {
        self.options.availability()
    }

    async fn transcribe(&self, input: AudioInput, options: AsrOptions) -> Result<Transcript> {
        let started_at = Instant::now();
        let mut stream = self
            .start_stream(AsrStreamOptions {
                language: options.language,
                prompt: options.prompt,
                ..AsrStreamOptions::default()
            })
            .await?;
        let _ = stream.push_audio(input).await?;
        let events = stream.finish().await?;
        let Some(final_event) = events.iter().rev().find(|event| event.is_final()) else {
            return Err(VoiceError::Transcription(
                "Sherpa ONNX streaming ASR finished without a final transcript".to_string(),
            ));
        };
        let mut transcript = final_event.transcript().clone();
        transcript.timing.processing_duration_ms = Some(started_at.elapsed().as_millis() as u64);
        Ok(transcript)
    }
}

#[async_trait]
impl StreamingAsrBackend for SherpaOnnxStreamingAsrBackend {
    async fn start_stream(&self, options: AsrStreamOptions) -> Result<Box<dyn AsrStream>> {
        ensure_available(&self.availability())?;
        validate_stream_options(&options)?;

        #[cfg(feature = "sherpa-onnx-runtime")]
        {
            return Ok(Box::new(SherpaOnnxStream::new(
                self.options.clone(),
                options,
            )?));
        }

        #[cfg(not(feature = "sherpa-onnx-runtime"))]
        {
            let _ = options;
            Err(VoiceError::Model(
                "Sherpa ONNX streaming ASR support is disabled".to_string(),
            ))
        }
    }
}

#[cfg(feature = "sherpa-onnx-runtime")]
struct SherpaOnnxStream {
    recognizer: sherpa_onnx::OnlineRecognizer,
    stream: sherpa_onnx::OnlineStream,
    options: SherpaOnnxStreamingAsrOptions,
    stream_options: AsrStreamOptions,
    next_sequence: u64,
    next_event_index: u64,
    buffered_chunks: usize,
    last_text: String,
    samples_seen: usize,
    finished: bool,
    cancelled: bool,
}

#[cfg(feature = "sherpa-onnx-runtime")]
impl SherpaOnnxStream {
    fn new(
        options: SherpaOnnxStreamingAsrOptions,
        stream_options: AsrStreamOptions,
    ) -> Result<Self> {
        let mut config = sherpa_onnx::OnlineRecognizerConfig::default();
        config.feat_config.sample_rate = options.sample_rate_hz as i32;
        config.model_config.transducer.encoder = path_to_string(options.encoder.as_deref())?;
        config.model_config.transducer.decoder = path_to_string(options.decoder.as_deref())?;
        config.model_config.transducer.joiner = path_to_string(options.joiner.as_deref())?;
        config.model_config.tokens = path_to_string(options.tokens.as_deref())?;
        config.model_config.provider = Some(options.provider.clone());
        config.model_config.num_threads = options.num_threads.min(i32::MAX as usize) as i32;
        config.decoding_method = Some(options.decoding_method.clone());
        config.enable_endpoint = true;

        let recognizer = sherpa_onnx::OnlineRecognizer::create(&config).ok_or_else(|| {
            VoiceError::Model("failed to create Sherpa ONNX online recognizer".to_string())
        })?;
        let stream = recognizer.create_stream();

        Ok(Self {
            recognizer,
            stream,
            options,
            stream_options,
            next_sequence: 0,
            next_event_index: 0,
            buffered_chunks: 0,
            last_text: String::new(),
            samples_seen: 0,
            finished: false,
            cancelled: false,
        })
    }

    fn decode_ready(&mut self) {
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
        }
    }

    fn current_transcript(&self, text: String) -> Transcript {
        let duration_ms = samples_to_duration_ms(self.samples_seen, self.options.sample_rate_hz);
        let segments = if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![TranscriptSegment {
                text: text.clone(),
                start_ms: Some(0),
                end_ms: Some(duration_ms),
                language: self.options.language.clone(),
                confidence: None,
            }]
        };

        Transcript {
            text,
            segments,
            language: self.options.language.clone(),
            confidence: None,
            timing: TranscriptTiming {
                audio_duration_ms: Some(duration_ms),
                processing_duration_ms: None,
            },
            backend_id: self.options.backend_id.clone(),
        }
    }

    fn event(
        &mut self,
        sequence: u64,
        transcript: Transcript,
        final_event: bool,
    ) -> AsrStreamEvent {
        let event = AsrStreamTranscriptEvent {
            sequence,
            event_index: self.next_event_index,
            transcript,
        };
        self.next_event_index += 1;
        if final_event {
            AsrStreamEvent::Final(event)
        } else {
            AsrStreamEvent::Partial(event)
        }
    }

    fn ensure_open(&self) -> Result<()> {
        if self.cancelled {
            return Err(VoiceError::Transcription(
                "streaming ASR stream was cancelled".to_string(),
            ));
        }
        if self.finished {
            return Err(VoiceError::Transcription(
                "streaming ASR stream is already finished".to_string(),
            ));
        }
        Ok(())
    }
}

#[cfg(feature = "sherpa-onnx-runtime")]
#[async_trait]
impl AsrStream for SherpaOnnxStream {
    async fn push_audio(&mut self, input: AudioInput) -> Result<Vec<AsrStreamEvent>> {
        self.ensure_open()?;
        check_backpressure(&input, &self.stream_options, self.buffered_chunks)?;
        self.buffered_chunks += 1;
        let sequence = self.next_sequence;
        self.next_sequence += 1;

        let (samples, sample_rate_hz) = decode_audio_input(&input)?;
        self.samples_seen = self.samples_seen.saturating_add(samples.len());
        self.stream.accept_waveform(sample_rate_hz as i32, &samples);
        self.decode_ready();
        self.buffered_chunks = self.buffered_chunks.saturating_sub(1);

        let Some(result) = self.recognizer.get_result(&self.stream) else {
            return Ok(Vec::new());
        };
        if result.text == self.last_text || result.text.trim().is_empty() {
            return Ok(Vec::new());
        }

        self.last_text = result.text.clone();
        let transcript = self.current_transcript(result.text);
        Ok(vec![self.event(sequence, transcript, false)])
    }

    async fn finish(&mut self) -> Result<Vec<AsrStreamEvent>> {
        self.ensure_open()?;
        self.stream.input_finished();
        self.decode_ready();
        self.finished = true;

        let text = self
            .recognizer
            .get_result(&self.stream)
            .map(|result| result.text)
            .unwrap_or_default();
        let transcript = self.current_transcript(text);
        let sequence = self.next_sequence.saturating_sub(1);
        Ok(vec![self.event(sequence, transcript, true)])
    }

    async fn cancel(&mut self) -> Result<()> {
        self.cancelled = true;
        self.finished = true;
        self.buffered_chunks = 0;
        Ok(())
    }
}

fn ensure_available(availability: &BackendAvailability) -> Result<()> {
    match availability {
        BackendAvailability::Available => Ok(()),
        BackendAvailability::Unavailable { reason } => Err(VoiceError::Model(format!(
            "Sherpa ONNX streaming ASR unavailable: {reason}"
        ))),
    }
}

fn validate_stream_options(options: &AsrStreamOptions) -> Result<()> {
    if options.max_buffered_chunks == 0 {
        return Err(VoiceError::Config(
            "streaming ASR max_buffered_chunks must be greater than zero".to_string(),
        ));
    }
    if options.max_buffered_audio_bytes == 0 {
        return Err(VoiceError::Config(
            "streaming ASR max_buffered_audio_bytes must be greater than zero".to_string(),
        ));
    }
    Ok(())
}

#[cfg(feature = "sherpa-onnx-runtime")]
fn check_backpressure(
    input: &AudioInput,
    options: &AsrStreamOptions,
    buffered_chunks: usize,
) -> Result<()> {
    if buffered_chunks >= options.max_buffered_chunks {
        return Err(VoiceError::Recording(format!(
            "streaming ASR backpressure: bounded chunk queue is full at {} chunks",
            options.max_buffered_chunks
        )));
    }
    if input.data.len() > options.max_buffered_audio_bytes {
        return Err(VoiceError::Recording(format!(
            "streaming ASR backpressure: audio chunk is {} bytes, bounded buffer allows {} bytes",
            input.data.len(),
            options.max_buffered_audio_bytes
        )));
    }
    Ok(())
}

#[cfg(feature = "sherpa-onnx-runtime")]
fn decode_audio_input(input: &AudioInput) -> Result<(Vec<f32>, u32)> {
    match input.format {
        AudioFormat::Wav => AudioRecorder::decode_wav(&input.data),
        AudioFormat::PcmF32 => {
            if !input.data.len().is_multiple_of(4) {
                return Err(VoiceError::Recording(
                    "PCM f32 audio length must be a multiple of 4 bytes".to_string(),
                ));
            }
            let samples = input
                .data
                .chunks_exact(4)
                .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                .collect();
            Ok((
                samples,
                input.sample_rate_hz.unwrap_or(DEFAULT_SAMPLE_RATE_HZ),
            ))
        }
        AudioFormat::PcmI16 => {
            if !input.data.len().is_multiple_of(2) {
                return Err(VoiceError::Recording(
                    "PCM i16 audio length must be a multiple of 2 bytes".to_string(),
                ));
            }
            let samples = input
                .data
                .chunks_exact(2)
                .map(|chunk| {
                    let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
                    f32::from(sample) / f32::from(i16::MAX)
                })
                .collect();
            Ok((
                samples,
                input.sample_rate_hz.unwrap_or(DEFAULT_SAMPLE_RATE_HZ),
            ))
        }
    }
}

#[cfg(feature = "sherpa-onnx-runtime")]
fn path_to_string(path: Option<&Path>) -> Result<Option<String>> {
    path.map(|path| {
        path.to_str().map(ToString::to_string).ok_or_else(|| {
            VoiceError::Config(format!("path is not valid UTF-8: {}", path.display()))
        })
    })
    .transpose()
}

#[cfg(feature = "sherpa-onnx-runtime")]
fn samples_to_duration_ms(samples: usize, sample_rate_hz: u32) -> u64 {
    if sample_rate_hz == 0 {
        return 0;
    }
    ((samples as u128 * 1_000) / u128::from(sample_rate_hz)) as u64
}

pub fn is_sherpa_onnx_streaming_asr_id(backend_id: &str) -> bool {
    matches!(
        backend_id,
        SHERPA_ONNX_STREAMING_ASR_ID
            | NVIDIA_NEMOTRON_STREAMING_ASR_ID
            | NVIDIA_PARAKEET_UNIFIED_STREAMING_ASR_ID
    )
}
