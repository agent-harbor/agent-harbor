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
//!
//! The ring never trusts the endpoint's `start` times alone. Three bounds
//! hold whatever they say:
//! - at most [`MAX_SAMPLES`], the samples of 30 s, are held;
//! - no audio is held longer than 30 s after the hub received it, by the
//!   hub's own clock, also when the endpoint falls silent
//!   ([`SegmentRing::expire`]);
//! - starts move forward. A chunk that starts before the audio held, by more
//!   than [`START_SLACK_MS`], is refused within a segment
//!   ([`RingRefusal::WentBack`]); as the first chunk of a segment it means
//!   that the endpoint's clock went back, so the ring is cleared and starts
//!   again from it. A board whose clock is corrected recovers by itself: it
//!   loses at most the segment arriving and the audio held.

use std::collections::VecDeque;

use ah_voice_endpoint::segment::{ChunkPlace, SAMPLE_RATE};
use chrono::{DateTime, Duration, Utc};

/// The ring holds this much audio: the endpoint's own 30 s.
pub const RING_MS: i64 = 30_000;

/// The samples of [`RING_MS`]: the most a ring holds.
pub const MAX_SAMPLES: usize = (RING_MS as usize) * (SAMPLE_RATE as usize) / 1000;

/// How far a chunk may start before the end of the audio held and still
/// count as moving forward: the query gives `start` in milliseconds.
pub const START_SLACK_MS: i64 = 10;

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
    /// When the hub received it, by the hub's clock: the time of its last
    /// sample there.
    pub received: DateTime<Utc>,
}

impl RingChunk {
    pub fn end(&self) -> DateTime<Utc> {
        self.start + samples_duration(self.samples.len())
    }

    /// The time of its first sample by the hub's clock.
    fn received_start(&self) -> DateTime<Utc> {
        self.received - samples_duration(self.samples.len())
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
    #[error("the chunk starts before the audio already held of its segment")]
    WentBack,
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
    /// Counts the clears, so that what reads the ring by time (the excerpt
    /// cutter) can tell that its times no longer apply.
    cleared: u64,
}

impl SegmentRing {
    /// Add a chunk the hub received at `now`. Chunk 0 starts a segment (an
    /// unfinished one before it is kept as it is: the endpoint dropped its
    /// rest). Any other chunk must be the next of the segment arriving.
    pub fn push(
        &mut self,
        place: &ChunkPlace,
        samples: Vec<i16>,
        now: DateTime<Utc>,
    ) -> Result<RingChunk, RingRefusal> {
        let went_back = self
            .chunks
            .back()
            .is_some_and(|held| place.start < held.end() - Duration::milliseconds(START_SLACK_MS));
        let hub_segment = if place.chunk == 0 {
            if went_back {
                // The endpoint's clock went back: the times held no longer
                // compare with the new ones.
                self.clear();
            }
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
                    if went_back {
                        self.arriving = None;
                        return Err(RingRefusal::WentBack);
                    }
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
            received: now,
        };
        self.chunks.push_back(chunk.clone());
        if let Some(newest) = self.chunks.iter().map(RingChunk::end).max() {
            self.drop_before(newest - Duration::milliseconds(RING_MS), |c| {
                (c.start, c.end())
            });
        }
        self.expire(now);
        self.bound_samples();
        Ok(chunk)
    }

    /// Drop the audio the hub received more than [`RING_MS`] before `now`,
    /// by its own clock.
    pub fn expire(&mut self, now: DateTime<Utc>) {
        self.drop_before(now - Duration::milliseconds(RING_MS), |c| {
            (c.received_start(), c.received)
        });
    }

    /// Drop the audio before `cutoff`, with `span` giving a chunk's first
    /// and end times: whole chunks out, and the oldest one trimmed at its
    /// front.
    fn drop_before(
        &mut self,
        cutoff: DateTime<Utc>,
        span: impl Fn(&RingChunk) -> (DateTime<Utc>, DateTime<Utc>),
    ) {
        while let Some(front) = self.chunks.front() {
            let (start, end) = span(front);
            if end <= cutoff {
                self.pop_front();
                continue;
            }
            if start < cutoff {
                let micros = (cutoff - start).num_microseconds().unwrap_or(0).max(0) as u64;
                let drop = (micros * u64::from(SAMPLE_RATE)).div_ceil(1_000_000) as usize;
                self.drop_front_samples(drop);
            }
            break;
        }
    }

    /// Hold at most [`MAX_SAMPLES`], dropping the oldest.
    fn bound_samples(&mut self) {
        let mut held: usize = self.chunks.iter().map(|c| c.samples.len()).sum();
        while held > MAX_SAMPLES {
            let Some(front) = self.chunks.front() else {
                break;
            };
            let excess = held - MAX_SAMPLES;
            if front.samples.len() <= excess {
                held -= front.samples.len();
                self.pop_front();
            } else {
                self.drop_front_samples(excess);
                held = MAX_SAMPLES;
            }
        }
    }

