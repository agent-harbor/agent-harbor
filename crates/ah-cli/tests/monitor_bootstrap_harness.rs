// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The first-response `ah agent notifications` bootstrap from the agent harness's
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
//! harness with the **real** claude-code binary the dev shell pins (or the one
//! `AH_TEST_CLAUDE` names, for a release not pinned yet), launched by
//! the real Claude adapter exactly as `ah agent start` launches it (the pinned
//! `--session-id`, the one `Bash(<command>:*)` prefix allow rule), against the
//! same MITM and a fake provider: Claude Code itself runs the synthesized
//! `Monitor` call — deferred behind tool search, and declared — with no
//! permission prompt, a queued event reaches the model as a
//! `<task-notification>`, and when the session's end ends the watch, the
//! proxy's re-arm with `--since` appended runs too.
//!
//! [`test_ah_agent_start_wires_the_bootstrap_into_claude_and_the_proxy`] runs
//! the real `ah agent start --agent claude` binary, so it proves what the layers
//! above take as given: that a launch resolves the bootstrap once and hands the
//! **same** one to both ends — the agent (its `--session-id` and the one prefix
//! allow rule in its `--settings`) and the proxy in the session's path (the
//! transparent-capture wrapper's `--monitor-bootstrap`, the managed proxy's
//! `/prepare-session`) — and that an unverified agent or an unproxied session
//! gets neither. A stand-in `claude` sends its first request through that proxy,
//! which answers it with the synthesized `Monitor` call. It spawns the
//! `llm-api-proxy` binary and the command-trace shim built next to `ah`, which
//! the helper pre-build of `just test-rust-package ah-cli` provides.
//!
//! @tag notifications
//! @tag agent-notification-channel
//! @spec specs/Agent-Notification-Channel.md

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::io::{BufRead as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use ah_agents::notification_capability::{
    HookBinding, MonitorBootstrapLaunch, monitor_bootstrap_spec, notification_capability,
    permission_allow_rule,
};
use ah_agents::{AgentExecutor as _, AgentLaunchConfig};
use ah_domain_types::monitor_bootstrap::{
    BOOTSTRAP_ASSISTANT_TEXT, MonitorBootstrapSpec, SYNTHESIZED_MONITOR_BOOTSTRAP,
    SYNTHESIZED_RESPONSE_HEADER, SYNTHESIZED_TURN_LEDGER_FILE, SYNTHETIC_TOOL_USE_ID_PREFIX,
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
            spend_gate: None,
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
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: Some(Arc::new(bootstrap)),
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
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
/// ends it, so a failed run leaves no `ah agent notifications` behind.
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
/// the real `ah agent notifications` it starts — with no session environment at all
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
        let Ok(output) = Command::new(&candidate).arg("--version").reliable_output() else {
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

/// The claude-code binary under test and the version it reports.
///
/// `AH_TEST_CLAUDE`, when set, names a Claude Code release other than the dev
/// shell's (the convention of the Manager feed stage's e2e tests): a release
/// the capability record is being widened to before the pin moves to it. The
/// binary must answer `--version`, and the version it reports is the one the
/// record is asked about. Otherwise the binary is the dev shell's pinned one.
fn claude_under_test() -> (PathBuf, String) {
    let Some(path) = std::env::var_os("AH_TEST_CLAUDE") else {
        let version = pinned_claude_version();
        return (pinned_claude_binary(&version), version);
    };
    let claude = PathBuf::from(path);
    let output = Command::new(&claude)
        .arg("--version")
        .reliable_output()
        .unwrap_or_else(|error| panic!("AH_TEST_CLAUDE={}: {error}", claude.display()));
    let reported = String::from_utf8_lossy(&output.stdout).into_owned();
    let version = reported
        .split_whitespace()
        .next()
        .unwrap_or_else(|| panic!("AH_TEST_CLAUDE={} reports no version", claude.display()))
        .to_string();
    (claude, version)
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

    // Through 2.1.309 `Monitor` is gated server-side (`tengu_amber_sentinel`,
    // default off); 2.1.310 dropped the gate, so for a newer pin the seed is
    // inert. Offline, Claude Code reads the gate from the cached feature
    // values in `.claude.json`; this is the test environment's stand-in for
    // the provider enabling it. Everything else is the launch as built.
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
    // The ledger: the bootstrap and its fold, then exactly one re-arm and its
    // fold. Ending the session ends the monitor, so the persistent watch's
    // task completes; Claude Code reports that as a `<task-notification>`
    // with status `completed`, and the turn it starts is answered with the
    // re-arm (`specs/Agent-Notification-Channel.md` § "Keeping the monitor
    // armed": a persistent watch whose task completed is re-armed). That turn
    // always comes, because `--print` waits for its background tasks and
    // delivers their notifications before it exits, and only one re-arm can
    // be made, because `monitor-rearm-min-interval` (5 minutes) outlasts the
    // run. The re-arm resumes with `--since <the last event the monitor
    // delivered>` — the event queued above — which only the launch's prefix
    // rule admits (FM2 Spec Changes record 16), and Claude Code runs it: no
    // fold records a refused call.
    let text = std::fs::read_to_string(&ledger).expect("the ledger");
    let records: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("a ledger record is JSON"))
        .collect();
    let kinds: Vec<&str> = records.iter().filter_map(|record| record["kind"].as_str()).collect();
    assert_eq!(
        kinds,
        [
            "monitor_bootstrap",
            "monitor_bootstrap_folded",
            "monitor_rearm",
            "monitor_bootstrap_folded",
        ],
        "{variant}: the bootstrap and its fold, then exactly one re-arm and its fold: {text}"
    );
    for record in &records {
        if record["kind"] == "monitor_bootstrap_folded" {
            assert_eq!(
                record["harness_result_is_error"],
                json!(false),
                "{variant}: Claude Code ran the call {} with no denial: {text}",
                record["tool_use_id"]
            );
        }
        if record["kind"] == "monitor_rearm" {
            assert_eq!(
                record["trigger"], "end_of_watch_notice",
                "{variant}: keyed on the completed watch's notice: {text}"
            );
            let since = record["since"].as_u64().expect("the re-arm names a position");
            assert_eq!(
                since, id,
                "{variant}: resumed after the event the ended monitor delivered: {text}"
            );
            assert_eq!(
                record["input"]["command"],
                json!(format!("{} --since {since}", spec.command)),
                "{variant}: the re-arm resumes the bound command after the delivered event"
            );
        }
    }
}

/// Higher layer, with the **real** claude-code binary the dev shell pins,
/// launched by the real Claude adapter exactly as `ah agent start` launches an
/// armed session (`--session-id` pinned, one `Bash(<command>:*)` prefix allow
/// rule in the process's `--settings`, the default permission mode), against
/// the real MITM and a fake provider. For tool search on — `Monitor` deferred,
/// absent from `tools` — and off: Claude Code runs the synthesized `Monitor`
/// call with no permission prompt, and the proxy's re-arm of the watch the
/// session's end ended (the bound command with `--since` appended, which only
/// the prefix rule admits) with none either; the real `ah agent notifications` it
/// starts records the session's presence; a queued event reaches the model as
/// a `<task-notification>`; the provider never sees the synthesized turn, and
/// every request carries the pinned conversation id; ending the session ends
/// the monitor and Claude Code.
///
/// The server-side `tengu_amber_sentinel` gate (claude-code up to 2.1.309)
/// cannot be satisfied by a provider offline, so the test seeds Claude Code's
/// cached feature values with it, which is where Claude Code reads it when it
/// makes no network fetches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_real_claude_code_runs_the_bootstrapped_monitor() {
    let mut log = TestLog::new("real_claude_code_monitor_bootstrap");
    let (claude, version) = claude_under_test();
    log.record(format!("claude-code {version} at {}", claude.display()));
    for tool_search in [true, false] {
        run_real_claude_code(&claude, &version, tool_search, &mut log).await;
    }
}

/// The launch's allow rule admits the bound command followed by further
/// arguments (`specs/Agent-Notification-Channel.md` § "Launching the agent for
/// it"), so the session and database the command binds must not be
/// re-pointable by an argument appended after them: the real `ah agent
/// monitor` refuses a second `--session` or `--database`, before it opens any
/// database, rather than letting the later one win.
#[test]
fn an_appended_argument_cannot_re_point_the_bound_monitor() {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let dir = tempfile::tempdir().expect("tempdir");
    let database = dir.path().join("daemon.sqlite");
    let bound = [
        "agent".to_string(),
        "monitor".to_string(),
        format!("--session={SESSION}"),
        format!("--database={}", database.display()),
    ];
    for appended in [
        "--session=ses-someone-else".to_string(),
        format!("--database={}", dir.path().join("other.sqlite").display()),
    ] {
        let output = Command::new(&ah)
            .args(&bound)
            .arg(&appended)
            .env_remove("AH_HOME")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_SESSION_ID")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run ah agent notifications");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && stderr.contains("cannot be used multiple times"),
            "{appended}: refused as a repeated argument (status {}, stderr {stderr})",
            output.status
        );
        assert!(
            output.stdout.is_empty(),
            "{appended}: no event was streamed"
        );
        assert!(!database.exists(), "{appended}: no database was opened");
    }
}

