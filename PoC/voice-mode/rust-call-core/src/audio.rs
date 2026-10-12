// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Microphone capture and speaker playback (cpal).

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::mpsc::UnboundedSender;

pub fn resample_linear(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let out_len = (input.len() as u64 * to as u64 / from as u64) as usize;
    let step = from as f64 / to as f64;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * step;
            let idx = pos as usize;
            let frac = (pos - idx as f64) as f32;
            let a = input[idx.min(input.len() - 1)];
            let b = input[(idx + 1).min(input.len() - 1)];
            a + (b - a) * frac
        })
        .collect()
}

/// Streaming linear resampler for the mic (keeps fractional phase across
/// callbacks so 48 kHz -> 16 kHz has no seams).
struct StreamResampler {
    step: f64,
    pos: f64,
    last: f32,
}

impl StreamResampler {
    fn new(from: u32, to: u32) -> Self {
        Self {
            step: from as f64 / to as f64,
            pos: 0.0,
            last: 0.0,
        }
    }
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        // Positions are relative to `input[0]`; index -1 is `self.last`.
        while self.pos < input.len() as f64 - 1.0 {
            let idx = self.pos.floor();
            let frac = (self.pos - idx) as f32;
            let i = idx as isize;
            let a = if i < 0 { self.last } else { input[i as usize] };
            let b = input[(i + 1) as usize];
            out.push(a + (b - a) * frac);
            self.pos += self.step;
        }
        self.pos -= input.len() as f64;
        if let Some(l) = input.last() {
            self.last = *l;
        }
    }
}

/// Mic frames at 16 kHz mono, with the capture instant of the last sample.
pub type MicFrame = (Vec<f32>, Instant);

pub fn start_mic(tx: UnboundedSender<MicFrame>) -> anyhow::Result<(cpal::Stream, String)> {
    let host = cpal::default_host();
    let device = host.default_input_device().ok_or_else(|| anyhow::anyhow!("no input device"))?;
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "default input".into());
    let supported = device.default_input_config()?;
    let rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    let config: cpal::StreamConfig = supported.config();
    let mut rs = StreamResampler::new(rate, 16_000);
    let mut mono = Vec::new();
    let mut out = Vec::new();
    let mut handle = move |data: &[f32]| {
        mono.clear();
        mono.extend(data.chunks(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
        out.clear();
        rs.process(&mono, &mut out);
        let _ = tx.send((out.clone(), Instant::now()));
    };
    let err = |e| eprintln!("mic stream error: {e}");
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => {
            device.build_input_stream(&config, move |d: &[f32], _: &_| handle(d), err, None)?
        }
        cpal::SampleFormat::I16 => {
            let mut tmp = Vec::new();
            device.build_input_stream(
                &config,
                move |d: &[i16], _: &_| {
                    tmp.clear();
                    tmp.extend(d.iter().map(|s| *s as f32 / 32768.0));
                    handle(&tmp)
                },
                err,
                None,
            )?
        }
        f => anyhow::bail!("unsupported mic sample format {f}"),
    };
    stream.play()?;
    Ok((stream, format!("{name} @ {rate} Hz x{channels}")))
}

/// Shared playback state, read by the call controller for barge-in decisions.
#[derive(Default)]
pub struct PlayerState {
    queue: VecDeque<f32>,
    /// Turn whose first sample has not reached the device yet.
    pending_first: Option<u64>,
    /// (turn, instant the first sample was handed to the device).
    pub first_played: Vec<(u64, Instant)>,
    /// Recent per-callback output RMS, for echo estimation.
    pub recent_rms: VecDeque<(Instant, f32)>,
    pub last_audio_at: Option<Instant>,
}

#[derive(Clone)]
pub struct Player {
    pub state: Arc<Mutex<PlayerState>>,
    pub rate: u32,
}

impl Player {
    pub fn start() -> anyhow::Result<(cpal::Stream, Player, String)> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow::anyhow!("no output device"))?;
        let name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "default output".into());
        let supported = device.default_output_config()?;
        let rate = supported.sample_rate();
        let channels = supported.channels() as usize;
        if supported.sample_format() != cpal::SampleFormat::F32 {
            anyhow::bail!(
                "output format {} not supported by this PoC",
                supported.sample_format()
            );
        }
        let state = Arc::new(Mutex::new(PlayerState::default()));
        let st = state.clone();
        let stream = device.build_output_stream(
            &supported.config(),
            move |out: &mut [f32], _: &_| {
                let mut s = st.lock().unwrap();
                let mut sum = 0f32;
                let mut had_audio = false;
                for frame in out.chunks_mut(channels) {
                    let v = s.queue.pop_front();
                    if v.is_some() {
                        had_audio = true;
                    }
                    let v = v.unwrap_or(0.0);
                    sum += v * v;
                    frame.iter_mut().for_each(|x| *x = v);
                }
                let now = Instant::now();
                if had_audio {
                    if let Some(turn) = s.pending_first.take() {
                        s.first_played.push((turn, now));
                    }
                    s.last_audio_at = Some(now);
                }
                let frames = (out.len() / channels).max(1);
                s.recent_rms.push_back((now, (sum / frames as f32).sqrt()));
                while s
                    .recent_rms
                    .front()
                    .is_some_and(|(t, _)| now.duration_since(*t).as_millis() > 1000)
                {
                    s.recent_rms.pop_front();
                }
            },
            |e| eprintln!("output stream error: {e}"),
            None,
        )?;
        stream.play()?;
        Ok((
            stream,
            Player { state, rate },
            format!("{name} @ {rate} Hz x{channels}"),
        ))
    }

    pub fn enqueue(&self, turn: u64, samples: &[f32], sample_rate: u32) {
        let resampled = resample_linear(samples, sample_rate, self.rate);
        let mut s = self.state.lock().unwrap();
        if s.queue.is_empty() {
            s.pending_first = Some(turn);
        }
        s.queue.extend(resampled);
    }

    pub fn stop(&self) {
        let mut s = self.state.lock().unwrap();
        s.queue.clear();
        s.pending_first = None;
    }

    pub fn is_playing(&self) -> bool {
        !self.state.lock().unwrap().queue.is_empty()
    }

    /// Peak output RMS over the last `ms` milliseconds.
    pub fn recent_peak_rms(&self, ms: u128) -> f32 {
        let s = self.state.lock().unwrap();
        let now = Instant::now();
        s.recent_rms
            .iter()
            .filter(|(t, _)| now.duration_since(*t).as_millis() <= ms)
            .fold(0f32, |m, (_, r)| m.max(*r))
    }

    pub fn take_first_played(&self) -> Vec<(u64, Instant)> {
        std::mem::take(&mut self.state.lock().unwrap().first_played)
    }

    pub fn last_audio_at(&self) -> Option<Instant> {
        self.state.lock().unwrap().last_audio_at
    }
}

pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}
