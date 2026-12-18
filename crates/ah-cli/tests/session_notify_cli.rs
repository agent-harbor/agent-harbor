// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session notify` (ANC-AREQ8, `specs/CLI/session.md` § ah session
//! notify): the real `ah` binary against the production REST server over a
//! real SQLite file, read back by the real `ah agent notifications` process.
//!
//! The server runs in this test's process; `ah` runs as a child with
//! `--api-base-url` naming it (Remote Mode), so the command takes the same
//! REST route on a daemon, a hub or a remote server. The monitor reads the
//! same database file the server writes, as a session's own reader does.
//!
//! @tag agent-notification-channel
//! @tag integration
//! @spec specs/Agent-Notification-Channel.md

#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::{DefaultServerDependencies, TaskController},
    state::AppState,
};
use async_trait::async_trait;

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-session-notify-test-logs");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct IdleAgent;

#[async_trait]
impl TaskController for IdleAgent {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

struct Fixture {
    base_url: String,
    state: AppState,
    database: PathBuf,
    ah_home: PathBuf,
    config: PathBuf,
    handle: tokio::task::JoinHandle<()>,
    temp: tempfile::TempDir,
}

impl Fixture {
    async fn start() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let database = temp.path().join("rest.sqlite");
        let ah_home = temp.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).expect("AH_HOME");
        let config = temp.path().join("config.toml");
        std::fs::write(&config, "").expect("empty config");
        let server_config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: database.to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            ..ServerConfig::default()
        };
        let mut state = DefaultServerDependencies::new_read_only(server_config)
            .await
            .expect("dependencies")
            .into_state();
        state.task_controller = Some(Arc::new(IdleAgent));
        let mut bind_config = state.config.clone();
        bind_config.bind_addr = "127.0.0.1:0".parse().expect("addr");
        let server = Server::with_state(bind_config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            bound.serve().await.expect("server runs");
        });
        let fixture = Self {
            base_url,
            state,
            database,
            ah_home,
            config,
            handle,
            temp,
        };
        let client = reqwest::Client::new();
        for _ in 0..200 {
            if client
                .get(format!("{}/api/v1/healthz", fixture.base_url))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                return fixture;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the server did not become healthy");
    }

    async fn set_status(&self, session_id: &str, status: SessionStatus) {
        let mut internal = self
            .state
            .session_store
            .get_session(session_id)
            .await
            .expect("read session")
            .expect("session exists");
        internal.session.status = status;
        self.state
            .session_store
            .update_session(session_id, &internal)
            .await
            .expect("update session");
    }

    async fn live_session(&self) -> String {
        let workspace = self.temp.path().join(format!("workspace-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).expect("workspace");
        let client = RestClient::from_url(&self.base_url, AuthConfig::default()).expect("client");
        let task = client.create_task(&task_request(&workspace)).await.expect("create task");
        let session_id = task.session_ids.first().cloned().expect("session id");
        self.set_status(&session_id, SessionStatus::Running).await;
        session_id
    }

    /// `ah` isolated from the developer's own state, addressing this server.
    fn ah(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("AH_TENANT_ID", TenantContext::default().org_id().as_str())
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("RUST_LOG")
            .arg("--config")
            .arg(&self.config)
            .stdin(Stdio::null());
        command
    }

    /// `ah --api-base-url <server> [--json] session notify <args>`.
    fn notify(&self, json: bool, args: &[&str]) -> std::process::Output {
        let mut command = self.ah();
        command.args(["--api-base-url", &self.base_url]);
        if json {
            command.arg("--json");
        }
        command.args(["session", "notify"]).args(args);
        command.reliable_output().expect("run ah session notify")
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

fn task_request(workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        priority: None,
        origin_front_end: None,
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "ah session notify".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

fn stdout_json(output: &std::process::Output, log: &mut TestLog) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    log.record(format!(
        "status {:?}\nstdout {stdout}\nstderr {stderr}",
        output.status
    ));
    assert!(
        output.status.success(),
        "ah session notify failed: {stderr}"
    );
    serde_json::from_str(stdout.trim()).unwrap_or_else(|error| panic!("{error}: {stdout:?}"))
}

/// `ah session notify <id> --kind fleet_ask.answered --summary … --follow-up
/// … --payload … --source … --json` exits 0 and prints the event id. A
/// running `ah agent notifications --session <id> --since 0` writes the event
/// as one line with that kind, summary and follow-up. A repeat with the same
/// `--idempotency-key` is answered as a replay of the same event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ah_session_notify_appends_an_event_the_running_notifications_stream_writes() {
    let mut log = TestLog::new("notify-stream");
    let fixture = Fixture::start().await;
    let session = fixture.live_session().await;

    // The stream runs first and waits for the event.
    let mut monitor = fixture
        .ah()
        .args([
            "agent",
            "notifications",
            "--session",
            &session,
            "--since",
            "0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ah agent notifications");
    let stdout = monitor.stdout.take().expect("monitor stdout");
    let (lines, first_line) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });

    let output = fixture.notify(
        true,
        &[
            &session,
            "--kind",
            "fleet_ask.answered",
            "--summary",
            "The operator answered q-1",
            "--follow-up",
            "fleet-ask show q-1",
            "--payload",
            r#"{"question":"q-1"}"#,
            "--source",
            "fleet-ask",
            "--idempotency-key",
            "q-1:answer",
        ],
    );
    let answer = stdout_json(&output, &mut log);
    assert_eq!(answer["session_id"], session);
    assert_eq!(answer["kind"], "fleet_ask.answered");
    assert_eq!(answer["replayed"], false);
    assert_eq!(
        answer["payload"],
        serde_json::json!({"question": "q-1"}),
        "{answer}"
    );
    let event_id = answer["event_id"].as_u64().expect("event_id");

    let line =
        tokio::task::spawn_blocking(move || first_line.recv_timeout(Duration::from_secs(60)))
            .await
            .expect("reader task");
    // The monitor is this test's own child: stop it by its handle.
    let _ = monitor.kill();
    let _ = monitor.wait();
    let line = line.expect("ah agent notifications wrote the event");
    log.record(format!("stream line: {line}"));
    let event: serde_json::Value = serde_json::from_str(&line).expect("one JSON line");
    assert_eq!(event["id"].as_u64(), Some(event_id));
    assert_eq!(event["kind"], "fleet_ask.answered");
    assert_eq!(event["summary"], "The operator answered q-1");
    assert_eq!(event["follow_up"], "fleet-ask show q-1");
    assert_eq!(event["source"], "operator_tool:fleet-ask");
    assert_eq!(event["trust"], "external");

    // The same key again: a replay of the same event.
    let again = fixture.notify(
        true,
        &[
            &session,
            "--kind",
            "fleet_ask.answered",
            "--summary",
            "The operator answered q-1",
            "--idempotency-key",
            "q-1:answer",
        ],
    );
    let again = stdout_json(&again, &mut log);
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(again["event_id"].as_u64(), Some(event_id));

    // The plain line names the event.
    let plain = fixture.notify(
        false,
        &[
            &session,
            "--kind",
            "fleet_ask.triage",
            "--summary",
            "triaged",
        ],
    );
    let text = String::from_utf8_lossy(&plain.stdout).to_string();
    log.record(format!("plain: {text}"));
    assert!(plain.status.success());
    assert!(
        text.starts_with(&format!("notified {session} event ")),
        "{text}"
    );

    // The session ends, so a stream from the start drains and exits: every
    // event is there, in order.
    fixture.set_status(&session, SessionStatus::Completed).await;
    let drained = fixture
        .ah()
        .args([
            "agent",
            "notifications",
            "--session",
            &session,
            "--since",
            "0",
        ])
        .reliable_output()
        .expect("run ah agent notifications");
    let kinds: Vec<String> = String::from_utf8_lossy(&drained.stdout)
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).expect("one JSON line")["kind"]
                .as_str()
                .expect("kind")
                .to_string()
        })
        .collect();
    log.record(format!("drained: {kinds:?}"));
    assert_eq!(kinds, ["fleet_ask.answered", "fleet_ask.triage"]);

    fixture.stop().await;
}

