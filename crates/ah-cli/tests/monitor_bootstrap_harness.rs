// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The first-response `ah agent monitor` bootstrap from the agent harness's
//! side (`specs/Agent-Notification-Channel.md` § "Proxy first-response monitor
//! bootstrap", milestone M9) — the **higher layer** over
//! `crates/llm-api-proxy/tests/monitor_bootstrap.rs`.
//!
//! A fake Claude Code harness talks to the real transparent-capture MITM in
//! front of a fake provider. When the proxy answers its first request with the
//! synthesized `Monitor` call, the harness does what Claude Code's `Monitor`
//! tool does: it runs the call's command through a shell, in the environment
//! `ah agent start` leaves an agent (no `AH_HOME`, no `AH_DAEMON_DB_PATH`, no
//! `AH_SESSION_ID`), and treats every stdout line as an event delivered into
//! the conversation. Everything past the shell is real: the `ah` binary, its
//! `agent monitor` subcommand, a daemon database migrated by the real schemas,
//! and the queue's own append API.
//!
//! What only this layer can show: the bound command actually starts a monitor
//! that reads the right session from the right database without any session
//! environment; that monitor records its presence, so a restarted proxy does
//! not bootstrap a second one; a queued event reaches the harness as one line;
//! and the monitor exits — withdrawing its presence — when the session ends.
//!
//! [`test_real_claude_code_runs_the_bootstrapped_monitor`] replaces the fake
//! harness with the **real** claude-code binary the dev shell pins, launched by
//! the real Claude adapter exactly as `ah agent start` launches it (the pinned
//! `--session-id`, the one exact `Bash(<command>)` allow rule), against the same
//! MITM and a fake provider: Claude Code itself runs the synthesized `Monitor`
//! call — deferred behind tool search, and declared — with no permission prompt,
//! and a queued event reaches the model as a `<task-notification>`.
//!
//! @tag notifications
//! @tag agent-notification-channel
//! @spec specs/Agent-Notification-Channel.md

#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::io::{BufRead as _, Write as _};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use ah_agents::notification_capability::{
    HookBinding, MonitorBootstrapLaunch, monitor_bootstrap_spec, notification_capability,
};
use ah_agents::{AgentExecutor as _, AgentLaunchConfig};
use ah_domain_types::monitor_bootstrap::{
    BOOTSTRAP_ASSISTANT_TEXT, MonitorBootstrapSpec, SYNTHESIZED_RESPONSE_HEADER,
    SYNTHETIC_TOOL_USE_ID_PREFIX,
};
use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, EventKind, EventSeverity, MonitorPresence,
    NewEvent, NotificationStore,
};
use llm_api_proxy::mitm::{MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir};
use llm_api_proxy::monitor_bootstrap::MonitorBootstrap;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const ORG: &str = "11111111-1111-1111-1111-111111111111";
const SESSION: &str = "ses-m9-harness";
const PROVIDER_HOST: &str = "api.anthropic.test";
const CLAUDE_VERSION: &str = "2.1.272";
const KIND: &str = "session.finished";

/// The Claude Code conversation id the launcher pinned for the fake-harness
/// test's session.
const CONVERSATION: &str = "5d0c7a1b-9e2f-4a3b-8c4d-6e7f8a9b0c1d";

