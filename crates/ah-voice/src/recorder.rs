// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audio recording using cpal.

use crate::backend::{VadBackend, VadOptions, VadStreamChunk};
use crate::capture::{AudioDeviceSelection, selected_cpal_input_device};
use crate::vad::ThresholdVadBackend;
use crate::{Result, VoiceError};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::debug;

/// Records audio from the default microphone.
pub struct AudioRecorder {
    sample_rate: u32,
}

impl AudioRecorder {
    /// Create a new recorder targeting 16kHz mono (Whisper's native format).
    pub fn new() -> Self {
        Self { sample_rate: 16000 }
    }

    /// Record audio for the specified duration and return WAV data.
    pub fn record_duration(&self, duration_secs: f32) -> Result<Vec<u8>> {
        if !duration_secs.is_finite() || duration_secs < 0.0 {
            return Err(VoiceError::Recording(format!(
                "Recording duration must be non-negative and finite, got {duration_secs}"
            )));
        }
        let max_duration = Duration::from_secs_f32(duration_secs);
        self.record_until_stopped(max_duration, || false)
    }

    /// Record audio until `stop_requested` returns true or `max_duration` is
    /// reached, then return 16 kHz mono WAV data.
    ///
    /// This is the library boundary used by desktop hold-to-talk capture:
    /// microphone access is opened only for the active key-down interval, while
    /// transcription and task routing stay outside the resident desktop process.
    pub fn record_until_stopped<F>(
        &self,
        max_duration: Duration,
        stop_requested: F,
    ) -> Result<Vec<u8>>
    where
        F: Fn() -> bool,
    {
        if max_duration.is_zero() {
            return Self::encode_wav(&[], self.sample_rate);
        }

        let (samples, input_sample_rate) =
            self.record_raw_until_stopped(max_duration, stop_requested)?;
        let samples = resample_linear_mono(&samples, input_sample_rate, self.sample_rate);
        Self::encode_wav(&samples, self.sample_rate)
    }

    /// Record audio from the selected input device until `stop_requested`
    /// returns true or `max_duration` is reached, then return 16 kHz mono WAV
    /// data.
    ///
    /// `AudioDeviceSelection::Default` preserves the historical default
    /// microphone behavior. `Id` and `Name` use the CPAL device discovery
    /// identifiers exposed by `crate::capture`.
    pub fn record_selected_until_stopped<F>(
        &self,
        selection: &AudioDeviceSelection,
        max_duration: Duration,
        stop_requested: F,
    ) -> Result<Vec<u8>>
    where
        F: Fn() -> bool,
    {
        if max_duration.is_zero() {
            return Self::encode_wav(&[], self.sample_rate);
        }

        let device = selected_cpal_input_device(selection)?;
        self.record_cpal_device_until_stopped(device, max_duration, stop_requested)
    }

    /// Record audio from the selected input device until streaming VAD closes
    /// the first speech segment or `stop_requested` returns true.
    ///
    /// The returned WAV contains only the VAD-closed segment audio, resampled to
    /// the recorder's 16 kHz mono target. Continuous speech is bounded by
    /// `options.max_segment_ms`; silence after speech is bounded by
    /// `options.silence_timeout_ms`. If no speech segment closes before stop,
    /// returns `Ok(None)`.
    pub fn record_selected_vad_segment_until_stopped<F>(
        &self,
        selection: &AudioDeviceSelection,
        options: VadOptions,
        stop_requested: F,
    ) -> Result<Option<Vec<u8>>>
    where
        F: Fn() -> bool,
    {
        let device = selected_cpal_input_device(selection)?;
        let (samples, input_sample_rate) =
            self.record_vad_segment_from_device_until_stopped(device, options, stop_requested)?;
        let Some(samples) = samples else {
            return Ok(None);
        };
        let samples = resample_linear_mono(&samples, input_sample_rate, self.sample_rate);
        Self::encode_wav(&samples, self.sample_rate).map(Some)
    }

    pub(crate) fn record_cpal_device_until_stopped<F>(
        &self,
        device: cpal::Device,
        max_duration: Duration,
        stop_requested: F,
    ) -> Result<Vec<u8>>
    where
        F: Fn() -> bool,
    {
        if max_duration.is_zero() {
            return Self::encode_wav(&[], self.sample_rate);
        }

        let (samples, input_sample_rate) =
            self.record_raw_from_device_until_stopped(device, max_duration, stop_requested)?;
        let samples = resample_linear_mono(&samples, input_sample_rate, self.sample_rate);
        Self::encode_wav(&samples, self.sample_rate)
    }

