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
    HookBinding, monitor_bootstrap_spec, notification_capability,
};
use ah_domain_types::monitor_bootstrap::{
    MonitorBootstrapSpec, SYNTHESIZED_RESPONSE_HEADER, SYNTHETIC_TOOL_USE_ID_PREFIX,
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

/// A plain-HTTP fake provider that records request bodies and answers each
/// with one text block.
struct FakeUpstream {
    addr: SocketAddr,
    received: Arc<Mutex<Vec<Value>>>,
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
                    let head = String::from_utf8_lossy(&buffer[..header_end]).to_lowercase();
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse().ok())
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
                    sink.lock()
                        .expect("upstream log")
                        .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
                    let payload = json!({"id": "msg_up", "type": "message", "role": "assistant",
                        "model": "claude-opus-4-7", "content": [{"type": "text", "text": "ok"}],
                        "stop_reason": "end_turn", "stop_sequence": null,
                        "usage": {"input_tokens": 1, "output_tokens": 1}})
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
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

    fn requests(&self) -> Vec<Value> {
        self.received.lock().expect("upstream log").clone()
    }
}

/// The real MITM, bootstrapping `spec`, in front of a fresh fake provider.
struct Proxy {
    upstream: FakeUpstream,
    client: reqwest::Client,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    _dir: tempfile::TempDir,
}

impl Proxy {
    async fn start(spec: &MonitorBootstrapSpec) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let upstream = FakeUpstream::start().await;
        let ca = generate_ca("agent-harbor-m9-harness-ca").expect("CA");
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, dir.path()).expect("write CA");
        let bootstrap = MonitorBootstrap::new(spec.clone(), ORG).expect("bootstrap");
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("address"),
            ca_cert_path,
            ca_key_path,
            routes: HashMap::from([(
                PROVIDER_HOST.to_string(),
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
            _dir: dir,
        }
    }

    async fn send(&self, body: &Value) -> reqwest::Response {
        self.client
            .post(format!("https://{PROVIDER_HOST}/v1/messages?beta=true"))
            .header(
                "user-agent",
                format!("claude-cli/{CLAUDE_VERSION} (external, cli)"),
            )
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
    let ah_home = dir.path().join("custom-ah-home");
    std::fs::create_dir_all(&ah_home).expect("AH_HOME");
    let database = ah_home.join("daemon.sqlite");
    let url = format!("sqlite:{}", database.display());
    drop(
        ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("migrate the local database"),
    );
    let store = NotificationStore::open_at_url(&url).await.expect("migrate notifications");
    sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
        .bind(SESSION)
        .bind("running")
        .bind("2026-10-16T00:00:00Z")
        .bind(ORG)
        .execute(store.pool())
        .await
        .expect("record the session");

    // ---- the spec the launcher resolves for claude-code 2.1.272 ----
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let binding = HookBinding::new(SESSION, &database).expect("binding");
    let capability = notification_capability(&ah_core::AgentType::ClaudeCode, Some(CLAUDE_VERSION));
    let spec = monitor_bootstrap_spec(
        &capability,
        &ah,
        &binding,
        Some(dir.path().join("capture").join("synthesized-turns.jsonl")),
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
