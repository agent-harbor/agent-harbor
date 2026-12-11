// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's queue of context-breakdown asks
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Carrier and authorization";
//! `specs/REST-Service/API.md` § Context Breakdown and § Remote LLM Proxy).
//!
//! In remote mode only the proxy host holds the plaintext of a session's
//! requests, and it holds no inbound channel from the hub. A viewer's
//! `GET /api/v1/sessions/{id}/context-breakdown` therefore becomes an ask the
//! hub **queues** ([`ContextAskBroker::ask`]) for the proxy that serves the
//! session; the proxy **polls** for asks with its service token
//! ([`ContextAskBroker::poll`], `GET /api/v1/llm-proxy/context-requests`),
//! computes the breakdown where the bodies are and **answers**
//! ([`ContextAskBroker::answer`], `POST
//! /api/v1/llm-proxy/context-requests/{id}`); the hub hands the answer to the
//! waiting viewer.
//!
//! **Nothing is kept.** An ask and its answer live in memory only until the
//! answer is delivered or the ask's 60-second deadline passes; the hub stores
//! no answer, caches none and logs none (the broker does not even format one).
//! It does keep a few timestamps: when each organization's proxy last polled
//! (a session whose organization has no proxy polling answers
//! `holder_unreachable` at once) and when a session's breakdown was last
//! refreshed (a `refresh` is allowed once a minute per session).
//!
//! **Bounds.** At most one ask is outstanding per session: a second caller's
//! ask for the same session and the same request joins it (one computation,
//! every caller answered), and an ask that differs is refused `429`. At most
//! [`ASKS_PER_OWNER_MAX`] asks are outstanding per owner and
//! [`ASKS_PER_ORG_MAX`] per organization; past those the caller's ask is `429`.
//! An ask is handed to exactly one poller.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_rest_api_contract::{
    CONTEXT_BREAKDOWN_BYTES_MAX, ContextBodyUnavailableReason, ContextBreakdown,
    LLM_PROXY_CONTEXT_REQUESTS_MAX, LlmProxyContextAnswer, LlmProxyContextRequest,
};
use tokio::sync::{Notify, oneshot};

/// How long the hub waits for a proxy's answer.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(60);
/// A proxy that polled within this long ago is polling.
pub const POLLER_FRESH: Duration = Duration::from_secs(45);
/// The most asks one owner may have outstanding.
pub const ASKS_PER_OWNER_MAX: usize = 4;
/// The most asks one organization may have outstanding.
pub const ASKS_PER_ORG_MAX: usize = 256;
/// A `refresh` is allowed once per this long per session.
pub const REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(60);

/// Why an ask failed (the Context Breakdown table's codes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskFailure {
    /// No proxy is polling for the session's organization (`503`).
    Unreachable,
    /// No answer in [`ASK_TIMEOUT`] (`504`).
    Timeout,
    /// A limit, or a `refresh` inside its minute (`429`).
    TooManyRequests {
        /// Seconds until the caller may ask again.
        retry_after_secs: u64,
    },
    /// The asked `requestId` is not the one the holder keeps (`409`).
    Superseded {
        /// The one it keeps.
        latest_request_id: Option<String>,
    },
    /// The holder has no body (`410`).
    BodyUnavailable {
        /// Why.
        reason: Option<ContextBodyUnavailableReason>,
    },
    /// The held body cannot be read as a request (`422`).
    Unparseable,
    /// The holder failed, or its answer did not validate (`502`).
    HolderError,
}

/// An ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRequest {
    /// The organization whose proxy holds the bodies.
    pub org_id: String,
    /// The Agent Harbor session.
    pub ah_session_id: String,
    /// The capture session the proxy holds the bodies under.
    pub capture_session_id: String,
    /// The caller, for the per-owner limit.
    pub owner_key: String,
    /// The request the caller wants.
    pub request_id: Option<String>,
    /// Recompute instead of answering from the holder's cache.
    pub refresh: bool,
}

/// What an ask resolves to. An `Arc` so every caller joined to the ask shares
/// the one answer.
pub type AskOutcome = Result<Arc<ContextBreakdown>, AskFailure>;