/// The command exits non-zero with the reason on stderr: an unknown session,
/// a kind outside the three, and a `--payload` that is not JSON (refused
/// before any request is sent).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ah_session_notify_fails_clearly_for_an_unknown_session_a_refused_kind_and_bad_payload() {
    let mut log = TestLog::new("notify-failures");
    let fixture = Fixture::start().await;
    let session = fixture.live_session().await;

    let unknown = fixture.notify(
        false,
        &[
            "no-such-session",
            "--kind",
            "fleet_ask.answered",
            "--summary",
            "s",
        ],
    );
    let stderr = String::from_utf8_lossy(&unknown.stderr).to_string();
    log.record(format!("unknown: {:?} {stderr}", unknown.status));
    assert!(!unknown.status.success());
    assert!(stderr.to_lowercase().contains("not found"), "{stderr}");

    let refused = fixture.notify(
        false,
        &[&session, "--kind", "session.finished", "--summary", "s"],
    );
    let stderr = String::from_utf8_lossy(&refused.stderr).to_string();
    log.record(format!("refused: {:?} {stderr}", refused.status));
    assert!(!refused.status.success());
    assert!(stderr.contains("not_admitted"), "{stderr}");

    let bad_payload = fixture.notify(
        false,
        &[
            &session,
            "--kind",
            "fleet_ask.answered",
            "--summary",
            "s",
            "--payload",
            "{not json",
        ],
    );
    let stderr = String::from_utf8_lossy(&bad_payload.stderr).to_string();
    log.record(format!("bad payload: {:?} {stderr}", bad_payload.status));
    assert!(!bad_payload.status.success());
    assert!(stderr.contains("--payload is not JSON"), "{stderr}");

    fixture.stop().await;
}
