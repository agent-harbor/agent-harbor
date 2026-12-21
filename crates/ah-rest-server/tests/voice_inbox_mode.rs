// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The inbox voice mode's call on the hub (VCP-M1f,
//! `milestones/2026-11-27-Voice-Calls-In-Product.milestones.org`;
//! `specs/Voice-Channel.md` § The Inbox Voice Mode; `specs/REST-Service/API.md`
//! § Voice Input, TTS, and Calls; `specs/Manager-Agent.md` FM-AREQ25's
//! `inbox_item_brief_needed`).
//!
//! - **`POST /voice/inbox-mode` opens one call over the waiting items.** The
//!   engine is prepared with `kind: inbox`, the items in inbox priority
//!   order (an explicit `order`, so the engine does not shuffle them), and
//!   the call is bound to the surface that turned the mode on: its media
//!   socket carries the audio, and the engine is told `answer` only then.
//! - **The Manager is asked for briefs by an event, not a REST call.** The
//!   start raises `inbox_item_brief_needed` for item 1 and item 2 (the next
//!   one is briefed while the current one is discussed); item 2 becoming
//!   current raises it for item 3. Each brief the Manager writes is read at
//!   `GET /manager/inbox-items/{itemId}/brief`.
//! - **No brief in time:** an item the Manager has not briefed opens from its
//!   own summary and says so; it is never passed off as the Manager's brief.
//!   With no Manager at all the mode still runs, every item on its summary.
//! - **`DELETE /voice/inbox-mode` ends it at once**, as `user_requested`.
//! - **Nothing is relayed while the mode is on.** A verdict confirmed during
//!   it reaches the Manager only once the call has ended, as one
//!   `inbox_verdict_confirmed` event per confirmed item (FM-AREQ25); one
//!   confirmed after the end reaches it at once; each one once, and a
//!   discarded or unconfirmed one never.
//! - **A delegated verdict is never relayed,** at the end or after it: only
//!   a verdict the user confirmed is.
//! - **An answered verdict keeps its answer:** a later engine frame for it
//!   does not turn a confirmed verdict back into one to confirm, replace its
//!   text, or undo a discard.
//! - **A decision that reaches no Manager is kept, never lost silently:** a
//!   confirmed decision whose relay fails (here, a hub with no Manager) and a
//!   delegated one, which is never relayed, are each written as a record
//!   under the hub's state directory.
//! - **A confirm is bound to the text the user was shown:** it names the
//!   verdict's `revision`, and a confirm of a revision the engine has since
//!   rewritten is refused (409) with the current verdict, so the user
//!   confirms the new text or nothing.
//! - **Nothing waits:** turning the mode on is refused (409).
//!
//! # Mocks
//!
//! - **The call engine is scripted:** a WebSocket server in this test that
//!   answers an inbox call as `PoC/voice-mode/conductor/call_server.py` does
//!   (`warming` after `prepare`; `item` 1 after `answer`; the current item's
//!   `verdict`, `ended`, `done` after `hangup`) and records every frame the
//!   hub sends. The real engine
//!   needs a GPU talker, the STT and the thinking assistant. One liberty: the
//!   engine moves to item 2 when the surface sends it audio, standing in for
//!   the user saying "next", which the real engine decides from speech; the
//!   item just done then has its verdict, "Decision n". Two tests make it say
//!   more (`EngineScript`): verdicts marked `delegated`, and a verdict
//!   written again after the user answered it.
//! - **The Manager LLM is `ScriptedManagerLlm`,** the decision framework's
//!   replayable double, as in `evaluation_scheduler_rest.rs`: a live provider
//!   is not deterministic. It records each prompt, so the test reads which
//!   item each brief was asked for.
//!
//! Everything else is real: the server over real HTTP and WebSockets, the
//! session store on SQLite, the inbox's own ranking.

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_manager_agent::decision::{ManagerSituation, ScriptedManagerLlm};
use ah_rest_api_contract::SessionEvent;
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode, VoiceCallServerConfig};
use ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup;
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::{SinkExt as _, StreamExt as _};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

/// What the scripted Manager writes for every brief it is asked for.
const MANAGER_BRIEF: &str =
    "# Call brief\n\n## In plain words\n\nThe Manager's own brief of this item.\n";
/// The opening an item without the Manager's brief starts with
/// (`specs/Voice-Channel.md` § The Inbox Voice Mode, Briefs).
const NOT_BRIEFED: &str = "The Manager hasn't briefed this one yet; here is what the item says.";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-voice-inbox-mode");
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

/// What the scripted engine received, in order, over every connection.
#[derive(Debug, Clone, PartialEq)]
enum Received {
    /// The upgrade's path.
    Connected(String),
    Text(Value),
    Binary(usize),
}

#[derive(Clone, Default)]
struct EngineLog(Arc<Mutex<Vec<Received>>>);