struct Pending {
    org_id: String,
    owner_key: String,
    ah_session_id: String,
    capture_session_id: String,
    request_id: Option<String>,
    refresh: bool,
    deadline: Instant,
    deadline_ms: u64,
    /// Handed to a poller.
    handed: bool,
    waiters: Vec<oneshot::Sender<AskOutcome>>,
}

/// What a local-channel ask (a session served by this host's own capture) is
/// admitted by: the same once-a-minute `refresh` and four-at-a-time limits as
/// the queue's, with no queue.
#[derive(Debug)]
pub struct LocalAdmission {
    /// Held while the ask runs.
    _permit: tokio::sync::OwnedSemaphorePermit,
}

#[derive(Default)]
struct Inner {
    pending: HashMap<String, Pending>,
    /// `(org, session)` to the id of its outstanding ask.
    by_session: HashMap<(String, String), String>,
    /// When each organization's proxy last polled; a poll stamps it when it
    /// starts and when it ends (or is dropped).
    last_poll: HashMap<String, Instant>,
    /// How many polls of each organization are waiting right now. A proxy
    /// waiting in a long poll is polling however old its stamp is, so the
    /// freshness window need not outlast the proxy's poll wait.
    in_flight: HashMap<String, usize>,
    notifiers: HashMap<String, Arc<Notify>>,
    last_refresh: HashMap<(String, String), Instant>,
    next_id: u64,
}

/// The queue. See the module documentation.
pub struct ContextAskBroker {
    inner: Mutex<Inner>,
    /// At most [`ASKS_PER_OWNER_MAX`] local-channel asks run at once.
    local_slots: Arc<tokio::sync::Semaphore>,
    /// When a local session's breakdown was last refreshed.
    local_refresh: Mutex<HashMap<String, Instant>>,
    /// A proxy that polled within this long ago is polling
    /// ([`POLLER_FRESH`] unless configured).
    poller_fresh: Duration,
}

impl Default for ContextAskBroker {
    fn default() -> Self {
        Self::with_poller_fresh(POLLER_FRESH)
    }
}

impl ContextAskBroker {
    /// A broker that counts a proxy as polling for `poller_fresh` after its
    /// last poll (`ServerConfig::context_poller_fresh`).
    pub fn with_poller_fresh(poller_fresh: Duration) -> Self {
        Self {
            inner: Mutex::default(),
            local_slots: Arc::new(tokio::sync::Semaphore::new(ASKS_PER_OWNER_MAX)),
            local_refresh: Mutex::default(),
            poller_fresh,
        }
    }
}

/// A poll waiting in [`ContextAskBroker::poll`]; see `Inner::in_flight`.
struct PollInFlight<'a> {
    broker: &'a ContextAskBroker,
    org_id: String,
}

impl<'a> PollInFlight<'a> {
    fn enter(broker: &'a ContextAskBroker, org_id: &str) -> Self {
        *broker.lock().in_flight.entry(org_id.to_string()).or_default() += 1;
        Self {
            broker,
            org_id: org_id.to_string(),
        }
    }
}

impl Drop for PollInFlight<'_> {
    fn drop(&mut self) {
        let mut inner = self.broker.lock();
        if let Some(n) = inner.in_flight.get_mut(&self.org_id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                inner.in_flight.remove(&self.org_id);
            }
        }
        inner.last_poll.insert(self.org_id.clone(), Instant::now());
    }
}

impl std::fmt::Debug for ContextAskBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextAskBroker").finish_non_exhaustive()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// An ask id: unguessable (a proxy of another organization must not be able to
/// answer it by guessing, and it is checked against the organization anyway).
fn new_id(counter: u64) -> String {
    format!("ctx-{}-{counter}", uuid::Uuid::new_v4().simple())
}

impl ContextAskBroker {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Admit an ask for a session served by this host's own capture (the local
    /// channel): refused `429` when the session was refreshed within the last
    /// minute and this one refreshes too, or when [`ASKS_PER_OWNER_MAX`] local
    /// asks are already running.
    pub fn local_admit(
        &self,
        session_id: &str,
        refresh: bool,
    ) -> Result<LocalAdmission, AskFailure> {
        let mut last = self.local_refresh.lock().unwrap_or_else(|p| p.into_inner());
        last.retain(|_, at| at.elapsed() < REFRESH_MIN_INTERVAL);
        if refresh {
            if let Some(at) = last.get(session_id) {
                let wait = REFRESH_MIN_INTERVAL.saturating_sub(at.elapsed());
                return Err(AskFailure::TooManyRequests {
                    retry_after_secs: wait.as_secs().max(1),
                });
            }
        }
        let permit = Arc::clone(&self.local_slots).try_acquire_owned().map_err(|_| {
            AskFailure::TooManyRequests {
                retry_after_secs: 1,
            }
        })?;
        if refresh {
            last.insert(session_id.to_string(), Instant::now());
        }
        Ok(LocalAdmission { _permit: permit })
    }

