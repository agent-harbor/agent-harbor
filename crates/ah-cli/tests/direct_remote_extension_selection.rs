// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent start` against a server (`--api-base-url` / `--server`, the
//! route `--executor` rides) delivers the launch's Extension selection, or
//! refuses the launch before anything is sent (Department SaaS Connectors M8,
//! slice B1).
//!
//! Governing text: the platform's `specs/Third-Party-Web-Integration.md`
//! § "Department SaaS connector hosts through the out-of-uid broker", rule 11
//! and decisions 13, 18 and 20; the product's
//! `specs/Department-SaaS-Connectors.md`, M8 item 8 (decisions D2 and D4); and
//! `issues/2026-11-28-remote-hand-offs-and-hosted-placement-drop-a-tasks-extension-selection.org`.
//!
//! - `agent_start_against_a_server_delivers_the_with_selection_as_the_tasks_extras`:
//!   `--with` (a pinned version with a per-task option, and a bare name),
//!   `--without`, `--role-with` and `--role-without` reach the server's task
//!   as its `extensions`, which the server's own launch resolves. It is also the
//!   negative control of the grant test.
//! - `agent_start_against_a_server_under_a_third_party_grant_is_refused_before_anything_is_sent`:
//!   under `AH_THIRD_PARTY_GRANT=1` the same launch fails naming the grant
//!   and the rule, and the server holds no session.
//! - `agent_start_executor_against_a_server_under_a_third_party_grant_is_refused_before_anything_is_sent`:
//!   the same with `--executor <id>`, which rule 11 names among the hand-offs
//!   that refuse a task under a third-party grant.
//! - `agent_start_against_a_server_with_an_extension_bundle_over_one_mib_is_refused_before_anything_is_sent`:
//!   a selection whose `extensions` serializes to more than 1 MiB fails naming the
//!   selection and the cap, and the server holds no session.
//!
//! The tests run the real `ah` binary against a real Agent Harbor REST server
//! started in this process over its own SQLite file, under an isolated
//! `AH_HOME` and user profile.
//!
//! # Mocks
//!
//! None. The server runs without an executor (read-only dependencies), so it
//! records the task without launching an agent; what it recorded is what the
//! client sent, which is all these tests read.
//!
//! Each test writes its log under `target/test-logs/direct-remote-extension-selection/`
//! and prints the path only on failure.

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_rest_api_contract::{
    ExtensionsRequest, ExtensionsWithEntry, FilterQuery, RoleExtensionsRequest,
};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    models::{SessionStore, StoredExtensionsRequest},
};

#[path = "common/user_profile.rs"]
mod user_profile;

/// The hand-off's Extension bundle cap, written out independently of the
/// implementation's constant (1 MiB, decision 20).
const ONE_MIB: usize = 1_048_576;

/// A per-test log file; its path and size are printed only when the test
/// panics.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/direct-remote-extension-selection");
        fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A real REST server, and its session store for reading what it recorded.
struct RunningServer {
    base_url: String,
    store: Arc<dyn SessionStore>,
    handle: tokio::task::JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    async fn start() -> anyhow::Result<Self> {
        let temp = tempfile::tempdir()?;
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse()?,
            database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config).await?;
        let (state, abort_handles) = deps.into_state_with_abort_handles();
        assert!(
            abort_handles.is_empty(),
            "read-only dependencies start no task execution"
        );
        let store = Arc::clone(&state.session_store);
        let mut config = state.config.clone();
        config.bind_addr = "127.0.0.1:0".parse()?;
        let bound = Server::with_state(config, state).await?.bind().await?;
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            bound.serve().await.expect("server should run");
        });
        let client = reqwest::Client::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !client
            .get(format!("{base_url}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            anyhow::ensure!(Instant::now() < deadline, "server did not become healthy");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(Self {
            base_url,
            store,
            handle,
            _temp: temp,
        })
    }

    /// The `extensions` each session the server holds recorded.
    async fn sessions(&self) -> anyhow::Result<Vec<(String, Option<StoredExtensionsRequest>)>> {
        let mut out = Vec::new();
        for session in self.store.list_sessions(&FilterQuery::default()).await? {
            let extras = self
                .store
                .get_session(&session.id)
                .await?
                .and_then(|internal| internal.extensions_request);
            out.push((session.id, extras));
        }
        Ok(out)
    }
}

