// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! G1 f4: a prompt relayed down the reverse stream is answered within the
//! daemon's answer budget, however long its delivery takes. Past the budget
//! the answer says the delivery is still under way (`delivery_uncertain`,
//! `originQueued`), the delivery goes on, a retry of the same operation while
//! it does starts no second delivery, and a retry once it settled gets the
//! settled answer. Over its cap on relayed prompts in flight the daemon
//! refuses `429 origin_busy` and starts nothing.
//!
//! The hub is a stand-in built on the real `DaemonChannels`: the test asks
//! through `DaemonChannels::request_prompt`, the hub's own relay call, which
//! sends the request down the daemon's real reverse stream and waits for the
//! daemon's answer on the answer route. The session's local delivery is a
//! stand-in `LocalSessions` whose `prompt` stalls, as the daemon's delivery
//! path stalled on a busy machine (2026-12-05: 17 to 94 s before the
//! delivery journal held the prompt), and keeps each operation's settled
//! answer, as the journal does.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{
    DaemonDiffAnswer, DirectSessionRegistration, SessionPromptRequest, SessionStatus,
};
use ah_rest_server::daemon_channel::DaemonChannels;
use ah_rest_server::models::PromptStatusChange;
use ah_server::direct_upstream::{DirectUpstream, DirectUpstreamConfig, LocalSessions};
use ah_server::server_pool::{
    CatalogOnlyResolver, ConnectionState, ServerConnectionPool, ServerPoolConfig,
};
use axum::Router;
use axum::extract::Path as UrlPath;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};
use futures_util::StreamExt as _;

const ORG: &str = "org";
const DEVICE: &str = "device-a";
const SESSION: &str = "relayed-session";
/// The daemon's answer budget in these tests (10 s in production).
const BUDGET: Duration = Duration::from_secs(1);
/// How long a stalled delivery takes.
const STALL: Duration = Duration::from_secs(3);
/// Scheduling slack on a loaded host.
const SLACK: Duration = Duration::from_millis(1500);

/// Everything this test binary logs, from every thread.
fn captured_log() -> &'static Mutex<Vec<u8>> {
    static LOG: OnceLock<Mutex<Vec<u8>>> = OnceLock::new();
    LOG.get_or_init(|| {
        struct Sink;
        impl std::io::Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                captured_log().lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let _ = tracing_subscriber::fmt()
            .with_writer(|| Sink)
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .try_init();
        Mutex::new(Vec::new())
    })
}

fn logged(needles: &[&str]) -> bool {
    String::from_utf8_lossy(&captured_log().lock().unwrap())
        .lines()
        .any(|line| needles.iter().all(|needle| line.contains(needle)))
}

/// The session's local delivery: `prompt` stalls for [`STALL`], counts the
/// deliveries per operation, and answers each operation the way it settled
/// the first time (the delivery journal), refusing the operations in
/// `refuse`.
#[derive(Default)]
struct StalledDelivery {
    calls: AtomicUsize,
    settled: Mutex<HashMap<String, DaemonDiffAnswer>>,
    deliveries: Mutex<HashMap<String, usize>>,
    refuse: Mutex<Vec<String>>,
    /// This machine's prompt status changes, as its server's store
    /// announces them; sent by the test.
    changes: OnceLock<tokio::sync::broadcast::Sender<PromptStatusChange>>,
}

impl StalledDelivery {
    fn changes(&self) -> &tokio::sync::broadcast::Sender<PromptStatusChange> {
        self.changes.get_or_init(|| tokio::sync::broadcast::channel(16).0)
    }

    /// This machine's store saw `operation_id` get as far as `status`.
    fn changed(&self, operation_id: &str, status: ah_local_db::PromptStatus) {
        let _ = self.changes().send(PromptStatusChange {
            org_id: ORG.to_string(),
            session_id: SESSION.to_string(),
            operation_id: operation_id.to_string(),
            prompt_status: status,
        });
    }

