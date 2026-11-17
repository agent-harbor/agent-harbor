// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The in-memory store of the latest request bodies of each capture session
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Where it is computed, and what
//! is held").
//!
//! The plaintext lives at the proxy that serves a request. For each live
//! capture session the store keeps, in memory only, the body of the latest
//! completed `main` request and of the request in flight: at most two bodies
//! of at most [`BODY_MAX_BYTES`] each per session, at most
//! [`PROXY_BYTES_MAX`] per proxy (the least recently used session's bodies are
//! evicted first), dropped when the capture session ends and after
//! [`IDLE_TTL`] without a request. A body over the cap is not held. Nothing
//! derived from a body is persisted: the store has no path to the file system,
//! a log or a metric, and its `Debug` output names sizes, never content.
//!
//! A session that has no body says why (`ended`, `evicted`, `too_large`,
//! `not_captured`): the reasons of the REST contract's `410`. The reasons of
//! sessions that were dropped are remembered in a bounded set of tombstones
//! (identifiers and a reason, no body), so an ask after the drop is answered
//! `session_ended` or `evicted`, not as if the proxy had never seen the
//! session.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_llm_cost::usage::UsageBreakdown;
use sha2::{Digest, Sha256};

/// The largest body the store holds; a larger one is not held (`too_large`).
pub const BODY_MAX_BYTES: usize = 16 * 1024 * 1024;
/// The most body bytes the store holds in all; past it the least recently used
/// session's bodies are evicted.
pub const PROXY_BYTES_MAX: usize = 256 * 1024 * 1024;
/// How long a session may go without a request before its bodies are dropped.
pub const IDLE_TTL: Duration = Duration::from_secs(2 * 60 * 60);
/// How many dropped sessions' reasons are remembered.
pub const TOMBSTONES_MAX: usize = 8192;

/// Why a session has no body to compute a breakdown from (the REST contract's
/// `410` `reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unavailable {
    /// The capture session ended.
    SessionEnded,
    /// The store's bound or idle limit dropped it.
    Evicted,
    /// The body was over [`BODY_MAX_BYTES`] and never held.
    TooLarge,
    /// No completed `main` request with usage was captured here (a
    /// transcript-only session, a proxy that restarted).
    NotCaptured,
}

impl Unavailable {
    /// The contract's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionEnded => "session_ended",
            Self::Evicted => "evicted",
            Self::TooLarge => "too_large",
            Self::NotCaptured => "not_captured",
        }
    }
}

/// The latest completed `main` request of a session, with what the breakdown
/// needs of it. The body is shared (`Arc`) so a computation holds it without
/// holding the store's lock.
pub struct HeldRequest {
    /// The provider's id of the request.
    pub request_id: String,
    /// The request body, decoded.
    pub body: Arc<Vec<u8>>,
    /// The request path (the dialect).
    pub path: String,
    /// The agent's `User-Agent`.
    pub user_agent: String,
    /// The model that served it.
    pub model: String,
    /// The provider's usage for it, by billing category.
    pub usage: UsageBreakdown,
    /// When its response completed, Unix ms.
    pub completed_at_ms: u64,
    /// The context window the usage record carried (`contextWindowTokens`).
    pub context_window_tokens: Option<u64>,
    /// The computed breakdown, kept with the body and dropped with it
    /// (`(session, requestId)` is its key).
    pub(crate) counted: Mutex<Option<Arc<ah_llm_cost::context_breakdown::CountedBreakdown>>>,
}

impl fmt::Debug for HeldRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Sizes and ids, never the body.
        f.debug_struct("HeldRequest")
            .field("request_id", &self.request_id)
            .field("body_bytes", &self.body.len())
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// What a completed `main` request gives the store.
pub struct CompletedRequest<'a> {
    /// The provider's id of the request.
    pub request_id: &'a str,
    /// The body, used when no in-flight copy of it is held.
    pub body: &'a [u8],
    /// The request path.
    pub path: &'a str,
    /// The agent's `User-Agent`.
    pub user_agent: &'a str,
    /// The model.
    pub model: &'a str,
    /// The provider's usage.
    pub usage: UsageBreakdown,
    /// When the response completed, Unix ms.
    pub completed_at_ms: u64,
    /// The usage record's `contextWindowTokens`.
    pub context_window_tokens: Option<u64>,
}

