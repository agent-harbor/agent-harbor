// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! A usage record whose provider usage object is over the hub's bound, or
//! nested too deeply for it, still reaches the hub, with its counts and its price
//! (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Records within the hub's
//! bounds"; M2j and M2k of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! The proxy's real forwarder (`UsageForwarder`) posts through its real
//! server client (`ServerClient`) to the real Agent Harbor server, and the
//! records are read back from the session's event stream on that server and
//! priced as the session viewer prices them.
//!
//! # Mocks
//!
//! None. The real `ah-rest-server` runs in-process on a loopback port through
//! `RestHarness`, with its real database and REST authentication. The backlog
//! file of the second test is written by the test, as a proxy that did not
//! bound its records wrote it.
//!
//! Each test writes its transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_llm_cost::PriceTable;
use ah_llm_cost::session_cost::request_cost;
use ah_llm_usage::{CapturedUsage, UsageSource, usage_event, usage_record};
use ah_rest_api_contract::{
    LLM_USAGE_RAW_USAGE_BYTES_MAX, LlmProxyUsageBatch, LlmProxyUsageItem, SessionEvent,
    SessionLlmUsageEvent, TokenUsage,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::{StreamExt as _, future::BoxFuture};
use llm_api_proxy::remote::{
    PostAnswer, RetryPolicy, ServerClient, ServiceToken, UsageFeedConfig, UsageForwarder,
    UsagePoster, UsageSink as _,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// How long a test waits for the feed or the stream to reach a state.
const SETTLE: Duration = Duration::from_secs(30);

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm-api-proxy-usage-feed-bounds");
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

/// The real server client, with the number of items of each post it sent.
#[derive(Debug)]
struct Counted {
    inner: ServerClient,
    posts: Mutex<Vec<usize>>,
}

impl Counted {
    fn posts(&self) -> Vec<usize> {
        self.posts.lock().expect("lock").clone()
    }
}

impl UsagePoster for Counted {
    fn post<'a>(
        &'a self,
        batch: &'a LlmProxyUsageBatch,
    ) -> BoxFuture<'a, anyhow::Result<PostAnswer>> {
        self.posts.lock().expect("lock").push(batch.items.len());
        self.inner.post(batch)
    }
}

/// The real server, its owner key, and one device's proxy session on it.
struct Hub {
    harness: RestHarness,
    http: reqwest::Client,
    owner_key: String,
    service_token: String,
    device: String,
    token_sha256: String,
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
        let mut hub = Self {
            harness,
            http: reqwest::Client::new(),
            owner_key,
            service_token: String::new(),
            device: uuid::Uuid::new_v4().simple().to_string(),
            token_sha256: String::new(),
        };
        hub.service_token = hub
            .created_token(
                "/service-tokens",
                json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}),
            )
            .await;
        let device_token = hub
            .created_token(
                "/device-tokens",
                json!({"device_id": hub.device, "label": "proxy device"}),
            )
            .await;
        hub.token_sha256 = hex::encode(Sha256::digest(device_token.as_bytes()));
        hub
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

    /// The proxy's client of this server.
    fn client(&self) -> ServerClient {
        ServerClient::without_connection_reuse(
            self.harness.rest_url.trim_end_matches('/'),
            ServiceToken::new(&self.service_token).expect("service token"),
            None,
            Duration::from_secs(10),
        )
        .expect("server client")
    }

    /// The forwarder under test, its backlog file in `state_dir`.
    fn forwarder(&self, state_dir: &Path) -> Arc<UsageForwarder> {
        Self::forwarder_through(Arc::new(self.client()), state_dir)
    }

    /// The forwarder under test, posting through `poster`.
    fn forwarder_through(poster: Arc<dyn UsagePoster>, state_dir: &Path) -> Arc<UsageForwarder> {
        UsageForwarder::start_configured(
            poster,
            UsageFeedConfig {
                retry: RetryPolicy {
                    first_backoff: Duration::from_millis(20),
                    max_backoff: Duration::from_millis(50),
                },
                state_dir: Some(state_dir.to_path_buf()),
                ..UsageFeedConfig::new(64)
            },
        )
    }

    fn item(&self, session: &str, record: SessionLlmUsageEvent) -> LlmProxyUsageItem {
        LlmProxyUsageItem {
            capture_session_id: format!("cs-{session}"),
            ah_session_id: session.to_string(),
            device_id: self.device.clone(),
            token_sha256: self.token_sha256.clone(),
            seq: None,
            record: Some(record),
        }
    }

    /// The usage records of `session`'s event stream, by request id, once it
    /// carried every one of `ids`. The hub serves the stream once the proxy's
    /// first item for the session reached it (`404` before).
    async fn records(&self, session: &str, ids: &[&str]) -> HashMap<String, SessionLlmUsageEvent> {
        let deadline = tokio::time::Instant::now() + SETTLE;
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
            if response.status().as_u16() != 404 || tokio::time::Instant::now() > deadline {
                break response;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(response.status().as_u16(), 200, "the owner's stream");
        let mut stream = Box::pin(response.bytes_stream());
        let mut bytes = Vec::new();
        loop {
            // Only whole lines are read: a chunk may end inside one.
            let whole = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
            let records = String::from_utf8_lossy(&bytes[..whole])
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .filter_map(|data| serde_json::from_str::<SessionEvent>(data.trim()).ok())
                .filter_map(|event| match event {
                    SessionEvent::LlmUsage(record) => {
                        Some((record.request_id_str().into_owned(), record))
                    }
                    _ => None,
                })
                .collect::<HashMap<_, _>>();
            if ids.iter().all(|id| records.contains_key(*id)) {
                return records;
            }
            match tokio::time::timeout_at(deadline, stream.next()).await {
                Ok(Some(Ok(chunk))) => bytes.extend_from_slice(&chunk),
                _ => panic!(
                    "the stream ended without all of {ids:?}; it had {:?}",
                    records.keys().collect::<Vec<_>>()
                ),
            }
        }
    }
}

