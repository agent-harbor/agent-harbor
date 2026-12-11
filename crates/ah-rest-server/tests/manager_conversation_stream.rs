// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Manager conversation's fused stream over REST (`specs/Manager-Agent.md`
//! § Manager Conversations, "A conversation is a session";
//! `specs/REST-Service/API.md` § `GET /manager/conversations/{id}/events`;
//! FM27 slice 1 of `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`).
//!
//! The real server runs on a loopback port through [`RestHarness`]. Its
//! conversations are kept in a temporary directory. The sessions that serve
//! the conversation are real sessions of its session store, launched as the
//! Manager's: each posts its Manager turn with its own credential, as
//! `ah agent conversation reply` does, and its events are written to the store
//! as a recording writes them. No agent runs: the server has no Manager, so
//! every operator turn is also answered by a `system` turn, which the stream
//! carries like any turn.
//!
//! Each test writes its frames to its own log file. The path is printed only
//! when the test fails.

mod common;

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{SessionEvent, SessionLogLevel};
use ah_rest_server::ServerConfig;
use ah_rest_server::manager_conversations::{ConversationSettings, ConversationStore};
use ah_rest_server::models::SessionStore as _;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use futures::StreamExt as _;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);

/// One SSE frame of the conversation stream.
#[derive(Debug, Clone)]
struct Frame {
    id: String,
    kind: String,
    data: Value,
}

/// The test's own log: every frame read, every step taken.
struct Log {
    path: PathBuf,
    file: std::fs::File,
}

impl Log {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-manager-conversation-stream");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn note(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    /// Panic with `what`, naming this log and its size.
    fn fail(&mut self, what: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", what.as_ref()));
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\n  log: {} ({size} bytes)",
            what.as_ref(),
            self.path.display()
        );
    }
}

/// The SSE reader of one connection: frames as they arrive.
struct Stream {
    rx: tokio::sync::mpsc::UnboundedReceiver<Frame>,
}

impl Stream {
    async fn open(http: &Client, url: &str, last_event_id: Option<&str>) -> Self {
        let mut request = http.get(url);
        if let Some(id) = last_event_id {
            request = request.header("last-event-id", id);
        }
        let response = request.send().await.expect("open the conversation stream");
        assert_eq!(response.status(), StatusCode::OK, "the stream opens");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut bytes = response.bytes_stream();
            let mut buffer = String::new();
            while let Some(Ok(chunk)) = bytes.next().await {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(end) = buffer.find("\n\n") {
                    let raw: String = buffer.drain(..end + 2).collect();
                    let (mut id, mut kind, mut data) =
                        (String::new(), String::new(), String::new());
                    for line in raw.lines() {
                        if let Some(v) = line.strip_prefix("id:") {
                            id = v.trim().to_string();
                        } else if let Some(v) = line.strip_prefix("event:") {
                            kind = v.trim().to_string();
                        } else if let Some(v) = line.strip_prefix("data:") {
                            data.push_str(v.trim_start());
                        }
                    }
                    // Keep-alives and comments carry no event.
                    if kind.is_empty() {
                        continue;
                    }
                    let data = serde_json::from_str(&data).unwrap_or(Value::String(data));
                    if tx.send(Frame { id, kind, data }).is_err() {
                        return;
                    }
                }
            }
        });
        Self { rx }
    }

    /// Read frames until `done` holds for the frames read so far.
    async fn until(&mut self, log: &mut Log, done: impl Fn(&[Frame]) -> bool) -> Vec<Frame> {
        let mut frames = Vec::new();
        while !done(&frames) {
            match tokio::time::timeout(WAIT, self.rx.recv()).await {
                Ok(Some(frame)) => {
                    log.note(format!("frame {} {} {}", frame.id, frame.kind, frame.data));
                    frames.push(frame);
                }
                Ok(None) => log.fail("the stream ended"),
                Err(_) => log.fail(format!(
                    "no frame within {WAIT:?} after {} frames",
                    frames.len()
                )),
            }
        }
        frames
    }

    /// No frame arrives within `quiet`.
    async fn stays_quiet(&mut self, log: &mut Log, quiet: Duration) {
        if let Ok(Some(frame)) = tokio::time::timeout(quiet, self.rx.recv()).await {
            log.fail(format!(
                "unexpected frame {} {} {}",
                frame.id, frame.kind, frame.data
            ));
        }
    }
}

