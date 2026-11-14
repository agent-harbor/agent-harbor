// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The viewer's side of the on-demand context breakdown
//! (`specs/Session-Viewer-Status-Bar.md` § Context breakdown;
//! `specs/LLM-Request-Capture.md` LRC-AREQ4).
//!
//! The breakdown is **asked for, not pushed**: the viewer never requests it per
//! usage record. The usage rows (occupancy, shares, compactions) come from the
//! records the viewer already holds and never wait for it. The rest (the files
//! still in the context with their line ranges, the parts, the largest
//! contributors, the cache lifetime and cost if cold) is asked of
//! `GET /api/v1/sessions/{id}/context-breakdown` when the operator opens the
//! popup or the Agent Activity view's `F2` sidebar ([`ContextEndpoint::on_open`])
//! for the request whose figure the viewer shows, and may take seconds, so the
//! viewer shows a loading state meanwhile.
//!
//! - An answer is kept per `(session, requestId)`: reopening for the same
//!   request asks nothing.
//! - A main request that completes while the popup is open marks the answer
//!   **stale** (one request old, two, ...) and `r` asks again
//!   ([`ContextEndpoint::refresh`]); the viewer never asks by itself.
//! - The time left before the cache expires is a duration at the moment of the
//!   answer, counted down against the viewer's own clock from its receipt.
//! - A count marked `estimated` is shown with a `~` and a footnote.
//! - An error is shown in place of the endpoint's rows, in words, and never
//!   blocks the usage rows.
//! - A recording or the replay viewer shows "the session has ended" and asks
//!   nothing ([`ContextEndpoint::ended`]).
//!
//! Where the answer comes from is a [`ContextBreakdownSource`]: the hub for a
//! remote launch, the capture process's own channel for a local one. The state
//! lives behind a lock the asking task writes to, so a view that renders from
//! `&self` sees an answer the moment it arrives ([`ContextEndpoint::changed`]
//! says a redraw is due).

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_rest_api_contract::{
    ContextBodyUnavailableReason, ContextBreakdown, ContextBreakdownCacheLifetime,
    ContextBreakdownCountingMethod, ContextBreakdownErrorCode, ContextBreakdownLargestItem,
    ContextBreakdownPartKind,
};
use futures::future::BoxFuture;

/// What the viewer asks the endpoint for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextAsk {
    /// The request the viewer's figure describes (its latest `main` usage
    /// record); `None` asks for whichever the holder keeps.
    pub request_id: Option<String>,
    /// Recompute instead of answering from the holder's cache.
    pub refresh: bool,
}

/// Why the endpoint did not answer, as the viewer tells it in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextEndpointError {
    /// The capture session ended (`410 session_ended`).
    SessionEnded,
    /// The holder evicted the body (`410 evicted`).
    Evicted,
    /// The body was over the holder's size cap (`410 too_large`).
    TooLarge,
    /// The holder never captured a completed main request (`410
    /// not_captured`: a transcript-only session, a proxy that restarted).
    NotCaptured,
    /// A newer main request finished (`409`): press `r`.
    Superseded {
        /// The one the holder keeps.
        latest_request_id: Option<String>,
    },
    /// The proxy did not answer (`502`, `503`, `504`, or no connection).
    HolderUnreachable,
    /// Too many asks (`429`).
    TooManyRequests {
        /// Seconds until it may ask again.
        retry_after_secs: Option<u64>,
    },
    /// The held request cannot be read (`422`).
    Unparseable,
    /// The session is not there, or not the caller's to read (`404`, `401`).
    NotAvailable,
    /// Anything else.
    Other(String),
}

impl ContextEndpointError {
    /// The error in the words the viewer shows
    /// (`specs/Session-Viewer-Status-Bar.md` § Context breakdown).
    pub fn words(&self) -> String {
        match self {
            Self::SessionEnded => "the session has ended, so its request is no longer held".into(),
            Self::Evicted => "the request is no longer held".into(),
            Self::TooLarge => "the request was too large to be held".into(),
            Self::NotCaptured => "no request of this session was captured here".into(),
            Self::Superseded { .. } => "a newer request finished; press r".into(),
            Self::HolderUnreachable => "the proxy did not answer".into(),
            Self::TooManyRequests {
                retry_after_secs: Some(secs),
            } => format!("too many requests, try again in {secs}s"),
            Self::TooManyRequests {
                retry_after_secs: None,
            } => "too many requests, try again shortly".into(),
            Self::Unparseable => "the held request could not be read".into(),
            Self::NotAvailable => "not available".into(),
            Self::Other(detail) => detail.clone(),
        }
    }