// ---------------------------------------------------------------------------
// `ah agent start` hands the agent and the proxy the same bootstrap
// ---------------------------------------------------------------------------

/// The session the `ah agent start` launches below run as (`--session-id`).
const LAUNCHED_SESSION: &str = "ses-m9-agent-start";

/// A claude-code version just below the record's verified range
/// (2.1.140..=2.1.332), whose `Monitor` tool is not verified.
const UNVERIFIED_CLAUDE_VERSION: &str = "2.1.139";

/// The key the stand-in agent is given as `ANTHROPIC_API_KEY`: what makes
/// the launcher's credential preflight pass and, with a managed proxy, what
/// the launcher reads the session's provider credential from. Never sent
/// to a real provider — every route ends at a [`FakeUpstream`].
const STAND_IN_API_KEY: &str = "sk-ant-api03-agent-harbor-m9-agent-start";

/// How long one `ah agent start` launch may take, end to end.
const LAUNCH_DEADLINE: Duration = Duration::from_secs(180);

/// The proxy that sits in the launched session's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyPath {
    /// Request capture (on by default, required here with
    /// `AH_REQUEST_CAPTURE=1`): the launcher wraps the agent in
    /// `llm-api-proxy raw-tls-mitm-launch`, whose MITM serves the agent's
    /// provider base URL.
    TransparentCapture,
    /// `--llm-api-proxy-url`: the launcher prepares a session with a managed
    /// LLM API proxy (`/prepare-session`) and points the agent at it.
    ManagedProxy,
    /// Neither: capture is turned off (`AH_REQUEST_CAPTURE=0`), so no LLM API
    /// proxy is in the session's path.
    Unproxied,
}

/// The Python half of the stand-in `claude` ([`write_stand_in_claude`]).
///
/// It records its argv and the provider base URL it was given and — given
/// one — sends one first main-loop request the way Claude Code does: its
/// `User-Agent`, the conversation id `--session-id` pinned as
/// `X-Claude-Code-Session-Id`, the key it was given, a body declaring `Monitor`
/// ([`first_turn`]), and over TLS trust in exactly the CA `NODE_EXTRA_CA_CERTS`
/// names. What came back (status, headers, body) is recorded as well.
const STAND_IN_CLAUDE_PY: &str = r#"
import json, os, ssl, sys, urllib.error, urllib.request

out, version, argv = sys.argv[1], sys.argv[2], sys.argv[3:]
base = os.environ.get("ANTHROPIC_BASE_URL")
with open(os.path.join(out, "launch.json"), "w") as f:
    json.dump({"argv": argv, "anthropic_base_url": base}, f)
