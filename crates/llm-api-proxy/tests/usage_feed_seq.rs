// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The remote proxy numbers each capture session's usage records and counts
//! every record it loses (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Record
//! numbers (`seq`)"; LSM8-D16 of
//! `milestones/2026-11-15-Loss-Metrics.milestones.org` with M2f of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! The proxy's real forwarder (`UsageForwarder`) posts through its real
//! server client (`ServerClient`) over real loopback HTTP, and keeps its
//! counter file in a real state directory.
//!
//! # Mocks
//!
//! - **A stub hub** (`StubHub`, an axum router on a loopback port) answers
//!   `POST /api/v1/llm-proxy/usage` with scripted statuses and problem
//!   bodies, and records every batch it receives as raw JSON. Justified: the
//!   behaviour under test is the proxy's answer to the hub's refusals (`400`
//!   with the code `llm_usage_item_invalid` and the item's index, a `400`
//!   with another code, a refusal with no code from a hub that predates
//!   `seq`), which the real hub can produce only for the first case, and
//!   only once ah-status-row's hub slice is on `agents`; the old-hub case
//!   can never be produced by today's hub on demand. The hub's own handling
//!   of `seq` is tested on its side (M2f) and by the real-hub repost test
//!   (`tests/usage_feed_reposts.rs`). The old-hub refusal is scripted in
//!   both forms it takes: the `422` with a plain-text body that the
//!   production hub hff13 (agent-harbor `afb90324`) answers, as observed by
//!   `scripts/pin_staging_check.py` on 2026-12-05 (axum's `Json` extractor
//!   refusing the unknown field), and a `400` problem with no `code`.
//! - **The feed's clock** is the real tokio clock; no test here waits on a
//!   retry back-off longer than its `RetryPolicy` of tens of milliseconds.
//!
//! Each test writes its transcript to its own log file and prints the path
//! only on failure.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_api_contract::{LLM_PROXY_USAGE_PATH, LlmProxyUsageItem, SessionLlmUsageEvent};
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use llm_api_proxy::remote::{
    RetryPolicy, ServerClient, ServiceToken, UsageFeedConfig, UsageForwarder, UsageSink as _,
};
use serde_json::{Value, json};

/// How long a test waits for the feed to reach a state before failing.
const SETTLE: Duration = Duration::from_secs(20);

/// One scripted answer of the stub hub.
#[derive(Clone)]
enum Answer {
    /// `200`, the batch taken.
    Take,
    /// A problem body with this status and, when given, this `code` member.
    Problem {
        status: u16,
        code: Option<String>,
        detail: String,
    },
    /// A `text/plain` body with this status: how axum's `Json` extractor
    /// refuses a body that does not fit the target type.
    Text { status: u16, text: String },
}

/// Decides the stub hub's answer from the raw batch it received.
type Script = Arc<dyn Fn(&Value) -> Answer + Send + Sync>;

#[derive(Clone)]
struct StubState {
    script: Script,
    /// Every batch received, raw, in arrival order.
    batches: Arc<Mutex<Vec<Value>>>,
}

/// The stub hub (see the module documentation, "Mocks").
struct StubHub {
    url: String,
    batches: Arc<Mutex<Vec<Value>>>,
    _server: tokio::task::JoinHandle<()>,
}

async fn take_post(State(state): State<StubState>, body: String) -> impl IntoResponse {
    let batch: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    state.batches.lock().expect("batches").push(batch.clone());
    match (state.script)(&batch) {
        Answer::Take => (StatusCode::OK, "{}".to_string()).into_response(),
        Answer::Problem {
            status,
            code,
            detail,
        } => {
            let mut problem = json!({
                "type": "https://docs.example.com/errors/bad-request",
                "title": "Bad Request",
                "status": status,
                "detail": detail,
            });
            if let Some(code) = code {
                problem["code"] = Value::String(code);
            }
            (
                StatusCode::from_u16(status).expect("status"),
                [("content-type", "application/problem+json")],
                problem.to_string(),
            )
                .into_response()
        }
        Answer::Text { status, text } => (
            StatusCode::from_u16(status).expect("status"),
            [("content-type", "text/plain; charset=utf-8")],
            text,
        )
            .into_response(),
    }
}

