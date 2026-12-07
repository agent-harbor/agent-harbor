// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! G1 f3: a session a recorder registers is owed to the daemon's servers
//! before the registration's slow steps: the count of its recording on disk,
//! the commit of its recordings_index row and its adoption
//! (`ah_server::recorder`, `RegisterSession`). On 2026-12-03 those steps took
//! minutes for a long recording on a busy database, and the session stayed
//! unknown to its hub meanwhile.
//!
//! Through the aggregator's real task-manager socket, with a real
//! `DirectUpstream` and a loopback stand-in hub that records registrations.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_core::task_manager_wire::{
    RegisterSessionPayload, SessionEventSeqPayload, TaskManagerMessage,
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
struct RunningSessions;

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

#[async_trait::async_trait]
impl LocalSessions for RunningSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        Some(DirectSessionRegistration {
            agent: Some("codex".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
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

fn logged(needles: &[&str]) -> bool {
    String::from_utf8_lossy(&captured_log().lock().unwrap())
        .lines()
        .any(|line| needles.iter().all(|needle| line.contains(needle)))
}

/// A stand-in hub that accepts every registration and append and records
/// which sessions it registered.
async fn start_hub(registered: Arc<Mutex<Vec<String>>>) -> String {
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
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
    aggregator: RecordingAggregator,
    upstream: DirectUpstream,
    pool: ServerConnectionPool,
    socket: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
}

impl Daemon {
    async fn start(dir: &Path, hub: &str) -> Self {
        let recordings = dir.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let pool = pool_for(hub);
        let upstream = DirectUpstream::start(
            pool.clone(),
            recordings.clone(),
            "device-a".to_string(),
            Arc::new(RunningSessions),
            DirectUpstreamConfig {
                poll_interval: Duration::from_millis(50),
                max_backoff: Duration::from_millis(200),
                reverse_stream: false,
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
            aggregator,
            upstream,
            pool,
            socket,
            server,
        }
    }

    /// A recorder's registration of `session_id`, then one event.
    async fn register(&self, session_id: &str) -> ah_ipc::BoxedIpcStream {
        let mut producer = ah_ipc::connect(&self.socket).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: session_id.as_bytes().to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut producer)
        .await
        .unwrap();
        TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(
            1,
            &SessionEvent::status(SessionStatus::Running, 1),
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

/// G1 f3: while a registration's count of the session's recording is held
/// (as a count of a very long recording takes long), the session is already
/// owed to the hub, and registered there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_is_owed_before_its_registration_counts_its_recording() {
    let _ = captured_log();
    let tmp = tempfile::tempdir().unwrap();
    let registered = Arc::new(Mutex::new(Vec::new()));
    let hub = start_hub(registered.clone()).await;
    let daemon = Daemon::start(tmp.path(), &hub).await;
    let session_id = "sess-long-recording";

    daemon.aggregator.hold_registration_counts_for_tests(true);
    let registering = Instant::now();
    let _producer = daemon.register(session_id).await;
    let owed = eventually(Duration::from_secs(3), || daemon.owed(session_id)).await;
    let owed_after = registering.elapsed();
    let on_hub = eventually(Duration::from_secs(5), || {
        registered.lock().unwrap().iter().any(|id| id == session_id)
    })
    .await;
    daemon.aggregator.hold_registration_counts_for_tests(false);
    assert!(
        owed && owed_after <= Duration::from_secs(1),
        "the session was owed only after the held count/commit (owed: {owed}, after \
         {owed_after:?}; bound 1 s while the registration's count is held)"
    );
    assert!(
        on_hub,
        "the hub registered the session while its registration's count was held"
    );
    daemon.stop();
}

/// G1 f3: a registration whose steps after the session became owed fail
/// still ends consistent (a property, not a reading of the code). The session's recording is unreadable, so the registration's
/// count fails (logged, the count taken as empty), yet the session is owed,
/// the hub registers it, and the recorder's connection goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_registration_count_fails_is_still_owed_and_registered() {
    let _ = captured_log();
    let tmp = tempfile::tempdir().unwrap();
    let registered = Arc::new(Mutex::new(Vec::new()));
    let hub = start_hub(registered.clone()).await;
    let daemon = Daemon::start(tmp.path(), &hub).await;
    let session_id = "sess-unreadable";
    let events = ah_rest_server::ahr_events::events_ahr_path(&daemon.recordings(), session_id);
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    std::fs::File::create(&events)
        .unwrap()
        .write_all(b"this is not an AHR recording")
        .unwrap();

    let producer = daemon.register(session_id).await;
    let failed = eventually(Duration::from_secs(10), || {
        logged(&["failed to count events.ahr for resume", session_id])
    })
    .await;
    assert!(
        failed,
        "the registration's count failed (the step this test makes fail)"
    );
    assert!(
        eventually(Duration::from_secs(10), || daemon.owed(session_id)).await,
        "the session is owed though its registration's count failed"
    );
    assert!(
        eventually(Duration::from_secs(10), || {
            registered.lock().unwrap().iter().any(|id| id == session_id)
        })
        .await,
        "the hub registered the session though its registration's count failed"
    );
    drop(producer);
    daemon.stop();
}