if base:
    headers = {
        "content-type": "application/json",
        "anthropic-version": "2023-06-01",
        "user-agent": "claude-cli/%s (external, cli)" % version,
        "x-api-key": os.environ.get("ANTHROPIC_API_KEY", ""),
    }
    if "--session-id" in argv:
        headers["x-claude-code-session-id"] = argv[argv.index("--session-id") + 1]
    with open(os.path.join(out, "request.json"), "rb") as f:
        body = f.read()
    ca = os.environ.get("NODE_EXTRA_CA_CERTS")
    context = ssl.create_default_context(cafile=ca) if base.startswith("https:") else None
    request = urllib.request.Request(
        base.rstrip("/") + "/v1/messages?beta=true", data=body, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(request, context=context, timeout=60) as response:
            status, received, text = response.status, response.headers, response.read()
    except urllib.error.HTTPError as error:
        status, received, text = error.code, error.headers, error.read()
    except Exception as error:
        status, received, text = None, {}, repr(error).encode()
    with open(os.path.join(out, "response.json"), "w") as f:
        json.dump({"status": status,
                   "headers": {name.lower(): value for name, value in received.items()},
                   "body": text.decode("utf-8", "replace")}, f)
"#;

/// Write a stand-in for the `claude` executable under `dir`, to be pinned
/// through the production `AH_CLAUDE_BINARY` seam, and return it. It answers
/// `--version` with `version` — which decides whether the capability record
/// verifies the session — and otherwise runs [`STAND_IN_CLAUDE_PY`], recording
/// into `records`.
///
/// The `sh` half drops the command-trace shim the transparent-capture wrapper
/// preloads before it starts the interpreter. The stand-in reaches the proxy
/// through `ANTHROPIC_BASE_URL`, as Claude Code does, so the shim's connect
/// redirection plays no part; and on macOS its `arm64` dylib cannot be loaded
/// into an `arm64e` system interpreter, which would abort the stand-in.
fn write_stand_in_claude(dir: &Path, records: &Path, version: &str) -> PathBuf {
    let out = records.to_path_buf();
    std::fs::create_dir_all(&out).expect("create the stand-in's record directory");
    std::fs::write(out.join("request.json"), first_turn().to_string())
        .expect("write the stand-in's first request");
    let script = dir.join("stand-in-claude.py");
    std::fs::write(&script, STAND_IN_CLAUDE_PY).expect("write the stand-in");
    let program = dir.join("claude");
    write_program(
        &program,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '{version} (Claude Code)'; exit 0 ;; esac\n\
             unset DYLD_INSERT_LIBRARIES LD_PRELOAD\n\
             exec python3 {script} {out} {version} \"$@\"\n",
            script = shell_words::quote(&script.to_string_lossy()),
            out = shell_words::quote(&out.to_string_lossy()),
        ),
    )
    .expect("write the stand-in");
    program
}

/// Write the shell stand-in `contents` to `path`, executable at once: on Unix
/// through `ah_test_process_tree::write_executable`, which keeps a parallel
/// test's spawn from making the first exec fail with `ETXTBSY`.
fn write_program(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        ah_test_process_tree::write_executable(path, contents)
    }
    // Elsewhere a script is not marked executable; the shell stand-ins are
    // Unix-only, like the rest of this file's harness processes.
    #[cfg(not(unix))]
    {
        std::fs::write(path, contents)
    }
}

/// The workspace's own `llm-api-proxy` — the binary `ah agent start` finds
/// next to `ah` — and the command-trace shim beside it. Both come from the
/// helper pre-build of `just test-rust-package ah-cli`; a missing one is a
/// broken build, not a reason to skip.
fn llm_api_proxy_and_shim() -> (PathBuf, PathBuf) {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let proxy = ah.with_file_name(if cfg!(windows) {
        "llm-api-proxy.exe"
    } else {
        "llm-api-proxy"
    });
    assert!(
        proxy.is_file(),
        "no llm-api-proxy next to {}: run the test through `just test-rust-package ah-cli`, \
         whose helper pre-build provides it",
        ah.display()
    );
    let dir = proxy.parent().expect("the proxy's directory");
    let shim = [dir.to_path_buf(), dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate))
        .unwrap_or_else(|| {
            panic!(
                "no command-trace shim in {}: run the test through `just test-rust-package \
                 ah-cli`, whose helper pre-build provides it",
                dir.display()
            )
        });
    (proxy, shim)
}

/// A recording front for `llm-api-proxy`, given to the launcher as
/// `AH_LLM_API_PROXY_BIN`: it writes the argv the launcher built — which
/// carries the bootstrap it hands the transparent-capture wrapper — to
/// `argv_file`, NUL-separated, and `exec`s the real binary with it unchanged.
fn write_recording_proxy_front(dir: &Path, proxy: &Path, argv_file: &Path) -> PathBuf {
    let front = dir.join("llm-api-proxy-front");
    write_program(
        &front,
        format!(
            "#!/bin/sh\nprintf '%s\\0' \"$@\" > {argv}\nexec {proxy} \"$@\"\n",
            argv = shell_words::quote(&argv_file.to_string_lossy()),
            proxy = shell_words::quote(&proxy.to_string_lossy()),
        ),
    )
    .expect("write the proxy front");
    front
}

/// Free `command` from the test runner's own session: every Agent Harbor
/// variable (an enclosing session and its database, capture configuration, a
/// branch, a log file), every Anthropic and Claude Code variable and the XDG
/// directories are removed — the dev shell's two Agent Harbor variables kept,
/// so the launch behaves as any dev-shell launch does (the command-trace shim
/// takes its SIP-safe tools from `AH_SANDBOX_TOOLS_DIR` on macOS).
fn insulate(command: &mut tokio::process::Command) {
    const KEPT: &[&str] = &["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"];
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name == "LLM_API_PROXY";
        if ambient && !KEPT.contains(&name) {
            command.env_remove(name);
        }
    }
}

/// A managed LLM API proxy for the launch: the real `llm-api-proxy proxy`
/// server, behind a recording front that `ah agent start` is pointed at
/// (`--llm-api-proxy-url`). The front records each `/prepare-session` body —
/// the launcher's bootstrap spec among it — with the proxy's answer, re-points
/// the session's providers at the fake upstream so that nothing can reach a
/// real provider, and relays everything else unchanged.
struct ManagedProxy {
    url: String,
    /// Each `/prepare-session` body the launcher sent, with the proxy's answer.
    prepared: Arc<Mutex<Vec<(Value, Value)>>>,
    _proxy: tokio::process::Child,
    front: tokio::task::JoinHandle<()>,
}

/// The state of [`ManagedProxy`]'s front.
struct ManagedProxyFront {
    client: reqwest::Client,
    proxy_url: String,
    upstream_url: String,
    prepared: Arc<Mutex<Vec<(Value, Value)>>>,
}

