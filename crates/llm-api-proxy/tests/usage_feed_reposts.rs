// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The remote proxy re-posts a usage batch it got no answer for, and the hub
//! takes the re-post once (`specs/REST-Service/API.md`
//! `POST /api/v1/llm-proxy/usage`, "The proxy's backlog", "Re-posts"; M2c and
//! M2e of `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! The proxy's real forwarder (`UsageForwarder`) posts through its real
//! server client (`ServerClient`, with a short per-request limit) to the real
//! Agent Harbor server, and the records are read back from the session's
//! event stream on that server. Two cases, the two the proxy cannot tell
//! apart when its post times out:
//!
//! - the hub **took** the first post: it was delivered and answered `200`,
//!   but the answer never reached the proxy;
//! - the hub **never saw** the first post.
//!
//! Either way the proxy posts the same batch again, and the session's stream
//! carries each record exactly once.
//!
//! The third case is the hub outage of 2026-11-22: the hub's port **refuses
//! every connection** for two minutes of the feed's clock while records keep
//! coming, far past the 15 s the proxy once re-posted for, and then the hub
//! takes the first post and its answer is withheld. Every record reaches the
//! session's stream exactly once, which relies on the hub's de-duplication of
//! the re-post, and nothing is dropped.
//!
//! # Mocks
//!
//! - **None for the server.** The real `ah-rest-server` runs in-process on a
//!   loopback port through `RestHarness`, with its real database and REST
//!   authentication (an owner API key). Tokens are minted over real HTTP.
//! - **A loopback TCP relay** (`WithholdingRelay`) between the proxy and the
//!   server injects the one fault under test into the first connection: it
//!   forwards the post and withholds the server's answer, or swallows the post
//!   unforwarded, until the proxy's own time limit closes the connection.
//!   Every later connection is forwarded byte for byte. The server has no way
//!   to stall one answer on demand, and stalling it for real (a slow
//!   database) would not let the test tell the two cases apart. The relay
//!   also reads the status line the server answered the withheld post with,
//!   which is how the test knows the server took it.
//! - **The outage is a real refused port**: no listener is bound on it, so
//!   the proxy's real client gets the kernel's `Connection refused`, as it
//!   did from the fleet hub. The relay is bound on that port to end it.
//! - **The feed's clock is virtual** (`VirtualClock`, the forwarder's
//!   `FeedClock`): each wait between posts advances it at once, after a
//!   real millisecond or two, so two minutes of waits run in moments.
//!   Pausing tokio's clock instead would also fire the client's and the
//!   server's real-time limits while real network I/O is pending. The
//!   client's 1.5 s limit on the withheld post still runs in real time.
//! - **The poster is observed** (`Observed`): a pass-through around the real
//!   client that records each post's outcome, for the vacuity guard (the
//!   posts during the outage really failed, and were refusals).
//!
//! Each test writes its transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_api_contract::{LlmProxyUsageBatch, LlmProxyUsageItem, SessionLlmUsageEvent};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use llm_api_proxy::remote::{
    FeedClock, PostAnswer, RetryPolicy, ServerClient, ServiceToken, UsageFeedConfig,
    UsageForwarder, UsagePoster, UsageSink as _,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm-api-proxy-usage-feed-reposts");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// What the relay does with the first connection.
#[derive(Clone, Copy, Debug)]
enum FirstPost {
    /// Forward it to the server and withhold the server's answer.
    Withhold,
    /// Read it and forward nothing.
    Swallow,
}

/// A loopback relay to the server that faults its first connection (see the
/// module documentation).
struct WithholdingRelay {
    url: String,
    connections: Arc<AtomicUsize>,
    /// The status line the server answered the withheld post with.
    withheld_answer: Arc<Mutex<Option<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl WithholdingRelay {
    async fn start(upstream: SocketAddr, first: FirstPost) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind relay");
        Self::start_on(listener, upstream, first)
    }

