// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! The ACP access point serves an adapter that chooses its own session ids
//! (`specs/ACP.md` § "Session ids"; issue
//! `2026-11-13-the-access-point-drops-every-claude-agent-acp-session-update`).
//!
//! ACP lets the agent choose the session id: the `session/new` response's
//! `sessionId` is the agent's
//! (<https://agentclientprotocol.com/protocol/session-setup#creating-a-session>).
//! The access point offers its own id in `params._meta.sessionId`, and
//! `claude-agent-acp` ignores it and mints a `randomUUID()`. The access point
//! must then translate between the id its client knows and the adapter's, in
//! both directions, for requests, responses and notifications: before the fix
//! every adapter message was dropped as "message for unknown session" and the
//! client's prompt reached the adapter under an id it did not know.
//!
//! The test runs the real `ah agent access-point` and talks ACP to it over its
//! Unix socket as a client would. Two clients open a session each on one
//! pooled adapter process, and each runs a prompt round-trip that exercises
//! every direction the access point forwards: `session/prompt` and
//! `session/cancel` (client → adapter), `session/update` notifications and
//! the `session/request_permission` request (adapter → client), the client's
//! answer to that request (client → adapter), and the prompt's final response
//! (adapter → client).
//!
//! A second test runs two such adapters, as two agents, and has one name the
//! other's session: the access point must not deliver it (`ACP.md` §
//! "Session ids": a message for an id no session of that adapter maps to is
//! dropped), so an adapter of one agent or account cannot reach a client of
//! another.
//!
//! # Mocks
//!
//! - **Stand-in adapter.** A Python script, `own-sid-acp`, that behaves as
//!   `claude-agent-acp` 0.52.0 does in what is under test: it ignores
//!   `_meta.sessionId`, answers `session/new` with an id of its own, announces
//!   its commands for that id right after the answer (as `claude-agent-acp`'s
//!   `newSession` does from a `setTimeout(…, 0)`), and refuses a
//!   `session/prompt` or `session/cancel` for an id it did not mint, as the
//!   real adapter fails a prompt for an unknown session. It records every
//!   session id it receives. Justification: the property under test is the
//!   access point's id translation; the real adapter needs a Claude login and
//!   spends quota on every prompt, and the stand-in lets the test see exactly
//!   which id reached the adapter. The adapter names no agent Agent Harbor
//!   knows, so no account is selected for it (`ACP.md` § "Credentials"),
//!   which keeps the test off any credential. The same script is installed
//!   twice, as `own-sid-acp` and `other-sid-acp`, and names itself after the
//!   file it runs from, so the access point sees two agents.
//!   On a prompt `intrude:<id>` it first sends an update for the session
//!   `<id>`, which no adapter would do in practice: it is the stand-in for an
//!   adapter that names a session it does not serve.
//!
//! Every location the server could write (HOME, AH_HOME, XDG_*,
//! AH_SOCKET_DIR, the log) is in the test's directory.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

const STEP: Duration = Duration::from_secs(60);

/// How long the notice about terminal commands may take. It follows an answer
/// that has arrived, and a miss is to be named before the test runner's own
/// limit ends the test.
const NOTICE: Duration = Duration::from_secs(10);

/// The test's private world: directories, the stand-in adapter and its record.
struct World {
    _dir: TempDir,
    home: PathBuf,
    ah_home: PathBuf,
    sockets: PathBuf,
    adapter: PathBuf,
    other_adapter: PathBuf,
    record: PathBuf,
    log: PathBuf,
}

impl World {
    fn new() -> Self {
        let dir = TempDir::new().expect("test directory");
        let base = dir.path().to_path_buf();
        let home = base.join("home");
        let ah_home = base.join("ah-home");
        // Unix socket paths must stay short: keep them under the root.
        let sockets = base.join("s");
        let bin = base.join("bin");
        for path in [&home, &ah_home, &sockets, &bin] {
            std::fs::create_dir_all(path).expect("create test directory");
        }
        let record = base.join("adapter-session-ids.jsonl");
        let adapter = bin.join("own-sid-acp");
        write_adapter(&adapter, &record);
        let other_adapter = bin.join("other-sid-acp");
        write_adapter(&other_adapter, &record);
        Self {
            _dir: dir,
            home,
            ah_home,
            sockets,
            adapter,
            other_adapter,
            record,
            log: base.join("access-point.log"),
        }
    }