/// How long the harness waits on a real process. Generous, because a cold `ah`
/// start on a loaded machine is slow; the assertions are about *whether*
/// something happens, never how fast.
const DEADLINE: Duration = Duration::from_secs(90);

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-monitor-bootstrap-harness-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or_default();
        let path = dir.join(format!("{name}-{}-{unique}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// One request the fake provider received: its request line, lower-cased
/// headers and body.
#[derive(Debug, Clone)]
struct Exchange {
    request_line: String,
    headers: HashMap<String, String>,
    body: Value,
}

impl Exchange {
    /// Whether this is an inference request (`POST /v1/messages`), as opposed
    /// to the harness's other calls to its API base (connectivity checks,
    /// token counting).
    fn is_inference(&self) -> bool {
        let mut words = self.request_line.split_whitespace();
        let (method, path) = (words.next(), words.next().unwrap_or_default());
        method == Some("POST") && path.split('?').next() == Some("/v1/messages")
    }
}

/// A plain-HTTP fake provider that records every request and answers each
/// with one `ok` text block — an Anthropic SSE stream when the request
/// streams, a JSON message otherwise.
struct FakeUpstream {
    addr: SocketAddr,
    received: Arc<Mutex<Vec<Exchange>>>,
}

impl FakeUpstream {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let received = Arc::new(Mutex::new(Vec::new()));
        let sink = received.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let sink = sink.clone();
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let header_end = loop {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
                    let request_line = head.lines().next().unwrap_or_default().to_string();
                    let headers: HashMap<String, String> = head
                        .lines()
                        .skip(1)
                        .filter_map(|line| line.split_once(':'))
                        .map(|(name, value)| (name.trim().to_lowercase(), value.trim().to_string()))
                        .collect();
                    let length: usize = headers
                        .get("content-length")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(0);
                    let mut body = buffer[header_end..].to_vec();
                    while body.len() < length {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            break;
                        }
                        body.extend_from_slice(&chunk[..read]);
                    }
                    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let streaming = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
                    sink.lock().expect("upstream log").push(Exchange {
                        request_line,
                        headers,
                        body,
                    });
                    let (content_type, payload) = provider_reply(streaming);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\
                         connection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { addr, received }
    }

    /// Every inference request the provider received ([`Exchange::is_inference`]).
    fn exchanges(&self) -> Vec<Exchange> {
        self.received
            .lock()
            .expect("upstream log")
            .iter()
            .filter(|exchange| exchange.is_inference())
            .cloned()
            .collect()
    }

    fn requests(&self) -> Vec<Value> {
        self.exchanges().into_iter().map(|exchange| exchange.body).collect()
    }
}

/// The provider's answer: one `ok` text block that ends the turn.
fn provider_reply(streaming: bool) -> (&'static str, String) {
    let message = json!({"id": "msg_up", "type": "message", "role": "assistant",
        "model": "claude-opus-4-7", "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 1, "output_tokens": 1}});
    if !streaming {
        return ("application/json", message.to_string());
    }
    let events = [
        (
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_up",
            "type": "message", "role": "assistant", "model": "claude-opus-4-7", "content": [],
            "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "ok"}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": {"output_tokens": 1}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ];
    let sse = events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect::<String>();
    ("text/event-stream", sse)
}

/// The real MITM, bootstrapping `spec`, in front of a fresh fake provider.
struct Proxy {
    upstream: FakeUpstream,
    client: reqwest::Client,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    addr: SocketAddr,
    ca_cert_path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Proxy {
    async fn start(spec: &MonitorBootstrapSpec) -> Self {
        Self::start_for_host(spec, PROVIDER_HOST).await
    }

    /// The MITM, serving the provider under `host` (the name the agent's
    /// TLS client asks for).
    async fn start_for_host(spec: &MonitorBootstrapSpec, host: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let upstream = FakeUpstream::start().await;
        let ca = generate_ca("agent-harbor-m9-harness-ca").expect("CA");
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, dir.path()).expect("write CA");
        let bootstrap = MonitorBootstrap::new(spec.clone()).expect("bootstrap");
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("address"),
            ca_cert_path: ca_cert_path.clone(),
            ca_key_path,
            routes: HashMap::from([(
                host.to_string(),
                MitmRoute {
                    upstream_base_url: format!("http://{}", upstream.addr),
                    custom_backend_base_url: None,
                },
            )]),
            upstream_ca_cert_path: None,
            enable_http2: false,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: Some(Arc::new(bootstrap)),
            task_tracker: None,
        })
        .await
        .expect("bind the MITM");
        let addr = mitm.local_addr().expect("MITM address");
        let task = tokio::spawn(mitm.run());
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .http1_only()
            .tls_built_in_root_certs(false)
            .add_root_certificate(
                reqwest::Certificate::from_pem(ca.cert_pem.as_bytes()).expect("CA cert"),
            )
            .resolve(PROVIDER_HOST, addr)
            .timeout(Duration::from_secs(60))
            .build()
            .expect("client");
        Self {
            upstream,
            client,
            task,
            addr,
            ca_cert_path,
            _dir: dir,
        }
    }

    /// POST as the session's own top-level Claude Code conversation.
    async fn send(&self, body: &Value) -> reqwest::Response {
        self.client
            .post(format!("https://{PROVIDER_HOST}/v1/messages?beta=true"))
            .header(
                "user-agent",
                format!("claude-cli/{CLAUDE_VERSION} (external, cli)"),
            )
            .header("x-claude-code-session-id", CONVERSATION)
            .header("x-api-key", "sk-ant-test")
            .json(body)
            .send()
            .await
            .expect("send through the MITM")
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The `Monitor` tool as claude-code 2.1.272 declares it (session-length
/// variant).
fn monitor_tool() -> Value {
    json!({"name": "Monitor", "description": "Start a background monitor.",
        "input_schema": {"type": "object", "additionalProperties": false,
            "required": ["description", "timeout_ms", "persistent"],
            "properties": {
                "description": {"type": "string"},
                "timeout_ms": {"type": "number", "minimum": 1000, "maximum": 3600000, "default": 300000},
                "persistent": {"type": "boolean", "default": false},
                "command": {"type": "string"}}}})
}

fn first_turn() -> Value {
    json!({"model": "claude-opus-4-7", "max_tokens": 64000, "stream": true,
           "thinking": {"type": "adaptive"},
           "tools": [{"name": "Bash", "input_schema": {"type": "object",
                        "properties": {"command": {"type": "string"}}, "required": ["command"]}},
                     monitor_tool()],
           "messages": [{"role": "user", "content": "Fix the failing test."}]})
}

/// The synthesized turn, assembled from its SSE stream the way Claude Code
/// assembles it: the tool call's input is built from its deltas.
fn assemble(sse: &str) -> Value {
    let mut content: Vec<Value> = Vec::new();
    let mut partial = String::new();
    for frame in sse.split("\n\n") {
        let Some(data) = frame.lines().find_map(|line| line.strip_prefix("data: ")) else {
            continue;
        };
        let data: Value = serde_json::from_str(data).expect("SSE data is JSON");
        match data["type"].as_str() {
            Some("content_block_start") => {
                content.push(data["content_block"].clone());
                partial.clear();
            }
            Some("content_block_delta") => {
                let block = content.last_mut().expect("a delta inside a block");
                match data["delta"]["type"].as_str() {
                    Some("text_delta") => {
                        block["text"] = json!(format!(
                            "{}{}",
                            block["text"].as_str().unwrap_or_default(),
                            data["delta"]["text"].as_str().unwrap_or_default()
                        ));
                    }
                    Some("input_json_delta") => {
                        partial.push_str(data["delta"]["partial_json"].as_str().unwrap_or_default())
                    }
                    _ => {}
                }
            }
            Some("content_block_stop") => {
                let block = content.last_mut().expect("a stop inside a block");
                if block["type"] == "tool_use" {
                    block["input"] = serde_json::from_str(&partial).expect("tool input JSON");
                }
            }
            _ => {}
        }
    }
    json!({"role": "assistant", "content": content})
}

/// The harness's monitor process, killed if the test fails before the session
/// ends it, so a failed run leaves no `ah agent monitor` behind.
struct MonitorProcess(std::process::Child);

impl Drop for MonitorProcess {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn wait_for(deadline: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    condition()
}

/// A fake Claude Code harness runs the proxy's synthesized `Monitor` call, and
/// the real `ah agent monitor` it starts — with no session environment at all
/// — streams the session's queue: its presence keeps a restarted proxy from
/// bootstrapping again, a queued event reaches the harness as one stdout line,
/// the tool result goes upstream folded, and the monitor exits and withdraws
/// its presence when the session ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_harness_runs_the_synthesized_call_and_ah_agent_monitor_delivers_events() {
    let mut log = TestLog::new("monitor_bootstrap_harness");
    let dir = tempfile::tempdir().expect("tempdir");

    // ---- a daemon database under a custom AH_HOME, migrated for real ----
    let (database, store) = daemon_database(&dir.path().join("custom-ah-home"), SESSION).await;

    // ---- the spec the launcher resolves for claude-code 2.1.272 ----
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let binding = HookBinding::new(SESSION, &database)
        .and_then(|binding| binding.with_tenant(ORG))
        .expect("binding");
    let capability = notification_capability(&ah_core::AgentType::ClaudeCode, Some(CLAUDE_VERSION));
    let spec = monitor_bootstrap_spec(
        &capability,
        &ah,
        &binding,
        Some(dir.path().join("capture").join("synthesized-turns.jsonl")),
        Some(CONVERSATION.to_string()),
    )
    .expect("claude-code 2.1.272's Monitor tool is verified");
    log.record(format!("bound command: {}", spec.command));
    let proxy = Proxy::start(&spec).await;

    // ---- request #1: the proxy answers with the synthesized Monitor call ----
    let response = proxy.send(&first_turn()).await;
    assert!(response.headers().get(SYNTHESIZED_RESPONSE_HEADER).is_some());
    let sse = response.text().await.expect("SSE body");
    let assistant = assemble(&sse);
    let call = assistant["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|block| block["type"] == "tool_use"))
        .cloned()
        .expect("a tool call");
    assert_eq!(call["name"], "Monitor");
    assert!(
        call["id"]
            .as_str()
            .is_some_and(|id| id.starts_with(SYNTHETIC_TOOL_USE_ID_PREFIX))
    );
    assert_eq!(call["input"]["persistent"], true);
    let command = call["input"]["command"].as_str().expect("command").to_string();
    assert!(
        proxy.upstream.requests().is_empty(),
        "no request #1 upstream"
    );

    // ---- the harness runs the call, as Claude Code's Monitor does ----
    let home = dir.path().join("agent-home");
    std::fs::create_dir_all(&home).expect("agent home");
    let stderr = std::fs::File::create(dir.path().join("monitor.stderr")).expect("stderr file");
    let mut monitor = MonitorProcess(
        Command::new("/bin/sh")
            .arg("-c")
            .arg(&command)
            // The environment `ah agent start` leaves the agent: the scrub removes
            // the session and the database, the organization stays.
            .env_remove("AH_HOME")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_SESSION_ID")
            .env("AH_TENANT_ID", ORG)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .expect("run the synthesized command"),
    );
    let stdout = monitor.0.stdout.take().expect("monitor stdout");
    let (lines_tx, lines) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });

    // ---- the monitor records its presence ----
    let presence = MonitorPresence::open_read_only(&database).await.expect("open presence");
    let mut attached = false;
    let started = Instant::now();
    while started.elapsed() < DEADLINE {
        if presence
            .attached(ORG, SESSION, chrono::Utc::now())
            .await
            .expect("read presence")
        {
            attached = true;
            break;
        }
        assert!(
            monitor.0.try_wait().expect("poll the monitor").is_none(),
            "the monitor exited before attaching; stderr in {}",
            dir.path().join("monitor.stderr").display()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(attached, "the session's own monitor records its presence");

    // ---- a restarted proxy sees the attached monitor and does not bootstrap ----
    let restarted = Proxy::start(&spec).await;
    let response = restarted.send(&first_turn()).await;
    assert!(
        response.headers().get(SYNTHESIZED_RESPONSE_HEADER).is_none(),
        "a proxy restarted mid-session must not start a second monitor"
    );
    assert_eq!(
        restarted.upstream.requests().len(),
        1,
        "it forwards the request instead"
    );

    // ---- request #2 carries the tool result and goes upstream, folded ----
    let mut second = first_turn();
    second["messages"] = json!([
        {"role": "user", "content": "Fix the failing test."},
        assistant,
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call["id"],
            "content": "Monitor started (task t-harness, persistent — runs until TaskStop or session end)."}]}
    ]);
    let _ = proxy.send(&second).await.text().await;
    let forwarded = proxy.upstream.requests();
    assert_eq!(forwarded.len(), 1, "request #2 reaches the provider");
    let text = forwarded[0]["messages"].to_string();
    assert!(!text.contains(SYNTHETIC_TOOL_USE_ID_PREFIX), "{text}");
    assert!(
        text.contains("t-harness") && text.contains("agent monitor"),
        "{text}"
    );

    // ---- a queued event reaches the harness as one line ----
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(
        EventKind::new(KIND).expect("kind"),
        AdmissionClass::SpawnedSessionProgress,
    );
    let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
    let id = queue
        .append(
            ORG,
            SESSION,
            NewEvent::substrate(
                EventKind::new(KIND).expect("kind"),
                EventSeverity::Info,
                "executor:builder-02",
                "reviewer session ses-child finished",
            ),
        )
        .await
        .expect("append an event")
        .id;
    let line = lines.recv_timeout(DEADLINE).expect("the event reaches the harness");
    log.record(format!("monitor line: {line}"));
    let event: Value = serde_json::from_str(&line).expect("one event per line");
    assert_eq!(event["id"], json!(id));
    assert_eq!(event["kind"], KIND);
    assert_eq!(event["summary"], "reviewer session ses-child finished");

    // ---- the session ends: the monitor exits and withdraws its presence ----
    sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ? AND org_id = ?")
        .bind(SESSION)
        .bind(ORG)
        .execute(store.pool())
        .await
        .expect("end the session");
    let mut status = None;
    assert!(
        wait_for(DEADLINE, || {
            status = monitor.0.try_wait().expect("poll the monitor");
            status.is_some()
        }),
        "the monitor exits when its session ends"
    );
    assert!(
        status.expect("exited").success(),
        "end of session is a clean exit"
    );
    assert!(
        !presence
            .attached(ORG, SESSION, chrono::Utc::now())
            .await
            .expect("read presence"),
        "an exited monitor withdraws its presence"
    );
    let ledger =
        std::fs::read_to_string(dir.path().join("capture").join("synthesized-turns.jsonl"))
            .expect("the ledger");
    assert_eq!(
        ledger.lines().count(),
        2,
        "the bootstrap and its fold are recorded: {ledger}"
    );
}

// ---------------------------------------------------------------------------
// The real claude-code binary
// ---------------------------------------------------------------------------

/// The claude-code version the dev shell pins (`claude-code-default` in
/// `nix/agent-versions.nix`).
fn pinned_claude_version() -> String {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nix/agent-versions.nix");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    text.lines()
        .find_map(|line| {
            let value = line.trim().strip_prefix("claude-code-default")?.trim();
            let value = value.strip_prefix('=')?.trim().trim_end_matches(';').trim();
            Some(value.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| panic!("{} pins no claude-code-default", path.display()))
}

/// The `claude` executable on `PATH` that reports the pinned version: the
/// dev shell's own. The test runs only inside the dev shell, which puts it
/// there; finding none is a broken environment, not a reason to skip.
fn pinned_claude_binary(version: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("claude");
        if !candidate.is_file() {
            continue;
        }
        let Ok(output) = Command::new(&candidate).arg("--version").output() else {
            continue;
        };
        let reported = String::from_utf8_lossy(&output.stdout).into_owned();
        if reported.split_whitespace().next() == Some(version) {
            return candidate;
        }
    }
    panic!(
        "no `claude` on PATH reports the dev-shell-pinned version {version}; run the test inside \
         the dev shell (./scripts/nix-env.sh)"
    );
}

/// A daemon database under `ah_home`, migrated by the real schemas, with
/// `session` recorded as running in [`ORG`].
async fn daemon_database(ah_home: &std::path::Path, session: &str) -> (PathBuf, NotificationStore) {
    std::fs::create_dir_all(ah_home).expect("AH_HOME");
    let database = ah_home.join("daemon.sqlite");
    let url = format!("sqlite:{}", database.display());
    drop(
        ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("migrate the local database"),
    );
    let store = NotificationStore::open_at_url(&url).await.expect("migrate notifications");
    sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
        .bind(session)
        .bind("running")
        .bind("2026-10-16T00:00:00Z")
        .bind(ORG)
        .execute(store.pool())
        .await
        .expect("record the session");
    (database, store)
}

/// The agent process, killed — with its whole process group (the adapter
/// runs Claude Code under a `sh` that feeds it the prompt, and Claude Code
/// starts the monitor) — if the test fails before it exits.
struct AgentProcess(tokio::process::Child);

impl Drop for AgentProcess {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.id() {
            // The child leads its own process group (`process_group(0)`).
            // SAFETY: `kill` has no memory-safety preconditions; a stale pid
            // only yields ESRCH.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
        let _ = self.0.start_kill();
    }
}

/// The content blocks of `body`'s messages that belong to a synthesized turn:
/// a tool call with the reserved id, or the result of one.
fn synthesized_blocks(body: &Value) -> Vec<Value> {
    let reserved =
        |id: &Value| id.as_str().is_some_and(|id| id.starts_with(SYNTHETIC_TOOL_USE_ID_PREFIX));
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| match block["type"].as_str() {
            Some("tool_use") => reserved(&block["id"]),
            Some("tool_result") => reserved(&block["tool_use_id"]),
            _ => false,
        })
        .cloned()
        .collect()
}

/// One run of the real claude-code binary under the bootstrap, with tool
/// search on (`Monitor` deferred: not in `tools`, only announced) or off
/// (`Monitor` declared).
async fn run_real_claude_code(
    claude: &std::path::Path,
    version: &str,
    tool_search: bool,
    log: &mut TestLog,
) {
    let variant = if tool_search {
        "tool search on (deferred Monitor)"
    } else {
        "tool search off (declared Monitor)"
    };
    log.record(format!("=== {variant}"));
    let dir = tempfile::tempdir().expect("tempdir");
    let session = if tool_search {
        "ses-m9-real-deferred"
    } else {
        "ses-m9-real-declared"
    };
    let (database, store) = daemon_database(&dir.path().join("custom-ah-home"), session).await;

    // ---- the spec and the launch, exactly as `ah agent start` resolves them ----
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let binding = HookBinding::new(session, &database)
        .and_then(|binding| binding.with_tenant(ORG))
        .expect("binding");
    let capability = notification_capability(&ah_core::AgentType::ClaudeCode, Some(version));
    let conversation = uuid::Uuid::new_v4().to_string();
    let ledger = dir.path().join("capture").join("synthesized-turns.jsonl");
    let spec = monitor_bootstrap_spec(
        &capability,
        &ah,
        &binding,
        Some(ledger.clone()),
        Some(conversation.clone()),
    )
    .expect("the pinned claude-code's Monitor tool is verified");
    let launch = MonitorBootstrapLaunch::for_spec(&capability, &spec);
    let proxy = Proxy::start_for_host(&spec, "localhost").await;

    // ---- the real Claude adapter builds the command ----
    let home = dir.path().join("claude-home");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let config = AgentLaunchConfig::new(&home)
        .working_dir(&work)
        .prompt("Say hi.")
        .interactive(false)
        // The default permission mode, not `--dangerously-skip-permissions`:
        // the allow rule must carry the call on its own, as it must wherever
        // bypass mode is refused (managed settings can disable it).
        .unrestricted(false)
        .copy_credentials(false)
        .api_server(format!("https://localhost:{}", proxy.addr.port()))
        .api_key("sk-ant-api03-agent-harbor-m9-test")
        // The MITM's CA, trusted the way `ah agent start`'s capture wrapper
        // has the agent trust it.
        .env("NODE_EXTRA_CA_CERTS", proxy.ca_cert_path.to_string_lossy())
        .env("AH_TENANT_ID", ORG)
        // Offline: no telemetry or feature-flag fetches; the cached flags in
        // `.claude.json` (below) are read instead.
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_GB_DISK_CACHE_WHEN_TELEMETRY_OFF", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env(
            "ENABLE_TOOL_SEARCH",
            if tool_search { "true" } else { "false" },
        )
        // `--print` waits for background tasks; bound the wait so a failed
        // run cannot hang the test.
        .env("CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS", "180000")
        .monitor_bootstrap(launch);
    let agent = ah_agents::claude::ClaudeAgent::with_binary_path(claude.to_string_lossy());
    let mut command = agent.prepare_launch(config).await.expect("prepare the Claude launch");

    // `Monitor` is gated server-side (`tengu_amber_sentinel`, default off).
    // Offline, Claude Code reads the gate from the cached feature values in
    // `.claude.json`; this is the test environment's stand-in for the
    // provider enabling it. Everything else is the launch as built.
    let claude_json = home.join(".claude.json");
    let mut seeded: Value = serde_json::from_str(
        &std::fs::read_to_string(&claude_json).expect("the adapter seeded .claude.json"),
    )
    .expect(".claude.json is JSON");
    seeded["cachedGrowthBookFeatures"] = json!({"tengu_amber_sentinel": true});
    std::fs::write(
        &claude_json,
        serde_json::to_vec_pretty(&seeded).expect("encode"),
    )
    .expect("write");
    // The allow rule travels in this process's `--settings`, never in a file.
    let args: Vec<String> = command
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let process_settings = args
        .iter()
        .position(|arg| arg == "--settings")
        .and_then(|at| args.get(at + 1))
        .cloned()
        .unwrap_or_else(|| "<no --settings>".to_string());
    log.record(format!("{variant}: --settings {process_settings}"));

    // The environment `ah agent start` leaves the agent: the scrub removes the
    // session and the database; the organization stays.
    command
        .env_remove("AH_HOME")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SESSION_ID")
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let stdout_path = dir.path().join("claude.stdout");
    let stderr_path = dir.path().join("claude.stderr");
    command
        .stdout(std::fs::File::create(&stdout_path).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"));
    let mut claude_process = AgentProcess(command.spawn().expect("spawn claude"));
    let diagnostics = |proxy: &Proxy| {
        let tail = |path: &std::path::Path| {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let start = text.len().saturating_sub(1200);
            text.get(start..).unwrap_or(&text).to_string()
        };
        format!(
            "claude stdout {} (…{}) / stderr {} (…{}); provider saw {} request(s): {}",
            stdout_path.display(),
            tail(&stdout_path),
            stderr_path.display(),
            tail(&stderr_path),
            proxy.upstream.exchanges().len(),
            proxy
                .upstream
                .requests()
                .iter()
                .map(|body| {
                    // The folded note says what the harness answered the
                    // synthesized call; otherwise show the latest message.
                    let messages = body["messages"].to_string();
                    let shown = messages
                        .find("[Agent Harbor]")
                        .map(|at| &messages[at..])
                        .unwrap_or_else(|| {
                            let tail = messages.len().saturating_sub(800);
                            messages.get(tail..).unwrap_or(&messages)
                        });
                    shown.chars().take(800).collect::<String>()
                })
                .collect::<Vec<_>>()
                .join(" | ")
        )
    };

    // ---- Claude Code runs the synthesized Monitor call: the monitor attaches ----
    let presence = MonitorPresence::open_read_only(&database).await.expect("open presence");
    let started = Instant::now();
    let mut attached = false;
    while started.elapsed() < DEADLINE {
        if presence
            .attached(ORG, session, chrono::Utc::now())
            .await
            .expect("read presence")
        {
            attached = true;
            break;
        }
        if let Some(status) = claude_process.0.try_wait().expect("poll claude") {
            panic!(
                "{variant}: claude exited ({status}) before the bootstrapped monitor attached; {}",
                diagnostics(&proxy)
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        attached,
        "{variant}: Claude Code ran the synthesized Monitor call, so the session's own monitor \
         records its presence; {}",
        diagnostics(&proxy)
    );

    // ---- a queued event reaches the model as a task notification ----
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(
        EventKind::new(KIND).expect("kind"),
        AdmissionClass::SpawnedSessionProgress,
    );
    let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
    let id = queue
        .append(
            ORG,
            session,
            NewEvent::substrate(
                EventKind::new(KIND).expect("kind"),
                EventSeverity::Info,
                "executor:builder-02",
                "reviewer session ses-child finished",
            ),
        )
        .await
        .expect("append an event")
        .id;
    let event_reached_model = || {
        proxy.upstream.requests().iter().any(|body| {
            let text = body["messages"].to_string();
            text.contains("task-notification")
                && text.contains("reviewer session ses-child finished")
        })
    };
    let started = Instant::now();
    while started.elapsed() < DEADLINE && !event_reached_model() {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        event_reached_model(),
        "{variant}: the queued event {id} reaches the model as a task notification; {}",
        diagnostics(&proxy)
    );

    // ---- the session ends: the monitor exits, Claude Code finishes ----
    sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ? AND org_id = ?")
        .bind(session)
        .bind(ORG)
        .execute(store.pool())
        .await
        .expect("end the session");
    let status = tokio::time::timeout(DEADLINE, claude_process.0.wait())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{variant}: claude did not finish after the session ended; {}",
                diagnostics(&proxy)
            )
        })
        .expect("wait for claude");
    assert!(
        status.success(),
        "{variant}: claude exits cleanly; {}",
        diagnostics(&proxy)
    );
    assert!(
        !presence
            .attached(ORG, session, chrono::Utc::now())
            .await
            .expect("read presence"),
        "{variant}: the exited monitor withdrew its presence"
    );

    // ---- what the provider saw ----
    let exchanges = proxy.upstream.exchanges();
    log.record(format!(
        "{variant}: provider saw {} request(s)",
        exchanges.len()
    ));
    assert!(
        !exchanges.is_empty(),
        "{variant}: request #2 reached the provider"
    );
    for exchange in &exchanges {
        // The synthesized turn — its assistant text, its tool call and that
        // call's result — never reaches the provider. (Claude Code's own
        // end-of-watch notification names the call's id in its text, which is
        // the harness's, not the synthesized turn.)
        let synthesized = synthesized_blocks(&exchange.body);
        assert!(
            synthesized.is_empty() && !exchange.body.to_string().contains(BOOTSTRAP_ASSISTANT_TEXT),
            "{variant}: the provider is never shown the synthesized turn: {synthesized:?}"
        );
        assert_eq!(
            exchange.headers.get("x-claude-code-session-id").map(String::as_str),
            Some(conversation.as_str()),
            "{variant}: Claude Code runs the conversation the launcher pinned; headers {:?}",
            exchange.headers
        );
    }
    let first = &exchanges[0].body;
    let first_text = first["messages"].to_string();
    assert!(
        first_text.contains("[Agent Harbor] Agent Harbor started its event notification monitor")
            && first_text.contains("The harness answered: Monitor started"),
        "{variant}: request #2 carries the folded note with the harness's own answer — the call \
         ran, with no permission prompt or denial: {}",
        first_text.chars().take(3000).collect::<String>()
    );
    let declared: Vec<&str> = first["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    if tool_search {
        assert!(
            !declared.contains(&"Monitor") && declared.contains(&"ToolSearch"),
            "{variant}: Monitor was deferred, not declared: {declared:?}"
        );
    } else {
        assert!(declared.contains(&"Monitor"), "{variant}: {declared:?}");
    }
    let records = std::fs::read_to_string(&ledger).expect("the ledger");
    assert_eq!(
        records.lines().count(),
        2,
        "{variant}: the bootstrap and its fold are recorded: {records}"
    );
}

/// Higher layer, with the **real** claude-code binary the dev shell pins,
/// launched by the real Claude adapter exactly as `ah agent start` launches an
/// armed session (`--session-id` pinned, one exact `Bash(<command>)` allow rule
/// in the process's `--settings`, the default permission mode), against the real
/// MITM and a fake provider. For tool search on — `Monitor` deferred, absent
/// from `tools` — and off: Claude Code runs the synthesized `Monitor` call with
/// no permission prompt; the real `ah agent monitor` it starts records the
/// session's presence; a queued event reaches the model as a
/// `<task-notification>`; the provider never sees the synthesized turn, and
/// every request carries the pinned conversation id; ending the session ends
/// the monitor and Claude Code.
///
/// The server-side `tengu_amber_sentinel` gate cannot be satisfied by a
/// provider offline, so the test seeds Claude Code's cached feature values with
/// it, which is where Claude Code reads it when it makes no network fetches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_real_claude_code_runs_the_bootstrapped_monitor() {
    let mut log = TestLog::new("real_claude_code_monitor_bootstrap");
    let version = pinned_claude_version();
    let claude = pinned_claude_binary(&version);
    log.record(format!("claude-code {version} at {}", claude.display()));
    for tool_search in [true, false] {
        run_real_claude_code(&claude, &version, tool_search, &mut log).await;
    }
}