impl EngineLog {
    fn push(&self, item: Received) {
        self.0.lock().expect("log").push(item);
    }

    fn all(&self) -> Vec<Received> {
        self.0.lock().expect("log").clone()
    }

    fn of_type(&self, kind: &str) -> Vec<Value> {
        self.all()
            .into_iter()
            .filter_map(|item| match item {
                Received::Text(value) if value["type"] == kind => Some(value),
                _ => None,
            })
            .collect()
    }

    async fn wait_for_type(&self, kind: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(value) = self.of_type(kind).into_iter().next() {
                    return value;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the engine got `{kind}` in time; it got {:?}", self.all()))
    }
}

/// Item `n`'s verdict as the engine writes it: "Decision n".
fn verdict(n: usize) -> Value {
    json!({ "type": "verdict", "n": n, "state": "written", "text": format!("Decision {n}") })
}

/// How the scripted engine departs from its plain script, for the tests that
/// need an engine that says more.
#[derive(Clone, Default)]
struct EngineScript {
    /// The items whose verdict the engine marks `delegated: true`: the user
    /// delegated that decision, as the real engine records it.
    delegated: Vec<usize>,
    /// After each `verdict_answer` the hub sends, the engine writes that
    /// verdict again, as "Rewritten n": a late engine frame for a verdict the
    /// user has already answered.
    rewrite_after_answer: bool,
    /// Right after writing an item's verdict the engine writes it again, as
    /// "Revised n": a rewrite of a verdict the user has not answered yet.
    rewrite_before_answer: bool,
}

impl EngineScript {
    /// Item `n`'s verdict under this script.
    fn verdict(&self, n: usize) -> Value {
        let mut frame = verdict(n);
        if self.delegated.contains(&n) {
            frame["delegated"] = json!(true);
        }
        frame
    }
}

/// The scripted engine (module docs).
async fn scripted_engine() -> (SocketAddr, EngineLog) {
    scripted_engine_with(EngineScript::default()).await
}

/// The scripted engine, departing from its plain script as `script` says.
async fn scripted_engine_with(script: EngineScript) -> (SocketAddr, EngineLog) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind engine");
    let addr = listener.local_addr().expect("engine addr");
    let log = EngineLog::default();
    let accept_log = log.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let log = accept_log.clone();
            let script = script.clone();
            tokio::spawn(async move {
                let path = Arc::new(Mutex::new(String::new()));
                let seen = Arc::clone(&path);
                use tokio_tungstenite::tungstenite::handshake::server::{
                    ErrorResponse, Request, Response,
                };
                // tungstenite's `Callback` signature, whose error is the HTTP
                // response it would send; it cannot be boxed here.
                #[allow(clippy::result_large_err)]
                let callback = move |request: &Request,
                                     response: Response|
                      -> Result<Response, ErrorResponse> {
                    *seen.lock().expect("path") = request.uri().path().to_string();
                    Ok(response)
                };
                let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, callback).await
                else {
                    return;
                };
                log.push(Received::Connected(path.lock().expect("path").clone()));
                let mut items = 0usize;
                let mut current = 0usize;
                while let Some(Ok(message)) = socket.next().await {
                    let reply: Vec<Value> = match message {
                        Message::Text(text) => {
                            let value: Value =
                                serde_json::from_str(&text).expect("JSON from the hub");
                            log.push(Received::Text(value.clone()));
                            match value["type"].as_str() {
                                Some("prepare") => {
                                    items = value["items"].as_array().map_or(0, Vec::len);
                                    vec![
                                        json!({ "type": "warming", "state": "ready", "opening": "ready", "talker": "cascade" }),
                                    ]
                                }
                                Some("answer") => {
                                    current = 1;
                                    vec![
                                        json!({ "type": "state", "state": "connected" }),
                                        json!({ "type": "item", "n": 1, "of": items, "title": "first" }),
                                    ]
                                }
                                Some("hangup") => {
                                    // The current item's verdict, then the end.
                                    let mut frames = Vec::new();
                                    if current >= 1 {
                                        frames.push(script.verdict(current));
                                    }
                                    frames.push(
                                        json!({ "type": "ended", "reason": value["reason"] }),
                                    );
                                    frames.push(json!({ "type": "done" }));
                                    frames
                                }
                                Some("verdict_answer") if script.rewrite_after_answer => {
                                    let n = value["n"].as_u64().unwrap_or(0);
                                    vec![json!({
                                        "type": "verdict",
                                        "n": n,
                                        "state": "written",
                                        "text": format!("Rewritten {n}"),
                                    })]
                                }
                                _ => vec![],
                            }
                        }
                        Message::Binary(pcm) => {
                            log.push(Received::Binary(pcm.len()));
                            // The user said "next" (module docs, the one liberty).
                            if current >= 1 && current < items {
                                current += 1;
                                vec![
                                    json!({ "type": "item_done", "reason": "user_next", "decisions": [] }),
                                    // The item just done has its verdict.
                                    script.verdict(current - 1),
                                    json!({ "type": "item", "n": current, "of": items, "title": "next" }),
                                ]
                                .into_iter()
                                .chain(script.rewrite_before_answer.then(|| {
                                    json!({
                                        "type": "verdict",
                                        "n": current - 1,
                                        "state": "written",
                                        "text": format!("Revised {}", current - 1),
                                    })
                                }))
                                .collect()
                            } else {
                                vec![]
                            }
                        }
                        Message::Close(_) => break,
                        _ => vec![],
                    };
                    let done = reply.iter().any(|v| v["type"] == "done");
                    for value in reply {
                        if socket.send(Message::Text(value.to_string())).await.is_err() {
                            return;
                        }
                    }
                    if done {
                        let _ = socket.close(None).await;
                        return;
                    }
                }
            });
        }
    });
    (addr, log)
}

