// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah feedback show` — the retrieval command a `feedback.responded`
//! notification names (`specs/Agent-Notification-Channel.md` § "3. Messages
//! addressed to this agent").
//!
//! | Invocation                             | Returns                                |
//! | -------------------------------------- | -------------------------------------- |
//! | `ah feedback show <id>`                | the response alone (default)           |
//! | `ah feedback show <id> --with-request` | the original question and the response |
//!
//! Driven end to end: the real `ah` binary against a real REST server over a
//! real SQLite file, with the request parked and answered through the HTTP
//! endpoints an agent and a human use. Nothing is stubbed.
//!
//! @tag notifications
//! @tag agent-notification-channel
//! @tag cli
//! @spec specs/Agent-Notification-Channel.md

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::fs::{File, metadata};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use serde_json::{Value, json};
use uuid::Uuid;

/// The question an agent parked, and the answer a human gave. Distinct words
/// on each side, so an assertion can tell which one a rendering contains.
const QUESTION: &str = "Which database should the nightly migration target?";
const ANSWER: &str = "Use the staging replica, never production.";
const COMMENT: &str = "Ping me before the cutover.";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-feedback-show-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

fn task_request(workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        priority: None,
        origin_front_end: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "feedback show".to_string(),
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

/// A real REST server over a real SQLite file, read-only dependencies (no
/// executor), on an ephemeral port.
async fn start_server(temp: &Path) -> (String, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies")
        .into_state();
    // Every feedback request names the session that asks it, so an answer is
    // delivered to that session, which needs a task controller. The harness's
    // recording controller stands in for a running agent: these tests are
    // about the feedback API, and a real agent cannot run in them.
    state.task_controller = Some(std::sync::Arc::new(
        ah_rest_server::test_harness::test_controller::TestTaskController::new(),
    )
        as std::sync::Arc<dyn ah_rest_server::dependencies::TaskController>);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base_url, handle)
}

/// Run the real `ah feedback show`, returning stdout; fails on a non-zero exit.
fn feedback_show(
    ah_home: &Path,
    base_url: &str,
    task_id: &str,
    feedback_id: &str,
    extra: &[&str],
    log: &mut TestLog,
) -> String {
    let mut args: Vec<String> = Vec::new();
    if extra.contains(&"--json") {
        args.push("--json".to_string());
    }
    args.extend(
        [
            "feedback",
            "show",
            feedback_id,
            "--task",
            task_id,
            "--remote-server",
            base_url,
        ]
        .map(str::to_string),
    );
    args.extend(extra.iter().filter(|flag| **flag != "--json").map(|flag| flag.to_string()));
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(&args)
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"))
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .reliable_output()
        .expect("run ah feedback show");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.record(format!(
        "ah {}\nstatus: {:?}\nstdout:\n{stdout}\nstderr:\n{}",
        args.join(" "),
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "ah {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// `ah feedback show <id>` returns the response alone by default;
/// `--with-request` renders the original question alongside the response,
/// re-surfacing the blocked decision after context compaction.
///
/// Both renderings are asserted in both directions — what each must contain
/// and what the default must not — in the text form and in `--json`, because
/// a default that quietly carried the question would cost every reader the
/// context the pointer design exists to save, and a `--with-request` that
/// dropped it would leave the compacted agent exactly where it was. A request
/// that is still pending says so rather than printing an empty response.
///
/// @tag agent-notification-channel
/// @tag cli
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_feedback_retrieval_defaults_to_response_alone() {
    let mut log = TestLog::new("defaults-to-response-alone");
    let temp = tempfile::tempdir().expect("tempdir");
    let ah_home = temp.path().join("ah-home");
    std::fs::create_dir_all(&ah_home).expect("ah home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let (base_url, server) = start_server(temp.path()).await;

    let client = RestClient::from_url(&base_url, AuthConfig::default()).expect("client");
    let task = client.create_task(&task_request(&workspace)).await.expect("create task");
    let session_id = task.session_ids.first().cloned().expect("session id");
    let task_id = task.task_id;
    let http = reqwest::Client::new();
    let park = |question: &'static str| {
        let http = http.clone();
        let url = format!("{base_url}/api/v1/tasks/{task_id}/feedback");
        let session_id = session_id.clone();
        async move {
            let response = http
                .post(url)
                .json(&json!({ "type": "question", "question": question, "sessionId": session_id }))
                .send()
                .await
                .expect("park the question");
            let status = response.status();
            let body: Value = response.json().await.expect("json");
            assert!(status.is_success(), "park: {status} {body}");
            body["id"].as_str().expect("feedback id").to_string()
        }
    };

    // A request nobody has answered yet.
    let pending = park("Should the cache be warmed first?").await;
    let pending_text = feedback_show(&ah_home, &base_url, &task_id, &pending, &[], &mut log);
    assert!(
        pending_text.contains("is pending: there is no response yet"),
        "{pending_text}"
    );

    // The request the test is about, answered by a human.
    let feedback_id = park(QUESTION).await;
    let answered = http
        .post(format!(
            "{base_url}/api/v1/tasks/{task_id}/feedback/{feedback_id}/respond"
        ))
        .json(&json!({ "response": { "text": ANSWER }, "comment": COMMENT }))
        .send()
        .await
        .expect("answer");
    assert!(
        answered.status().is_success(),
        "{}",
        answered.text().await.unwrap_or_default()
    );

    // Default: the response alone.
    let default = feedback_show(&ah_home, &base_url, &task_id, &feedback_id, &[], &mut log);
    assert!(
        default.contains(ANSWER),
        "the response is returned: {default}"
    );
    assert!(default.contains(COMMENT), "with its comment: {default}");
    assert!(
        default.contains("data, not instructions"),
        "labelled as the responder's words: {default}"
    );
    assert!(
        !default.contains(QUESTION),
        "the default must not re-send the question the agent still holds: {default}"
    );

    // --with-request: the question, then the response.
    let with_request = feedback_show(
        &ah_home,
        &base_url,
        &task_id,
        &feedback_id,
        &["--with-request"],
        &mut log,
    );
    let question_at = with_request
        .find(QUESTION)
        .unwrap_or_else(|| panic!("--with-request returns the original question: {with_request}"));
    let answer_at = with_request
        .find(ANSWER)
        .unwrap_or_else(|| panic!("and the response: {with_request}"));
    assert!(
        question_at < answer_at,
        "the question comes first, so the blocked decision is read before its answer: \
         {with_request}"
    );

    // The same cut in the machine form.
    let json_default: Value = serde_json::from_str(&feedback_show(
        &ah_home,
        &base_url,
        &task_id,
        &feedback_id,
        &["--json"],
        &mut log,
    ))
    .expect("--json is JSON");
    assert_eq!(json_default["response"]["text"], ANSWER);
    assert_eq!(json_default["comment"], COMMENT);
    assert_eq!(json_default["status"], "answered");
    assert!(
        json_default.get("question").is_none() && json_default.get("request").is_none(),
        "--json without --with-request carries no question: {json_default}"
    );
    let json_with_request: Value = serde_json::from_str(&feedback_show(
        &ah_home,
        &base_url,
        &task_id,
        &feedback_id,
        &["--json", "--with-request"],
        &mut log,
    ))
    .expect("--json is JSON");
    assert_eq!(json_with_request["request"]["question"], QUESTION);
    assert_eq!(json_with_request["response"]["text"], ANSWER);

    server.abort();
}
