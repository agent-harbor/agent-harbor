// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! G1 f1: a session whose recorder's control link returns is owed to the
//! daemon's servers at once, not only with the session's next event (an idle
//! session sends its RegisterSession only then: f49085c3 had its control link
//! at 21:51:23Z and became owed at 22:21:45Z). Unless the adoption finds the
//! session ended. Through the aggregator's real task-manager socket, with a
//! real `DirectUpstream` and a loopback stand-in hub.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_core::task_manager_wire::{
    RegisterRecorderControlPayload, RegisterSessionPayload, SessionEventSeqPayload,
    TaskManagerMessage,
};
use ah_ipc::IpcListener;
use ah_rest_api_contract::{
    DaemonDiffAnswer, DirectSessionRegistration, SessionEvent, SessionStatus,
};
use ah_server::direct_upstream::{
    DirectUpstream, DirectUpstreamConfig, LocalSessions, outbox_path,
};
use ah_server::recorder::RecordingAggregator;
use ah_server::server_pool::{CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig};
use axum::Router;
use axum::extract::Path as UrlPath;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};

/// Every session is running, with no terminal and nothing to serve.
/// Every session's row reports `0`.
struct SessionsWithStatus(SessionStatus);

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

#[async_trait::async_trait]
impl LocalSessions for SessionsWithStatus {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        Some(DirectSessionRegistration {
            agent: Some("codex".to_string()),
            ..DirectSessionRegistration::bare(self.0.clone())
        })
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

/// Everything this test binary logs, from every thread (the registration's
/// count runs on a blocking-pool thread).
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

/// A stand-in hub that accepts every registration and append and records
/// which sessions it registered.
async fn start_hub(
    registered: Arc<Mutex<Vec<String>>>,
    finalized: Arc<Mutex<Vec<String>>>,
) -> String {
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route(
            "/api/v1/sessions/:id/recording/finalize",
            post(move |UrlPath(id): UrlPath<String>| {
                let finalized = finalized.clone();
                async move {
                    finalized.lock().unwrap().push(id);
                    axum::Json(ah_rest_api_contract::RecordingFinalizeResponse {
                        finalized_at: "2026-12-05T10:00:00Z".to_string(),
                    })
                    .into_response()
                }
            }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(move |UrlPath(id): UrlPath<String>| {
                let registered = registered.clone();
                async move {
                    registered.lock().unwrap().push(id);
                    (
                        StatusCode::CREATED,
                        axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(|headers: axum::http::HeaderMap| async move {
                let last_seq = headers
                    .get("x-ah-last-event-seq")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or_default();
                axum::Json(ah_rest_api_contract::RecordingAppendResponse {
                    acknowledged_seq: last_seq,
                })
                .into_response()
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

async fn idle_sse() -> impl IntoResponse {
    let stream = futures_util::stream::pending::<Result<Event, Infallible>>();
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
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
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    check()
}

/// A daemon: the aggregator, with a `DirectUpstream` to the stand-in hub,
/// serving its task-manager socket.
struct Daemon {
    _aggregator: RecordingAggregator,
    upstream: DirectUpstream,
    pool: ServerConnectionPool,
    socket: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
}

impl Daemon {
    async fn start(dir: &Path, hub: &str, rows: SessionStatus) -> Self {
        let recordings = dir.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let pool = pool_for(hub);
        let upstream = DirectUpstream::start(
            pool.clone(),
            recordings.clone(),
            "device-a".to_string(),
            Arc::new(SessionsWithStatus(rows)),
            DirectUpstreamConfig {
                poll_interval: Duration::from_millis(50),
                max_backoff: Duration::from_millis(200),
                reverse_stream: false,
                adoption_window: Duration::ZERO,
                ..DirectUpstreamConfig::default()
            },
        );
        let aggregator =
            RecordingAggregator::new(recordings).with_direct_upstream(Some(upstream.clone()));
        let socket = dir.join("tm.sock");
        let _ = std::fs::remove_file(&socket);
        let mut listener = IpcListener::bind(&socket).unwrap();
        let served = aggregator.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, peer)) = listener.accept_with_peer().await else {
                    return;
                };
                let aggregator = served.clone();
                tokio::spawn(async move {
                    let _ = aggregator.handle_connection_from(stream, peer).await;
                });
            }
        });
        assert!(
            eventually(Duration::from_secs(10), || !pool.status().is_empty()).await,
            "the pool knows the hub"
        );
        Self {
            _aggregator: aggregator,
            upstream,
            pool,
            socket,
            server,
        }
    }

    /// The recorder's control link returning, as `recorder_control_link`
    /// does: its registration and the daemon's verdict. No RegisterSession,
    /// no event.
    async fn control_link(&self, session_id: &str) -> ah_ipc::BoxedIpcStream {
        let capability = ah_core::recorder_control::RecorderControlCapability::mint();
        let mut stream = ah_ipc::connect(&self.socket).await.unwrap();
        TaskManagerMessage::RegisterRecorderControl(RegisterRecorderControlPayload::new(
            session_id,
            None,
            &capability,
        ))
        .write_to(&mut stream)
        .await
        .unwrap();
        let verdict = tokio::time::timeout(
            Duration::from_secs(5),
            TaskManagerMessage::read_from(&mut stream),
        )
        .await
        .expect("a verdict in time")
        .expect("a verdict");
        assert_eq!(
            verdict,
            TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
            ),
            "the control link is accepted"
        );
        stream
    }

    /// The recorder's event producer: its registration, then one event.
    async fn producer(&self, session_id: &str) -> ah_ipc::BoxedIpcStream {
        let mut producer = ah_ipc::connect(&self.socket).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: session_id.as_bytes().to_vec(),
            last_event_seq: 1,
        })
        .write_to(&mut producer)
        .await
        .unwrap();
        TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(
            2,
            &SessionEvent::status(SessionStatus::Running, 2),
        ))
        .write_to(&mut producer)
        .await
        .unwrap();
        producer
    }

    fn owed(&self, session_id: &str) -> bool {
        outbox_path(&self.recordings(), session_id, "hub").exists()
    }

    fn recordings(&self) -> std::path::PathBuf {
        self.socket.parent().unwrap().join("recordings")
    }

    fn stop(self) {
        self.server.abort();
        self.upstream.shutdown();
        self.pool.shutdown();
    }
}

/// A recording a previous daemon left: one status event, `status`.
fn left_recording(recordings: &Path, session_id: &str, status: SessionStatus) {
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    registry
        .write_event(session_id, &SessionEvent::status(status, 1), 0)
        .expect("write a status event");
    registry.flush_session(session_id);
}

/// G1 f1: a running session's control link returns, and nothing else: the
/// session is owed to the hub within 1 s, and the hub registers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_control_link_returns_is_owed_before_its_next_event() {
    let _ = captured_log();
    let tmp = tempfile::tempdir().unwrap();
    let registered = Arc::new(Mutex::new(Vec::new()));
    let hub = start_hub(registered.clone(), Arc::new(Mutex::new(Vec::new()))).await;
    let daemon = Daemon::start(tmp.path(), &hub, SessionStatus::Running).await;
    let session_id = "sess-idle-link";
    left_recording(&daemon.recordings(), session_id, SessionStatus::Running);