struct Hub {
    harness: RestHarness,
    client: reqwest::Client,
    /// The hub's state directory: where it keeps the decisions it could not
    /// relay. A temporary one, so no test writes into the host's own.
    state: tempfile::TempDir,
}

impl Hub {
    /// A hub on the scripted engine at `engine`, whose Manager is `manager`
    /// (none: no Manager is configured).
    async fn start(engine: SocketAddr, manager: Option<Arc<ScriptedManagerLlm>>) -> Self {
        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            voice_call: VoiceCallServerConfig::with_ring_timeout(Duration::from_secs(45))
                .with_engine_url(format!("ws://{engine}/engine")),
            ..ServerConfig::default()
        };
        // The hub's database is in memory, so its state directory is the
        // materializer's (`repository_fetcher::state_dir`).
        let state = tempfile::tempdir().expect("state dir");
        config.execution.project_materializer_dir = Some(state.path().to_path_buf());
        if let Some(manager) = manager {
            config.manager_evaluation.install(ManagerEvaluationSetup::new(manager));
        }
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        Self {
            harness,
            client: reqwest::Client::new(),
            state,
        }
    }

    /// The decisions the hub kept because they reached no Manager: each
    /// record under `voice-inbox/unrelayed/` in its state directory.
    fn unrelayed(&self) -> Vec<Value> {
        let dir = self.state.path().join("voice-inbox").join("unrelayed");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut records: Vec<Value> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .map(|entry| {
                let text = std::fs::read_to_string(entry.path()).expect("a record");
                serde_json::from_str(&text).expect("a JSON record")
            })
            .collect();
        records.sort_by_key(|record| record["n"].as_u64());
        records
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.harness.rest_url)
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> (StatusCode, Value) {
        let response = request.send().await.expect("request");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    /// A session whose agent ended its turn and parked for the user: one
    /// waiting inbox item.
    async fn waiting_item(&self, prompt: &str) {
        let mut request = RestHarness::sample_task_request();
        request.prompt = prompt.to_string();
        let session_id = self
            .harness
            .session_store
            .create_session(&request)
            .await
            .expect("create session")
            .into_iter()
            .next()
            .expect("one session");
        let now = u64::try_from(chrono::Utc::now().timestamp_millis()).expect("positive time");
        self.harness
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::session_awaiting_input("claude-stop-hook", now),
            )
            .await
            .expect("park the session");
    }

    /// The waiting items' ids, in the inbox's order.
    async fn inbox_ids(&self) -> Vec<String> {
        self.harness.cache_warmth.settled().await;
        let (status, inbox) = self.send(self.client.get(self.url("/inbox"))).await;
        assert_eq!(status, StatusCode::OK, "{inbox}");
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["id"].as_str().expect("id").to_string())
            .collect()
    }

    /// The waiting items' ids and their sessions, in the inbox's order.
    async fn inbox_items(&self) -> Vec<(String, String)> {
        self.harness.cache_warmth.settled().await;
        let (status, inbox) = self.send(self.client.get(self.url("/inbox"))).await;
        assert_eq!(status, StatusCode::OK, "{inbox}");
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| {
                (
                    item["id"].as_str().expect("id").to_string(),
                    item["session"]["id"].as_str().expect("session").to_string(),
                )
            })
            .collect()
    }

    /// Confirms or discards verdict `n` of `call`, once the engine has written it.
    async fn answer_verdict(&self, call: &str, n: usize, action: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (status, body) = self
                    .send(
                        self.client
                            .post(self.url(&format!("/voice/calls/{call}/verdicts/{n}")))
                            .json(&json!({ "action": action })),
                    )
                    .await;
                if status == StatusCode::OK {
                    return body;
                }
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "verdict {n} not written yet: {body}"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("verdict {n} was written in time"))
    }

    /// Confirms or discards verdict `n` of `call` once, whatever the answer.
    async fn try_answer_verdict(&self, call: &str, n: usize, action: &str) -> (StatusCode, Value) {
        self.send(
            self.client
                .post(self.url(&format!("/voice/calls/{call}/verdicts/{n}")))
                .json(&json!({ "action": action })),
        )
        .await
    }

    /// Confirms verdict `n` of `call` once, naming the `revision` it was shown.
    async fn confirm_revision(&self, call: &str, n: usize, revision: u64) -> (StatusCode, Value) {
        self.send(
            self.client
                .post(self.url(&format!("/voice/calls/{call}/verdicts/{n}")))
                .json(&json!({ "action": "confirm", "revision": revision })),
        )
        .await
    }

    /// Verdict `n` of `call` as the hub keeps it (`GET .../verdicts`).
    async fn kept_verdict(&self, call: &str, n: u64) -> Value {
        let (status, body) = self
            .send(self.client.get(self.url(&format!("/voice/calls/{call}/verdicts"))))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["verdicts"]
            .as_array()
            .expect("verdicts")
            .iter()
            .find(|verdict| verdict["n"].as_u64() == Some(n))
            .cloned()
            .unwrap_or_else(|| panic!("verdict {n} is kept: {body}"))
    }

    async fn start_mode(&self, surface: &str) -> (StatusCode, Value) {
        self.send(
            self.client.post(self.url("/voice/inbox-mode")).json(&json!({
                "surface": { "id": surface, "label": "Firefox on Linux" }
            })),
        )
        .await
    }

    async fn brief(&self, item: &str) -> (StatusCode, Value) {
        self.send(self.client.get(self.url(&format!("/manager/inbox-items/{item}/brief"))))
            .await
    }

    /// The brief of `item`, once the Manager has written it.
    async fn written_brief(&self, item: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (status, body) = self.brief(item).await;
                if status == StatusCode::OK {
                    return body;
                }
                assert_eq!(status, StatusCode::NOT_FOUND, "no brief yet: {body}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the Manager briefed `{item}` in time"))
    }

    /// The media socket of `call` on `surface`.
    async fn media(
        &self,
        call: &str,
        surface: &str,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let url = self
            .url(&format!("/voice/calls/{call}/media?surface={surface}"))
            .replacen("http://", "ws://", 1);
        tokio_tungstenite::connect_async(url).await.expect("the surface connects").0
    }
}

