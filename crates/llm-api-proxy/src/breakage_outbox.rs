// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proxy's breakage reporting over the daemon's local outbox route
//! (`specs/Account-Limits-Dashboard.md` § Collector health, "Breakage
//! telemetry"; `specs/Breakage-Ingestion-API.md` § Architecture; milestone
//! AL22 of `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The proxy is not the installation's sender: the device daemon is. When the
//! proxy's limit recorder ([`crate::account_limits::AccountLimitRecorder`])
//! finds a drifted usage body or a header value its table rejects, it builds a
//! [`BreakageEvent`] and hands it to a [`BreakageSubmitter`]. The production
//! one, [`DaemonOutboxReporter`], posts the event's wire form to the daemon's
//! `POST /api/v1/breakage-reports/outbox` with a GUI token the launcher
//! minted for this session and handed over in the wrapper's environment
//! ([`BREAKAGE_OUTBOX_URL_ENV`], [`BREAKAGE_OUTBOX_TOKEN_ENV`]).
//!
//! * **Only unsandboxed.** The launcher hands these coordinates only to a
//!   capture wrapper that runs on the host (sink (a)). A wrapper inside a
//!   sandbox (sink (b)) holds a session capability token, which the route
//!   refuses, and it is never given a reporter
//!   (spec § Breakage telemetry, privacy rule 3).
//! * **Only with reporting on.** The launcher hands the coordinates only when
//!   the operator's consent gate is on, and the reporter keeps asking the
//!   daemon (`GET /api/v1/breakage-reports/preview`, at most every
//!   [`GATE_RECHECK`]); while the answer is "off" the recorder builds no
//!   event.
//! * **Never on the response path.** [`DaemonOutboxReporter::submit`] only
//!   queues (a bounded channel, [`QUEUE_CAPACITY`]); one background task
//!   posts. A full queue, a daemon that is gone or a refusal drops the event:
//!   breakage recurs, so a lost event costs nothing. Nothing here can change
//!   a proxied request.
//! * **Bounded.** [`ah_account_limits::breakage::ReportLimiter`] admits at
//!   most 10 of one event and 64 in all per hour from this process.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::breakage::ReportLimiter;
use ah_breakage_report::BreakageEvent;
use futures::future::BoxFuture;
use tokio::sync::mpsc;
use tracing::debug;
use zeroize::Zeroizing;

/// The environment variable naming the daemon's REST base URL for the
/// outbox route (`http://127.0.0.1:<port>`), set by the launcher for a
/// capture wrapper on the host.
pub const BREAKAGE_OUTBOX_URL_ENV: &str = "AH_BREAKAGE_OUTBOX_URL";

/// The environment variable holding the GUI token the outbox route admits.
/// Credential material: it never reaches argv, a log or the agent.
pub const BREAKAGE_OUTBOX_TOKEN_ENV: &str = "AH_BREAKAGE_OUTBOX_TOKEN";

/// The daemon outbox coordinates a launcher hands a **prepared session** of
/// the long-running proxy (`/prepare-session`'s `session_account_binding`,
/// milestone AL26; spec § Collector health, "Breakage telemetry", "How it
/// is wired"): the daemon's REST base URL and the connection-bound GUI token
/// the launch holds, the same pair a capture wrapper on the host receives
/// in its environment ([`BREAKAGE_OUTBOX_URL_ENV`],
/// [`BREAKAGE_OUTBOX_TOKEN_ENV`]). Sent only while the consent gate is on.
///
/// The token is credential material: `Debug` never prints it, and the
/// proxy keeps it only inside the session's [`DaemonOutboxHttp`].
#[derive(Clone, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct BreakageOutboxCoordinates {
    /// The daemon's REST base URL (`http://127.0.0.1:<port>`).
    pub base_url: String,
    /// The GUI token the outbox route admits.
    pub token: String,
}

impl fmt::Debug for BreakageOutboxCoordinates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BreakageOutboxCoordinates")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl BreakageOutboxCoordinates {
    /// The reporter of these coordinates, spawned on the current runtime;
    /// `None` (and a debug line, never the token) when they are unusable
    /// (not loopback `http://`, an empty token) or no runtime runs.
    pub fn reporter(&self) -> Option<Arc<dyn BreakageSubmitter>> {
        match DaemonOutboxHttp::new(&self.base_url, self.token.clone()) {
            Ok(client) => DaemonOutboxReporter::spawn(Arc::new(client))
                .map(|reporter| reporter as Arc<dyn BreakageSubmitter>),
            Err(error) => {
                debug!(
                    error = %format!("{error:#}"),
                    "breakage reports: the outbox coordinates are unusable; reporting nothing"
                );
                None
            }
        }
    }
}

