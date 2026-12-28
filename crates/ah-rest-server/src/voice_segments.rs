// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's side of VAD-forward endpoints (`specs/Voice-Apps.md` §
//! "Endpoints too slow for a spotter", § "The rolling buffer"; milestone
//! VA-I10).
//!
//! Each endpoint's segments go into a [`SegmentRing`] of the last
//! [`RING_MS`] of audio, under the rolling buffer's rules: memory only, never
//! written to disk or logged, overwritten oldest first, and cleared when the
//! endpoint stops listening or is unpaired. A segment without a hit is never
//! transcribed, stored or logged: nothing here reads the audio except the
//! spotter.

use std::collections::VecDeque;

use ah_voice_endpoint::segment::{ChunkPlace, SAMPLE_RATE};
use chrono::{DateTime, Duration, Utc};

/// The ring holds this much audio: the endpoint's own 30 s.
pub const RING_MS: i64 = 30_000;

/// One chunk as the ring holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingChunk {
    /// The hub's own number for the segment (the endpoint's numbers restart
    /// when it restarts).
    pub segment: u64,
    pub chunk: u32,
    pub start: DateTime<Utc>,
    pub samples: Vec<i16>,
    pub last: bool,
}

impl RingChunk {
    pub fn end(&self) -> DateTime<Utc> {
        self.start + samples_duration(self.samples.len())
    }
}

fn samples_duration(samples: usize) -> Duration {
    Duration::microseconds(samples as i64 * 1_000_000 / i64::from(SAMPLE_RATE))
}

/// Why a chunk is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RingRefusal {
    #[error("the chunk is not the next one of its segment")]
    OutOfOrder,
}

/// The segment that is still arriving: the endpoint's number for it, the
/// hub's, and the next chunk expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Arriving {
    endpoint_segment: u64,
    hub_segment: u64,
    next_chunk: u32,
}

/// One endpoint's last 30 s of segments.
#[derive(Debug, Default)]
pub struct SegmentRing {
    chunks: VecDeque<RingChunk>,
    arriving: Option<Arriving>,
    next_hub_segment: u64,
}

impl SegmentRing {
    /// Add a chunk. Chunk 0 starts a segment (an unfinished one before it is
    /// kept as it is: the endpoint dropped its rest). Any other chunk must be
    /// the next of the segment arriving.
    pub fn push(
        &mut self,
        place: &ChunkPlace,
        samples: Vec<i16>,
    ) -> Result<RingChunk, RingRefusal> {
        let hub_segment = if place.chunk == 0 {
            let hub_segment = self.next_hub_segment;
            self.next_hub_segment += 1;
            self.arriving = Some(Arriving {
                endpoint_segment: place.segment,
                hub_segment,
                next_chunk: 0,
            });
            hub_segment
        } else {
            match self.arriving {
                Some(a) if a.endpoint_segment == place.segment && a.next_chunk == place.chunk => {
                    a.hub_segment
                }
                _ => return Err(RingRefusal::OutOfOrder),
            }
        };
        self.arriving = if place.last {
            None
        } else {
            self.arriving.map(|a| Arriving {
                next_chunk: place.chunk + 1,
                ..a
            })
        };
        let chunk = RingChunk {
            segment: hub_segment,
            chunk: place.chunk,
            start: place.start,
            samples,
            last: place.last,
        };
        self.chunks.push_back(chunk.clone());
        self.evict();
        Ok(chunk)
    }

    /// Keep only the last [`RING_MS`] before the newest audio held: whole
    /// chunks out, and the oldest one trimmed at its front.
    fn evict(&mut self) {
        let Some(newest) = self.chunks.iter().map(RingChunk::end).max() else {
            return;
        };
        let cutoff = newest - Duration::milliseconds(RING_MS);
        while let Some(front) = self.chunks.front_mut() {
            if front.end() <= cutoff {
                self.chunks.pop_front();
                continue;
            }
            if front.start < cutoff {
                let micros = (cutoff - front.start).num_microseconds().unwrap_or(0).max(0) as u64;
                let drop = (micros * u64::from(SAMPLE_RATE)).div_ceil(1_000_000) as usize;
                let drop = drop.min(front.samples.len());
                front.samples.drain(..drop);
                front.start += samples_duration(drop);
            }
            break;
        }
    }