/// Run the real `ah agent start` against `server` with `extra` arguments,
/// under a third-party grant when `grant`. Returns (success, stderr).
async fn agent_start(
    server: &RunningServer,
    root: &Path,
    extra: Vec<String>,
    grant: bool,
    log: &mut TestLog,
) -> anyhow::Result<(bool, String)> {
    let home = root.join("ah-home");
    let workspace = root.join("workspace");
    fs::create_dir_all(&home)?;
    fs::create_dir_all(&workspace)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(&workspace)
        .args(["agent", "start", "--agent", "claude", "--non-interactive"])
        .args(["--prompt", "categorize the uncategorized Stripe charges"])
        .arg("--cwd")
        .arg(&workspace)
        .args(&extra)
        .env("AH_HOME", &home)
        .envs(user_profile::user_profile_env(&root.join("profile")))
        .env("AH_API_BASE_URL", &server.base_url)
        .stdin(Stdio::null());
    for key in [
        "AH_REMOTE_SERVER",
        "AH_REST_BASE_URL",
        "AH_API_KEY",
        "AH_DAEMON_DB_PATH",
        "AH_LIB_DIR",
        "AH_THIRD_PARTY_GRANT",
    ] {
        command.env_remove(key);
    }
    if grant {
        command.env("AH_THIRD_PARTY_GRANT", "1");
    }
    let output = tokio::task::spawn_blocking(move || command.reliable_output()).await??;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    // Arguments may be long (the over-cap test); log their sizes, not values.
    let shown: Vec<String> = extra
        .iter()
        .map(|arg| {
            if arg.len() > 120 {
                format!("<{} bytes>", arg.len())
            } else {
                arg.clone()
            }
        })
        .collect();
    log.record(format!(
        "$ {}ah agent start {shown:?}\nstatus: {}\nstdout:\n{}\nstderr:\n{stderr}\n",
        if grant { "AH_THIRD_PARTY_GRANT=1 " } else { "" },
        output.status,
        String::from_utf8_lossy(&output.stdout)
    ));
    Ok((output.status.success(), stderr))
}

/// The selection flags the delivery and grant tests launch with.
fn selection_args() -> Vec<String> {
    [
        "--with",
        "stripe-finance@1.2.0:window=30d",
        "--with",
        "repo-stats",
        "--without",
        "spec-review",
        "--role-with",
        "reviewer:gamma",
        "--role-without",
        "reviewer:delta",
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect()
}

/// `ah agent start --with … --without … --role-with … --role-without …`
/// against a server creates the task with that selection as its `extensions`.
/// Fails while the direct-remote request sends `extensions: None`.
#[tokio::test(flavor = "multi_thread")]
async fn agent_start_against_a_server_delivers_the_with_selection_as_the_tasks_extras()
-> anyhow::Result<()> {
    let mut log = TestLog::new("delivers");
    let server = RunningServer::start().await?;
    let root = tempfile::tempdir()?;
    let (ok, stderr) = agent_start(&server, root.path(), selection_args(), false, &mut log).await?;
    assert!(ok, "the launch is handed to the server: {stderr}");

    let sessions = server.sessions().await?;
    log.record(format!("server sessions: {sessions:?}"));
    assert_eq!(sessions.len(), 1, "one session created on the server");
    let mut pinned = ExtensionsWithEntry::from("stripe-finance@1.2.0".to_string());
    pinned.options = Some(BTreeMap::from([("window".to_string(), "30d".to_string())]));
    let expected = ExtensionsRequest {
        with: vec![pinned, ExtensionsWithEntry::name("repo-stats")],
        without: vec!["spec-review".to_string()],
        roles: BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtensionsRequest {
                with: vec![ExtensionsWithEntry::name("gamma")],
                without: vec!["delta".to_string()],
            },
        )]),
    };
    match &sessions[0].1 {
        Some(StoredExtensionsRequest::Request { request }) => assert_eq!(request, &expected),
        other => panic!("the server's task carries no Extension selection: {other:?}"),
    }
    Ok(())
}