/// How many events wait for the poster at most; more are dropped.
pub const QUEUE_CAPACITY: usize = 16;

/// How often the reporter asks the daemon whether reporting is still on.
pub const GATE_RECHECK: Duration = Duration::from_secs(300);

/// How long one request to the daemon may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the recorder hands its breakage events.
pub trait BreakageSubmitter: Send + Sync + fmt::Debug {
    /// Whether reporting is on (the daemon's consent gate, as last seen).
    /// The recorder builds no event while it is off.
    fn enabled(&self) -> bool;

    /// Hand `event`, observed at `now_ms`, on without waiting. `false` when
    /// it was dropped (rate limit, a full queue, reporting off).
    fn submit(&self, event: &BreakageEvent, now_ms: i64) -> bool;
}

/// What the daemon answered, as the poster needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxAnswer {
    /// Accepted (or dropped by the subsystem allow-list, which the proxy
    /// cannot change).
    Accepted,
    /// The credential was refused (`401`/`403`): the launch that minted it
    /// is over, or it never was one the route admits. The reporter stops.
    Refused,
    /// Anything else: this event is dropped, the next one tried.
    Failed,
}

/// The daemon's local routes, behind a seam so that the reporter's queueing,
/// limiting and stopping are tested without a socket. Production:
/// [`DaemonOutboxHttp`].
pub trait OutboxClient: Send + Sync + fmt::Debug {
    /// `POST` one event's wire form to the outbox route.
    fn post(&self, event: Vec<u8>) -> BoxFuture<'_, OutboxAnswer>;
    /// Whether the daemon's consent gate is on (`send` or `dry_run`);
    /// `None` when the daemon did not answer.
    fn reporting_on(&self) -> BoxFuture<'_, Option<bool>>;
}

/// The daemon's outbox and preview routes over loopback HTTP, with the GUI
/// token the launcher minted.
pub struct DaemonOutboxHttp {
    outbox_url: String,
    preview_url: String,
    token: Zeroizing<String>,
    http: reqwest::Client,
}

impl fmt::Debug for DaemonOutboxHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonOutboxHttp")
            .field("outbox_url", &self.outbox_url)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Whether `url` is plain `http://` to a loopback address (`localhost`,
/// `127.0.0.0/8`, `::1`) with no query: the only kind of URL the outbox's
/// GUI token may travel to. Used for the daemon's URL here, and by the
/// launcher for the long-running proxy's URL before it hands that proxy the
/// token in `/prepare-session` (milestone AL26): the request is plain HTTP,
/// so a proxy elsewhere on the network would receive the token in clear.
pub fn is_loopback_http_url(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    let loopback = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    });
    url.scheme() == "http" && loopback && url.query().is_none()
}

impl DaemonOutboxHttp {
    /// A client of the daemon at `base_url` (its REST root) presenting
    /// `token`. Refuses anything but `http://` to a loopback address: the
    /// token is a GUI token and goes to the local daemon only.
    pub fn new(base_url: &str, token: String) -> anyhow::Result<Self> {
        if !is_loopback_http_url(base_url) {
            anyhow::bail!("the breakage outbox URL must be http:// to a loopback address");
        }
        let url = reqwest::Url::parse(base_url.trim())?;
        if token.trim().is_empty() {
            anyhow::bail!("the breakage outbox token is empty");
        }
        let base = url.as_str().trim_end_matches('/').to_string();
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // The daemon is local; the proxy's own proxy settings never apply.
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            outbox_url: format!("{base}/api/v1/breakage-reports/outbox"),
            preview_url: format!("{base}/api/v1/breakage-reports/preview"),
            token: Zeroizing::new(token.trim().to_string()),
            http,
        })
    }

    fn authorization(&self) -> String {
        format!("AhUiToken {}", self.token.as_str())
    }
}

