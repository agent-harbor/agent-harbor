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
//! reconnected while the recorder wants it, with a backoff that reaches
//! minutes ([`Backoff`]; LRC-AREQ1, "Reconnecting to the hub's stream"): the
//! hub serves the session only once the proxy announced its capture session,
//! and a hub restart ends the stream. Only records the remote proxy produced
//! are passed on; the hub's copy of what the device itself uploaded is not.

use std::time::Duration;

use ah_llm_usage::UsageSource;
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent};
use ah_rest_client::RestClient;
use futures_util::StreamExt as _;
use futures_util::stream::BoxStream;

/// The first step of the reconnect backoff, doubled per attempt up to
/// [`MAX_BACKOFF`] ([`Backoff`]). Short, so a launch that opens its capture
/// session after the recorder started (the REST executor's `ah agent start`)
/// is connected within moments of its first requests.
const FIRST_BACKOFF: Duration = Duration::from_millis(250);
/// The longest step of the reconnect backoff. The hub refuses the stream of
/// a session it does not serve, possibly for hours (a session it never
/// serves, or one it forgot in a restart until its next request), and every
/// attempt costs the hub a request and the recorder a connection; minutes
/// between attempts keep that negligible. A record that waits is not lost:
/// the hub replays the session's records on every connection.
const MAX_BACKOFF: Duration = Duration::from_secs(5 * 60);
/// The wire type of the usage records (`?kinds=`, HHP-M4).
const USAGE_KIND: &str = "llm_usage";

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

/// The backoff between connections to the hub's stream: exponential, from
/// [`FIRST_BACKOFF`] up to [`MAX_BACKOFF`], with jitter (LRC-AREQ1,
/// "Reconnecting to the hub's stream").
struct Backoff {
    /// The current step: the next wait is drawn from its upper half.
    step: Duration,
}

impl Backoff {
    fn new() -> Self {
        Self {
            step: FIRST_BACKOFF,
        }
    }

    /// The wait before the next attempt, which doubles the step for the one
    /// after. Each wait is drawn uniformly from the upper half of the step
    /// ("equal jitter"), so recorders the hub refused together do not retry
    /// together, and the wait is never less than half the step, which bounds
    /// the attempt rate.
    fn next_wait(&mut self) -> Duration {
        let step = self.step;
        self.step = (step * 2).min(MAX_BACKOFF);
        rand::Rng::gen_range(&mut rand::thread_rng(), step / 2..=step)
    }

