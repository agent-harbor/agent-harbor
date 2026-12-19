// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's feed of the remote proxy's usage records for a recorded
//! remote-mode launch (`specs/LLM-Request-Capture.md` LRC-AREQ1, "remote
//! proxy"): the remote proxy posts one record per request to the server that
//! vouches for it (the hub), which forwards it on the session's event stream
//! (`GET /api/v1/sessions/{id}/events`, as `llm_usage` events). The recorder
//! reads them through [`ah_tui::live_usage_feed::RemoteUsageSource`].
//!
//! The stream is read with the launch's own credential for that server, and
//! reconnected while the recorder wants it, paced so the wrappers of a host
//! do not reach the hub together ([`ah_rest_client::herd::StreamPacer`];
//! LRC-AREQ1, "Reconnecting to the hub's stream"; RA-M11). The hub serves the
//! session only once the proxy announced its capture session, and a hub
//! restart ends every wrapper's stream at once. Only records the remote proxy
//! produced are passed on; the hub's copy of what the device itself uploaded
//! is not.

use std::time::Duration;

use ah_llm_usage::UsageSource;
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent};
use ah_rest_client::RestClient;
use ah_rest_client::herd::{
    BACKOFF_BASE, Backoff, FIRST_CONNECT_SPREAD, HubFailure, StreamPacer, bounded_retry_after,
    full_jitter, jittered_period,
};
use ah_tui::live_usage_feed::LocalRequests;
use futures_util::StreamExt as _;
use futures_util::stream::BoxStream;

/// The wire type of the usage records (`?kinds=`, HHP-M4).
const USAGE_KIND: &str = "llm_usage";

/// How long the feed waits, at most, between asks of a hub that does not
/// serve the session (a refusal: `404` before the proxy posted the
/// session's first record, and again 24 h after its last one; LRC-AREQ1,
/// "Reconnecting to the hub's stream"). Each wait is drawn within ±20 % of
/// it (32-48 min), so an idle session asks at most twice in any hour.
pub const REFUSED_IDLE_PERIOD: Duration = Duration::from_secs(40 * 60);

/// How long after the recorder saw a request the feed asks the hub: the
/// remote proxy posts the request's record when its response completes, and
/// the recorder sees it about then, so the feed lets the post land first.
/// A draw over [`FIRST_CONNECT_SPREAD`] is added.
pub const AFTER_REQUEST_SETTLE: Duration = Duration::from_secs(2);

/// [`ah_tui::live_usage_feed::RemoteUsageSource`] over the hub's session
/// event stream.
pub struct HubUsageSource {
    client: RestClient,
    /// Whether the account popup reads the daemon's relay: `Some(hub)` with
    /// the relay's hub when it relays this launch's, `Some(None)` when the
    /// daemon is asked but serves another hub, `None` for the hub only
    /// (daemon_account_source.rs).
    daemon_relay: Option<Option<String>>,
}

impl HubUsageSource {
    /// A source reading the hub `client` reaches, with its credential.
    pub fn new(client: RestClient) -> Self {
        Self {
            client,
            daemon_relay: None,
        }
    }

    /// The same source, its account popup reading the daemon's relay of
    /// `relay_hub` (RA-M3; `None`: the daemon relays no hub of this launch's,
    /// so the popup reads the hub, paced).
    pub fn with_daemon_relay(mut self, relay_hub: Option<String>) -> Self {
        self.daemon_relay = Some(relay_hub);
        self
    }
}

/// Whether `record` is the remote proxy's, or the hub's gap marker for its
/// stream of them (records were lost on the way; the figures are partial).
fn from_remote_proxy(record: &SessionLlmUsageEvent) -> bool {
    matches!(
        UsageSource::from_wire(&String::from_utf8_lossy(&record.source)),
        UsageSource::RemoteProxy | UsageSource::Gap
    )
}

/// Whether `record` is a gap marker (`source: gap`).
fn is_gap_marker(record: &SessionLlmUsageEvent) -> bool {
    UsageSource::from_wire(&String::from_utf8_lossy(&record.source)) == UsageSource::Gap
}

/// What the feed logs of a failed connection: the first failure, and each
/// one that differs from the one before, at info; the same failure again at
/// debug (LRC-AREQ1). A refused session can stay refused for hours, so
/// logging every attempt at info would flood the log, and logging them only
/// at debug hid a loop that kept recorders busy.
#[derive(Default)]
struct FailureLog {
    /// The last failure logged, as its message.
    last: Option<String>,
}

impl FailureLog {
    fn failed(
        &mut self,
        error: &ah_rest_client::RestClientError,
        class: HubFailure,
        retry_in: Duration,
    ) {
        let message = error.to_string();
        if self.last.as_deref() == Some(message.as_str()) {
            tracing::debug!(error = %message, ?class, ?retry_in, "the hub usage stream failed again");
        } else {
            tracing::info!(
                error = %message,
                ?class,
                ?retry_in,
                "the hub refused the usage stream or could not be reached; retrying"
            );
            self.last = Some(message);
        }
    }

    /// The stream delivered a new record: the next failure is news again.
    fn progressed(&mut self) {
        self.last = None;
    }
}