    let linked = Instant::now();
    let _link = daemon.control_link(session_id).await;
    let owed = eventually(Duration::from_secs(3), || daemon.owed(session_id)).await;
    let owed_after = linked.elapsed();
    assert!(
        owed && owed_after <= Duration::from_secs(1),
        "the session was owed only with its next event, not when its control link \
         returned (owed: {owed}, after {owed_after:?}; bound 1 s)"
    );
    assert!(
        eventually(Duration::from_secs(5), || {
            registered.lock().unwrap().iter().any(|id| id == session_id)
        })
        .await,
        "the hub registered the session on its control link alone"
    );
    daemon.stop();
}

/// G1 f1: a control link returning for a session that ended does not make
/// it owed (the adoption finds it `Ended`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_control_link_for_an_ended_session_owes_nothing() {
    let _ = captured_log();
    let tmp = tempfile::tempdir().unwrap();
    let registered = Arc::new(Mutex::new(Vec::new()));
    let hub = start_hub(registered.clone(), Arc::new(Mutex::new(Vec::new()))).await;
    let daemon = Daemon::start(tmp.path(), &hub, SessionStatus::Running).await;
    let session_id = "sess-ended-link";
    left_recording(&daemon.recordings(), session_id, SessionStatus::Completed);

    let _link = daemon.control_link(session_id).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !daemon.owed(session_id),
        "an ended session's control link made it owed"
    );
    daemon.stop();
}

/// The connection-end tests: the session's row reports `Completed`, so the
/// upload worker finalizes its recording as soon as the session is no longer
/// live (adoption window 0); the hub's finalize shows when that is.
struct Ends {
    daemon: Daemon,
    finalized: Arc<Mutex<Vec<String>>>,
    _tmp: tempfile::TempDir,
}

impl Ends {
    async fn start(session_id: &str) -> Self {
        let _ = captured_log();
        let tmp = tempfile::tempdir().unwrap();
        let finalized = Arc::new(Mutex::new(Vec::new()));
        let hub = start_hub(Arc::new(Mutex::new(Vec::new())), finalized.clone()).await;
        let daemon = Daemon::start(tmp.path(), &hub, SessionStatus::Completed).await;
        left_recording(&daemon.recordings(), session_id, SessionStatus::Running);
        Self {
            daemon,
            finalized,
            _tmp: tmp,
        }
    }