    /// The error of a REST refusal (the endpoint's `code` and its own fields,
    /// else its status).
    pub fn from_refusal(
        status: Option<u16>,
        code: Option<ContextBreakdownErrorCode>,
        reason: Option<ContextBodyUnavailableReason>,
        latest_request_id: Option<String>,
        retry_after_secs: Option<u64>,
    ) -> Self {
        use ContextBreakdownErrorCode as Code;
        match (code, status) {
            (Some(Code::BodyUnavailable), _) => match reason {
                Some(ContextBodyUnavailableReason::SessionEnded) => Self::SessionEnded,
                Some(ContextBodyUnavailableReason::Evicted) => Self::Evicted,
                Some(ContextBodyUnavailableReason::TooLarge) => Self::TooLarge,
                Some(ContextBodyUnavailableReason::NotCaptured) | None => Self::NotCaptured,
            },
            (Some(Code::RequestSuperseded), _) => Self::Superseded { latest_request_id },
            (Some(Code::HolderError | Code::HolderUnreachable | Code::HolderTimeout), _) => {
                Self::HolderUnreachable
            }
            (Some(Code::TooManyRequests), _) => Self::TooManyRequests { retry_after_secs },
            (Some(Code::UnparseableBody), _) => Self::Unparseable,
            (Some(Code::SessionNotFound | Code::Unauthorized), _) | (None, Some(401 | 404)) => {
                Self::NotAvailable
            }
            (None, Some(409)) => Self::Superseded { latest_request_id },
            (None, Some(429)) => Self::TooManyRequests { retry_after_secs },
            (None, Some(502..=504)) | (None, None) => Self::HolderUnreachable,
            (Some(Code::InvalidRequestId), _) => {
                Self::Other("the viewer asked a malformed question".into())
            }
            (None, Some(other)) => Self::Other(format!("the server answered HTTP {other}")),
        }
    }
}

/// Where the viewer's asks go: the hub's REST route for a remote launch, the
/// capture process's channel for a local one.
pub trait ContextBreakdownSource: Send + Sync {
    /// Ask for the breakdown of the session this source serves.
    fn fetch(
        &self,
        ask: ContextAsk,
    ) -> BoxFuture<'static, Result<ContextBreakdown, ContextEndpointError>>;
}

/// What is known about one `(session, requestId)`.
#[derive(Debug, Clone)]
enum Entry {
    /// Asked, not answered.
    Loading,
    /// Answered, when the viewer received it.
    Ready {
        answer: Arc<ContextBreakdown>,
        received_at: Instant,
    },
    /// The endpoint refused.
    Failed(ContextEndpointError),
}

#[derive(Debug, Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    /// The request id of the answer the rows show (the last one answered).
    shown: Option<String>,
    /// How many asks this endpoint made (a test of "asks nothing a second
    /// time" reads it, as does a status line).
    asks: usize,
}

/// What the rows draw, frozen at an instant.
#[derive(Debug, Clone)]
pub enum EndpointView {
    /// No source is attached and the session has not ended: no rows from the
    /// endpoint (the usage rows say so).
    Unavailable,
    /// A recording or the replay viewer.
    Ended,
    /// Asked, not answered.
    Loading,
    /// An answer, and how many main requests finished after the one it
    /// describes.
    Ready {
        /// The answer.
        answer: Arc<ContextBreakdown>,
        /// How long ago the viewer received it.
        age: Duration,
        /// Main requests completed since the one it describes.
        stale_by: usize,
    },
    /// The endpoint refused.
    Failed(ContextEndpointError),
}

/// The viewer's state of the endpoint. See the module documentation.
#[derive(Clone)]
pub struct ContextEndpoint {
    inner: Arc<Mutex<Inner>>,
    source: Option<Arc<dyn ContextBreakdownSource>>,
    ended: bool,
    changed: Arc<AtomicBool>,
}