/// A body fingerprint: its length and SHA-256, to recognise the in-flight copy
/// of a request when it completes.
fn fingerprint(body: &[u8]) -> (usize, [u8; 32]) {
    (body.len(), Sha256::digest(body).into())
}

struct InFlight {
    fingerprint: (usize, [u8; 32]),
    body: Arc<Vec<u8>>,
}

#[derive(Default)]
struct Session {
    latest: Option<Arc<HeldRequest>>,
    in_flight: Option<InFlight>,
    /// A completed `main` request's body was over the cap.
    too_large: bool,
    last_used: Option<Instant>,
}

impl Session {
    /// The body bytes this session holds (a promoted in-flight body is one
    /// copy, counted once).
    fn bytes(&self) -> usize {
        let latest = self.latest.as_ref().map_or(0, |held| held.body.len());
        let flight = self.in_flight.as_ref().map_or(0, |flight| flight.body.len());
        latest + flight
    }
}

#[derive(Default)]
struct Inner {
    sessions: HashMap<String, Session>,
    total: usize,
    tombstones: HashMap<String, Unavailable>,
    tombstone_order: VecDeque<String>,
}

impl Inner {
    fn remember(&mut self, session: &str, reason: Unavailable) {
        if self.tombstones.insert(session.to_string(), reason).is_none() {
            self.tombstone_order.push_back(session.to_string());
            while self.tombstone_order.len() > TOMBSTONES_MAX {
                if let Some(oldest) = self.tombstone_order.pop_front() {
                    self.tombstones.remove(&oldest);
                }
            }
        }
    }

    /// Drop `session`'s bodies and remember why.
    fn drop_session(&mut self, session: &str, reason: Unavailable) {
        if let Some(dropped) = self.sessions.remove(session) {
            self.total = self.total.saturating_sub(dropped.bytes());
        }
        self.remember(session, reason);
    }

    /// Evict the least recently used sessions other than `keep` until the
    /// total fits `limit`.
    fn evict_to_fit(&mut self, keep: &str, limit: usize) {
        while self.total > limit {
            let oldest = self
                .sessions
                .iter()
                .filter(|(id, _)| id.as_str() != keep)
                .min_by_key(|(_, session)| session.last_used)
                .map(|(id, _)| id.clone());
            match oldest {
                Some(id) => self.drop_session(&id, Unavailable::Evicted),
                None => break,
            }
        }
    }

    fn expire(&mut self, now: Instant, ttl: Duration) {
        let idle: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, session)| {
                session.last_used.is_some_and(|used| now.saturating_duration_since(used) >= ttl)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in idle {
            self.drop_session(&id, Unavailable::Evicted);
        }
    }
}

/// The bounds of a [`BodyStore`] (the constants above in production; tests
/// shrink them).
#[derive(Debug, Clone, Copy)]
pub struct StoreLimits {
    /// The largest body held.
    pub body_max: usize,
    /// The most bytes held in all.
    pub total_max: usize,
    /// The idle time after which a session's bodies are dropped.
    pub idle_ttl: Duration,
}

impl Default for StoreLimits {
    fn default() -> Self {
        Self {
            body_max: BODY_MAX_BYTES,
            total_max: PROXY_BYTES_MAX,
            idle_ttl: IDLE_TTL,
        }
    }
}

/// The store. See the module documentation.
#[derive(Default)]
pub struct BodyStore {
    inner: Mutex<Inner>,
    limits: StoreLimits,
}

impl fmt::Debug for BodyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.lock();
        f.debug_struct("BodyStore")
            .field("sessions", &inner.sessions.len())
            .field("held_bytes", &inner.total)
            .finish()
    }
}

impl BodyStore {
    /// A store with the production bounds.
    pub fn new() -> Self {
        Self::default()
    }

