// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The hub's bridge to the call engine (VCP-M1b,
//! `milestones/2026-11-27-Voice-Calls-In-Product.milestones.org`;
//! `specs/Voice-Channel.md`, "The call engine of the product's calls";
//! `specs/REST-Service/API.md` § Voice Input, TTS, and Calls).
//!
//! - **A call is relayed end to end.** A ringing call is prepared on the
//!   engine with its brief, and the engine's readiness reaches the ring
//!   stream. The answer is bound to the engine's call. The answering
//!   surface's media socket carries audio both ways, and the engine's events
//!   arrive on the call's event stream, in order, through the verdict and
//!   `done`. Hang-up reaches the engine as `user_requested`.
//! - **Nothing is captured before the answer**, and only the answering
//!   surface carries the audio: the engine is told `answer` only when that
//!   surface's media socket attaches, and another surface is refused.
//! - **A ring that ends unanswered** is hung up on the engine (`declined`).
//! - **A closed media socket** ends the call (`client_closed`).
//! - **An unreachable engine** leaves the ring ringing with
//!   `engineReady: false`, and an answered call ends at once as
//!   `engine_unavailable`.
//! - **The verdict is reviewed** (VCP-M1e; `specs/WebUI-PRD.md` WCALL-AREQ5;
//!   API.md `GET`/`POST /voice/calls/{callId}/verdicts`): the engine's
//!   written verdict is kept as `to_confirm`; confirming it, with its own
//!   text or an edited one, tells the engine once, and a second confirm is a
//!   no-op; discarding keeps its text; a decided verdict cannot be decided the
//!   other way. Each change reaches the call's event stream.
//! - **The call records outlive a restart** (VCP-M1e; `specs/Voice-Channel.md`
//!   § Records; API.md `GET /voice/call-records`): an answered urgent call and
//!   a declined call request are listed newest first, with the outcome, the
//!   surface, the call's end reason and its verdict's state, and a hub started
//!   again on the same database lists them as they were.
//! - **A confirmed verdict goes back to the call's origin** (`specs/Voice-
//!   Channel.md` § The Prepared Call; API.md `origin`): a call request or
//!   urgent call may name the conversation or session that raises it; on the
//!   user's confirm the hub posts the verdict, as confirmed, into an origin
//!   conversation as a Manager turn, once. A discarded verdict is not
//!   relayed. An origin conversation that does not exist, or an origin that
//!   names neither or both, is refused when the call is placed.
//!
//! # Mocks
//!
//! The call engine is scripted: a WebSocket server in this test that answers
//! as `PoC/voice-mode/conductor/engine_server.py` does and records every frame
//! the hub sends it. The real engine needs a GPU talker, the STT and the
//! thinking assistant. Its side of the protocol is tested against the real
//! conductor with its fake talker in
//! `PoC/voice-mode/conductor/tests/test_engine_server.py`. Here the hub's
//! relay is under test: what it sends the engine, and when. Everything else
//! is real: the server over real HTTP and WebSockets, SQLite, the real clock.

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode, VoiceCallServerConfig};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::{SinkExt as _, StreamExt as _};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-voice-engine-bridge");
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

/// What the scripted engine received, per connection, in order.
#[derive(Debug, Clone, PartialEq)]
enum Received {
    /// The path, and the `Authorization` header of the upgrade.
    Connected(String, Option<String>),
    Text(Value),
    Binary(usize),
    Closed,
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

    fn texts(&self) -> Vec<Value> {
        self.all()
            .into_iter()
            .filter_map(|item| match item {
                Received::Text(value) => Some(value),
                _ => None,
            })
            .collect()
    }

    async fn wait_for(&self, what: &str, test: impl Fn(&[Received]) -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if test(&self.all()) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the engine never saw {what}: {:?}", self.all()));
    }
}

fn of_type(value: &Value, kind: &str) -> bool {
    value.get("type").and_then(Value::as_str) == Some(kind)
}

/// How the scripted engine behaves.
#[derive(Clone, Copy, PartialEq)]
enum Script {
    /// As the conductor does (below).
    Normal,
    /// Ready, then the engine goes away (a restart, a crash): the socket
    /// closes right after `warming` ready, before any answer.
    CloseAfterReady,
    /// As the conductor does after an answer (`call_server.py`): a hang-up
    /// gets `ended` and the written verdict (`state`, the engine's own field),
    /// and the socket stays open for the hub's `verdict_answer`.
    KeepsOpenAfterVerdict,
    /// As `KeepsOpenAfterVerdict`, the verdict carrying the assistant's
    /// confidence and the turns it cites (`call_server.py`'s verdict frame).
    ConfidentVerdict,
    /// As `ConfidentVerdict`, for a call prepared as delegated whose verdict
    /// records a decision (`delegated: true`).
    DelegatedVerdict,
}

impl Script {
    /// Whether the engine keeps the socket open after the verdict, for the
    /// hub's `verdict_answer`.
    fn keeps_open(self) -> bool {
        matches!(
            self,
            Script::KeepsOpenAfterVerdict | Script::ConfidentVerdict | Script::DelegatedVerdict
        )
    }

    /// The written verdict the engine sends after a hang-up.
    fn verdict(self) -> Value {
        let mut verdict = json!({ "type": "verdict", "n": null, "state": "written", "text": "# Verdict\n\nHold the branch.\n" });
        match self {
            Script::ConfidentVerdict => {
                verdict["confidence"] = json!({ "level": "low", "turns": [2, 4] });
                verdict["delegated"] = json!(false);
            }
            Script::DelegatedVerdict => {
                verdict["confidence"] = json!({ "level": "high", "turns": [3] });
                verdict["delegated"] = json!(true);
            }
            _ => {}
        }
        verdict
    }
}