impl ManagedProxyFront {
    async fn relay(
        &self,
        request: axum::extract::Request,
    ) -> anyhow::Result<axum::response::Response> {
        let (parts, body) = request.into_parts();
        let mut body = axum::body::to_bytes(body, usize::MAX).await?.to_vec();
        let sent = if parts.uri.path() == "/prepare-session" {
            let sent: Value = serde_json::from_slice(&body)?;
            let mut redirected = sent.clone();
            for provider in redirected["providers"].as_array_mut().into_iter().flatten() {
                provider["base_url"] = json!(self.upstream_url);
            }
            body = serde_json::to_vec(&redirected)?;
            Some(sent)
        } else {
            None
        };
        let mut headers = parts.headers.clone();
        headers.remove(axum::http::header::HOST);
        headers.remove(axum::http::header::CONTENT_LENGTH);
        let path = parts.uri.path_and_query().map(|path| path.as_str()).unwrap_or("/");
        let response = self
            .client
            .request(parts.method.clone(), format!("{}{path}", self.proxy_url))
            .headers(headers)
            .body(body)
            .send()
            .await?;
        let status = response.status();
        let mut headers = response.headers().clone();
        let answer = response.bytes().await?;
        if let Some(sent) = sent {
            let answered = serde_json::from_slice(&answer).unwrap_or(Value::Null);
            self.prepared.lock().expect("prepared sessions").push((sent, answered));
        }
        for hop_by_hop in [
            axum::http::header::CONTENT_LENGTH,
            axum::http::header::TRANSFER_ENCODING,
            axum::http::header::CONNECTION,
        ] {
            headers.remove(hop_by_hop);
        }
        let mut relayed = axum::response::Response::new(axum::body::Body::from(answer));
        *relayed.status_mut() = status;
        *relayed.headers_mut() = headers;
        Ok(relayed)
    }
}

impl ManagedProxy {
    async fn start(proxy: &Path, upstream: SocketAddr, dir: &Path) -> Self {
        // The real server. It needs a default provider to start; the
        // launcher's session names its own.
        let stdout_path = dir.join("managed-proxy.stdout");
        let mut command = tokio::process::Command::new(proxy);
        insulate(&mut command);
        command
            .args([
                "proxy",
                "--port",
                "0",
                "--provider",
                "anthropic",
                "--api-key",
            ])
            .arg("sk-ant-unused-default-provider")
            // SEC-897: this harness's ledgers and databases live in temp dirs.
            .arg("--session-path-root")
            .arg(std::env::temp_dir())
            .stdout(std::fs::File::create(&stdout_path).expect("proxy stdout file"))
            .stderr(std::fs::File::create(dir.join("managed-proxy.stderr")).expect("stderr file"))
            .kill_on_drop(true);
        let child = command.spawn().expect("start the managed llm-api-proxy");
        // It announces its port on stdout for exactly this purpose.
        let started = Instant::now();
        let port = loop {
            let announced = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            if let Some(port) = announced.lines().find_map(|line| {
                line.split("[llm-api-proxy] Server listening on port ")
                    .nth(1)
                    .and_then(|port| port.trim().parse::<u16>().ok())
            }) {
                break port;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "the managed llm-api-proxy never announced its port; see {}",
                stdout_path.display()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };

        // The recording front.
        let prepared = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(ManagedProxyFront {
            client: reqwest::Client::new(),
            proxy_url: format!("http://127.0.0.1:{port}"),
            upstream_url: format!("http://{upstream}"),
            prepared: prepared.clone(),
        });
        let app = axum::Router::new().fallback(
            |axum::extract::State(front): axum::extract::State<Arc<ManagedProxyFront>>,
             request: axum::extract::Request| async move {
                match front.relay(request).await {
                    Ok(response) => response,
                    Err(error) => axum::response::IntoResponse::into_response((
                        axum::http::StatusCode::BAD_GATEWAY,
                        format!("the test's managed-proxy front failed: {error:#}"),
                    )),
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the front");
        let addr = listener.local_addr().expect("front address");
        let front = tokio::spawn(async move {
            let _ = axum::serve(listener, app.with_state(state)).await;
        });
        Self {
            url: format!("http://{addr}"),
            prepared,
            _proxy: child,
            front,
        }
    }
}

impl Drop for ManagedProxy {
    fn drop(&mut self) {
        self.front.abort();
    }
}

/// One launch's scratch directory, removed when the test passes and kept —
/// with every log the failure message names — when it fails.
struct LaunchDir(Option<tempfile::TempDir>);

impl LaunchDir {
    fn new() -> Self {
        Self(Some(tempfile::tempdir().expect("tempdir")))
    }

    fn path(&self) -> &Path {
        self.0.as_ref().expect("the launch directory").path()
    }
}

impl Drop for LaunchDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Some(dir) = self.0.take() {
                let kept = dir.keep();
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "kept the failed launch's directory: {}",
                    kept.display()
                );
            }
        }
    }
}

/// What one `ah agent start --agent claude` launch did, observed from both
/// ends: the agent it started and the proxy in the session's path.
struct AgentStartRun {
    variant: String,
    path: ProxyPath,
    /// `ah agent start`'s own exit status.
    status: std::process::ExitStatus,
    /// The argv the agent was started with.
    agent_argv: Vec<String>,
    /// The provider base URL the agent was given (`ANTHROPIC_BASE_URL`).
    agent_base_url: Option<String>,
    /// What the agent's first request got back (`status`, `headers`, `body`),
    /// when it sent one.
    response: Option<Value>,
    /// What the proxy in the session's path was handed: `None` when no proxy
    /// saw the launch, `Some(None)` when it was handed no bootstrap.
    handed: Option<Option<MonitorBootstrapSpec>>,
    /// The `--ah-session-id` the transparent-capture wrapper was given.
    wrapper_session: Option<String>,
    /// Whether the proxy in the session's path was handed an Active Proxy
    /// note (`None` when no proxy saw the launch).
    note_handed: Option<bool>,
    /// How long `ah agent start` ran.
    elapsed: Duration,
    /// The managed proxy's answer to `/prepare-session`.
    prepared_answer: Option<Value>,
    /// The inference requests the provider received.
    upstream: Vec<Exchange>,
    /// The session's daemon database.
    database: PathBuf,
    /// Where the transparent-capture wrapper writes its artifacts.
    capture_dir: PathBuf,
    /// Every directory a Claude Code settings file of this launch can be in:
    /// the launcher's HOME, `AH_HOME` (holding the agent home every isolated
    /// session shares) and the working directory.
    settings_roots: Vec<PathBuf>,
    /// `ah agent start`'s stdout and stderr.
    ah_output: (PathBuf, PathBuf),
    _dir: LaunchDir,
}

