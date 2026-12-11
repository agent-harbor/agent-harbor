// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pacing for clients of which a host runs one per session: when they poll
//! the hub and when they reconnect to it (`specs/Auto-Daemonization.md`
//! AD-AREQ9, RA-M11 in `milestones/2026-11-25-Single-Instance-Work`).
//!
//! A fleet host runs a couple of hundred session wrappers, each polling the
//! hub and holding a stream to it. Without pacing, a hub restart brings all
//! of them back at the same moment, and a fixed poll period keeps them in
//! step afterwards. The hub is then busiest exactly while it is starting or
//! failing. Three rules spread the load:
//!
//! - **The reconnect spread** ([`reconnect_spread`]): after a stream that
//!   was up ends, the client waits a time drawn uniformly over
//!   0..[`RECONNECT_SPREAD`] ("full jitter"), so a restart's reconnects
//!   arrive over half a minute rather than at once.
//! - **The period jitter** ([`jittered_period`]): every wait of a periodic
//!   poll is drawn again, uniformly within ±[`PERIOD_JITTER_PERCENT`] % of
//!   the period. Clients that once polled together drift apart rather than
//!   stay in step.
//! - **The backoff** ([`Backoff`]): while the hub is failing (a `5xx` or
//!   `429` answer, a timeout, a refused or dropped connection:
//!   [`HubFailure::Failing`]), each wait is drawn uniformly from zero to a
//!   step that starts at [`BACKOFF_BASE`] and doubles up to [`BACKOFF_CAP`].
//!   A success resets it. A wait is never shorter than the hub's
//!   `Retry-After`, honoured up to [`MAX_RETRY_AFTER`].
//!
//! [`PollPacer`] applies them to a periodic poll, and [`StreamPacer`] to a
//! stream the client holds open. Both take the random source as an
//! argument, so a test draws from a seeded one and runs a fleet's restart
//! on a simulated clock ([`tests`]).
//!
//! The full-jitter backoff follows "Exponential Backoff And Jitter"
//! (<https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/>).
//! `Retry-After` is RFC 9110 §10.2.3
//! (<https://www.rfc-editor.org/rfc/rfc9110#section-10.2.3>).

use std::time::{Duration, SystemTime};

use rand::Rng;

use crate::error::RestClientError;

/// The longest wait of the reconnect spread ([`reconnect_spread`]).
pub const RECONNECT_SPREAD: Duration = Duration::from_secs(30);

/// The longest wait before a stream's first connection
/// ([`StreamPacer::first_wait`]). Short, so a session's data shows almost at
/// once; long enough that a fleet relaunching every wrapper together
/// connects over seconds rather than in one instant.
pub const FIRST_CONNECT_SPREAD: Duration = Duration::from_secs(3);

/// How far a periodic wait may stray from its period, in percent
/// ([`jittered_period`]).
pub const PERIOD_JITTER_PERCENT: u32 = 20;

/// The first step of the hub backoff ([`Backoff`]).
pub const BACKOFF_BASE: Duration = Duration::from_secs(1);

/// The longest wait a stream draws while the hub is failing
/// ([`StreamPacer`]).
pub const BACKOFF_CAP: Duration = Duration::from_secs(60);

/// The longest backoff step of a periodic poll ([`PollPacer`]). Its steps
/// start at the period, so with a 30 s period a cap of 60 s would barely
/// slow it.
pub const POLL_BACKOFF_CAP: Duration = Duration::from_secs(2 * 60);

/// The longest wait a stream draws while the hub refuses its session
/// ([`HubFailure::Refused`], [`StreamPacer`]). The hub may refuse a session
/// for hours (one it never serves), and minutes between attempts keep that
/// negligible.
pub const REFUSED_BACKOFF_CAP: Duration = Duration::from_secs(5 * 60);

/// The longest `Retry-After` a client honours ([`bounded_retry_after`]).
/// A hub that asks for more is logged and read as asking for this, so a
/// wrong header cannot silence a client for hours.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(10 * 60);

/// A wait drawn uniformly over `0..=upper` ("full jitter").
pub fn full_jitter(upper: Duration, rng: &mut impl Rng) -> Duration {
    if upper.is_zero() {
        return Duration::ZERO;
    }
    rng.gen_range(Duration::ZERO..=upper)
}

/// The wait before reconnecting to the hub after a stream that was up
/// ended: drawn uniformly over 0..=[`RECONNECT_SPREAD`].
pub fn reconnect_spread(rng: &mut impl Rng) -> Duration {
    full_jitter(RECONNECT_SPREAD, rng)
}

/// One wait of a poll with period `period`: drawn uniformly within
/// ±[`PERIOD_JITTER_PERCENT`] % of it, and drawn again for every wait.
pub fn jittered_period(period: Duration, rng: &mut impl Rng) -> Duration {
    let spread = period * PERIOD_JITTER_PERCENT / 100;
    if spread.is_zero() {
        return period;
    }
    rng.gen_range(period - spread..=period + spread)
}

