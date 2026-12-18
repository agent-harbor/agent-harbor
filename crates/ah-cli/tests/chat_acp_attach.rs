// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah acp agent chat`'s `session/load`: attaching to an existing web-chat
//! conversation (`specs/Cloud-Session-Event-Capture.md` CACP-AREQ2,
//! § Electron/CDP Attach & Live Observation Protocol;
//! `milestones/2026-12-17-Cloud-Session-Event-Capture.milestones.org`,
//! CACP-M1 test `cacp_ah_ask_attach_replays_history_and_streams_live`).
//!
//! An ACP client (the SDK's `ClientSideConnection`) drives the real `ah`
//! binary as the adapter. `initialize` must advertise `loadSession`;
//! `session/load` must replay the conversation's history as
//! `session/update`s before it returns, and the live events that follow
//! must arrive after it, each once, even when the host re-sends one;
//! `_ah/chat/detach` must stop observing and leave the conversation alone.
//!
//! # Mocks
//!
//! * **The Electron automation host** is a stand-in (`AH_ELECTRON_PATH`, the
//!   override `ah ask`'s host discovery honours): a Python script that speaks
//!   the host's stdio JSON-RPC — `ready`, then `attachSession` answered with
//!   a two-item history and followed by `observeSessionEvents`
//!   notifications (one of them a re-send of a history item, one a re-sent
//!   live delta), `detachSession` answered as the real host answers it — and
//!   logs every request. The real host's attach logic is covered by
//!   `electron-app/src/main/browser-automation/__tests__/session-attach.test.ts`;
//!   what is under test here is the adapter and the CLI's host client.
//!   With `STANDIN_LOGIN_EXPIRED` set, it answers `attachSession` as the real
//!   host answers a signed-out profile: `-32003`, `data.code:
//!   "login_required"` and the CDP handoff.
//! * **The browser profile** is invented, under a temporary
//!   `AGENT_BROWSER_PROFILES_DIR`.
//! * **The display** is a `DISPLAY` value nothing reads.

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

const CONVERSATION: &str = "68f0c0de-0000-4000-8000-00000000a77a";

/// The stand-in automation host.
const STANDIN_HOST: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
log = open(os.environ["STANDIN_LOG"], "a")
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
def observe(sid, event):
    send({"jsonrpc": "2.0", "method": "observeSessionEvents",
          "params": {"automationSessionId": sid, "event": event}})
send({"jsonrpc": "2.0", "method": "ready", "params": {}})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    log.write(json.dumps(req) + "\n")
    log.flush()
    method = req.get("method")
    if method == "attachSession":
        if os.environ.get("STANDIN_LOGIN_EXPIRED"):
            send({"jsonrpc": "2.0", "id": req["id"], "error": {
                "code": -32003, "message": "Not authenticated with chatgpt.",
                "data": {"code": "login_required", "provider": "chatgpt",
                         "handoff": {"kind": "cdp_remote_view", "method": "awaitLogin",
                                     "params": {"provider": "chatgpt"}}}}})
            continue
        conv = req["params"]["targetUrlOrId"].rstrip("/").split("/")[-1]
        sid = "attach-standin-1"
        history = [
            {"id": "turn:0:user:h0", "turnIndex": 0, "role": "user", "content": "Turn one question"},
            {"id": "turn:1:assistant:h1", "turnIndex": 1, "role": "assistant", "content": "Turn one answer"},
        ]
        # A live event the host sees before it answers: kept by the client.
        observe(sid, {"id": "turn:1:assistant:h1", "turnIndex": 1, "event": "text_delta",
                      "content": "Turn one answer"})
        send({"jsonrpc": "2.0", "id": req["id"], "result": {
            "automationSessionId": sid, "resolvedUrl": "https://chatgpt.com/c/" + conv,
            "conversationId": conv, "reused": False, "initialHistory": history}})
        time.sleep(0.5)
        observe(sid, {"id": "turn:2:user:l2", "turnIndex": 2, "event": "user_message",
                      "content": "Turn two question"})
        observe(sid, {"id": "turn:3:delta:0:l3", "turnIndex": 3, "event": "text_delta",
                      "content": "Turn two live answer"})
        # Re-sent: dropped by id.
        observe(sid, {"id": "turn:3:delta:0:l3", "turnIndex": 3, "event": "text_delta",
                      "content": "Turn two live answer"})
        # Another attachment's event: not this session's.
        observe("attach-other", {"id": "x", "turnIndex": 9, "event": "text_delta",
                                 "content": "NOT MINE"})
    elif method == "detachSession":
        p = req["params"]
        send({"jsonrpc": "2.0", "id": req["id"], "result": {
            "automationSessionId": p["automationSessionId"], "detached": True,
            "pageClosed": bool(p.get("closePage", True)), "remoteSessionClosed": False}})
    elif "id" in req:
        send({"jsonrpc": "2.0", "id": req["id"], "result": {}})
        if method == "shutdown":
            break