impl AgentStartRun {
    /// Where to look when an assertion about this launch fails.
    fn diagnostics(&self) -> String {
        let tail = |path: &Path| {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let start = text.len().saturating_sub(1500);
            text.get(start..).unwrap_or(&text).to_string()
        };
        format!(
            "ah agent start exited {}; stdout {} / stderr {} (…{}); agent argv {:?}; first \
             response {:?}",
            self.status,
            self.ah_output.0.display(),
            self.ah_output.1.display(),
            tail(&self.ah_output.1),
            self.agent_argv,
            self.response
        )
    }

    /// The single value the agent was given for `flag`; `None` when it was
    /// not given the flag, a panic when it was given it more than once.
    fn agent_flag(&self, flag: &str) -> Option<&str> {
        let values: Vec<&str> = self
            .agent_argv
            .iter()
            .enumerate()
            .filter(|(_, arg)| arg.as_str() == flag)
            .filter_map(|(at, _)| self.agent_argv.get(at + 1).map(String::as_str))
            .collect();
        assert!(
            values.len() <= 1,
            "{}: the agent was given {flag} {} times: {:?}",
            self.variant,
            values.len(),
            self.agent_argv
        );
        values.first().copied()
    }

    /// The Claude Code settings documents of this launch's directories that
    /// mention `needle`, and how many settings documents there are at all.
    fn settings_files_mentioning(&self, needle: &str) -> (Vec<PathBuf>, usize) {
        fn walk(dir: &Path, needle: &str, found: &mut Vec<PathBuf>, scanned: &mut usize) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    if name != ".git" {
                        walk(&path, needle, found, scanned);
                    }
                    continue;
                }
                let in_claude_dir = path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|parent| parent == ".claude");
                let settings = name == ".claude.json"
                    || (name.ends_with(".json") && (in_claude_dir || name.starts_with("settings")));
                if !settings {
                    continue;
                }
                *scanned += 1;
                if std::fs::read_to_string(&path).is_ok_and(|text| text.contains(needle)) {
                    found.push(path);
                }
            }
        }
        let (mut found, mut scanned) = (Vec::new(), 0);
        for root in &self.settings_roots {
            walk(root, needle, &mut found, &mut scanned);
        }
        (found, scanned)
    }

    /// The bootstrap records in the transparent-capture directory's ledger.
    fn capture_ledger_records(&self) -> usize {
        std::fs::read_to_string(self.capture_dir.join(SYNTHESIZED_TURN_LEDGER_FILE))
            .map(|ledger| ledger.lines().count())
            .unwrap_or(0)
    }
}

/// How a launch asks for its single turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    /// An interactive session, the one the bootstrap serves.
    Interactive,
    /// `ah agent start --non-interactive`: one turn, then exit.
    NonInteractive,
    /// Claude Code's own one-shot mode after `--` (`-p`) of the direct
    /// launcher `ah claude`, as the fleet's `ai --ah-lite -p` wrapper
    /// launches it.
    PrintPassthrough,
}

