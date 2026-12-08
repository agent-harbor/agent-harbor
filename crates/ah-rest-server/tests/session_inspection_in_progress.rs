// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A live session's first Git inspection of a large working copy takes longer
//! than a client, or a hub relaying for one, waits (`specs/CLI/session.md`
//! § "ah session files/file/diff", "Answering while a capture runs"; issue
//! `2026-10-31-ah-session-diff-of-a-large-working-copy-runs-out-the-hubs-30-second-wait-and-blames-the-host`).
//! Every request that needs the capture answers within the answer deadline:
//! with the changes, or `503 inspection_in_progress` and a `Retry-After`. The
//! capture keeps running, and the first request after it finishes is answered
//! from it.
//!
//! Real REST server, SQLite and Git. A large working copy is too slow and too
//! flaky for a test, so the capture is held in progress by the
//! `AH_TEST_INSPECTION_CAPTURE_DELAY_MS` seam, and the answer deadline is made
//! short with `AH_INSPECTION_ANSWER_DEADLINE_MS`. Both are read per request
//! from this test binary's own environment (nextest runs each test in its own
//! process).
//!
//! The test writes one log and prints its path and size only on failure.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use reqwest::StatusCode;
use uuid::Uuid;

/// How long the seam holds every live capture.
const CAPTURE_DELAY: Duration = Duration::from_secs(8);
/// The answer deadline the server is configured with.
const ANSWER_DEADLINE: Duration = Duration::from_secs(1);
/// What "promptly" means here: the deadline plus generous slack for a loaded
/// host, and still well short of the capture (and of the 5 s cache-lock wait
/// that used to end in a 500).
const PROMPT: Duration = Duration::from_millis(3500);

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-inspection-in-progress-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", msg.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn run_git(workspace: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(workspace)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .reliable_output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// An in-place local session over `workspace`: its launch records the Git
/// baseline that the files and diff endpoints compare against.
fn in_place_task(workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "inspection in progress".to_string(),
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
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

struct Answer {
    status: StatusCode,
    retry_after: Option<String>,
    body: String,
    took: Duration,
}

async fn get(url: String) -> Answer {
    let started = Instant::now();
    let response = reqwest::Client::new()
        .get(&url)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .unwrap_or_else(|err| panic!("GET {url}: {err}"));
    let status = response.status();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = response.text().await.unwrap_or_default();
    Answer {
        status,
        retry_after,
        body,
        took: started.elapsed(),
    }
}

fn describe(what: &str, answer: &Answer) -> String {
    format!(
        "{what}: {} after {:?}, Retry-After {:?}, body {}",
        answer.status, answer.took, answer.retry_after, answer.body
    )
}

/// `answer` is the retryable "still being captured" refusal, given promptly.
fn assert_in_progress(what: &str, answer: &Answer, log: &TestLog) {
    let context = format!("{}; log {}", describe(what, answer), log.path.display());
    assert_eq!(
        answer.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{what} during a capture must be 503 inspection_in_progress, not an internal error; {context}"
    );
    let body: serde_json::Value =
        serde_json::from_str(&answer.body).unwrap_or_else(|_| panic!("a JSON body; {context}"));
    assert_eq!(body["code"], "inspection_in_progress", "{context}");
    assert!(
        body["detail"].as_str().is_some_and(|d| d.contains("still being captured")),
        "the refusal must say what is happening; {context}"
    );
    let retry_after: u64 = answer
        .retry_after
        .as_deref()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("a Retry-After in seconds; {context}"));
    assert!(retry_after >= 1, "{context}");
    assert_eq!(body["retryAfterSeconds"], retry_after, "{context}");
    assert!(
        answer.took < PROMPT,
        "{what} must answer within the answer deadline, not wait for the capture; {context}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_capture_in_progress_is_answered_promptly_and_a_retry_finds_it() -> anyhow::Result<()>
{
    // SAFETY: set before the server, and any thread that reads the
    // environment, starts; nextest gives this test its own process.
    unsafe {
        std::env::set_var(
            "AH_TEST_INSPECTION_CAPTURE_DELAY_MS",
            CAPTURE_DELAY.as_millis().to_string(),
        );
        std::env::set_var(
            "AH_INSPECTION_ANSWER_DEADLINE_MS",
            ANSWER_DEADLINE.as_millis().to_string(),
        );
    }
    let mut log = TestLog::new("live-capture");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("tracked.txt"), "base\n")?;
    run_git(&workspace, &["init", "-q"])?;
    run_git(&workspace, &["config", "user.email", "test@example.com"])?;
    run_git(&workspace, &["config", "user.name", "Test User"])?;
    run_git(&workspace, &["add", "tracked.txt"])?;
    run_git(&workspace, &["commit", "-qm", "base"])?;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(state.config.clone(), state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let client = RestClient::from_url(&base_url, AuthConfig::default())?;
    let task = client.create_task(&in_place_task(&workspace)).await?;
    let session = task.session_ids.first().expect("a session id").clone();
    fs::write(workspace.join("tracked.txt"), "base\nchanged\n")?;
    log.record(format!(
        "session {session} workspace {}",
        workspace.display()
    ));

    // The first inspection starts the capture; a second request arrives while
    // it runs, as `ah session files` on the host did while the hub's diff ran.
    let diff_url = format!("{base_url}/api/v1/sessions/{session}/diff");
    let files_url = format!("{base_url}/api/v1/sessions/{session}/files");
    let first = tokio::spawn(get(diff_url.clone()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let concurrent = get(files_url).await;
    log.record(describe("concurrent files", &concurrent));
    let first = first.await?;
    log.record(describe("first diff", &first));
    assert_in_progress("a concurrent files request", &concurrent, &log);
    assert_in_progress("the first diff", &first, &log);

    // Nobody asks while the capture finishes in the background (the seam's
    // delay, then the Git work, which a loaded host can stretch) ...
    tokio::time::sleep(CAPTURE_DELAY + Duration::from_secs(6)).await;
    // ... and the retry is answered from it rather than starting another
    // capture that would take as long again.
    let retry = get(diff_url.clone()).await;
    log.record(describe("retried diff", &retry));
    assert_eq!(
        retry.status,
        StatusCode::OK,
        "a retry after the capture finished must be answered from it; {}; log {}",
        describe("retry", &retry),
        log.path.display()
    );
    assert!(
        retry.body.contains("+changed"),
        "{}",
        describe("retry", &retry)
    );
    assert!(retry.took < PROMPT, "{}", describe("retry", &retry));

    serving.abort();
    Ok(())
}
