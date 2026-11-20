// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A direct session's working directory is a path on the machine that
//! registered it (`PUT /api/v1/sessions/{id}/direct`, `workingDirectory`;
//! `specs/Auto-Daemonization.md` AD-AREQ6, operator decision of 2026-11-18).
//! The hub shows it, and never opens that path on its own disk: no snapshot
//! is taken of it, no git command runs in it, no proposal is written into it,
//! and no file of it is served (`Session::registered_by_origin`;
//! `crate::local_workspace` in `ah-rest-server`).
//!
//! The working directory the test registers is a real directory on the hub's
//! own disk: a git repository holding a file whose content, commit message
//! and branch name are sentinels. If any route read, listed or snapshotted
//! it, a sentinel would show in an answer, a snapshot would be created, or
//! the directory would change.
//!
//! Nothing is mocked: a real single-user server (`RestHarness`: database
//! session store, authentication middleware, router) is called over HTTP
//! with the API key it was started with, as a machine's daemon calls it.
//! Each test writes the requests it made and the answers it read to its own
//! log file, and names that file (with its size) only on failure.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ah_process_output::ReliableOutput as _;
use ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::{Value, json};

const API_KEY: &str = "direct-hub-workspace-fixture-key";
const ORIGIN: &str = "hub-workspace-origin";
/// The content of the file in the hub-local directory.
const CONTENT_SENTINEL: &str = "HUB-LOCAL-CONTENT-7f3a9c";
/// The message of the hub-local repository's commit.
const COMMIT_SENTINEL: &str = "HUB-LOCAL-COMMIT-2b8e41";
/// The branch the hub-local repository has checked out.
const BRANCH_SENTINEL: &str = "hub-local-branch-5d0c77";
const FILE_NAME: &str = "hub-local-secret.txt";

/// The test's own log: every request and answer, kept out of the console.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!(
            "direct-session-hub-workspace-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::File::create(&path).expect("create the test log");
        Self { path }
    }

    fn record(&self, text: impl AsRef<str>) {
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.path) {
            let _ = writeln!(file, "{}", text.as_ref());
        }
    }

    /// Where to read the log, for an assertion's message.
    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", self.path.display())
    }
}

async fn harness() -> RestHarness {
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

/// `method <path>` with an optional JSON body, as the API key's holder (the
/// direct session's registration also names [`ORIGIN`]): the answer's status
/// and text.
async fn call(
    harness: &RestHarness,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
    log: &TestLog,
) -> (u16, String) {
    let mut request = reqwest::Client::new()
        .request(method.clone(), format!("{}{path}", harness.rest_url))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .header(DIRECT_SESSION_ORIGIN_HEADER, ORIGIN);
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.expect("send the request");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    log.record(format!(
        "{method} {path} {}\n-> {status} {text}",
        body.map(Value::to_string).unwrap_or_default()
    ));
    (status, text)
}

/// Run `git` in `dir`, failing the test when it fails.
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A git repository on the hub's own disk whose file, commit and branch are
/// the sentinels, with an uncommitted change so a diff has content.
fn hub_local_repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create the hub-local directory");
    let root = dir.path();
    git(root, &["init", "-q", "-b", BRANCH_SENTINEL]);
    git(root, &["config", "user.email", "fixture@example.invalid"]);
    git(root, &["config", "user.name", "Fixture"]);
    std::fs::write(root.join(FILE_NAME), format!("{CONTENT_SENTINEL}\n")).expect("write");
    git(root, &["add", FILE_NAME]);
    git(root, &["commit", "-q", "-m", COMMIT_SENTINEL]);
    std::fs::write(
        root.join(FILE_NAME),
        format!("{CONTENT_SENTINEL}\n{CONTENT_SENTINEL}-changed\n"),
    )
    .expect("change the file");
    dir
}