/// Under a third-party grant the same launch is refused, naming the profile,
/// before anything reaches the server.
#[tokio::test(flavor = "multi_thread")]
async fn agent_start_against_a_server_under_a_third_party_grant_is_refused_before_anything_is_sent()
-> anyhow::Result<()> {
    let mut log = TestLog::new("third-party-grant");
    let server = RunningServer::start().await?;
    let root = tempfile::tempdir()?;
    let (ok, stderr) = agent_start(&server, root.path(), selection_args(), true, &mut log).await?;
    assert!(!ok, "the launch is refused");
    // This release refuses a launch under a third-party grant before the
    // hand-off is considered (`ah_config_types::third_party_launch`).
    let needle = "third_party_launch_refused: third_party_native_minimal_v1";
    assert!(stderr.contains(needle), "stderr names {needle:?}: {stderr}");
    assert!(
        server.sessions().await?.is_empty(),
        "nothing reaches the server"
    );
    Ok(())
}

/// `ah agent start --executor <id>` against a server under a third-party grant
/// is refused the same way: rule 11 names `ah agent start --executor` among
/// the hand-offs that refuse such a task before anything is sent to the
/// target, so asking the server for a placement does not exempt it.
#[tokio::test(flavor = "multi_thread")]
async fn agent_start_executor_against_a_server_under_a_third_party_grant_is_refused_before_anything_is_sent()
-> anyhow::Result<()> {
    let mut log = TestLog::new("third-party-grant-executor");
    let server = RunningServer::start().await?;
    let root = tempfile::tempdir()?;
    let mut args = selection_args();
    args.extend(["--executor".to_string(), "exec-1".to_string()]);
    let (ok, stderr) = agent_start(&server, root.path(), args, true, &mut log).await?;
    assert!(!ok, "the launch is refused");
    // This release refuses a launch under a third-party grant before the
    // hand-off is considered (`ah_config_types::third_party_launch`).
    let needle = "third_party_launch_refused: third_party_native_minimal_v1";
    assert!(stderr.contains(needle), "stderr names {needle:?}: {stderr}");
    assert!(
        server.sessions().await?.is_empty(),
        "nothing reaches the server"
    );
    Ok(())
}

/// A selection whose `extensions` serializes to more than 1 MiB is refused,
/// naming the selection and the cap, before anything reaches the server. The
/// bundle is spread over eleven `--with` entries of about 100 KiB of options
/// each, because one argument may not exceed 128 KiB on Linux.
#[tokio::test(flavor = "multi_thread")]
async fn agent_start_against_a_server_with_an_extension_bundle_over_one_mib_is_refused_before_anything_is_sent()
-> anyhow::Result<()> {
    let mut log = TestLog::new("over-one-mib");
    let server = RunningServer::start().await?;
    let root = tempfile::tempdir()?;
    let chunk = "v".repeat(100 * 1024);
    let mut args = Vec::new();
    for index in 0..11 {
        args.push("--with".to_string());
        args.push(format!("bulky-{index}:blob={chunk}"));
    }
    assert!(args.iter().map(String::len).sum::<usize>() > ONE_MIB);
    let (ok, stderr) = agent_start(&server, root.path(), args, false, &mut log).await?;
    assert!(!ok, "the launch is refused");
    for needle in ["bulky-0", "bulky-10", "1 MiB", "1048576"] {
        assert!(stderr.contains(needle), "stderr names {needle:?}: {stderr}");
    }
    assert!(
        !stderr.contains("vvvvvvvv"),
        "an option value is not echoed into the refusal"
    );
    assert!(
        server.sessions().await?.is_empty(),
        "nothing reaches the server"
    );
    Ok(())
}