"#;

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("chat-acp-attach-{name}-{}.log", std::process::id()));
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
            "createdBy": ["chat-acp-attach-test"],
            "loginExpectations": [{"origins": ["https://chatgpt.com"]}]}"#,
    )
    .expect("metadata");
}

/// The message chunks so far, as `U:<text>` / `A:<text>`.
fn transcript(seen: &Seen) -> Vec<String> {
    seen.updates
        .iter()
        .filter_map(|n| match &n.update {
            acp::SessionUpdate::UserMessageChunk {
                content: acp::ContentBlock::Text(t),
            } => Some(format!("U:{}", t.text)),
            acp::SessionUpdate::AgentMessageChunk {
                content: acp::ContentBlock::Text(t),
            } => Some(format!("A:{}", t.text)),
            _ => None,
        })
        .collect()
}

/// The adapter process, with the stand-in host. `login_expired` makes the
/// host answer every attach as signed out.
fn adapter(root: &Path, login_expired: bool) -> (tokio::process::Child, PathBuf) {
    let profiles = root.join("profiles");
    chatgpt_profile(&profiles);
    let host = root.join("standin-host");
    std::fs::write(&host, STANDIN_HOST).expect("host");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let host_log = root.join("host.log");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args(["acp", "agent", "chat", "--service", "chatgpt"])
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
        .env("DISPLAY", ":4242")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::fs::File::create(root.join("adapter.stderr")).expect("stderr"))
        .kill_on_drop(true);
    if login_expired {
        command.env("STANDIN_LOGIN_EXPIRED", "1");
    } else {
        command.env_remove("STANDIN_LOGIN_EXPIRED");
    }
    (command.spawn().expect("start the adapter"), host_log)
}

fn load_request(root: &Path) -> acp::LoadSessionRequest {
    acp::LoadSessionRequest {
        mcp_servers: Vec::new(),
        cwd: root.to_path_buf(),
        session_id: acp::SessionId(format!("chat-attach-{CONVERSATION}").into()),
        meta: Some(json!({"agent.harbor": {"chat": {
            "targetUrlOrId": format!("https://chatgpt.com/c/{CONVERSATION}")
        }}})),
    }
}