/// Read `session_id`'s remote-proxy records from the hub `client` reaches
/// into `tx` until its receiver goes away, reconnecting after each refusal,
/// failure or end of the stream once `sleep` has waited the
/// [`StreamPacer`]'s wait, drawn from `rng`:
///
/// - the first connection, up to 3 s, so a fleet that relaunches every
///   wrapper together connects over seconds rather than in one instant;
/// - after a stream the hub had accepted ends (a hub restart, a dropped
///   connection), 0-30 s, so a restart's reconnects arrive spread over half
///   a minute; longer while the stream keeps ending without a new record;
/// - after the hub failed a connection (`5xx`, `429`, a connection error),
///   a backoff from 1 s up to a minute, never sooner than its `Retry-After`;
/// - after the hub refused the session (`404` before the proxy posted the
///   session's first record, or 24 h after its last one; `403`), the feed
///   does not ask on a short timer. With `requests` (the recorder sees the
///   session's requests itself), it waits for the next one, then
///   [`AFTER_REQUEST_SETTLE`] and a draw over [`FIRST_CONNECT_SPREAD`], or
///   for [`REFUSED_IDLE_PERIOD`] at most. Without, a backoff from 1 s that
///   grows to [`REFUSED_IDLE_PERIOD`]. The first connection waits for a
///   request the same way, since the hub refuses the session until its
///   first record. When the recorder signals the ending (the agent exited
///   and it reads the last records), the feed asks at once, and after a
///   refusal every [`AFTER_REQUEST_SETTLE`] until the recorder stops
///   reading. A late connection loses nothing: it reads from the
///   cursor (from the start on the first), so a request's records arrive at
///   the request's end rather than live.
///
/// Each connection asks for usage events only (`kinds=llm_usage`) after the
/// last event id the feed received (`from=`, RA-M3), so a hub that keeps the
/// cursor replays nothing on a reconnect. A hub that predates either ignores
/// it and replays the session: a record already received under the same
/// event id and request id is then dropped here. The pair, not the id alone:
/// an SSE client gives an event sent without an id the previous event's
/// (https://html.spec.whatwg.org/multipage/server-sent-events.html#processField,
/// "last event ID buffer"), and the hub's remote-proxy usage frames carry
/// none, so the id alone would drop new records sent after an identified one.
///
/// Records without an id (the hub's remote-proxy usage stream sends none,
/// and replays them; HHP-M4's caveat) are passed on every time, and the
/// recorder's ledger de-duplicates them (LRC-AREQ1, "One feed in the
/// recorder"). A record counts as progress, and resets the backoff, only
/// when its request id is new to this feed: a hub that serves a replay and
/// drops the stream is retried with a growing wait. The request ids and
/// event keys received are kept for the feed's life, one per request the
/// session made.
async fn feed_records<S, F, R>(
    client: RestClient,
    session_id: String,
    tx: tokio::sync::mpsc::Sender<SessionLlmUsageEvent>,
    requests: Option<LocalRequests>,
    sleep: S,
    mut rng: R,
) where
    S: Fn(Duration) -> F,
    F: std::future::Future<Output = ()>,
    R: rand::Rng,
{
    let mut pacer = StreamPacer::new();
    // The refusals' own backoff (no request signal): from a second up to
    // the idle period. A failing hub keeps the pacer's.
    let mut refused = Backoff::new(BACKOFF_BASE, REFUSED_IDLE_PERIOD);
    let mut failures = FailureLog::default();
    let mut received = std::collections::HashSet::<Vec<u8>>::new();
    let mut identified = std::collections::HashSet::<(String, Vec<u8>)>::new();
    let mut cursor: Option<String> = None;
    let connected = match &requests {
        // The hub refuses the session until its first record: wait for the
        // session's first request.
        Some(requests) => {
            tracing::debug!("waiting for the session's first request to read the hub usage stream");
            wait_for_request(requests, None, &sleep, &tx, &mut rng).await
        }
        None => {
            let first = pacer.first_wait(&mut rng);
            tracing::debug!(connect_in = ?first, "connecting to the hub usage stream");
            tokio::select! {
                () = sleep(first) => true,
                () = tx.closed() => false,
            }
        }
    };
    if !connected {
        return;
    }
    while !tx.is_closed() {
        let mut progressed = false;
        let (accepted, refusal, failure) = match client
            .stream_session_events_resuming(&session_id, cursor.as_deref(), &[USAGE_KIND])
            .await
        {
            Ok(mut events) => {
                let failure = loop {
                    let next = events.next().await;
                    if let Some(Ok(ah_rest_client::sse::IdentifiedSessionEvent {
                        id: Some(id),
                        ..
                    })) = &next
                    {
                        cursor = Some(id.clone());
                    }
                    match next.map(|item| item.map(|event| (event.id, event.event))) {
                        Some(Ok((id, SessionEvent::LlmUsage(record))))
                            if from_remote_proxy(&record) =>
                        {
                            // A gap marker with an id is the session timeline's:
                            // one this device's recorder wrote and its daemon
                            // uploaded, coming back. Only the hub's own markers
                            // (its usage frames carry no id) are news; passing
                            // the echo on wrote it again, which uploaded it
                            // again, for as long as the session ran
                            // (issues/2026-12-16-live-usage-gap-floods-the-cli-log.org).
                            if id.is_some() && is_gap_marker(&record) {
                                continue;
                            }
                            // Already received under this id: an older
                            // hub's replay of it.
                            let replayed = match id {
                                Some(id) if !record.request_id.is_empty() => {
                                    !identified.insert((id, record.request_id.clone()))
                                }
                                _ => false,
                            };
                            if replayed {
                                continue;
                            }
                            // A record without a request id cannot be told
                            // from a replay, so it is not counted as progress.
                            if !record.request_id.is_empty()
                                && received.insert(record.request_id.clone())
                            {
                                pacer.progressed();
                                refused.succeeded();
                                failures.progressed();
                                progressed = true;
                            }
                            if tx.send(record).await.is_err() {
                                return;
                            }
                        }
                        Some(Ok(_)) => {}
                        // The stream refused, failed or ended (the eventsource
                        // client reports a closed stream as an error).
                        Some(Err(error)) => break Some(error),
                        None => break None,
                    }
                };
                (events.connected(), events.refusal(), failure)
            }
            Err(error) => (false, None, Some(error)),
        };
        if !accepted
            && matches!(
                refusal_class(refusal.as_ref(), failure.as_ref()),
                HubFailure::Refused
            )
        {
            let retry_after = refusal.and_then(|r| r.retry_after).map(bounded_retry_after);
            let woke = match &requests {
                Some(requests) => {
                    if let Some(error) = &failure {
                        failures.failed(error, HubFailure::Refused, REFUSED_IDLE_PERIOD);
                    }
                    wait_for_request(requests, retry_after, &sleep, &tx, &mut rng).await
                }
                None => {
                    let drawn = refused.failed(Duration::MAX, retry_after, &mut rng);
                    // At the ceiling the wait is the idle period's draw, so
                    // an idle session settles at under two asks an hour.
                    let wait = if refused.step() == Some(REFUSED_IDLE_PERIOD) {
                        jittered_period(REFUSED_IDLE_PERIOD, &mut rng)
                            .max(retry_after.unwrap_or_default())
                    } else {
                        drawn
                    };
                    if let Some(error) = &failure {
                        failures.failed(error, HubFailure::Refused, wait);
                    }
                    tokio::select! {
                        () = sleep(wait) => true,
                        () = tx.closed() => false,
                    }
                }
            };
            if !woke {
                return;
            }
            continue;
        }
        let wait = if accepted {
            let wait = pacer.ended(&mut rng);
            // A stream that delivered new records and ended is a restart or
            // a disconnect, logged once at info; one that keeps ending
            // without news is logged at debug.
            if progressed {
                tracing::info!(retry_in = ?wait, "the hub usage stream ended; reconnecting");
            } else {
                tracing::debug!(retry_in = ?wait, "the hub usage stream ended again");
            }
            wait
        } else {
            let class = refusal_class(refusal.as_ref(), failure.as_ref());
            let wait = pacer.failed(class, refusal.and_then(|r| r.retry_after), &mut rng);
            match &failure {
                Some(error) => failures.failed(error, class, wait),
                None => tracing::debug!(retry_in = ?wait, "the hub usage stream ended"),
            }
            wait
        };
        tokio::select! {
            () = sleep(wait) => {}
            () = tx.closed() => return,
        }
    }
}