/// Every file under `root` with its content: what the hub must leave as it
/// was. The `.git` directory is left out: a read-only git command may refresh
/// its index, which the sentinels in the answers detect instead.
fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, into: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).expect("list the directory") {
            let entry = entry.expect("a directory entry");
            let path = entry.path();
            if path.file_name().is_some_and(|name| name == ".git") {
                continue;
            }
            let relative = path.strip_prefix(root).expect("under the root").to_path_buf();
            if entry.file_type().expect("a file type").is_dir() {
                into.insert(relative, Vec::new());
                walk(root, &path, into);
            } else {
                into.insert(relative, std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

/// No sentinel of the hub-local repository is in `text`.
fn assert_no_sentinel(text: &str, what: &str, log: &TestLog) {
    for sentinel in [CONTENT_SENTINEL, COMMIT_SENTINEL, BRANCH_SENTINEL] {
        assert!(
            !text.contains(sentinel),
            "{what} reveals the hub-local directory ({sentinel}); {}",
            log.hint()
        );
    }
}

/// A direct session whose reported working directory is a real directory on
/// the hub: the hub shows the path, and no route reads, lists, snapshots or
/// writes that directory.
#[tokio::test]
async fn a_direct_sessions_working_directory_is_never_opened_on_the_hub() {
    let log = TestLog::new("untouched");
    let repository = hub_local_repository();
    let workdir = repository.path().to_string_lossy().into_owned();
    let before = tree(repository.path());
    let harness = harness().await;
    let id = uuid::Uuid::new_v4().to_string();

    let registration = json!({
        "agent": "claude-code",
        "host": "build-07",
        "prompt": "Investigate the flaky checkout test",
        "workingDirectory": workdir,
        "status": "running",
    });
    let (status, text) = call(
        &harness,
        reqwest::Method::PUT,
        &format!("/api/v1/sessions/{id}/direct"),
        Some(&registration),
        &log,
    )
    .await;
    assert_eq!(status, 201, "register: {text}; {}", log.hint());

    // The path is shown: it is the session's, reported by its machine.
    let (status, text) = call(
        &harness,
        reqwest::Method::GET,
        &format!("/api/v1/sessions/{id}"),
        None,
        &log,
    )
    .await;
    assert_eq!(status, 200, "{}", log.hint());
    let detail: Value = serde_json::from_str(&text).expect("a JSON session");
    assert_eq!(
        detail["workspace"]["mountPath"],
        json!(workdir),
        "the reported working directory is shown; {}",
        log.hint()
    );

    // A snapshot of the session: it would be a snapshot of the hub's path.
    let (status, text) = call(
        &harness,
        reqwest::Method::POST,
        "/api/v1/snapshots",
        Some(&json!({"sessionId": id, "name": "probe"})),
        &log,
    )
    .await;
    assert_ne!(
        status,
        201,
        "a snapshot of the session: {text}; {}",
        log.hint()
    );
    assert_no_sentinel(&text, "a snapshot of the session", &log);

    // (`POST /snapshots` naming the path itself is not probed: a
    // single-user server admits any `workspacePath` of its owner's, whether
    // or not a session names it.)

    // No snapshot of anything was created.
    let (status, text) = call(
        &harness,
        reqwest::Method::GET,
        "/api/v1/snapshots",
        None,
        &log,
    )
    .await;
    if status == 200 {
        assert!(
            !text.contains(&workdir),
            "a snapshot names the hub-local directory: {text}; {}",
            log.hint()
        );
    }

    // The branch's changes: `git` would run in the hub's path.
    let (_, text) = call(
        &harness,
        reqwest::Method::GET,
        &format!("/api/v1/sessions/{id}/changes"),
        None,
        &log,
    )
    .await;
    assert_no_sentinel(&text, "the session's changes", &log);

    // A proposal is held in the session's workspace: refused as for a session
    // that records none, before anything else is looked at.
    let (status, text) = call(
        &harness,
        reqwest::Method::POST,
        "/api/v1/proposals",
        Some(&json!({
            "extension": "probe-connector",
            "tool": "probe.write",
            "arguments": {},
            "session_id": id,
        })),
        &log,
    )
    .await;
    assert_eq!(
        status,
        422,
        "a proposal for the session: {text}; {}",
        log.hint()
    );
    assert!(
        text.contains("no workspace directory"),
        "a proposal for the session: {text}; {}",
        log.hint()
    );

    // The session's files are its machine's: never served from the hub's disk.
    for path in [
        format!("/api/v1/sessions/{id}/files/content/{FILE_NAME}"),
        format!("/api/v1/sessions/{id}/files/{FILE_NAME}"),
        format!("/api/v1/sessions/{id}/diff/{FILE_NAME}"),
        format!("/api/v1/sessions/{id}/diff"),
        format!("/api/v1/sessions/{id}/files"),
    ] {
        let (_, text) = call(&harness, reqwest::Method::GET, &path, None, &log).await;
        assert_no_sentinel(&text, &path, &log);
    }

    assert_eq!(
        tree(repository.path()),
        before,
        "the hub-local directory is unchanged; {}",
        log.hint()
    );
    harness.shutdown();
}