    /// Start the access point serving the stand-in adapters `adapters`, and
    /// wait for its socket.
    async fn start_access_point(&self, adapters: &[&Path]) -> (Child, PathBuf) {
        let uds = self.sockets.join("acp.sock");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .arg("--log-file")
            .arg(&self.log)
            .args(["agent", "access-point", "--acp-uds"])
            .arg(&uds)
            .args([
                "--acp-standard-agents",
                "false",
                "--fs-snapshots",
                "disable",
            ]);
        for adapter in adapters {
            command.arg("--acp-agent-cmd").arg(adapter);
        }
        command
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env(ah_core::AH_TEST_HOME_ENV, &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_HOME", &self.ah_home)
            // This computer's own settings are not read: the marker leaves
            // out its system file, and the managed file is not there.
            .env("AH_TEST_HARNESS", "1")
            .env(
                "AH_MANAGED_CONFIG",
                self._dir.path().join("managed/config.toml"),
            )
            .env("AH_SOCKET_DIR", &self.sockets)
            .env("AH_LOG_LEVEL", "debug")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_ACP_AGENT_CMD")
            .env_remove("AH_LLM_PROXY_URL")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().expect("start the access point");
        let started = Instant::now();
        while !uds.exists() {
            if let Some(status) = child.try_wait().expect("probe the access point") {
                panic!(
                    "the access point exited with {status} before listening; log:\n{}",
                    self.log_text()
                );
            }
            assert!(
                started.elapsed() < STEP,
                "no access point socket after {STEP:?}; log:\n{}",
                self.log_text()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        (child, uds)
    }

    /// What the adapters recorded: one entry per session id they minted
    /// (`"minted"`) and per session-scoped message they received
    /// (`"received"`, with whether the id was one they minted).
    fn record(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("adapter record line"))
            .collect()
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// Install the stand-in adapter at `path`, recording to `record`.
fn write_adapter(path: &Path, record: &Path) {
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

RECORD = {record:?}
sessions = set()
pending_prompts = {{}}   # permission request id -> (prompt request id, session id, text)
counter = [0]

def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()

def note(entry):
    entry["pid"] = os.getpid()
    with open(RECORD, "a") as handle:
        handle.write(json.dumps(entry) + "\n")

def chunk(session, text):
    send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
        "sessionId": session,
        "update": {{"sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": text}}}}}}}})

while True:
    line = sys.stdin.readline()
    if not line:
        break
    try:
        message = json.loads(line)
    except ValueError:
        continue
    method = message.get("method")
    ident = message.get("id")
    params = message.get("params") or {{}}
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": ident, "result": {{
            "protocolVersion": 1, "agentCapabilities": {{}}, "authMethods": [],
            "agentInfo": {{"name": os.path.basename(sys.argv[0])}}}}}})
    elif method == "session/new":
        # Like claude-agent-acp: `_meta.sessionId` is ignored.
        counter[0] += 1
        session = "adapter-own-%d-%d" % (os.getpid(), counter[0])
        sessions.add(session)
        note({{"event": "minted", "sessionId": session,
               "offered": (params.get("_meta") or {{}}).get("sessionId")}})
        send({{"jsonrpc": "2.0", "id": ident, "result": {{"sessionId": session}}}})
        # Right after the answer, as claude-agent-acp's newSession does.
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": session,
            "update": {{"sessionUpdate": "available_commands_update",
                        "availableCommands": []}}}}}})
    elif method in ("session/prompt", "session/cancel"):
        session = params.get("sessionId")
        note({{"event": "received", "method": method, "sessionId": session,
               "known": session in sessions}})
        if session not in sessions:
            if ident is not None:
                send({{"jsonrpc": "2.0", "id": ident, "error": {{
                    "code": -32603, "message": "Session not found"}}}})
            continue
        if method == "session/cancel":
            chunk(session, "cancel received")
            continue
        text = "".join(block.get("text", "") for block in params.get("prompt") or [])
        if text.startswith("intrude:"):
            chunk(text[len("intrude:"):], "intrusion")
        permission = "permission-%d" % len(pending_prompts)
        pending_prompts[permission] = (ident, session, text)
        chunk(session, "thinking about " + text)
        send({{"jsonrpc": "2.0", "id": permission, "method": "session/request_permission",
               "params": {{"sessionId": session,
                           "toolCall": {{"toolCallId": "call-1", "title": "echo"}},
                           "options": [{{"optionId": "allow", "name": "Allow",
                                         "kind": "allow_once"}}]}}}})
    elif method is None and ident in pending_prompts:
        prompt_id, session, text = pending_prompts.pop(ident)
        outcome = ((message.get("result") or {{}}).get("outcome") or {{}}).get("optionId")
        note({{"event": "permission-answer", "sessionId": session, "optionId": outcome}})
        chunk(session, "echo: " + text)
        send({{"jsonrpc": "2.0", "id": prompt_id, "result": {{"stopReason": "end_turn"}}}})
    elif ident is not None and method is not None:
        send({{"jsonrpc": "2.0", "id": ident,
               "error": {{"code": -32601, "message": "not implemented"}}}})