/// Wait until `done` holds or [`SETTLE`] passes.
async fn settle(mut done: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + SETTLE;
    while tokio::time::Instant::now() < deadline {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done()
}

/// The record the proxy builds for one exchange whose response reported
/// `usage`.
fn built(session: &str, id: &str, model: &str, usage: &Value) -> SessionLlmUsageEvent {
    let raw = serde_json::to_vec(usage).expect("JSON");
    usage_event(
        &CapturedUsage {
            request_id: id.as_bytes(),
            role: b"main",
            model: model.as_bytes(),
            raw_usage_json: &raw,
            session_id: session.as_bytes(),
            started_at_ns: 1_766_000_000_000_000_000,
            completed_at_ns: 1_766_000_004_000_000_000,
            ..CapturedUsage::default()
        },
        UsageSource::RemoteProxy,
    )
}

/// `record` with the provider's whole object, as a producer that does not
/// bound its records sent it.
fn with_whole_object(
    mut record: SessionLlmUsageEvent,
    id: &str,
    usage: &Value,
) -> SessionLlmUsageEvent {
    record.request_id = id.as_bytes().to_vec();
    let whole = serde_json::to_vec(usage).expect("JSON");
    Arc::make_mut(record.usage.as_mut().expect("usage")).raw_provider_usage_json = Some(whole);
    record
}

/// The counts of `record`, without the object they came with.
fn counts(record: &SessionLlmUsageEvent) -> TokenUsage {
    let mut usage = record.usage.as_deref().expect("usage").clone();
    usage.raw_provider_usage_json = None;
    usage
}

/// The API-equivalent dollars the session viewer shows for `record`.
fn dollars(record: &SessionLlmUsageEvent) -> f64 {
    let table = PriceTable::builtin().expect("the built-in price table");
    request_cost(&usage_record(record), &table)
        .api_equivalent
        .expect("the model is priced")
}

/// `usage` with a member that puts it over the hub's bound.
fn oversized(usage: &Value) -> Value {
    let mut large = usage.clone();
    large["upstream_trace"] = json!("t".repeat(20_000));
    let bytes = serde_json::to_vec(&large).expect("JSON").len();
    assert!(
        bytes > LLM_USAGE_RAW_USAGE_BYTES_MAX,
        "the object is over the bound: {bytes}"
    );
    large
}

/// Records built from an object over the bound arrive with every count and
/// the price of the whole object, and nothing is refused. The same record
/// with the whole object put back is refused.
#[tokio::test]
async fn an_oversized_usage_object_reaches_the_hub_with_its_counts_and_price() {
    let mut log = TestLog::new("oversized-object");
    let hub = Hub::start().await;
    let state = tempfile::tempdir().expect("state dir");
    let forwarder = hub.forwarder(state.path());
    let session = format!("ses-bounds-{}", uuid::Uuid::new_v4().simple());
    let model = "claude-opus-5-5";
    let tokens = json!({
        "input_tokens": 100_000, "cache_read_input_tokens": 500_000,
        "cache_creation_input_tokens": 30_000, "output_tokens": 20_000,
        "server_tool_use": {"web_search_requests": 3},
    });
    let plain = dollars(&built(&session, "plain", model, &tokens));
    let priced = |members: &[(&str, Value)]| {
        let mut usage = tokens.clone();
        for (name, value) in members {
            usage[*name] = value.clone();
        }
        usage
    };
    let cases = [
        ("req-fast", priced(&[("speed", json!("fast"))])),
        ("req-geo", priced(&[("inference_geo", json!("us"))])),
        ("req-cost", priced(&[("cost", json!(4.25))])),
    ];
    for (id, usage) in &cases {
        // The price of the whole object, from the small one it is padded of.
        let whole = dollars(&built(&session, id, model, usage));
        assert!(
            (whole - plain).abs() > 0.01,
            "{id}: the priced member changes the price: {whole} and {plain}"
        );
        let record = built(&session, id, model, &oversized(usage));
        forwarder.emit(hub.item(&session, record));
    }

    let ids = cases.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    let arrived = hub.records(&session, &ids).await;
    for (id, usage) in &cases {
        let small = built(&session, id, model, usage);
        let record = &arrived[*id];
        log.line(format!("{id}: {} dollars, {:?}", dollars(record), record));
        assert_eq!(counts(record), counts(&small), "{id}: every count");
        assert!(
            (dollars(record) - dollars(&small)).abs() < 1e-9,
            "{id}: {} and {}",
            dollars(record),
            dollars(&small)
        );
        let object = record
            .usage
            .as_deref()
            .and_then(|usage| usage.raw_provider_usage_json.as_deref())
            .expect("the object");
        let says = ah_llm_cost::raw_usage_reduction(object).expect("the object says so");
        assert_eq!(says.omitted, ["upstream_trace"], "{id}");
    }
    assert!(
        settle(|| forwarder.held() == 0).await,
        "every post answered"
    );
    assert_eq!(forwarder.drops().refused, 0);

    // Control: the hub still refuses a record over its bound, and the feed
    // counts it.
    let (_, usage) = &cases[0];
    let large = oversized(usage);
    let record = with_whole_object(
        built(&session, "req-whole", model, &large),
        "req-whole",
        &large,
    );
    forwarder.emit(hub.item(&session, record));
    assert!(
        settle(|| forwarder.drops().refused == 1).await,
        "the whole object is refused: {:?}",
        forwarder.drops()
    );
    let after = hub.records(&session, &ids).await;
    assert!(!after.contains_key("req-whole"), "and does not arrive");
}

/// A small usage object nested past what the hub can read in a post costs
/// neither its own record nor the others of its batch. With the whole object
/// put back the hub takes none of the three.
#[tokio::test]
async fn a_usage_object_nested_too_deep_costs_no_record_of_its_batch() {
    let mut log = TestLog::new("nested-object");
    let hub = Hub::start().await;
    let state = tempfile::tempdir().expect("state dir");
    let poster = Arc::new(Counted {
        inner: hub.client(),
        posts: Mutex::new(Vec::new()),
    });
    let forwarder = Hub::forwarder_through(poster.clone(), state.path());
    let session = format!("ses-nested-{}", uuid::Uuid::new_v4().simple());
    let model = "claude-opus-5-5";
    let plain = json!({"input_tokens": 70_000, "output_tokens": 9_000, "speed": "fast"});
    // 124 levels: the proxy's own parser reads the object (at most 127), the
    // hub's does not inside a post, which adds 5.
    let mut nested = plain.clone();
    nested["deep"] = (0..123).fold(json!(1), |inner, _| json!([inner]));
    let text = nested.to_string();
    assert!(serde_json::from_str::<Value>(&text).is_ok());
    assert!(text.len() < 1_024, "the object is small");
    assert!(
        serde_json::from_str::<Value>(&format!("[[[[[{text}]]]]]")).is_err(),
        "nested too deeply for a post"
    );

    // Emitted without a wait between them, so that one post carries them.
    let emit = |ids: [&str; 3], middle: SessionLlmUsageEvent| {
        for record in [
            built(&session, ids[0], model, &plain),
            middle,
            built(&session, ids[2], model, &plain),
        ] {
            forwarder.emit(hub.item(&session, record));
        }
    };
    let ids = ["req-first", "req-nested", "req-last"];
    emit(ids, built(&session, ids[1], model, &nested));
    assert!(
        settle(|| !poster.posts().is_empty() && forwarder.held() == 0).await,
        "every post answered"
    );
    log.line(format!("{:?}; {:?}", poster.posts(), forwarder.drops()));
    assert_eq!(forwarder.drops().refused, 0, "no record is refused");
    assert_eq!(poster.posts(), [3], "one post carried the three records");

    let arrived = hub.records(&session, &ids).await;
    let expected = built(&session, "req-plain", model, &plain);
    for id in ids {
        let record = &arrived[id];
        assert_eq!(counts(record), counts(&expected), "{id}: every count");
        assert!((dollars(record) - dollars(&expected)).abs() < 1e-9, "{id}");
        let object = record
            .usage
            .as_deref()
            .and_then(|usage| usage.raw_provider_usage_json.as_deref())
            .expect("the object");
        let omitted = ah_llm_cost::raw_usage_reduction(object).map(|says| says.omitted);
        let deep = (id == "req-nested").then(|| vec!["deep".to_string()]);
        assert_eq!(omitted, deep, "{id}");
    }

    // Control: the hub cannot read a post with the whole object in it.
    let whole = with_whole_object(
        built(&session, "req-whole", model, &nested),
        "req-whole",
        &nested,
    );
    emit(["req-before", "req-whole", "req-after"], whole);
    assert!(
        settle(|| forwarder.drops().refused == 3).await,
        "the whole batch is refused: {:?}",
        forwarder.drops()
    );
}

/// A backlog file whose record carries an object over the bound, as a proxy
/// that did not bound its records left it, is delivered.
#[tokio::test]
async fn a_backlog_file_with_an_oversized_record_is_delivered() {
    let mut log = TestLog::new("oversized-backlog");
    let hub = Hub::start().await;
    let state = tempfile::tempdir().expect("state dir");
    let session = format!("ses-backlog-{}", uuid::Uuid::new_v4().simple());
    let model = "claude-opus-5-5";
    let usage = json!({"input_tokens": 70_000, "output_tokens": 9_000, "speed": "fast"});
    let small = built(&session, "req-kept", model, &usage);
    let kept = with_whole_object(small.clone(), "req-kept", &oversized(&usage));
    let kept_object = kept
        .usage
        .as_deref()
        .and_then(|usage| usage.raw_provider_usage_json.as_ref())
        .expect("the object");
    assert!(kept_object.len() > LLM_USAGE_RAW_USAGE_BYTES_MAX);

    let file = state.path().join("usage-backlog.json");
    let document = json!({
        "format": "ah-usage-backlog/v1",
        "items": [hub.item(&session, kept)],
    });
    std::fs::write(&file, document.to_string()).expect("write the backlog file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
            .expect("owner-only");
    }

    let forwarder = hub.forwarder(state.path());
    let arrived = hub.records(&session, &["req-kept"]).await;
    let record = &arrived["req-kept"];
    log.line(format!("{:?}; {record:?}", forwarder.drops()));
    assert_eq!(counts(record), counts(&small));
    assert!((dollars(record) - dollars(&small)).abs() < 1e-9);
    assert!(settle(|| !file.exists()).await, "the file is delivered");
    let drops = forwarder.drops();
    assert_eq!((drops.refused, drops.backlog_file), (0, 0));
}

/// A backlog file with a usage object nested past the parser's limit, as a
/// proxy that did not bound the nesting left it, is delivered whole: every
/// record arrives with its counts.
#[tokio::test]
async fn a_backlog_file_nested_past_the_parsers_limit_is_delivered() {
    let mut log = TestLog::new("deep-backlog");
    let hub = Hub::start().await;
    let state = tempfile::tempdir().expect("state dir");
    let session = format!("ses-backlog-{}", uuid::Uuid::new_v4().simple());
    let model = "claude-opus-5-5";
    let usage = json!({"input_tokens": 70_000, "output_tokens": 9_000, "speed": "fast"});
    let deep = built(&session, "req-deep", model, &usage);
    let mut nested = usage.clone();
    nested["deep"] = (0..124).fold(json!(1), |inner, _| json!([inner]));
    let whole = with_whole_object(deep.clone(), "req-deep", &nested);
    let other = built(&session, "req-other", model, &usage);

    let file = state.path().join("usage-backlog.json");
    let document = json!({
        "format": "ah-usage-backlog/v1",
        "items": [hub.item(&session, whole), hub.item(&session, other.clone())],
    })
    .to_string();
    assert!(
        serde_json::from_str::<Value>(&document).is_err(),
        "vacuous: the parser reads the file"
    );
    std::fs::write(&file, document).expect("write the backlog file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
            .expect("owner-only");
    }

    let forwarder = hub.forwarder(state.path());
    let arrived = hub.records(&session, &["req-deep", "req-other"]).await;
    log.line(format!("{:?}; {arrived:?}", forwarder.drops()));
    for (id, sent) in [("req-deep", &deep), ("req-other", &other)] {
        let record = &arrived[id];
        assert_eq!(counts(record), counts(sent), "{id}");
        assert!((dollars(record) - dollars(sent)).abs() < 1e-9, "{id}");
    }
    assert!(settle(|| !file.exists()).await, "the file is delivered");
    let drops = forwarder.drops();
    assert_eq!((drops.refused, drops.backlog_file), (0, 0));
}