    /// The chunks held, oldest first.
    pub fn chunks(&self) -> impl Iterator<Item = &RingChunk> {
        self.chunks.iter()
    }

    /// The segments with any audio held.
    pub fn segments(&self) -> usize {
        let mut n = 0;
        let mut last = None;
        for c in &self.chunks {
            if last != Some(c.segment) {
                n += 1;
                last = Some(c.segment);
            }
        }
        n
    }

    /// Milliseconds of audio held.
    pub fn held_ms(&self) -> u64 {
        let samples: usize = self.chunks.iter().map(|c| c.samples.len()).sum();
        (samples as u64) * 1000 / u64::from(SAMPLE_RATE)
    }

    /// Forget everything (listening off, unpaired).
    pub fn clear(&mut self) {
        for c in &mut self.chunks {
            c.samples.fill(0);
        }
        self.chunks.clear();
        self.arriving = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-24T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn place(segment: u64, chunk: u32, at_ms: i64, last: bool) -> ChunkPlace {
        ChunkPlace {
            segment,
            chunk,
            start: t0() + Duration::milliseconds(at_ms),
            last,
        }
    }

    fn secs(s: f64) -> Vec<i16> {
        vec![1; (s * f64::from(SAMPLE_RATE)) as usize]
    }

    #[test]
    fn chunks_arrive_in_order_or_are_refused() {
        let mut r = SegmentRing::default();
        r.push(&place(4, 0, 0, false), secs(5.0)).unwrap();
        assert_eq!(
            r.push(&place(4, 2, 10_000, false), secs(1.0)),
            Err(RingRefusal::OutOfOrder)
        );
        assert_eq!(
            r.push(&place(5, 1, 5_000, false), secs(1.0)),
            Err(RingRefusal::OutOfOrder)
        );
        r.push(&place(4, 1, 5_000, true), secs(1.0)).unwrap();
        // After the last chunk, nothing more of that segment.
        assert_eq!(
            r.push(&place(4, 2, 6_000, false), secs(1.0)),
            Err(RingRefusal::OutOfOrder)
        );
        // A restarted endpoint's segment 0 is a new segment on the hub.
        let c = r.push(&place(0, 0, 7_000, true), secs(1.0)).unwrap();
        assert_eq!(c.segment, 1);
        assert_eq!(r.segments(), 2);
        assert_eq!(r.held_ms(), 7_000);
    }

    #[test]
    fn the_ring_holds_exactly_the_last_30_s() {
        let mut r = SegmentRing::default();
        for i in 0..8 {
            r.push(&place(i, 0, i as i64 * 5_000, true), secs(5.0)).unwrap();
        }
        // 40 s sent; the newest audio ends at 40 s, so 10-40 s is held.
        assert_eq!(r.held_ms(), 30_000);
        assert_eq!(
            r.chunks().next().unwrap().start,
            t0() + Duration::seconds(10)
        );
        assert_eq!(r.segments(), 6);
        // A chunk straddling the cutoff is trimmed at its front. The new
        // chunk ends at 47.5 s, so 17.5-47.5 s is the window; the 2.5 s of
        // quiet before it was never sent, so 27.5 s of audio is held.
        r.push(&place(8, 0, 42_500, true), secs(5.0)).unwrap();
        assert_eq!(r.held_ms(), 27_500);
        let first = r.chunks().next().unwrap();
        assert_eq!(first.start, t0() + Duration::milliseconds(17_500));
        assert_eq!(first.samples.len(), 40_000);
    }

    #[test]
    fn clearing_forgets_everything() {
        let mut r = SegmentRing::default();
        r.push(&place(0, 0, 0, false), secs(1.0)).unwrap();
        r.clear();
        assert_eq!(r.held_ms(), 0);
        assert_eq!(r.segments(), 0);
        assert_eq!(
            r.push(&place(0, 1, 1_000, true), secs(1.0)),
            Err(RingRefusal::OutOfOrder)
        );
    }
}