/// The scripted engine (module docs): per connection, `warming` preparing
/// then ready after `prepare`; on `answer`, the opening (state, transcript,
/// three 20 ms frames of 24 kHz audio); on `hangup` after an answer,
/// `ended` with its reason, a verdict and `done`; before one, `done`.
async fn scripted_engine() -> (SocketAddr, EngineLog) {
    scripted_engine_with(Script::Normal).await
}

async fn scripted_engine_with(script: Script) -> (SocketAddr, EngineLog) {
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
            tokio::spawn(async move {
                let path = Arc::new(Mutex::new((String::new(), None::<String>)));
                let seen = Arc::clone(&path);
                use tokio_tungstenite::tungstenite::handshake::server::{
                    ErrorResponse, Request, Response,
                };
                // The signature is tungstenite's `Callback` trait's
                // (https://docs.rs/tungstenite/0.23/tungstenite/handshake/server/trait.Callback.html),
                // whose error is the HTTP response it would send; it cannot be boxed here.
                #[allow(clippy::result_large_err)]
                let callback = move |request: &Request,
                                     response: Response|
                      -> Result<Response, ErrorResponse> {
                    let authorization = request
                        .headers()
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    *seen.lock().expect("path") = (request.uri().path().to_string(), authorization);
                    Ok(response)
                };
                let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, callback).await
                else {
                    return;
                };
                let (path, authorization) = path.lock().expect("path").clone();
                log.push(Received::Connected(path, authorization));
                let mut answered = false;
                while let Some(Ok(message)) = socket.next().await {
                    match message {
                        Message::Text(text) => {
                            let value: Value =
                                serde_json::from_str(&text).expect("JSON from the hub");
                            log.push(Received::Text(value.clone()));
                            let reply: Vec<Message> = match value["type"].as_str() {
                                Some("prepare") => vec![
                                    Message::Text(json!({ "type": "warming", "state": "preparing", "talker": "minicpm" }).to_string()),
                                    Message::Text(json!({ "type": "warming", "state": "ready", "opening": "ready", "talker": "cascade", "secs": 0.1 }).to_string()),
                                ],
                                Some("answer") => {
                                    answered = true;
                                    vec![
                                        Message::Text(json!({ "type": "state", "state": "connected" }).to_string()),
                                        Message::Text(json!({ "type": "transcript", "role": "assistant", "turn": 0, "kind": "opening", "text": "This is Harbor." }).to_string()),
                                        Message::Text(json!({ "type": "brain", "turn": 0, "state": "asked", "question": "What failed?" }).to_string()),
                                        Message::Binary(vec![0; 960]),
                                        Message::Binary(vec![0; 960]),
                                        Message::Binary(vec![0; 960]),
                                    ]
                                }
                                Some("ping") => vec![Message::Text(json!({ "type": "pong", "id": value["id"], "t": value["t"] }).to_string())],
                                Some("hangup") if answered && script.keeps_open() => vec![
                                    Message::Text(json!({ "type": "ended", "reason": value["reason"] }).to_string()),
                                    Message::Text(script.verdict().to_string()),
                                ],
                                Some("hangup") if answered => vec![
                                    Message::Text(json!({ "type": "ended", "reason": value["reason"] }).to_string()),
                                    Message::Text(json!({ "type": "verdict", "n": null, "status": "written", "text": "# Verdict\n\nStop it.\n" }).to_string()),
                                    Message::Text(json!({ "type": "done" }).to_string()),
                                ],
                                Some("hangup") => vec![Message::Text(json!({ "type": "done" }).to_string())],
                                _ => vec![],
                            };
                            for message in reply {
                                if socket.send(message).await.is_err() {
                                    return;
                                }
                            }
                            if script == Script::CloseAfterReady && value["type"] == "prepare" {
                                let _ = socket.close(None).await;
                                log.push(Received::Closed);
                                return;
                            }
                            if value["type"] == "hangup" && !script.keeps_open() {
                                let _ = socket.close(None).await;
                            }
                        }
                        Message::Binary(pcm) => log.push(Received::Binary(pcm.len())),
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
                log.push(Received::Closed);
            });
        }
    });
    (addr, log)
}

#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

struct Frames {
    response: reqwest::Response,
    buffer: String,
}

impl Frames {
    async fn open(client: &reqwest::Client, url: String) -> Self {
        let response = client.get(url).send().await.expect("stream");
        assert_eq!(response.status(), StatusCode::OK, "the stream opens");
        Self {
            response,
            buffer: String::new(),
        }
    }

    async fn next(&mut self, limit: Duration) -> Frame {
        tokio::time::timeout(limit, async {
            loop {
                if let Some(end) = self.buffer.find("\n\n") {
                    let block = self.buffer[..end].to_string();
                    self.buffer.drain(..end + 2);
                    let mut event = String::new();
                    let mut data = String::new();
                    for line in block.lines() {
                        if let Some(value) = line.strip_prefix("event:") {
                            event = value.trim().to_string();
                        } else if let Some(value) = line.strip_prefix("data:") {
                            data.push_str(value.trim());
                        }
                    }
                    if event.is_empty() {
                        continue;
                    }
                    return Frame {
                        event,
                        data: serde_json::from_str(&data).expect("a JSON frame"),
                    };
                }
                let chunk =
                    self.response.chunk().await.expect("bytes").expect("the stream stays open");
                self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
            }
        })
        .await
        .expect("a frame in time")
    }

    /// The next frame named `event`, skipping others.
    async fn until(&mut self, event: &str) -> Frame {
        loop {
            let frame = self.next(Duration::from_secs(10)).await;
            if frame.event == event {
                return frame;
            }
        }
    }
}

struct Hub {
    harness: RestHarness,
    client: reqwest::Client,
}

impl Hub {
    async fn start(engine_url: &str) -> Self {
        Self::start_on(engine_url, None).await
    }