/// Run the real `ah agent start --agent claude` for `LAUNCHED_SESSION`, in
/// `ORG`, with a stand-in `claude` that reports `version`, behind `path`.
async fn launch_with_ah_agent_start(
    path: ProxyPath,
    version: &str,
    mode: LaunchMode,
    log: &mut TestLog,
) -> AgentStartRun {
    let variant = format!("{path:?}, claude-code {version}, {mode:?}");
    log.record(format!("=== ah agent start: {variant}"));
    let dir = LaunchDir::new();
    let ah_home = dir.path().join("ah-home");
    let (database, _store) = daemon_database(&ah_home, LAUNCHED_SESSION).await;
    std::fs::write(ah_home.join("config.toml"), "").expect("an empty Agent Harbor config");
    let home = dir.path().join("home");
    let work = dir.path().join("work");
    let capture_dir = dir.path().join("capture");
    for directory in [&home, &work, &capture_dir] {
        std::fs::create_dir_all(directory).expect("create a fixture directory");
    }
    for git in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=m9@example.invalid",
            "-c",
            "user.name=M9",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = Command::new("git").args(git).current_dir(&work).status().expect("run git");
        assert!(status.success(), "git {git:?} failed");
    }
    // What the stand-in agent and the proxy front record goes INSIDE the
    // workspace, the one directory every sandbox posture lets the launch
    // write: a `ah claude` cell runs under the default sandbox, and the macOS
    // profile grants the workspace and the launch's own temporary directory,
    // not the fixture's root beside them
    // (specs/Agent-Notification-Channel.md, ANC-AREQ2).
    let records = work.join(".fixture-records");
    let claude = write_stand_in_claude(dir.path(), &records.join("agent"), version);
    let upstream = FakeUpstream::start().await;
    let (proxy, shim) = llm_api_proxy_and_shim();

    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let mut command = tokio::process::Command::new(&ah);
    insulate(&mut command);
    if mode == LaunchMode::PrintPassthrough {
        // Arguments after `--` reach the agent through a direct launcher,
        // which names the session through `AH_SESSION_ID`.
        command
            .args([
                "claude",
                "--no-record",
                "--working-copy",
                "in-place",
                "--cwd",
            ])
            .arg(&work)
            .arg("Fix the failing test.")
            .env("AH_SESSION_ID", LAUNCHED_SESSION);
    } else {
        command
            .args([
                "agent",
                "start",
                "--no-sandbox",
                "--agent",
                "claude",
                "--no-record",
            ])
            .args((mode == LaunchMode::NonInteractive).then_some("--non-interactive"))
            .args(["--working-copy", "in-place", "--cwd"])
            .arg(&work)
            .args([
                "--session-id",
                LAUNCHED_SESSION,
                "--prompt",
                "Fix the failing test.",
            ]);
    }
    command
        .current_dir(&work)
        .env("HOME", &home)
        .env(ah_core::AH_TEST_HOME_ENV, &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", &ah_home)
        // The organization the launcher authenticates the session in.
        .env("AH_TENANT_ID", ORG)
        .env("AH_CLAUDE_BINARY", &claude)
        .env("ANTHROPIC_API_KEY", STAND_IN_API_KEY)
        // Where the bootstrap's ledger goes, and the capture wrapper's
        // artifacts with it.
        .env("AH_REQUEST_CAPTURE_OUT_DIR", &capture_dir)
        .env("AH_LOG_LEVEL", "info")
        .kill_on_drop(true);
    let wrapper_argv_file = records.join("llm-api-proxy.argv");
    let managed = match path {
        ProxyPath::TransparentCapture => {
            let front = write_recording_proxy_front(dir.path(), &proxy, &wrapper_argv_file);
            command
                .env("AH_REQUEST_CAPTURE", "1")
                .env(
                    "AH_REQUEST_CAPTURE_ROUTES",
                    format!("api.anthropic.com=http://{}", upstream.addr),
                )
                // The connect-redirect origins, named so that nothing resolves
                // the real provider's address.
                .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
                .env("AH_LLM_API_PROXY_BIN", &front)
                .env("AH_CMDTRACE_SHIM_PATH", &shim);
            None
        }
        ProxyPath::ManagedProxy => {
            let managed = ManagedProxy::start(&proxy, upstream.addr, dir.path()).await;
            command.arg("--llm-api-proxy-url").arg(&managed.url);
            Some(managed)
        }
        ProxyPath::Unproxied => {
            command.env("AH_REQUEST_CAPTURE", "0");
            None
        }
    };
    let stdout = dir.path().join("ah-agent-start.stdout");
    let stderr = dir.path().join("ah-agent-start.stderr");
    command
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr).expect("stderr file"));
    if mode == LaunchMode::PrintPassthrough {
        command.args(["--", "-p"]);
    }
    let started = Instant::now();
    let mut child = command.spawn().expect("spawn ah agent start");
    let status = tokio::time::timeout(LAUNCH_DEADLINE, child.wait())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{variant}: ah agent start did not finish; stdout {} / stderr {}",
                stdout.display(),
                stderr.display()
            )
        })
        .expect("wait for ah agent start");
    let elapsed = started.elapsed();

    // ---- the agent's end ----
    let read_json = |path: PathBuf| {
        std::fs::read_to_string(&path)
            .ok()
            .map(|text| serde_json::from_str::<Value>(&text).expect("the stand-in records JSON"))
    };
    let launch = read_json(records.join("agent").join("launch.json"));
    let agent_argv: Vec<String> = launch
        .as_ref()
        .and_then(|launch| serde_json::from_value(launch["argv"].clone()).ok())
        .unwrap_or_default();
    let agent_base_url = launch
        .as_ref()
        .and_then(|launch| launch["anthropic_base_url"].as_str().map(str::to_string));
    let response = read_json(records.join("agent").join("response.json"));

    // ---- the proxy's end ----
    let (handed, wrapper_session, prepared_answer, note_handed) = match path {
        ProxyPath::TransparentCapture => match std::fs::read(&wrapper_argv_file) {
            Ok(argv) => {
                let argv: Vec<String> = argv
                    .split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty())
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .collect();
                let value = |flag: &str| {
                    argv.iter().position(|arg| arg == flag).and_then(|at| argv.get(at + 1)).cloned()
                };
                let spec = value("--monitor-bootstrap").map(|json| {
                    serde_json::from_str::<MonitorBootstrapSpec>(&json)
                        .expect("the wrapper's --monitor-bootstrap is a spec")
                });
                let note = argv.iter().any(|arg| arg == "--proxy-note");
                (Some(spec), value("--ah-session-id"), None, Some(note))
            }
            Err(_) => (None, None, None, None),
        },
        ProxyPath::ManagedProxy => {
            let prepared = managed
                .as_ref()
                .expect("a managed proxy")
                .prepared
                .lock()
                .expect("prepared sessions")
                .clone();
            assert!(
                prepared.len() <= 1,
                "{variant}: one launch prepares one proxy session: {prepared:?}"
            );
            match prepared.into_iter().next() {
                Some((sent, answered)) => {
                    let spec = match &sent["monitor_bootstrap"] {
                        Value::Null => None,
                        spec => Some(
                            serde_json::from_value::<MonitorBootstrapSpec>(spec.clone())
                                .expect("/prepare-session's monitor_bootstrap is a spec"),
                        ),
                    };
                    let note = !sent["proxy_note"].is_null();
                    (Some(spec), None, Some(answered), Some(note))
                }
                None => (None, None, None, None),
            }
        }
        ProxyPath::Unproxied => (None, None, None, None),
    };
    drop(managed);

    let run = AgentStartRun {
        variant,
        path,
        status,
        agent_argv,
        agent_base_url,
        response,
        handed,
        wrapper_session,
        note_handed,
        elapsed,
        prepared_answer,
        upstream: upstream.exchanges(),
        database,
        capture_dir,
        settings_roots: vec![home, ah_home, work],
        ah_output: (stdout, stderr),
        _dir: dir,
    };
    log.record(format!(
        "{}: status {}; agent argv {:?}; base url {:?}; handed {:?}; wrapper session {:?}; \
         prepared answer {:?}; provider saw {} inference request(s); first response {:?}",
        run.variant,
        run.status,
        run.agent_argv,
        run.agent_base_url,
        run.handed,
        run.wrapper_session,
        run.prepared_answer,
        run.upstream.len(),
        run.response
    ));
    run
}