impl fmt::Debug for ContextEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextEndpoint")
            .field("source", &self.source.is_some())
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl Default for ContextEndpoint {
    /// No source and not ended: nothing to ask.
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            source: None,
            ended: false,
            changed: Arc::default(),
        }
    }
}

impl ContextEndpoint {
    /// Ask `source` for the session's breakdown.
    pub fn set_source(&mut self, source: Arc<dyn ContextBreakdownSource>) {
        self.source = Some(source);
    }

    /// The session has ended (a recording, the replay viewer): the rows say so
    /// and nothing is asked.
    pub fn ended(&mut self) {
        self.ended = true;
        self.source = None;
    }

    /// Whether a source is attached.
    pub fn has_source(&self) -> bool {
        self.source.is_some()
    }

    /// How many asks were made.
    pub fn asks(&self) -> usize {
        self.lock().asks
    }

    /// Whether an answer arrived since the last call: a redraw is due.
    pub fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The operator opened the popup or the sidebar, and the viewer shows the
    /// figure of `latest_request_id` (its latest main usage record): ask for
    /// it, unless the answer is already kept or being fetched. An earlier
    /// failure is asked about again (an error is not an answer). Asks nothing
    /// without a source, for a session that ended, or before any main request
    /// completed.
    pub fn on_open(&self, latest_request_id: Option<&str>) {
        let Some(latest) = latest_request_id else {
            return;
        };
        {
            let inner = self.lock();
            if matches!(
                inner.entries.get(latest),
                Some(Entry::Loading | Entry::Ready { .. })
            ) {
                return;
            }
        }
        self.ask(latest, false);
    }

    /// `r`: ask again for `latest_request_id`, recomputing at the holder.
    pub fn refresh(&self, latest_request_id: Option<&str>) {
        if let Some(latest) = latest_request_id {
            self.ask(latest, true);
        }
    }