    /// A hub on `database`, which another hub may have used before: a restart.
    async fn start_on(engine_url: &str, database: Option<Arc<ah_local_db::Database>>) -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            voice_call: VoiceCallServerConfig {
                engine_token: Some("engine-test-token".into()),
                ..VoiceCallServerConfig::with_ring_timeout(Duration::from_secs(45))
                    .with_engine_url(engine_url)
            },
            ..ServerConfig::default()
        };
        let controller = Arc::new(TestTaskController::new());
        let harness = match database {
            Some(database) => {
                RestHarness::start_with_config_and_database(controller, config, database).await
            }
            None => RestHarness::start_with_config(controller, config).await,
        };
        Self {
            harness,
            client: reqwest::Client::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.harness.rest_url)
    }

    fn ws_url(&self, path: &str) -> String {
        self.url(path).replacen("http://", "ws://", 1)
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let response = self.client.get(self.url(path)).send().await.expect("get");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    /// The urgent call `ring` answered on `surface`, its media attached and the
    /// engine told `answer`; the media socket is returned so it stays open.
    async fn answered_ring(
        &self,
        engine: &EngineLog,
        surface: &str,
        ring: &str,
    ) -> (
        String,
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) {
        engine
            .wait_for("prepare", |items| {
                items
                    .iter()
                    .any(|item| matches!(item, Received::Text(v) if of_type(v, "prepare")))
            })
            .await;
        let call = self.answer(ring, surface).await;
        let (media, _) = tokio_tungstenite::connect_async(
            self.ws_url(&format!("/voice/calls/{call}/media?surface={surface}")),
        )
        .await
        .expect("the answering surface connects");
        engine
            .wait_for("answer", |items| {
                items
                    .iter()
                    .any(|item| matches!(item, Received::Text(v) if of_type(v, "answer")))
            })
            .await;
        (call, media)
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self.client.post(self.url(path)).json(&body).send().await.expect("post");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn urgent_call(&self) -> String {
        let (status, body) = self.post("/manager/urgent-calls", urgent_call_body()).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["callId"].as_str().expect("ring id").to_string()
    }

    /// A Manager conversation started by the operator: its id.
    async fn conversation(&self) -> String {
        let (status, body) = self
            .post(
                "/manager/conversations",
                json!({ "message": "Should the force-push to dev go ahead?" }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().expect("conversation id").to_string()
    }

    /// The conversation's Manager turns that carry `text`.
    async fn manager_turns_with(&self, conversation: &str, text: &str) -> Vec<Value> {
        let (status, body) =
            self.get(&format!("/manager/conversations/{conversation}/turns")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["items"]
            .as_array()
            .expect("turns")
            .iter()
            .filter(|turn| {
                turn["author"] == "manager"
                    && turn["text"].as_str().is_some_and(|t| t.contains(text))
            })
            .cloned()
            .collect()
    }

    async fn answer(&self, ring: &str, surface: &str) -> String {
        let (status, body) = self
            .post(
                &format!("/manager/urgent-calls/{ring}/respond"),
                json!({ "response": "answer", "surface": { "id": surface, "label": surface } }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["callId"].as_str().expect("call id").to_string()
    }
}

/// The body of the urgent call the tests place.
fn urgent_call_body() -> Value {
    json!({
        "title": "A force-push to dev",
        "reason": "irreversible_soon",
        "urgency": "critical",
        "whyNow": "It starts in ten minutes.",
        "situation": "A session is about to force-push dev.",
        "questions": ["Stop it?"],
        "brief": "# Call brief: A force-push to dev\n",
        "summary": "A force-push to dev in ten minutes; stop it?",
        "identifiers": ["dev", "force-push", " "],
    })
}

#[tokio::test]
async fn a_call_is_relayed_from_its_ring_to_its_verdict() {
    let mut log = TestLog::new("relayed");
    let (engine_addr, engine) = scripted_engine().await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let mut rings = Frames::open(&hub.client, hub.url("/voice/rings/events")).await;

    let ring = hub.urgent_call().await;
    assert_eq!(
        rings.next(Duration::from_secs(5)).await.event,
        "ring_started"
    );
    // Prepared on the engine with its brief; the readiness reaches the ring.
    let updated = rings.until("ring_updated").await;
    assert_eq!(updated.data["ring"]["ringId"], ring.as_str());
    assert_eq!(updated.data["ring"]["engineReady"], true);
    assert_eq!(
        updated.data["ring"]["openingReady"], true,
        "the opening was prepared while it rang"
    );
    let received = engine.all();
    assert_eq!(
        received[0],
        Received::Connected(
            format!("/engine/calls/{ring}"),
            Some("Bearer engine-test-token".into())
        ),
        "the hub connects to the ring's call, with its token"
    );
    let prepare = &engine.texts()[0];
    assert!(of_type(prepare, "prepare"), "{prepare}");
    assert_eq!(prepare["kind"], "urgent");
    assert_eq!(prepare["title"], "A force-push to dev");
    assert_eq!(prepare["why_now"], "It starts in ten minutes.");
    assert_eq!(prepare["brief"], "# Call brief: A force-push to dev\n");
    assert_eq!(prepare["questions"], json!(["Stop it?"]));
    assert_eq!(
        prepare["summary"],
        "A force-push to dev in ten minutes; stop it?"
    );
    assert_eq!(
        prepare["identifiers"],
        json!(["dev", "force-push"]),
        "blank identifiers are dropped"
    );
    assert_eq!(
        prepare["record"],
        json!({ "keep_audio": false }),
        "a product call keeps no audio yet"
    );

    // The answer opens the call; the engine is not told yet.
    let call = hub.answer(&ring, "phone").await;
    let mut events =
        Frames::open(&hub.client, hub.url(&format!("/voice/calls/{call}/events"))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !engine.texts().iter().any(|value| of_type(value, "answer")),
        "no answer before the media attaches"
    );

    // Only the answering surface carries the audio.
    let refused = tokio_tungstenite::connect_async(
        hub.ws_url(&format!("/voice/calls/{call}/media?surface=desk")),
    )
    .await;
    assert!(refused.is_err(), "another surface is refused");
    let (mut media, _) = tokio_tungstenite::connect_async(
        hub.ws_url(&format!("/voice/calls/{call}/media?surface=phone")),
    )
    .await
    .expect("the answering surface connects");
    engine
        .wait_for("answer", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "answer")))
        })
        .await;

    // The engine's audio reaches the surface, the surface's the engine.
    let mut heard = 0;
    while heard < 3 {
        match tokio::time::timeout(Duration::from_secs(5), media.next())
            .await
            .expect("audio in time")
        {
            Some(Ok(Message::Binary(pcm))) => {
                assert_eq!(pcm.len(), 960);
                heard += 1;
            }
            Some(Ok(_)) => {}
            other => panic!("the media socket ended: {other:?}"),
        }
    }
    media.send(Message::Binary(vec![0; 640])).await.expect("mic audio");
    media
        .send(Message::Text(
            json!({ "type": "ping", "id": 7, "t": 1.5 }).to_string(),
        ))
        .await
        .expect("ping");
    media
        .send(Message::Text(json!({ "type": "answer" }).to_string()))
        .await
        .expect("a stray control frame");
    engine
        .wait_for("the microphone's audio", |items| {
            items.contains(&Received::Binary(640))
        })
        .await;
    let pong = loop {
        match tokio::time::timeout(Duration::from_secs(5), media.next())
            .await
            .expect("pong in time")
        {
            Some(Ok(Message::Text(text))) => {
                break serde_json::from_str::<Value>(&text).expect("json");
            }
            Some(Ok(_)) => {}
            other => panic!("the media socket ended: {other:?}"),
        }
    };
    assert_eq!(pong, json!({ "type": "pong", "id": 7, "t": 1.5 }));
    let answers = engine.texts().iter().filter(|value| of_type(value, "answer")).count();
    assert_eq!(
        answers, 1,
        "a surface's control frames never reach the engine"
    );

    // Nothing reached the engine as audio before its answer.
    let all = engine.all();
    let answer_at = all
        .iter()
        .position(|item| matches!(item, Received::Text(v) if of_type(v, "answer")))
        .expect("answered");
    assert!(all[..answer_at].iter().all(|item| !matches!(item, Received::Binary(_))));

    // Hang up: the engine's end, the verdict and done, in order.
    let (status, body) = hub.post(&format!("/voice/calls/{call}/hangup"), json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let mut names = Vec::new();
    loop {
        let frame = events.next(Duration::from_secs(10)).await;
        log.line(format!("{} {}", frame.event, frame.data));
        names.push(frame.event.clone());
        if frame.event == "ended" {
            assert_eq!(frame.data["reason"], "user_requested");
        }
        if frame.event == "verdict" {
            assert_eq!(frame.data["text"], "# Verdict\n\nStop it.\n");
        }
        if frame.event == "timing" {
            // The hub's own measure (call-demo question 17, A2).
            assert_eq!(frame.data["what"], "first_audio");
            assert_eq!(frame.data["turn"], 0);
            assert_eq!(frame.data["prepared"], true);
            let secs = frame.data["secs"].as_f64().expect("secs");
            assert!(
                (0.0..10.0).contains(&secs),
                "answer to first audio: {secs} s"
            );
        }
        if frame.event == "done" {
            break;
        }
    }
    assert_eq!(
        names,
        [
            "state",
            "transcript",
            "assistant",
            "timing",
            "ended",
            "verdict",
            "done"
        ]
    );
    let hangup = engine
        .texts()
        .into_iter()
        .find(|value| of_type(value, "hangup"))
        .expect("hung up");
    assert_eq!(hangup["reason"], "user_requested");

    // A late subscriber gets the whole call, and the stream ends.
    let mut late = Frames::open(&hub.client, hub.url(&format!("/voice/calls/{call}/events"))).await;
    assert_eq!(late.next(Duration::from_secs(5)).await.event, "state");
    assert_eq!(late.until("done").await.event, "done");
}

#[tokio::test]
async fn an_unanswered_ring_is_hung_up_on_the_engine() {
    let (engine_addr, engine) = scripted_engine().await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let ring = hub.urgent_call().await;
    engine
        .wait_for("prepare", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "prepare")))
        })
        .await;
    let (status, _) = hub
        .post(
            &format!("/manager/urgent-calls/{ring}/respond"),
            json!({ "response": "decline", "surface": { "id": "desk", "label": "Desk" } }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    engine
        .wait_for("the hang-up", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "hangup")))
        })
        .await;
    let hangup = engine
        .texts()
        .into_iter()
        .find(|value| of_type(value, "hangup"))
        .expect("hung up");
    assert_eq!(hangup["reason"], "declined");
    assert!(!engine.texts().iter().any(|value| of_type(value, "answer")));
    assert!(
        !engine.all().iter().any(|item| matches!(item, Received::Binary(_))),
        "nothing was captured"
    );
}

