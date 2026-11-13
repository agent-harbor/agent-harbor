// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::{
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use ah_rest_api_contract::{CreateAgentHarborFsShareRequest, CreateAgentHarborFsShareResponse};
use anyhow::{Context, Result, bail};
use axum::{Json, Router, extract::State, routing::post};
use chrono::{Duration as ChronoDuration, Utc};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-cli-share-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

#[derive(Clone, Default)]
struct Capture {
    request: Arc<Mutex<Option<CreateAgentHarborFsShareRequest>>>,
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_share_stub(capture: Capture) -> Result<RunningServer> {
    let app = Router::new()
        .route("/api/v1/agentharborfs/share", post(capture_share))
        .with_state(capture);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock share server");
    });
    Ok(RunningServer { base_url, handle })
}

async fn capture_share(
    State(capture): State<Capture>,
    Json(request): Json<CreateAgentHarborFsShareRequest>,
) -> Json<CreateAgentHarborFsShareResponse> {
    *capture.request.lock().expect("capture mutex") = Some(request.clone());
    Json(CreateAgentHarborFsShareResponse {
        token_id: "token-id-123".to_string(),
        token: "raw-token-redacted-in-cli-test".to_string(),
        identifier: request.identifier,
        scope: request.scope,
        expires_at: Utc::now() + ChronoDuration::minutes(5),
        url: "agent-harbor://fs/branch/branch-cli-1?host=http%3A%2F%2F127.0.0.1%3A1&token=raw-token-redacted-in-cli-test".to_string(),
    })
}

fn run_ah_stdout(ah_home: &Path, cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run ah {}", args.join(" ")))?;

    if !output.status.success() {
        bail!(
            "ah {} failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn run_ah_failure(ah_home: &Path, cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run ah {}", args.join(" ")))?;

    if output.status.success() {
        bail!(
            "ah {} unexpectedly succeeded\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stderr)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_cli_branch_share_prints_token_url() -> Result<()> {
    let mut log = TestLog::new("branch-share-token-url");
    let temp = tempfile::tempdir()?;
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;
    let capture = Capture::default();
    let server = start_share_stub(capture.clone()).await?;

    let stdout = run_ah_stdout(
        &ah_home,
        temp.path(),
        &[
            "branch",
            "share",
            "branch-cli-1",
            "--expires",
            "5m",
            "--token",
            "--remote-server",
            &server.base_url,
        ],
    )?;
    log.record(format!("stdout={stdout}"));

    assert_eq!(
        stdout.trim(),
        "agent-harbor://fs/branch/branch-cli-1?host=http%3A%2F%2F127.0.0.1%3A1&token=raw-token-redacted-in-cli-test"
    );
    let request = capture
        .request
        .lock()
        .expect("capture mutex")
        .clone()
        .expect("CLI should POST share request");
    assert_eq!(request.identifier, "branch-cli-1");
    assert_eq!(request.scope, "branch");
    assert_eq!(request.ttl, "5m");

    server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_cli_branch_share_defaults_to_clipboard_ready_url() -> Result<()> {
    let mut log = TestLog::new("branch-share-default-url");
    let temp = tempfile::tempdir()?;
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;
    let capture = Capture::default();
    let server = start_share_stub(capture.clone()).await?;

    let stdout = run_ah_stdout(
        &ah_home,
        temp.path(),
        &[
            "branch",
            "share",
            "branch-cli-1",
            "--remote-server",
            &server.base_url,
        ],
    )?;
    log.record(format!("stdout={stdout}"));

    assert_eq!(
        stdout.trim(),
        "agent-harbor://fs/branch/branch-cli-1?host=http%3A%2F%2F127.0.0.1%3A1&token=raw-token-redacted-in-cli-test"
    );
    let request = capture
        .request
        .lock()
        .expect("capture mutex")
        .clone()
        .expect("CLI should POST share request");
    assert_eq!(request.identifier, "branch-cli-1");
    assert_eq!(request.scope, "branch");
    assert_eq!(request.ttl, "24h");

    server.stop().await;
    Ok(())
}

#[test]
fn test_cli_branch_share_rejects_invalid_duration() -> Result<()> {
    let mut log = TestLog::new("branch-share-invalid-duration");
    let temp = tempfile::tempdir()?;
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;

    let stderr = run_ah_failure(
        &ah_home,
        temp.path(),
        &[
            "branch",
            "share",
            "branch-cli-1",
            "--expires",
            "0s",
            "--token",
        ],
    )?;
    log.record(format!("stderr={stderr}"));

    assert!(
        stderr.contains("--expires must be a positive duration"),
        "unexpected stderr: {stderr}"
    );
    Ok(())
}
