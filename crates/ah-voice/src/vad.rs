// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable voice activity detection backends and end-of-utterance logic.

use crate::backend::{
    AudioFormat, AudioInput, BackendAvailability, VadBackend, VadCapabilities, VadClosedSegment,
    VadDiscardedSegment, VadOptions, VadResult, VadSegment, VadSegmentEndReason,
    VadSegmentEvidence, VadStream, VadStreamChunk, VadStreamOutput,
};
use crate::recorder::AudioRecorder;
use crate::{Result, VoiceError};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::path::PathBuf;

/// Deterministic threshold VAD backend id.
pub const THRESHOLD_VAD_ID: &str = "threshold-vad";
/// Optional ONNX neural VAD candidate backend id.
pub const ONNX_VAD_ID: &str = "onnx-vad";

/// Deterministic VAD backend using absolute sample amplitude.
#[derive(Debug, Clone)]
pub struct ThresholdVadBackend {
    id: String,
}

impl Default for ThresholdVadBackend {
    fn default() -> Self {
        Self {
            id: THRESHOLD_VAD_ID.to_string(),
        }
    }
}

impl ThresholdVadBackend {
    /// Create a threshold backend with a custom id.
    pub fn with_id(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

#[async_trait]
impl VadBackend for ThresholdVadBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> VadCapabilities {
        VadCapabilities {
            backend_id: self.id.clone(),
            streaming: true,
            segment_timestamps: true,
            confidence: true,
            requires_model: false,
            deterministic: true,
        }
    }

    async fn detect(&self, input: AudioInput, options: VadOptions) -> Result<VadResult> {
        let (samples, sample_rate_hz) = decode_audio_input(&input)?;
        let audio_duration_ms = samples_to_duration_ms(samples.len(), sample_rate_hz);
        let mut stream = ThresholdVadStream::new(self.id.clone(), sample_rate_hz, options)?;
        let output = stream.push_chunk(VadStreamChunk {
            samples,
            sample_rate_hz,
            sequence: 0,
            end_of_input: true,
        })?;
        let segments = output
            .closed_segments
            .into_iter()
            .map(|closed| closed.segment)
            .collect::<Vec<_>>();

        Ok(VadResult {
            backend_id: self.id.clone(),
            speech_detected: !segments.is_empty(),
            segments,
            audio_duration_ms,
        })
    }

    fn start_stream(&self, sample_rate_hz: u32, options: VadOptions) -> Result<Box<dyn VadStream>> {
        Ok(Box::new(ThresholdVadStream::new(
            self.id.clone(),
            sample_rate_hz,
            options,
        )?))
    }
}

/// Optional neural VAD candidate. The default build can parse its config and
/// report deterministic unavailability without loading a model or runtime.
#[derive(Debug, Clone)]
pub struct OnnxVadBackend {
    model_path: Option<PathBuf>,
}

impl OnnxVadBackend {
    /// Create an ONNX VAD candidate from an optional model path.
    pub fn new(model_path: Option<PathBuf>) -> Self {
        Self { model_path }
    }

    /// Runtime/model availability for this optional candidate.
    pub fn availability(&self) -> BackendAvailability {
        let Some(model_path) = &self.model_path else {
            return BackendAvailability::Unavailable {
                reason: "ONNX VAD model path is not configured".to_string(),
            };
        };
        if !model_path.is_file() {
            return BackendAvailability::Unavailable {
                reason: format!("ONNX VAD model not found: {}", model_path.display()),
            };
        }
        #[cfg(feature = "neural-vad-onnx")]
        {
            BackendAvailability::Unavailable {
                reason:
                    "ONNX VAD runtime candidate is feature-gated but inference is not wired in L5"
                        .to_string(),
            }
        }
        #[cfg(not(feature = "neural-vad-onnx"))]
        {
            BackendAvailability::Unavailable {
                reason: "ONNX VAD support is disabled; rebuild with feature neural-vad-onnx"
                    .to_string(),
            }
        }
    }
}

#[async_trait]
impl VadBackend for OnnxVadBackend {
    fn id(&self) -> &str {
        ONNX_VAD_ID
    }