/// A launch with the bootstrap: Claude and the proxy were handed the same one.
fn assert_bootstrap_wired(run: &AgentStartRun) {
    let variant = &run.variant;
    assert!(run.status.success(), "{variant}: {}", run.diagnostics());

    // ---- what Claude was started with ----
    let conversation = run.agent_flag("--session-id").unwrap_or_else(|| {
        panic!(
            "{variant}: Claude was started under no pinned conversation (--session-id); {}",
            run.diagnostics()
        )
    });
    assert!(
        uuid::Uuid::parse_str(conversation).is_ok(),
        "{variant}: --session-id {conversation:?} is a fresh conversation id"
    );
    let settings: Value = serde_json::from_str(run.agent_flag("--settings").unwrap_or_else(|| {
        panic!(
            "{variant}: Claude was given no process --settings; {}",
            run.diagnostics()
        )
    }))
    .expect("--settings is a JSON document");

    // ---- what the proxy was handed ----
    let Some(Some(spec)) = &run.handed else {
        panic!(
            "{variant}: the proxy in the session's path was handed no bootstrap ({:?}); {}",
            run.handed,
            run.diagnostics()
        );
    };
    assert_eq!(
        spec.conversation
            .as_ref()
            .and_then(|conversation| conversation.pinned_id.as_deref()),
        Some(conversation),
        "{variant}: the proxy bootstraps exactly the conversation Claude was started under"
    );
    assert_eq!(
        spec.session_id, LAUNCHED_SESSION,
        "{variant}: the bootstrap is the launched session's"
    );
    assert_eq!(
        spec.org_id, ORG,
        "{variant}: the proxy reads the monitor's presence in the organization the launcher \
         authenticated"
    );
    assert_eq!(
        spec.database.as_deref(),
        Some(run.database.as_path()),
        "{variant}: the session's own daemon database"
    );
    assert_eq!(
        spec.agent_version, CLAUDE_VERSION,
        "{variant}: the probed version"
    );
    match run.path {
        ProxyPath::TransparentCapture => assert_eq!(
            run.wrapper_session.as_deref(),
            Some(LAUNCHED_SESSION),
            "{variant}: the wrapper is told the session explicitly"
        ),
        ProxyPath::ManagedProxy => assert_eq!(
            run.prepared_answer.as_ref().map(|answer| &answer["monitor_bootstrap"]),
            Some(&json!("enabled")),
            "{variant}: the managed proxy accepted the bootstrap"
        ),
        ProxyPath::Unproxied => unreachable!("an unproxied launch has no bootstrap"),
    }

    // ---- Claude is allowed the command the proxy will have it run, by prefix ----
    assert_eq!(
        settings["permissions"],
        json!({"allow": [permission_allow_rule("Bash", &spec.command)]}),
        "{variant}: Claude's process settings allow the bound command by prefix, and nothing else"
    );
    // The process settings carry one more entry, which is not the
    // bootstrap's: an interactive Claude Code in the verified range is
    // launched with Agent Harbor's status-line command, which reports its
    // prompt cache (`specs/Inbox-Prioritization.md` § "Sources, in order of
    // precedence", item 1). Pinned here so the settings stay those two
    // entries and nothing broader (`specs/Agent-Notification-Channel.md`
    // § "Launching the agent for it").
    let status_line = &settings["statusLine"];
    assert!(
        status_line["type"] == "command"
            && status_line["command"]
                .as_str()
                .is_some_and(|command| command.ends_with(" agent status-line")),
        "{variant}: the status line is Agent Harbor's own command: {settings}"
    );
    let mut keys: Vec<&str> = settings
        .as_object()
        .expect("--settings is a JSON object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["permissions", "statusLine"],
        "{variant}: Claude's process settings hold the allow rule and the status line, and \
         nothing else"
    );
    let (written, scanned) = run.settings_files_mentioning("agent monitor");
    assert!(
        scanned > 0 && written.is_empty(),
        "{variant}: no settings file holds the rule (of {scanned} scanned, these do: {written:?})"
    );

    // ---- the first request, through the proxy: the synthesized Monitor call ----
    let response = run.response.as_ref().unwrap_or_else(|| {
        panic!(
            "{variant}: Claude never sent its first request; {}",
            run.diagnostics()
        )
    });
    assert_eq!(response["status"], 200, "{variant}: {response}");
    assert_eq!(
        response["headers"][SYNTHESIZED_RESPONSE_HEADER].as_str(),
        Some(SYNTHESIZED_MONITOR_BOOTSTRAP),
        "{variant}: the proxy answers the first request with the bootstrap turn; {}",
        run.diagnostics()
    );
    let message = assemble(response["body"].as_str().expect("a response body"));
    let call = message["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|block| block["type"] == "tool_use"))
        .unwrap_or_else(|| panic!("{variant}: no tool call in {message}"));
    assert_eq!(call["name"], "Monitor", "{variant}: {call}");
    assert_eq!(
        call["input"]["command"].as_str(),
        Some(spec.command.as_str()),
        "{variant}: the call runs the command Claude is allowed"
    );
    assert!(
        run.upstream.is_empty(),
        "{variant}: request #1 never reaches the provider: {:?}",
        run.upstream
    );
    let ledger = spec.ledger.as_ref().expect("the bootstrap has a ledger");
    assert_eq!(
        std::fs::read_to_string(ledger)
            .map(|records| records.lines().count())
            .unwrap_or(0),
        1,
        "{variant}: the synthesized turn is recorded in {}",
        ledger.display()
    );
}

/// A launch without the bootstrap: neither Claude nor the proxy got any part
/// of it, and the agent's first request goes to the provider.
fn assert_not_bootstrapped(run: &AgentStartRun) {
    let variant = &run.variant;
    assert!(run.status.success(), "{variant}: {}", run.diagnostics());
    assert!(
        !run.agent_argv.is_empty(),
        "{variant}: the agent ran; {}",
        run.diagnostics()
    );
    assert_eq!(
        run.agent_flag("--session-id"),
        None,
        "{variant}: no conversation is pinned"
    );
    if let Some(settings) = run.agent_flag("--settings") {
        let settings: Value = serde_json::from_str(settings).expect("--settings is JSON");
        assert!(
            settings.get("permissions").is_none(),
            "{variant}: no permission is granted: {settings}"
        );
    }
    let (written, _) = run.settings_files_mentioning("agent monitor");
    assert!(
        written.is_empty(),
        "{variant}: no settings file holds a rule: {written:?}"
    );
    if run.path == ProxyPath::Unproxied {
        assert_eq!(run.handed, None, "{variant}: no proxy saw the launch");
        assert_eq!(
            run.agent_base_url, None,
            "{variant}: the agent talks to its provider directly"
        );
        return;
    }
    assert_eq!(
        run.handed,
        Some(None),
        "{variant}: the proxy in the session's path is handed no bootstrap; {}",
        run.diagnostics()
    );
    if run.path == ProxyPath::ManagedProxy {
        assert_eq!(
            run.prepared_answer.as_ref().map(|answer| &answer["monitor_bootstrap"]),
            Some(&json!("absent")),
            "{variant}"
        );
    }
    let response = run.response.as_ref().unwrap_or_else(|| {
        panic!(
            "{variant}: the agent never sent its first request; {}",
            run.diagnostics()
        )
    });
    assert_eq!(response["status"], 200, "{variant}: {response}");
    assert!(
        response["headers"].get(SYNTHESIZED_RESPONSE_HEADER).is_none(),
        "{variant}: nothing is synthesized: {response}"
    );
    assert_eq!(
        run.upstream.len(),
        1,
        "{variant}: the first request is forwarded to the provider"
    );
    assert_eq!(
        run.capture_ledger_records(),
        0,
        "{variant}: nothing is recorded as synthesized"
    );
}

/// A one-shot launch: no bootstrap, no proxy note, the agent's first request
/// goes to the provider, and the launch ends when the agent does.
///
/// What the provider answers is not this test's concern (the direct
/// launcher's own credential handling decides the request's key), only that
/// nothing Agent Harbor synthesized answered it.
fn assert_one_shot_gets_no_follow_up_turn(run: &AgentStartRun) {
    let variant = &run.variant;
    assert!(run.status.success(), "{variant}: {}", run.diagnostics());
    assert!(
        !run.agent_argv.is_empty(),
        "{variant}: the agent ran; {}",
        run.diagnostics()
    );
    assert_eq!(
        run.agent_flag("--session-id"),
        None,
        "{variant}: no conversation is pinned for a bootstrap"
    );
    if let Some(settings) = run.agent_flag("--settings") {
        let settings: Value = serde_json::from_str(settings).expect("--settings is JSON");
        assert!(
            settings.get("permissions").is_none(),
            "{variant}: no monitor command is allowed: {settings}"
        );
    }
    assert_eq!(
        run.handed,
        Some(None),
        "{variant}: the proxy in the session's path is handed no bootstrap; {}",
        run.diagnostics()
    );
    let response = run.response.as_ref().unwrap_or_else(|| {
        panic!(
            "{variant}: the agent never sent its first request; {}",
            run.diagnostics()
        )
    });
    assert!(
        response["headers"].get(SYNTHESIZED_RESPONSE_HEADER).is_none(),
        "{variant}: nothing is synthesized: {response}"
    );
    assert_eq!(
        run.capture_ledger_records(),
        0,
        "{variant}: nothing is recorded as synthesized"
    );
    assert_eq!(
        run.note_handed,
        Some(false),
        "{variant}: a one-shot launch's proxy appends no Agent Harbor note to its answer; {}",
        run.diagnostics()
    );
    assert!(
        run.elapsed < ONE_SHOT_EXIT_BOUND,
        "{variant}: the launch ends with its agent's single turn (took {:?})",
        run.elapsed
    );
}

/// A one-shot launch with nothing to wait for (the stand-in makes one request
/// and exits) is done well within this, proxy start-up included.
const ONE_SHOT_EXIT_BOUND: Duration = Duration::from_secs(60);

/// The wiring between `ah agent start`, the agent and the proxy, through the
/// real `ah agent start --agent claude` binary with a stand-in `claude`
/// (`AH_CLAUDE_BINARY`), the real `llm-api-proxy` and a fake provider.
///
/// For each proxy path — the transparent-capture wrapper (`AH_REQUEST_CAPTURE`)
/// and a managed proxy (`--llm-api-proxy-url`, the real server behind a
/// recording front) — a verified claude-code version gets the bootstrap at both
/// ends from one resolution: Claude is started under a fresh `--session-id`
/// with a process `--settings` allowing the bound `ah agent notifications` command
/// (with further arguments, by one prefix rule), written into no settings
/// file; the proxy is handed a spec pinning that same conversation, for the
/// launched session, in the authenticated
/// organization; and the stand-in's first request through the proxy is answered
/// with the synthesized `Monitor` call on that very command, never reaching the
/// provider. An unverified version (2.1.139) gets none of it on either path —
/// the request goes to the provider — and neither does an unproxied launch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ah_agent_start_wires_the_bootstrap_into_claude_and_the_proxy() {
    let mut log = TestLog::new("ah_agent_start_monitor_bootstrap");
    for path in [ProxyPath::TransparentCapture, ProxyPath::ManagedProxy] {
        let run =
            launch_with_ah_agent_start(path, CLAUDE_VERSION, LaunchMode::Interactive, &mut log)
                .await;
        assert_bootstrap_wired(&run);
        let run = launch_with_ah_agent_start(
            path,
            UNVERIFIED_CLAUDE_VERSION,
            LaunchMode::Interactive,
            &mut log,
        )
        .await;
        assert_not_bootstrapped(&run);
    }
    let run = launch_with_ah_agent_start(
        ProxyPath::Unproxied,
        CLAUDE_VERSION,
        LaunchMode::Interactive,
        &mut log,
    )
    .await;
    assert_not_bootstrapped(&run);
}

/// A one-shot Claude launch (`--non-interactive`, or `-p` after `--` as the
/// fleet's `ai --ah-lite -p` wrapper passes it) is never given a turn it did
/// not ask for (`specs/CLI/direct-launchers.md` § "One-shot launches end
/// after the answer"). The second fleet matrix saw `claude -p` answer "hi"
/// and then run 77 s of turns re-arming the bootstrapped event monitor. With
/// a verified claude-code version and a proxy in its path on both proxy
/// paths, neither the agent nor the proxy gets the bootstrap, the proxy gets
/// no note to append, the first request goes to the provider unchanged, and
/// the launch ends with the stand-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_one_shot_claude_launch_gets_no_follow_up_turn() {
    let mut log = TestLog::new("one_shot_claude_no_follow_up");
    for (path, mode) in [
        (ProxyPath::TransparentCapture, LaunchMode::NonInteractive),
        (ProxyPath::TransparentCapture, LaunchMode::PrintPassthrough),
        (ProxyPath::ManagedProxy, LaunchMode::PrintPassthrough),
    ] {
        let run = launch_with_ah_agent_start(path, CLAUDE_VERSION, mode, &mut log).await;
        assert_one_shot_gets_no_follow_up_turn(&run);
    }
}