/// The items `manager` was asked to brief, by the item ids its prompts name,
/// sorted: the events for items 1 and 2 are raised together and handled
/// concurrently, so the order they reach the Manager is not specified.
fn briefed(manager: &ScriptedManagerLlm, ids: &[String]) -> Vec<String> {
    let mut asked: Vec<String> = manager
        .recorded_prompts()
        .into_iter()
        .filter(|(situation, _)| *situation == ManagerSituation::InboxItemBrief)
        .filter_map(|(_, prompt)| ids.iter().find(|id| prompt.contains(id.as_str())).cloned())
        .collect();
    asked.sort();
    asked
}

/// The relay events `manager` was handed, in order: each prompt.
fn relayed(manager: &ScriptedManagerLlm) -> Vec<String> {
    manager
        .recorded_prompts()
        .into_iter()
        .filter(|(situation, _)| *situation == ManagerSituation::InboxVerdictRelay)
        .map(|(_, prompt)| prompt)
        .collect()
}

fn sorted(ids: &[String]) -> Vec<String> {
    let mut ids = ids.to_vec();
    ids.sort();
    ids
}

async fn eventually(what: &str, test: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !test() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} in time"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_inbox_mode_opens_one_call_and_asks_the_manager_for_briefs_by_event() {
    let mut log = TestLog::new("opens-one-call");
    let (engine_addr, engine) = scripted_engine().await;
    let manager =
        Arc::new(ScriptedManagerLlm::new().with(ManagerSituation::InboxItemBrief, MANAGER_BRIEF));
    let hub = Hub::start(engine_addr, Some(manager.clone())).await;
    for prompt in [
        "Fix the flaky upload test",
        "Rename the config key",
        "Bump the toolchain",
    ] {
        hub.waiting_item(prompt).await;
    }
    let ids = hub.inbox_ids().await;
    log.line(format!("inbox: {ids:?}"));
    assert_eq!(ids.len(), 3, "three items wait");

    let (status, body) = hub.start_mode("laptop").await;
    log.line(format!("start: {status} {body}"));
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let call = body["callId"].as_str().expect("callId").to_string();

    // One call, prepared as an inbox call over the items in the inbox's order.
    let prepare = engine.wait_for_type("prepare").await;
    log.line(format!("prepare: {prepare}"));
    assert_eq!(
        engine.all()[0],
        Received::Connected(format!("/engine/calls/{call}"))
    );
    assert_eq!(prepare["kind"], "inbox");
    let items = prepare["items"].as_array().expect("items");
    let prepared: Vec<&str> = items.iter().map(|item| item["id"].as_str().expect("id")).collect();
    assert_eq!(prepared, ids.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(
        prepare["order"],
        json!([0, 1, 2]),
        "the engine keeps the inbox's order"
    );
    // No brief was written before the start: every item opens from its own
    // summary, and says so.
    for item in items {
        assert_eq!(item["brief_source"], "item_summary", "{item}");
        let summary = item["summary"].as_str().expect("summary");
        assert!(summary.starts_with(NOT_BRIEFED), "{summary}");
        assert!(
            !item["brief"].as_str().expect("brief").contains(MANAGER_BRIEF),
            "{item}"
        );
    }

    // The Manager was asked by event for item 1 and item 2, not item 3.
    for id in &ids[..2] {
        let brief = hub.written_brief(id).await;
        log.line(format!("brief of {id}: {brief}"));
        assert_eq!(brief["itemId"], id.as_str());
        assert_eq!(brief["brief"], MANAGER_BRIEF);
        assert!(brief["itemRevision"].is_string(), "{brief}");
        assert!(brief["writtenAt"].is_string(), "{brief}");
    }
    assert_eq!(briefed(&manager, &ids), sorted(&ids[..2]));
    let (status, _) = hub.brief(&ids[2]).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "item 3 is not briefed yet");
    let prompts = manager.recorded_prompts();
    let prompt = &prompts
        .iter()
        .find(|(situation, prompt)| {
            *situation == ManagerSituation::InboxItemBrief && prompt.contains(ids[0].as_str())
        })
        .expect("item 1's brief was asked for")
        .1;
    assert!(
        prompt.contains("Item 1 of 3"),
        "the event names the item's place: {prompt}"
    );
    assert!(
        prompt.contains("In plain words"),
        "the brief's template: {prompt}"
    );

    // The engine is told `answer` only when the surface's audio attaches.
    assert!(
        engine.of_type("answer").is_empty(),
        "nothing is captured before the media"
    );
    let mut media = hub.media(&call, "laptop").await;
    engine.wait_for_type("answer").await;

    // Item 2 becomes current: the Manager is asked for item 3.
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    eventually("item 3 is briefed", || briefed(&manager, &ids).len() == 3).await;
    assert_eq!(briefed(&manager, &ids), sorted(&ids));
    hub.written_brief(&ids[2]).await;
    log.line(format!("engine: {:?}", engine.all()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_an_item_briefed_before_the_start_opens_with_the_managers_brief() {
    let mut log = TestLog::new("briefed-before");
    let (engine_addr, engine) = scripted_engine().await;
    let manager =
        Arc::new(ScriptedManagerLlm::new().with(ManagerSituation::InboxItemBrief, MANAGER_BRIEF));
    let hub = Hub::start(engine_addr, Some(manager.clone())).await;
    hub.waiting_item("Fix the flaky upload test").await;
    hub.waiting_item("Rename the config key").await;
    let ids = hub.inbox_ids().await;

    // A first run of the mode briefs items 1 and 2; it is ended at once.
    let (status, body) = hub.start_mode("laptop").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    hub.written_brief(&ids[0]).await;
    hub.written_brief(&ids[1]).await;
    let (status, body) = hub.send(hub.client.delete(hub.url("/voice/inbox-mode"))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    eventually("the first call is hung up", || {
        !engine.of_type("hangup").is_empty()
    })
    .await;

    // The second run opens each item with the Manager's brief.
    let (status, body) = hub.start_mode("laptop").await;
    log.line(format!("second start: {status} {body}"));
    assert_eq!(status, StatusCode::CREATED, "{body}");
    eventually("the second call is prepared", || {
        engine.of_type("prepare").len() == 2
    })
    .await;
    let prepare = engine.of_type("prepare").remove(1);
    log.line(format!("prepare: {prepare}"));
    for item in prepare["items"].as_array().expect("items") {
        assert_eq!(item["brief_source"], "manager", "{item}");
        assert_eq!(item["brief"], MANAGER_BRIEF);
        assert!(
            !item["summary"].as_str().unwrap_or("").starts_with(NOT_BRIEFED),
            "{item}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_delete_ends_the_inbox_mode_at_once() {
    let mut log = TestLog::new("delete-ends");
    let (engine_addr, engine) = scripted_engine().await;
    let hub = Hub::start(engine_addr, None).await;
    hub.waiting_item("Fix the flaky upload test").await;
    hub.waiting_item("Rename the config key").await;
    let (status, body) = hub.start_mode("laptop").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let call = body["callId"].as_str().expect("callId").to_string();
    let _media = hub.media(&call, "laptop").await;
    engine.wait_for_type("answer").await;

    // A second start while the mode is on is refused: one inbox call at a time.
    let (status, body) = hub.start_mode("phone").await;
    log.line(format!("second start: {status} {body}"));
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["callId"], call.as_str());

    let (status, body) = hub.send(hub.client.delete(hub.url("/voice/inbox-mode"))).await;
    log.line(format!("delete: {status} {body}"));
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["callId"], call.as_str());
    let hangup = engine.wait_for_type("hangup").await;
    assert_eq!(hangup["reason"], "user_requested");

    // The mode is off once the call has ended: deleting again finds nothing
    // to end.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (status, _) = hub.send(hub.client.delete(hub.url("/voice/inbox-mode"))).await;
            if status == StatusCode::NOT_FOUND {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the mode is off after its call ended");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_with_no_manager_every_item_opens_from_its_summary() {
    let (engine_addr, engine) = scripted_engine().await;
    let hub = Hub::start(engine_addr, None).await;
    hub.waiting_item("Fix the flaky upload test").await;
    let ids = hub.inbox_ids().await;
    let (status, body) = hub.start_mode("laptop").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let prepare = engine.wait_for_type("prepare").await;
    let item = &prepare["items"][0];
    assert_eq!(item["brief_source"], "item_summary", "{item}");
    assert!(item["summary"].as_str().expect("summary").starts_with(NOT_BRIEFED));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (status, _) = hub.brief(&ids[0]).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no Manager wrote a brief");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_turning_the_mode_on_when_nothing_waits_is_refused() {
    let (engine_addr, engine) = scripted_engine().await;
    let hub = Hub::start(engine_addr, None).await;
    let (status, body) = hub.start_mode("laptop").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "nothing waits in the inbox");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(engine.all().is_empty(), "no call was opened on the engine");
    let (status, body) = hub.start_mode("").await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a surface is named: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_confirmed_verdicts_reach_the_manager_only_after_the_mode_ends() {
    let mut log = TestLog::new("relay-after-end");
    let (engine_addr, engine) = scripted_engine().await;
    let manager = Arc::new(
        ScriptedManagerLlm::new()
            .with(ManagerSituation::InboxItemBrief, MANAGER_BRIEF)
            .with(
                ManagerSituation::InboxVerdictRelay,
                "Relayed and journaled.",
            ),
    );
    let hub = Hub::start(engine_addr, Some(manager.clone())).await;
    for prompt in [
        "Fix the flaky upload test",
        "Rename the config key",
        "Bump the toolchain",
    ] {
        hub.waiting_item(prompt).await;
    }
    let items = hub.inbox_items().await;
    log.line(format!("items: {items:?}"));
    let (status, body) = hub.start_mode("laptop").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let call = body["callId"].as_str().expect("callId").to_string();
    let mut media = hub.media(&call, "laptop").await;
    engine.wait_for_type("answer").await;

    // Items 1 and 2 are done; the user confirms 1 and discards 2, mid-call.
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    let confirmed = hub.answer_verdict(&call, 1, "confirm").await;
    assert_eq!(confirmed["verdict"]["state"], "confirmed", "{confirmed}");
    hub.answer_verdict(&call, 2, "discard").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        relayed(&manager).is_empty(),
        "nothing is relayed while the mode is on"
    );

    // The mode ends: item 1's decision reaches the Manager, once.
    let (status, body) = hub.send(hub.client.delete(hub.url("/voice/inbox-mode"))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    eventually("item 1's decision is relayed", || {
        relayed(&manager).len() == 1
    })
    .await;
    let prompt = relayed(&manager).remove(0);
    log.line(format!("relay 1: {prompt}"));
    assert!(
        prompt.contains(items[0].0.as_str()),
        "it names item 1: {prompt}"
    );
    assert!(
        prompt.contains(items[0].1.as_str()),
        "it names item 1's session: {prompt}"
    );
    assert!(
        prompt.contains("Decision 1"),
        "it carries the decision: {prompt}"
    );
    assert!(
        !prompt.contains("Decision 2"),
        "a discarded verdict is not relayed: {prompt}"
    );

    // Item 3's verdict, written at the hang-up, is confirmed after the end:
    // relayed at once. Confirming item 1 again relays nothing more.
    hub.answer_verdict(&call, 3, "confirm").await;
    eventually("item 3's decision is relayed", || {
        relayed(&manager).len() == 2
    })
    .await;
    let prompt = relayed(&manager).remove(1);
    assert!(
        prompt.contains(items[2].0.as_str()) && prompt.contains("Decision 3"),
        "{prompt}"
    );
    hub.answer_verdict(&call, 1, "confirm").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(relayed(&manager).len(), 2, "each decision is relayed once");
}

/// A hub with a relaying Manager over three waiting items, its inbox call
/// started on `laptop` and answered: the items (id, session), the call id,
/// the surface's media socket and the Manager.
async fn relaying_call(
    engine_addr: SocketAddr,
    engine: &EngineLog,
) -> (
    Hub,
    Vec<(String, String)>,
    String,
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    Arc<ScriptedManagerLlm>,
) {
    let manager = Arc::new(
        ScriptedManagerLlm::new()
            .with(ManagerSituation::InboxItemBrief, MANAGER_BRIEF)
            .with(
                ManagerSituation::InboxVerdictRelay,
                "Relayed and journaled.",
            ),
    );
    let hub = Hub::start(engine_addr, Some(manager.clone())).await;
    for prompt in [
        "Fix the flaky upload test",
        "Rename the config key",
        "Bump the toolchain",
    ] {
        hub.waiting_item(prompt).await;
    }
    let items = hub.inbox_items().await;
    let (status, body) = hub.start_mode("laptop").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let call = body["callId"].as_str().expect("callId").to_string();
    let media = hub.media(&call, "laptop").await;
    engine.wait_for_type("answer").await;
    (hub, items, call, media, manager)
}

/// A delegated verdict is recorded as decided by the engine alone: the hub
/// has no sign the user delegated anything, and it never passed the read-back's
/// Undo window. So it is never relayed: not when the call ends, and not
/// after, when the user cannot confirm it either. Only the confirmed item 2
/// is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_a_delegated_verdict_is_never_relayed() {
    let mut log = TestLog::new("delegated-not-relayed");
    let (engine_addr, engine) = scripted_engine_with(EngineScript {
        delegated: vec![1, 3],
        ..EngineScript::default()
    })
    .await;
    let (hub, items, call, mut media, manager) = relaying_call(engine_addr, &engine).await;
    log.line(format!("items: {items:?}"));

    // Items 1 (delegated) and 2 are done; the user confirms 2.
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    hub.answer_verdict(&call, 2, "confirm").await;
    assert_eq!(hub.kept_verdict(&call, 1).await["state"], "delegated");

    // The mode ends; item 3's verdict, written at the hang-up, is delegated
    // too. Only item 2 reaches the Manager.
    let (status, body) = hub.send(hub.client.delete(hub.url("/voice/inbox-mode"))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    eventually("item 2's decision is relayed", || {
        relayed(&manager).len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let prompts = relayed(&manager);
    log.line(format!("relayed: {prompts:?}"));
    assert_eq!(
        prompts.len(),
        1,
        "only the confirmed verdict is relayed: {prompts:?}"
    );
    assert!(
        prompts[0].contains(items[1].0.as_str()) && prompts[0].contains("Decision 2"),
        "{}",
        prompts[0]
    );
    assert_eq!(hub.kept_verdict(&call, 3).await["state"], "delegated");

    // After the end a delegated verdict cannot be confirmed into a relay.
    for n in [1, 3] {
        let (status, body) = hub.try_answer_verdict(&call, n, "confirm").await;
        assert_eq!(status, StatusCode::CONFLICT, "verdict {n}: {body}");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let prompts = relayed(&manager);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(
        prompts.iter().all(|p| !p.contains("Decision 1") && !p.contains("Decision 3")),
        "a delegated decision is never relayed: {prompts:?}"
    );

    // Each delegated decision is kept as a record, so it is not lost
    // silently; the relayed one is not.
    eventually("both delegated decisions are recorded", || {
        hub.unrelayed().len() == 2
    })
    .await;
    let records = hub.unrelayed();
    log.line(format!("records: {records:?}"));
    for (record, (n, item)) in records.iter().zip([(1, &items[0]), (3, &items[2])]) {
        assert_eq!(record["callId"], call.as_str(), "{record}");
        assert_eq!(record["n"], n, "{record}");
        assert_eq!(record["itemId"], item.0.as_str(), "{record}");
        assert_eq!(record["sessionId"], item.1.as_str(), "{record}");
        assert_eq!(record["decision"], format!("Decision {n}"), "{record}");
        assert_eq!(record["reason"], "delegated", "{record}");
    }
}

/// A verdict the user answered keeps that answer: a later engine frame for
/// the same item neither turns a confirmed verdict back into one to confirm
/// (losing its relay) nor replaces its text, and a discarded one stays
/// discarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_a_later_engine_frame_does_not_overwrite_an_answered_verdict() {
    let mut log = TestLog::new("answered-verdict-kept");
    let (engine_addr, engine) = scripted_engine_with(EngineScript {
        rewrite_after_answer: true,
        ..EngineScript::default()
    })
    .await;
    let (hub, items, call, mut media, manager) = relaying_call(engine_addr, &engine).await;
    log.line(format!("items: {items:?}"));

    // Items 1 and 2 are done; the user confirms 1 and discards 2, and the
    // engine writes each of them again.
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    hub.answer_verdict(&call, 1, "confirm").await;
    hub.answer_verdict(&call, 2, "discard").await;
    eventually("the engine heard both answers", || {
        engine.of_type("verdict_answer").len() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let first = hub.kept_verdict(&call, 1).await;
    let second = hub.kept_verdict(&call, 2).await;
    log.line(format!("kept: {first} {second}"));
    assert_eq!(first["state"], "confirmed", "{first}");
    assert_eq!(first["text"], "Decision 1", "{first}");
    assert_eq!(second["state"], "discarded", "{second}");

    // The mode ends: the confirmed decision, as confirmed, reaches the Manager.
    let (status, body) = hub.send(hub.client.delete(hub.url("/voice/inbox-mode"))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    eventually("item 1's decision is relayed", || {
        relayed(&manager).len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let prompts = relayed(&manager);
    log.line(format!("relayed: {prompts:?}"));
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(
        prompts[0].contains(items[0].0.as_str()) && prompts[0].contains("Decision 1"),
        "{}",
        prompts[0]
    );
    assert!(!prompts[0].contains("Rewritten"), "{}", prompts[0]);
}

/// A decision confirmed on a hub with no Manager reaches no one: it is kept
/// as a record under the hub's state directory, with why, so it is not lost
/// silently.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_a_decision_no_manager_takes_is_recorded_in_the_state_dir() {
    let mut log = TestLog::new("unrelayed-recorded");
    let (engine_addr, engine) = scripted_engine().await;
    let hub = Hub::start(engine_addr, None).await;
    hub.waiting_item("Fix the flaky upload test").await;
    hub.waiting_item("Rename the config key").await;
    let items = hub.inbox_items().await;
    let (status, body) = hub.start_mode("laptop").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let call = body["callId"].as_str().expect("callId").to_string();
    let mut media = hub.media(&call, "laptop").await;
    engine.wait_for_type("answer").await;

    // Item 1 is done; the user confirms it, and the mode ends.
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    hub.answer_verdict(&call, 1, "confirm").await;
    let (status, body) = hub.send(hub.client.delete(hub.url("/voice/inbox-mode"))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    eventually("the unrelayed decision is recorded", || {
        hub.unrelayed().len() == 1
    })
    .await;
    let record = hub.unrelayed().remove(0);
    log.line(format!("record: {record}"));
    assert_eq!(record["callId"], call.as_str(), "{record}");
    assert_eq!(record["n"], 1, "{record}");
    assert_eq!(record["itemId"], items[0].0.as_str(), "{record}");
    assert_eq!(record["sessionId"], items[0].1.as_str(), "{record}");
    assert_eq!(record["decision"], "Decision 1", "{record}");
    assert!(
        record["reason"].as_str().is_some_and(|r| r.contains("no Manager")),
        "{record}"
    );
    assert!(record["at"].is_string(), "{record}");
}

/// A confirm names the revision of the verdict the user was shown. The engine
/// rewrote item 1's verdict after it was shown: confirming the first revision
/// is refused with the current verdict, nothing reaches the engine, and the
/// verdict still waits; confirming the current revision confirms its text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vcp_1f_a_confirm_of_a_rewritten_verdict_is_refused() {
    let mut log = TestLog::new("stale-confirm");
    let (engine_addr, engine) = scripted_engine_with(EngineScript {
        rewrite_before_answer: true,
        ..EngineScript::default()
    })
    .await;
    let (hub, _items, call, mut media, _manager) = relaying_call(engine_addr, &engine).await;

    // Item 1 is done: the engine writes its verdict, then rewrites it.
    media.send(Message::Binary(vec![0; 640])).await.expect("audio");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (status, body) = hub
                .send(hub.client.get(hub.url(&format!("/voice/calls/{call}/verdicts"))))
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let rewritten = body["verdicts"].as_array().is_some_and(|verdicts| {
                verdicts.iter().any(|v| v["n"] == 1 && v["text"] == "Revised 1")
            });
            if rewritten {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the engine rewrote verdict 1 in time");
    let kept = hub.kept_verdict(&call, 1).await;
    log.line(format!("kept: {kept}"));
    assert_eq!(kept["revision"], 2, "a rewrite is a new revision: {kept}");

    // The user confirms what they were shown first: refused.
    let (status, body) = hub.confirm_revision(&call, 1, 1).await;
    log.line(format!("stale confirm: {status} {body}"));
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["verdict"]["revision"], 2, "{body}");
    assert_eq!(body["verdict"]["text"], "Revised 1", "{body}");
    assert_eq!(body["verdict"]["state"], "to_confirm", "{body}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        engine.of_type("verdict_answer").is_empty(),
        "the engine heard nothing: {:?}",
        engine.of_type("verdict_answer")
    );
    assert_eq!(hub.kept_verdict(&call, 1).await["state"], "to_confirm");

    // The current revision is confirmed, with its text.
    let (status, body) = hub.confirm_revision(&call, 1, 2).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["verdict"]["state"], "confirmed", "{body}");
    assert_eq!(body["verdict"]["text"], "Revised 1", "{body}");
}