    fn finalizes(&self, session_id: &str) -> usize {
        self.finalized.lock().unwrap().iter().filter(|id| *id == session_id).count()
    }

    /// No finalize of `session_id` for `quiet`: the session is still live.
    async fn stays_live(&self, session_id: &str, quiet: Duration) -> bool {
        !eventually(quiet, || self.finalizes(session_id) > 0).await
    }

    /// The session's recording finalized, once.
    async fn finalized_once(&self, session_id: &str) -> bool {
        eventually(Duration::from_secs(10), || self.finalizes(session_id) > 0).await && {
            tokio::time::sleep(Duration::from_secs(1)).await;
            self.finalizes(session_id) == 1
        }
    }
}

/// G1 f1: the control link is the session's only connection; when it ends,
/// the session is no longer live upstream, and its recording is finalized.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_only_connection_the_control_link_ends_is_no_longer_live() {
    let session_id = "sess-link-only";
    let ends = Ends::start(session_id).await;
    let link = ends.daemon.control_link(session_id).await;
    assert!(
        eventually(Duration::from_secs(3), || ends.daemon.owed(session_id)).await,
        "the link made the session owed"
    );
    assert!(
        ends.stays_live(session_id, Duration::from_secs(2)).await,
        "finalized while its link was open"
    );
    drop(link);
    assert!(
        ends.finalized_once(session_id).await,
        "the session's only connection, its control link, ended, and the session stayed live \
         (finalizes: {})",
        ends.finalizes(session_id)
    );
    ends.daemon.stop();
}

/// G1 f1: of the recorder's two connections, the first to end leaves the
/// session live, in either order; the second ends it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_stays_live_until_its_last_connection_ends() {
    // The control link ends first, the event producer still connected.
    let session_id = "sess-link-first";
    let ends = Ends::start(session_id).await;
    let link = ends.daemon.control_link(session_id).await;
    let producer = ends.daemon.producer(session_id).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(link);
    assert!(
        ends.stays_live(session_id, Duration::from_secs(3)).await,
        "finalized while its event producer was still connected"
    );
    drop(producer);
    assert!(
        ends.finalized_once(session_id).await,
        "the last connection (the producer) ended and the session stayed live, or it was \
         finalized more than once (finalizes: {})",
        ends.finalizes(session_id)
    );
    ends.daemon.stop();

    // The event producer ends first, the control link still open.
    let session_id = "sess-producer-first";
    let ends = Ends::start(session_id).await;
    let link = ends.daemon.control_link(session_id).await;
    let producer = ends.daemon.producer(session_id).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(producer);
    assert!(
        ends.stays_live(session_id, Duration::from_secs(3)).await,
        "finalized while its control link was still open"
    );
    drop(link);
    assert!(
        ends.finalized_once(session_id).await,
        "the last connection (the link) ended and the session stayed live, or it was \
         finalized more than once (finalizes: {})",
        ends.finalizes(session_id)
    );
    ends.daemon.stop();
}

/// G1 f1: a control link that re-attaches (a new connection) before the old
/// one's end is processed keeps the session live: the stale connection's end
/// does not end the new link's session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_control_links_end_does_not_end_the_new_links_session() {
    let session_id = "sess-reattached";
    let ends = Ends::start(session_id).await;
    let old_link = ends.daemon.control_link(session_id).await;
    let new_link = ends.daemon.control_link(session_id).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(old_link);
    assert!(
        ends.stays_live(session_id, Duration::from_secs(3)).await,
        "the old link's end finalized the session its new link holds"
    );
    drop(new_link);
    assert!(
        ends.finalized_once(session_id).await,
        "the new link ended and the session stayed live (finalizes: {})",
        ends.finalizes(session_id)
    );
    ends.daemon.stop();
}

/// G1 f1: a session whose recorder never opened a control link (its event
/// producer is its only connection) is still no longer live when the
/// producer ends, and its recording is finalized once, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_producer_only_session_is_no_longer_live_when_its_producer_ends() {
    let session_id = "sess-producer-only";
    let ends = Ends::start(session_id).await;
    let producer = ends.daemon.producer(session_id).await;
    assert!(
        eventually(Duration::from_secs(3), || ends.daemon.owed(session_id)).await,
        "the producer's registration made the session owed"
    );
    assert!(
        ends.stays_live(session_id, Duration::from_secs(2)).await,
        "finalized while its event producer was connected"
    );
    drop(producer);
    assert!(
        ends.finalized_once(session_id).await,
        "a producer-only session's producer ended and the session stayed live (finalizes: {})",
        ends.finalizes(session_id)
    );
    ends.daemon.stop();
}
