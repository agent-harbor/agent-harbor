// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah acp agent chat`: the WebUI chat providers of `ah ask` as an ACP agent
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: WebUI chat
//! providers as ACP agents (CLD-M14)", CLD-AREQ20; milestone CLD-M14 of
//! `milestones/2026-11-19-Cloud-Sessions.milestones.org`).
//!
//! An ACP client (the SDK's `ClientSideConnection`) drives the real `ah`
//! binary as the adapter for ChatGPT, the provider whose automation is the
//! most complete today.
//!
//! # Mocks
//!
//! * **The Electron automation host** is a stand-in (`AH_ELECTRON_PATH`, the
//!   override `ah ask`'s host discovery honours): a Python script that speaks
//!   the host's stdio JSON-RPC — the `ready` notification, then for
//!   `submitResearchBrief` the `researchBriefEvent` notifications of a
//!   ChatGPT turn followed by the answer with its `conversationId` — and
//!   logs every request. The real host drives chatgpt.com, which a test may
//!   not reach, and its page handling is covered by its own DOM-fixture
//!   tests (`electron-app/src/main/browser-automation/adapters/__tests__/`).
//!   What is under test here is the adapter: the request it sends, the
//!   conversation it continues, and how the stream becomes ACP updates. The
//!   events are those `ChatStreamEventJson` defines
//!   (`electron-app/src/main/browser-automation/adapters/types.ts`).
//! * **The browser profile** is invented, under a temporary
//!   `AGENT_BROWSER_PROFILES_DIR`, listing chatgpt.com as `ah ask`'s profile
//!   discovery expects.
//! * **The display** is a `DISPLAY` value nothing reads, so no compositor is
//!   started for a host that draws nothing.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // The failure log prints its path.

use std::cell::RefCell;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use agent_client_protocol::{self as acp, Agent as _};
use serde_json::{Value, json};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

/// The stand-in automation host.
const STANDIN_HOST: &str = r#"#!/usr/bin/env python3
import json, os, sys
log = open(os.environ["STANDIN_LOG"], "a")
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
send({"jsonrpc": "2.0", "method": "ready", "params": {}})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    log.write(json.dumps(req) + "\n")
    log.flush()
    method = req.get("method")
    if method == "submitResearchBrief":
        events = json.load(open(os.environ["STANDIN_EVENTS"]))
        options = req["params"].get("options") or {}
        conv = options.get("conversationId") or "68f0c0de-0000-4000-8000-0000000c0de1"
        for event in events:
            send({"jsonrpc": "2.0", "method": "researchBriefEvent",
                  "params": {"sessionId": "s1", "event": event}})
        content = "".join(e.get("content", "") for e in events if e["event"] == "text_delta")
        send({"jsonrpc": "2.0", "id": req["id"], "result": {
            "sessionId": "s1", "content": content, "model": "gpt-test",
            "durationMs": 7, "conversationId": conv}})
    elif "id" in req:
        send({"jsonrpc": "2.0", "id": req["id"], "result": {}})
        if method == "shutdown":
            break
"#;

/// One ChatGPT turn as the host streams it: the model, a reasoning summary,
/// text, a code block, a citation, and the end.
fn chatgpt_turn() -> Value {
    json!([
        {"event": "started", "timestamp": "2026-12-10T00:00:00Z", "model": "gpt-test", "messageId": "m1"},
        {"event": "thinking_delta", "content": "Comparing the two.", "summarized": true},
        {"event": "thinking_complete", "tokenCount": 12, "durationMs": 900},
        {"event": "text_delta", "content": "Use a channel:"},
        {"event": "code_block_start", "language": "rust", "filename": null},
        {"event": "code_delta", "content": "let (tx, rx) = channel();"},
        {"event": "code_block_end"},
        {"event": "citation", "index": 1, "url": "https://doc.rust-lang.org/std/sync/mpsc/", "title": "mpsc"},
        {"event": "completed", "durationMs": 1500, "messageId": "m1"}
    ])
}

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("chat-acp-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("append log");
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

#[derive(Default)]
struct Seen {
    updates: Vec<acp::SessionNotification>,
}

struct RecordingClient {
    seen: Rc<RefCell<Seen>>,
}

#[async_trait::async_trait(?Send)]
impl acp::Client for RecordingClient {
    async fn request_permission(
        &self,
        _args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        panic!("a chat provider asks for no permission");
    }

    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        self.seen.borrow_mut().updates.push(args);
        Ok(())
    }
}

/// The profile directory `ah ask`'s discovery reads as signed in to ChatGPT.
fn chatgpt_profile(base: &Path) {
    let dir = base.join("default");
    std::fs::create_dir_all(dir.join("browsers/chromium/Default")).expect("profile");
    std::fs::write(
        dir.join("metadata.json"),
        r#"{"schemaVersion": 1, "profileName": "default",
            "createdAt": "2026-12-10T00:00:00Z", "updatedAt": "2026-12-10T00:00:00Z",
            "createdBy": ["chat-acp-test"],
            "loginExpectations": [{"origins": ["https://chatgpt.com"]}]}"#,
    )
    .expect("metadata");
}