/// The class of a connection the hub did not accept: its refusal's status,
/// else its error's; an end with neither is the hub failing.
fn refusal_class(
    refusal: Option<&ah_rest_client::sse::StreamRefusal>,
    failure: Option<&ah_rest_client::RestClientError>,
) -> HubFailure {
    match (refusal, failure) {
        (Some(refusal), _) => HubFailure::of_status(refusal.status),
        (None, Some(error)) => HubFailure::of_error(error),
        (None, None) => HubFailure::Failing,
    }
}

/// Wait for the session's next request (`requests`), then
/// [`AFTER_REQUEST_SETTLE`] and a draw over [`FIRST_CONNECT_SPREAD`] (and at
/// least `retry_after`), or for [`REFUSED_IDLE_PERIOD`]'s draw if no request
/// comes. `false` when the recorder stopped reading meanwhile.
///
/// A request wins over the idle period when both are ready, so a request
/// seen while the feed was connected is not lost to the timer.
///
/// Once the recorder is ending ([`LocalRequests::ending`]: the agent exited
/// and it reads the last records), the first ask is made at once and, after
/// a refusal, each next one [`AFTER_REQUEST_SETTLE`] later, until the
/// recorder stops reading; a settle under way is cut short by the ending.
async fn wait_for_request<S, F>(
    requests: &LocalRequests,
    retry_after: Option<Duration>,
    sleep: &S,
    tx: &tokio::sync::mpsc::Sender<SessionLlmUsageEvent>,
    rng: &mut impl rand::Rng,
) -> bool
where
    S: Fn(Duration) -> F,
    F: std::future::Future<Output = ()>,
{
    if requests.is_ending() {
        // The ending's own signal (kept by `next`) is the ask at once; after
        // that, a refusal waits the settle, never the idle period.
        tracing::debug!("the recorder is reading the session's last usage records; asking the hub");
        tokio::select! {
            biased;
            () = requests.next() => {}
            () = sleep(AFTER_REQUEST_SETTLE.max(retry_after.unwrap_or_default())) => {}
            () = tx.closed() => return false,
        }
        return true;
    }
    let idle = jittered_period(REFUSED_IDLE_PERIOD, rng);
    tracing::debug!(at_most = ?idle, "the hub does not serve the session's usage yet; waiting for a request");
    let requested = tokio::select! {
        biased;
        () = requests.next() => true,
        () = sleep(idle) => false,
        () = tx.closed() => return false,
    };
    if requested && !requests.is_ending() {
        let settle = (AFTER_REQUEST_SETTLE + full_jitter(FIRST_CONNECT_SPREAD, rng))
            .max(retry_after.unwrap_or_default());
        tracing::debug!(connect_in = ?settle, "the session made a request; reading the hub usage stream");
        tokio::select! {
            biased;
            () = requests.ended() => {}
            () = sleep(settle) => {}
            () = tx.closed() => return false,
        }
    }
    true
}

/// [`ah_tui::view_model::context_endpoint::ContextBreakdownSource`] over the
/// hub's `GET /api/v1/sessions/{id}/context-breakdown` (LRC-AREQ4): the hub
/// authorizes the viewer as the session's launcher, forwards the ask to the
/// remote proxy that holds the request, and relays its answer. The device
/// never holds the request text: it gets counts, labels, paths and ranges.
pub struct HubContextSource {
    client: RestClient,
    session_id: String,
}

impl ah_tui::view_model::context_endpoint::ContextBreakdownSource for HubContextSource {
    fn fetch(
        &self,
        ask: ah_tui::view_model::context_endpoint::ContextAsk,
    ) -> futures_util::future::BoxFuture<
        'static,
        Result<
            ah_rest_api_contract::ContextBreakdown,
            ah_tui::view_model::context_endpoint::ContextEndpointError,
        >,
    > {
        let (client, session_id) = (self.client.clone(), self.session_id.clone());
        Box::pin(async move {
            client
                .get_context_breakdown(&session_id, ask.request_id.as_deref(), ask.refresh)
                .await
                .map_err(|error| {
                    let problem = error.problem.as_ref();
                    ah_tui::view_model::context_endpoint::ContextEndpointError::from_refusal(
                        error.status,
                        problem.map(|p| p.code),
                        problem.and_then(|p| p.reason),
                        problem.and_then(|p| p.latest_request_id.clone()),
                        error.retry_after_secs,
                    )
                })
        })
    }
}

impl ah_tui::live_usage_feed::RemoteUsageSource for HubUsageSource {
    fn context_source(
        &self,
        session_id: String,
    ) -> Option<std::sync::Arc<dyn ah_tui::view_model::context_endpoint::ContextBreakdownSource>>
    {
        Some(std::sync::Arc::new(HubContextSource {
            client: self.client.clone(),
            session_id,
        }))
    }

    /// The hub's `GET /api/v1/account-limits` (each account's fleet runway,
    /// AL-AREQ13) and `GET /api/v1/account-picker?sessionId=…` (the
    /// alternates), read with the credential this feed reads with
    /// (SVSB-AREQ7).
    fn account_source(
        &self,
        session_id: String,
    ) -> Option<std::sync::Arc<dyn ah_tui::view_model::account_popup::AccountSource>> {
        let hub = ah_tui::view_model::account_popup::RestAccountSource::new(
            self.client.clone(),
            session_id,
        );
        match &self.daemon_relay {
            None => Some(hub),
            Some(relay_hub) => Some(super::daemon_account_source::DaemonAccountSource::spawn(
                relay_hub.clone(),
                super::daemon_account_source::connect_running_daemon,
                Box::new(super::daemon_account_source::DefaultFeedPacing::default()),
                hub,
            )),
        }
    }

    fn records(&self, session_id: String) -> BoxStream<'static, SessionLlmUsageEvent> {
        self.spawn_feed(session_id, None)
    }

    fn records_on_requests(
        &self,
        session_id: String,
        requests: LocalRequests,
    ) -> BoxStream<'static, SessionLlmUsageEvent> {
        self.spawn_feed(session_id, Some(requests))
    }
}

impl HubUsageSource {
    /// Run [`feed_records`] for `session_id` in a task of its own; its
    /// records, as a stream.
    fn spawn_feed(
        &self,
        session_id: String,
        requests: Option<LocalRequests>,
    ) -> BoxStream<'static, SessionLlmUsageEvent> {
        let client = self.client.clone();
        let (tx, rx) = tokio::sync::mpsc::channel::<SessionLlmUsageEvent>(1024);
        tokio::spawn(feed_records(
            client,
            session_id,
            tx,
            requests,
            tokio::time::sleep,
            <rand::rngs::StdRng as rand::SeedableRng>::from_entropy(),
        ));
        futures_util::stream::unfold(
            rx,
            |mut rx: tokio::sync::mpsc::Receiver<SessionLlmUsageEvent>| async move {
                rx.recv().await.map(|record| (record, rx))
            },
        )
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    //! The feed's reconnect loop against a real local HTTP server (axum)
    //! that refuses, or serves, the session's event stream, read through the
    //! real `RestClient` and eventsource client. The stand-ins are the sleep
    //! and the random source: the loop takes both as parameters. These tests
    //! record each wait it asks for and return at once, so a 30-minute window
    //! of retries runs in moments and the waits are measured exactly, without
    //! pausing tokio's clock under real network I/O. The source is seeded, so
    //! every run draws the same waits.

    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use ah_rest_client::AuthConfig;
    use axum::Router;
    use axum::http::StatusCode;
    use axum::http::header::CONTENT_TYPE;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use futures_util::future::BoxFuture;

