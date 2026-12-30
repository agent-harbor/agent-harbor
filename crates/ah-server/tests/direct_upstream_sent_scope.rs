// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon answers the requests a server sends down its reverse
//! stream (`GET /api/v1/daemon-channel`) only for a session it sends to that
//! server (`specs/REST-Service/API.md`, the daemon-channel section: "Every
//! kind that names a session is answered only for a session this machine
//! sends to this server"). The reads (`diff`, `logs`, `participants`,
//! `fsSnapshots`, `files`, `fileMetadata`, `fileContent`, `fileDiff`) are
//! answered `404 session_not_found` for any other session, and `attach` with
//! one `AttachErr` whose code is `session_not_found`: nothing is read,
//! attached or typed.
//!
//! The daemon's catalog names two servers, `hub-a` and `hub-b`. The session
//! ran while only `hub-a` was configured and ended before `hub-b` joined, so
//! it has an outbox for `hub-a` only: it is sent to `hub-a` and not to
//! `hub-b` (an ended session is not owed to a server that joins later). Each
//! server is a stand-in built on the real `DaemonChannels`, as in
//! `direct_upstream_f4.rs`: the test asks through the hub's own relay calls
//! (`DaemonChannels::request_*`, `DaemonChannels::open_attach`), which send
//! the request down the daemon's real reverse stream and wait for the
//! daemon's answer on the answer route. A stand-in can also send a request
//! as it is (`StandInHub::send_raw`), so an `attachInput` can follow an
//! `attach` under an id the test chose. The daemon's sessions are a stub
//! `LocalSessions` that serves every read, keeps a live terminal, and records
//! what it served, what was typed into it and the attachments it listed.
//!
//! Each test writes its tracing output to its own log file and prints the path
//! and size only on failure.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_connectivity::control_messages::{AttachSessionTerminal, ControlMessage};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{
    DaemonDiffAnswer, DirectSessionRegistration, ListSessionFilesQuery,
    ListSessionFsSnapshotsQuery, LogQuery, SessionEvent, SessionFileDiffQuery, SessionFileQuery,
    SessionStatus,
};
use ah_rest_server::daemon_channel::{
    AttachBody, AttachDelivery, AttachRefusal, DaemonChannelRequest, DaemonChannels,
};
use ah_server::direct_upstream::{
    DirectUpstream, DirectUpstreamConfig, LocalSessions, outbox_path,
};
use ah_server::server_pool::{CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig};
use axum::Router;
use axum::extract::Path as UrlPath;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};
use futures_util::StreamExt as _;

const ORG: &str = "org";
const DEVICE: &str = "device-a";
const SESSION: &str = "s-sent-to-a-only";
/// How long a check waits for what is due.
const DUE: Duration = Duration::from_secs(20);
/// How long a check waits for what must not come.
const QUIET: Duration = Duration::from_millis(1500);
/// The reads a server may ask for, in the order [`StandInHub::reads`] asks.
const READS: [&str; 8] = [
    "diff",
    "logs",
    "participants",
    "fsSnapshots",
    "files",
    "fileMetadata",
    "fileContent",
    "fileDiff",
];

struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-direct-upstream-sent-scope-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Mutex::new(file))
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            path,
            _guard: guard,
        }
    }

    /// Everything logged so far (the writer is unbuffered).
    fn contents(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap_or_default()
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The daemon's sessions: every read served `200`, a live terminal that
/// never ends, and a record of what was served, typed and listed.
struct ServedSessions {
    /// `(read, session)` for every read served, in order.
    reads: Mutex<Vec<(String, String)>>,
    /// `(session, bytes)` for everything typed into a terminal.
    typed: Mutex<Vec<(String, Vec<u8>)>>,
    /// `(session, read_write)` for every relayed attachment listed among the
    /// session's attachments.
    attachments: Mutex<Vec<(String, bool)>>,
    /// The terminal's live frames; kept so a subscription stays open.
    terminal: tokio::sync::broadcast::Sender<TaskManagerMessage>,
}

impl ServedSessions {
    fn new() -> Self {
        Self {
            reads: Mutex::default(),
            typed: Mutex::default(),
            attachments: Mutex::default(),
            terminal: tokio::sync::broadcast::channel(16).0,
        }
    }

    fn served(&self, read: &str, session_id: &str) -> DaemonDiffAnswer {
        self.reads.lock().unwrap().push((read.to_string(), session_id.to_string()));
        DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({ "sessionId": session_id, "read": read }),
        }
    }

    fn reads(&self) -> Vec<(String, String)> {
        self.reads.lock().unwrap().clone()
    }

    /// Whether `bytes` were typed into the terminal of `session_id`.
    fn was_typed(&self, session_id: &str, bytes: &[u8]) -> bool {
        self.typed
            .lock()
            .unwrap()
            .iter()
            .any(|(session, typed)| session == session_id && typed == bytes)
    }

    fn attachments(&self) -> Vec<(String, bool)> {
        self.attachments.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LocalSessions for ServedSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        Some(DirectSessionRegistration {
            agent: Some("codex".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        })
    }
    async fn diff(&self, session_id: &str) -> DaemonDiffAnswer {
        self.served("diff", session_id)
    }
    async fn logs(&self, session_id: &str, _query: &LogQuery) -> DaemonDiffAnswer {
        self.served("logs", session_id)
    }
    async fn participants(&self, session_id: &str) -> DaemonDiffAnswer {
        let mut answer = self.served("participants", session_id);
        let listed = self.attachments().iter().filter(|(session, _)| session == session_id).count();
        answer.body["relayedAttachments"] = serde_json::json!(listed);
        answer
    }
    async fn fs_snapshots(
        &self,
        session_id: &str,
        _query: &ListSessionFsSnapshotsQuery,
    ) -> DaemonDiffAnswer {
        self.served("fsSnapshots", session_id)
    }
    async fn files(&self, session_id: &str, _query: &ListSessionFilesQuery) -> DaemonDiffAnswer {
        self.served("files", session_id)
    }
    async fn file_metadata(
        &self,
        session_id: &str,
        _path: &str,
        _query: &SessionFileQuery,
    ) -> DaemonDiffAnswer {
        self.served("fileMetadata", session_id)
    }
    async fn file_content(
        &self,
        session_id: &str,
        _path: &str,
        _query: &SessionFileQuery,
    ) -> DaemonDiffAnswer {
        self.served("fileContent", session_id)
    }
    async fn file_diff(
        &self,
        session_id: &str,
        _path: &str,
        _query: &SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        self.served("fileDiff", session_id)
    }
    fn relayed_attachment(
        &self,
        session_id: &str,
        read_write: bool,
    ) -> Option<ah_rest_server::session_presence::AttachmentGuard> {
        self.attachments.lock().unwrap().push((session_id.to_string(), read_write));
        None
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
        Ok((Vec::new(), self.terminal.subscribe()))
    }
    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) {
        self.typed.lock().unwrap().push((session_id.to_string(), bytes.to_vec()));
    }
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
}

async fn idle_sse() -> impl IntoResponse {
    let stream = futures_util::stream::pending::<Result<Event, Infallible>>();
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
}

/// The first framed message of an attach answer, as the hub reads it.
async fn first_attach_frame(body: &mut AttachBody) -> Option<ControlMessage> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        if buf.len() >= 4 {
            let len = u32::from_le_bytes(buf[0..4].try_into().expect("four bytes")) as usize;
            if buf.len() >= 4 + len {
                return serde_json::from_slice(&buf[4..4 + len]).ok();
            }
        }
        match body.next().await {
            Some(Ok(chunk)) => buf.extend_from_slice(&chunk),
            _ => return None,
        }
    }
}

/// A stand-in server: health, registrations, appends and finalizes accepted,
/// the reverse stream served from the real `DaemonChannels` (its hello under
/// its own hub id, then each request as the real hub sends it, and any the
/// test sends as they are), and the answer route handing each answer back.
/// An attach answer no relay call awaits (one the test sent itself) is read
/// here: its first message is kept by request id.
struct StandInHub {
    url: String,
    channels: Arc<DaemonChannels>,
    /// Sends a request down the live reverse stream as it is.
    raw: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<DaemonChannelRequest>>>>,
    /// The first message of each attach answer the test's own requests got.
    raw_attach_answers: Arc<Mutex<HashMap<String, ControlMessage>>>,
}