    /// A store with `limits`.
    pub fn with_limits(limits: StoreLimits) -> Self {
        Self {
            inner: Mutex::default(),
            limits,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The body bytes held in all.
    pub fn held_bytes(&self) -> usize {
        self.lock().total
    }

    /// How many sessions hold a body.
    pub fn sessions(&self) -> usize {
        self.lock().sessions.len()
    }

    /// Keep `body`, the request just sent in `session`, aside until its usage
    /// completes ([`Self::complete_at`]): the one in flight, which replaces the
    /// previous in-flight copy. A body over the cap is not held.
    pub fn begin_at(&self, session: &str, body: &[u8], now: Instant) {
        if body.is_empty() || body.len() > self.limits.body_max {
            return;
        }
        let in_flight = InFlight {
            fingerprint: fingerprint(body),
            body: Arc::new(body.to_vec()),
        };
        let mut inner = self.lock();
        inner.expire(now, self.limits.idle_ttl);
        inner.tombstones.remove(session);
        let entry = inner.sessions.entry(session.to_string()).or_default();
        let before = entry.bytes();
        entry.in_flight = Some(in_flight);
        entry.last_used = Some(now);
        let after = entry.bytes();
        inner.total = inner.total.saturating_sub(before) + after;
        let limit = self.limits.total_max;
        inner.evict_to_fit(session, limit);
    }

    /// [`Self::begin_at`] now.
    pub fn begin(&self, session: &str, body: &[u8]) {
        self.begin_at(session, body, Instant::now());
    }

    /// The `main` request of `session` completed with usage: it becomes the
    /// latest (the previous latest is dropped). Its body is the in-flight copy
    /// when one with the same bytes is held, else the supplied one; over the
    /// cap, nothing is held and the session answers `too_large`. Returns
    /// whether the body is held.
    pub fn complete_at(&self, session: &str, request: CompletedRequest<'_>, now: Instant) -> bool {
        let mut inner = self.lock();
        inner.expire(now, self.limits.idle_ttl);
        inner.tombstones.remove(session);
        let too_large = request.body.len() > self.limits.body_max;
        let entry = inner.sessions.entry(session.to_string()).or_default();
        let before = entry.bytes();
        entry.last_used = Some(now);
        let body = if too_large {
            None
        } else {
            let promoted = entry
                .in_flight
                .take_if(|flight| {
                    flight.fingerprint.0 == request.body.len()
                        && flight.fingerprint == fingerprint(request.body)
                })
                .map(|flight| flight.body);
            Some(promoted.unwrap_or_else(|| Arc::new(request.body.to_vec())))
        };
        entry.too_large = too_large;
        entry.latest = body.map(|body| {
            Arc::new(HeldRequest {
                request_id: request.request_id.to_string(),
                body,
                path: request.path.to_string(),
                user_agent: request.user_agent.to_string(),
                model: request.model.to_string(),
                usage: request.usage,
                completed_at_ms: request.completed_at_ms,
                context_window_tokens: request.context_window_tokens,
                counted: Mutex::new(None),
            })
        });
        let held = entry.latest.is_some();
        let after = entry.bytes();
        inner.total = inner.total.saturating_sub(before) + after;
        let limit = self.limits.total_max;
        inner.evict_to_fit(session, limit);
        held
    }

    /// [`Self::complete_at`] now.
    pub fn complete(&self, session: &str, request: CompletedRequest<'_>) -> bool {
        self.complete_at(session, request, Instant::now())
    }

    /// The latest completed `main` request of `session`, which counts as a use
    /// of the session; or why there is none.
    pub fn latest_at(&self, session: &str, now: Instant) -> Result<Arc<HeldRequest>, Unavailable> {
        let mut inner = self.lock();
        inner.expire(now, self.limits.idle_ttl);
        match inner.sessions.get_mut(session) {
            Some(entry) => {
                entry.last_used = Some(now);
                match &entry.latest {
                    Some(latest) => Ok(Arc::clone(latest)),
                    None if entry.too_large => Err(Unavailable::TooLarge),
                    None => Err(Unavailable::NotCaptured),
                }
            }
            None => Err(inner.tombstones.get(session).copied().unwrap_or(Unavailable::NotCaptured)),
        }
    }

    /// [`Self::latest_at`] now.
    pub fn latest(&self, session: &str) -> Result<Arc<HeldRequest>, Unavailable> {
        self.latest_at(session, Instant::now())
    }

    /// The capture session ended: its bodies are dropped, and it answers
    /// `session_ended` from now on.
    pub fn end_session(&self, session: &str) {
        self.lock().drop_session(session, Unavailable::SessionEnded);
    }

    /// Drop the sessions idle for [`StoreLimits::idle_ttl`] at `now`.
    pub fn sweep_at(&self, now: Instant) {
        let ttl = self.limits.idle_ttl;
        self.lock().expire(now, ttl);
    }
}
