// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session responsibility bind|list` and `ah session show` of a
//! responsibility's holder (`specs/Session-Handles.md` SH-AREQ9, SH-AREQ10).
//!
//! The real `ah` binary runs against the real REST server, in-process over
//! its own SQLite database, and sessions reach that server the way another
//! machine's sessions do (`PUT /api/v1/sessions/{id}/direct`), so each claims
//! its handle in its host's scope exactly as on a hub. What only this layer
//! shows: that the CLI sends `responsibility:<label>` to the server's
//! resolver and addresses the session it names, that `show` prints
//! `Responsible for:` on the holder, and that `list` prints each binding's
//! live holder or the last one.
//!
//! @tag ah-cli
//! @tag integration
//! @spec specs/Session-Handles.md

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Per-test log file: nothing on success, its path and size on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-session-responsibilities-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display(),
            );
        }
    }
}

/// A hub over its own database, and the `ah` binary pointed at it.
struct Fixture {
    _directory: tempfile::TempDir,
    ah_home: PathBuf,
    database: PathBuf,
    config: PathBuf,
    base_url: String,
    client: reqwest::Client,
    handle: tokio::task::JoinHandle<()>,
    log: TestLog,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Fixture {
    async fn new(name: &str) -> Self {
        let mut log = TestLog::new(name);
        let directory = tempfile::tempdir().expect("create a tempdir");
        let ah_home = directory.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).expect("create AH_HOME");
        let database = ah_home.join("hub.sqlite");
        let config = directory.path().join("config.toml");
        // Empty, so the run cannot inherit the developer's configuration.
        std::fs::write(&config, "").expect("write an empty config");
        let server_config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("loopback bind address"),
            database_path: database.to_string_lossy().to_string(),
            recordings_dir: Some(directory.path().join("recordings")),
            ..ah_rest_server::ServerConfig::default()
        };
        let deps = ah_rest_server::dependencies::DefaultServerDependencies::new(server_config)
            .await
            .expect("build the server dependencies");
        let (state, _abort) = deps.into_state_with_abort_handles();
        let server = ah_rest_server::Server::with_state(state.config.clone(), state)
            .await
            .expect("build the REST server");
        let bound = server.bind().await.expect("bind the REST server");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let client = reqwest::Client::new();
        let healthz = format!("{base_url}/api/v1/healthz");
        let mut healthy = false;
        for _ in 0..200 {
            if client.get(&healthz).send().await.is_ok_and(|r| r.status().is_success()) {
                healthy = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(healthy, "the REST server never became healthy at {healthz}");
        log.record(format!("server: {base_url}"));
        Self {
            _directory: directory,
            ah_home,
            database,
            config,
            base_url,
            client,
            handle,
            log,
        }
    }

    /// Register `session_id` from another machine, as its daemon does.
    async fn register(&mut self, session_id: &str, body: serde_json::Value) {
        let url = format!("{}/api/v1/sessions/{session_id}/direct", self.base_url);
        let response = self
            .client
            .put(&url)
            .header(
                ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
                "origin-m4",
            )
            .json(&body)
            .send()
            .await
            .expect("the server answers");
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        self.log.record(format!("PUT {url} {body} -> {status} {text}"));
        assert!(
            status.is_success(),
            "register {session_id}: {status} {text}"
        );
    }

    fn ah(&mut self, args: &[&str]) -> std::process::Output {
        let mut command = Command::new(PathBuf::from(env!("CARGO_BIN_EXE_ah")));
        command
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("AH_API_BASE_URL", &self.base_url)
            .env_remove("AH_SESSION_ID")
            .arg("--config")
            .arg(&self.config)
            .args(args)
            .stdin(Stdio::null());
        let output = command.reliable_output().expect("run ah");
        self.log.record(format!(
            "ah {args:?} -> {:?}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
        output
    }

    /// Run `ah` and require success, returning stdout.
    fn stdout(&mut self, args: &[&str]) -> String {
        let output = self.ah(args);
        assert!(
            output.status.success(),
            "`ah {args:?}` failed ({:?}): {}; test log: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
            self.log.path.display()
        );
        String::from_utf8(output.stdout).expect("stdout is utf-8")
    }

    fn hint(&self) -> String {
        format!("test log: {}", self.log.path.display())
    }
}

/// SH-AREQ9, SH-AREQ10: `ah session responsibility bind` binds a label to a
/// handle; `ah session show responsibility:<label>` shows the holder with
/// `Responsible for: <label>`; `ah session responsibility list` prints each
/// binding with its live holder, or `no live holder` with the last holder's
/// handle, id and end time; and a reference to a binding without a live
/// holder fails, naming the last holder, rather than showing it.
///
/// @tag ah-cli
/// @tag integration
/// @spec specs/Session-Handles.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sh_areq9_show_and_list_print_responsibilities() {
    let mut fixture = Fixture::new("show-and-list").await;
    fixture
        .register(
            "s-manager",
            serde_json::json!({
                "status": "running", "agent": "claude", "host": "m4", "name": "main-manager",
            }),
        )
        .await;
    fixture
        .register(
            "s-watchdog",
            serde_json::json!({
                "status": "running", "agent": "claude", "host": "m4", "name": "watchdog",
            }),
        )
        .await;
    fixture
        .register(
            "s-watchdog",
            serde_json::json!({
                "status": "completed", "agent": "claude", "host": "m4", "name": "watchdog",
                "endedAt": "2026-11-17T15:07:00Z",
            }),
        )
        .await;

    let bound = fixture.stdout(&[
        "session",
        "responsibility",
        "bind",
        "main-manager",
        "m4:main-manager",
    ]);
    assert!(
        bound.contains("Bound responsibility main-manager to m4:main-manager"),
        "{bound}; {}",
        fixture.hint()
    );
    fixture.stdout(&[
        "session",
        "responsibility",
        "bind",
        "watchdog",
        "m4:watchdog",
    ]);

    let shown = fixture.stdout(&["session", "show", "responsibility:main-manager"]);
    assert!(
        shown.contains("ID:        s-manager"),
        "{shown}; {}",
        fixture.hint()
    );
    assert!(
        shown.contains("Responsible for: main-manager"),
        "`show` prints the holder's responsibilities: {shown}; {}",
        fixture.hint()
    );
    let other = fixture.stdout(&["session", "show", "s-watchdog"]);
    assert!(
        !other.contains("Responsible for:"),
        "an ended session holds no responsibility: {other}; {}",
        fixture.hint()
    );

    let listed = fixture.stdout(&["session", "responsibility", "list"]);
    assert!(
        listed.contains("main-manager -> m4:main-manager\n  holder: m4:main-manager (s-manager)"),
        "{listed}; {}",
        fixture.hint()
    );
    assert!(
        listed.contains(
            "watchdog -> m4:watchdog\n  holder: no live holder; last held by m4:watchdog \
             (s-watchdog), ended 2026-11-17T15:07:00"
        ),
        "{listed}; {}",
        fixture.hint()
    );
    assert!(
        listed.contains("no newer session has registered with m4:watchdog since"),
        "{listed}; {}",
        fixture.hint()
    );

    // A reference to it fails, naming the last holder; it never shows it.
    let refused = fixture.ah(&["session", "show", "responsibility:watchdog"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    let stdout = String::from_utf8_lossy(&refused.stdout);
    assert!(!refused.status.success(), "{stdout}; {}", fixture.hint());
    assert!(!stdout.contains("ID:"), "{stdout}; {}", fixture.hint());
    assert!(
        stderr.contains("no live session") && stderr.contains("s-watchdog"),
        "{stderr}; {}",
        fixture.hint()
    );
}