impl StubHub {
    async fn start(script: Script) -> Self {
        let batches = Arc::new(Mutex::new(Vec::new()));
        let state = StubState {
            script,
            batches: batches.clone(),
        };
        let app = Router::new().route(LLM_PROXY_USAGE_PATH, post(take_post)).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("stub hub");
        });
        Self {
            url,
            batches,
            _server: server,
        }
    }

    /// Every record item received, as (request id, seq) in arrival order;
    /// the opening notices (no `record`) are left out.
    fn received(&self) -> Vec<(String, Option<u64>)> {
        self.batches
            .lock()
            .expect("batches")
            .iter()
            .flat_map(|batch| batch["items"].as_array().cloned().unwrap_or_default())
            .filter(|item| !item["record"].is_null())
            .map(|item| (request_id(&item), item["seq"].as_u64()))
            .collect()
    }

    fn posts(&self) -> usize {
        self.batches.lock().expect("batches").len()
    }
}

/// The request id of a raw record item (its JSON form is UTF-8 text).
fn request_id(item: &Value) -> String {
    item["record"]["requestId"].as_str().unwrap_or_default().to_string()
}

/// Does any item of this raw batch carry a `seq`?
fn carries_seq(batch: &Value) -> bool {
    batch["items"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| !item["seq"].is_null()))
}

/// The forwarder under test, posting to `hub` with fast retries, its state
/// in `state_dir`.
fn forwarder(hub: &StubHub, state_dir: &Path) -> Arc<UsageForwarder> {
    let client = ServerClient::without_connection_reuse(
        &hub.url,
        ServiceToken::new("ahps_test-usage-seq-token-0123456789").expect("service token"),
        None,
        Duration::from_secs(5),
    )
    .expect("server client");
    UsageForwarder::start_configured(
        Arc::new(client),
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

/// A usage record of `capture` with request id `id`. `seq` is left unset:
/// the forwarder stamps it.
fn record(capture: &str, id: &str) -> LlmProxyUsageItem {
    LlmProxyUsageItem {
        capture_session_id: capture.into(),
        ah_session_id: format!("ses-{capture}"),
        device_id: "device-a-1".into(),
        token_sha256: "0".repeat(64),
        seq: None,
        record: Some(SessionLlmUsageEvent {
            request_id: id.as_bytes().to_vec(),
            role: b"main".to_vec(),
            source: b"remote-proxy".to_vec(),
            ..Default::default()
        }),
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

/// A per-test transcript, printed by path only on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-usage-feed-seq-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("transcript: {}", self.path.display());
        }
    }
}

/// M2f `the_seq_counter_survives_a_proxy_restart_without_a_backlog`: records
/// 1-3 are taken (so no backlog file exists), the proxy stops and starts
/// again on the same state directory, and the next record is numbered 4,
/// from `usage-seq.json` (owner-only). Control: with that file removed
/// before the restart, the next record is numbered 1.
#[tokio::test]
async fn the_seq_counter_survives_a_proxy_restart_without_a_backlog() {
    let mut log = TestLog::new("seq-survives-restart");
    for remove_counter_file in [false, true] {
        let state = tempfile::tempdir().expect("state dir");
        let hub = StubHub::start(Arc::new(|_| Answer::Take)).await;
        let first = forwarder(&hub, state.path());
        for id in ["a-1", "a-2", "a-3"] {
            first.emit(record("cs-restart", id));
        }
        assert!(
            settle(|| hub.received().len() == 3).await,
            "1-3 taken: {:?}",
            hub.received()
        );
        drop(first);
        let seq_file = state.path().join("usage-seq.json");
        // The feed writes the counter at shutdown.
        assert!(
            settle(|| seq_file.exists()).await,
            "usage-seq.json written at shutdown"
        );
        assert!(
            !state.path().join("usage-backlog.json").exists(),
            "no backlog file: the counter must not depend on it"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&seq_file).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "usage-seq.json is owner-only");
        }
        if remove_counter_file {
            std::fs::remove_file(&seq_file).expect("remove counter file");
        }
        let second = forwarder(&hub, state.path());
        second.emit(record("cs-restart", "a-4"));
        assert!(settle(|| hub.received().len() == 4).await, "a-4 taken");
        let received = hub.received();
        log.line(format!(
            "remove={remove_counter_file} received={received:?}"
        ));
        let seqs: Vec<Option<u64>> = received.iter().map(|(_, seq)| *seq).collect();
        let expected_last = if remove_counter_file { 1 } else { 4 };
        assert_eq!(
            seqs,
            vec![Some(1), Some(2), Some(3), Some(expected_last)],
            "restart numbering (counter file removed: {remove_counter_file})"
        );
    }
}