    fn ask(&self, request_id: &str, refresh: bool) {
        let Some(source) = self.source.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.lock().entries.insert(
                request_id.to_string(),
                Entry::Failed(ContextEndpointError::Other("no runtime to ask on".into())),
            );
            return;
        };
        {
            let mut inner = self.lock();
            inner.asks += 1;
            inner.entries.insert(request_id.to_string(), Entry::Loading);
        }
        let (inner, changed, key) = (
            Arc::clone(&self.inner),
            Arc::clone(&self.changed),
            request_id.to_string(),
        );
        let future = source.fetch(ContextAsk {
            request_id: Some(request_id.to_string()),
            refresh,
        });
        handle.spawn(async move {
            let result = future.await;
            let mut guard = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            match result {
                Ok(answer) => {
                    // The holder answered for the request it keeps, which is the
                    // one asked about.
                    let describes = answer.request_id.clone();
                    let entry = Entry::Ready {
                        answer: Arc::new(answer),
                        received_at: Instant::now(),
                    };
                    guard.entries.insert(describes.clone(), entry.clone());
                    if describes != key {
                        guard.entries.insert(key, entry);
                    }
                    guard.shown = Some(describes);
                }
                // A superseding request: remember the failure under the asked
                // id, so the rows say a newer request finished.
                Err(error) => {
                    guard.entries.insert(key, Entry::Failed(error));
                }
            }
            drop(guard);
            changed.store(true, Ordering::Release);
        });
    }

    /// What the rows draw for the figure of `latest_request_id`, with
    /// `newer_main_requests` the main requests completed after the answer's
    /// request (for the stale mark).
    pub fn view(
        &self,
        latest_request_id: Option<&str>,
        newer_than: impl Fn(&str) -> usize,
    ) -> EndpointView {
        if self.ended {
            return EndpointView::Ended;
        }
        if self.source.is_none() {
            return EndpointView::Unavailable;
        }
        let inner = self.lock();
        // The answer for the latest request, else the last answer received
        // (stale), else the state of the ask for the latest request.
        let latest_entry = latest_request_id.and_then(|id| inner.entries.get(id));
        match latest_entry {
            Some(Entry::Ready {
                answer,
                received_at,
            }) => EndpointView::Ready {
                answer: Arc::clone(answer),
                age: received_at.elapsed(),
                stale_by: newer_than(&answer.request_id),
            },
            Some(Entry::Loading) => {
                // An older answer stays on screen, marked stale, while the new
                // one is counted.
                match inner.shown.as_ref().and_then(|id| inner.entries.get(id)) {
                    Some(Entry::Ready {
                        answer,
                        received_at,
                    }) if latest_request_id != Some(answer.request_id.as_str()) => {
                        EndpointView::Ready {
                            answer: Arc::clone(answer),
                            age: received_at.elapsed(),
                            stale_by: newer_than(&answer.request_id),
                        }
                    }
                    _ => EndpointView::Loading,
                }
            }
            Some(Entry::Failed(error)) => EndpointView::Failed(error.clone()),
            None => match inner.shown.as_ref().and_then(|id| inner.entries.get(id)) {
                Some(Entry::Ready {
                    answer,
                    received_at,
                }) => EndpointView::Ready {
                    answer: Arc::clone(answer),
                    age: received_at.elapsed(),
                    stale_by: newer_than(&answer.request_id),
                },
                _ => EndpointView::Unavailable,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/// A token count as a viewer shows it: `842`, `3.1K`, `1.2M`, with a `~` when
/// `estimated`.
pub fn format_count(tokens: u64, estimated: bool) -> String {
    let text = if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    };
    if estimated { format!("~{text}") } else { text }
}

/// `1-200, 410-460` (a single line `7`), or nothing for unknown ranges, with
/// `, ...` when the holder cut the list.
pub fn format_ranges(
    ranges: Option<&[ah_rest_api_contract::ContextBreakdownLineRange]>,
    truncated: bool,
) -> String {
    let Some(ranges) = ranges else {
        return String::new();
    };
    let mut text = ranges
        .iter()
        .map(|range| {
            if range.start == range.end {
                range.start.to_string()
            } else {
                format!("{}-{}", range.start, range.end)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    if truncated {
        text.push_str(", ...");
    }
    text
}

/// `3:04` for `ms` milliseconds (hours as `1:02:03`).
pub fn format_duration(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total / 60) % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// A dollar amount from micro-dollars: `$0.0792`, `$12.34`.
pub fn format_cost(micro_usd: u64) -> String {
    let dollars = micro_usd as f64 / 1_000_000.0;
    if dollars < 1.0 {
        format!("${dollars:.4}")
    } else {
        format!("${dollars:.2}")
    }
}

/// How an answer's counting is footnoted when any count is `~`.
pub fn estimate_footnote(answer: &ContextBreakdown) -> Option<String> {
    answer.counting.estimated.then(|| {
        let method = match answer.counting.method {
            ContextBreakdownCountingMethod::Tiktoken => "tiktoken",
            ContextBreakdownCountingMethod::ClaudeLegacyBpe => "the legacy Claude tokenizer",
            ContextBreakdownCountingMethod::Estimated => "characters / 4",
        };
        format!("~ estimated: each count is {method}'s share of the provider's total")
    })
}

/// The label of a part in the parts list.
pub fn part_label(kind: ContextBreakdownPartKind) -> &'static str {
    match kind {
        ContextBreakdownPartKind::System => "System prompt",
        ContextBreakdownPartKind::Tools => "Tool definitions",
        ContextBreakdownPartKind::Memory => "Memory files",
        ContextBreakdownPartKind::Messages => "Messages",
    }
}

/// How a largest item is named: by its tool (or media type) and turn.
pub fn largest_label(item: &ContextBreakdownLargestItem) -> (String, u64, bool) {
    match item {
        ContextBreakdownLargestItem::ToolResult {
            tool,
            turn,
            tokens,
            estimated,
        } => (format!("{tool} result, turn {turn}"), *tokens, *estimated),
        ContextBreakdownLargestItem::Attachment {
            media_type,
            turn,
            tokens,
            estimated,
        } => (format!("{media_type}, turn {turn}"), *tokens, *estimated),
    }
}

/// The cache lifetime as the rows say it.
pub fn lifetime_label(lifetime: ContextBreakdownCacheLifetime) -> &'static str {
    match lifetime {
        ContextBreakdownCacheLifetime::FiveMinutes => "5 minutes",
        ContextBreakdownCacheLifetime::OneHour => "1 hour",
        ContextBreakdownCacheLifetime::Default => "provider default",
        ContextBreakdownCacheLifetime::Unknown => "unknown",
    }
}
