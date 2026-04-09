// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audio recording using cpal.

use crate::{Result, VoiceError};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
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
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| VoiceError::Recording("No input device available".to_string()))?;

        debug!(device = ?device.description(), "Using input device");

        let config = cpal::StreamConfig {
            channels: 1,
            sample_rate: self.sample_rate,
            buffer_size: cpal::BufferSize::Default,
        };

        let samples: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
        let samples_clone = samples.clone();
        let total_samples = (duration_secs * self.sample_rate as f32) as usize;

        let stream = device
            .build_input_stream(
                &config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    let mut buf = samples_clone.lock().unwrap();
                    if buf.len() < total_samples {
                        let remaining = total_samples - buf.len();
                        let to_copy = data.len().min(remaining);
                        buf.extend_from_slice(&data[..to_copy]);
                    }
                },
                |err| {
                    tracing::error!("Audio stream error: {err}");
                },
                None,
            )
            .map_err(|e| VoiceError::Recording(format!("Failed to build input stream: {e}")))?;

        stream
            .play()
            .map_err(|e| VoiceError::Recording(format!("Failed to start stream: {e}")))?;

        // Wait for recording to complete
        std::thread::sleep(std::time::Duration::from_secs_f32(duration_secs + 0.1));

        drop(stream);

        let samples = samples.lock().unwrap();
        debug!(samples = samples.len(), "Recording complete");

        Self::encode_wav(&samples, self.sample_rate)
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
}