#[tokio::test]
async fn a_closed_media_socket_ends_the_call() {
    let (engine_addr, engine) = scripted_engine().await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let ring = hub.urgent_call().await;
    engine
        .wait_for("prepare", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "prepare")))
        })
        .await;
    let call = hub.answer(&ring, "phone").await;
    let (mut media, _) = tokio_tungstenite::connect_async(
        hub.ws_url(&format!("/voice/calls/{call}/media?surface=phone")),
    )
    .await
    .expect("connects");
    engine
        .wait_for("answer", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "answer")))
        })
        .await;
    media.close(None).await.expect("closes");
    engine
        .wait_for("the hang-up", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "hangup")))
        })
        .await;
    let hangup = engine
        .texts()
        .into_iter()
        .find(|value| of_type(value, "hangup"))
        .expect("hung up");
    assert_eq!(hangup["reason"], "client_closed");
    // A second media socket is refused: the audio was connected once.
    let again = tokio_tungstenite::connect_async(
        hub.ws_url(&format!("/voice/calls/{call}/media?surface=phone")),
    )
    .await;
    assert!(again.is_err(), "the call's audio connects once");
}

#[tokio::test]
async fn an_unreachable_engine_leaves_the_ring_unready_and_ends_an_answered_call() {
    // A port nothing listens on.
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind")
        .local_addr()
        .expect("addr");
    let hub = Hub::start(&format!("ws://{closed}/engine")).await;
    let ring = hub.urgent_call().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let rings = hub
        .client
        .get(hub.url("/voice/rings"))
        .send()
        .await
        .expect("rings")
        .json::<Value>()
        .await
        .expect("json");
    assert_eq!(rings["rings"][0]["ringId"], ring.as_str(), "it still rings");
    assert_eq!(rings["rings"][0]["engineReady"], false);
    let call = hub.answer(&ring, "phone").await;
    let mut events =
        Frames::open(&hub.client, hub.url(&format!("/voice/calls/{call}/events"))).await;
    let ended = events.next(Duration::from_secs(10)).await;
    assert_eq!(ended.event, "ended");
    assert_eq!(ended.data["reason"], "engine_unavailable");
    assert_eq!(events.next(Duration::from_secs(5)).await.event, "done");
}