impl OutboxClient for DaemonOutboxHttp {
    fn post(&self, event: Vec<u8>) -> BoxFuture<'_, OutboxAnswer> {
        Box::pin(async move {
            let response = self
                .http
                .post(&self.outbox_url)
                .header(reqwest::header::AUTHORIZATION, self.authorization())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(event)
                .send()
                .await;
            match response.map(|response| response.status().as_u16()) {
                Ok(202) => OutboxAnswer::Accepted,
                Ok(401 | 403) => OutboxAnswer::Refused,
                Ok(status) => {
                    debug!(status, "breakage reports: the daemon did not take an event");
                    OutboxAnswer::Failed
                }
                Err(_) => OutboxAnswer::Failed,
            }
        })
    }

    fn reporting_on(&self) -> BoxFuture<'_, Option<bool>> {
        Box::pin(async move {
            let response = self
                .http
                .get(&self.preview_url)
                .header(reqwest::header::AUTHORIZATION, self.authorization())
                .send()
                .await
                .ok()?;
            if !response.status().is_success() {
                return None;
            }
            let preview: serde_json::Value = response.json().await.ok()?;
            let mode = preview.get("mode")?.as_str()?;
            Some(mode == "send" || mode == "dry_run")
        })
    }
}

/// The production [`BreakageSubmitter`] (module docs).
pub struct DaemonOutboxReporter {
    enabled: Arc<AtomicBool>,
    queue: mpsc::Sender<Vec<u8>>,
    limiter: Mutex<ReportLimiter>,
    posted: Arc<AtomicU64>,
    dropped: AtomicU64,
}

