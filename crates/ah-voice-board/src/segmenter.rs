// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Speech segments from per-frame VAD decisions, cut into the chunks the
//! hub receives (`specs/Voice-Apps.md` § "Endpoints too slow for a spotter",
//! "The segment request").
//!
//! A segment opens after [`Params::min_speech_frames`] speech frames in a
//! row and starts with up to [`Params::pre_roll_frames`] frames before them.
//! It closes after [`Params::hangover_frames`] quiet frames in a row, which
//! it keeps, so gaps between syllables stay inside one segment. While open,
//! it is sent as it is heard, in chunks of at most
//! [`Params::max_chunk_frames`] (5 s).

use std::collections::VecDeque;

use ah_voice_endpoint::segment::MAX_CHUNK_SAMPLES;

use crate::capture::FRAME_SAMPLES;

/// The segmenter's frame counts (20 ms frames).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Params {
    pub pre_roll_frames: usize,
    pub min_speech_frames: usize,
    pub hangover_frames: usize,
    pub max_chunk_frames: usize,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            // 200 ms before the speech, 60 ms of speech to open, 300 ms of
            // quiet to close, 5 s chunks.
            pre_roll_frames: 10,
            min_speech_frames: 3,
            hangover_frames: 15,
            max_chunk_frames: MAX_CHUNK_SAMPLES / FRAME_SAMPLES,
        }
    }
}

/// One chunk of a segment, as the hub receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub segment: u64,
    pub chunk: u32,
    /// The chunk's first sample, counted from the start of listening.
    pub start_sample: u64,
    pub samples: Vec<i16>,
    /// The segment's last chunk.
    pub last: bool,
}

#[derive(Debug)]
struct Open {
    segment: u64,
    chunk: u32,
    chunk_start: u64,
    samples: Vec<i16>,
    frames: usize,
    quiet_run: usize,
}

/// Turns frames into chunks.
#[derive(Debug)]
pub struct Segmenter {
    params: Params,
    /// While no segment is open: the latest frames, for the pre-roll.
    recent: VecDeque<(u64, Vec<i16>)>,
    speech_run: usize,
    open: Option<Open>,
    next_segment: u64,
}

impl Segmenter {
    pub fn new(params: Params) -> Self {
        Self {
            params,
            recent: VecDeque::new(),
            speech_run: 0,
            open: None,
            next_segment: 0,
        }
    }

    /// Whether a segment is open.
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Feed the frame that starts at `start_sample`; returns the chunks it
    /// completes.
    pub fn push(&mut self, start_sample: u64, frame: &[i16], speech: bool) -> Vec<Chunk> {
        let mut out = Vec::new();
        let Some(open) = self.open.as_mut() else {
            self.recent.push_back((start_sample, frame.to_vec()));
            while self.recent.len() > self.params.pre_roll_frames + self.params.min_speech_frames {
                self.recent.pop_front();
            }
            self.speech_run = if speech { self.speech_run + 1 } else { 0 };
            if self.speech_run >= self.params.min_speech_frames {
                let chunk_start = self.recent.front().map(|(s, _)| *s).unwrap_or(start_sample);
                let mut samples = Vec::new();
                let frames = self.recent.len();
                for (_, f) in self.recent.drain(..) {
                    samples.extend_from_slice(&f);
                }
                self.open = Some(Open {
                    segment: self.next_segment,
                    chunk: 0,
                    chunk_start,
                    samples,
                    frames,
                    quiet_run: 0,
                });
                self.next_segment += 1;
                self.speech_run = 0;
            }
            return out;
        };
        open.samples.extend_from_slice(frame);
        open.frames += 1;
        open.quiet_run = if speech { 0 } else { open.quiet_run + 1 };
        if open.quiet_run >= self.params.hangover_frames {
            if let Some(chunk) = self.close() {
                out.push(chunk);
            }
        } else if open.frames >= self.params.max_chunk_frames {
            let next_start = open.chunk_start + open.samples.len() as u64;
            out.push(Chunk {
                segment: open.segment,
                chunk: open.chunk,
                start_sample: open.chunk_start,
                samples: std::mem::take(&mut open.samples),
                last: false,
            });
            open.chunk += 1;
            open.chunk_start = next_start;
            open.frames = 0;
        }
        out
    }

    /// Close the open segment now (playback starts, listening stops, the
    /// input ends): its last chunk, possibly empty. Also forgets the
    /// pre-roll, so audio from before the close never starts a segment.
    pub fn close(&mut self) -> Option<Chunk> {
        self.recent.clear();
        self.speech_run = 0;
        let open = self.open.take()?;
        Some(Chunk {
            segment: open.segment,
            chunk: open.chunk,
            start_sample: open.chunk_start,
            samples: open.samples,
            last: true,
        })
    }
}

/// A whole segment's span in samples: `(segment, start, end)`.
pub fn spans(chunks: &[Chunk]) -> Vec<(u64, u64, u64)> {
    let mut out: Vec<(u64, u64, u64)> = Vec::new();
    for c in chunks {
        let end = c.start_sample + c.samples.len() as u64;
        match out.last_mut() {
            Some(last) if last.0 == c.segment => last.2 = end,
            _ => out.push((c.segment, c.start_sample, end)),
        }
    }
    out
}