    fn capabilities(&self) -> VadCapabilities {
        VadCapabilities {
            backend_id: ONNX_VAD_ID.to_string(),
            streaming: true,
            segment_timestamps: true,
            confidence: true,
            requires_model: true,
            deterministic: false,
        }
    }

    fn availability(&self) -> BackendAvailability {
        OnnxVadBackend::availability(self)
    }

    async fn detect(&self, _input: AudioInput, _options: VadOptions) -> Result<VadResult> {
        Err(VoiceError::Model(format!("{:?}", self.availability())))
    }

    fn start_stream(
        &self,
        _sample_rate_hz: u32,
        _options: VadOptions,
    ) -> Result<Box<dyn VadStream>> {
        Err(VoiceError::Model(format!("{:?}", self.availability())))
    }
}

struct ThresholdVadStream {
    backend_id: String,
    sample_rate_hz: u32,
    options: VadOptions,
    expected_sequence: u64,
    next_sample: usize,
    pre_roll: VecDeque<(usize, f32)>,
    active: Option<ActiveSegment>,
    finished: bool,
}

#[derive(Debug, Clone)]
struct ActiveSegment {
    audio_start_sample: usize,
    speech_start_sample: usize,
    speech_end_sample: usize,
    peak_amplitude: f32,
    trailing_silence_samples: usize,
    pre_roll_samples: usize,
    samples: Vec<f32>,
}

impl ThresholdVadStream {
    fn new(backend_id: String, sample_rate_hz: u32, options: VadOptions) -> Result<Self> {
        if sample_rate_hz == 0 {
            return Err(VoiceError::Recording(
                "VAD sample rate must be greater than zero".to_string(),
            ));
        }
        validate_options(&options)?;
        Ok(Self {
            backend_id,
            sample_rate_hz,
            options,
            expected_sequence: 0,
            next_sample: 0,
            pre_roll: VecDeque::new(),
            active: None,
            finished: false,
        })
    }

    fn apply_sample(
        &mut self,
        sample: f32,
        closed_segments: &mut Vec<VadClosedSegment>,
        discarded_segments: &mut Vec<VadDiscardedSegment>,
    ) -> Result<()> {
        let absolute_sample = self.next_sample;
        self.next_sample += 1;
        let amplitude = sample.abs();
        let is_speech = amplitude >= self.options.threshold;

        if self.active.is_none() {
            if is_speech {
                let pre_roll_samples = self.pre_roll.len();
                let audio_start_sample =
                    self.pre_roll.front().map(|(index, _)| *index).unwrap_or(absolute_sample);
                let mut samples =
                    self.pre_roll.iter().map(|(_, sample)| *sample).collect::<Vec<_>>();
                samples.push(sample);
                self.pre_roll.clear();
                self.active = Some(ActiveSegment {
                    audio_start_sample,
                    speech_start_sample: absolute_sample,
                    speech_end_sample: absolute_sample + 1,
                    peak_amplitude: amplitude,
                    trailing_silence_samples: 0,
                    pre_roll_samples,
                    samples,
                });
            } else {
                self.push_pre_roll(absolute_sample, sample);
            }
            return Ok(());
        }

        let mut should_close = None;
        let silence_timeout_samples = self.silence_timeout_samples();
        let max_segment_samples = self.max_segment_samples();
        {
            let active = self.active.as_mut().expect("active segment exists");
            active.samples.push(sample);
            if is_speech {
                active.speech_end_sample = absolute_sample + 1;
                active.trailing_silence_samples = 0;
                active.peak_amplitude = active.peak_amplitude.max(amplitude);
            } else {
                active.trailing_silence_samples += 1;
                if active.trailing_silence_samples >= silence_timeout_samples {
                    should_close = Some(VadSegmentEndReason::SilenceTimeout);
                }
            }

            let speech_samples =
                active.speech_end_sample.saturating_sub(active.speech_start_sample);
            if speech_samples >= max_segment_samples {
                should_close = Some(VadSegmentEndReason::MaxDuration);
            }
        }

        if let Some(reason) = should_close {
            self.close_active(reason, closed_segments, discarded_segments)?;
        }

        Ok(())
    }

