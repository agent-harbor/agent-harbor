// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The remote proxy re-posts a usage batch it got no answer for, and the hub
//! takes the re-post once (`specs/REST-Service/API.md`
//! `POST /api/v1/llm-proxy/usage`, "Re-posts"; M2c of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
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
//!
//! Each test writes its transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_api_contract::{LlmProxyUsageItem, SessionLlmUsageEvent};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::StreamExt as _;
use llm_api_proxy::remote::{
    RetryPolicy, ServerClient, ServiceToken, UsageForwarder, UsageSink as _,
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
            attempts: 3,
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