    /// The relay on `listener`.
    fn start_on(listener: TcpListener, upstream: SocketAddr, first: FirstPost) -> Self {
        let url = format!("http://{}", listener.local_addr().expect("relay addr"));
        let connections = Arc::new(AtomicUsize::new(0));
        let withheld_answer = Arc::new(Mutex::new(None));
        let (count, answer) = (connections.clone(), withheld_answer.clone());
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let index = count.fetch_add(1, Ordering::SeqCst);
                let answer = answer.clone();
                tokio::spawn(async move {
                    match (index, first) {
                        (0, FirstPost::Withhold) => withhold(client, upstream, answer).await,
                        (0, FirstPost::Swallow) => swallow(client).await,
                        _ => forward(client, upstream).await,
                    }
                });
            }
        });
        Self {
            url,
            connections,
            withheld_answer,
            task,
        }
    }

    fn posts(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn withheld_answer(&self) -> Option<String> {
        self.withheld_answer.lock().expect("lock").clone()
    }
}

impl Drop for WithholdingRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Forward the client's bytes to the server; read the server's answer and
/// keep its status line, sending the client nothing, until the client closes.
async fn withhold(client: TcpStream, upstream: SocketAddr, answer: Arc<Mutex<Option<String>>>) {
    let server = TcpStream::connect(upstream).await.expect("reach the server");
    let (mut client_read, _client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    let reader = tokio::spawn(async move {
        let mut seen = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read) = server_read.read(&mut buffer).await {
            if read == 0 {
                break;
            }
            seen.extend_from_slice(&buffer[..read]);
            if let Some(end) = seen.windows(2).position(|pair| pair == b"\r\n") {
                *answer.lock().expect("lock") =
                    Some(String::from_utf8_lossy(&seen[..end]).into_owned());
            }
        }
    });
    // Until the proxy gives up and closes its end.
    let _ = tokio::io::copy(&mut client_read, &mut server_write).await;
    reader.abort();
}

/// Read the client's bytes and forward none, until the client closes.
async fn swallow(mut client: TcpStream) {
    let mut sink = Vec::new();
    let _ = client.read_to_end(&mut sink).await;
}