    fn close_active(
        &mut self,
        reason: VadSegmentEndReason,
        closed_segments: &mut Vec<VadClosedSegment>,
        discarded_segments: &mut Vec<VadDiscardedSegment>,
    ) -> Result<()> {
        let Some(mut active) = self.active.take() else {
            return Ok(());
        };
        let speech_samples = active.speech_end_sample.saturating_sub(active.speech_start_sample);
        let evidence = self.evidence(&active);
        let post_roll_samples = active
            .trailing_silence_samples
            .min(self.post_roll_samples())
            .min(active.samples.len());
        let audio_end_sample = active.speech_end_sample + post_roll_samples;
        let keep_samples = audio_end_sample.saturating_sub(active.audio_start_sample);
        let tail = active
            .samples
            .iter()
            .enumerate()
            .skip(keep_samples)
            .map(|(offset, sample)| (active.audio_start_sample + offset, *sample))
            .collect::<Vec<_>>();
        active.samples.truncate(keep_samples);

        if speech_samples < self.min_speech_samples() {
            discarded_segments.push(VadDiscardedSegment {
                speech_start_sample: active.speech_start_sample,
                speech_end_sample: active.speech_end_sample,
                speech_samples,
                reason: "speech shorter than min_speech_ms".to_string(),
                evidence,
            });
            self.replace_pre_roll_with_tail(tail);
            return Ok(());
        }

        closed_segments.push(VadClosedSegment {
            segment: VadSegment {
                start_ms: samples_to_duration_ms(active.speech_start_sample, self.sample_rate_hz),
                end_ms: samples_to_duration_ms(active.speech_end_sample, self.sample_rate_hz),
                confidence: Some(1.0),
            },
            samples: active.samples,
            sample_rate_hz: self.sample_rate_hz,
            audio_start_sample: active.audio_start_sample,
            audio_end_sample,
            speech_start_sample: active.speech_start_sample,
            speech_end_sample: active.speech_end_sample,
            peak_amplitude: active.peak_amplitude,
            reason,
            evidence,
        });
        self.replace_pre_roll_with_tail(tail);
        Ok(())
    }

    fn push_pre_roll(&mut self, absolute_sample: usize, sample: f32) {
        let pre_roll_samples =
            duration_ms_to_samples(self.options.pre_roll_ms, self.sample_rate_hz);
        if pre_roll_samples == 0 {
            return;
        }
        self.pre_roll.push_back((absolute_sample, sample));
        while self.pre_roll.len() > pre_roll_samples {
            self.pre_roll.pop_front();
        }
    }

    fn replace_pre_roll_with_tail(&mut self, tail: Vec<(usize, f32)>) {
        self.pre_roll.clear();
        for (absolute_sample, sample) in tail {
            self.push_pre_roll(absolute_sample, sample);
        }
    }

    fn evidence(&self, active: &ActiveSegment) -> VadSegmentEvidence {
        VadSegmentEvidence {
            threshold: format!("{:.6}", self.options.threshold),
            speech_samples: active.speech_end_sample.saturating_sub(active.speech_start_sample),
            pre_roll_samples: active.pre_roll_samples,
            post_roll_samples: active.trailing_silence_samples.min(self.post_roll_samples()),
            trailing_silence_samples: active.trailing_silence_samples,
            min_speech_samples: self.min_speech_samples(),
            silence_timeout_samples: self.silence_timeout_samples(),
            max_segment_samples: self.max_segment_samples(),
        }
    }

    fn min_speech_samples(&self) -> usize {
        duration_ms_to_samples(self.options.min_speech_ms, self.sample_rate_hz)
    }

    fn post_roll_samples(&self) -> usize {
        duration_ms_to_samples(self.options.post_roll_ms, self.sample_rate_hz)
    }

    fn silence_timeout_samples(&self) -> usize {
        duration_ms_to_samples(self.options.silence_timeout_ms, self.sample_rate_hz).max(1)
    }