"#,
        record = record.display().to_string(),
    );
    std::fs::write(path, script).expect("write the stand-in adapter");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in adapter executable");
}

/// An ACP client connection to the access point, which keeps every message it
/// reads.
struct Client {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    seen: Vec<Value>,
}

impl Client {
    async fn connect(uds: &Path) -> Self {
        let stream = UnixStream::connect(uds).await.expect("connect to the access point");
        let (read, writer) = stream.into_split();
        Self {
            reader: BufReader::new(read),
            writer,
            seen: Vec::new(),
        }
    }

    async fn send(&mut self, message: Value) {
        self.writer
            .write_all(format!("{message}\n").as_bytes())
            .await
            .expect("send to the access point");
    }

    /// Read messages until one satisfies `wanted`, and return it; every
    /// message read is kept in `seen`.
    async fn read_until(&mut self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        self.read_within(STEP, what, wanted).await
    }

    /// [`Self::read_until`], for at most `limit`.
    async fn read_within(
        &mut self,
        limit: Duration,
        what: &str,
        wanted: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = Instant::now() + limit;
        loop {
            let mut line = String::new();
            let read = tokio::time::timeout_at(deadline.into(), self.reader.read_line(&mut line))
                .await
                .unwrap_or_else(|_| panic!("no {what} within {limit:?}; seen: {:?}", self.seen))
                .expect("read from the access point");
            assert!(
                read > 0,
                "the access point closed the connection before {what}; seen: {:?}",
                self.seen
            );
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            self.seen.push(message.clone());
            if wanted(&message) {
                return message;
            }
        }
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        self.read_until(&format!("answer to {method}"), |message| {
            message.get("id") == Some(&json!(id)) && message.get("method").is_none()
        })
        .await
    }