#[tokio::test]
async fn an_engine_that_goes_away_while_it_rings_unreadies_the_ring_and_ends_its_answer() {
    let (engine_addr, engine) = scripted_engine_with(Script::CloseAfterReady).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let mut rings = Frames::open(&hub.client, hub.url("/voice/rings/events")).await;
    let ring = hub.urgent_call().await;
    assert_eq!(
        rings.next(Duration::from_secs(5)).await.event,
        "ring_started"
    );
    let ready = rings.until("ring_updated").await;
    assert_eq!(ready.data["ring"]["engineReady"], true);
    engine.wait_for("the close", |items| items.contains(&Received::Closed)).await;
    // The engine is gone: the ring still rings, and says it cannot be taken.
    let unready = rings.until("ring_updated").await;
    assert_eq!(unready.data["ring"]["ringId"], ring.as_str());
    assert_eq!(unready.data["ring"]["engineReady"], false);
    assert_eq!(
        unready.data["ring"]["openingReady"], false,
        "no opening without an engine"
    );
    // An answer anyway ends its call at once, and its audio is refused.
    let call = hub.answer(&ring, "phone").await;
    let mut events =
        Frames::open(&hub.client, hub.url(&format!("/voice/calls/{call}/events"))).await;
    let ended = events.next(Duration::from_secs(10)).await;
    assert_eq!(ended.event, "ended");
    assert_eq!(ended.data["reason"], "engine_unavailable");
    assert_eq!(events.next(Duration::from_secs(5)).await.event, "done");
    let media = tokio_tungstenite::connect_async(
        hub.ws_url(&format!("/voice/calls/{call}/media?surface=phone")),
    )
    .await;
    assert!(media.is_err(), "a call that is over carries no audio");
}

/// The engine's `verdict_answer` frames, in order.
fn verdict_answers(engine: &EngineLog) -> Vec<Value> {
    engine
        .texts()
        .into_iter()
        .filter(|value| of_type(value, "verdict_answer"))
        .collect()
}

/// An answered call hung up on the engine that keeps its socket open, with its
/// written verdict on the call's stream: the call and its event stream.
async fn a_hung_up_call_with_its_verdict(
    hub: &Hub,
    engine: &EngineLog,
) -> (String, Frames, impl Sized) {
    let ring = hub.urgent_call().await;
    a_hung_up_ring_with_its_verdict(hub, engine, &ring).await
}

/// The urgent call `ring`, answered and hung up, with its written verdict, as
/// [`a_hung_up_call_with_its_verdict`].
async fn a_hung_up_ring_with_its_verdict(
    hub: &Hub,
    engine: &EngineLog,
    ring: &str,
) -> (String, Frames, impl Sized) {
    let (call, media) = hub.answered_ring(engine, "phone", ring).await;
    let mut events =
        Frames::open(&hub.client, hub.url(&format!("/voice/calls/{call}/events"))).await;
    let (status, body) = hub.post(&format!("/voice/calls/{call}/hangup"), json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let verdict = events.until("verdict").await;
    assert_eq!(
        verdict.data,
        json!({ "n": 1, "state": "to_confirm", "text": "# Verdict\n\nHold the branch.\n", "revision": 1 }),
        "the written verdict is kept to confirm, numbered 1 for a plain call"
    );
    (call, events, media)
}

#[tokio::test]
async fn vcp_1e_a_verdict_is_kept_and_confirmed_once() {
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let (call, mut events, _media) = a_hung_up_call_with_its_verdict(&hub, &engine).await;

    let (status, body) = hub.get(&format!("/voice/calls/{call}/verdicts")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "verdicts": [{ "n": 1, "state": "to_confirm", "text": "# Verdict\n\nHold the branch.\n", "revision": 1 }] })
    );

    // Confirm: the verdict is confirmed, the engine told once, the stream updated.
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "confirm" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["verdict"]["state"], "confirmed");
    assert_eq!(body["verdict"]["text"], "# Verdict\n\nHold the branch.\n");
    let changed = events.until("verdict").await;
    assert_eq!(changed.data["state"], "confirmed");
    engine
        .wait_for("verdict_answer", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "verdict_answer")))
        })
        .await;
    assert_eq!(
        verdict_answers(&engine),
        [json!({ "type": "verdict_answer", "n": null, "action": "confirm" })],
        "the engine gets the answer under its own number"
    );

    // A second confirm is a no-op: the engine is not told again.
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "confirm" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["verdict"]["state"], "confirmed");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        verdict_answers(&engine).len(),
        1,
        "confirming twice relays once"
    );

    // A confirmed verdict cannot then be discarded.
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "discard" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (_, body) = hub.get(&format!("/voice/calls/{call}/verdicts")).await;
    assert_eq!(body["verdicts"][0]["state"], "confirmed");
}