/// What a failed request to the hub says about the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubFailure {
    /// The hub is failing or overloaded: a `5xx` or `429` answer, a
    /// timeout, or a connection that could not be made or was dropped.
    /// Clients back off ([`Backoff`]).
    Failing,
    /// The hub answered, and refused this request (another `4xx`), or the
    /// answer could not be read. The hub is not short of capacity, so each
    /// caller keeps its own rule for these.
    Refused,
}

impl HubFailure {
    /// The class of an HTTP status the hub answered with (not `2xx`).
    pub fn of_status(status: u16) -> Self {
        if status == 429 || (500..=599).contains(&status) {
            Self::Failing
        } else {
            Self::Refused
        }
    }

    /// The class of a client error.
    ///
    /// A transport error (`Http`: connect, timeout, a dropped body) and an
    /// SSE stream error are the hub failing. A decoding, URL or credential
    /// error is not: retrying faster or slower changes nothing for it.
    pub fn of_error(error: &RestClientError) -> Self {
        match error {
            RestClientError::ServerError { status, .. } => Self::of_status(status.as_u16()),
            RestClientError::Http(error) => match error.status() {
                Some(status) => Self::of_status(status.as_u16()),
                None => Self::Failing,
            },
            RestClientError::Timeout
            | RestClientError::RateLimited(_)
            | RestClientError::Sse(_) => Self::Failing,
            RestClientError::Json(_)
            | RestClientError::Url(_)
            | RestClientError::ApiContract(_)
            | RestClientError::Auth(_)
            | RestClientError::RefusedUnderTest(_)
            | RestClientError::UnexpectedResponse(_) => Self::Refused,
        }
    }
}

/// A failed request together with the hub's `Retry-After`, which the
/// generic [`RestClientError`] does not keep.
#[derive(Debug)]
pub struct HubError {
    /// The failure.
    pub error: RestClientError,
    /// The hub's `Retry-After`, read with [`parse_retry_after`].
    pub retry_after: Option<Duration>,
}

/// A failure without a `Retry-After`: one made before anything was sent (a
/// request path the client refused), or an answer that named none.
impl From<RestClientError> for HubError {
    fn from(error: RestClientError) -> Self {
        Self {
            error,
            retry_after: None,
        }
    }
}

impl HubError {
    /// The failure's class ([`HubFailure::of_error`]).
    pub fn failure(&self) -> HubFailure {
        HubFailure::of_error(&self.error)
    }
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for HubError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// A `Retry-After` value as a wait from `now`: delay-seconds, or an
/// HTTP-date (a date in the past is no wait). A malformed value is `None`,
/// as if the hub had sent none. The wait is not bounded here
/// ([`bounded_retry_after`]).
pub fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(at.duration_since(now).unwrap_or(Duration::ZERO))
}

/// The `Retry-After` of a response's headers, read with
/// [`parse_retry_after`] against the system clock.
pub fn retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value, SystemTime::now())
}

/// `retry_after` as honoured: up to [`MAX_RETRY_AFTER`]. A longer one is
/// logged, since it is a hub misconfiguration worth seeing.
pub fn bounded_retry_after(retry_after: Duration) -> Duration {
    if retry_after > MAX_RETRY_AFTER {
        tracing::warn!(
            ?retry_after,
            honoured = ?MAX_RETRY_AFTER,
            "the hub asked for a longer wait than a client honours"
        );
        return MAX_RETRY_AFTER;
    }
    retry_after
}

/// An exponential backoff with full jitter. See the module documentation.
#[derive(Debug, Clone)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    /// The step the last wait was drawn under; `None` since the last
    /// success (or before any failure).
    step: Option<Duration>,
}

impl Backoff {
    /// A backoff whose step starts at `base` and doubles up to `cap`.
    pub fn new(base: Duration, cap: Duration) -> Self {
        Self {
            base,
            cap: cap.max(base),
            step: None,
        }
    }

    /// A request failed: the wait before the next one. The step advances
    /// (the base after a success, otherwise twice the last, up to the cap)
    /// and the wait is drawn uniformly from zero to it, or to `draw_cap`
    /// when that is lower.
    ///
    /// When the hub sent `retry_after`, the wait is that
    /// ([`bounded_retry_after`]) plus the draw, so clients the hub asked to
    /// wait the same time still return spread out.
    pub fn failed(
        &mut self,
        draw_cap: Duration,
        retry_after: Option<Duration>,
        rng: &mut impl Rng,
    ) -> Duration {
        let step = match self.step {
            None => self.base,
            Some(step) => (step * 2).min(self.cap),
        };
        self.step = Some(step);
        let drawn = full_jitter(step.min(draw_cap), rng);
        match retry_after {
            Some(retry_after) => bounded_retry_after(retry_after) + drawn,
            None => drawn,
        }
    }

    /// A request succeeded: the next failure starts from the base again.
    pub fn succeeded(&mut self) {
        self.step = None;
    }

    /// The step the last wait was drawn under, while backing off.
    pub fn step(&self) -> Option<Duration> {
        self.step
    }
}