    /// Whether a proxy of `org_id` is polling: a poll of it is waiting, or
    /// one ended within the broker's freshness window ([`POLLER_FRESH`] by
    /// default).
    pub fn proxy_polling(&self, org_id: &str) -> bool {
        self.polling_locked(&self.lock(), org_id)
    }

    /// [`Self::proxy_polling`] under a held lock.
    fn polling_locked(&self, inner: &Inner, org_id: &str) -> bool {
        inner.in_flight.get(org_id).is_some_and(|n| *n > 0)
            || inner.last_poll.get(org_id).is_some_and(|at| at.elapsed() < self.poller_fresh)
    }

    /// How many asks are outstanding (for tests).
    pub fn outstanding(&self) -> usize {
        self.lock().pending.len()
    }

    /// Queue (or join) the ask and wait for the proxy's answer; see the module
    /// documentation for the limits.
    pub async fn ask(&self, request: AskRequest) -> AskOutcome {
        // The lock is never held across an await: the block ends with the
        // channel to wait on.
        let (receiver, id, deadline) = 'queue: {
            let mut inner = self.lock();
            if !self.polling_locked(&inner, &request.org_id) {
                return Err(AskFailure::Unreachable);
            }
            let session_key = (request.org_id.clone(), request.ah_session_id.clone());
            // A refresh recomputes at most once a minute per session.
            inner.last_refresh.retain(|_, at| at.elapsed() < REFRESH_MIN_INTERVAL);
            let existing = inner.by_session.get(&session_key).cloned();
            if let Some(id) = &existing {
                if let Some(pending) = inner.pending.get_mut(id) {
                    // The same ask joins the one outstanding: one computation,
                    // every caller answered. A different one waits its turn.
                    if pending.request_id == request.request_id
                        && pending.refresh == request.refresh
                    {
                        let (sender, receiver) = oneshot::channel();
                        pending.waiters.push(sender);
                        break 'queue (receiver, id.clone(), pending.deadline);
                    }
                    return Err(AskFailure::TooManyRequests {
                        retry_after_secs: 1,
                    });
                }
            }
            if request.refresh {
                if let Some(at) = inner.last_refresh.get(&session_key) {
                    let wait = REFRESH_MIN_INTERVAL.saturating_sub(at.elapsed());
                    return Err(AskFailure::TooManyRequests {
                        retry_after_secs: wait.as_secs().max(1),
                    });
                }
            }
            let owner_asks = inner
                .pending
                .values()
                .filter(|p| p.org_id == request.org_id && p.owner_key == request.owner_key)
                .count();
            let org_asks = inner.pending.values().filter(|p| p.org_id == request.org_id).count();
            if owner_asks >= ASKS_PER_OWNER_MAX || org_asks >= ASKS_PER_ORG_MAX {
                return Err(AskFailure::TooManyRequests {
                    retry_after_secs: 1,
                });
            }
            if request.refresh {
                inner.last_refresh.insert(session_key.clone(), Instant::now());
            }
            inner.next_id += 1;
            let id = new_id(inner.next_id);
            let (sender, receiver) = oneshot::channel();
            let deadline = Instant::now() + ASK_TIMEOUT;
            inner.pending.insert(
                id.clone(),
                Pending {
                    org_id: request.org_id.clone(),
                    owner_key: request.owner_key,
                    ah_session_id: request.ah_session_id,
                    capture_session_id: request.capture_session_id,
                    request_id: request.request_id,
                    refresh: request.refresh,
                    deadline,
                    deadline_ms: now_ms()
                        + u64::try_from(ASK_TIMEOUT.as_millis()).unwrap_or(60_000),
                    handed: false,
                    waiters: vec![sender],
                },
            );
            inner.by_session.insert(session_key, id.clone());
            let notifier = Arc::clone(inner.notifiers.entry(request.org_id).or_default());
            notifier.notify_waiters();
            // A poller that is between polls finds it on its next one.
            notifier.notify_one();
            (receiver, id, deadline)
        };
        await_outcome(self, receiver, id, deadline).await
    }

    /// Remove the ask `id` (answered, timed out) from both maps.
    fn remove(&self, id: &str) -> Option<Pending> {
        let mut inner = self.lock();
        let pending = inner.pending.remove(id)?;
        inner
            .by_session
            .remove(&(pending.org_id.clone(), pending.ah_session_id.clone()));
        Some(pending)
    }

    /// The asks of `org_id` waiting for a proxy, up to
    /// [`LLM_PROXY_CONTEXT_REQUESTS_MAX`], each handed to this poller only;
    /// empty when `wait` elapses with none. Records that the organization's
    /// proxy is polling.
    pub async fn poll(&self, org_id: &str, wait: Duration) -> Vec<LlmProxyContextRequest> {
        let deadline = Instant::now() + wait;
        // Counts this poll as waiting until it returns or its request is
        // dropped (the proxy went away mid-wait), and stamps its end.
        let _waiting = PollInFlight::enter(self, org_id);
        loop {
            let notifier = {
                let mut inner = self.lock();
                inner.last_poll.insert(org_id.to_string(), Instant::now());
                let now = Instant::now();
                let mut ready: Vec<(&String, &mut Pending)> = inner
                    .pending
                    .iter_mut()
                    .filter(|(_, p)| p.org_id == org_id && !p.handed && p.deadline > now)
                    .collect();
                ready.sort_by_key(|(_, p)| p.deadline);
                let asks: Vec<LlmProxyContextRequest> = ready
                    .into_iter()
                    .take(LLM_PROXY_CONTEXT_REQUESTS_MAX)
                    .map(|(id, pending)| {
                        pending.handed = true;
                        LlmProxyContextRequest {
                            id: id.clone(),
                            ah_session_id: pending.ah_session_id.clone(),
                            capture_session_id: pending.capture_session_id.clone(),
                            request_id: pending.request_id.clone(),
                            refresh: pending.refresh,
                            deadline_ms: pending.deadline_ms,
                        }
                    })
                    .collect();
                if !asks.is_empty() {
                    return asks;
                }
                Arc::clone(inner.notifiers.entry(org_id.to_string()).or_default())
            };
            let notified = notifier.notified();
            tokio::pin!(notified);
            // Register for the notification before re-checking, so an ask queued
            // between the check above and here is not missed.
            notified.as_mut().enable();
            if Instant::now() >= deadline {
                self.lock().last_poll.insert(org_id.to_string(), Instant::now());
                return Vec::new();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = tokio::time::timeout(remaining, notified).await;
            if Instant::now() >= deadline {
                // One last look, then the empty answer.
                let mut inner = self.lock();
                inner.last_poll.insert(org_id.to_string(), Instant::now());
                let now = Instant::now();
                let mut asks = Vec::new();
                for (id, pending) in inner.pending.iter_mut() {
                    if pending.org_id == org_id && !pending.handed && pending.deadline > now {
                        pending.handed = true;
                        asks.push(LlmProxyContextRequest {
                            id: id.clone(),
                            ah_session_id: pending.ah_session_id.clone(),
                            capture_session_id: pending.capture_session_id.clone(),
                            request_id: pending.request_id.clone(),
                            refresh: pending.refresh,
                            deadline_ms: pending.deadline_ms,
                        });
                        if asks.len() >= LLM_PROXY_CONTEXT_REQUESTS_MAX {
                            break;
                        }
                    }
                }
                return asks;
            }
        }
    }

    /// Take a proxy's answer to ask `id`. `None` when the ask is unknown,
    /// expired, already answered, or another organization's (the route
    /// answers `404` for all four alike); otherwise the answer is validated
    /// and handed to every waiting caller.
    pub fn answer(&self, org_id: &str, id: &str, answer: LlmProxyContextAnswer) -> Option<()> {
        let outcome = {
            let inner = self.lock();
            let pending = inner.pending.get(id)?;
            if pending.org_id != org_id || pending.deadline <= Instant::now() {
                return None;
            }
            outcome_of_answer(
                &pending.ah_session_id,
                pending.request_id.as_deref(),
                answer,
            )
        };
        let pending = self.remove(id)?;
        for waiter in pending.waiters {
            let _ = waiter.send(outcome.clone());
        }
        Some(())
    }
}