fn texts(seen: &Seen, pick: impl Fn(&acp::SessionUpdate) -> Option<&acp::ContentBlock>) -> String {
    seen.updates
        .iter()
        .filter_map(|n| pick(&n.update))
        .filter_map(|c| match c {
            acp::ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect()
}

/// An ACP client prompts ChatGPT through the adapter twice: the first turn's
/// stream arrives as thought and message chunks (code re-fenced, the
/// citation listed after the answer), the turn ends `end_turn` with the
/// conversation id, and the second prompt continues that conversation.
///
/// Falsifying mutation: in `chat_acp_agent::Chat::prompt`, drop the
/// `st.conversation_id = response.conversation_id.clone()` assignment — the
/// second request carries no `conversationId` and the continuation
/// assertion fails; or skip `turn.update(update)` for mapped events — the
/// message text is empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_provider_acp_prompt_round_trip() {
    let mut log = TestLog::new("round-trip");
    let dir = tempfile::tempdir().expect("dir");
    let root = dir.path();
    let profiles = root.join("profiles");
    chatgpt_profile(&profiles);
    let host = root.join("standin-host");
    std::fs::write(&host, STANDIN_HOST).expect("host");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let events = root.join("events.json");
    std::fs::write(&events, chatgpt_turn().to_string()).expect("events");
    let host_log = root.join("host.log");

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args([
            "acp",
            "agent",
            "chat",
            "--service",
            "chatgpt",
            "--turn-timeout",
            "60",
        ])
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("AH_HOME", root.join("ah"))
        .env("AH_LOG_FILE", root.join("ah.log"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("AGENT_BROWSER_PROFILES_DIR", &profiles)
        .env("AH_ELECTRON_PATH", &host)
        .env("AH_ELECTRON_READY_TIMEOUT_SECS", "30")
        .env("STANDIN_LOG", &host_log)
        .env("STANDIN_EVENTS", &events)
        .env("DISPLAY", ":4242")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::fs::File::create(root.join("adapter.stderr")).expect("stderr"))
        .kill_on_drop(true);
    let mut child = command.spawn().expect("start the adapter");
    let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());

    tokio::task::LocalSet::new()
        .run_until(async {
            let seen = Rc::new(RefCell::new(Seen::default()));
            let (conn, io) = acp::ClientSideConnection::new(
                RecordingClient { seen: seen.clone() },
                stdin.compat_write(),
                stdout.compat(),
                |f| {
                    tokio::task::spawn_local(f);
                },
            );
            tokio::task::spawn_local(async move {
                let _ = io.await;
            });
            let init = conn
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .expect("initialize");
            assert_eq!(
                init.agent_capabilities.meta.as_ref().expect("meta")["agent.harbor"]
                    ["providerSession"]["provider"],
                "chat:chatgpt"
            );
            let created = conn
                .new_session(acp::NewSessionRequest {
                    cwd: root.to_path_buf(),
                    mcp_servers: Vec::new(),
                    meta: Some(json!({"agent.harbor": {"chat": {"thinkingLevel": "think"}}})),
                })
                .await
                .expect("session/new");
            let prompt = |text: &str| {
                conn.prompt(acp::PromptRequest {
                    session_id: created.session_id.clone(),
                    prompt: vec![acp::ContentBlock::from(text)],
                    meta: None,
                })
            };
            let end = tokio::time::timeout(Duration::from_secs(90), prompt("How do threads talk?"))
                .await
                .expect("in time")
                .expect("first prompt");
            log.line(format!("first end: {end:?}"));
            assert_eq!(end.stop_reason, acp::StopReason::EndTurn);
            let conversation = end.meta.as_ref().expect("meta")["agent.harbor"]["chat"]
                ["conversationId"]
                .clone();
            assert_eq!(conversation, "68f0c0de-0000-4000-8000-0000000c0de1");
            {
                let seen = seen.borrow();
                let message = texts(&seen, |u| match u {
                    acp::SessionUpdate::AgentMessageChunk { content } => Some(content),
                    _ => None,
                });
                let thought = texts(&seen, |u| match u {
                    acp::SessionUpdate::AgentThoughtChunk { content } => Some(content),
                    _ => None,
                });
                log.line(format!("message: {message:?}\nthought: {thought:?}"));
                assert_eq!(thought, "Comparing the two.");
                assert!(
                    message.starts_with("Use a channel:\n```rust\nlet (tx, rx) = channel();\n```\n"),
                    "{message:?}"
                );
                assert!(
                    message.contains("[1] mpsc https://doc.rust-lang.org/std/sync/mpsc/"),
                    "{message:?}"
                );
            }

            let end = tokio::time::timeout(Duration::from_secs(90), prompt("And with async?"))
                .await
                .expect("in time")
                .expect("second prompt");
            assert_eq!(end.stop_reason, acp::StopReason::EndTurn);
        })
        .await;
    let _ = child.start_kill();
    let _ = child.wait().await;

    let requests: Vec<Value> = std::fs::read_to_string(&host_log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|r: &Value| r["method"] == "submitResearchBrief")
        .collect();
    log.line(format!("requests: {requests:?}"));
    assert_eq!(requests.len(), 2, "one submit per prompt");
    let first = &requests[0]["params"];
    assert_eq!(first["provider"], "chatgpt");
    assert_eq!(first["researchBrief"], "How do threads talk?");
    assert_eq!(first["options"]["thinkingLevel"], "think");
    assert!(
        first["options"].get("conversationId").is_none(),
        "a fresh conversation"
    );
    let second = &requests[1]["params"];
    assert_eq!(second["researchBrief"], "And with async?");
    assert_eq!(
        second["options"]["conversationId"], "68f0c0de-0000-4000-8000-0000000c0de1",
        "the second turn continues the first's conversation"
    );
}