    fn max_segment_samples(&self) -> usize {
        duration_ms_to_samples(self.options.max_segment_ms, self.sample_rate_hz).max(1)
    }
}

impl VadStream for ThresholdVadStream {
    fn push_chunk(&mut self, chunk: VadStreamChunk) -> Result<VadStreamOutput> {
        if self.finished {
            return Err(VoiceError::Recording(
                "cannot push VAD chunks after end_of_input".to_string(),
            ));
        }
        if chunk.sample_rate_hz != self.sample_rate_hz {
            return Err(VoiceError::Recording(format!(
                "VAD sample rate changed from {} to {}",
                self.sample_rate_hz, chunk.sample_rate_hz
            )));
        }
        if chunk.sequence != self.expected_sequence {
            return Err(VoiceError::Recording(format!(
                "expected VAD chunk sequence {}, got {}",
                self.expected_sequence, chunk.sequence
            )));
        }

        let sequence = self.expected_sequence;
        self.expected_sequence += 1;
        let mut closed_segments = Vec::new();
        let mut discarded_segments = Vec::new();
        for sample in chunk.samples {
            self.apply_sample(sample, &mut closed_segments, &mut discarded_segments)?;
        }

        if chunk.end_of_input {
            self.close_active(
                VadSegmentEndReason::EndOfInput,
                &mut closed_segments,
                &mut discarded_segments,
            )?;
            self.finished = true;
        }

        Ok(VadStreamOutput {
            backend_id: self.backend_id.clone(),
            sequence,
            next_sequence: self.expected_sequence,
            open_segment: self.active.is_some(),
            closed_segments,
            discarded_segments,
        })
    }

    fn finish(&mut self) -> Result<VadStreamOutput> {
        if self.finished {
            return Ok(VadStreamOutput {
                backend_id: self.backend_id.clone(),
                sequence: self.expected_sequence,
                next_sequence: self.expected_sequence,
                open_segment: false,
                closed_segments: Vec::new(),
                discarded_segments: Vec::new(),
            });
        }
        self.push_chunk(VadStreamChunk {
            samples: Vec::new(),
            sample_rate_hz: self.sample_rate_hz,
            sequence: self.expected_sequence,
            end_of_input: true,
        })
    }
}

fn validate_options(options: &VadOptions) -> Result<()> {
    if !(0.0..=1.0).contains(&options.threshold) || options.threshold == 0.0 {
        return Err(VoiceError::Config(
            "VAD threshold must be greater than 0.0 and less than or equal to 1.0".to_string(),
        ));
    }
    if options.silence_timeout_ms == 0 {
        return Err(VoiceError::Config(
            "VAD silence_timeout_ms must be greater than zero".to_string(),
        ));
    }
    if options.max_segment_ms == 0 {
        return Err(VoiceError::Config(
            "VAD max_segment_ms must be greater than zero".to_string(),
        ));
    }
    Ok(())
}

fn decode_audio_input(input: &AudioInput) -> Result<(Vec<f32>, u32)> {
    match input.format {
        AudioFormat::Wav => AudioRecorder::decode_wav(&input.data),
        AudioFormat::PcmF32 => {
            let sample_rate_hz = input.sample_rate_hz.ok_or_else(|| {
                VoiceError::Recording("PCM F32 VAD input is missing sample_rate_hz".to_string())
            })?;
            if !input.data.len().is_multiple_of(4) {
                return Err(VoiceError::Recording(
                    "PCM F32 VAD input length is not a multiple of 4".to_string(),
                ));
            }
            let samples = input
                .data
                .chunks_exact(4)
                .map(|bytes| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
                .collect();
            Ok((samples, sample_rate_hz))
        }
        AudioFormat::PcmI16 => {
            let sample_rate_hz = input.sample_rate_hz.ok_or_else(|| {
                VoiceError::Recording("PCM I16 VAD input is missing sample_rate_hz".to_string())
            })?;
            if !input.data.len().is_multiple_of(2) {
                return Err(VoiceError::Recording(
                    "PCM I16 VAD input length is not a multiple of 2".to_string(),
                ));
            }
            let samples = input
                .data
                .chunks_exact(2)
                .map(|bytes| {
                    f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / f32::from(i16::MAX)
                })
                .collect();
            Ok((samples, sample_rate_hz))
        }
    }
}

fn samples_to_duration_ms(samples: usize, sample_rate_hz: u32) -> u64 {
    if sample_rate_hz == 0 {
        return 0;
    }
    ((samples as u128 * 1_000) / u128::from(sample_rate_hz)) as u64
}

fn duration_ms_to_samples(duration_ms: u64, sample_rate_hz: u32) -> usize {
    ((u128::from(duration_ms) * u128::from(sample_rate_hz)) / 1_000) as usize
}