    fn record_raw_until_stopped<F>(
        &self,
        max_duration: Duration,
        stop_requested: F,
    ) -> Result<(Vec<f32>, u32)>
    where
        F: Fn() -> bool,
    {
        use cpal::traits::HostTrait;

        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| VoiceError::Recording("No input device available".to_string()))?;

        self.record_raw_from_device_until_stopped(device, max_duration, stop_requested)
    }

    fn record_raw_from_device_until_stopped<F>(
        &self,
        device: cpal::Device,
        max_duration: Duration,
        stop_requested: F,
    ) -> Result<(Vec<f32>, u32)>
    where
        F: Fn() -> bool,
    {
        use cpal::traits::{DeviceTrait, StreamTrait};
        use cpal::{FromSample, Sample, SizedSample};

        debug!(device = ?device.description(), "Using input device");

        let supported_config = device.default_input_config().map_err(|e| {
            VoiceError::Recording(format!("Failed to read default input config: {e}"))
        })?;
        let sample_format = supported_config.sample_format();
        let input_sample_rate = supported_config.sample_rate();
        let channels = usize::from(supported_config.channels()).max(1);
        let config = supported_config.config();

        let samples: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
        let samples_clone = samples.clone();
        let total_samples = duration_samples(max_duration, input_sample_rate);

        fn build_stream<T>(
            device: &cpal::Device,
            config: &cpal::StreamConfig,
            channels: usize,
            samples: Arc<Mutex<Vec<f32>>>,
            total_samples: usize,
        ) -> Result<cpal::Stream>
        where
            T: Sample + SizedSample + Send + 'static,
            f32: FromSample<T>,
        {
            use cpal::traits::DeviceTrait;

            device
                .build_input_stream(
                    config,
                    move |data: &[T], _: &cpal::InputCallbackInfo| {
                        append_downmixed_samples(data, channels, total_samples, &samples);
                    },
                    |err| {
                        tracing::error!("Audio stream error: {err}");
                    },
                    None,
                )
                .map_err(|e| VoiceError::Recording(format!("Failed to build input stream: {e}")))
        }

        let stream = match sample_format {
            cpal::SampleFormat::I8 => {
                build_stream::<i8>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::I16 => {
                build_stream::<i16>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::I24 => {
                build_stream::<cpal::I24>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::I32 => {
                build_stream::<i32>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::I64 => {
                build_stream::<i64>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::U8 => {
                build_stream::<u8>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::U16 => {
                build_stream::<u16>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::U24 => {
                build_stream::<cpal::U24>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::U32 => {
                build_stream::<u32>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::U64 => {
                build_stream::<u64>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::F32 => {
                build_stream::<f32>(&device, &config, channels, samples_clone, total_samples)
            }
            cpal::SampleFormat::F64 => {
                build_stream::<f64>(&device, &config, channels, samples_clone, total_samples)
            }
            format if format.is_dsd() => Err(VoiceError::Recording(format!(
                "Unsupported DSD input sample format: {format}"
            ))),
            format => Err(VoiceError::Recording(format!(
                "Unsupported input sample format: {format}"
            ))),
        }?;

        stream
            .play()
            .map_err(|e| VoiceError::Recording(format!("Failed to start stream: {e}")))?;

        let started_at = Instant::now();
        while started_at.elapsed() < max_duration && !stop_requested() {
            if samples.lock().unwrap().len() >= total_samples {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        drop(stream);

        let samples = samples.lock().unwrap().clone();
        debug!(
            samples = samples.len(),
            input_sample_rate,
            target_sample_rate = self.sample_rate,
            "Recording complete"
        );

        Ok((samples, input_sample_rate))
    }

    fn record_vad_segment_from_device_until_stopped<F>(
        &self,
        device: cpal::Device,
        options: VadOptions,
        stop_requested: F,
    ) -> Result<(Option<Vec<f32>>, u32)>
    where
        F: Fn() -> bool,
    {
        use cpal::traits::{DeviceTrait, StreamTrait};
        use cpal::{FromSample, Sample, SizedSample};

        debug!(device = ?device.description(), "Using input device for VAD-bounded recording");

        let supported_config = device.default_input_config().map_err(|e| {
            VoiceError::Recording(format!("Failed to read default input config: {e}"))
        })?;
        let sample_format = supported_config.sample_format();
        let input_sample_rate = supported_config.sample_rate();
        let channels = usize::from(supported_config.channels()).max(1);
        let config = supported_config.config();

        let pending_samples: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
        let pending_samples_clone = pending_samples.clone();

        fn build_stream<T>(
            device: &cpal::Device,
            config: &cpal::StreamConfig,
            channels: usize,
            samples: Arc<Mutex<Vec<f32>>>,
        ) -> Result<cpal::Stream>
        where
            T: Sample + SizedSample + Send + 'static,
            f32: FromSample<T>,
        {
            use cpal::traits::DeviceTrait;

            device
                .build_input_stream(
                    config,
                    move |data: &[T], _: &cpal::InputCallbackInfo| {
                        append_downmixed_samples_unbounded(data, channels, &samples);
                    },
                    |err| {
                        tracing::error!("Audio stream error: {err}");
                    },
                    None,
                )
                .map_err(|e| VoiceError::Recording(format!("Failed to build input stream: {e}")))
        }

        let stream = match sample_format {
            cpal::SampleFormat::I8 => {
                build_stream::<i8>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::I16 => {
                build_stream::<i16>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::I24 => {
                build_stream::<cpal::I24>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::I32 => {
                build_stream::<i32>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::I64 => {
                build_stream::<i64>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::U8 => {
                build_stream::<u8>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::U16 => {
                build_stream::<u16>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::U24 => {
                build_stream::<cpal::U24>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::U32 => {
                build_stream::<u32>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::U64 => {
                build_stream::<u64>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::F32 => {
                build_stream::<f32>(&device, &config, channels, pending_samples_clone)
            }
            cpal::SampleFormat::F64 => {
                build_stream::<f64>(&device, &config, channels, pending_samples_clone)
            }
            format if format.is_dsd() => Err(VoiceError::Recording(format!(
                "Unsupported DSD input sample format: {format}"
            ))),
            format => Err(VoiceError::Recording(format!(
                "Unsupported input sample format: {format}"
            ))),
        }?;

        let mut vad_stream =
            ThresholdVadBackend::default().start_stream(input_sample_rate, options)?;
        stream
            .play()
            .map_err(|e| VoiceError::Recording(format!("Failed to start stream: {e}")))?;

        let mut sequence = 0;
        while !stop_requested() {
            let samples = {
                let mut pending = pending_samples.lock().unwrap();
                std::mem::take(&mut *pending)
            };
            if !samples.is_empty() {
                let output = vad_stream.push_chunk(VadStreamChunk {
                    samples,
                    sample_rate_hz: input_sample_rate,
                    sequence,
                    end_of_input: false,
                })?;
                sequence = output.next_sequence;
                if let Some(segment) = output.closed_segments.into_iter().next() {
                    drop(stream);
                    debug!(
                        samples = segment.samples.len(),
                        input_sample_rate,
                        reason = ?segment.reason,
                        "VAD-bounded recording complete"
                    );
                    return Ok((Some(segment.samples), input_sample_rate));
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        drop(stream);
        Ok((None, input_sample_rate))
    }

    /// Encode f32 samples as WAV data in memory.
    pub fn encode_wav(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };

        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = hound::WavWriter::new(&mut cursor, spec)
                .map_err(|e| VoiceError::Recording(format!("WAV encoding error: {e}")))?;

            for &sample in samples {
                let amplitude = (sample * i16::MAX as f32) as i16;
                writer
                    .write_sample(amplitude)
                    .map_err(|e| VoiceError::Recording(format!("WAV write error: {e}")))?;
            }

            writer
                .finalize()
                .map_err(|e| VoiceError::Recording(format!("WAV finalize error: {e}")))?;
        }

        Ok(cursor.into_inner())
    }

    /// Decode WAV data back to f32 samples and sample rate.
    pub fn decode_wav(wav_data: &[u8]) -> Result<(Vec<f32>, u32)> {
        let cursor = Cursor::new(wav_data);
        let mut reader = hound::WavReader::new(cursor)
            .map_err(|e| VoiceError::Recording(format!("WAV decode error: {e}")))?;

        let spec = reader.spec();
        let samples: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Int => reader
                .samples::<i16>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| VoiceError::Recording(format!("WAV sample read error: {e}")))?
                .into_iter()
                .map(|s| s as f32 / i16::MAX as f32)
                .collect(),
            hound::SampleFormat::Float => reader
                .samples::<f32>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| VoiceError::Recording(format!("WAV sample read error: {e}")))?,
        };

        Ok((samples, spec.sample_rate))
    }
}

fn duration_samples(duration: Duration, sample_rate: u32) -> usize {
    (duration.as_secs_f64() * f64::from(sample_rate)).ceil().max(0.0) as usize
}

fn append_downmixed_samples<T>(
    input: &[T],
    channels: usize,
    total_samples: usize,
    samples: &Arc<Mutex<Vec<f32>>>,
) where
    T: cpal::Sample + Copy,
    f32: cpal::FromSample<T>,
{
    let mut buf = samples.lock().unwrap();
    if buf.len() >= total_samples {
        return;
    }

    for frame in input.chunks(channels.max(1)) {
        if buf.len() >= total_samples {
            break;
        }
        let mono = frame.iter().copied().map(<f32 as cpal::Sample>::from_sample).sum::<f32>()
            / frame.len().max(1) as f32;
        buf.push(mono.clamp(-1.0, 1.0));
    }
}

fn append_downmixed_samples_unbounded<T>(
    input: &[T],
    channels: usize,
    samples: &Arc<Mutex<Vec<f32>>>,
) where
    T: cpal::Sample + Copy,
    f32: cpal::FromSample<T>,
{
    let mut buf = samples.lock().unwrap();
    for frame in input.chunks(channels.max(1)) {
        let mono = frame.iter().copied().map(<f32 as cpal::Sample>::from_sample).sum::<f32>()
            / frame.len().max(1) as f32;
        buf.push(mono.clamp(-1.0, 1.0));
    }
}

pub(crate) fn resample_linear_mono(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if input.is_empty() || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    if from_rate == to_rate {
        return input.to_vec();
    }

    let output_len =
        ((input.len() as u128 * u128::from(to_rate)) / u128::from(from_rate)).max(1) as usize;
    let ratio = f64::from(from_rate) / f64::from(to_rate);
    let mut output = Vec::with_capacity(output_len);

    for index in 0..output_len {
        let source = index as f64 * ratio;
        let left = source.floor() as usize;
        let right = (left + 1).min(input.len().saturating_sub(1));
        let fraction = (source - left as f64) as f32;
        let value = input[left] * (1.0 - fraction) + input[right] * fraction;
        output.push(value.clamp(-1.0, 1.0));
    }

    output
}

impl Default for AudioRecorder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wav_encoding_roundtrip() {
        // Generate test samples: 1 second of 440Hz sine wave at 16kHz
        let sample_rate = 16000u32;
        let duration = 1.0f32;
        let num_samples = (sample_rate as f32 * duration) as usize;
        let samples: Vec<f32> = (0..num_samples)
            .map(|i| {
                (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sample_rate as f32).sin() * 0.5
            })
            .collect();

        // Encode
        let wav_data = AudioRecorder::encode_wav(&samples, sample_rate).unwrap();
        assert!(!wav_data.is_empty());
        assert!(wav_data.len() > 44); // WAV header is 44 bytes

        // Decode
        let (decoded, decoded_rate) = AudioRecorder::decode_wav(&wav_data).unwrap();
        assert_eq!(decoded_rate, sample_rate);
        assert_eq!(decoded.len(), samples.len());

        // Verify samples are approximately equal (lossy i16 conversion)
        for (orig, decoded) in samples.iter().zip(decoded.iter()) {
            assert!(
                (orig - decoded).abs() < 0.001,
                "Sample mismatch: {orig} vs {decoded}"
            );
        }
    }

    #[test]
    fn test_wav_encoding_empty() {
        let wav_data = AudioRecorder::encode_wav(&[], 16000).unwrap();
        let (decoded, _) = AudioRecorder::decode_wav(&wav_data).unwrap();
        assert!(decoded.is_empty());
    }

    #[test]
    fn test_wav_encoding_silence() {
        let samples = vec![0.0f32; 16000]; // 1 second of silence
        let wav_data = AudioRecorder::encode_wav(&samples, 16000).unwrap();
        let (decoded, _) = AudioRecorder::decode_wav(&wav_data).unwrap();
        assert_eq!(decoded.len(), 16000);
        for s in &decoded {
            assert_eq!(*s, 0.0);
        }
    }

    #[test]
    fn test_linear_resampler_preserves_duration_for_linux_default_rates() {
        let input = vec![0.25f32; 48_000];
        let output = resample_linear_mono(&input, 48_000, 16_000);

        assert_eq!(output.len(), 16_000);
        assert!(output.iter().all(|sample| (*sample - 0.25).abs() < 0.001));
    }

    #[test]
    fn test_linear_resampler_handles_empty_and_matching_rate() {
        assert!(resample_linear_mono(&[], 48_000, 16_000).is_empty());

        let input = vec![-0.5f32, 0.0, 0.5];
        assert_eq!(resample_linear_mono(&input, 16_000, 16_000), input);
    }

    #[test]
    fn test_duration_samples_uses_ceil_for_hold_to_talk_bounds() {
        assert_eq!(
            duration_samples(std::time::Duration::from_millis(125), 16_000),
            2_000
        );
        assert_eq!(
            duration_samples(std::time::Duration::from_millis(1), 44_100),
            45
        );
    }
}