/// Wait for an ask's outcome until its deadline.
async fn await_outcome(
    broker: &ContextAskBroker,
    receiver: oneshot::Receiver<AskOutcome>,
    id: String,
    deadline: Instant,
) -> AskOutcome {
    match tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), receiver).await {
        Ok(Ok(outcome)) => outcome,
        // The sender was dropped: the ask was removed unanswered.
        Ok(Err(_)) => Err(AskFailure::HolderError),
        Err(_) => {
            // The deadline passed: the ask is gone (its callers all time out
            // at the same deadline), and no answer is accepted any more.
            broker.remove(&id);
            Err(AskFailure::Timeout)
        }
    }
}

/// Check a proxy's answer against the ask: it names the asked session, fits
/// the schema (the contract's types refused unknown fields on the way in) and
/// the 256 KiB bound, and answers the request the caller asked for
/// (`requested`, when the caller named one). An answer that does not is a
/// holder error, never relayed.
pub fn outcome_of_answer(
    ah_session_id: &str,
    requested: Option<&str>,
    answer: LlmProxyContextAnswer,
) -> AskOutcome {
    match (answer.result, answer.error) {
        (Some(result), None) => {
            let size = serde_json::to_vec(&result).map_or(usize::MAX, |bytes| bytes.len());
            let names_the_ask = result.is_consistent_for(ah_session_id)
                && requested.is_none_or(|wanted| wanted == result.request_id);
            if size > CONTEXT_BREAKDOWN_BYTES_MAX || !names_the_ask {
                return Err(AskFailure::HolderError);
            }
            Ok(Arc::new(result))
        }
        (None, Some(error)) => Err(match error.code.as_str() {
            "request_superseded" => AskFailure::Superseded {
                latest_request_id: error.latest_request_id,
            },
            "body_unavailable" => AskFailure::BodyUnavailable {
                reason: match error.reason.as_deref() {
                    Some("session_ended") => Some(ContextBodyUnavailableReason::SessionEnded),
                    Some("evicted") => Some(ContextBodyUnavailableReason::Evicted),
                    Some("too_large") => Some(ContextBodyUnavailableReason::TooLarge),
                    Some("not_captured") => Some(ContextBodyUnavailableReason::NotCaptured),
                    _ => None,
                },
            },
            "unparseable_body" => AskFailure::Unparseable,
            _ => AskFailure::HolderError,
        }),
        // Both, or neither: not an answer.
        _ => Err(AskFailure::HolderError),
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests of the queue's bounds, joins and answer checks. No mock: the
    //! broker is driven directly, and the answers are real breakdowns parsed
    //! from the contract's JSON. The 60-second deadline itself is covered end to
    //! end by `tests/context_breakdown_hub.rs` (the `503` and `504` paths), since
    //! waiting it out here would only repeat that wait.

    use super::*;
    use serde_json::json;
    use std::io::Write as _;

    /// Per-test log file (AGENTS.md "Test writing guidelines"); its path is
    /// printed only when the test fails.
    struct TestLog(std::path::PathBuf, std::fs::File);

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-rest-server-context-asks-logs");
            std::fs::create_dir_all(&dir).expect("log dir");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::File::create(&path).expect("log file");
            Self(path, file)
        }

        fn line(&mut self, text: impl AsRef<str>) {
            let _ = writeln!(self.1, "{}", text.as_ref());
        }
    }

    impl Drop for TestLog {
        // Test code may print its log's path when the test panics (Logging Guidelines).
        #[allow(clippy::disallowed_methods)]
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!("test log: {}", self.0.display());
            }
        }
    }

    fn breakdown(session: &str, request: &str) -> ContextBreakdown {
        serde_json::from_value(json!({
            "sessionId": session, "requestId": request, "model": "claude-sonnet-4-5",
            "answeredAtMs": 1, "computedAtMs": 1,
            "window": {"tokens": 200_000, "source": "catalog"},
            "prompt": {"tokens": 100}, "output": {"tokens": 5},
            "counting": {"method": "claude-legacy-bpe", "estimated": true, "reason": "proportional", "scale": 0.9},
            "parts": [
                {"kind": "system", "tokens": 10, "estimated": true}, {"kind": "tools", "tokens": 20, "estimated": true},
                {"kind": "memory", "tokens": 30, "estimated": true}, {"kind": "messages", "tokens": 40, "estimated": true}],
            "toolSets": [], "files": [],
            "filesOmitted": {"count": 0, "tokens": 0}, "otherToolResults": {"tokens": 0, "count": 0}, "largestItems": [],
            "cache": {"readTokens": 90, "write5mTokens": 0, "write1hTokens": 0, "writeDefaultTokens": 0,
                      "uncachedTokens": 10, "lifetime": "5m", "expiresInMs": 120_000, "expired": false}
        }))
        .expect("a valid breakdown")
    }

    fn answer_with(result: ContextBreakdown) -> LlmProxyContextAnswer {
        LlmProxyContextAnswer {
            result: Some(result),
            error: None,
        }
    }

    fn ask_for(
        org: &str,
        session: &str,
        owner: &str,
        request: Option<&str>,
        refresh: bool,
    ) -> AskRequest {
        AskRequest {
            org_id: org.to_string(),
            ah_session_id: session.to_string(),
            capture_session_id: format!("cs-{session}"),
            owner_key: owner.to_string(),
            request_id: request.map(str::to_string),
            refresh,
        }
    }

    /// Make `org`'s proxy look like it is polling, without taking an ask.
    async fn proxy_polls(broker: &Arc<ContextAskBroker>, org: &str) {
        let _ = broker.poll(org, Duration::ZERO).await;
    }

    #[tokio::test]
    async fn an_ask_is_refused_unreachable_while_no_proxy_polls_the_organization() {
        let mut log = TestLog::new("unpolled");
        let broker = ContextAskBroker::default();
        let outcome = broker.ask(ask_for("org-a", "s1", "u1", None, false)).await;
        log.line(format!("{outcome:?}"));
        assert!(matches!(outcome, Err(AskFailure::Unreachable)));
        assert_eq!(
            broker.outstanding(),
            0,
            "nothing is queued for a proxy that is not polling"
        );
    }

    /// A proxy waiting in a long poll is polling for the whole wait, however
    /// short the freshness window; once its poll is dropped (the proxy went
    /// away mid-wait) it stops polling one window later, not one poll wait
    /// later. The window is configured short, as the end-to-end tests do.
    #[tokio::test]
    async fn a_waiting_poll_counts_as_polling_and_a_dropped_one_ends_it_one_window_later() {
        let mut log = TestLog::new("in-flight");
        let window = Duration::from_millis(200);
        let broker = Arc::new(ContextAskBroker::with_poller_fresh(window));
        assert!(!broker.proxy_polling("org-a"), "no poll yet");
        let waiting = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move { broker.poll("org-a", Duration::from_secs(30)).await })
        };
        // Past several windows, the poll still waits: still polling.
        tokio::time::sleep(window * 4).await;
        log.line(format!(
            "waiting after 4 windows: {}",
            broker.proxy_polling("org-a")
        ));
        assert!(broker.proxy_polling("org-a"), "a waiting poll is polling");
        assert!(
            !broker.proxy_polling("org-b"),
            "for its own organization only"
        );
        // The proxy goes away mid-wait: its request is dropped.
        waiting.abort();
        let _ = waiting.await;
        assert!(
            broker.proxy_polling("org-a"),
            "polling for one window after it ended"
        );
        tokio::time::sleep(window * 2).await;
        log.line(format!(
            "2 windows after the drop: {}",
            broker.proxy_polling("org-a")
        ));
        assert!(
            !broker.proxy_polling("org-a"),
            "not polling a window after the drop"
        );
        let outcome = broker.ask(ask_for("org-a", "s1", "u1", None, false)).await;
        assert!(
            matches!(outcome, Err(AskFailure::Unreachable)),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn the_default_window_is_poller_fresh() {
        let broker = ContextAskBroker::default();
        assert_eq!(broker.poller_fresh, POLLER_FRESH);
    }

    #[tokio::test]
    async fn a_polled_ask_is_handed_to_one_poller_only_and_answered() {
        let mut log = TestLog::new("handed-once");
        let broker = Arc::new(ContextAskBroker::default());
        proxy_polls(&broker, "org-a").await;
        let asker = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move {
                broker.ask(ask_for("org-a", "s1", "u1", Some("req-1"), false)).await
            })
        };
        let asks = broker.poll("org-a", Duration::from_secs(5)).await;
        log.line(format!("handed: {asks:?}"));
        assert_eq!(asks.len(), 1);
        assert_eq!(
            (
                asks[0].ah_session_id.as_str(),
                asks[0].request_id.as_deref()
            ),
            ("s1", Some("req-1"))
        );
        assert!(
            broker.poll("org-a", Duration::ZERO).await.is_empty(),
            "handed once, not again"
        );
        assert!(
            broker
                .answer("org-b", &asks[0].id, answer_with(breakdown("s1", "req-1")))
                .is_none(),
            "another organization's proxy"
        );
        assert!(
            broker
                .answer("org-a", &asks[0].id, answer_with(breakdown("s1", "req-1")))
                .is_some()
        );
        let outcome = asker.await.expect("the asker");
        assert_eq!(outcome.expect("answered").request_id, "req-1");
        assert_eq!(broker.outstanding(), 0);
        assert!(
            broker
                .answer("org-a", &asks[0].id, answer_with(breakdown("s1", "req-1")))
                .is_none(),
            "answered once"
        );
    }

    #[tokio::test]
    async fn an_identical_ask_joins_the_outstanding_one_and_every_caller_gets_the_answer() {
        let mut log = TestLog::new("join");
        let broker = Arc::new(ContextAskBroker::default());
        proxy_polls(&broker, "org-a").await;
        let spawn_ask = |owner: &'static str| {
            let broker = Arc::clone(&broker);
            tokio::spawn(
                async move { broker.ask(ask_for("org-a", "s1", owner, None, false)).await },
            )
        };
        let first = spawn_ask("u1");
        let second = spawn_ask("u2");
        // Let both reach the queue before the poller takes the ask.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let asks = broker.poll("org-a", Duration::from_secs(5)).await;
        log.line(format!("asks handed: {}", asks.len()));
        assert_eq!(asks.len(), 1, "one computation for two identical asks");
        broker.answer("org-a", &asks[0].id, answer_with(breakdown("s1", "req-9")));
        assert_eq!(
            first.await.expect("first").expect("answered").request_id,
            "req-9"
        );
        assert_eq!(
            second.await.expect("second").expect("answered").request_id,
            "req-9"
        );
    }

    #[tokio::test]
    async fn a_different_ask_for_a_session_with_one_outstanding_is_refused_429() {
        let mut log = TestLog::new("different-ask");
        let broker = Arc::new(ContextAskBroker::default());
        proxy_polls(&broker, "org-a").await;
        let pending = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move {
                broker.ask(ask_for("org-a", "s1", "u1", Some("req-1"), false)).await
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let other = broker.ask(ask_for("org-a", "s1", "u1", Some("req-2"), false)).await;
        log.line(format!("{other:?}"));
        assert!(matches!(other, Err(AskFailure::TooManyRequests { .. })));
        let asks = broker.poll("org-a", Duration::from_secs(5)).await;
        broker.answer("org-a", &asks[0].id, answer_with(breakdown("s1", "req-1")));
        pending.await.expect("the asker").expect("answered");
    }

    #[tokio::test]
    async fn an_owner_has_at_most_four_asks_outstanding_and_the_fifth_is_429() {
        let mut log = TestLog::new("owner-limit");
        let broker = Arc::new(ContextAskBroker::default());
        proxy_polls(&broker, "org-a").await;
        let mut askers = Vec::new();
        for i in 0..ASKS_PER_OWNER_MAX {
            let broker = Arc::clone(&broker);
            let session = format!("s{i}");
            askers.push(tokio::spawn(async move {
                broker.ask(ask_for("org-a", &session, "u1", None, false)).await
            }));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(broker.outstanding(), ASKS_PER_OWNER_MAX);
        let fifth = broker.ask(ask_for("org-a", "s-extra", "u1", None, false)).await;
        log.line(format!("fifth: {fifth:?}"));
        assert!(matches!(fifth, Err(AskFailure::TooManyRequests { .. })));
        // Another owner is not held to this owner's count.
        let other_owner = {
            let broker = Arc::clone(&broker);
            tokio::spawn(
                async move { broker.ask(ask_for("org-a", "s-other", "u2", None, false)).await },
            )
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(broker.outstanding(), ASKS_PER_OWNER_MAX + 1);
        let asks = broker.poll("org-a", Duration::from_secs(5)).await;
        for ask in &asks {
            let s = ask.ah_session_id.clone();
            broker.answer("org-a", &ask.id, answer_with(breakdown(&s, "req")));
        }
        for asker in askers {
            asker.await.expect("asker").ok();
        }
        other_owner.await.expect("other owner").ok();
    }

    #[tokio::test]
    async fn a_refresh_is_allowed_once_a_minute_per_session() {
        let mut log = TestLog::new("refresh");
        let broker = Arc::new(ContextAskBroker::default());
        proxy_polls(&broker, "org-a").await;
        let first = {
            let broker = Arc::clone(&broker);
            tokio::spawn(async move { broker.ask(ask_for("org-a", "s1", "u1", None, true)).await })
        };
        let asks = broker.poll("org-a", Duration::from_secs(5)).await;
        assert_eq!(asks.len(), 1);
        broker.answer("org-a", &asks[0].id, answer_with(breakdown("s1", "req")));
        first.await.expect("first").expect("answered");
        let again = broker.ask(ask_for("org-a", "s1", "u1", None, true)).await;
        log.line(format!("{again:?}"));
        assert!(
            matches!(again, Err(AskFailure::TooManyRequests { retry_after_secs }) if retry_after_secs >= 1)
        );
    }

    #[test]
    fn an_answer_for_another_session_or_another_request_is_a_holder_error() {
        let mut log = TestLog::new("answer-checks");
        let wrong_session = outcome_of_answer("s1", None, answer_with(breakdown("s2", "req")));
        log.line(format!("{wrong_session:?}"));
        assert!(matches!(wrong_session, Err(AskFailure::HolderError)));
        let wrong_request =
            outcome_of_answer("s1", Some("req-a"), answer_with(breakdown("s1", "req-b")));
        assert!(matches!(wrong_request, Err(AskFailure::HolderError)));
        let right = outcome_of_answer("s1", Some("req-a"), answer_with(breakdown("s1", "req-a")));
        assert!(right.is_ok());
    }

    #[test]
    fn an_answer_with_both_or_neither_of_result_and_error_is_a_holder_error() {
        let both = LlmProxyContextAnswer {
            result: Some(breakdown("s1", "req")),
            error: Some(serde_json::from_value(json!({"code": "holder_error"})).expect("error")),
        };
        assert!(matches!(
            outcome_of_answer("s1", None, both),
            Err(AskFailure::HolderError)
        ));
        let neither = LlmProxyContextAnswer {
            result: None,
            error: None,
        };
        assert!(matches!(
            outcome_of_answer("s1", None, neither),
            Err(AskFailure::HolderError)
        ));
    }

    #[test]
    fn a_superseded_error_names_the_latest_request_it_is_given() {
        let error = serde_json::from_value(
            json!({"code": "request_superseded", "latest_request_id": "req-new"}),
        )
        .expect("error");
        let outcome = outcome_of_answer(
            "s1",
            None,
            LlmProxyContextAnswer {
                result: None,
                error: Some(error),
            },
        );
        assert!(
            matches!(outcome, Err(AskFailure::Superseded { latest_request_id: Some(ref id) }) if id == "req-new")
        );
    }

    #[test]
    fn local_refresh_is_limited_per_session_and_local_asks_are_bounded() {
        let mut log = TestLog::new("local-admit");
        let broker = ContextAskBroker::default();
        let first = broker.local_admit("s1", true).expect("the first refresh");
        log.line("first refresh admitted");
        drop(first);
        assert!(matches!(
            broker.local_admit("s1", true),
            Err(AskFailure::TooManyRequests { .. })
        ));
        let mut held = Vec::new();
        for _ in 0..ASKS_PER_OWNER_MAX {
            held.push(broker.local_admit("s-other", false).expect("within the limit"));
        }
        assert!(matches!(
            broker.local_admit("s-x", false),
            Err(AskFailure::TooManyRequests { .. })
        ));
        drop(held);
        assert!(
            broker.local_admit("s-x", false).is_ok(),
            "a permit returns when its ask ends"
        );
    }
}