impl StandInHub {
    async fn start(hub_id: &'static str) -> Self {
        let channels = Arc::new(DaemonChannels::default());
        let raw: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<DaemonChannelRequest>>>> =
            Arc::default();
        let raw_attach_answers: Arc<Mutex<HashMap<String, ControlMessage>>> = Arc::default();
        let streams = channels.clone();
        let raw_slot = raw.clone();
        let answers = channels.clone();
        let kept_answers = raw_attach_answers.clone();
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
                    let raw_slot = raw_slot.clone();
                    async move {
                        let opened = channels.open(ORG, DEVICE);
                        let hello = Event::default()
                            .event(ah_rest_api_contract::DAEMON_CHANNEL_HELLO_EVENT)
                            .json_data(ah_rest_api_contract::DaemonChannelHello {
                                hub_id: hub_id.to_string(),
                                generation: opened.guard.generation(),
                            })
                            .unwrap();
                        let (raw_tx, raw_rx) = tokio::sync::mpsc::unbounded_channel();
                        *raw_slot.lock().unwrap() = Some(raw_tx);
                        // Ends when the registry ends this stream (a newer one
                        // replaced it), as the real hub's does.
                        let requests = futures_util::stream::unfold(
                            (opened, raw_rx),
                            |(mut opened, mut raw_rx)| async move {
                                let next = tokio::select! {
                                    request = opened.requests.recv() => request,
                                    Some(request) = raw_rx.recv() => Some(request),
                                };
                                let request = next?;
                                let event = Event::default()
                                    .event(ah_rest_api_contract::DAEMON_CHANNEL_REQUEST_EVENT)
                                    .json_data(&request)
                                    .unwrap();
                                Some((Ok::<Event, Infallible>(event), (opened, raw_rx)))
                            },
                        );
                        let stream =
                            futures_util::stream::once(
                                async move { Ok::<Event, Infallible>(hello) },
                            )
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
                          headers: HeaderMap,
                          body: axum::body::Body| {
                        let channels = answers.clone();
                        let kept_answers = kept_answers.clone();
                        async move {
                            let attach_stream = headers
                                .get(header::CONTENT_TYPE)
                                .and_then(|value| value.to_str().ok())
                                .is_some_and(|value| {
                                    value.starts_with(
                                        ah_rest_api_contract::DAEMON_ATTACH_STREAM_CONTENT_TYPE,
                                    )
                                });
                            if attach_stream {
                                let (done, finished) = tokio::sync::oneshot::channel();
                                let body: AttachBody = Box::pin(
                                    body.into_data_stream()
                                        .map(|chunk| chunk.map_err(|err| err.to_string())),
                                );
                                match channels.answer_attach(
                                    ORG,
                                    DEVICE,
                                    &id,
                                    AttachDelivery { body, done },
                                ) {
                                    // The relay holds the attachment: keep the
                                    // request open until it is done with it.
                                    Ok(()) => {
                                        let _ = finished.await;
                                    }
                                    // The test's own attach: keep its answer,
                                    // and the request open while it streams.
                                    Err(AttachDelivery { mut body, .. }) => {
                                        if let Some(message) = first_attach_frame(&mut body).await {
                                            kept_answers.lock().unwrap().insert(id, message);
                                        }
                                        while body.next().await.is_some() {}
                                    }
                                }
                                return StatusCode::OK.into_response();
                            }
                            let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
                                return StatusCode::BAD_REQUEST.into_response();
                            };
                            let Ok(answer) = serde_json::from_slice::<DaemonDiffAnswer>(&bytes)
                            else {
                                return StatusCode::BAD_REQUEST.into_response();
                            };
                            channels.answer_json(ORG, DEVICE, &id, answer);
                            axum::Json(serde_json::json!({})).into_response()
                        }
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
            )
            .route(
                "/api/v1/sessions/:id/recording/finalize",
                post(|| async {
                    axum::Json(ah_rest_api_contract::RecordingFinalizeResponse {
                        finalized_at: "2026-12-13T10:00:00Z".to_string(),
                    })
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            url,
            channels,
            raw,
            raw_attach_answers,
        }
    }

    /// Whether the daemon holds its reverse stream to this server.
    fn connected(&self) -> bool {
        self.channels.is_connected(ORG, DEVICE)
    }

    /// Send `request` down the live reverse stream as it is.
    fn send_raw(&self, request: DaemonChannelRequest) {
        let raw = self.raw.lock().unwrap();
        let sender = raw.as_ref().expect("premise: the reverse stream is open");
        sender.send(request).expect("premise: the reverse stream is open");
    }

    /// The first message of the answer to the test's own attach `id`, once
    /// it came, within [`DUE`].
    async fn raw_attach_answer(&self, id: &str) -> Option<ControlMessage> {
        let until = tokio::time::Instant::now() + DUE;
        loop {
            if let Some(message) = self.raw_attach_answers.lock().unwrap().get(id) {
                return Some(message.clone());
            }
            if tokio::time::Instant::now() >= until {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Ask the daemon, through this server's relay calls, for every read of
    /// `session_id` in [`READS`] order: `(read, status, body code)`.
    async fn reads(&self, session_id: &str) -> Vec<(&'static str, u16, Option<String>)> {
        let channels = &self.channels;
        let path = "src/lib.rs";
        let logs = LogQuery {
            tail: None,
            level: None,
            since: None,
        };
        let answers = [
            ("diff", channels.request_diff(ORG, DEVICE, session_id).await),
            (
                "logs",
                channels.request_logs(ORG, DEVICE, session_id, &logs).await,
            ),
            (
                "participants",
                channels.request_participants(ORG, DEVICE, session_id).await,
            ),
            (
                "fsSnapshots",
                channels
                    .request_fs_snapshots(
                        ORG,
                        DEVICE,
                        session_id,
                        &ListSessionFsSnapshotsQuery::default(),
                    )
                    .await,
            ),
            (
                "files",
                channels
                    .request_files(ORG, DEVICE, session_id, &ListSessionFilesQuery::default())
                    .await,
            ),
            (
                "fileMetadata",
                channels
                    .request_file_metadata(
                        ORG,
                        DEVICE,
                        session_id,
                        path,
                        &SessionFileQuery::default(),
                    )
                    .await,
            ),
            (
                "fileContent",
                channels
                    .request_file_content(
                        ORG,
                        DEVICE,
                        session_id,
                        path,
                        &SessionFileQuery::default(),
                    )
                    .await,
            ),
            (
                "fileDiff",
                channels
                    .request_file_diff(
                        ORG,
                        DEVICE,
                        session_id,
                        path,
                        &SessionFileDiffQuery::default(),
                    )
                    .await,
            ),
        ];
        answers
            .into_iter()
            .map(|(read, answer)| {
                let answer = answer.unwrap_or_else(|err| panic!("{read} got no answer: {err}"));
                (
                    read,
                    answer.status,
                    answer.body["code"].as_str().map(str::to_string),
                )
            })
            .collect()
    }

    /// The answer to a read of `session_id`'s participants through this
    /// server's relay call.
    async fn participants(&self, session_id: &str) -> DaemonDiffAnswer {
        self.channels
            .request_participants(ORG, DEVICE, session_id)
            .await
            .unwrap_or_else(|err| panic!("participants got no answer: {err}"))
    }
}

/// A read-write attach of [`SESSION`]'s terminal.
fn read_write_attach() -> AttachSessionTerminal {
    AttachSessionTerminal {
        session_id: SESSION.to_string(),
        execution_id: None,
        mode: "rw".to_string(),
        backlog: None,
        cols: 80,
        rows: 24,
        connection_epoch: None,
    }
}

/// The reverse-stream input that types `bytes` into an attached terminal.
fn typed(bytes: &[u8]) -> Vec<u8> {
    TaskManagerMessage::InjectInput(bytes.to_vec()).to_length_prefixed_bytes()
}

fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A catalog naming each `(name, url)` server.
fn catalog_of(servers: &[(&str, &str)]) -> BTreeMap<String, ServerEntry> {
    servers
        .iter()
        .map(|(name, url)| {
            (
                name.to_string(),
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
            )
        })
        .collect()
}

fn write_events(recordings: &Path, session_id: &str, count: u32) {
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    for i in 0..count {
        let event = SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            format!("line {i}"),
            None,
            1_700_000_000_000 + u64::from(i),
        );
        registry.write_event(session_id, &event, i).expect("write an event");
    }
    registry.flush_session(session_id);
}

async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    condition()
}

/// The daemon, its catalog naming `hub-a` and `hub-b`, both reverse streams
/// live, and [`SESSION`] sent to `hub-a` only.
struct TwoServers {
    dir: tempfile::TempDir,
    a: StandInHub,
    b: StandInHub,
    sessions: Arc<ServedSessions>,
    upstream: DirectUpstream,
    pool: ServerConnectionPool,
}

impl TwoServers {
    async fn start(log: &TestLog) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let a = StandInHub::start("stand-in-hub-a").await;
        let b = StandInHub::start("stand-in-hub-b").await;
        let pool = ServerConnectionPool::new(
            ServerPoolConfig {
                probe_interval: Duration::from_millis(200),
                stability_window: Duration::from_millis(100),
                ..ServerPoolConfig::default()
            },
            Arc::new(CatalogOnlyResolver),
        );
        pool.reconcile(&catalog_of(&[("hub-a", a.url.as_str())]));
        let sessions = Arc::new(ServedSessions::new());
        let upstream = DirectUpstream::start(
            pool.clone(),
            dir.path().to_path_buf(),
            DEVICE.to_string(),
            sessions.clone(),
            DirectUpstreamConfig {
                poll_interval: Duration::from_millis(50),
                max_backoff: Duration::from_millis(200),
                ..DirectUpstreamConfig::default()
            },
        );
        assert!(
            wait_until(DUE, || a.connected()).await,
            "premise: the daemon holds its reverse stream to hub-a\n{}",
            log.contents()
        );
        // The session runs while only hub-a is configured, so it is owed to
        // hub-a, and ends before hub-b joins, so it is not owed to hub-b.
        write_events(dir.path(), SESSION, 2);
        upstream.session_started(SESSION);
        assert!(
            outbox_path(dir.path(), SESSION, "hub-a").is_file(),
            "premise: the session is sent to hub-a"
        );
        upstream.session_disconnected(SESSION);
        pool.reconcile(&catalog_of(&[
            ("hub-a", a.url.as_str()),
            ("hub-b", b.url.as_str()),
        ]));
        assert!(
            wait_until(DUE, || a.connected() && b.connected()).await,
            "premise: the daemon holds its reverse streams to hub-a and hub-b\n{}",
            log.contents()
        );
        let fleet = Self {
            dir,
            a,
            b,
            sessions,
            upstream,
            pool,
        };
        fleet.sent_to_a_only();
        fleet
    }

    /// The premise of every check: the session has an outbox for hub-a and
    /// none for hub-b.
    fn sent_to_a_only(&self) {
        assert!(
            outbox_path(self.dir.path(), SESSION, "hub-a").is_file(),
            "premise: the session is sent to hub-a"
        );
        assert!(
            !outbox_path(self.dir.path(), SESSION, "hub-b").exists(),
            "premise: the session is not sent to hub-b"
        );
    }

    fn shutdown(&self) {
        self.upstream.shutdown();
        self.pool.shutdown();
    }
}

/// `specs/REST-Service/API.md`, daemon-channel section: every read
/// a server asks down its reverse stream about a session this machine does
/// not send to that server is answered `404 session_not_found`, and nothing
/// is read; the same reads asked by the server the session is sent to are
/// served.
#[tokio::test(flavor = "current_thread")]
async fn reads_over_a_reverse_stream_are_answered_only_for_a_session_sent_to_that_server() {
    let log = TestLog::new("reads");
    let fleet = TwoServers::start(&log).await;

    let from_b = fleet.b.reads(SESSION).await;
    let not_found: Vec<(&str, u16, Option<String>)> = READS
        .iter()
        .map(|read| (*read, 404, Some("session_not_found".to_string())))
        .collect();
    assert_eq!(
        from_b,
        not_found,
        "hub-b is answered 404 session_not_found for every read of a session not sent to it\n{}",
        log.contents()
    );
    assert_eq!(
        fleet.sessions.reads(),
        Vec::<(String, String)>::new(),
        "nothing is read for a server the session is not sent to"
    );

    let from_a = fleet.a.reads(SESSION).await;
    let served: Vec<(&str, u16, Option<String>)> =
        READS.iter().map(|read| (*read, 200, None)).collect();
    assert_eq!(
        from_a,
        served,
        "hub-a, which the session is sent to, is served every read\n{}",
        log.contents()
    );
    let read_for_a: Vec<(String, String)> =
        READS.iter().map(|read| (read.to_string(), SESSION.to_string())).collect();
    assert_eq!(fleet.sessions.reads(), read_for_a);
    fleet.sent_to_a_only();
    fleet.shutdown();
}

/// `specs/REST-Service/API.md`, daemon-channel section: a
/// read-write `attach` a server asks down its reverse stream for a session
/// this machine does not send to that server is answered with one
/// `AttachErr` whose code is `session_not_found`, through the hub's own
/// relay call and for an `attach` followed at once by `attachInput` under the
/// same id; no attachment is listed and nothing is typed into the terminal.
/// The same attaches by the server the session is sent to are answered
/// `AttachOk`, listed, and their input reaches the terminal.
#[tokio::test(flavor = "current_thread")]
async fn an_attach_over_a_reverse_stream_is_made_only_for_a_session_sent_to_that_server() {
    let log = TestLog::new("attach");
    let fleet = TwoServers::start(&log).await;

    // Through hub-b's relay call.
    match fleet.b.channels.open_attach(ORG, DEVICE, SESSION, read_write_attach()).await {
        Err(AttachRefusal::Refused(err)) => assert_eq!(
            err.code, "session_not_found",
            "hub-b's attach is refused as for a session it was not sent: {err:?}"
        ),
        Err(AttachRefusal::Channel(err)) => {
            panic!("hub-b's attach got no answer: {err}\n{}", log.contents())
        }
        Ok(attachment) => panic!(
            "hub-b attached to a session not sent to it: {:?}\n{}",
            attachment.ok,
            log.contents()
        ),
    }

    // An attach and its input, sent down hub-b's stream back to back.
    fleet.b.send_raw(DaemonChannelRequest::Attach {
        id: "raw-attach-b".to_string(),
        session_id: SESSION.to_string(),
        attach: read_write_attach(),
    });
    fleet.b.send_raw(DaemonChannelRequest::AttachInput {
        id: "raw-attach-b".to_string(),
        data: base64_of(&typed(b"typed-by-b")),
    });
    match fleet.b.raw_attach_answer("raw-attach-b").await {
        Some(ControlMessage::AttachErr(err)) => assert_eq!(
            err.code, "session_not_found",
            "hub-b's attach is refused as for a session it was not sent: {err:?}"
        ),
        other => panic!(
            "hub-b's attach must be answered AttachErr session_not_found, not {other:?}\n{}",
            log.contents()
        ),
    }
    tokio::time::sleep(QUIET).await;
    assert!(
        !fleet.sessions.was_typed(SESSION, b"typed-by-b"),
        "nothing hub-b sends is typed into the terminal"
    );
    assert_eq!(
        fleet.sessions.attachments(),
        Vec::<(String, bool)>::new(),
        "no attachment is listed for hub-b"
    );
    let participants = fleet.a.participants(SESSION).await;
    assert_eq!(
        participants.body["relayedAttachments"], 0,
        "the session's participants list no attachment: {}",
        participants.body
    );

    // The positive control: hub-a, which the session is sent to.
    fleet.a.send_raw(DaemonChannelRequest::Attach {
        id: "raw-attach-a".to_string(),
        session_id: SESSION.to_string(),
        attach: read_write_attach(),
    });
    fleet.a.send_raw(DaemonChannelRequest::AttachInput {
        id: "raw-attach-a".to_string(),
        data: base64_of(&typed(b"typed-by-a-raw")),
    });
    match fleet.a.raw_attach_answer("raw-attach-a").await {
        Some(ControlMessage::AttachOk(ok)) => assert_eq!(ok.execution_id, SESSION),
        other => panic!(
            "hub-a's attach must be answered AttachOk, not {other:?}\n{}",
            log.contents()
        ),
    }
    assert!(
        wait_until(DUE, || fleet.sessions.was_typed(SESSION, b"typed-by-a-raw")).await,
        "hub-a's input reaches the terminal\n{}",
        log.contents()
    );

    let attachment =
        match fleet.a.channels.open_attach(ORG, DEVICE, SESSION, read_write_attach()).await {
            Ok(attachment) => attachment,
            Err(AttachRefusal::Refused(err)) => {
                panic!("hub-a's attach was refused: {err:?}\n{}", log.contents())
            }
            Err(AttachRefusal::Channel(err)) => {
                panic!("hub-a's attach got no answer: {err}\n{}", log.contents())
            }
        };
    assert_eq!(attachment.ok.execution_id, SESSION);
    assert!(
        attachment.input.send(&typed(b"typed-by-a")),
        "premise: hub-a's reverse stream is live"
    );
    assert!(
        wait_until(DUE, || fleet.sessions.was_typed(SESSION, b"typed-by-a")).await,
        "hub-a's input reaches the terminal\n{}",
        log.contents()
    );
    assert_eq!(
        fleet.sessions.attachments(),
        vec![(SESSION.to_string(), true), (SESSION.to_string(), true)],
        "hub-a's two read-write attachments are listed"
    );
    let participants = fleet.a.participants(SESSION).await;
    assert_eq!(
        participants.body["relayedAttachments"], 2,
        "{}",
        participants.body
    );
    assert!(
        !fleet.sessions.was_typed(SESSION, b"typed-by-b"),
        "nothing hub-b sent was typed later"
    );
    drop(attachment);
    fleet.sent_to_a_only();
    fleet.shutdown();
}