async fn forward(client: TcpStream, upstream: SocketAddr) {
    let Ok(server) = TcpStream::connect(upstream).await else {
        return;
    };
    let (mut client_read, mut client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    let to_server = async move {
        let _ = tokio::io::copy(&mut client_read, &mut server_write).await;
        let _ = server_write.shutdown().await;
    };
    let to_client = async move {
        let _ = tokio::io::copy(&mut server_read, &mut client_write).await;
        let _ = client_write.shutdown().await;
    };
    tokio::join!(to_server, to_client);
}

/// The real server and its owner key.
struct Hub {
    harness: RestHarness,
    http: reqwest::Client,
    owner_key: String,
}

impl Hub {
    async fn start() -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::new()),
            jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        Self {
            harness,
            http: reqwest::Client::new(),
            owner_key,
        }
    }

    fn address(&self) -> SocketAddr {
        self.harness
            .rest_url
            .strip_prefix("http://")
            .expect("the harness serves plain HTTP on loopback")
            .trim_end_matches('/')
            .parse()
            .expect("server socket address")
    }

    async fn created_token(&self, path: &str, body: Value) -> String {
        let response = self
            .http
            .post(format!("{}/api/v1/llm-proxy{path}", self.harness.rest_url))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .json(&body)
            .send()
            .await
            .expect("token request");
        assert_eq!(response.status().as_u16(), 201, "{path}");
        response.json::<Value>().await.expect("JSON")["token"]
            .as_str()
            .expect("token")
            .to_string()
    }

    /// The owner's event stream of `session` once it carried every one of
    /// `ids`, read one more second so a later copy is caught too. The hub
    /// serves the stream once the proxy's first item for the session reached
    /// it (`404` before), so it is asked again until then.
    async fn stream_text(&self, session: &str, ids: &[&str]) -> String {
        let opened = tokio::time::Instant::now() + Duration::from_secs(30);
        let response = loop {
            let response = self
                .http
                .get(format!(
                    "{}/api/v1/sessions/{session}/events",
                    self.harness.rest_url
                ))
                .header("authorization", format!("ApiKey {}", self.owner_key))
                .send()
                .await
                .expect("events request");
            if response.status().as_u16() != 404 || tokio::time::Instant::now() > opened {
                break response;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert_eq!(response.status().as_u16(), 200, "the owner's stream");
        let mut stream = Box::pin(response.bytes_stream());
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !ids.iter().all(|id| text.contains(id)) {
            match tokio::time::timeout_at(deadline, stream.next()).await {
                Ok(Some(Ok(chunk))) => text.push_str(&String::from_utf8_lossy(&chunk)),
                other => panic!("the stream ended without {ids:?}: {other:?}; got {text}"),
            }
        }
        let settle = tokio::time::Instant::now() + Duration::from_secs(1);
        while let Ok(Some(Ok(chunk))) = tokio::time::timeout_at(settle, stream.next()).await {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
        text
    }
}

/// The proxy's per-request limit in these tests: the relay holds the first
/// post past it.
const POST_LIMIT: Duration = Duration::from_millis(1500);

async fn run(first: FirstPost, name: &str) {
    let mut log = TestLog::new(name);
    let hub = Hub::start().await;
    let service = hub
        .created_token(
            "/service-tokens",
            json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}),
        )
        .await;
    let device = uuid::Uuid::new_v4().simple().to_string();
    let device_token = hub
        .created_token(
            "/device-tokens",
            json!({"device_id": device, "label": "proxy device"}),
        )
        .await;
    let relay = WithholdingRelay::start(hub.address(), first).await;
    let client = ServerClient::without_connection_reuse(
        &relay.url,
        ServiceToken::new(&service).expect("service token"),
        None,
        POST_LIMIT,
    )
    .expect("server client");
    let forwarder = UsageForwarder::start_with(
        Arc::new(client),
        16,
        RetryPolicy {
            first_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(100),
        },
    );
    let session = format!("ses-repost-{}", uuid::Uuid::new_v4().simple());
    let ids = [format!("{name}-req-a"), format!("{name}-req-b")];
    let token_sha256 = hex::encode(Sha256::digest(device_token.as_bytes()));
    for id in &ids {
        forwarder.emit(LlmProxyUsageItem {
            capture_session_id: "cs-repost".into(),
            ah_session_id: session.clone(),
            device_id: device.clone(),
            token_sha256: token_sha256.clone(),
            seq: None,
            record: Some(SessionLlmUsageEvent {
                request_id: id.as_bytes().to_vec(),
                role: b"main".to_vec(),
                source: b"remote-proxy".to_vec(),
                session_id: Some(session.as_bytes().to_vec()),
                ..Default::default()
            }),
        });
    }
    // The first post is held past the proxy's limit; wait for the re-post,
    // and give its answer a moment to reach the proxy.
    let reposted = tokio::time::Instant::now() + Duration::from_secs(30);
    while relay.posts() < 2 && tokio::time::Instant::now() < reposted {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let text = hub.stream_text(&session, &id_refs).await;
    log.line(format!(
        "posts through the relay: {}; withheld answer: {:?}",
        relay.posts(),
        relay.withheld_answer()
    ));
    log.line(format!("stream: {text}"));
    assert!(
        relay.posts() >= 2,
        "the proxy posted again after its first post timed out: {} posts",
        relay.posts()
    );
    match first {
        FirstPost::Withhold => assert_eq!(
            relay.withheld_answer().as_deref(),
            Some("HTTP/1.1 200 OK"),
            "the server took the post whose answer was withheld"
        ),
        FirstPost::Swallow => assert_eq!(
            relay.withheld_answer(),
            None,
            "the server never saw the swallowed post"
        ),
    }
    for id in &ids {
        assert_eq!(
            text.matches(id.as_str()).count(),
            1,
            "{id} exactly once on the session's stream: {text}"
        );
    }
}

/// The hub took the post the proxy timed out on: the re-post adds nothing.
#[tokio::test]
async fn a_reposted_batch_the_hub_took_is_not_duplicated() {
    run(FirstPost::Withhold, "took").await;
}

/// The hub never saw the post the proxy timed out on: the re-post delivers
/// each record once.
#[tokio::test]
async fn a_reposted_batch_the_hub_never_saw_is_delivered_once() {
    run(FirstPost::Swallow, "lost").await;
}

/// The feed's clock for the outage test (see the module documentation,
/// "Mocks"): a wait completes after a real moment and advances the clock by
/// its whole length.
#[derive(Debug, Clone, Default)]
struct VirtualClock {
    now_ms: Arc<AtomicU64>,
}

impl VirtualClock {
    fn now(&self) -> Duration {
        Duration::from_millis(self.now_ms.load(Ordering::SeqCst))
    }
}

impl FeedClock for VirtualClock {
    fn now(&self) -> Duration {
        VirtualClock::now(self)
    }

    fn sleep(&self, wait: Duration) -> BoxFuture<'static, ()> {
        let now_ms = self.now_ms.clone();
        let target = self.now() + wait;
        Box::pin(async move {
            // A real moment, so a feed that waits in a loop cannot spin.
            tokio::time::sleep(Duration::from_millis(2)).await;
            now_ms.fetch_max(
                u64::try_from(target.as_millis()).unwrap_or(u64::MAX),
                Ordering::SeqCst,
            );
        })
    }
}