#[tokio::test]
async fn vcp_1e_an_edited_verdict_is_confirmed_with_its_text() {
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let (call, _events, _media) = a_hung_up_call_with_its_verdict(&hub, &engine).await;
    let edited = "# Verdict\n\nHold the branch until Monday.\n";
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "confirm", "text": edited }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["verdict"]["state"], "confirmed");
    assert_eq!(body["verdict"]["text"], edited);
    engine
        .wait_for("verdict_answer", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "verdict_answer")))
        })
        .await;
    assert_eq!(
        verdict_answers(&engine),
        [json!({ "type": "verdict_answer", "n": null, "action": "confirm", "text": edited })]
    );
}

#[tokio::test]
async fn vcp_1e_a_discarded_verdict_keeps_its_record() {
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let (call, mut events, _media) = a_hung_up_call_with_its_verdict(&hub, &engine).await;
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "discard" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["verdict"]["state"], "discarded");
    assert_eq!(
        body["verdict"]["text"], "# Verdict\n\nHold the branch.\n",
        "Discard keeps the record"
    );
    assert_eq!(events.until("verdict").await.data["state"], "discarded");
    engine
        .wait_for("verdict_answer", |items| {
            items
                .iter()
                .any(|item| matches!(item, Received::Text(v) if of_type(v, "verdict_answer")))
        })
        .await;
    assert_eq!(
        verdict_answers(&engine),
        [json!({ "type": "verdict_answer", "n": null, "action": "discard" })]
    );
    // A discarded verdict cannot then be confirmed.
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "confirm" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn vcp_1e_an_unknown_call_or_verdict_is_not_found() {
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let (status, _) = hub.get("/voice/calls/no-such-call/verdicts").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (call, _events, _media) = a_hung_up_call_with_its_verdict(&hub, &engine).await;
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/2"),
            json!({ "action": "confirm" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "approve" }),
        )
        .await;
    assert!(
        status.is_client_error(),
        "an action other than confirm or discard is refused: {status}"
    );
}

/// Places the tests' urgent call with `origin`: the response.
async fn urgent_call_from(hub: &Hub, origin: Value) -> (StatusCode, Value) {
    let mut body = urgent_call_body();
    body["origin"] = origin;
    hub.post("/manager/urgent-calls", body).await
}

#[tokio::test]
async fn vcp_1e_a_confirmed_verdict_is_posted_to_its_origin_conversation() {
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let conversation = hub.conversation().await;
    let (status, body) = urgent_call_from(&hub, json!({ "conversation": conversation })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let ring = body["callId"].as_str().expect("ring id").to_string();
    let (call, _events, _media) = a_hung_up_ring_with_its_verdict(&hub, &engine, &ring).await;
    assert!(
        hub.manager_turns_with(&conversation, "Hold the branch").await.is_empty(),
        "nothing is relayed before the user confirms"
    );

    // Confirmed with an edit: the edited verdict is posted once, as a Manager turn.
    let edited = "# Verdict\n\nHold the branch until Monday.\n";
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "confirm", "text": edited }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let turns = hub.manager_turns_with(&conversation, "Hold the branch until Monday.").await;
    assert_eq!(
        turns.len(),
        1,
        "the confirmed verdict is posted to its origin: {turns:?}"
    );
    let text = turns[0]["text"].as_str().expect("text");
    assert!(
        text.contains("A force-push to dev"),
        "the turn names the call: {text}"
    );
    assert!(
        text.contains("confirmed"),
        "the turn says the user confirmed it: {text}"
    );

    // A second confirm is a no-op: nothing is posted again.
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "confirm" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        hub.manager_turns_with(&conversation, "Hold the branch").await.len(),
        1,
        "confirming twice relays once"
    );
}

#[tokio::test]
async fn vcp_1e_a_discarded_verdict_is_not_posted_to_its_origin() {
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let conversation = hub.conversation().await;
    let (status, body) = urgent_call_from(&hub, json!({ "conversation": conversation })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let ring = body["callId"].as_str().expect("ring id").to_string();
    let (call, _events, _media) = a_hung_up_ring_with_its_verdict(&hub, &engine, &ring).await;
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "discard" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        hub.manager_turns_with(&conversation, "Hold the branch").await.is_empty(),
        "a discarded verdict relays nothing"
    );
}

