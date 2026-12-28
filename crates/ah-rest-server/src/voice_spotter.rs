// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's spotter for VAD-forward endpoints, and the excerpt it cuts on a
//! hit (`specs/Voice-Apps.md` § "Endpoints too slow for a spotter", § "The
//! rolling buffer"; milestone VA-I10).
//!
//! - [`Spotter`]: scans each chunk as it reaches the endpoint's ring. The
//!   spotter itself is VA-P1's pick among its candidates, which is still
//!   open; until then the hub runs [`StubSpotter`], which is a **stub**: it
//!   reads no audio and hits only where a test scripts it.
//! - [`ExcerptCutter`]: on a hit, cuts the excerpt from the ring exactly as
//!   an endpoint would: from the segment's start, at most `context_before`
//!   before the first hit, never earlier than the oldest audio the ring
//!   holds; to the segment's end, at most 8 s after its first hit. One
//!   excerpt per segment carries every hit inside it, in time order; a
//!   segment still open 8 s after its first hit ends its excerpt there, and
//!   the speech after the cut is a new segment.
//! - [`ExcerptSink`]: where excerpts go next (arbitration, STT, the
//!   verifier). A segment without a hit never reaches it.

use std::fmt::Debug;
use std::sync::Mutex;

use ah_voice_endpoint::config::{CONTEXT_BEFORE_DEFAULT_MS, EndpointEntry, ListenTrigger};
use ah_voice_endpoint::segment::SAMPLE_RATE;
use chrono::{DateTime, Duration, Utc};

use crate::voice_segments::{RingChunk, SegmentRing};

/// How far an excerpt reaches after its first hit.
pub const AFTER_HIT: Duration = Duration::seconds(8);
/// `context_before`'s default and its most.
pub const CONTEXT_BEFORE_DEFAULT: Duration = Duration::seconds(10);
pub const CONTEXT_BEFORE_MAX: Duration = Duration::seconds(30);

/// One spotter hit.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    /// The trigger's id, as the config answer lists it.
    pub trigger: String,
    pub at: DateTime<Utc>,
    pub score: f32,
}

/// Scans the chunks of a VAD-forward endpoint.
pub trait Spotter: Send + Sync + Debug {
    /// The spotter's id, shown in the registry.
    fn id(&self) -> &str;
    /// Whether this is a stand-in, not a measured pick.
    fn is_stub(&self) -> bool;
    /// The hits inside `chunk`, for the triggers in `triggers` only.
    fn scan(&self, endpoint_id: &str, chunk: &RingChunk, triggers: &[ListenTrigger]) -> Vec<Hit>;
}

/// The triggers an endpoint listens for: every trigger word reachable from
/// it (§ The rolling buffer). The hub lists them in the config answer and
/// its own spotter listens for them on a VAD-forward endpoint.
pub trait TriggerSource: Send + Sync + Debug {
    fn triggers_for(&self, device_name: &str, entry: &EndpointEntry) -> Vec<ListenTrigger>;
}

/// No triggers: until enabled voice apps and the Manager register theirs
/// (the runtime handler, VA-I3), no endpoint has a trigger to listen for.
#[derive(Debug, Default)]
pub struct NoTriggers;

impl TriggerSource for NoTriggers {
    fn triggers_for(&self, _: &str, _: &EndpointEntry) -> Vec<ListenTrigger> {
        Vec::new()
    }
}

/// The same triggers for every endpoint (tests).
#[derive(Debug, Default)]
pub struct FixedTriggers(pub Vec<ListenTrigger>);

impl TriggerSource for FixedTriggers {
    fn triggers_for(&self, _: &str, _: &EndpointEntry) -> Vec<ListenTrigger> {
        self.0.clone()
    }
}

/// `context_before` for a hit, from the trigger it names; a trigger no
/// longer listed gets the default.
pub fn context_of(triggers: &[ListenTrigger], hit: &Hit) -> Duration {
    let ms = triggers
        .iter()
        .find(|t| t.id == hit.trigger)
        .map(|t| t.context_before_ms)
        .unwrap_or(CONTEXT_BEFORE_DEFAULT_MS);
    Duration::milliseconds(i64::from(ms))
}

