// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice activity detection, frame by frame, behind [`Vad`].
//!
//! [`EnergyVad`] is the deterministic backend: integer mean-square energy
//! against a fixed threshold, so a fixture gives the same frames on every
//! host and architecture. A neural backend (Silero) comes behind the same
//! trait once its cost on the build host is measured.

/// A per-frame speech decision.
pub trait Vad: Send {
    /// The backend's id, for the logs.
    fn id(&self) -> &'static str;
    /// Whether `frame` is speech.
    fn is_speech(&mut self, frame: &[i16]) -> bool;
}

/// The default threshold, in dBFS.
pub const DEFAULT_THRESHOLD_DBFS: f64 = -40.0;

/// Speech when a frame's mean-square level reaches a threshold.
#[derive(Debug, Clone)]
pub struct EnergyVad {
    /// The threshold as an integer mean square, so the decision is exact.
    threshold_mean_square: i64,
}

impl EnergyVad {
    /// A detector with its threshold in dBFS (0 dBFS = a full-scale square
    /// wave).
    pub fn new(threshold_dbfs: f64) -> Self {
        let amplitude = 32768.0 * 10f64.powf(threshold_dbfs / 20.0);
        Self {
            threshold_mean_square: (amplitude * amplitude).round().max(1.0) as i64,
        }
    }
}

impl Default for EnergyVad {
    fn default() -> Self {
        Self::new(DEFAULT_THRESHOLD_DBFS)
    }
}

/// The frame's mean square, exactly.
fn mean_square(frame: &[i16]) -> i64 {
    if frame.is_empty() {
        return 0;
    }
    let sum: i64 = frame.iter().map(|s| i64::from(*s) * i64::from(*s)).sum();
    sum / frame.len() as i64
}

impl Vad for EnergyVad {
    fn id(&self) -> &'static str {
        "energy"
    }

    fn is_speech(&mut self, frame: &[i16]) -> bool {
        mean_square(frame) >= self.threshold_mean_square
    }
}

/// The frame's RMS level in dBFS, floored at -96 (for the heartbeat).
pub fn frame_dbfs(frame: &[i16]) -> f32 {
    let ms = mean_square(frame);
    if ms == 0 {
        return -96.0;
    }
    let db = 10.0 * ((ms as f64) / (32768.0 * 32768.0)).log10();
    db.max(-96.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_threshold_separates_silence_from_a_tone() {
        let mut vad = EnergyVad::default();
        assert!(!vad.is_speech(&[0; 320]));
        assert!(!vad.is_speech(&[100; 320]));
        assert!(vad.is_speech(&[400; 320]));
        assert!(vad.is_speech(&[-8000; 320]));
    }

    #[test]
    fn levels_are_in_dbfs() {
        assert_eq!(frame_dbfs(&[0; 320]), -96.0);
        assert!((frame_dbfs(&[32767; 320]) - 0.0).abs() < 0.01);
        assert!((frame_dbfs(&[3277; 320]) + 20.0).abs() < 0.01);
    }
}
