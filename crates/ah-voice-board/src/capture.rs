// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Microphone capture, frame by frame.
//!
//! - [`ArecordCapture`]: the board's USB microphone through ALSA, read from
//!   an `arecord` child process as raw 16-bit little-endian PCM, 16 kHz
//!   mono. A child process keeps libasound out of the static binary.
//! - [`FileCapture`]: a WAV fixture in place of the microphone, for every
//!   automated run (no microphone is ever opened there).

use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use ah_voice_endpoint::segment::SAMPLE_RATE;

/// Samples per frame: 20 ms.
pub const FRAME_SAMPLES: usize = 320;
/// One frame's duration.
pub const FRAME: Duration = Duration::from_millis(20);

/// Why capture failed or ended.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("the fixture is not 16-bit 16 kHz mono PCM: {0}")]
    Format(String),
    #[error("reading the fixture: {0}")]
    Wav(#[from] hound::Error),
    #[error("starting arecord: {0}")]
    Spawn(std::io::Error),
    #[error("the capture device stopped: {0}")]
    Device(std::io::Error),
}

/// A source of 20 ms frames.
pub trait Capture: Send {
    /// Fill `frame`; `Ok(false)` once the input has ended (a fixture's end).
    fn read_frame(&mut self, frame: &mut [i16; FRAME_SAMPLES]) -> Result<bool, CaptureError>;
}

/// A WAV fixture read as if it were the microphone.
pub struct FileCapture {
    samples: hound::WavIntoSamples<BufReader<std::fs::File>, i16>,
    /// Deliver frames at the rate they would be heard, for runs that need
    /// wall-clock heartbeats; otherwise as fast as they are read.
    paced: Option<(Instant, u64)>,
    ended: bool,
}

impl FileCapture {
    /// Open `path`; it must be 16-bit integer PCM at 16 kHz, one channel.
    pub fn open(path: &Path, paced: bool) -> Result<Self, CaptureError> {
        let reader = hound::WavReader::open(path)?;
        let spec = reader.spec();
        if spec.channels != 1
            || spec.sample_rate != SAMPLE_RATE
            || spec.bits_per_sample != 16
            || spec.sample_format != hound::SampleFormat::Int
        {
            return Err(CaptureError::Format(format!("{spec:?}")));
        }
        Ok(Self {
            samples: reader.into_samples::<i16>(),
            paced: paced.then(|| (Instant::now(), 0)),
            ended: false,
        })
    }
}

impl Capture for FileCapture {
    fn read_frame(&mut self, frame: &mut [i16; FRAME_SAMPLES]) -> Result<bool, CaptureError> {
        if self.ended {
            return Ok(false);
        }
        let mut n = 0;
        while n < FRAME_SAMPLES {
            match self.samples.next() {
                Some(s) => {
                    frame[n] = s?;
                    n += 1;
                }
                None => break,
            }
        }
        if n == 0 {
            self.ended = true;
            return Ok(false);
        }
        // A last partial frame is padded with silence, so every frame is
        // whole and the segments are the same on every host.
        frame[n..].fill(0);
        if n < FRAME_SAMPLES {
            self.ended = true;
        }
        if let Some((start, frames)) = &mut self.paced {
            *frames += 1;
            let due = *start + FRAME * (*frames as u32);
            let now = Instant::now();
            if due > now {
                std::thread::sleep(due - now);
            }
        }
        Ok(true)
    }
}

/// The microphone through an `arecord` child process.
pub struct ArecordCapture {
    child: Child,
    stdout: ChildStdout,
}

impl ArecordCapture {
    /// Start `arecord` on the ALSA `device` (for example `plughw:CARD=Mini`).
    pub fn start(device: &str) -> Result<Self, CaptureError> {
        let mut child = Command::new("arecord")
            .args(["-q", "-D", device, "-f", "S16_LE", "-r"])
            .arg(SAMPLE_RATE.to_string())
            .args(["-c", "1", "-t", "raw"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(CaptureError::Spawn)?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CaptureError::Spawn(std::io::Error::other("arecord has no stdout")))?;
        Ok(Self { child, stdout })
    }
}

impl Capture for ArecordCapture {
    fn read_frame(&mut self, frame: &mut [i16; FRAME_SAMPLES]) -> Result<bool, CaptureError> {
        let mut bytes = [0u8; FRAME_SAMPLES * 2];
        // A microphone never ends: end of stream means the device or
        // arecord failed, which the heartbeat reports.
        self.stdout.read_exact(&mut bytes).map_err(CaptureError::Device)?;
        for (s, b) in frame.iter_mut().zip(bytes.chunks_exact(2)) {
            *s = i16::from_le_bytes([b[0], b[1]]);
        }
        Ok(true)
    }
}

impl Drop for ArecordCapture {
    fn drop(&mut self) {
        // Our own child, by its handle.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Write `samples` as a 16 kHz mono WAV fixture.
pub fn write_fixture(path: &Path, samples: &[i16]) -> Result<(), CaptureError> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for s in samples {
        w.write_sample(*s)?;
    }
    w.finalize()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixture_is_read_in_whole_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.wav");
        let samples: Vec<i16> = (0..(FRAME_SAMPLES * 2 + 5) as i32).map(|i| i as i16).collect();
        write_fixture(&path, &samples).unwrap();
        let mut c = FileCapture::open(&path, false).unwrap();
        let mut frame = [0i16; FRAME_SAMPLES];
        assert!(c.read_frame(&mut frame).unwrap());
        assert_eq!(frame[0], 0);
        assert!(c.read_frame(&mut frame).unwrap());
        assert_eq!(frame[0], FRAME_SAMPLES as i16);
        assert!(c.read_frame(&mut frame).unwrap());
        assert_eq!(&frame[..5], &samples[FRAME_SAMPLES * 2..]);
        assert!(frame[5..].iter().all(|s| *s == 0));
        assert!(!c.read_frame(&mut frame).unwrap());
    }

    #[test]
    fn a_fixture_in_another_format_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stereo.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        w.write_sample(0i16).unwrap();
        w.write_sample(0i16).unwrap();
        w.finalize().unwrap();
        assert!(matches!(
            FileCapture::open(&path, false),
            Err(CaptureError::Format(_))
        ));
    }
}