/// The id [`StubSpotter`] reports.
pub const STUB_SPOTTER_ID: &str = "stub (not a VA-P1 pick; VA-P1 is open)";

/// A **stub** spotter: VA-P1 has not picked the hub's spotter yet. It never
/// reads the audio. It hits only at the times a test scripted, per endpoint,
/// and only for a trigger it is told to listen for; unscripted, it never
/// hits, so in use no excerpt is ever cut.
#[derive(Debug, Default)]
pub struct StubSpotter {
    scripted: Mutex<Vec<(String, Hit)>>,
}

impl StubSpotter {
    /// Script a hit for `endpoint_id` at `hit.at` (tests).
    pub fn script(&self, endpoint_id: &str, hit: Hit) {
        self.scripted
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((endpoint_id.to_string(), hit));
    }
}

impl Spotter for StubSpotter {
    fn id(&self) -> &str {
        STUB_SPOTTER_ID
    }

    fn is_stub(&self) -> bool {
        true
    }

    fn scan(&self, endpoint_id: &str, chunk: &RingChunk, triggers: &[ListenTrigger]) -> Vec<Hit> {
        let end = chunk.end();
        self.scripted
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|(e, h)| e == endpoint_id && h.at >= chunk.start && h.at < end)
            .filter(|(_, h)| triggers.iter().any(|t| t.id == h.trigger))
            .map(|(_, h)| h.clone())
            .collect()
    }
}

/// A cut excerpt.
#[derive(Debug, Clone, PartialEq)]
pub struct Excerpt {
    pub endpoint_id: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub samples: Vec<i16>,
    /// Every hit inside it, in time order.
    pub hits: Vec<Hit>,
}

/// Where excerpts go next.
pub trait ExcerptSink: Send + Sync + Debug {
    fn excerpt(&self, excerpt: Excerpt);
}

/// Until the arbiter takes excerpts, they are discarded at once, and only
/// counted.
#[derive(Debug, Default)]
pub struct DiscardExcerpts {
    pub discarded: std::sync::atomic::AtomicU64,
}