    /// `initialize`, then `session/new` (with `modelId` when `model` is
    /// given, which picks the agent by its prefix); the client and its
    /// session id.
    async fn open_session(uds: &Path, model: Option<&str>) -> (Self, String) {
        let mut client = Self::connect(uds).await;
        let init = client
            .request(
                1,
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            )
            .await;
        assert!(init.get("result").is_some(), "initialize failed: {init}");
        let mut params = json!({"mcpServers": []});
        if let Some(model) = model {
            params["modelId"] = json!(model);
        }
        let answer = client.request(2, "session/new", params).await;
        let session = answer["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session/new failed: {answer}"))
            .to_string();
        (client, session)
    }

    /// The session updates of kind `kind` read so far.
    fn updates_of(&self, kind: &str) -> Vec<&Value> {
        self.seen
            .iter()
            .filter(|message| message["method"] == "session/update")
            .filter(|message| message["params"]["update"]["sessionUpdate"] == kind)
            .collect()
    }

    /// One prompt round-trip on `session`: the prompt, the adapter's
    /// permission request (answered), its updates, and the final response.
    async fn prompt_round_trip(&mut self, id: u64, session: &str, text: &str) {
        self.send(
            json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
            "params": {"sessionId": session, "prompt": [{"type": "text", "text": text}]}}),
        )
        .await;
        let permission = self
            .read_until("the adapter's permission request", |message| {
                message["method"] == "session/request_permission"
                    || message.get("id") == Some(&json!(id))
            })
            .await;
        assert_eq!(
            permission["method"], "session/request_permission",
            "the prompt ended before the adapter asked for permission: {permission}"
        );
        assert_eq!(
            permission["params"]["sessionId"], session,
            "the permission request names the client's session id"
        );
        self.send(json!({"jsonrpc": "2.0", "id": permission["id"],
            "result": {"outcome": {"outcome": "selected", "optionId": "allow"}}}))
            .await;
        let done = self
            .read_until("the prompt's final response", |message| {
                message.get("id") == Some(&json!(id)) && message.get("method").is_none()
            })
            .await;
        assert_eq!(
            done["result"]["stopReason"], "end_turn",
            "the prompt must end normally: {done}"
        );
        let echoes: Vec<&Value> = self
            .updates_of("agent_message_chunk")
            .into_iter()
            .filter(|update| {
                update["params"]["update"]["content"]["text"] == format!("echo: {text}")
            })
            .collect();
        assert_eq!(
            echoes.len(),
            1,
            "the adapter's reply reached the client: {:?}",
            self.seen
        );
        assert_eq!(echoes[0]["params"]["sessionId"], session);
    }
}

/// Two sessions on one adapter that mints its own session ids: each client
/// sees only its own session, under the id it was given, and every message
/// it sends reaches the adapter under the adapter's id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_adapter_that_chooses_its_own_session_ids_is_served() {
    let world = World::new();
    let (mut server, uds) = world.start_access_point(&[&world.adapter]).await;

    let (mut first, first_session) = Client::open_session(&uds, None).await;
    let (mut second, second_session) = Client::open_session(&uds, None).await;
    assert_ne!(first_session, second_session);

    // The adapter really did choose ids of its own, in one process.
    let minted: Vec<Value> = world
        .record()
        .into_iter()
        .filter(|entry| entry["event"] == "minted" && entry["offered"].is_string())
        .collect();
    let served: Vec<&Value> = minted
        .iter()
        .filter(|entry| entry["offered"] == first_session || entry["offered"] == second_session)
        .collect();
    assert_eq!(
        served.len(),
        2,
        "both sessions reached the adapter: {minted:?}"
    );
    assert_eq!(
        served[0]["pid"], served[1]["pid"],
        "one adapter serves both"
    );
    for entry in &served {
        assert_ne!(
            entry["sessionId"], entry["offered"],
            "the stand-in must not adopt the offered id: {entry}"
        );
    }

    // The update the adapter sends right after its `session/new` answer
    // reaches the client under the client's id.
    for (client, session) in [(&mut first, &first_session), (&mut second, &second_session)] {
        let commands = client
            .read_until("the adapter's commands update", |message| {
                message["params"]["update"]["sessionUpdate"] == "available_commands_update"
            })
            .await;
        assert_eq!(commands["params"]["sessionId"], *session);
    }

    first.prompt_round_trip(10, &first_session, "first").await;
    second.prompt_round_trip(10, &second_session, "second").await;

    // A notification from the client (`session/cancel`) reaches the adapter
    // under its id too.
    first
        .send(json!({"jsonrpc": "2.0", "method": "session/cancel",
            "params": {"sessionId": first_session}}))
        .await;
    let cancelled = first
        .read_until("the adapter's answer to the cancel", |message| {
            message["params"]["update"]["content"]["text"] == "cancel received"
        })
        .await;
    assert_eq!(cancelled["params"]["sessionId"], first_session);

    // Each client saw only its own session.
    for (client, own) in [(&first, &first_session), (&second, &second_session)] {
        for message in &client.seen {
            for id in [
                &message["params"]["sessionId"],
                &message["result"]["sessionId"],
            ] {
                if let Some(id) = id.as_str() {
                    assert_eq!(id, own, "a client saw another session's id: {message}");
                }
            }
        }
    }

    // The adapter never received an id it had not minted, and the server
    // dropped nothing.
    let received: Vec<Value> = world
        .record()
        .into_iter()
        .filter(|entry| entry["event"] == "received")
        .collect();
    assert_eq!(
        received.len(),
        3,
        "two prompts and a cancel reached the adapter: {received:?}"
    );
    for entry in &received {
        assert_eq!(
            entry["known"],
            json!(true),
            "the adapter received an id it did not mint: {entry}"
        );
    }
    let answers: Vec<Value> = world
        .record()
        .into_iter()
        .filter(|entry| entry["event"] == "permission-answer")
        .collect();
    assert_eq!(
        answers.len(),
        2,
        "both permission answers reached the adapter: {answers:?}"
    );
    let log = world.log_text();
    assert!(
        !log.contains("message for unknown session"),
        "the access point dropped an adapter message; log:\n{log}"
    );

    drop((first, second));
    server.kill().await.expect("stop the access point");
}