/// What the hub of `a_repost_keeps_its_original_seq` took: every item of a
/// batch it answered 200, i.e. every batch without r-7, as (request id, seq).
fn taken_items(hub: &StubHub) -> Vec<(String, Option<u64>)> {
    let batches = hub.batches.lock().expect("batches").clone();
    batches
        .iter()
        .filter(|batch| {
            !batch["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| request_id(item) == "r-7"))
        })
        .flat_map(|batch| batch["items"].as_array().cloned().unwrap_or_default())
        .map(|item| (request_id(&item), item["seq"].as_u64()))
        .collect()
}

/// M2f `a_repost_keeps_its_original_seq`: records 5-8 of a session (1-4
/// taken first) go in one batch; the hub refuses it with `400
/// llm_usage_item_invalid` while it holds record 7. The proxy splits the
/// batch until 7 is alone: the hub receives 5, 6 and 8 with those numbers,
/// 7 is never taken, and one record is counted `refused`. Variant: a batch
/// answered `503` once is re-posted with the same numbers.
#[tokio::test]
async fn a_repost_keeps_its_original_seq() {
    let mut log = TestLog::new("repost-keeps-seq");
    let state = tempfile::tempdir().expect("state dir");
    let hub = StubHub::start(Arc::new(|batch: &Value| {
        let items = batch["items"].as_array().cloned().unwrap_or_default();
        match items.iter().position(|item| request_id(item) == "r-7") {
            Some(index) => Answer::Problem {
                status: 400,
                code: Some("llm_usage_item_invalid".into()),
                detail: format!("item {index}: record field requestId is invalid"),
            },
            None => Answer::Take,
        }
    }))
    .await;
    let feed = forwarder(&hub, state.path());
    for n in 1..=4 {
        feed.emit(record("cs-split", &format!("r-{n}")));
    }
    assert!(
        settle(|| hub.received().len() == 4).await,
        "1-4 taken first"
    );
    for n in 5..=8 {
        feed.emit(record("cs-split", &format!("r-{n}")));
    }
    assert!(
        settle(|| feed.drops().refused == 1).await,
        "record 7 counted refused"
    );
    // Record 8 is the last half posted, after 7 alone was refused. Wait for
    // the hub to have *taken* it: r-8 already rode in the refused batches
    // [5..8] and [7, 8], so waiting for any receipt of r-8 is satisfied
    // before the lone [8] post arrives, and the check below then races it.
    assert!(
        settle(|| taken_items(&hub).iter().any(|(id, _)| id == "r-8")).await,
        "r-8 taken: {:?}",
        hub.received()
    );
    let taken = taken_items(&hub);
    log.line(format!("posts={} taken={taken:?}", hub.posts()));
    for (id, seq) in [("r-5", 5), ("r-6", 6), ("r-8", 8)] {
        assert!(
            taken.contains(&(id.to_string(), Some(seq))),
            "{id} taken with its original seq {seq}: {taken:?}"
        );
    }
    assert!(
        !taken.iter().any(|(id, _)| id == "r-7"),
        "the refused record is never taken"
    );
    assert!(hub.posts() > 2, "the refused batch was split and re-posted");
    let drops = feed.drops();
    assert_eq!(
        (
            drops.refused,
            drops.queue_full,
            drops.backlog_full,
            drops.backlog_file
        ),
        (1, 0, 0, 0)
    );
}

/// LSM8-D16 `a_400_with_another_code_is_not_bisected`: a batch the hub
/// refuses with `400` and a code other than `llm_usage_item_invalid` is
/// posted once, not split; its records are dropped and counted `refused`.
#[tokio::test]
async fn a_400_with_another_code_is_not_bisected() {
    let mut log = TestLog::new("other-code-not-bisected");
    let state = tempfile::tempdir().expect("state dir");
    let hub = StubHub::start(Arc::new(|_| Answer::Problem {
        status: 400,
        code: Some("usage_batch_too_large".into()),
        detail: "a usage batch holds at most 500 items".into(),
    }))
    .await;
    let feed = forwarder(&hub, state.path());
    for n in 1..=4 {
        feed.emit(record("cs-other-code", &format!("o-{n}")));
    }
    assert!(
        settle(|| feed.drops().refused == 4).await,
        "all four counted refused: {:?}",
        feed.drops()
    );
    // Give a wrong split time to show itself.
    tokio::time::sleep(Duration::from_millis(300)).await;
    log.line(format!(
        "posts={} received={:?}",
        hub.posts(),
        hub.received()
    ));
    assert_eq!(hub.posts(), 1, "posted once, never split");
    assert_eq!(feed.drops().refused, 4);
}

/// What the production hub hff13 (agent-harbor `afb90324`) answers to a
/// usage item carrying `seq`, observed on staging on 2026-12-05.
fn hff13_refusal() -> Answer {
    Answer::Text {
        status: 422,
        text: "Failed to deserialize the JSON body into the target type: items[0].seq: \
               unknown field `seq`, expected one of `capture_session_id`, `ah_session_id`, \
               `device_id`, `token_sha256`, `record` at line 1 column 462"
            .into(),
    }
}

/// A `400` problem with no `code` to a batch carrying `seq`.
fn codeless_400_refusal() -> Answer {
    Answer::Problem {
        status: 400,
        code: None,
        detail: "Failed to deserialize the JSON body: items[0]: unknown field `seq`".into(),
    }
}

/// Manager's safety rule (2026-12-02, widened to `422` on 2026-12-05 after
/// the staging pin check): a hub built before `seq` refuses any batch
/// carrying it with a `400` or `422` and no `code`. The proxy re-posts that
/// batch once without `seq`, the hub takes it, and from then on the proxy
/// sends no `seq`: every record is delivered, none is counted lost.
#[tokio::test]
async fn an_old_hub_gets_every_record_without_seq() {
    for (name, refusal) in [
        ("hff13-422", hff13_refusal as fn() -> Answer),
        ("codeless-400", codeless_400_refusal),
    ] {
        an_old_hub_gets_every_record_without_seq_when_it_answers(name, refusal).await;
    }
}

async fn an_old_hub_gets_every_record_without_seq_when_it_answers(
    name: &str,
    refusal: fn() -> Answer,
) {
    let mut log = TestLog::new(&format!("old-hub-no-seq-{name}"));
    let state = tempfile::tempdir().expect("state dir");
    let hub = StubHub::start(Arc::new(move |batch: &Value| {
        if carries_seq(batch) {
            refusal()
        } else {
            Answer::Take
        }
    }))
    .await;
    let feed = forwarder(&hub, state.path());
    for n in 1..=3 {
        feed.emit(record("cs-old-hub", &format!("h-{n}")));
    }
    assert!(
        settle(|| hub.received().iter().filter(|(_, seq)| seq.is_none()).count() == 3).await,
        "{name}: 1-3 delivered without seq"
    );
    let posts_before = hub.posts();
    for n in 4..=5 {
        feed.emit(record("cs-old-hub", &format!("h-{n}")));
    }
    assert!(
        settle(|| hub.received().iter().filter(|(id, _)| id == "h-4" || id == "h-5").count() >= 2)
            .await,
        "{name}: 4-5 delivered"
    );
    let batches = hub.batches.lock().expect("batches").clone();
    log.line(format!("batches={batches:?}"));
    // Vacuity: the proxy did send seq, and the hub refused it, before the
    // strip-retry; a proxy that never sends seq passes the rest trivially.
    assert!(
        carries_seq(&batches[0]),
        "{name}: the first post carried seq"
    );
    assert_eq!(
        batches.iter().filter(|batch| carries_seq(batch)).count(),
        1,
        "{name}: seq was offered once, then remembered as not taken"
    );
    assert!(
        batches[posts_before..].iter().all(|batch| !carries_seq(batch)),
        "{name}: after the first strip-retry no batch carries seq"
    );
    assert_eq!(
        feed.drops().refused,
        0,
        "{name}: nothing lost on a mixed rollout"
    );

    // Control: the same refusal for every batch, with or without seq.
    let state = tempfile::tempdir().expect("state dir");
    let hub = StubHub::start(Arc::new(move |_| refusal())).await;
    let feed = forwarder(&hub, state.path());
    feed.emit(record("cs-old-hub-control", "c-1"));
    assert!(
        settle(|| feed.drops().refused == 1).await,
        "{name}: dropped and counted refused"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        hub.posts(),
        2,
        "{name}: posted with seq, then once without, then dropped"
    );
}

/// A refusal that carries a `code` is not an old hub's: a `400` or `422`
/// with a code to a batch carrying `seq` is never re-posted without it (the
/// `llm_usage_item_invalid` split keeps its own test).
#[tokio::test]
async fn a_coded_refusal_of_a_batch_with_seq_is_not_stripped() {
    for status in [400, 422] {
        let mut log = TestLog::new(&format!("coded-refusal-{status}"));
        let state = tempfile::tempdir().expect("state dir");
        let hub = StubHub::start(Arc::new(move |_| Answer::Problem {
            status,
            code: Some("usage_batch_too_large".into()),
            detail: "a usage batch holds at most 500 items".into(),
        }))
        .await;
        let feed = forwarder(&hub, state.path());
        feed.emit(record("cs-coded", "d-1"));
        assert!(
            settle(|| feed.drops().refused == 1).await,
            "{status}: dropped and counted refused"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        let batches = hub.batches.lock().expect("batches").clone();
        log.line(format!("batches={batches:?}"));
        assert_eq!(batches.len(), 1, "{status}: posted once, not stripped");
        assert!(carries_seq(&batches[0]), "{status}: the post carried seq");
    }
}

/// Manager's rule (2026-12-03): a `400` with no code to a batch that carries
/// no `seq` is final: posted once, its items dropped and counted `refused`,
/// never posted again without `seq` (there is nothing to strip). Two such
/// batches: an opening notice (never numbered), and a record posted after
/// the proxy learned that the hub does not take `seq`.
#[tokio::test]
async fn a_codeless_400_to_a_batch_without_seq_is_dropped_once() {
    let mut log = TestLog::new("codeless-without-seq");
    let codeless = || Answer::Problem {
        status: 400,
        code: None,
        detail: "refused".into(),
    };

    // An opening notice.
    let state = tempfile::tempdir().expect("state dir");
    let hub = StubHub::start(Arc::new(move |_| codeless())).await;
    let feed = forwarder(&hub, state.path());
    feed.emit(LlmProxyUsageItem {
        record: None,
        ..record("cs-notice", "unused")
    });
    assert!(
        settle(|| feed.drops().refused == 1).await,
        "the notice counted refused"
    );
    // Give a wrong retry time to show itself.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let batches = hub.batches.lock().expect("batches").clone();
    log.line(format!("notice batches={batches:?}"));
    assert_eq!(batches.len(), 1, "posted once, not retried");
    assert!(!carries_seq(&batches[0]), "a notice carries no seq");

    // A hub already known not to take seq.
    let state = tempfile::tempdir().expect("state dir");
    let refuse_all = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hub = StubHub::start({
        let refuse_all = refuse_all.clone();
        Arc::new(move |batch: &Value| {
            if carries_seq(batch) || refuse_all.load(std::sync::atomic::Ordering::SeqCst) {
                codeless()
            } else {
                Answer::Take
            }
        })
    })
    .await;
    let feed = forwarder(&hub, state.path());
    feed.emit(record("cs-known-old", "k-1"));
    assert!(
        settle(|| hub.received().iter().any(|(id, seq)| id == "k-1" && seq.is_none())).await,
        "k-1 taken without seq: the proxy now knows"
    );
    refuse_all.store(true, std::sync::atomic::Ordering::SeqCst);
    let posts_before = hub.posts();
    feed.emit(record("cs-known-old", "k-2"));
    assert!(
        settle(|| feed.drops().refused == 1).await,
        "k-2 counted refused"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let batches = hub.batches.lock().expect("batches").clone();
    log.line(format!("known-old batches={batches:?}"));
    assert_eq!(
        hub.posts(),
        posts_before + 1,
        "k-2 posted once, not retried"
    );
    assert!(
        !carries_seq(&batches[posts_before]),
        "k-2 was posted without seq"
    );
}

/// LSM8-D16 `a_non_2xx_answer_logs_the_hubs_code_and_message`: on a refusal
/// the proxy logs the status and the problem's code and detail, and no
/// field of the record it posted.
#[tokio::test]
async fn a_non_2xx_answer_logs_the_hubs_code_and_message() {
    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let writer = {
        let captured = captured.clone();
        move || CaptureWriter(captured.clone())
    };
    let subscriber = tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let state = tempfile::tempdir().expect("state dir");
    let hub = StubHub::start(Arc::new(|_| Answer::Problem {
        status: 400,
        code: Some("usage_batch_too_large".into()),
        detail: "a usage batch holds at most 500 items".into(),
    }))
    .await;
    let feed = forwarder(&hub, state.path());
    feed.emit(record("cs-log", "secret-request-id-a-1"));
    assert!(settle(|| feed.drops().refused == 1).await, "refused");
    let text = String::from_utf8_lossy(&captured.lock().expect("log")).to_string();
    assert!(text.contains("400"), "status logged: {text}");
    assert!(
        text.contains("usage_batch_too_large"),
        "the problem's code logged: {text}"
    );
    assert!(
        text.contains("at most 500 items"),
        "the problem's detail logged: {text}"
    );
    assert!(
        !text.contains("secret-request-id-a-1"),
        "no record field logged: {text}"
    );
}

/// A `MakeWriter` target collecting the log in memory.
struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