async fn start(conversations: &std::path::Path) -> RestHarness {
    let config = ServerConfig {
        manager_conversations: Arc::new(ConversationStore::open(ConversationSettings {
            dir: Some(conversations.to_path_buf()),
            ..Default::default()
        })),
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..Default::default()
        },
        ..ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

/// A session the server launched as the Manager's, with its credential.
async fn manager_session(harness: &RestHarness) -> (String, String) {
    let mut request = RestHarness::sample_task_request();
    request.labels.insert("ah.manager.role".into(), "evaluation".into());
    let session = harness
        .session_store
        .create_session(&request)
        .await
        .expect("create session")
        .pop()
        .expect("session id");
    ah_rest_server::test_harness::record_manager_launch(
        harness.db.as_ref(),
        &session,
        "evaluation",
    )
    .await
    .expect("record the Manager's launch contract");
    let token = harness.sdk_tokens.mint_session_capability_token(&session, &[]).unwrap();
    (session, token)
}

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap()
}

/// What a serving session records for one reply: the prompt the server gave
/// it, which the stream leaves out, then the agent's work.
async fn record_reply(harness: &RestHarness, session: &str, tag: &str) {
    let store = &harness.session_store;
    let events = [
        SessionEvent::user_input(
            format!("KICKOFF-{tag}: the seed and the kick-off"),
            "text",
            None,
            None,
            now_ms(),
        ),
        SessionEvent::thought(format!("THOUGHT-{tag}"), None, now_ms()),
        SessionEvent::log(SessionLogLevel::Info, format!("WORK-{tag}"), None, now_ms()),
    ];
    for event in events {
        store.add_session_event(session, event).await.expect("record an event");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn post_json(http: &Client, url: &str, token: Option<&str>, body: Value) -> Value {
    let mut request = http.post(url).json(&body);
    if let Some(token) = token {
        request = request.header("authorization", format!("AhSessionToken {token}"));
    }
    let response = request.send().await.expect("POST");
    let status = response.status();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    assert!(status.is_success(), "POST {url}: {status} {value}");
    value
}

/// The text of a `session` frame's event, whatever its kind.
fn session_text(frame: &Frame) -> String {
    frame.data["event"].to_string()
}

fn has_turn(frames: &[Frame], text: &str) -> bool {
    frames.iter().any(|f| f.kind == "turn" && f.data["text"].as_str() == Some(text))
}

fn position(frames: &[Frame], what: impl Fn(&Frame) -> bool) -> Option<usize> {
    frames.iter().position(what)
}

#[tokio::test]
async fn a_conversation_stream_fuses_two_forks_into_one_conversation() {
    let mut log = Log::new("fuses-two-forks");
    let conversations = tempfile::tempdir().unwrap();
    let harness = start(conversations.path()).await;
    let http = Client::new();
    let base = format!("{}/api/v1/manager/conversations", harness.rest_url);

    // The operator opens a conversation; F1 answers it.
    let created = post_json(
        &http,
        &base,
        None,
        json!({ "message": "OP-1: where is the train?" }),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_string();
    let (f1, f1_token) = manager_session(&harness).await;
    record_reply(&harness, &f1, "F1").await;
    post_json(
        &http,
        &format!("{base}/{id}/turns"),
        Some(&f1_token),
        json!({ "text": "MGR-1: at platform 2" }),
    )
    .await;

    // Negative control: a session serving another conversation.
    let other = post_json(&http, &base, None, json!({ "message": "OTHER: unrelated" })).await;
    let other_id = other["id"].as_str().unwrap().to_string();
    let (f3, f3_token) = manager_session(&harness).await;
    record_reply(&harness, &f3, "F3").await;
    post_json(
        &http,
        &format!("{base}/{other_id}/turns"),
        Some(&f3_token),
        json!({ "text": "MGR-OTHER" }),
    )
    .await;

    // The operator continues; a different session, F2, answers.
    post_json(
        &http,
        &format!("{base}/{id}/turns"),
        None,
        json!({ "text": "OP-2: and the next one?" }),
    )
    .await;
    let (f2, f2_token) = manager_session(&harness).await;
    record_reply(&harness, &f2, "F2").await;
    post_json(
        &http,
        &format!("{base}/{id}/turns"),
        Some(&f2_token),
        json!({ "text": "MGR-2: platform 5" }),
    )
    .await;

    let url = format!("{base}/{id}/events");
    let mut stream = Stream::open(&http, &url, None).await;
    let frames = stream.until(&mut log, |frames| has_turn(frames, "MGR-2: platform 5")).await;

    // Both operator turns and both Manager turns are in it, in order.
    let op1 = position(&frames, |f| {
        f.kind == "turn" && f.data["text"] == "OP-1: where is the train?"
    });
    let mgr1 = position(&frames, |f| {
        f.kind == "turn" && f.data["text"] == "MGR-1: at platform 2"
    });
    let op2 = position(&frames, |f| {
        f.kind == "turn" && f.data["text"] == "OP-2: and the next one?"
    });
    let mgr2 = position(&frames, |f| {
        f.kind == "turn" && f.data["text"] == "MGR-2: platform 5"
    });
    let (Some(op1), Some(mgr1), Some(op2), Some(mgr2)) = (op1, mgr1, op2, mgr2) else {
        log.fail("a turn is missing from the stream");
    };
    if !(op1 < mgr1 && mgr1 < op2 && op2 < mgr2) {
        log.fail(format!("turns out of order: {op1} {mgr1} {op2} {mgr2}"));
    }

    // Each serving session has a lineage frame before its first event, naming
    // it as a new session for the turn it serves.
    for (session, for_turn_text) in [
        (&f1, "OP-1: where is the train?"),
        (&f2, "OP-2: and the next one?"),
    ] {
        let lineage = position(&frames, |f| {
            f.kind == "lineage" && f.data["sessionId"] == session.as_str()
        });
        let first_event = position(&frames, |f| {
            f.kind == "session" && f.data["sessionId"] == session.as_str()
        });
        let (Some(lineage), Some(first_event)) = (lineage, first_event) else {
            log.fail(format!("{session}: no lineage frame or no event"));
        };
        if lineage > first_event {
            log.fail(format!(
                "{session}: lineage at {lineage} after its first event at {first_event}"
            ));
        }
        let served = frames
            .iter()
            .find(|f| f.kind == "turn" && f.data["text"] == for_turn_text)
            .map(|f| f.data["seq"].clone());
        if frames[lineage].data["forTurn"] != served.unwrap_or(Value::Null)
            || frames[lineage].data["role"] != "reply"
            || frames[lineage].data["reused"] != false
        {
            log.fail(format!("{session}: lineage {}", frames[lineage].data));
        }
    }

    // Each session's work is there; the prompts the server gave it are not.
    for tag in ["F1", "F2"] {
        for marker in [format!("THOUGHT-{tag}"), format!("WORK-{tag}")] {
            if !frames.iter().any(|f| f.kind == "session" && session_text(f).contains(&marker)) {
                log.fail(format!("{marker} is missing"));
            }
        }
    }
    if frames.iter().any(|f| session_text(f).contains("KICKOFF-")) {
        log.fail("a server prompt reached the stream");
    }
    // Negative control: nothing of the other conversation.
    if frames.iter().any(|f| {
        let text = f.data.to_string();
        text.contains("THOUGHT-F3") || text.contains("WORK-F3") || text.contains(f3.as_str())
    }) || has_turn(&frames, "MGR-OTHER")
    {
        log.fail("another conversation's session leaked into the stream");
    }
    // Every frame has a distinct id.
    let mut ids: Vec<&str> = frames.iter().map(|f| f.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != frames.len() || ids.iter().any(|id| id.is_empty()) {
        log.fail("frame ids are missing or repeated");
    }

    // Live: a new event of F2 and a new operator turn arrive on the open stream.
    harness
        .session_store
        .add_session_event(&f2, SessionEvent::thought("LIVE-F2".into(), None, now_ms()))
        .await
        .unwrap();
    post_json(
        &http,
        &format!("{base}/{id}/turns"),
        None,
        json!({ "text": "OP-3: thanks" }),
    )
    .await;
    // The server has no Manager, so OP-3 is also answered by a `system` turn.
    let live = stream
        .until(&mut log, |frames| {
            let op3 = position(frames, |f| {
                f.kind == "turn" && f.data["text"] == "OP-3: thanks"
            });
            op3.is_some_and(|op3| {
                frames[op3..].iter().any(|f| f.kind == "turn" && f.data["author"] == "system")
            }) && frames
                .iter()
                .any(|f| f.kind == "session" && session_text(f).contains("LIVE-F2"))
        })
        .await;

    // Resume: from the id of Manager turn 1, everything after it, nothing twice.
    let resume_from = frames[mgr1].id.clone();
    let mut resumed = Stream::open(&http, &url, Some(&resume_from)).await;
    let expected: Vec<(String, String)> = frames[mgr1 + 1..]
        .iter()
        .chain(live.iter())
        .map(|f| (f.kind.clone(), f.data.to_string()))
        .collect();
    let got = resumed.until(&mut log, |got| got.len() >= expected.len()).await;
    let got: Vec<(String, String)> =
        got.iter().map(|f| (f.kind.clone(), f.data.to_string())).collect();
    if got != expected {
        log.fail(format!(
            "the resumed stream differs:\n got {got:?}\n want {expected:?}"
        ));
    }
    resumed.stays_quiet(&mut log, Duration::from_millis(1500)).await;

    // Another tenant's id is not found.
    let missing = http
        .get(format!(
            "{base}/conv_0123456789abcdef0123456789abcdef/events"
        ))
        .send()
        .await
        .unwrap();
    if missing.status() != StatusCode::NOT_FOUND {
        log.fail(format!(
            "an unknown conversation answered {}",
            missing.status()
        ));
    }
    harness.shutdown();
}