impl ExcerptSink for DiscardExcerpts {
    fn excerpt(&self, mut excerpt: Excerpt) {
        excerpt.samples.fill(0);
        self.discarded.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The segment being watched for hits: its start (or the cut it continues
/// from), its first hit, and its hits so far.
#[derive(Debug, Clone)]
struct Watched {
    segment: u64,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    hits: Vec<Hit>,
}

impl Watched {
    fn first_hit(&self) -> Option<DateTime<Utc>> {
        self.hits.first().map(|h| h.at)
    }
}

/// Cuts one endpoint's excerpts.
#[derive(Debug, Default)]
pub struct ExcerptCutter {
    watched: Option<Watched>,
}

/// `context_before`, clamped to its most.
pub fn context_before(requested: Option<Duration>) -> Duration {
    requested
        .unwrap_or(CONTEXT_BEFORE_DEFAULT)
        .clamp(Duration::zero(), CONTEXT_BEFORE_MAX)
}

impl ExcerptCutter {
    /// The chunk `chunk` was just added to `ring`, and `hits` are the
    /// spotter's hits inside it. Returns the excerpts it completes.
    pub fn on_chunk(
        &mut self,
        endpoint_id: &str,
        ring: &SegmentRing,
        chunk: &RingChunk,
        mut hits: Vec<Hit>,
        context_of: &dyn Fn(&Hit) -> Duration,
    ) -> Vec<Excerpt> {
        let mut out = Vec::new();
        hits.sort_by_key(|h| h.at);
        // A new segment: one the endpoint left unfinished is cut where its
        // audio ends.
        let continues = self.watched.as_ref().is_some_and(|w| w.segment == chunk.segment);
        if !continues {
            if let Some(w) = self.watched.take() {
                out.extend(cut(endpoint_id, ring, w.clone(), w.end, context_of));
            }
            self.watched = Some(Watched {
                segment: chunk.segment,
                start: chunk.start,
                end: chunk.end(),
                hits: Vec::new(),
            });
        }
        let mut pending: std::collections::VecDeque<Hit> = hits.into();
        loop {
            let w = self.watched.as_mut().expect("a watched segment");
            w.end = chunk.end();
            // Hits before the 8 s cut belong to this excerpt.
            while let Some(h) = pending.front() {
                if w.first_hit().is_some_and(|first| h.at >= first + AFTER_HIT) {
                    break;
                }
                w.hits.push(pending.pop_front().expect("a front hit"));
            }
            let Some(first) = w.first_hit() else {
                break;
            };
            let cut_at = first + AFTER_HIT;
            if chunk.end() < cut_at {
                break;
            }
            // The audio reached 8 s after the first hit: the excerpt ends
            // there, and the speech after it is a new segment from the cut.
            let done = self.watched.replace(Watched {
                segment: chunk.segment,
                start: cut_at,
                end: chunk.end(),
                hits: Vec::new(),
            });
            out.extend(cut(
                endpoint_id,
                ring,
                done.expect("a watched segment"),
                cut_at,
                context_of,
            ));
        }
        if chunk.last {
            if let Some(w) = self.watched.take() {
                out.extend(cut(endpoint_id, ring, w, chunk.end(), context_of));
            }
        }
        out
    }

    /// Forget the watched segment (listening off, unpaired).
    pub fn clear(&mut self) {
        self.watched = None;
    }
}

/// The excerpt of `w` ending at `end`, or nothing without a hit.
fn cut(
    endpoint_id: &str,
    ring: &SegmentRing,
    w: Watched,
    end: DateTime<Utc>,
    context_of: &dyn Fn(&Hit) -> Duration,
) -> Option<Excerpt> {
    let first = w.first_hit()?;
    // The first hit's trigger says how far back its excerpt may reach.
    let context = context_before(Some(context_of(&w.hits[0])));
    let oldest = ring.chunks().next().map(|c| c.start).unwrap_or(w.start);
    let start = w.start.max(first - context).max(oldest);
    Some(Excerpt {
        endpoint_id: endpoint_id.to_string(),
        start,
        end,
        samples: samples_between(ring, start, end),
        hits: w.hits,
    })
}

fn sample_index(from: DateTime<Utc>, at: DateTime<Utc>) -> i64 {
    let micros = (at - from).num_microseconds().unwrap_or(i64::MAX / 2);
    micros.saturating_mul(i64::from(SAMPLE_RATE)) / 1_000_000
}

/// The ring's audio within `[start, end)`.
pub fn samples_between(ring: &SegmentRing, start: DateTime<Utc>, end: DateTime<Utc>) -> Vec<i16> {
    let mut out = Vec::new();
    for c in ring.chunks() {
        if c.end() <= start || c.start >= end {
            continue;
        }
        let len = c.samples.len() as i64;
        let from = sample_index(c.start, start).clamp(0, len) as usize;
        let to = sample_index(c.start, end).clamp(0, len) as usize;
        out.extend_from_slice(&c.samples[from..to]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_voice_endpoint::segment::ChunkPlace;

    fn t(secs: f64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-24T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
            + Duration::milliseconds((secs * 1000.0) as i64)
    }

    fn hit(secs: f64) -> Hit {
        Hit {
            trigger: "app-a/0".into(),
            at: t(secs),
            score: 0.9,
        }
    }

    /// Feed a segment of `chunks` chunks of `len` s each, from `start`; returns
    /// the excerpts.
    #[allow(clippy::too_many_arguments)]
    fn feed(
        ring: &mut SegmentRing,
        cutter: &mut ExcerptCutter,
        spotter: &StubSpotter,
        segment: u64,
        start: f64,
        chunks: u32,
        len: f64,
        last: bool,
        context: Duration,
    ) -> Vec<Excerpt> {
        let mut out = Vec::new();
        for k in 0..chunks {
            let place = ChunkPlace {
                segment,
                chunk: k,
                start: t(start + f64::from(k) * len),
                last: last && k + 1 == chunks,
            };
            // Each sample holds its own index in the segment, mod 30000, so an
            // excerpt's bounds can be read from its samples.
            let first = (f64::from(k) * len * 16_000.0) as i64;
            let samples: Vec<i16> =
                (0..(len * 16_000.0) as i64).map(|i| ((first + i) % 30_000) as i16).collect();
            // Received on time: as its last sample is heard.
            let received = t(start + f64::from(k + 1) * len);
            let chunk = ring.push(&place, samples, received).unwrap();
            let hits = spotter.scan(
                "ep-1",
                &chunk,
                &[ListenTrigger::new("app-a/0", "wake", None)],
            );
            out.extend(cutter.on_chunk("ep-1", ring, &chunk, hits, &|_: &Hit| context));
        }
        out
    }

    fn secs_of(e: &Excerpt) -> (f64, f64) {
        let s = |d: DateTime<Utc>| (d - t(0.0)).num_milliseconds() as f64 / 1000.0;
        (s(e.start), s(e.end))
    }

    #[test]
    fn the_stub_is_labelled_and_never_hits_unscripted() {
        let stub = StubSpotter::default();
        assert!(stub.is_stub());
        assert!(stub.id().contains("stub"));
        let (mut r, mut c) = (SegmentRing::default(), ExcerptCutter::default());
        let out = feed(
            &mut r,
            &mut c,
            &stub,
            0,
            0.0,
            3,
            5.0,
            true,
            CONTEXT_BEFORE_DEFAULT,
        );
        assert!(
            out.is_empty(),
            "a segment without a hit never leaves the ring"
        );
    }

    #[test]
    fn only_listed_triggers_hit_and_each_gives_its_own_context() {
        let stub = StubSpotter::default();
        stub.script(
            "ep-1",
            Hit {
                trigger: "app-b/0".into(),
                at: t(1.0),
                score: 0.9,
            },
        );
        let (mut r, mut c) = (SegmentRing::default(), ExcerptCutter::default());
        let out = feed(
            &mut r,
            &mut c,
            &stub,
            0,
            0.0,
            1,
            3.0,
            true,
            CONTEXT_BEFORE_DEFAULT,
        );
        assert!(out.is_empty(), "app-b/0 is not listed for the endpoint");
        let listed = [
            ListenTrigger::new("app-a/0", "wake", Some(2_000)),
            ListenTrigger::new("app-b/0", "other", None),
        ];
        assert_eq!(context_of(&listed, &hit(0.0)), Duration::seconds(2));
        let unlisted = Hit {
            trigger: "gone".into(),
            ..hit(0.0)
        };
        assert_eq!(context_of(&listed, &unlisted), CONTEXT_BEFORE_DEFAULT);
    }

    #[test]
    fn a_hit_cuts_from_the_segment_start_to_its_end() {
        let stub = StubSpotter::default();
        stub.script("ep-1", hit(4.0));
        stub.script("ep-2", hit(1.0));
        let (mut r, mut c) = (SegmentRing::default(), ExcerptCutter::default());
        let out = feed(
            &mut r,
            &mut c,
            &stub,
            0,
            0.0,
            1,
            6.0,
            true,
            CONTEXT_BEFORE_DEFAULT,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(secs_of(&out[0]), (0.0, 6.0));
        assert_eq!(out[0].samples.len(), 96_000);
        assert_eq!(out[0].hits, vec![hit(4.0)]);
    }

    #[test]
    fn the_start_is_at_most_context_before_the_hit() {
        let stub = StubSpotter::default();
        stub.script("ep-1", hit(15.0));
        let (mut r, mut c) = (SegmentRing::default(), ExcerptCutter::default());
        let out = feed(
            &mut r,
            &mut c,
            &stub,
            0,
            0.0,
            4,
            5.0,
            true,
            CONTEXT_BEFORE_DEFAULT,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(secs_of(&out[0]), (5.0, 20.0));
        // Its first sample is the segment's sample at 5 s.
        assert_eq!(out[0].samples[0], (5 * 16_000 % 30_000) as i16);
        assert_eq!(
            context_before(Some(Duration::seconds(60))),
            CONTEXT_BEFORE_MAX
        );
        assert_eq!(context_before(None), CONTEXT_BEFORE_DEFAULT);
    }

    #[test]
    fn one_excerpt_per_segment_carries_every_hit_in_order() {
        let stub = StubSpotter::default();
        stub.script("ep-1", hit(5.0));
        stub.script("ep-1", hit(2.0));
        let (mut r, mut c) = (SegmentRing::default(), ExcerptCutter::default());
        let out = feed(
            &mut r,
            &mut c,
            &stub,
            0,
            0.0,
            1,
            7.0,
            true,
            CONTEXT_BEFORE_DEFAULT,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].hits, vec![hit(2.0), hit(5.0)]);
        assert_eq!(secs_of(&out[0]), (0.0, 7.0));
    }

    #[test]
    fn a_long_segment_is_cut_8_s_after_its_first_hit() {
        let stub = StubSpotter::default();
        stub.script("ep-1", hit(3.0));
        stub.script("ep-1", hit(20.0));
        let (mut r, mut c) = (SegmentRing::default(), ExcerptCutter::default());
        let out = feed(
            &mut r,
            &mut c,
            &stub,
            0,
            0.0,
            5,
            5.0,
            true,
            CONTEXT_BEFORE_DEFAULT,
        );
        // 0-11 s for the hit at 3 s, as soon as the audio reaches 11 s; then
        // the speech after the cut is a new segment from 11 s, whose hit at
        // 20 s takes it from 11 s (not 10 s) to the end at 25 s.
        assert_eq!(out.len(), 2);
        assert_eq!(secs_of(&out[0]), (0.0, 11.0));
        assert_eq!(out[0].hits, vec![hit(3.0)]);
        assert_eq!(out[0].samples.len(), 11 * 16_000);
        assert_eq!(secs_of(&out[1]), (11.0, 25.0));
        assert_eq!(out[1].hits, vec![hit(20.0)]);
    }

    #[test]
    fn the_excerpt_never_reaches_past_the_ring() {
        let stub = StubSpotter::default();
        stub.script("ep-1", hit(38.0));
        let (mut r, mut c) = (SegmentRing::default(), ExcerptCutter::default());
        let context = context_before(Some(Duration::seconds(30)));
        let out = feed(&mut r, &mut c, &stub, 0, 0.0, 8, 5.0, true, context);
        // The ring holds 10-40 s; 38 s - 30 s = 8 s is gone.
        assert_eq!(out.len(), 1);
        assert_eq!(secs_of(&out[0]), (10.0, 40.0));
        assert_eq!(out[0].samples.len(), 30 * 16_000);
    }

    #[test]
    fn a_segment_the_endpoint_left_unfinished_is_cut_where_it_ends() {
        let stub = StubSpotter::default();
        stub.script("ep-1", hit(1.0));
        let (mut r, mut c) = (SegmentRing::default(), ExcerptCutter::default());
        // Segment 0: two chunks, no last one (the endpoint lost the rest).
        let out = feed(
            &mut r,
            &mut c,
            &stub,
            0,
            0.0,
            1,
            2.0,
            false,
            CONTEXT_BEFORE_DEFAULT,
        );
        assert!(out.is_empty());
        let out = feed(
            &mut r,
            &mut c,
            &stub,
            1,
            5.0,
            1,
            1.0,
            true,
            CONTEXT_BEFORE_DEFAULT,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(secs_of(&out[0]), (0.0, 2.0));
    }
}