/// The waits of a periodic poll of the hub.
///
/// - The first poll is drawn uniformly within the first period, or within a
///   shorter first spread ([`Self::with_first_spread`]) for a poll whose
///   period is long: a view that polls every 5 minutes still makes its first
///   read within seconds of starting, once, then keeps the period.
/// - After an answer, each wait is the period ±[`PERIOD_JITTER_PERCENT`] %.
/// - After the hub failed ([`HubFailure::Failing`]), the wait is the longest
///   of the period's draw and the backoff's: steps from the period, doubling
///   up to four periods (with a 30 s period, [`POLL_BACKOFF_CAP`]), plus the
///   hub's `Retry-After`. So a failing hub is polled no more often than a
///   working one, and less often the longer it fails.
/// - After a refusal, the period's draw, and no sooner than `Retry-After`.
#[derive(Debug, Clone)]
pub struct PollPacer {
    period: Duration,
    /// The span the first poll is drawn over: the period, unless shortened.
    first_spread: Duration,
    backoff: Backoff,
}

impl PollPacer {
    /// The pacer of a poll with period `period`.
    pub fn new(period: Duration) -> Self {
        Self {
            period,
            first_spread: period,
            backoff: Backoff::new(period, (period * 4).min(POLL_BACKOFF_CAP).max(period)),
        }
    }

    /// The same pacer, its first poll drawn over `spread` instead of the
    /// whole period (never over more than the period). The cadence after the
    /// first poll is unchanged, so this adds no load: it only moves the one
    /// first read earlier.
    pub fn with_first_spread(mut self, spread: Duration) -> Self {
        self.first_spread = spread.min(self.period);
        self
    }

    /// The wait before the first poll.
    pub fn first_wait(&self, rng: &mut impl Rng) -> Duration {
        full_jitter(self.first_spread, rng)
    }

    /// The hub answered: the wait before the next poll.
    pub fn answered(&mut self, rng: &mut impl Rng) -> Duration {
        self.backoff.succeeded();
        jittered_period(self.period, rng)
    }

    /// The poll failed with `failure`, and the hub sent `retry_after`: the
    /// wait before the next poll.
    pub fn failed(
        &mut self,
        failure: HubFailure,
        retry_after: Option<Duration>,
        rng: &mut impl Rng,
    ) -> Duration {
        let period = jittered_period(self.period, rng);
        match failure {
            HubFailure::Failing => period.max(self.backoff.failed(Duration::MAX, retry_after, rng)),
            HubFailure::Refused => {
                period.max(retry_after.map_or(Duration::ZERO, bounded_retry_after))
            }
        }
    }

    /// Whether the last poll failed with the hub failing.
    pub fn backing_off(&self) -> bool {
        self.backoff.step().is_some()
    }
}

/// The waits of a stream the client holds open to the hub and reconnects.
///
/// - The first connection waits up to [`FIRST_CONNECT_SPREAD`].
/// - When a stream that was up ends (a hub restart, a dropped connection),
///   the wait is drawn over [`RECONNECT_SPREAD`], or the backoff's draw when
///   that is longer: a stream that keeps ending without progress backs off.
/// - When the hub fails a connection ([`HubFailure::Failing`]), the backoff
///   draws from [`BACKOFF_BASE`] up to [`BACKOFF_CAP`], after the hub's
///   `Retry-After`.
/// - When the hub refuses the stream ([`HubFailure::Refused`], e.g. a
///   session it does not serve yet), the backoff draws up to
///   [`REFUSED_BACKOFF_CAP`].
/// - Only progress (data the client had not received before) resets the
///   backoff ([`Self::progressed`]).
#[derive(Debug, Clone)]
pub struct StreamPacer {
    backoff: Backoff,
}

impl Default for StreamPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamPacer {
    /// A pacer with nothing failed yet.
    pub fn new() -> Self {
        Self {
            backoff: Backoff::new(BACKOFF_BASE, REFUSED_BACKOFF_CAP),
        }
    }

    /// The wait before the first connection.
    pub fn first_wait(&self, rng: &mut impl Rng) -> Duration {
        full_jitter(FIRST_CONNECT_SPREAD, rng)
    }

    /// The stream delivered something new: the next failure starts the
    /// backoff from its base.
    pub fn progressed(&mut self) {
        self.backoff.succeeded();
    }

    /// A stream that was up ended: the wait before reconnecting.
    pub fn ended(&mut self, rng: &mut impl Rng) -> Duration {
        let spread = reconnect_spread(rng);
        spread.max(self.backoff.failed(BACKOFF_CAP, None, rng))
    }

    /// A connection failed with `failure`, and the hub sent `retry_after`:
    /// the wait before the next one.
    pub fn failed(
        &mut self,
        failure: HubFailure,
        retry_after: Option<Duration>,
        rng: &mut impl Rng,
    ) -> Duration {
        let draw_cap = match failure {
            HubFailure::Failing => BACKOFF_CAP,
            HubFailure::Refused => REFUSED_BACKOFF_CAP,
        };
        self.backoff.failed(draw_cap, retry_after, rng)
    }
}

#[cfg(test)]
mod tests;