    /// A local hub whose session-event stream answers its `n`th request
    /// (from 1) with `script(n)`; the number of requests it answered.
    async fn hub(script: fn(usize) -> Response) -> (RestClient, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new().route(
            "/api/v1/sessions/:id/events",
            get(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                async move { script(n) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        let client =
            RestClient::from_url(&format!("http://{addr}"), AuthConfig::default()).expect("client");
        (client, hits)
    }

    /// A served stream carrying one remote-proxy record with request id
    /// `request_id`, which then ends.
    fn served_record(request_id: &str) -> Response {
        let record = SessionEvent::LlmUsage(SessionLlmUsageEvent {
            request_id: request_id.as_bytes().to_vec(),
            source: b"remote-proxy".to_vec(),
            ..Default::default()
        });
        let frame = format!(
            "event: session\ndata: {}\n\n",
            serde_json::to_string(&record).expect("encode")
        );
        ([(CONTENT_TYPE, "text/event-stream")], frame).into_response()
    }

    /// A served stream carrying the hub's own gap marker (a proxy-bus frame,
    /// no id), then the same marker three times as events of the session's
    /// timeline (ids `1`..`3`): the markers this device's recorder wrote and
    /// its daemon uploaded, coming back
    /// (`issues/2026-12-16-live-usage-gap-floods-the-cli-log.org`); then ends.
    fn served_echoed_gaps() -> Response {
        let gap = serde_json::to_string(&SessionEvent::LlmUsage(SessionLlmUsageEvent {
            source: b"gap".to_vec(),
            ..Default::default()
        }))
        .expect("encode");
        let mut body = format!("event: session\ndata: {gap}\n\n");
        for id in 1..=3 {
            body.push_str(&format!("id: {id}\nevent: session\ndata: {gap}\n\n"));
        }
        ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
    }

    /// Only the hub's own gap marker is passed on: a marker the session's
    /// timeline carries is this device's, echoed, and passing it on wrote it
    /// to the recording and the daemon again, which uploaded it again, for
    /// as long as the session ran.
    #[tokio::test]
    async fn a_gap_marker_the_timeline_echoes_is_not_passed_on() {
        let (client, _) = hub(|n| match n {
            1 => served_echoed_gaps(),
            _ => StatusCode::NOT_FOUND.into_response(),
        })
        .await;
        // The waits: before the first connection, then after its stream ended.
        let (_, records) = run_feed(client, |waits| waits.len() >= 2).await;
        let gaps = records.iter().filter(|record| record.source == b"gap").count();
        assert_eq!(gaps, 1, "the hub's marker once, no echo: {records:?}");
    }

    /// Runs [`feed_records`] against `client` until `stop` says, of the
    /// waits it asked for so far, that the test has seen enough. Returns
    /// those waits and the records the feed passed on. The first wait is the
    /// one before the first connection; each later one follows an attempt.
    async fn run_feed(
        client: RestClient,
        stop: fn(&[Duration]) -> bool,
    ) -> (Vec<Duration>, Vec<SessionLlmUsageEvent>) {
        run_feed_with(client, None, stop, |_| {}).await
    }

    /// [`run_feed`] with the recorder's request signal `requests`, and
    /// `elapsed` called with the waits so far each time one elapses (so a
    /// test can signal a request at a simulated time). A wait is recorded
    /// only when it elapses: a wait for the idle period that a request cut
    /// short is not, so the recorded waits add up to the simulated time.
    async fn run_feed_with(
        client: RestClient,
        requests: Option<LocalRequests>,
        stop: fn(&[Duration]) -> bool,
        elapsed: impl Fn(&[Duration]) + Send + Sync + 'static,
    ) -> (Vec<Duration>, Vec<SessionLlmUsageEvent>) {
        let waits = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let done = Arc::new(tokio::sync::Notify::new());
        let elapsed = Arc::new(elapsed);
        let sleep = {
            let (waits, done) = (waits.clone(), done.clone());
            move |wait: Duration| -> BoxFuture<'static, ()> {
                let (waits, done, elapsed) = (waits.clone(), done.clone(), elapsed.clone());
                Box::pin(async move {
                    let stopped = {
                        let mut waits = waits.lock().expect("waits");
                        waits.push(wait);
                        elapsed(&waits);
                        stop(&waits)
                    };
                    if stopped {
                        done.notify_one();
                        std::future::pending::<()>().await;
                    }
                })
            }
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
        let rng = <rand::rngs::StdRng as rand::SeedableRng>::seed_from_u64(0x0feed);
        let feed = tokio::spawn(feed_records(
            client,
            "s-1".to_string(),
            tx,
            requests,
            sleep,
            rng,
        ));
        tokio::time::timeout(Duration::from_secs(120), done.notified())
            .await
            .expect("the feed reached the test's stop within the timeout");
        feed.abort();
        let mut records = Vec::new();
        while let Ok(record) = rx.try_recv() {
            records.push(record);
        }
        let waits = waits.lock().expect("waits").clone();
        (waits, records)
    }

    use ah_rest_client::herd::{BACKOFF_CAP, RECONNECT_SPREAD};

    /// Asserts `wait` is at most `ceiling`, a full-jitter draw's bound.
    fn assert_within(wait: Duration, ceiling: Duration, what: &str) {
        assert!(wait <= ceiling, "{what}: waited {wait:?}, over {ceiling:?}");
    }

    /// The simulated times at which the feed asked the hub: attempt `k`
    /// follows wait `k` (the first wait precedes the first attempt), and the
    /// last wait recorded is the one the test stopped in.
    fn attempt_times(waits: &[Duration]) -> Vec<Duration> {
        let mut at = Duration::ZERO;
        let mut times = Vec::new();
        for wait in &waits[..waits.len().saturating_sub(1)] {
            at += *wait;
            times.push(at);
        }
        times
    }

    /// The most attempts in any one-hour window starting at an attempt.
    fn most_in_an_hour(times: &[Duration]) -> usize {
        let hour = Duration::from_secs(3600);
        times
            .iter()
            .map(|start| times.iter().filter(|t| **t >= *start && **t < *start + hour).count())
            .max()
            .unwrap_or(0)
    }

    const HOUR: Duration = Duration::from_secs(3600);
    const IDLE_LOW: Duration = Duration::from_secs(32 * 60);
    const IDLE_HIGH: Duration = Duration::from_secs(48 * 60);

    fn ten_hours(waits: &[Duration]) -> bool {
        waits.iter().sum::<Duration>() >= 10 * HOUR
    }

    /// LRC-AREQ1 (the usage feed's reconnects): against a hub that refuses
    /// the stream (`404`, a session it does not serve; `403`, one it will
    /// not serve this caller) and with no request signal, the feed backs
    /// off from a second to the idle period: after the first hour it asks
    /// at most twice an hour, each ask a real request the hub answered, and
    /// it never gives up.
    #[tokio::test]
    async fn without_a_request_signal_a_refused_session_settles_under_two_asks_an_hour() {
        fn not_found(_: usize) -> Response {
            StatusCode::NOT_FOUND.into_response()
        }
        fn forbidden(_: usize) -> Response {
            StatusCode::FORBIDDEN.into_response()
        }
        for (status, script) in [(404, not_found as fn(usize) -> Response), (403, forbidden)] {
            let (client, hits) = hub(script).await;
            let (waits, records) = run_feed(client, ten_hours).await;
            let attempts = hits.load(Ordering::SeqCst);
            assert_within(waits[0], FIRST_CONNECT_SPREAD, "the first connection");
            // Each later wait follows one attempt, so the hub answered each.
            assert_eq!(
                attempts,
                waits.len() - 1,
                "{status}: every attempt reached the hub"
            );
            assert!(
                records.is_empty(),
                "{status}: a refusing hub yields no record"
            );
            let times = attempt_times(&waits);
            let first_hour = times.iter().filter(|t| **t < HOUR).count();
            assert!(
                first_hour <= 20,
                "{status}: {first_hour} attempts in the first hour"
            );
            let later: Vec<Duration> = times.iter().copied().filter(|t| *t >= HOUR).collect();
            assert!(
                most_in_an_hour(&later) <= 2,
                "{status}: more than two attempts in an hour after the first: {waits:?}"
            );
            // Vacuity guard: it kept asking through the ten hours.
            assert!(
                later.len() >= 9,
                "{status}: only {} attempts after the first hour",
                later.len()
            );
            let longest = waits.iter().max().copied().unwrap_or_default();
            assert!(
                (IDLE_LOW..=IDLE_HIGH).contains(&longest),
                "{status}: the longest wait {longest:?} is not the idle period's draw"
            );
        }
    }

    /// LRC-AREQ1 (B, OBS-M16's hub volume review): with the recorder's
    /// request signal, a session the hub refuses is asked at most twice in
    /// any simulated idle hour (its first connection waits for a request
    /// too), and exactly once more, a few seconds after a request is
    /// signalled.
    #[tokio::test]
    async fn a_refused_session_is_asked_again_on_a_request_not_on_a_timer() {
        fn not_found(_: usize) -> Response {
            StatusCode::NOT_FOUND.into_response()
        }
        let (client, hits) = hub(not_found).await;
        let requests = LocalRequests::new();
        let signal = requests.clone();
        let signalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (waits, records) = run_feed_with(client, Some(requests), ten_hours, move |waits| {
            // One request, five simulated hours in.
            if waits.iter().sum::<Duration>() >= 5 * HOUR && !signalled.swap(true, Ordering::SeqCst)
            {
                signal.seen();
            }
        })
        .await;
        assert!(records.is_empty());
        assert_eq!(
            hits.load(Ordering::SeqCst),
            waits.len() - 1,
            "every attempt reached the hub"
        );
        let settle_high = AFTER_REQUEST_SETTLE + FIRST_CONNECT_SPREAD;
        let settles: Vec<usize> = (0..waits.len()).filter(|n| waits[*n] <= settle_high).collect();
        assert_eq!(
            settles.len(),
            1,
            "one ask follows the one request: {waits:?}"
        );
        assert!(
            waits[settles[0]] >= AFTER_REQUEST_SETTLE,
            "the ask lets the proxy's post land first"
        );
        for (n, wait) in waits.iter().enumerate().filter(|(n, _)| *n != settles[0]) {
            assert!(
                (IDLE_LOW..=IDLE_HIGH).contains(wait),
                "wait {n} ({wait:?}) is not the idle period's: {waits:?}"
            );
        }
        // The first connection waited for a request (none came): no ask in
        // its first half hour.
        assert!(
            waits[0] >= IDLE_LOW,
            "the first connection did not wait: {:?}",
            waits[0]
        );
        let times = attempt_times(&waits);
        let settle_at = times[settles[0] - 1];
        for start in &times {
            let window: Vec<&Duration> =
                times.iter().filter(|t| **t >= *start && **t < *start + HOUR).collect();
            let allowed = if window.iter().any(|t| **t == settle_at) {
                3
            } else {
                2
            };
            assert!(
                window.len() <= allowed,
                "{} asks in the hour from {start:?}",
                window.len()
            );
        }
        assert!(
            times.len() >= 12,
            "it kept asking through the ten hours: {times:?}"
        );
    }

    /// LRC-AREQ1 (B), "nothing is dropped": the hub refuses the session
    /// until the proxy's post of its first request lands, then serves a
    /// record made before the request that woke the feed, and one after.
    /// The late connection reads from the start, so both arrive.
    #[tokio::test]
    async fn a_late_connection_delivers_the_records_made_before_it() {
        fn script(n: usize, query: &str) -> Response {
            match (n, query) {
                (1 | 2, _) => StatusCode::NOT_FOUND.into_response(),
                // From the start only: a cursor here would skip req-1.
                (_, "kinds=llm_usage") => stream(vec![
                    frame(Some("5"), Some("req-1")),
                    frame(Some("6"), Some("req-2")),
                ]),
                _ => stream(vec![]),
            }
        }
        let (client, queries) = hub_reading_queries(script).await;
        let requests = LocalRequests::new();
        // The session's first request, seen before the feed starts.
        requests.seen();
        let signal = requests.clone();
        let signalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (waits, records) = run_feed_with(
            client,
            Some(requests),
            |waits| waits.len() >= 5,
            move |waits| {
                // A second request, during the idle wait after the second 404.
                if waits.len() == 3 && !signalled.swap(true, Ordering::SeqCst) {
                    signal.seen();
                }
            },
        )
        .await;
        let queries = queries.lock().expect("queries").clone();
        assert_eq!(&queries[..3], ["kinds=llm_usage"; 3], "{queries:?}");
        assert_eq!(
            request_ids(&records),
            vec!["req-1", "req-2"],
            "nothing was dropped: {waits:?}"
        );
    }

    /// LRC-AREQ1 (B): a session the hub served, then stops serving (24 h
    /// after its last record the hub answers `404` again), drops to the
    /// same wait as an idle one.
    #[tokio::test]
    async fn a_session_that_stopped_being_served_waits_like_an_idle_one() {
        fn script(n: usize) -> Response {
            match n {
                1 => served_record("req-1"),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        let (client, hits) = hub(script).await;
        let requests = LocalRequests::new();
        requests.seen();
        let (waits, records) =
            run_feed_with(client, Some(requests), |waits| waits.len() >= 8, |_| {}).await;
        assert_eq!(request_ids(&records), vec!["req-1"]);
        assert_eq!(hits.load(Ordering::SeqCst), 7);
        // waits[0]: the settle after the request; waits[1]: the served
        // stream ended; then each 404 waits the idle period.
        assert!(
            waits[0] <= AFTER_REQUEST_SETTLE + FIRST_CONNECT_SPREAD,
            "{waits:?}"
        );
        assert_within(waits[1], RECONNECT_SPREAD, "after the served stream ended");
        for (n, wait) in waits.iter().enumerate().skip(2) {
            assert!(
                (IDLE_LOW..=IDLE_HIGH).contains(wait),
                "wait {n} after a 404 ({wait:?}) is not the idle period's: {waits:?}"
            );
        }
    }

    /// LRC-AREQ1 (B): when the recorder is ending (the agent exited and it
    /// reads the last records), a session the hub has not served yet is
    /// asked at once, not after a request that will not come, and after
    /// each refusal again a settle later, so a short session's records
    /// reach the recording before it is finalized.
    #[tokio::test]
    async fn an_ending_recorder_asks_at_once_then_a_settle_after_each_refusal() {
        fn script(n: usize) -> Response {
            match n {
                1 | 2 => StatusCode::NOT_FOUND.into_response(),
                _ => served_record("req-1"),
            }
        }
        let (client, hits) = hub(script).await;
        let requests = LocalRequests::new();
        requests.ending();
        let (waits, records) =
            run_feed_with(client, Some(requests), |waits| waits.len() >= 3, |_| {}).await;
        // The first ask had no wait before it (falsified by waiting for a
        // request: the first wait would be the idle period's).
        assert_eq!(hits.load(Ordering::SeqCst), 3, "{waits:?}");
        assert_eq!(
            &waits[..2],
            [AFTER_REQUEST_SETTLE; 2],
            "each refusal waits the settle"
        );
        assert_within(waits[2], RECONNECT_SPREAD, "after the served stream ended");
        assert_eq!(request_ids(&records), vec!["req-1"]);
    }

    /// The window of [`a_recorder_refused_with_404_backs_off_and_does_not_loop`].
    const TEN_MINUTES: Duration = Duration::from_secs(10 * 60);

    /// The most attempts the refusal backoff may make in [`TEN_MINUTES`].
    /// Its full-jitter steps double from a second toward
    /// [`REFUSED_IDLE_PERIOD`], so they average about 4 minutes in all by
    /// the ninth attempt: about a dozen attempts fit in ten minutes, fewer
    /// as the steps keep growing. A feed that loops makes one a second, 600.
    const MOST_ATTEMPTS_IN_TEN_MINUTES: usize = 20;

    /// What [`refused_for_ten_minutes`] saw by the time its clock passed
    /// [`TEN_MINUTES`].
    struct RefusedWindow {
        /// The attempts the hub answered within the window.
        attempts: usize,
        /// Every wait the feed asked for within the window.
        waits: Vec<Duration>,
        /// The records the feed passed on, read until `served` says stop.
        records: Vec<SessionLlmUsageEvent>,
    }

    /// Runs [`feed_records`] against `client` until the feed's clock passes
    /// [`TEN_MINUTES`], then calls `serve` (the hub starts serving the
    /// session) and, when `expect_record`, reads until the feed passes on a
    /// record. `elapsed_of` is how much clock each wait the feed asks for
    /// takes: the wait itself for the real feed, a fixed second for a feed
    /// that loops (the control).
    async fn refused_for_ten_minutes(
        client: RestClient,
        hits: Arc<AtomicUsize>,
        elapsed_of: fn(Duration) -> Duration,
        serve: fn(),
        expect_record: bool,
    ) -> RefusedWindow {
        #[derive(Default)]
        struct Clock {
            elapsed: Duration,
            waits: Vec<Duration>,
            attempts_at_switch: Option<usize>,
        }
        let clock = Arc::new(Mutex::new(Clock::default()));
        let switched = Arc::new(tokio::sync::Notify::new());
        let sleep = {
            let (clock, switched, hits) = (clock.clone(), switched.clone(), hits.clone());
            move |wait: Duration| -> BoxFuture<'static, ()> {
                let mut clock = clock.lock().expect("clock");
                if clock.attempts_at_switch.is_none() {
                    clock.waits.push(wait);
                    clock.elapsed += elapsed_of(wait);
                    if clock.elapsed >= TEN_MINUTES {
                        // This wait ends past the window: everything the hub
                        // answered so far was inside it.
                        clock.attempts_at_switch = Some(hits.load(Ordering::SeqCst));
                        serve();
                        switched.notify_one();
                    }
                }
                Box::pin(async {})
            }
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
        let rng = <rand::rngs::StdRng as rand::SeedableRng>::seed_from_u64(0x0feed);
        let feed = tokio::spawn(feed_records(
            client,
            "s-1".to_string(),
            tx,
            None,
            sleep,
            rng,
        ));
        tokio::time::timeout(Duration::from_secs(120), switched.notified())
            .await
            .expect("the feed's clock passed ten minutes within the timeout");
        let mut records = Vec::new();
        if expect_record {
            let record = tokio::time::timeout(Duration::from_secs(60), rx.recv())
                .await
                .expect("a record once the hub serves the session")
                .expect("the feed is running");
            records.push(record);
        }
        feed.abort();
        let clock = clock.lock().expect("clock");
        RefusedWindow {
            attempts: clock.attempts_at_switch.expect("switched"),
            waits: clock.waits.clone(),
            records,
        }
    }

    /// LRC-AREQ1 (M2f, "Recorders stop looping on 404"): against a hub that
    /// answers `404` for the session, the recorder's feed (here one with no
    /// request signal, which waits on the refusal backoff) makes at most the
    /// backoff's attempts in ten minutes, its steps growing past the minute
    /// toward [`REFUSED_IDLE_PERIOD`] (LRC-AREQ1 (B) raised the 5-minute cap
    /// to it). Once the hub serves the session, the
    /// very next attempt (one wait later) connects and the record comes
    /// through. Control: a feed that loops, retrying every second, makes an
    /// attempt a second against the same hub, far over the bound.
    #[tokio::test]
    async fn a_recorder_refused_with_404_backs_off_and_does_not_loop() {
        static SERVING: AtomicBool = AtomicBool::new(false);
        static FIRST_SERVED: AtomicUsize = AtomicUsize::new(0);
        fn until_served(n: usize) -> Response {
            if SERVING.load(Ordering::SeqCst) {
                let _ = FIRST_SERVED.compare_exchange(0, n, Ordering::SeqCst, Ordering::SeqCst);
                served_record("req-1")
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
        fn serve() {
            SERVING.store(true, Ordering::SeqCst);
        }
        let (client, hits) = hub(until_served).await;
        let window = refused_for_ten_minutes(client, hits, |wait| wait, serve, true).await;

        assert!(
            window.attempts <= MOST_ATTEMPTS_IN_TEN_MINUTES,
            "{} attempts in ten minutes: {:?}",
            window.attempts,
            window.waits
        );
        // Vacuity guard: the feed kept retrying through the window, and each
        // wait after the first followed an attempt the hub answered.
        assert!(
            window.attempts >= 5,
            "only {} attempts in ten minutes",
            window.attempts
        );
        assert_eq!(window.attempts, window.waits.len() - 1);
        let longest = window.waits.iter().max().copied().unwrap_or_default();
        assert!(
            longest <= REFUSED_IDLE_PERIOD,
            "waited {longest:?}, over the refusal ceiling"
        );
        assert!(
            longest > BACKOFF_CAP,
            "the steps never grew past the minute: {:?}",
            window.waits
        );
        // The hub served the session from the attempt right after the wait
        // that ended the window: one wait, no more.
        assert_eq!(
            FIRST_SERVED.load(Ordering::SeqCst),
            window.attempts + 1,
            "the first attempt after the hub served the session connected"
        );
        assert_eq!(window.records.len(), 1);
        assert_eq!(window.records[0].request_id, b"req-1");

        // Control: the same refusals with a feed that loops every second.
        fn not_found(_: usize) -> Response {
            StatusCode::NOT_FOUND.into_response()
        }
        let (client, hits) = hub(not_found).await;
        let looping =
            refused_for_ten_minutes(client, hits, |_| Duration::from_secs(1), || {}, false).await;
        assert!(
            looping.attempts >= 590,
            "a feed that loops makes an attempt a second: {} in ten minutes",
            looping.attempts
        );
        assert!(looping.attempts > MOST_ATTEMPTS_IN_TEN_MINUTES);
    }

    /// LRC-AREQ1: the backoff resets only on real progress, a record the
    /// feed had not seen. Refusals after a new record start from the first
    /// step again; a stream that keeps ending with only the replay of a
    /// record already passed on backs off past the reconnect spread.
    #[tokio::test]
    async fn the_backoff_resets_only_when_a_new_record_arrives() {
        fn script(n: usize) -> Response {
            match n {
                1..=4 => StatusCode::NOT_FOUND.into_response(),
                // The record, then refusals again.
                5 => served_record("req-1"),
                6..=8 => StatusCode::NOT_FOUND.into_response(),
                // The same record replayed on every later connection.
                _ => served_record("req-1"),
            }
        }
        let (client, hits) = hub(script).await;
        let (waits, records) = run_feed(client, |waits| waits.len() >= 30).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            29,
            "29 attempts reached the hub"
        );
        // Vacuity guard: the served connections were read, and the record
        // passed on (the replays too: the recorder's ledger de-duplicates).
        assert!(!records.is_empty(), "the served record was passed on");
        assert!(records.iter().all(|record| record.request_id == b"req-1"));
        let secs = Duration::from_secs;
        // waits[n] follows attempt n.
        for (n, ceiling) in [(1, 1), (2, 2), (3, 4), (4, 8)] {
            assert_within(waits[n], secs(ceiling), &format!("refusal {n}"));
        }
        assert_within(waits[5], RECONNECT_SPREAD, "after the new record ended");
        // The record reset the backoff: the refusals after it start over
        // (the end of its stream took the first step).
        for (n, ceiling) in [(6, 2), (7, 4), (8, 8)] {
            assert_within(
                waits[n],
                secs(ceiling),
                &format!("refusal {n} after the record"),
            );
        }
        // Replays only: the waits keep growing, past the spread, up to the
        // minute.
        let replays = &waits[9..];
        assert!(
            replays.iter().all(|wait| *wait <= BACKOFF_CAP),
            "{replays:?}"
        );
        assert!(
            replays.iter().any(|wait| *wait > RECONNECT_SPREAD),
            "a stream of replays never backed off past the spread: {replays:?}"
        );
    }

    /// RA-M11: a hub restart ends every wrapper's stream. A stream that
    /// delivered new records and ended reconnects after a wait drawn over
    /// 0-30 s, not at once, so a host's wrappers come back spread out.
    #[tokio::test]
    async fn a_restarted_hub_is_reconnected_with_a_spread_wait() {
        fn script(n: usize) -> Response {
            // Every connection serves a new record and ends, as a hub that
            // restarts after each one.
            served_record(&format!("req-{n}"))
        }
        let (client, hits) = hub(script).await;
        let (waits, records) = run_feed(client, |waits| waits.len() >= 41).await;
        assert_eq!(hits.load(Ordering::SeqCst), 40);
        assert_eq!(records.len(), 40, "each connection's record was passed on");
        let after: &[Duration] = &waits[1..];
        assert!(
            after.iter().all(|wait| *wait <= RECONNECT_SPREAD),
            "{after:?}"
        );
        // Spread over the 30 s, where the old rule waited 125-250 ms.
        assert!(
            after.iter().any(|wait| *wait < Duration::from_secs(10)),
            "{after:?}"
        );
        assert!(
            after.iter().any(|wait| *wait > Duration::from_secs(20)),
            "{after:?}"
        );
        let slow = after.iter().filter(|wait| **wait > Duration::from_secs(1)).count();
        assert!(
            slow >= 30,
            "only {slow} of 40 waited over a second: {after:?}"
        );
    }

    /// RA-M11: a hub failing the stream (`503`) is backed off from a second
    /// to at most a minute, and a `Retry-After` is honoured.
    #[tokio::test]
    async fn a_failing_hub_is_backed_off_and_its_retry_after_honoured() {
        fn unavailable(_: usize) -> Response {
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
        fn retry_later(_: usize) -> Response {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(axum::http::header::RETRY_AFTER, "20")],
            )
                .into_response()
        }
        let (client, _) = hub(unavailable).await;
        let (waits, _) = run_feed(client, |waits| waits.len() >= 12).await;
        let secs = Duration::from_secs;
        for (n, ceiling) in [(1, 1), (2, 2), (3, 4), (4, 8), (5, 16), (6, 32)] {
            assert_within(waits[n], secs(ceiling), &format!("failure {n}"));
        }
        assert!(
            waits[7..].iter().all(|wait| *wait <= BACKOFF_CAP),
            "{waits:?}"
        );

        let (client, _) = hub(retry_later).await;
        let (waits, _) = run_feed(client, |waits| waits.len() >= 6).await;
        assert!(
            waits[1..].iter().all(|wait| *wait >= secs(20)),
            "a wait came sooner than Retry-After: {waits:?}"
        );
    }

    /// A tracing writer that keeps what the feed logs, for
    /// [`the_first_refusal_is_logged_at_info_with_its_status`].
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// LRC-AREQ1: a refusal is visible in the default log. The first one is
    /// logged at info with the HTTP status the hub answered; the same refusal
    /// again is logged at debug; a different one is at info again.
    #[tokio::test]
    async fn the_first_refusal_is_logged_at_info_with_its_status() {
        fn script(n: usize) -> Response {
            match n {
                1..=3 => StatusCode::NOT_FOUND.into_response(),
                _ => StatusCode::FORBIDDEN.into_response(),
            }
        }
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        // The test runtime is single-threaded, so the feed's task logs
        // through this thread's default subscriber.
        let _guard = tracing::subscriber::set_default(subscriber);
        let (client, hits) = hub(script).await;
        let _ = run_feed(client, |waits| waits.len() >= 6).await;
        assert_eq!(hits.load(Ordering::SeqCst), 5);

        let log = String::from_utf8(captured.0.lock().expect("log").clone()).expect("utf-8");
        let feed_lines: Vec<&str> =
            log.lines().filter(|line| line.contains("usage_feed")).collect();
        let at = |level: &str| -> Vec<&str> {
            feed_lines.iter().copied().filter(|line| line.contains(level)).collect()
        };
        let info = at(" INFO ");
        let debug: Vec<&str> =
            at(" DEBUG ").into_iter().filter(|line| line.contains("failed again")).collect();
        assert_eq!(info.len(), 2, "one info line per distinct refusal:\n{log}");
        assert!(
            info[0].contains("404"),
            "the first refusal's status: {}",
            info[0]
        );
        assert!(
            info[1].contains("403"),
            "the changed refusal's status: {}",
            info[1]
        );
        assert!(
            info.iter().all(|line| line.contains("retry_in")),
            "each says when the feed retries:\n{log}"
        );
        assert_eq!(debug.len(), 3, "the repeated refusals, at debug:\n{log}");
    }

    /// A local hub whose session-event stream answers its `n`th request
    /// (from 1) with `script(n, query)`, `query` the request's
    /// `from`/`kinds` (`from=<id>`, `kinds=<kinds>`, `&`-joined, in that
    /// order; empty without them); each request's query, in order.
    async fn hub_reading_queries(
        script: fn(usize, &str) -> Response,
    ) -> (RestClient, Arc<Mutex<Vec<String>>>) {
        let queries = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = queries.clone();
        let app = Router::new().route(
            "/api/v1/sessions/:id/events",
            get(
                move |axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let query = [("from", q.get("from")), ("kinds", q.get("kinds"))]
                        .into_iter()
                        .filter_map(|(k, v)| v.map(|v| format!("{k}={v}")))
                        .collect::<Vec<_>>()
                        .join("&");
                    let n = {
                        let mut seen = seen.lock().expect("queries");
                        seen.push(query.clone());
                        seen.len()
                    };
                    async move { script(n, &query) }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        let client =
            RestClient::from_url(&format!("http://{addr}"), AuthConfig::default()).expect("client");
        (client, queries)
    }

    /// One `session` frame: a remote-proxy usage record with request id
    /// `request_id` (`None`: another kind of event), sent under SSE id `id`
    /// (`None`: without one).
    fn frame(id: Option<&str>, request_id: Option<&str>) -> String {
        let event = match request_id {
            Some(request_id) => SessionEvent::LlmUsage(SessionLlmUsageEvent {
                request_id: request_id.as_bytes().to_vec(),
                source: b"remote-proxy".to_vec(),
                ..Default::default()
            }),
            None => SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 0),
        };
        let id = id.map(|id| format!("id: {id}\n")).unwrap_or_default();
        format!(
            "event: session\n{id}data: {}\n\n",
            serde_json::to_string(&event).expect("encode")
        )
    }

    fn stream(frames: Vec<String>) -> Response {
        ([(CONTENT_TYPE, "text/event-stream")], frames.concat()).into_response()
    }

    fn request_ids(records: &[SessionLlmUsageEvent]) -> Vec<String> {
        records
            .iter()
            .map(|r| String::from_utf8_lossy(&r.request_id).into_owned())
            .collect()
    }

    /// RA-M3 (D3): the fallback stream asks for usage events only, after
    /// the last event id it received; a hub that keeps the cursor serves
    /// only what came after it, so the reconnect replays nothing.
    #[tokio::test]
    async fn a_usage_stream_reconnect_replays_nothing() {
        fn script(_: usize, query: &str) -> Response {
            match query {
                "kinds=llm_usage" => stream(vec![
                    frame(Some("4"), Some("req-1")),
                    frame(Some("7"), Some("req-2")),
                ]),
                "from=7&kinds=llm_usage" => stream(vec![frame(Some("9"), Some("req-3"))]),
                // Nothing after 9 yet.
                _ => stream(vec![]),
            }
        }
        let (client, queries) = hub_reading_queries(script).await;
        // The first connection's spread, then a wait after each of three.
        let (_, records) = run_feed(client, |waits| waits.len() >= 4).await;
        assert_eq!(
            *queries.lock().expect("queries"),
            vec![
                "kinds=llm_usage",
                "from=7&kinds=llm_usage",
                "from=9&kinds=llm_usage"
            ],
            "each reconnect resumes after the last id received, usage only"
        );
        assert_eq!(request_ids(&records), vec!["req-1", "req-2", "req-3"]);
    }

    /// RA-M3 (D3): a hub that predates the cursor and the filter replays the
    /// whole session, every kind, on each connection; what was received
    /// under the same event id is dropped, and a record sent without an id
    /// after an identified event (which the SSE client gives that event's
    /// id) is still passed on.
    #[tokio::test]
    async fn an_older_hubs_replay_is_dropped_on_its_event_ids() {
        fn script(n: usize, _: &str) -> Response {
            let mut frames = vec![
                frame(Some("1"), None),
                frame(Some("2"), Some("req-1")),
                frame(None, Some("req-2")),
            ];
            if n >= 2 {
                frames.push(frame(Some("3"), Some("req-3")));
            }
            stream(frames)
        }
        let (client, queries) = hub_reading_queries(script).await;
        // The first connection's spread, then a wait after each of three.
        let (_, records) = run_feed(client, |waits| waits.len() >= 4).await;
        assert_eq!(queries.lock().expect("queries").len(), 3);
        assert_eq!(
            request_ids(&records),
            vec!["req-1", "req-2", "req-3"],
            "each record once: the replays dropped on their event ids"
        );
    }
}