    /// Real progress was made: wait [`FIRST_BACKOFF`] again.
    fn reset(&mut self) {
        self.step = FIRST_BACKOFF;
    }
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
    fn failed(&mut self, error: &ah_rest_client::RestClientError, retry_in: Duration) {
        let message = error.to_string();
        if self.last.as_deref() == Some(message.as_str()) {
            tracing::debug!(error = %message, ?retry_in, "the hub usage stream failed again");
        } else {
            tracing::info!(
                error = %message,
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
/// failure or end of the stream once `sleep` has waited the [`Backoff`]'s
/// wait.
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
/// and replays them; HHP-M3) are passed on every time, and the recorder's
/// ledger de-duplicates them (LRC-AREQ1, "One feed in the recorder"). A
/// record counts as progress, and resets the backoff, only when its request
/// id is new to this feed: a hub that serves a replay and drops the stream
/// is retried with a growing wait, not at the first one. The request ids and
/// event keys received are kept for the feed's life, one per request the
/// session made.
async fn feed_records<S, F>(
    client: RestClient,
    session_id: String,
    tx: tokio::sync::mpsc::Sender<SessionLlmUsageEvent>,
    sleep: S,
) where
    S: Fn(Duration) -> F,
    F: std::future::Future<Output = ()>,
{
    let mut backoff = Backoff::new();
    let mut failures = FailureLog::default();
    let mut received = std::collections::HashSet::<Vec<u8>>::new();
    let mut identified = std::collections::HashSet::<(String, Vec<u8>)>::new();
    let mut cursor: Option<String> = None;
    while !tx.is_closed() {
        let failure = match client
            .stream_session_events_resuming(&session_id, cursor.as_deref(), &[USAGE_KIND])
            .await
        {
            Ok(mut events) => loop {
                let next = events.next().await;
                if let Some(Ok(ah_rest_client::sse::IdentifiedSessionEvent {
                    id: Some(id), ..
                })) = &next
                {
                    cursor = Some(id.clone());
                }
                match next.map(|item| item.map(|event| (event.id, event.event))) {
                    Some(Ok((id, SessionEvent::LlmUsage(record))))
                        if from_remote_proxy(&record) =>
                    {
                        // Already received under this id: an older hub's
                        // replay of it.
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
                            backoff.reset();
                            failures.progressed();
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
            },
            Err(error) => Some(error),
        };
        let wait = backoff.next_wait();
        match failure {
            Some(error) => failures.failed(&error, wait),
            None => tracing::debug!(retry_in = ?wait, "the hub usage stream ended"),
        }
        tokio::select! {
            () = sleep(wait) => {}
            () = tx.closed() => return,
        }
    }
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
        let client = self.client.clone();
        let (tx, rx) = tokio::sync::mpsc::channel::<SessionLlmUsageEvent>(1024);
        tokio::spawn(feed_records(client, session_id, tx, tokio::time::sleep));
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
    //! real `RestClient` and eventsource client. The one stand-in is the
    //! sleep: the loop takes it as a parameter, and these tests record each
    //! wait it asks for and return at once, so a 30-minute window of retries
    //! runs in moments and the waits are measured exactly, without pausing
    //! tokio's clock under real network I/O.

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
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

    /// Runs [`feed_records`] against `client` until `stop` says, of the
    /// waits it asked for so far, that the test has seen enough. Returns
    /// those waits and the records the feed passed on.
    async fn run_feed(
        client: RestClient,
        stop: fn(&[Duration]) -> bool,
    ) -> (Vec<Duration>, Vec<SessionLlmUsageEvent>) {
        let waits = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let done = Arc::new(tokio::sync::Notify::new());
        let sleep = {
            let (waits, done) = (waits.clone(), done.clone());
            move |wait: Duration| -> BoxFuture<'static, ()> {
                let mut waits = waits.lock().expect("waits");
                waits.push(wait);
                if stop(&waits) {
                    done.notify_one();
                    Box::pin(std::future::pending())
                } else {
                    Box::pin(async {})
                }
            }
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
        let feed = tokio::spawn(feed_records(client, "s-1".to_string(), tx, sleep));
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

    /// The window over which the attempt rate is measured.
    const WINDOW: Duration = Duration::from_secs(30 * 60);

    fn window_elapsed(waits: &[Duration]) -> bool {
        waits.iter().sum::<Duration>() >= WINDOW
    }

    /// Asserts `wait` is a jittered wait for a backoff of `ceiling`: within
    /// its upper half.
    fn assert_jittered(wait: Duration, ceiling: Duration, what: &str) {
        assert!(
            ceiling / 2 <= wait && wait <= ceiling,
            "{what}: waited {wait:?}, expected between {:?} and {ceiling:?}",
            ceiling / 2
        );
    }

    /// LRC-AREQ1 (the usage feed's reconnects): against a hub that refuses
    /// the stream (`404`, a session it does not serve; `403`, one it will
    /// not serve this caller), the feed keeps retrying, backing off to
    /// minutes: over 30 minutes it makes a bounded number of attempts, each
    /// one a real request the hub answered.
    #[tokio::test]
    async fn the_attempt_rate_against_a_refusing_hub_is_bounded() {
        fn not_found(_: usize) -> Response {
            StatusCode::NOT_FOUND.into_response()
        }
        fn forbidden(_: usize) -> Response {
            StatusCode::FORBIDDEN.into_response()
        }
        for (status, script) in [(404, not_found as fn(usize) -> Response), (403, forbidden)] {
            let (client, hits) = hub(script).await;
            let (waits, records) = run_feed(client, window_elapsed).await;
            let attempts = hits.load(Ordering::SeqCst);
            // Each wait follows one attempt, so the hub answered each one.
            assert_eq!(
                attempts,
                waits.len(),
                "{status}: every attempt reached the hub"
            );
            assert!(
                records.is_empty(),
                "{status}: a refusing hub yields no record"
            );
            // Vacuity guard: the feed did not give up; it kept retrying
            // through the window.
            assert!(
                attempts >= 12,
                "{status}: only {attempts} attempts in 30 minutes"
            );
            assert!(
                attempts <= 25,
                "{status}: {attempts} attempts in 30 minutes; the backoff must reach minutes"
            );
            let longest = waits.iter().max().copied().unwrap_or_default();
            assert!(
                longest <= MAX_BACKOFF,
                "{status}: waited {longest:?}, over the cap"
            );
            assert!(
                longest >= MAX_BACKOFF / 2,
                "{status}: the longest wait {longest:?} never reached the cap's range"
            );
        }
    }

    /// LRC-AREQ1: the backoff resets only on real progress, a record the
    /// feed had not seen. A connection that opens and ends without one (here
    /// the hub's replay of a record already passed on) keeps backing off.
    #[tokio::test]
    async fn the_backoff_resets_only_when_a_new_record_arrives() {
        fn script(n: usize) -> Response {
            match n {
                1..=4 => StatusCode::NOT_FOUND.into_response(),
                // The record, then the same record replayed on every later
                // connection.
                _ => served_record("req-1"),
            }
        }
        let (client, hits) = hub(script).await;
        let (waits, records) = run_feed(client, |waits| waits.len() >= 8).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            8,
            "eight attempts reached the hub"
        );
        // Vacuity guard: the served connections were read, and the record
        // passed on (the replays too: the recorder's ledger de-duplicates).
        assert!(!records.is_empty(), "the served record was passed on");
        assert!(records.iter().all(|record| record.request_id == b"req-1"));
        let ms = Duration::from_millis;
        for (i, ceiling) in [ms(250), ms(500), ms(1000), ms(2000)].into_iter().enumerate() {
            assert_jittered(waits[i], ceiling, &format!("refusal {}", i + 1));
        }
        assert_jittered(waits[4], FIRST_BACKOFF, "after the new record");
        assert_jittered(waits[5], ms(500), "after the first replay");
        assert_jittered(waits[6], ms(1000), "after the second replay");
        assert_jittered(waits[7], ms(2000), "after the third replay");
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
        let _ = run_feed(client, |waits| waits.len() >= 5).await;
        assert_eq!(hits.load(Ordering::SeqCst), 5);

        let log = String::from_utf8(captured.0.lock().expect("log").clone()).expect("utf-8");
        let feed_lines: Vec<&str> =
            log.lines().filter(|line| line.contains("usage_feed")).collect();
        let at = |level: &str| -> Vec<&str> {
            feed_lines.iter().copied().filter(|line| line.contains(level)).collect()
        };
        let (info, debug) = (at(" INFO "), at(" DEBUG "));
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
        let (_, records) = run_feed(client, |waits| waits.len() >= 3).await;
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
        let (_, records) = run_feed(client, |waits| waits.len() >= 3).await;
        assert_eq!(queries.lock().expect("queries").len(), 3);
        assert_eq!(
            request_ids(&records),
            vec!["req-1", "req-2", "req-3"],
            "each record once: the replays dropped on their event ids"
        );
    }
}