    fn pop_front(&mut self) {
        if let Some(mut c) = self.chunks.pop_front() {
            c.samples.fill(0);
        }
    }

    /// Drop the first `n` samples of the oldest chunk (all of it at most).
    fn drop_front_samples(&mut self, n: usize) {
        if let Some(front) = self.chunks.front_mut() {
            let n = n.min(front.samples.len());
            front.samples[..n].fill(0);
            front.samples.drain(..n);
            front.start += samples_duration(n);
            if front.samples.is_empty() {
                self.chunks.pop_front();
            }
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

    /// The samples held.
    pub fn samples(&self) -> usize {
        self.chunks.iter().map(|c| c.samples.len()).sum()
    }

    /// Milliseconds of audio held.
    pub fn held_ms(&self) -> u64 {
        (self.samples() as u64) * 1000 / u64::from(SAMPLE_RATE)
    }

    /// How many times the ring was cleared.
    pub fn clears(&self) -> u64 {
        self.cleared
    }

    /// Forget everything (listening off, unpaired, the endpoint's clock went
    /// back).
    pub fn clear(&mut self) {
        for c in &mut self.chunks {
            c.samples.fill(0);
        }
        self.chunks.clear();
        self.arriving = None;
        self.cleared += 1;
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

    /// When a timely endpoint's chunk reaches the hub: as its last sample is
    /// heard.
    fn on_time(p: &ChunkPlace, samples: &[i16]) -> DateTime<Utc> {
        p.start + samples_duration(samples.len())
    }

    /// Push a chunk received on time.
    fn push(
        r: &mut SegmentRing,
        p: ChunkPlace,
        samples: Vec<i16>,
    ) -> Result<RingChunk, RingRefusal> {
        let now = on_time(&p, &samples);
        r.push(&p, samples, now)
    }

    #[test]
    fn chunks_arrive_in_order_or_are_refused() {
        let mut r = SegmentRing::default();
        push(&mut r, place(4, 0, 0, false), secs(5.0)).unwrap();
        assert_eq!(
            push(&mut r, place(4, 2, 10_000, false), secs(1.0)),
            Err(RingRefusal::OutOfOrder)
        );
        assert_eq!(
            push(&mut r, place(5, 1, 5_000, false), secs(1.0)),
            Err(RingRefusal::OutOfOrder)
        );
        push(&mut r, place(4, 1, 5_000, true), secs(1.0)).unwrap();
        // After the last chunk, nothing more of that segment.
        assert_eq!(
            push(&mut r, place(4, 2, 6_000, false), secs(1.0)),
            Err(RingRefusal::OutOfOrder)
        );
        // A restarted endpoint's segment 0 is a new segment on the hub.
        let c = push(&mut r, place(0, 0, 7_000, true), secs(1.0)).unwrap();
        assert_eq!(c.segment, 1);
        assert_eq!(r.segments(), 2);
        assert_eq!(r.held_ms(), 7_000);
    }

    #[test]
    fn the_ring_holds_exactly_the_last_30_s() {
        let mut r = SegmentRing::default();
        for i in 0..8 {
            push(&mut r, place(i, 0, i as i64 * 5_000, true), secs(5.0)).unwrap();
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
        push(&mut r, place(8, 0, 42_500, true), secs(5.0)).unwrap();
        assert_eq!(r.held_ms(), 27_500);
        let first = r.chunks().next().unwrap();
        assert_eq!(first.start, t0() + Duration::milliseconds(17_500));
        assert_eq!(first.samples.len(), 40_000);
    }

    #[test]
    fn clearing_forgets_everything() {
        let mut r = SegmentRing::default();
        push(&mut r, place(0, 0, 0, false), secs(1.0)).unwrap();
        r.clear();
        assert_eq!(r.held_ms(), 0);
        assert_eq!(r.segments(), 0);
        assert_eq!(
            push(&mut r, place(0, 1, 1_000, true), secs(1.0)),
            Err(RingRefusal::OutOfOrder)
        );
    }

    #[test]
    fn starts_that_repeat_hold_one_chunk_and_never_more_than_30_s() {
        let mut r = SegmentRing::default();
        // Every segment says it starts at 0, and all arrive at once: each
        // one goes back over the last, so the ring starts again from it.
        let now = t0() + Duration::seconds(5);
        for i in 0..20 {
            r.push(&place(i, 0, 0, true), secs(5.0), now).unwrap();
        }
        assert_eq!(r.samples(), 80_000);
        assert_eq!(r.segments(), 1);
        assert_eq!(r.clears(), 19);
        // Within a segment, a chunk that repeats its start is refused, and
        // so is the rest of that segment.
        r.push(&place(30, 0, 0, false), secs(5.0), now).unwrap();
        assert_eq!(
            r.push(&place(30, 1, 0, false), secs(5.0), now),
            Err(RingRefusal::WentBack)
        );
        assert_eq!(
            r.push(&place(30, 2, 5_000, false), secs(5.0), now),
            Err(RingRefusal::OutOfOrder)
        );
        assert_eq!(r.samples(), 80_000);
        // Negative control: a segment that moves on is taken beside it.
        r.push(&place(31, 0, 5_000, true), secs(5.0), now).unwrap();
        assert_eq!(r.samples(), 160_000);
        assert_eq!(r.segments(), 2);
    }

    #[test]
    fn overlapping_starts_within_the_slack_hold_at_most_30_s_of_samples() {
        let mut r = SegmentRing::default();
        // 20 ms chunks, each starting 9 ms before the last one ends: within
        // the slack, so all are taken, yet each moves time on by 11 ms only.
        let n = 4_000;
        for k in 0..n {
            let last = k == n - 1;
            push(&mut r, place(0, k, i64::from(k) * 11, last), secs(0.02)).unwrap();
        }
        assert_eq!(r.samples(), MAX_SAMPLES);
        assert_eq!(r.held_ms(), 30_000);
    }

    #[test]
    fn a_start_far_ahead_keeps_no_older_audio_and_the_next_honest_one_recovers() {
        let mut r = SegmentRing::default();
        push(&mut r, place(0, 0, 0, true), secs(5.0)).unwrap();
        let ahead = 10 * 24 * 3_600_000;
        // Received now, by the hub's clock, whatever the start says.
        let now = t0() + Duration::seconds(6);
        r.push(&place(1, 0, ahead, true), secs(5.0), now).unwrap();
        assert_eq!(r.samples(), 80_000);
        assert_eq!(
            r.chunks().next().unwrap().start,
            place(1, 0, ahead, true).start
        );
        // The endpoint's real next segment goes back from there: the ring
        // starts again from it, and holds it alone.
        push(&mut r, place(2, 0, 7_000, true), secs(2.0)).unwrap();
        assert_eq!(r.samples(), 32_000);
        assert_eq!(
            r.chunks().next().unwrap().start,
            t0() + Duration::seconds(7)
        );
    }

    #[test]
    fn a_silent_endpoint_keeps_nothing_past_30_s_by_the_hubs_clock() {
        let mut r = SegmentRing::default();
        let received = t0() + Duration::seconds(5);
        // The start is far ahead, so the endpoint's own times keep it; only
        // the hub's clock lets it go.
        r.push(&place(0, 0, 3_600_000, true), secs(5.0), received).unwrap();
        r.expire(received + Duration::seconds(25));
        assert_eq!(r.samples(), 80_000);
        // Its first sample reached the hub 5 s before its last: at 27.5 s,
        // the oldest 2.5 s of it are 30 s old.
        r.expire(received + Duration::milliseconds(27_500));
        assert_eq!(r.samples(), 40_000);
        r.expire(received + Duration::seconds(30));
        assert_eq!(r.samples(), 0);
        assert_eq!(r.segments(), 0);
    }

    #[test]
    fn a_board_whose_clock_is_corrected_recovers_by_itself() {
        // The hub's clock runs on; the board's steps back an hour, back
        // 20 s, or forward an hour, and the board restarts from it.
        for step_ms in [-3_600_000_i64, -20_000, 3_600_000] {
            let mut r = SegmentRing::default();
            for i in 0..3 {
                push(&mut r, place(i, 0, i as i64 * 5_000, true), secs(5.0)).unwrap();
            }
            assert_eq!(r.samples(), 240_000, "step {step_ms}");
            let base = 15_000 + step_ms;
            for i in 0..3 {
                let hub_now = t0() + Duration::seconds(20 + i as i64 * 5);
                r.push(
                    &place(i, 0, base + i as i64 * 5_000, true),
                    secs(5.0),
                    hub_now,
                )
                .unwrap_or_else(|e| panic!("step {step_ms}, segment {i}: {e}"));
            }
            // Only the corrected segments are held, all of them.
            assert_eq!(r.samples(), 240_000, "step {step_ms}");
            assert_eq!(r.segments(), 3, "step {step_ms}");
            assert_eq!(
                r.chunks().next().unwrap().start,
                t0() + Duration::milliseconds(base),
                "step {step_ms}"
            );
            assert_eq!(r.clears(), u64::from(step_ms < 0), "step {step_ms}");
        }
    }
}