    fn deliveries(&self, operation_id: &str) -> usize {
        self.deliveries.lock().unwrap().get(operation_id).copied().unwrap_or(0)
    }
}

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

#[async_trait::async_trait]
impl LocalSessions for StalledDelivery {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        Some(DirectSessionRegistration::bare(SessionStatus::Running))
    }
    fn prompt_status_changes(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<PromptStatusChange>> {
        Some(self.changes().subscribe())
    }
    async fn prompt(&self, session_id: &str, request: SessionPromptRequest) -> DaemonDiffAnswer {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let operation_id = request.operation_id.clone().unwrap_or_default();
        if let Some(settled) = self.settled.lock().unwrap().get(&operation_id) {
            return settled.clone();
        }
        tokio::time::sleep(STALL).await;
        let refused = self.refuse.lock().unwrap().contains(&operation_id);
        let answer = if refused {
            DaemonDiffAnswer {
                status: 200,
                body: serde_json::json!({
                    "sessionId": session_id,
                    "accepted": false,
                    "operationId": operation_id,
                    "deliveryState": "rejected",
                    "stopReason": "delivery_rejected",
                    "stopDetail": "the session ended",
                }),
            }
        } else {
            *self.deliveries.lock().unwrap().entry(operation_id.clone()).or_default() += 1;
            DaemonDiffAnswer {
                status: 200,
                body: serde_json::json!({
                    "sessionId": session_id,
                    "accepted": true,
                    "operationId": operation_id,
                    "deliveryState": "delivered",
                }),
            }
        };
        self.settled.lock().unwrap().insert(operation_id, answer.clone());
        answer
    }
    async fn diff(&self, _session_id: &str) -> DaemonDiffAnswer {
        not_found()
    }
    async fn logs(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::LogQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn files(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_metadata(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_content(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_diff(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn subscribe_pty(
        &self,
        _session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        Err("no terminal".to_string())
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
}

async fn idle_sse() -> impl IntoResponse {
    let stream = futures_util::stream::pending::<Result<Event, Infallible>>();
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
}

/// The stand-in hub: health, registrations and appends accepted, the reverse
/// stream served from the real `DaemonChannels` (its hello, then each request
/// as the real hub sends it), and the answer route handing each answer back.
async fn start_hub(channels: Arc<DaemonChannels>) -> String {
    let streams = channels.clone();
    let answers = channels;
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route(
            "/api/v1/daemon-channel",
            get(move || {
                let channels = streams.clone();
                async move {
                    let opened = channels.open(ORG, DEVICE);
                    let hello = Event::default()
                        .event(ah_rest_api_contract::DAEMON_CHANNEL_HELLO_EVENT)
                        .json_data(ah_rest_api_contract::DaemonChannelHello {
                            hub_id: "stand-in-hub".to_string(),
                            generation: opened.guard.generation(),
                        })
                        .unwrap();
                    let requests = futures_util::stream::unfold(opened, |mut opened| async move {
                        let request = opened.requests.recv().await?;
                        let event = Event::default()
                            .event(ah_rest_api_contract::DAEMON_CHANNEL_REQUEST_EVENT)
                            .json_data(&request)
                            .unwrap();
                        Some((Ok::<Event, Infallible>(event), opened))
                    });
                    let stream =
                        futures_util::stream::once(async move { Ok::<Event, Infallible>(hello) })
                            .chain(requests);
                    Sse::new(stream)
                        .keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
                        .into_response()
                }
            }),
        )
        .route(
            "/api/v1/daemon-channel/:id",
            post(
                move |UrlPath(id): UrlPath<String>,
                      axum::Json(answer): axum::Json<DaemonDiffAnswer>| {
                    let channels = answers.clone();
                    async move {
                        channels.answer_json(ORG, DEVICE, &id, answer);
                        axum::Json(serde_json::json!({}))
                    }
                },
            ),
        )
        .route(
            "/api/v1/daemon-channel/prompt-status",
            post(
                |axum::Json(push): axum::Json<ah_rest_api_contract::PromptStatusPush>| async move {
                    pushes().lock().unwrap().push((push.operation_id, push.prompt_status));
                    axum::Json(serde_json::json!({}))
                },
            ),
        )
        .route(
            "/api/v1/sessions/:id/direct",
            put(|| async {
                (
                    StatusCode::CREATED,
                    axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                )
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(|| async { StatusCode::OK }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

/// The status pushes the stand-in hubs received: (operation, status). Tests
/// name their operations apart, so one list serves them all.
fn pushes() -> &'static Mutex<Vec<(String, String)>> {
    static PUSHES: OnceLock<Mutex<Vec<(String, String)>>> = OnceLock::new();
    PUSHES.get_or_init(Mutex::default)
}

fn pushed(operation_id: &str) -> Vec<String> {
    pushes()
        .lock()
        .unwrap()
        .iter()
        .filter(|(op, _)| op == operation_id)
        .map(|(_, status)| status.clone())
        .collect()
}

fn pool_for(url: &str) -> ServerConnectionPool {
    let config = ServerPoolConfig {
        probe_interval: Duration::from_millis(200),
        stability_window: Duration::from_millis(100),
        ..ServerPoolConfig::default()
    };
    let pool = ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver));
    let catalog: BTreeMap<String, ServerEntry> = [(
        "hub".to_string(),
        ServerEntry {
            fallback_urls: Vec::new(),
            url: url.to_string(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        },
    )]
    .into_iter()
    .collect();
    pool.reconcile(&catalog);
    pool
}

async fn eventually(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    check()
}

/// The origin daemon, its session sent to the stand-in hub, and the hub's
/// relay holding the daemon's reverse stream.
struct Relay {
    channels: Arc<DaemonChannels>,
    delivery: Arc<StalledDelivery>,
    upstream: DirectUpstream,
    pool: ServerConnectionPool,
    _dir: tempfile::TempDir,
}

impl Relay {
    async fn start(max_in_flight: usize) -> Self {
        let _ = captured_log();
        let dir = tempfile::tempdir().unwrap();
        let channels = Arc::new(DaemonChannels::default());
        let url = start_hub(channels.clone()).await;
        let pool = pool_for(&url);
        let delivery = Arc::new(StalledDelivery::default());
        let upstream = DirectUpstream::start(
            pool.clone(),
            dir.path().to_path_buf(),
            DEVICE.to_string(),
            delivery.clone(),
            DirectUpstreamConfig {
                poll_interval: Duration::from_millis(50),
                max_backoff: Duration::from_millis(200),
                relayed_prompt_answer_budget: BUDGET,
                relayed_prompts_max_in_flight: max_in_flight,
                ..DirectUpstreamConfig::default()
            },
        );
        assert!(
            eventually(Duration::from_secs(20), || {
                pool.status().iter().any(|status| status.state == ConnectionState::Online)
                    && channels.generation_of(ORG, DEVICE).is_some()
            })
            .await,
            "premise: the daemon is connected and holds its reverse stream"
        );
        // The session is sent to this server: only such a session's prompt
        // is delivered.
        upstream.session_started(SESSION);
        Self {
            channels,
            delivery,
            upstream,
            pool,
            _dir: dir,
        }
    }

    /// The hub's relay of a prompt under `operation_id`, timed.
    async fn relay(&self, operation_id: &str) -> (DaemonDiffAnswer, Duration) {
        let asked = Instant::now();
        let answer = self
            .channels
            .request_prompt(
                ORG,
                DEVICE,
                SESSION,
                SessionPromptRequest {
                    prompt: "a relayed prompt".to_string(),
                    from: None,
                    operation_id: Some(operation_id.to_string()),
                },
            )
            .await
            .expect("the origin answers the relayed prompt");
        (answer, asked.elapsed())
    }

    async fn settled(&self, operation_id: &str) -> bool {
        eventually(STALL + Duration::from_secs(10), || {
            self.delivery.settled.lock().unwrap().contains_key(operation_id)
                && self.upstream.relayed_prompts_in_flight() == 0
        })
        .await
    }

    fn stop(self) {
        self.upstream.shutdown();
        self.pool.shutdown();
    }
}

fn still_delivering(answer: &DaemonDiffAnswer) -> bool {
    answer.status == 200
        && answer.body["accepted"] == false
        && answer.body["originQueued"] == true
        && answer.body["stopReason"] == "delivery_uncertain"
}

/// G1 f4 (T4a): a delivery that stalls past the answer budget is answered
/// within it: not accepted yet, still being delivered, naming the operation;
/// the delivery goes on and settles once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relayed_prompt_whose_delivery_stalls_is_answered_within_the_budget() {
    let relay = Relay::start(64).await;
    let (answer, took) = relay.relay("op-stalled").await;
    assert!(
        took <= BUDGET + SLACK,
        "the relayed prompt's answer took {took:?}, over the answer budget {BUDGET:?} \
         (+{SLACK:?}): it waited for the delivery"
    );
    assert!(
        still_delivering(&answer),
        "answered as still being delivered: {answer:?}"
    );
    assert_eq!(answer.body["operationId"], "op-stalled", "{answer:?}");
    assert!(
        relay.settled("op-stalled").await,
        "the delivery went on and settled"
    );
    assert_eq!(relay.delivery.deliveries("op-stalled"), 1, "delivered once");
    assert!(
        logged(&[
            "upstream_relayed_prompt_settled",
            "op-stalled",
            "over_budget=true"
        ]),
        "the settled delivery is logged"
    );
    relay.stop();
}

/// G1 f4 (T4b): the same operation relayed again while its delivery is still
/// under way starts no second delivery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_operation_relayed_while_it_is_delivered_is_not_delivered_twice() {
    let relay = Relay::start(64).await;
    let (first, _) = relay.relay("op-twice").await;
    let (second, _) = relay.relay("op-twice").await;
    assert!(still_delivering(&first), "{first:?}");
    assert!(still_delivering(&second), "{second:?}");
    assert!(relay.settled("op-twice").await, "the delivery settled");
    assert_eq!(
        relay.delivery.calls.load(Ordering::SeqCst),
        1,
        "the operation was delivered twice: a retry while it was delivered started a second \
         delivery"
    );
    relay.stop();
}

/// G1 f4 (T4c): a relayed prompt's arrival is logged with the hub's send
/// time and this daemon's receive time, raw.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relayed_prompts_arrival_is_logged_with_both_hosts_times() {
    let relay = Relay::start(64).await;
    let _ = relay.relay("op-arrival").await;
    assert!(
        logged(&[
            "upstream_relayed_prompt_arrived",
            "op-arrival",
            "sent_at_ms=Some(",
            "received_at_ms=",
            "carry_ms_including_clock_skew=Some("
        ]),
        "the arrival line names the hub's send time and this daemon's receive time"
    );
    relay.stop();
}

/// G1 f4 (T4d, T4f): once a delivery that ran past the budget settled, the
/// operation's entry is gone, and a retry of it gets the settled answer from
/// the delivery path (the journal), not "still being delivered": delivered for
/// one, the refusal for one that failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_once_the_delivery_settled_gets_the_settled_answer() {
    let relay = Relay::start(64).await;
    relay.delivery.refuse.lock().unwrap().push("op-refused".to_string());

    let (queued, _) = relay.relay("op-delivered").await;
    assert!(still_delivering(&queued), "{queued:?}");
    assert!(relay.settled("op-delivered").await, "the delivery settled");
    assert_eq!(
        relay.upstream.relayed_prompts_in_flight(),
        0,
        "the entry is gone once settled"
    );
    let (retried, took) = relay.relay("op-delivered").await;
    assert!(took < BUDGET, "the settled answer comes at once: {took:?}");
    assert_eq!(
        retried.body["accepted"], true,
        "the retry gets the delivery: {retried:?}"
    );
    assert!(retried.body.get("originQueued").is_none(), "{retried:?}");
    assert_eq!(
        relay.delivery.deliveries("op-delivered"),
        1,
        "delivered once"
    );

    let (queued, _) = relay.relay("op-refused").await;
    assert!(still_delivering(&queued), "{queued:?}");
    assert!(
        relay.settled("op-refused").await,
        "the refused delivery settled"
    );
    assert_eq!(
        relay.upstream.relayed_prompts_in_flight(),
        0,
        "the entry is gone after an error too"
    );
    let (retried, _) = relay.relay("op-refused").await;
    assert_eq!(
        retried.body["stopReason"], "delivery_rejected",
        "the retry gets the refusal, not 'still delivering' and not success: {retried:?}"
    );
    assert_eq!(retried.body["accepted"], false, "{retried:?}");
    relay.stop();
}

/// G1 f4 (T4g): over the cap on relayed prompts in flight, a prompt is
/// refused `429 origin_busy` with a retry time, and nothing is started; once
/// one settles, a new one is taken again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relayed_prompt_over_the_cap_is_refused_busy_and_not_started() {
    let relay = Relay::start(2).await;
    let (a, _) = relay.relay("op-cap-a").await;
    let (b, _) = relay.relay("op-cap-b").await;
    assert!(still_delivering(&a) && still_delivering(&b), "{a:?} {b:?}");
    let (busy, _) = relay.relay("op-cap-c").await;
    assert_eq!(
        busy.status, 429,
        "a prompt over the cap was delivered, or refused otherwise: {busy:?}"
    );
    assert_eq!(busy.body["code"], "origin_busy", "{busy:?}");
    assert_eq!(busy.body["retryAfterSeconds"], 5, "{busy:?}");
    assert_eq!(
        relay.delivery.calls.load(Ordering::SeqCst),
        2,
        "a prompt over the cap was delivered"
    );
    assert!(relay.settled("op-cap-a").await && relay.settled("op-cap-b").await);
    let (taken, _) = relay.relay("op-cap-d").await;
    assert_ne!(
        taken.status, 429,
        "a new prompt is taken once the in-flight ones settled: {taken:?}"
    );
    relay.stop();
}

/// Part 2 of the async prompt route (approved 2026-12-09): a relayed prompt
/// that settles here after its server was answered that it is still being
/// delivered is reported to that server as delivered, and its later
/// processing as processed, each once; a change of an operation no server
/// relayed here is told to nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relayed_prompts_later_progress_is_pushed_to_its_server_once() {
    let relay = Relay::start(8).await;
    let (answer, _) = relay.relay("op-later").await;
    assert!(still_delivering(&answer), "{answer:?}");
    assert!(relay.settled("op-later").await);
    assert!(
        eventually(Duration::from_secs(10), || pushed("op-later")
            == ["delivered"])
        .await,
        "the settled delivery is pushed: {:?}",
        pushed("op-later")
    );

    relay.delivery.changed("op-later", ah_local_db::PromptStatus::Processed);
    assert!(
        eventually(Duration::from_secs(10), || {
            pushed("op-later") == ["delivered", "processed"]
        })
        .await,
        "processing is pushed: {:?}",
        pushed("op-later")
    );
    // Told once: the same status again, or an older one, is not news.
    relay.delivery.changed("op-later", ah_local_db::PromptStatus::Processed);
    relay.delivery.changed("op-later", ah_local_db::PromptStatus::Delivered);
    relay.delivery.changed("op-not-relayed", ah_local_db::PromptStatus::Processed);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(pushed("op-later"), ["delivered", "processed"]);
    assert!(pushed("op-not-relayed").is_empty());
    relay.stop();
}