/// The real server client, each post's outcome recorded (`Ok(status)`, or
/// the error's whole chain) with the feed's clock reading when it ended.
#[derive(Debug)]
struct Observed {
    inner: ServerClient,
    clock: VirtualClock,
    outcomes: Mutex<Vec<(Duration, Result<u16, String>)>>,
}

impl Observed {
    fn outcomes(&self) -> Vec<(Duration, Result<u16, String>)> {
        self.outcomes.lock().expect("lock").clone()
    }
}

impl UsagePoster for Observed {
    fn post<'a>(
        &'a self,
        batch: &'a LlmProxyUsageBatch,
    ) -> BoxFuture<'a, anyhow::Result<PostAnswer>> {
        Box::pin(async move {
            let result = self.inner.post(batch).await;
            let seen = match &result {
                Ok(answer) => Ok(answer.status),
                Err(error) => Err(format!("{error:#}")),
            };
            self.outcomes.lock().expect("lock").push((self.clock.now(), seen));
            result
        })
    }
}

/// The log lines written on this thread (the test's current-thread runtime
/// runs the forwarder's task on it).
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("lock")).into_owned()
    }
}

/// How long the hub refuses connections, on the feed's clock: the outage of
/// 2026-11-22 lasted six minutes; two are eight times the proxy's old re-post
/// window of about 15 s (five posts, 1, 2, 4 and 8 s apart).
const OUTAGE: Duration = Duration::from_secs(120);