/// Terminal commands run in no sandbox yet, and the access point says so to the
/// client that opens a session and to one that joins it (`specs/ACP.md`
/// § Sandboxing).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_says_at_its_start_that_terminal_commands_have_no_sandbox() {
    let is_notice = |message: &Value| {
        message["params"]["update"]["content"]["text"]
            == "Terminal commands of this session run without a sandbox, with your rights."
    };
    let world = World::new();
    let (mut server, uds) = world.start_access_point(&[&world.adapter]).await;

    let (mut client, session) = Client::open_session(&uds, None).await;
    let notice = client.read_within(NOTICE, "notice at the start", is_notice).await;
    assert_eq!(notice["params"]["sessionId"], session);

    let mut joined = Client::connect(&uds).await;
    let init = json!({"protocolVersion": 1, "clientCapabilities": {}});
    joined.request(1, "initialize", init).await;
    let load = json!({"sessionId": session, "mcpServers": []});
    joined.request(2, "session/load", load).await;
    let notice = joined.read_within(NOTICE, "notice in the history", is_notice).await;
    assert_eq!(notice["params"]["sessionId"], session);

    drop((client, joined));
    server.kill().await.expect("stop the access point");
}

/// Two agents, each with its own adapter process: an adapter that names a
/// session the other adapter serves does not reach that session's client.
/// The access point's session registry holds both adapters' sessions, so
/// this holds only because a message is matched to sessions of the adapter
/// that sent it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_adapter_cannot_reach_a_session_of_another_adapter() {
    let world = World::new();
    let (mut server, uds) = world.start_access_point(&[&world.adapter, &world.other_adapter]).await;

    let (mut victim, victim_session) =
        Client::open_session(&uds, Some("own-sid-acp/default")).await;
    let (mut intruder, intruder_session) =
        Client::open_session(&uds, Some("other-sid-acp/default")).await;

    // The two sessions really are on two adapter processes.
    let minted: Vec<Value> =
        world.record().into_iter().filter(|entry| entry["event"] == "minted").collect();
    let pid_of = |session: &str| {
        minted
            .iter()
            .find(|entry| entry["offered"] == session)
            .unwrap_or_else(|| panic!("session {session} reached no adapter: {minted:?}"))["pid"]
            .clone()
    };
    assert_ne!(
        pid_of(&victim_session),
        pid_of(&intruder_session),
        "each agent has its own adapter process"
    );

    // The intruder's adapter sends an update naming the victim's
    // client-facing session id before it asks for permission; by the time
    // the intruder's prompt completes, the access point has routed it.
    intruder
        .prompt_round_trip(10, &intruder_session, &format!("intrude:{victim_session}"))
        .await;
    // The victim's own round trip reads everything routed to it so far.
    victim.prompt_round_trip(10, &victim_session, "victim").await;

    for client in [&victim, &intruder] {
        for message in &client.seen {
            assert_ne!(
                message["params"]["update"]["content"]["text"], "intrusion",
                "an adapter reached a session of another adapter: {message}"
            );
        }
    }
    let log = world.log_text();
    assert!(
        log.contains("message for unknown session"),
        "the access point must drop the intruding update as unknown; log:\n{log}"
    );

    drop((victim, intruder));
    server.kill().await.expect("stop the access point");
}