impl fmt::Debug for DaemonOutboxReporter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonOutboxReporter")
            .field("enabled", &self.enabled.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl DaemonOutboxReporter {
    /// A reporter posting through `client`, its poster spawned on the
    /// current Tokio runtime. Reporting starts on (the launcher handed the
    /// coordinates because the gate was on) and the poster asks the daemon
    /// again at once and every [`GATE_RECHECK`]. `None` outside a runtime.
    pub fn spawn(client: Arc<dyn OutboxClient>) -> Option<Arc<Self>> {
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let (queue, mut events) = mpsc::channel::<Vec<u8>>(QUEUE_CAPACITY);
        let enabled = Arc::new(AtomicBool::new(true));
        let posted = Arc::new(AtomicU64::new(0));
        let reporter = Arc::new(Self {
            enabled: Arc::clone(&enabled),
            queue,
            limiter: Mutex::new(ReportLimiter::new()),
            posted: Arc::clone(&posted),
            dropped: AtomicU64::new(0),
        });
        runtime.spawn(async move {
            // The gate first, before anything is taken off the queue: an
            // event the recorder queued before this task first ran is never
            // posted past a gate that is already off. (An interval's first
            // tick is not ready on its first poll, so a `select!` against
            // the queue would post a queued event before asking.)
            if let Some(on) = client.reporting_on().await {
                enabled.store(on, Ordering::Relaxed);
            }
            let mut recheck =
                tokio::time::interval_at(tokio::time::Instant::now() + GATE_RECHECK, GATE_RECHECK);
            recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = recheck.tick() => {
                        if let Some(on) = client.reporting_on().await {
                            enabled.store(on, Ordering::Relaxed);
                        }
                    }
                    event = events.recv() => {
                        let Some(event) = event else { break };
                        if !enabled.load(Ordering::Relaxed) {
                            continue;
                        }
                        match client.post(event).await {
                            OutboxAnswer::Accepted => {
                                posted.fetch_add(1, Ordering::Relaxed);
                            }
                            OutboxAnswer::Refused => {
                                // The token is no longer admitted: nothing
                                // this process posts can be, so it stops.
                                debug!("breakage reports: the daemon refused this session's token; \
                                        the proxy stops reporting");
                                enabled.store(false, Ordering::Relaxed);
                                break;
                            }
                            OutboxAnswer::Failed => {}
                        }
                    }
                }
            }
        });
        Some(reporter)
    }

    /// How many events the daemon accepted.
    pub fn posted(&self) -> u64 {
        self.posted.load(Ordering::Relaxed)
    }

    /// How many events were dropped here (rate limit, a full queue).
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl BreakageSubmitter for DaemonOutboxReporter {
    fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    fn submit(&self, event: &BreakageEvent, now_ms: i64) -> bool {
        if !self.enabled() {
            return false;
        }
        let admitted = self
            .limiter
            .lock()
            .map(|mut limiter| limiter.admit(event, now_ms))
            .unwrap_or(false);
        let queued = admitted
            && event
                .to_json_bytes()
                .ok()
                .is_some_and(|bytes| self.queue.try_send(bytes).is_ok());
        if !queued {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        queued
    }
}

#[cfg(test)]
mod tests {
    //! The reporter's queueing, limiting and stopping, with an in-memory
    //! [`OutboxClient`] (justified: these rules are the reporter's own; the
    //! real route and its refusals are exercised against the real daemon
    //! server in `tests/account_limits_breakage.rs`).

    use super::*;
    use ah_account_limits::LimitSource;
    use ah_account_limits::breakage::Breakage;
    use ah_breakage_report::ErrorClass;

    #[derive(Debug, Default)]
    struct Script {
        answer: Mutex<Option<OutboxAnswer>>,
        posts: Mutex<Vec<Vec<u8>>>,
        on: Mutex<Option<bool>>,
    }

    impl OutboxClient for Script {
        fn post(&self, event: Vec<u8>) -> BoxFuture<'_, OutboxAnswer> {
            Box::pin(async move {
                self.posts.lock().expect("posts").push(event);
                self.answer.lock().expect("answer").unwrap_or(OutboxAnswer::Accepted)
            })
        }

        fn reporting_on(&self) -> BoxFuture<'_, Option<bool>> {
            Box::pin(async move { *self.on.lock().expect("on") })
        }
    }

    fn event(class: ErrorClass) -> BreakageEvent {
        Breakage::Http {
            surface: "anthropic.oauth_usage",
            class,
        }
        .event(LimitSource::ProviderApi, None)
        .expect("valid")
    }

    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    #[tokio::test]
    async fn events_are_limited_queued_and_posted() {
        let script = Arc::new(Script::default());
        let reporter = DaemonOutboxReporter::spawn(script.clone()).expect("runtime");
        assert!(reporter.enabled());
        let repeated = event(ErrorClass::Http404);
        let mut queued = 0;
        for _ in 0..12 {
            if reporter.submit(&repeated, 3_600_000) {
                queued += 1;
            }
            settle().await;
        }
        assert_eq!(queued, 10, "ten of one kind per hour");
        assert_eq!(reporter.dropped(), 2);
        assert_eq!(script.posts.lock().expect("posts").len(), 10);
        assert_eq!(reporter.posted(), 10);
    }

    #[tokio::test]
    async fn a_refused_token_stops_the_reporter_and_an_off_gate_pauses_it() {
        let script = Arc::new(Script::default());
        *script.on.lock().expect("on") = Some(false);
        let reporter = DaemonOutboxReporter::spawn(script.clone()).expect("runtime");
        settle().await;
        assert!(!reporter.enabled(), "the daemon said reporting is off");
        assert!(!reporter.submit(&event(ErrorClass::Http404), 0));
        assert!(script.posts.lock().expect("posts").is_empty());

        let script = Arc::new(Script::default());
        *script.answer.lock().expect("answer") = Some(OutboxAnswer::Refused);
        let reporter = DaemonOutboxReporter::spawn(script.clone()).expect("runtime");
        assert!(reporter.submit(&event(ErrorClass::Http404), 0));
        settle().await;
        assert!(!reporter.enabled(), "a refused token stops it");
        assert!(!reporter.submit(&event(ErrorClass::Http410), 0));
        assert_eq!(script.posts.lock().expect("posts").len(), 1);
    }

    /// An event the recorder queues before the poster first runs is not
    /// posted past a gate that is already off: the poster asks the gate
    /// first. Repeated, because a poster that raced the queue against its
    /// first gate check would post some of them.
    #[tokio::test]
    async fn an_event_queued_before_the_first_gate_check_is_not_posted_when_off() {
        for _ in 0..32 {
            let script = Arc::new(Script::default());
            *script.on.lock().expect("on") = Some(false);
            let reporter = DaemonOutboxReporter::spawn(script.clone()).expect("runtime");
            // The poster has not run yet: reporting still reads as on.
            assert!(reporter.submit(&event(ErrorClass::Http404), 0));
            settle().await;
            assert!(!reporter.enabled(), "the daemon said reporting is off");
            assert!(
                script.posts.lock().expect("posts").is_empty(),
                "nothing is posted past an off gate"
            );
        }
    }

    #[test]
    fn the_client_accepts_only_loopback_http_and_never_prints_its_token() {
        let token = "invented-gui-token-al22".to_string();
        assert!(DaemonOutboxHttp::new("https://127.0.0.1:1", token.clone()).is_err());
        assert!(DaemonOutboxHttp::new("http://example.invalid:1", token.clone()).is_err());
        assert!(DaemonOutboxHttp::new("http://127.0.0.1:1/?q=1", token.clone()).is_err());
        assert!(DaemonOutboxHttp::new("http://127.0.0.1:1", " ".to_string()).is_err());
        let client = DaemonOutboxHttp::new("http://127.0.0.1:1/", token.clone()).expect("loopback");
        assert!(!format!("{client:?}").contains(&token));
    }
}