fn host_requests(host_log: &Path) -> Vec<Value> {
    std::fs::read_to_string(host_log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// CACP-M1 `cacp_ah_ask_attach_replays_history_and_streams_live`.
///
/// Vacuity guard: turn 1 (history) has arrived when `session/load` returns,
/// and turn 2's live delta arrives after it, in order. Negative control: an
/// attach to a signed-out profile answers `login_required` with the CDP
/// handoff, in time, instead of hanging. Falsifying mutation: in
/// `ChatAcpAgent::load_session` (`chat_acp_agent.rs`), skip the history
/// replay loop before starting the live forwarder — turn 1 is missing and
/// the transcript assertion fails; or drop the id deduplication in
/// `ChatAttachment::event_of` — turn 1's answer and turn 2's delta arrive
/// twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cacp_ah_ask_attach_replays_history_and_streams_live() {
    let mut log = TestLog::new("replay-live");
    let dir = tempfile::tempdir().expect("dir");
    let root = dir.path();
    let (mut child, host_log) = adapter(root, false);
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
            assert!(
                init.agent_capabilities.load_session,
                "loadSession is advertised"
            );

            tokio::time::timeout(
                Duration::from_secs(90),
                conn.load_session(load_request(root)),
            )
            .await
            .expect("session/load in time")
            .expect("session/load");
            let at_load = transcript(&seen.borrow());
            log.line(format!("at load: {at_load:?}"));
            assert_eq!(
                at_load.get(..2),
                Some(
                    &[
                        "U:Turn one question".to_owned(),
                        "A:Turn one answer".to_owned()
                    ][..]
                ),
                "the history is replayed before session/load returns"
            );

            // The live events follow.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            while !transcript(&seen.borrow()).iter().any(|t| t == "A:Turn two live answer") {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "no live delta: {:?}",
                    transcript(&seen.borrow())
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // Room for a duplicate to arrive, if one were going to.
            tokio::time::sleep(Duration::from_millis(700)).await;
            let all = transcript(&seen.borrow());
            log.line(format!("transcript: {all:?}"));
            assert_eq!(
                all,
                vec![
                    "U:Turn one question",
                    "A:Turn one answer",
                    "U:Turn two question",
                    "A:Turn two live answer",
                ],
                "history then live, each once, only this session's"
            );

            // Detach: the observer stops, the conversation is left alone.
            let answer = conn
                .ext_method(acp::ExtRequest {
                    method: "ah/chat/detach".into(),
                    params: serde_json::value::to_raw_value(&json!({
                        "sessionId": format!("chat-attach-{CONVERSATION}")
                    }))
                    .expect("params")
                    .into(),
                })
                .await
                .expect("detach");
            let answer: Value = serde_json::from_str(answer.get()).expect("answer");
            log.line(format!("detach: {answer}"));
            assert_eq!(answer["detached"], true);
            assert_eq!(answer["remoteSessionClosed"], false);
            assert_eq!(answer["host"]["remoteSessionClosed"], false);
            assert_eq!(answer["host"]["pageClosed"], true);
        })
        .await;
    let _ = child.start_kill();
    let _ = child.wait().await;

    let requests = host_requests(&host_log);
    let methods: Vec<&str> = requests.iter().filter_map(|r| r["method"].as_str()).collect();
    log.line(format!("host requests: {requests:?}"));
    let attach = requests.iter().find(|r| r["method"] == "attachSession").expect("attach");
    assert_eq!(attach["params"]["service"], "chatgpt");
    assert_eq!(
        attach["params"]["targetUrlOrId"],
        format!("https://chatgpt.com/c/{CONVERSATION}")
    );
    let detach = requests.iter().find(|r| r["method"] == "detachSession").expect("detach");
    assert_eq!(detach["params"]["automationSessionId"], "attach-standin-1");
    assert_eq!(detach["params"]["closePage"], true);
    // Nothing that could change the remote conversation was asked.
    for method in &methods {
        assert!(
            matches!(*method, "attachSession" | "detachSession" | "shutdown"),
            "unexpected host request {method}: {methods:?}"
        );
    }
}

/// The negative control of `cacp_ah_ask_attach_replays_history_and_streams_live`:
/// a signed-out profile is a structured `login_required` with the CDP
/// handoff, promptly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cacp_ah_ask_attach_login_expired_is_structured() {
    let mut log = TestLog::new("login-expired");
    let dir = tempfile::tempdir().expect("dir");
    let root = dir.path();
    let (mut child, _host_log) = adapter(root, true);
    let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());

    tokio::task::LocalSet::new()
        .run_until(async {
            let (conn, io) = acp::ClientSideConnection::new(
                RecordingClient {
                    seen: Rc::new(RefCell::new(Seen::default())),
                },
                stdin.compat_write(),
                stdout.compat(),
                |f| {
                    tokio::task::spawn_local(f);
                },
            );
            tokio::task::spawn_local(async move {
                let _ = io.await;
            });
            conn.initialize(acp::InitializeRequest {
                protocol_version: acp::VERSION,
                client_capabilities: acp::ClientCapabilities::default(),
                meta: None,
            })
            .await
            .expect("initialize");
            let error = tokio::time::timeout(
                Duration::from_secs(60),
                conn.load_session(load_request(root)),
            )
            .await
            .expect("answered, not hung")
            .expect_err("a signed-out profile cannot attach");
            log.line(format!("error: {error:?}"));
            assert_eq!(error.code, -32000, "ACP auth_required");
            let data = error.data.expect("data");
            assert_eq!(data["code"], "login_required");
            assert_eq!(data["details"]["code"], "login_required");
            assert_eq!(data["details"]["handoff"]["kind"], "cdp_remote_view");
            assert_eq!(data["details"]["handoff"]["method"], "awaitLogin");
        })
        .await;
    let _ = child.start_kill();
    let _ = child.wait().await;
}