/// The hub refuses every connection for two minutes, then takes the first
/// post and its answer is withheld: every record arrives exactly once and
/// nothing is dropped.
#[tokio::test]
async fn a_hub_refusing_connections_for_two_minutes_gets_every_record_once() {
    let mut log = TestLog::new("outage");
    let captured = Captured::default();
    let writer = captured.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let hub = Hub::start().await;
    let service = hub
        .created_token(
            "/service-tokens",
            json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}),
        )
        .await;
    let device = uuid::Uuid::new_v4().simple().to_string();
    let device_token = hub
        .created_token(
            "/device-tokens",
            json!({"device_id": device, "label": "proxy device"}),
        )
        .await;
    // A port with no listener: the kernel refuses every connection to it.
    let refused = {
        let parked = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve a port");
        parked.local_addr().expect("reserved address")
    };
    let clock = VirtualClock::default();
    let poster = Arc::new(Observed {
        inner: ServerClient::without_connection_reuse(
            &format!("http://{refused}"),
            ServiceToken::new(&service).expect("service token"),
            None,
            POST_LIMIT,
        )
        .expect("server client"),
        clock: clock.clone(),
        outcomes: Mutex::new(Vec::new()),
    });
    // The proxy's own waits and bounds; only the clock is the test's.
    let forwarder = UsageForwarder::start_configured(
        poster.clone(),
        UsageFeedConfig {
            clock: Arc::new(clock.clone()),
            ..UsageFeedConfig::new(64)
        },
    );
    let session = format!("ses-outage-{}", uuid::Uuid::new_v4().simple());
    let token_sha256 = hex::encode(Sha256::digest(device_token.as_bytes()));
    let mut ids: Vec<String> = Vec::new();
    let emit = |ids: &mut Vec<String>| {
        let id = format!("outage-req-{:02}", ids.len());
        forwarder.emit(LlmProxyUsageItem {
            capture_session_id: "cs-outage".into(),
            ah_session_id: session.clone(),
            device_id: device.clone(),
            token_sha256: token_sha256.clone(),
            seq: None,
            record: Some(SessionLlmUsageEvent {
                request_id: id.as_bytes().to_vec(),
                role: b"main".to_vec(),
                source: b"remote-proxy".to_vec(),
                session_id: Some(session.as_bytes().to_vec()),
                ..Default::default()
            }),
        });
        ids.push(id);
    };
    for _ in 0..3 {
        emit(&mut ids);
    }
    // The outage: two more records after each refused post, until the
    // feed's clock has run two minutes.
    let real_limit = std::time::Instant::now() + Duration::from_secs(60);
    let mut seen = 0;
    while clock.now() < OUTAGE {
        assert!(
            std::time::Instant::now() < real_limit,
            "the feed stopped posting during the outage: {:?}",
            poster.outcomes()
        );
        let outcomes = poster.outcomes().len();
        if outcomes > seen {
            seen = outcomes;
            emit(&mut ids);
            emit(&mut ids);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let during = poster.outcomes();
    // The hub is back: its first post's answer is withheld past the
    // client's limit, and every later one is forwarded.
    let listener = TcpListener::bind(refused)
        .await
        .expect("bind the refused port once the outage ends");
    let relay = WithholdingRelay::start_on(listener, hub.address(), FirstPost::Withhold);
    let delivered = std::time::Instant::now() + Duration::from_secs(60);
    while forwarder.held() > 0 || relay.posts() < 2 {
        assert!(
            std::time::Instant::now() < delivered,
            "the backlog was not delivered: held {}, posts {}, outcomes {:?}",
            forwarder.held(),
            relay.posts(),
            poster.outcomes()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let text = hub.stream_text(&session, &id_refs).await;
    let logs = captured.text();
    log.line(format!("records: {ids:?}"));
    log.line(format!("outcomes: {:?}", poster.outcomes()));
    log.line(format!(
        "posts through the relay: {}; withheld answer: {:?}",
        relay.posts(),
        relay.withheld_answer()
    ));
    log.line(format!("logs:\n{logs}"));
    log.line(format!("stream: {text}"));

    // Vacuity: the outage outlasted the old window, every post in it was
    // refused, and the hub took the post whose answer was withheld, so the
    // re-post after it really was a duplicate the hub had to recognize.
    assert!(
        during.len() > 5,
        "more refused posts than the old five: {during:?}"
    );
    assert!(
        during.iter().all(|(_, outcome)| outcome
            .as_ref()
            .is_err_and(|error| error.contains("Connection refused"))),
        "every post of the outage was refused: {during:?}"
    );
    let last_refused = during.last().map(|(at, _)| *at).unwrap_or_default();
    assert!(
        last_refused >= Duration::from_secs(90),
        "refused for far longer than 15 s of the feed's clock: {during:?}"
    );
    assert_eq!(
        relay.withheld_answer().as_deref(),
        Some("HTTP/1.1 200 OK"),
        "the hub took the post whose answer was withheld"
    );
    assert!(
        ids.len() > 10,
        "records kept coming during the outage: {ids:?}"
    );

    for id in &ids {
        assert_eq!(
            text.matches(id.as_str()).count(),
            1,
            "{id} exactly once on the session's stream: {text}"
        );
    }
    assert_eq!(forwarder.dropped(), 0);
    assert_eq!(forwarder.backlog_dropped(), 0);
    // The forwarder's own lines (its target is its module).
    let feed_lines: Vec<&str> = logs.lines().filter(|line| line.contains("usage_feed")).collect();
    assert!(
        feed_lines.iter().any(|line| line.contains("answers usage posts again")),
        "the feed's log is captured: {logs}"
    );
    assert!(
        !feed_lines.iter().any(|line| line.contains("dropped")),
        "nothing logged as dropped: {logs}"
    );
}