#[tokio::test]
async fn vcp_1e_a_call_names_one_origin_that_exists() {
    let (engine_addr, _engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    for origin in [
        json!({ "conversation": "conv_no_such_conversation" }),
        json!({ "conversation": " " }),
        json!({}),
        json!({ "conversation": "a", "session": "b" }),
    ] {
        let (status, body) = urgent_call_from(&hub, origin.clone()).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "origin {origin} is refused: {body}"
        );
    }
    let (status, body) = hub
        .post(
            "/manager/call-requests",
            json!({
                "title": "A force-push to dev",
                "situation": "A session is about to force-push dev.",
                "origin": { "conversation": "conv_no_such_conversation" },
            }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a call request's origin too: {body}"
    );
    // A session origin, and a conversation that exists, are taken.
    let (status, body) = urgent_call_from(&hub, json!({ "session": "01JSESSION" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let conversation = hub.conversation().await;
    let (status, body) = hub
        .post(
            "/manager/call-requests",
            json!({
                "title": "A force-push to dev",
                "situation": "A session is about to force-push dev.",
                "origin": { "conversation": conversation },
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// The verdict an engine of `script` writes for a hung-up urgent call, as the
/// call's stream gives it, with the call's id.
async fn the_written_verdict(script: Script) -> (Hub, EngineLog, String, Frame, impl Sized) {
    let (engine_addr, engine) = scripted_engine_with(script).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let ring = hub.urgent_call().await;
    let (call, media) = hub.answered_ring(&engine, "phone", &ring).await;
    let mut events =
        Frames::open(&hub.client, hub.url(&format!("/voice/calls/{call}/events"))).await;
    let (status, body) = hub.post(&format!("/voice/calls/{call}/hangup"), json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let verdict = events.until("verdict").await;
    (hub, engine, call, verdict, media)
}

#[tokio::test]
async fn vcp_1e_a_verdict_carries_the_assistants_confidence_and_its_turns() {
    let (hub, _engine, call, verdict, _media) = the_written_verdict(Script::ConfidentVerdict).await;
    let expected = json!({
        "n": 1,
        "state": "to_confirm",
        "text": "# Verdict\n\nHold the branch.\n",
        "confidence": { "level": "low", "turns": [2, 4] },
        "revision": 1,
    });
    assert_eq!(
        verdict.data, expected,
        "the stream's verdict carries the confidence and its turns"
    );
    let (status, body) = hub.get(&format!("/voice/calls/{call}/verdicts")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["verdicts"][0], expected,
        "and so does the verdicts route"
    );
}

#[tokio::test]
async fn vcp_1e_a_delegated_decision_is_recorded_as_decided() {
    let (hub, engine, call, verdict, _media) = the_written_verdict(Script::DelegatedVerdict).await;
    assert_eq!(verdict.data["state"], "delegated", "{}", verdict.data);
    assert_eq!(
        verdict.data["confidence"],
        json!({ "level": "high", "turns": [3] })
    );
    for action in ["confirm", "discard"] {
        let (status, body) = hub
            .post(
                &format!("/voice/calls/{call}/verdicts/1"),
                json!({ "action": action }),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "a decision recorded as made is not {action}ed: {body}"
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        verdict_answers(&engine).is_empty(),
        "the engine is told nothing"
    );
}

/// A call's verdict that waits to be confirmed is an inbox item
/// (`specs/Inbox-Prioritization.md` § Inbox Items, `call_verdict`;
/// `specs/REST-Service/API.md` § Inbox): `verdict:<callId>`, no session (no
/// session raised the call), with its `call` block, "Call verdict · <title>",
/// and it leaves the inbox once the verdict is confirmed.
#[tokio::test]
async fn vcp_1e_a_verdict_to_confirm_is_an_inbox_item() {
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let (call, _events, _media) = a_hung_up_call_with_its_verdict(&hub, &engine).await;

    let (status, inbox) = hub.get("/inbox").await;
    assert_eq!(status, StatusCode::OK, "{inbox}");
    let items = inbox["items"].as_array().expect("items");
    let item = items
        .iter()
        .find(|item| item["kind"] == "call_verdict")
        .unwrap_or_else(|| panic!("the verdict is listed: {inbox}"));
    assert_eq!(item["id"], format!("verdict:{call}"));
    assert_eq!(
        item["call"],
        json!({ "callId": call, "n": 1, "title": "A force-push to dev" })
    );
    assert!(
        item.get("session").is_none(),
        "no session raised the call: {item}"
    );
    assert!(
        item["explanation"]
            .as_str()
            .is_some_and(|text| text.starts_with("Call verdict · A force-push to dev")),
        "{item}"
    );

    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "confirm" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, inbox) = hub.get("/inbox").await;
    assert!(
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .all(|item| item["kind"] != "call_verdict"),
        "a confirmed verdict leaves the inbox: {inbox}"
    );
}

/// The hub's call records, until `done` says they are complete or 20 s pass.
async fn call_records_until(hub: &Hub, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (status, body) = hub.get("/voice/call-records").await;
        let records = body["records"].as_array().cloned().unwrap_or_default();
        if status == StatusCode::OK && done(&records) {
            return records;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the call records never settled: {status} {body}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn vcp_1e_call_records_outlive_a_restart() {
    let mut log = TestLog::new("vcp_1e_call_records_outlive_a_restart");
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let engine_url = format!("ws://{engine_addr}/engine");
    let dir = tempfile::tempdir().expect("a database directory");
    let path = dir.path().join("hub.sqlite");
    let open = || async {
        Arc::new(
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .expect("open the hub's database"),
        )
    };
    let hub = Hub::start_on(&engine_url, Some(open().await)).await;

    // A call request, declined on the laptop.
    let (status, body) = hub
        .post(
            "/manager/call-requests",
            json!({ "title": "Which branch to promote", "situation": "s" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let request = body["requestId"].as_str().expect("request id").to_string();
    let (status, body) = hub
        .post(
            &format!("/manager/call-requests/{request}/decline"),
            json!({ "surface": { "id": "laptop", "label": "laptop" } }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Then an urgent call, answered on the phone, hung up, its verdict confirmed.
    let ring = hub.urgent_call().await;
    let (call, _events, _media) = a_hung_up_ring_with_its_verdict(&hub, &engine, &ring).await;
    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/verdicts/1"),
            json!({ "action": "confirm" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let settled = |records: &[Value]| {
        records.len() == 2
            && records[0]["endReason"] == "user_requested"
            && records[0]["verdicts"][0]["state"] == "confirmed"
    };
    let before = call_records_until(&hub, settled).await;
    log.line(format!("before: {}", Value::Array(before.clone())));
    let urgent = &before[0];
    assert_eq!(
        urgent["recordId"],
        ring.as_str(),
        "newest first: the urgent call"
    );
    assert_eq!(urgent["kind"], "urgent_call");
    assert_eq!(urgent["outcome"], "answered");
    assert_eq!(urgent["callId"], call.as_str());
    assert_eq!(urgent["answeredOn"], "phone");
    // What its page shows after the call: the transcript, the brief, the verdict.
    assert_eq!(
        urgent["verdicts"],
        json!([{ "n": 1, "state": "confirmed", "text": "# Verdict\n\nHold the branch.\n" }])
    );
    assert_eq!(urgent["brief"], "# Call brief: A force-push to dev\n");
    assert!(
        urgent["transcript"].as_array().is_some_and(|turns| turns
            .iter()
            .any(|turn| turn["role"] == "assistant"
                && turn["turn"] == 0
                && turn["text"] == "This is Harbor.")),
        "the opening is in the transcript: {urgent}"
    );
    for at in ["rangAt", "answeredAt", "endedAt"] {
        assert!(
            urgent[at].is_string(),
            "the urgent call has its {at}: {urgent}"
        );
    }
    let declined = &before[1];
    assert_eq!(declined["recordId"], request.as_str());
    assert_eq!(declined["kind"], "call_request");
    assert_eq!(declined["outcome"], "declined");
    assert_eq!(declined["answeredOn"], "laptop");
    assert!(
        declined.get("callId").is_none_or(Value::is_null),
        "no call: {declined}"
    );

    // A hub started again on the same database lists them as they were.
    hub.harness.shutdown();
    let again = Hub::start_on(&engine_url, Some(open().await)).await;
    let after = call_records_until(&again, |records| !records.is_empty()).await;
    log.line(format!("after: {}", Value::Array(after.clone())));
    assert_eq!(after, before, "the records outlive the restart");
}

/// The user's "was this urgent?" mark of the urgent call `id`.
async fn mark(hub: &Hub, id: &str, value: &str) -> (StatusCode, Value) {
    hub.post(
        &format!("/manager/urgent-calls/{id}/mark"),
        json!({ "mark": value }),
    )
    .await
}

#[tokio::test]
async fn vcp_1e_an_urgent_call_is_marked_and_listed_apart() {
    let (engine_addr, _engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    let (status, body) = hub
        .post(
            "/manager/call-requests",
            json!({ "title": "Which branch to promote", "situation": "Two branches are ready." }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let request = body["requestId"].as_str().expect("request id").to_string();
    let urgent = hub.urgent_call().await;

    // Marked while it rings, then declined: the decline's write keeps the mark.
    let (status, body) = mark(&hub, &urgent, "no").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["urgentMark"], "no");
    let (status, body) = hub
        .post(
            &format!("/manager/urgent-calls/{urgent}/respond"),
            json!({ "response": "decline", "surface": { "id": "phone", "label": "phone" } }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = mark(&hub, &request, "yes").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a call request has no mark: {body}"
    );
    let (status, body) = mark(&hub, &urgent, "maybe").await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "yes or no only: {body}"
    );

    let records = call_records_until(&hub, |records| {
        records.len() == 2 && records.iter().any(|r| r["outcome"] == "declined")
    })
    .await;
    let by_id = |id: &str| records.iter().find(|r| r["recordId"] == id).cloned().expect(id);
    let declined = by_id(&urgent);
    assert_eq!(
        declined["urgentMark"], "no",
        "kept through the decline's write: {declined}"
    );
    assert_eq!(declined["reason"], "irreversible_soon");
    assert_eq!(declined["urgency"], "critical");
    assert_eq!(declined["whyNow"], "It starts in ten minutes.");
    assert_eq!(
        declined["situation"],
        "A session is about to force-push dev."
    );
    assert_eq!(by_id(&request)["situation"], "Two branches are ready.");
    assert!(by_id(&request)["urgentMark"].is_null());

    let (status, body) = hub.get("/manager/urgent-calls").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter_map(|r| r["recordId"].as_str())
        .collect();
    assert_eq!(ids, [urgent.as_str()], "only the urgent calls: {body}");
}

/// Show on… (WebUI-PRD.md WCALL-AREQ9; API.md `POST /voice/calls/{callId}/display`,
/// approved 2026-12-09 by ZK): the hub tells the chosen surface on the ring
/// stream with a `display` event, and refuses a surface it does not know, one
/// with no screen, the one carrying the call's audio, and a call that is unknown
/// or over.
#[tokio::test]
async fn vcp_m1k_show_on_sends_the_call_to_a_surface_with_a_screen() {
    let (engine_addr, engine) = scripted_engine_with(Script::KeepsOpenAfterVerdict).await;
    let hub = Hub::start(&format!("ws://{engine_addr}/engine")).await;
    for (id, screen) in [("tv", "large"), ("speaker", "none"), ("phone", "small")] {
        let status = hub
            .client
            .put(hub.url(&format!("/voice/surfaces/{id}")))
            .json(&json!({ "label": id, "kind": "browser", "screen": screen }))
            .send()
            .await
            .expect("declare a surface")
            .status();
        assert!(status.is_success(), "declare {id}: {status}");
    }
    let mut tv = Frames::open(&hub.client, hub.url("/voice/rings/events?surface=tv")).await;
    let ring = hub.urgent_call().await;
    let (call, _media) = hub.answered_ring(&engine, "phone", &ring).await;

    let (status, body) = hub
        .post(
            &format!("/voice/calls/{call}/display"),
            json!({ "surface": "tv" }),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let display = tv.until("display").await;
    assert_eq!(
        display.data,
        json!({ "callId": call, "title": "A force-push to dev", "surface": "tv" })
    );

    for surface in ["speaker", "phone", "no-such-surface"] {
        let (status, body) = hub
            .post(
                &format!("/voice/calls/{call}/display"),
                json!({ "surface": surface }),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{surface}: {body}"
        );
    }
    let (status, body) = hub
        .post(
            "/voice/calls/no-such-call/display",
            json!({ "surface": "tv" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // A call that is over is not shown anywhere.
    let (status, body) = hub.post(&format!("/voice/calls/{call}/hangup"), json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (status, _) = hub
            .post(
                &format!("/voice/calls/{call}/display"),
                json!({ "surface": "tv" }),
            )
            .await;
        if status == StatusCode::NOT_FOUND {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the ended call is still shown: {status}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
