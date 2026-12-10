// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA6: bulk and incremental import from a host
//! (`ah session import --upload`, `specs/Fleet-Session-Archive.md` §3).
//!
//! Every test but the last three runs the real `ah` binary, in an isolated home
//! of synthetic native stores (Claude Code `~/.claude/projects`, Codex
//! `~/.codex/sessions`), against a real `ah-rest-server` the test starts on a
//! real SQLite database and recordings directory (single-user, authenticated
//! with the `[servers.<name>]` API key the host's configuration names). What
//! the server holds is read back from its recordings (`events.ahr`), its
//! database and its REST API.
//!
//! * A first run uploads every session; a second uploads nothing, without a
//!   request (it runs with the server stopped); a Windows-style working
//!   directory round-trips; a mock-agent rollout, a session the recorder's
//!   ledger lists, a path `[import] exclude` names and a file written within
//!   60 seconds are left out, the last until it is quiet.
//! * An appended transcript uploads only its new events; a rewritten one is
//!   re-imported in full.
//! * A run killed after its first append resumes: the next run uploads only
//!   the frames past the server's high-water mark, the recording holds every
//!   event once, and it is finalized; so is a first upload whose file grew
//!   before the next run.
//! * A session that only grew is appended to without a finalize while its
//!   file changed within six hours, and later runs send nothing for it; the
//!   first run after the file has been quiet for six hours finalizes it,
//!   whether it grew again or not. A first upload and a re-import finalize
//!   whatever the file's age. Whether a recording is finalized is read from
//!   the server's database (`recordings_index`).
//! * `--dry-run` uploads nothing and writes no state; after a real run it
//!   reports nothing left to import. It reports a session whose finalize
//!   waits `growing`, never `would-upload`, with what a real run would do.
//! * A tool output larger than the server's default 2 MiB request body limit
//!   (one frame of over 3 MiB) uploads in an append of its own, round-trips
//!   byte for byte, and is found by the session search, by a word at its start
//!   and a URL at its end.
//! * The upload rate limit is honoured: a run cannot send faster than the
//!   limit (a lower bound on the wall time, which a slow machine only
//!   lengthens).
//! * The stale-generation `409`: an upload superseded by a later
//!   registration registers again and completes (through the library entry
//!   point, which lets the test register between the steps).
//! * The recorder's ledger: the real watcher (`ah_agents`' recorder ingest)
//!   lists a transcript the launcher installed from an archive and does not
//!   list one followed for an in-place resume (FSA7b), and the import
//!   excludes the first and uploads the second.
//! * A sub-agent of a session the ledger lists (recorded by a direct session
//!   the server holds) is imported linked to that session
//!   (`parentSessionIds`), and `ah session list` folds it under it.
//! * A second run over unchanged sources converts nothing: an uploaded
//!   session is unchanged by its fingerprint, and an excluded one keeps its
//!   stored verdict (proved by making its file unreadable), until `--all` or
//!   a change judges it again.
//! * A run whose uploads fail still completes, and the next default run
//!   retries only the failed sessions.
//! * A conversion over `[import] conversion-time-limit-secs` (stalled by the
//!   import's fault injection, `stall-conversion:<text>`) is abandoned, the
//!   run completes and logs its plan and progress, and the next run retries
//!   the session.
//! * On Unix, the `session_import` token path end to end: a real hub
//!   (`ah server start`) and a real enrolled executor
//!   (`ah server enrollment-agent`), the import asking the enrollment daemon
//!   over its control socket (`import-token`), the daemon asking the hub over
//!   the fleet connection (`IssueSessionImportToken`), and the upload
//!   authenticated with that token, keyed under the executor.
//! * On Unix, the `403` fallback: a multi-tenant server refuses the user's
//!   configured credential, and the run switches once to the token of the
//!   enrollment that connects this host to that server; without one the
//!   refusal stands.
//! * The server's per-credential registration limit (§3 "Request limits of
//!   the import routes", HSS1): an upload of more sessions than a lowered
//!   limit admits waits out the `429` answers and uploads every session,
//!   logging each wait; a server that never admits the registration ends the
//!   session `failed` after the bounded retries, not a hang. Two devices
//!   importing with the same owner key are counted apart, by the
//!   `X-AH-Device-Id` header the upload sends (through the library entry
//!   point, which lets one test process act as two devices; the server's
//!   limiter runs on a manual clock that never moves, so no window frees).
//!
//! # Mocks and fault injection
//!
//! None of the components is mocked: the server, the CLI, the recorder's
//! watcher, the hub and the enrollment daemon are the production code. Two
//! deliberate test seams: a killed run is produced by the import's own fault
//! injection (`AH_SESSION_IMPORT_FAULT=abort-after-appends:1`, which ends
//! the process with `SIGKILL`, at a deterministic point instead of a
//! timing-dependent one), and the stale generation by a registration the
//! test sends from the upload's `registered` hook. One stand-in: the `403`
//! fallback test answers the enrollment daemon's control protocol itself, on
//! the real control socket, because the open-source hub cannot run
//! multi-tenant and so no real daemon can obtain a token a multi-tenant
//! server accepts; its token is minted by that server's own signer, and the
//! real daemon's path is the preceding test. The pacing tests lower the
//! server's import limits to a window of a second or two
//! (`ServerConfig::session_import_rate_limit`), and the exhausted-bound test
//! lowers the client's 20 retries to 2 with the internal test hook
//! `_AH_TEST_IMPORT_RATE_LIMIT_RETRIES`, so neither waits minutes; the
//! limiter and the pacing are the production code. All transcripts are
//! synthetic.

use ah_process_output::ReliableOutput;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/import_child_env.rs"]
mod import_child_env;
#[cfg(unix)]
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ah_agents::recorded_native_sessions::{LEDGER_FILE_NAME, RecordedNativeSessionsLedger};
use ah_cli::session_file_cmd::SessionFileAgent;
use ah_cli::session_import::{ConvertedSession, ImportOptions, convert_native_session};
use ah_cli::session_import_upload::{
    NoHooks, UploadHooks, UploadOptions, upload_converted_session,
};
use ah_core::observed_events::AgentType;
use ah_local_db::{ChatHistoryKeySource, ChatHistoryResult, SymmetricKey};
use ah_rest_api_contract::{SessionEvent, SessionImportAction, SessionImportResponse};
use ah_rest_client::{AuthConfig, AuthMethod, RestClient};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, ahr_events::events_ahr_path,
    ahr_events::reconstruct_session_events, config::SessionImportRateLimitConfig,
    dependencies::DefaultServerDependencies, middleware::rate_limit::LimiterClock,
};
use failure_log::FailureLog;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const SUITE: &str = "session_import_upload";
const OWNER_KEY: &str = "fsa6-owner-api-key";
/// The session secret of a multi-tenant test server: it signs the users' JWTs
/// and the recording-upload tokens.
const TEST_JWT_SECRET: &str = "fsa6-test-session-secret-do-not-use-in-production";

/// The session index's master key on the test servers: a fixed key instead of
/// the host's keyring, which a test must not touch.
#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x6a; 32]))
    }
}

// =============================================================================
// The server
// =============================================================================

struct TestServer {
    base_url: String,
    recordings_dir: PathBuf,
    database_path: PathBuf,
    handle: JoinHandle<()>,
    client: Client,
    _tmp: TempDir,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TestServer {
    /// A real single-user server on a SQLite file and a recordings directory,
    /// authenticated with [`OWNER_KEY`].
    async fn start() -> Self {
        Self::start_in(DeploymentMode::SingleUser).await
    }

    /// A real server in `mode`. A multi-tenant one also verifies JWTs and
    /// recording-upload tokens signed with [`TEST_JWT_SECRET`].
    async fn start_in(mode: DeploymentMode) -> Self {
        Self::start_with(mode, SessionImportRateLimitConfig::default()).await
    }

    /// [`Self::start_in`] with the import routes' per-credential limits
    /// `limits` (the pacing tests lower them to a short window).
    async fn start_with(mode: DeploymentMode, limits: SessionImportRateLimitConfig) -> Self {
        let tmp = TempDir::new().expect("server dir");
        let recordings_dir = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
        let database_path = tmp.path().join("server.sqlite");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let config = ServerConfig {
            bind_addr: addr,
            database_path: database_path.to_string_lossy().into_owned(),
            recordings_dir: Some(recordings_dir.clone()),
            deployment_mode: mode,
            jwt_secret: matches!(mode, DeploymentMode::MultiTenant)
                .then(|| TEST_JWT_SECRET.to_string()),
            api_key: Some(OWNER_KEY.to_string()),
            api_keys: Some(HashMap::new()),
            index_recordings_on_upload: true,
            session_import_rate_limit: limits,
            ..Default::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("server deps");
        let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();
        state.chat_history_keys = Arc::new(FixedKeys);
        let server = Server::with_state(config, state).await.expect("server");
        let server = server.bind_with_listener(listener).await.expect("listener");
        let base_url = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            server.serve().await.expect("serve");
            for abort in abort_handles.drain(..) {
                abort.abort();
            }
        });
        let client = Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while client
            .get(format!("{base_url}/api/v1/healthz"))
            .send()
            .await
            .map(|r| !r.status().is_success())
            .unwrap_or(true)
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "server never healthy"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            base_url,
            recordings_dir,
            database_path,
            handle,
            client,
            _tmp: tmp,
        }
    }

    /// The recording index row of a session, as the server's database holds
    /// it: its high-water mark and whether it is finalized (`None` without a
    /// row). A finalize answers once the row says so (Fleet-Session-Archive.md
    /// §3, "Limits on the server"), so a run that finalized has written it.
    fn recording_state(&self, session_id: &str) -> Option<(u64, bool)> {
        let db = rusqlite::Connection::open(&self.database_path).expect("open the server database");
        db.query_row(
            "SELECT acknowledged_seq, finalized FROM recordings_index WHERE session_id = ?1",
            [session_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .map(|(seq, finalized)| (u64::try_from(seq).expect("a sequence"), finalized != 0))
        .ok()
    }

    /// The events of a session's recording, as the server's readers decode
    /// them.
    fn events(&self, session_id: &str) -> Vec<SessionEvent> {
        let path = events_ahr_path(&self.recordings_dir, session_id);
        if !path.exists() {
            return Vec::new();
        }
        reconstruct_session_events(&path).expect("read events.ahr")
    }

    /// `GET path` with the owner key, as JSON.
    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let response = self
            .client
            .get(format!("{}{path}", self.base_url))
            .header("Authorization", format!("ApiKey {OWNER_KEY}"))
            .send()
            .await
            .expect("GET");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    /// `PUT path` with the owner key, `headers` and the JSON `body`.
    async fn put(&self, path: &str, headers: &[(&str, &str)], body: &Value) -> (StatusCode, Value) {
        let mut request = self
            .client
            .put(format!("{}{path}", self.base_url))
            .header("Authorization", format!("ApiKey {OWNER_KEY}"))
            .json(body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.expect("PUT");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    /// `GET /api/v1/search/sessions?q=<query>` with the owner key: the hits'
    /// session ids.
    async fn search(&self, query: &str) -> Vec<String> {
        let response = self
            .client
            .get(format!("{}/api/v1/search/sessions", self.base_url))
            .header("Authorization", format!("ApiKey {OWNER_KEY}"))
            .query(&[("q", query)])
            .send()
            .await
            .expect("search");
        assert_eq!(response.status(), StatusCode::OK, "search {query:?}");
        let body: Value = response.json().await.expect("search JSON");
        body["hits"]
            .as_array()
            .unwrap_or_else(|| panic!("hits in {body}"))
            .iter()
            .filter_map(|hit| hit["session_id"].as_str().map(str::to_string))
            .collect()
    }

    fn rest_client(&self) -> RestClient {
        RestClient::from_url(
            &self.base_url,
            AuthConfig {
                method: AuthMethod::api_key(OWNER_KEY),
                ..AuthConfig::default()
            },
        )
        .expect("client")
    }
}

// =============================================================================
// The host
// =============================================================================

/// An isolated host: its home (the native stores), `AH_HOME` (configuration,
/// ledger and import state) and temporary directory, under a root that is not
/// a temporary root (so the synthetic sessions' working directories are not
/// test pollution).
struct Host {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    ah_home: PathBuf,
    tmpdir: PathBuf,
}

impl Host {
    fn new() -> Self {
        Self::under(Path::new(env!("CARGO_TARGET_TMPDIR")))
    }

    fn under(parent: &Path) -> Self {
        std::fs::create_dir_all(parent).expect("parent");
        let tmp = tempfile::Builder::new().prefix("fsa6-").tempdir_in(parent).expect("host");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical root");
        let host = Self {
            home: root.join("home"),
            ah_home: root.join("ah-home"),
            tmpdir: root.join("tmp"),
            root,
            _tmp: tmp,
        };
        for dir in [&host.home, &host.ah_home, &host.tmpdir] {
            std::fs::create_dir_all(dir).expect("host dir");
        }
        host
    }

    /// Write `$AH_HOME/config.toml`: the server `test` at `server_url` with
    /// the owner key (none when `api_key` is `None`), and `[import]` with
    /// `import_toml` (the import runs at normal priority, unthrottled, unless
    /// it says otherwise).
    fn configure(&self, server_url: &str, api_key: Option<&str>, import_toml: &str) {
        let key = api_key.map(|key| format!("api_key = \"{key}\"\n")).unwrap_or_default();
        let config = format!(
            "[servers.test]\nurl = \"{server_url}\"\nauth_mode = \"api_key\"\n{key}\n\
             [import]\nlow-priority = false\nmax-upload-bytes-per-second = 0\n{import_toml}\n"
        );
        std::fs::write(self.ah_home.join("config.toml"), config).expect("config");
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(args)
            .current_dir(&self.tmpdir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("TMPDIR", &self.tmpdir)
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1");
        // The native agent store home and the per-user directories on
        // Windows: with them cleared, the import read the developer's own
        // stores.
        import_child_env::isolate_windows_profile(&mut command, &self.home, &self.tmpdir);
        command
    }

    async fn run(&self, log: &mut FailureLog, mut command: Command, label: &str) -> Output {
        let output = tokio::task::spawn_blocking(move || command.reliable_output())
            .await
            .expect("join")
            .expect("run ah");
        log.output(label, &output);
        output
    }

    /// `ah session import --upload --server test --json <extra>`: its report.
    async fn upload(&self, log: &mut FailureLog, extra: &[&str]) -> Value {
        let output = self.upload_output(log, extra, &[]).await;
        assert!(
            output.status.success(),
            "ah session import --upload {extra:?} failed; log {}",
            log.path().display()
        );
        serde_json::from_slice(&output.stdout).expect("the report is JSON")
    }

    async fn upload_output(
        &self,
        log: &mut FailureLog,
        extra: &[&str],
        env: &[(&str, &str)],
    ) -> Output {
        let mut args = vec![
            "session", "import", "--upload", "--server", "test", "--json",
        ];
        args.extend_from_slice(extra);
        let mut command = self.command(&args);
        for (key, value) in env {
            command.env(key, value);
        }
        self.run(log, command, &format!("ah {}", args.join(" "))).await
    }

    fn claude_dir(&self) -> PathBuf {
        self.home.join(".claude/projects/-home-dev-fsa6")
    }

    /// A Claude Code transcript of `turns` question-and-answer pairs, written
    /// and made quiet.
    fn claude(&self, id: &str, cwd: &str, turns: usize) -> PathBuf {
        let path = self.claude_dir().join(format!("{id}.jsonl"));
        write_lines(&path, &claude_lines(id, cwd, 0, turns, ""));
        quiet(&path);
        path
    }

    /// A Codex rollout of the given `originator`, written and made quiet.
    fn codex(&self, id: &str, originator: &str) -> PathBuf {
        let path = self.home.join(format!(
            ".codex/sessions/2026/10/02/rollout-2026-10-02T08-00-00-{id}.jsonl"
        ));
        write_lines(&path, &codex_lines(id, originator));
        quiet(&path);
        path
    }

    fn ledger(&self) -> RecordedNativeSessionsLedger {
        RecordedNativeSessionsLedger::new(self.ah_home.join(LEDGER_FILE_NAME), "ah-recorded-1")
    }
}

// =============================================================================
// Synthetic transcripts
// =============================================================================

fn claude_record(session: &str, cwd: &str, fields: Value) -> String {
    let mut record = json!({
        "parentUuid": null, "isSidechain": false, "userType": "external",
        "cwd": cwd, "sessionId": session, "version": "9.9.6", "gitBranch": "fsa6-branch",
    });
    for (key, value) in fields.as_object().expect("object") {
        record[key] = value.clone();
    }
    record.to_string()
}

/// Turns `first..first + turns` of a Claude Code session: each a user line
/// and an assistant line (`padding` appended to the answer).
fn claude_lines(
    session: &str,
    cwd: &str,
    first: usize,
    turns: usize,
    padding: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    for turn in first..first + turns {
        let second = turn * 2;
        lines.push(claude_record(
            session,
            cwd,
            json!({"type": "user", "uuid": format!("u{turn}"),
                   "timestamp": timestamp(second),
                   "message": {"role": "user", "content": format!("Question {turn}?")}}),
        ));
        lines.push(claude_record(
            session,
            cwd,
            json!({"type": "assistant", "uuid": format!("a{turn}"), "parentUuid": format!("u{turn}"),
                   "timestamp": timestamp(second + 1),
                   "message": {"role": "assistant", "model": "claude-synthetic-6",
                               "content": [{"type": "text", "text": format!("Answer {turn}.{padding}")}]}}),
        ));
    }
    lines
}

fn timestamp(second: usize) -> String {
    let base = chrono::DateTime::parse_from_rfc3339("2026-10-02T08:00:00Z").expect("base");
    (base + chrono::Duration::seconds(second as i64))
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn codex_lines(id: &str, originator: &str) -> Vec<String> {
    vec![
        json!({"timestamp": timestamp(0), "type": "session_meta", "payload": {
            "id": id, "timestamp": timestamp(0), "cwd": "/home/dev/fsa6-codex",
            "originator": originator, "cli_version": "0.999.1", "source": "cli"}})
        .to_string(),
        json!({"timestamp": timestamp(1), "type": "response_item",
               "payload": {"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": "Synthetic question."}]}})
        .to_string(),
        json!({"timestamp": timestamp(2), "type": "response_item",
               "payload": {"type": "message", "role": "assistant",
                           "content": [{"type": "output_text", "text": "Synthetic answer."}]}})
        .to_string(),
    ]
}

fn write_lines(path: &Path, lines: &[String]) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture dir");
    std::fs::write(path, lines.join("\n") + "\n").expect("write fixture");
}

fn append_lines(path: &Path, lines: &[String]) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("open");
    file.write_all((lines.join("\n") + "\n").as_bytes()).expect("append");
}

/// Make `path` look written ten minutes ago, past the import's 60-second quiet
/// period.
fn quiet(path: &Path) {
    let file = std::fs::OpenOptions::new().write(true).open(path).expect("open");
    file.set_modified(SystemTime::now() - Duration::from_secs(600))
        .expect("set mtime");
}

/// Make `path` look last written `age` ago.
fn age(path: &Path, age: Duration) {
    let file = std::fs::OpenOptions::new().write(true).open(path).expect("open");
    file.set_modified(SystemTime::now() - age).expect("set mtime");
}

/// Longer than the import's quiet period before it finalizes a grown session
/// (six hours, Fleet-Session-Archive.md §3 "Bulk import" step 5).
const PAST_GROWTH_QUIET_PERIOD: Duration = Duration::from_secs(7 * 3600);

/// Past the 60-second quiet period of discovery, yet after the cutoff (the
/// last completed run's start less two minutes) of a run that follows one
/// that just ended, so a default run takes the file in scope.
const JUST_QUIET: Duration = Duration::from_secs(90);

async fn convert(path: &Path, agent: SessionFileAgent) -> ConvertedSession {
    convert_native_session(
        path,
        &ImportOptions {
            source_agent: Some(agent),
            origin_host: None,
        },
    )
    .await
    .expect("convert the synthetic session")
}

/// The converted frames as the server decodes them.
fn expected_events(converted: &ConvertedSession) -> Vec<Value> {
    converted
        .frames
        .iter()
        .map(|frame| {
            let event: SessionEvent = serde_json::from_slice(&frame.payload).expect("event");
            serde_json::to_value(event).expect("value")
        })
        .collect()
}

fn as_values(events: &[SessionEvent]) -> Vec<Value> {
    events.iter().map(|event| serde_json::to_value(event).expect("value")).collect()
}

/// The report's result for the session file `path`.
fn result_for<'r>(report: &'r Value, path: &Path) -> &'r Value {
    report["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .find(|session| session["path"].as_str() == Some(path.to_str().expect("utf-8")))
        .unwrap_or_else(|| panic!("no result for {}: {report:#}", path.display()))
}

fn count(report: &Value, section: &str, key: &str) -> u64 {
    report[section][key].as_u64().unwrap_or(0)
}

/// Whether `value` holds the string `needle` anywhere.
fn holds_string(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text == needle,
        Value::Array(items) => items.iter().any(|item| holds_string(item, needle)),
        Value::Object(map) => map.values().any(|item| holds_string(item, needle)),
        _ => false,
    }
}

// =============================================================================
// Tests
// =============================================================================

const WINDOWS_CWD: &str = r"C:\Users\dev\fsa6-windows";

#[tokio::test(flavor = "multi_thread")]
async fn a_first_run_uploads_every_session_and_a_second_uploads_nothing() {
    let mut log = FailureLog::new(SUITE, "first_run_then_nothing");
    let server = TestServer::start().await;
    let host = Host::new();
    let excluded_dir = host.home.join(".claude/projects/-home-dev-private");
    host.configure(
        &server.base_url,
        Some(OWNER_KEY),
        &format!("exclude = [\"{}\"]\n", excluded_dir.display()),
    );

    let plain = host.claude("11111111-1111-4111-8111-111111111111", "/home/dev/fsa6", 3);
    let windows = host.claude("22222222-2222-4222-8222-222222222222", WINDOWS_CWD, 2);
    let codex = host.codex("33333333-3333-4333-8333-333333333333", "codex_cli_rs");
    let mock = host.codex("44444444-4444-4444-8444-444444444444", "mock-agent");
    let recorded = host.claude("55555555-5555-4555-8555-555555555555", "/home/dev/fsa6", 1);
    host.ledger()
        .record(
            &AgentType::ClaudeCode,
            "55555555-5555-4555-8555-555555555555",
            &recorded,
        )
        .expect("ledger line");
    let private = excluded_dir.join("66666666-6666-4666-8666-666666666666.jsonl");
    write_lines(
        &private,
        &claude_lines(
            "66666666-6666-4666-8666-666666666666",
            "/home/dev/private",
            0,
            1,
            "",
        ),
    );
    quiet(&private);
    // Written just now: left out until it has been quiet for 60 seconds.
    let active = host.claude_dir().join("77777777-7777-4777-8777-777777777777.jsonl");
    write_lines(
        &active,
        &claude_lines(
            "77777777-7777-4777-8777-777777777777",
            "/home/dev/fsa6",
            0,
            1,
            "",
        ),
    );

    let first = host.upload(&mut log, &[]).await;
    log.note(&format!("first run: {first:#}"));
    assert_eq!(count(&first, "actions", "created"), 3, "{first:#}");
    assert_eq!(
        count(&first, "excluded", "test-pollution:mock-agent-originator"),
        1
    );
    assert_eq!(count(&first, "excluded", "recorded-by-agent-harbor"), 1);
    assert_eq!(
        count(&first, "left_out", "excluded-by-config"),
        1,
        "{first:#}"
    );
    assert_eq!(count(&first, "left_out", "active"), 1, "{first:#}");
    assert_eq!(result_for(&first, &mock)["action"], "excluded");
    assert_eq!(result_for(&first, &recorded)["action"], "excluded");

    for (path, agent) in [
        (&plain, SessionFileAgent::ClaudeCode),
        (&windows, SessionFileAgent::ClaudeCode),
        (&codex, SessionFileAgent::Codex),
    ] {
        let result = result_for(&first, path);
        assert_eq!(result["action"], "created", "{result:#}");
        let session_id = result["session_id"].as_str().expect("session id");
        let converted = convert(path, agent).await;
        assert_eq!(
            result["frames_uploaded"].as_u64(),
            Some(converted.frames.len() as u64)
        );
        assert_eq!(
            as_values(&server.events(session_id)),
            expected_events(&converted),
            "the recording of {} is its conversion, every frame once",
            path.display()
        );
    }

    // The Windows working directory reaches the server as written.
    let windows_session = result_for(&first, &windows)["session_id"].as_str().expect("id");
    let (status, session) = server.get(&format!("/api/v1/sessions/{windows_session}")).await;
    assert_eq!(status, StatusCode::OK, "{session:#}");
    assert!(
        holds_string(&session, WINDOWS_CWD),
        "the session names {WINDOWS_CWD}: {session:#}"
    );
    let SessionEvent::Log(first_frame) = &server.events(windows_session)[0] else {
        panic!("frame 1 is the session information");
    };
    assert!(
        String::from_utf8_lossy(&first_frame.message).contains(&format!("cwd={WINDOWS_CWD}")),
        "the session information carries the cwd"
    );

    // The second run makes no request at all: the server is gone.
    let server_url = server.base_url.clone();
    drop(server);
    let second = host.upload(&mut log, &["--all"]).await;
    log.note(&format!("second run: {second:#}"));
    assert_eq!(second["frames_uploaded"], 0, "{second:#}");
    assert_eq!(count(&second, "actions", "unchanged"), 3, "{second:#}");
    assert_eq!(count(&second, "actions", "created"), 0, "{second:#}");
    assert_eq!(count(&second, "actions", "failed"), 0, "{second:#}");
    assert_eq!(second["server"].as_str(), Some(server_url.as_str()));

    // The active file, once quiet, is uploaded by the next run (to a new
    // server: it was never uploaded anywhere).
    let server = TestServer::start().await;
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    quiet(&active);
    let third = host.upload(&mut log, &[&active.to_string_lossy()]).await;
    assert_eq!(
        result_for(&third, &active)["action"],
        "created",
        "{third:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_appended_transcript_uploads_only_its_new_events_and_a_rewritten_one_is_reimported() {
    let mut log = FailureLog::new(SUITE, "appended_and_rewritten");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let grown_id = "aaaaaaaa-1111-4111-8111-111111111111";
    let rewritten_id = "bbbbbbbb-2222-4222-8222-222222222222";
    let grown = host.claude(grown_id, "/home/dev/fsa6", 3);
    let rewritten = host.claude(rewritten_id, "/home/dev/fsa6", 3);
    let first = host.upload(&mut log, &[]).await;
    let before = convert(&grown, SessionFileAgent::ClaudeCode).await.frames.len() as u64;
    assert_eq!(
        result_for(&first, &grown)["frames_uploaded"].as_u64(),
        Some(before)
    );

    append_lines(&grown, &claude_lines(grown_id, "/home/dev/fsa6", 3, 2, ""));
    quiet(&grown);
    write_lines(
        &rewritten,
        &claude_lines(rewritten_id, "/home/dev/fsa6", 0, 3, " (rewritten)"),
    );
    quiet(&rewritten);

    let second = host.upload(&mut log, &["--all"]).await;
    log.note(&format!("second run: {second:#}"));
    let grown_result = result_for(&second, &grown);
    let after = convert(&grown, SessionFileAgent::ClaudeCode).await;
    assert_eq!(grown_result["action"], "appended", "{grown_result:#}");
    assert_eq!(grown_result["acknowledged_before"].as_u64(), Some(before));
    assert_eq!(
        grown_result["frames_uploaded"].as_u64(),
        Some(after.frames.len() as u64 - before),
        "only the new events are uploaded"
    );
    let grown_session = grown_result["session_id"].as_str().expect("id");
    assert_eq!(
        result_for(&first, &grown)["session_id"].as_str(),
        Some(grown_session),
        "the same session grows"
    );
    assert_eq!(
        as_values(&server.events(grown_session)),
        expected_events(&after)
    );

    let rewritten_result = result_for(&second, &rewritten);
    let rewritten_converted = convert(&rewritten, SessionFileAgent::ClaudeCode).await;
    assert_eq!(
        rewritten_result["action"], "reimported",
        "{rewritten_result:#}"
    );
    assert_eq!(
        rewritten_result["frames_uploaded"].as_u64(),
        Some(rewritten_converted.frames.len() as u64)
    );
    let rewritten_session = rewritten_result["session_id"].as_str().expect("id");
    assert_eq!(
        as_values(&server.events(rewritten_session)),
        expected_events(&rewritten_converted),
        "the re-imported recording holds the rewritten session only"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_run_resumes_without_duplicating_events() {
    let mut log = FailureLog::new(SUITE, "killed_run_resumes");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "concurrency = 1\n");
    // Enough frames for three appends (256 frames each).
    let long = host.claude(
        "cccccccc-3333-4333-8333-333333333333",
        "/home/dev/fsa6",
        350,
    );
    let converted = convert(&long, SessionFileAgent::ClaudeCode).await;
    assert!(
        converted.frames.len() > 512,
        "{} frames",
        converted.frames.len()
    );

    let killed = host
        .upload_output(
            &mut log,
            &[],
            &[("AH_SESSION_IMPORT_FAULT", "abort-after-appends:1")],
        )
        .await;
    assert!(!killed.status.success(), "the run was aborted");
    // Killed as a `SIGKILL` ends it, not aborted: a `SIGABRT` dumps core, and
    // a host whose core helper symbolizes the debug binary keeps the dying
    // process for over a minute.
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(
            killed.status.signal(),
            Some(libc::SIGKILL),
            "the fault ends the run with SIGKILL: {:?}",
            killed.status
        );
    }

    let resumed = host.upload(&mut log, &[]).await;
    log.note(&format!("resumed run: {resumed:#}"));
    let result = result_for(&resumed, &long);
    assert_eq!(result["action"], "resumed", "{result:#}");
    assert_eq!(result["acknowledged_before"].as_u64(), Some(256));
    assert_eq!(
        result["frames_uploaded"].as_u64(),
        Some(converted.frames.len() as u64 - 256),
        "only the frames past the high-water mark are sent"
    );
    let session_id = result["session_id"].as_str().expect("id");
    assert_eq!(
        as_values(&server.events(session_id)),
        expected_events(&converted),
        "every event is in the recording once"
    );
    // A first upload finishes with its finalize, though its file changed
    // minutes ago: only a grown session's finalize waits.
    assert_eq!(
        server.recording_state(session_id),
        Some((converted.frames.len() as u64, true)),
        "the resumed first upload is finalized"
    );
    assert!(result.get("finalize_deferred").is_none_or(|deferred| deferred == false));
}

/// Fleet-Session-Archive.md §3 "Bulk import" step 5 (design choice:
/// session-search-mgr, 2026-12-05): a session that only grew is appended to
/// without a finalize while its native file changed within the last six
/// hours, every frame acknowledged, and later runs that find it unchanged
/// convert nothing and send nothing. The first run after its file has been
/// quiet for six hours finalizes it: one that grew again on the way (an
/// `append`), and one with nothing new (`unchanged`). That run is a default
/// one, whose cutoff is past both files' times: a session whose finalize
/// waits stays in scope until it is finalized.
#[tokio::test(flavor = "multi_thread")]
async fn a_grown_session_is_finalized_only_once_its_file_is_quiet() {
    let mut log = FailureLog::new(SUITE, "grown_finalize_deferred");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let regrown_id = "abababab-1111-4111-8111-111111111111";
    let stilled_id = "cdcdcdcd-2222-4222-8222-222222222222";
    let regrown = host.claude(regrown_id, "/home/dev/fsa6", 3);
    let stilled = host.claude(stilled_id, "/home/dev/fsa6", 2);

    let first = host.upload(&mut log, &[]).await;
    log.note(&format!("first run: {first:#}"));
    for path in [&regrown, &stilled] {
        let result = result_for(&first, path);
        assert_eq!(result["action"], "created", "{first:#}");
        let session_id = result["session_id"].as_str().expect("id");
        let frames = convert(path, SessionFileAgent::ClaudeCode).await.frames.len() as u64;
        assert_eq!(
            server.recording_state(session_id),
            Some((frames, true)),
            "a first upload is finalized whatever its file's age"
        );
    }
    let session =
        |path: &Path| result_for(&first, path)["session_id"].as_str().expect("id").to_string();
    let (regrown_session, stilled_session) = (session(&regrown), session(&stilled));

    // Both grow, and were written a minute and a half ago: past the 60-second
    // quiet period, after the last run's cutoff.
    append_lines(
        &regrown,
        &claude_lines(regrown_id, "/home/dev/fsa6", 3, 2, ""),
    );
    age(&regrown, JUST_QUIET);
    append_lines(
        &stilled,
        &claude_lines(stilled_id, "/home/dev/fsa6", 2, 1, ""),
    );
    age(&stilled, JUST_QUIET);
    let grown = host.upload(&mut log, &[]).await;
    log.note(&format!("grown run: {grown:#}"));
    for (path, session_id) in [(&regrown, &regrown_session), (&stilled, &stilled_session)] {
        let result = result_for(&grown, path);
        let converted = convert(path, SessionFileAgent::ClaudeCode).await;
        assert_eq!(result["action"], "appended", "{result:#}");
        assert_eq!(result["finalize_deferred"], true, "{result:#}");
        assert_eq!(
            server.recording_state(session_id),
            Some((converted.frames.len() as u64, false)),
            "every frame acknowledged, the recording not finalized: {}",
            path.display()
        );
        assert_eq!(
            as_values(&server.events(session_id)),
            expected_events(&converted)
        );
    }
    assert_eq!(grown["finalize_deferred"], 2, "{grown:#}");

    // Nothing changed: the deferred sessions are neither converted nor sent.
    let idle = host.upload(&mut log, &[]).await;
    log.note(&format!("idle run: {idle:#}"));
    assert_eq!(idle["converted"], 0, "{idle:#}");
    for (path, session_id) in [(&regrown, &regrown_session), (&stilled, &stilled_session)] {
        let result = result_for(&idle, path);
        assert_eq!(result["action"], "unchanged", "{result:#}");
        assert_eq!(result["finalize_deferred"], true, "{result:#}");
        assert_eq!(
            server.recording_state(session_id).map(|(_, done)| done),
            Some(false)
        );
    }

    // One grows again and both have been quiet for over six hours.
    append_lines(
        &regrown,
        &claude_lines(regrown_id, "/home/dev/fsa6", 5, 1, ""),
    );
    age(&regrown, PAST_GROWTH_QUIET_PERIOD);
    age(&stilled, PAST_GROWTH_QUIET_PERIOD);
    let settled = host.upload(&mut log, &[]).await;
    log.note(&format!("settled run: {settled:#}"));
    let before = convert(&stilled, SessionFileAgent::ClaudeCode).await.frames.len() as u64;
    let regrown_result = result_for(&settled, &regrown);
    assert_eq!(regrown_result["action"], "appended", "{settled:#}");
    let regrown_frames = convert(&regrown, SessionFileAgent::ClaudeCode).await.frames.len() as u64;
    assert_eq!(
        server.recording_state(&regrown_session),
        Some((regrown_frames, true)),
        "grown and quiet: appended and finalized"
    );
    let stilled_result = result_for(&settled, &stilled);
    assert_eq!(stilled_result["action"], "unchanged", "{settled:#}");
    assert_eq!(stilled_result["frames_uploaded"], 0, "{settled:#}");
    assert_eq!(
        server.recording_state(&stilled_session),
        Some((before, true)),
        "quiet with nothing new: finalized"
    );
    for result in [regrown_result, stilled_result] {
        assert!(
            result.get("finalize_deferred").is_none_or(|deferred| deferred == false),
            "{result:#}"
        );
    }

    // Finalized and unchanged: skipped without a request, as any other.
    let after = host.upload(&mut log, &[]).await;
    assert_eq!(after["converted"], 0, "{after:#}");
    assert_eq!(
        after["sessions"].as_array().map(Vec::len),
        Some(0),
        "{after:#}"
    );
}

/// A session whose earlier frames changed (`reimport`) is finalized by the
/// run that re-imports it, though its file changed minutes ago and its last
/// finalize was deferred: only a grown session's finalize waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_rewritten_session_is_finalized_whatever_its_files_age() {
    let mut log = FailureLog::new(SUITE, "rewritten_finalized");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let id = "efefefef-3333-4333-8333-333333333333";
    let path = host.claude(id, "/home/dev/fsa6", 3);
    let first = host.upload(&mut log, &[]).await;
    let session_id = result_for(&first, &path)["session_id"].as_str().expect("id").to_string();

    append_lines(&path, &claude_lines(id, "/home/dev/fsa6", 3, 1, ""));
    age(&path, JUST_QUIET);
    let grown = host.upload(&mut log, &[]).await;
    assert_eq!(result_for(&grown, &path)["action"], "appended", "{grown:#}");
    assert_eq!(
        server.recording_state(&session_id).map(|(_, done)| done),
        Some(false)
    );

    write_lines(
        &path,
        &claude_lines(id, "/home/dev/fsa6", 0, 3, " (rewritten)"),
    );
    age(&path, JUST_QUIET);
    let rewritten = host.upload(&mut log, &[]).await;
    log.note(&format!("rewritten run: {rewritten:#}"));
    let result = result_for(&rewritten, &path);
    assert_eq!(result["action"], "reimported", "{result:#}");
    assert_eq!(result["session_id"].as_str(), Some(session_id.as_str()));
    let converted = convert(&path, SessionFileAgent::ClaudeCode).await;
    assert_eq!(
        server.recording_state(&session_id),
        Some((converted.frames.len() as u64, true)),
        "the re-import is finalized"
    );
    assert!(
        result.get("finalize_deferred").is_none_or(|deferred| deferred == false),
        "{result:#}"
    );
}

/// A first upload a killed run left unfinished is finalized by the next run
/// even when its file grew in between, so that run's registration answers
/// `append`: the recording was never finalized, and the first upload's
/// finalize does not wait for the file to be quiet.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_first_upload_is_finalized_even_after_its_file_grew() {
    let mut log = FailureLog::new(SUITE, "interrupted_first_upload_grew");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "concurrency = 1\n");
    let id = "f0f0f0f0-4444-4444-8444-444444444444";
    // Enough frames for two appends (256 frames each).
    let path = host.claude(id, "/home/dev/fsa6", 200);
    let killed = host
        .upload_output(
            &mut log,
            &[],
            &[("AH_SESSION_IMPORT_FAULT", "abort-after-appends:1")],
        )
        .await;
    assert!(!killed.status.success(), "the run was aborted");

    append_lines(&path, &claude_lines(id, "/home/dev/fsa6", 200, 2, ""));
    age(&path, JUST_QUIET);
    let next = host.upload(&mut log, &[]).await;
    log.note(&format!("next run: {next:#}"));
    let result = result_for(&next, &path);
    assert_eq!(result["action"], "appended", "{result:#}");
    assert_eq!(
        result["acknowledged_before"].as_u64(),
        Some(256),
        "{result:#}"
    );
    let session_id = result["session_id"].as_str().expect("id");
    let converted = convert(&path, SessionFileAgent::ClaudeCode).await;
    assert_eq!(
        as_values(&server.events(session_id)),
        expected_events(&converted)
    );
    assert_eq!(
        server.recording_state(session_id),
        Some((converted.frames.len() as u64, true)),
        "the interrupted first upload is finalized"
    );
    assert!(
        result.get("finalize_deferred").is_none_or(|deferred| deferred == false),
        "{result:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_uploads_nothing_and_then_reports_nothing_left() {
    let mut log = FailureLog::new(SUITE, "dry_run");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let session = host.claude("dddddddd-4444-4444-8444-444444444444", "/home/dev/fsa6", 2);

    let dry = host.upload(&mut log, &["--all", "--dry-run"]).await;
    assert_eq!(
        result_for(&dry, &session)["action"],
        "would-upload",
        "{dry:#}"
    );
    assert_eq!(dry["frames_uploaded"], 0);
    let (status, sessions) = server.get("/api/v1/sessions").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !serde_json::to_string(&sessions).expect("json").contains("dddddddd"),
        "nothing was registered: {sessions:#}"
    );
    assert!(
        !host.ah_home.join("session-import").exists(),
        "a dry run writes no state"
    );

    host.upload(&mut log, &[]).await;
    let after = host.upload(&mut log, &["--all", "--dry-run"]).await;
    assert_eq!(count(&after, "actions", "would-upload"), 0, "{after:#}");
    assert_eq!(result_for(&after, &session)["action"], "unchanged");
}

/// Fleet-Session-Archive.md §3 "Bulk import" `--dry-run` (requested by
/// fsa-mgr via session-search-mgr, 2026-12-05, for FSA8's census): a session
/// whose finalize waits is reported `growing`, never `would-upload`, because
/// the server holds every frame the import uploaded. Its detail says what a
/// real run would do: nothing (no detail) when the session neither grew nor is
/// quiet, `changed` when it grew again (whether or not its file is now quiet),
/// `finalize` when it did not grow and its file is now quiet.
/// A never-uploaded session in the same dry run is still `would-upload` `new`,
/// and a finalized unchanged one is `unchanged`.
#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_reports_a_session_whose_finalize_waits_as_growing() {
    let mut log = FailureLog::new(SUITE, "dry_run_growing");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let idle_id = "e1e1e1e1-1111-4111-8111-111111111111";
    let regrown_id = "e2e2e2e2-2222-4222-8222-222222222222";
    let stilled_id = "e3e3e3e3-3333-4333-8333-333333333333";
    let regrown_quiet_id = "e6e6e6e6-6666-4666-8666-666666666666";
    let idle = host.claude(idle_id, "/home/dev/fsa6", 2);
    let regrown = host.claude(regrown_id, "/home/dev/fsa6", 2);
    let stilled = host.claude(stilled_id, "/home/dev/fsa6", 2);
    let regrown_quiet = host.claude(regrown_quiet_id, "/home/dev/fsa6", 2);
    let finalized = host.claude("e4e4e4e4-4444-4444-8444-444444444444", "/home/dev/fsa6", 2);

    let first = host.upload(&mut log, &[]).await;
    log.note(&format!("first run: {first:#}"));
    for path in [&idle, &regrown, &stilled, &regrown_quiet, &finalized] {
        assert_eq!(result_for(&first, path)["action"], "created", "{first:#}");
    }

    // Four grow and were written a minute and a half ago: the run appends
    // to them and defers their finalize.
    for (path, id) in [
        (&idle, idle_id),
        (&regrown, regrown_id),
        (&stilled, stilled_id),
        (&regrown_quiet, regrown_quiet_id),
    ] {
        append_lines(path, &claude_lines(id, "/home/dev/fsa6", 2, 1, ""));
        age(path, JUST_QUIET);
    }
    let grown = host.upload(&mut log, &[]).await;
    log.note(&format!("grown run: {grown:#}"));
    for path in [&idle, &regrown, &stilled, &regrown_quiet] {
        let result = result_for(&grown, path);
        assert_eq!(result["action"], "appended", "{result:#}");
        assert_eq!(result["finalize_deferred"], true, "{result:#}");
    }

    // `idle` is left as it is; `regrown` grows again; `stilled` has been
    // quiet for six hours; `regrown_quiet` grows again and has been quiet
    // since (changed, not a bare finalize); a new session appears.
    append_lines(
        &regrown,
        &claude_lines(regrown_id, "/home/dev/fsa6", 3, 1, ""),
    );
    age(&regrown, JUST_QUIET);
    age(&stilled, PAST_GROWTH_QUIET_PERIOD);
    append_lines(
        &regrown_quiet,
        &claude_lines(regrown_quiet_id, "/home/dev/fsa6", 3, 1, ""),
    );
    age(&regrown_quiet, PAST_GROWTH_QUIET_PERIOD);
    let fresh = host.claude("e5e5e5e5-5555-4555-8555-555555555555", "/home/dev/fsa6", 2);

    let dry = host.upload(&mut log, &["--all", "--dry-run"]).await;
    log.note(&format!("dry run: {dry:#}"));
    for (path, detail) in [
        (&idle, None),
        (&regrown, Some("changed")),
        (&stilled, Some("finalize")),
        (&regrown_quiet, Some("changed")),
    ] {
        let result = result_for(&dry, path);
        assert_eq!(result["action"], "growing", "{result:#}");
        assert_eq!(result["finalize_deferred"], true, "{result:#}");
        assert_eq!(
            result.get("detail").and_then(Value::as_str),
            detail,
            "{result:#}"
        );
    }
    let fresh_result = result_for(&dry, &fresh);
    assert_eq!(fresh_result["action"], "would-upload", "{fresh_result:#}");
    assert_eq!(fresh_result["detail"], "new", "{fresh_result:#}");
    let finalized_result = result_for(&dry, &finalized);
    assert_eq!(
        finalized_result["action"], "unchanged",
        "{finalized_result:#}"
    );
    assert!(
        finalized_result
            .get("finalize_deferred")
            .is_none_or(|deferred| deferred == false),
        "{finalized_result:#}"
    );
    assert_eq!(count(&dry, "actions", "growing"), 4, "{dry:#}");
    assert_eq!(count(&dry, "actions", "would-upload"), 1, "{dry:#}");
    assert_eq!(count(&dry, "actions", "unchanged"), 1, "{dry:#}");
    assert_eq!(dry["finalize_deferred"], 4, "{dry:#}");
    assert_eq!(dry["frames_uploaded"], 0, "{dry:#}");
}

/// One `~` for the import's discovery, its `[import] exclude` and the audit:
/// the native agent store home (Fleet-Session-Archive.md §3 "Bulk import"),
/// which is `USERPROFILE` on Windows, where the user's agents write, and
/// `$HOME` on unix. On Windows the run's `HOME` names another directory, as
/// MSYS2, Cygwin or a customised Git Bash set it, and that directory holds a
/// store of its own: neither the import nor the audit reads it, and the
/// exclude `~/.claude/projects/-home-dev-private` still leaves out the session
/// under the profile. An exclude expanded against any other home (`HOME`, or
/// the profile's known folder, which is the developer's real profile) leaves
/// out nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_tilde_exclude_and_the_audit_follow_the_home_the_stores_are_under() {
    let mut log = FailureLog::new(SUITE, "tilde_exclude_store_home");
    let host = Host::new();
    // `--dry-run` contacts no server.
    host.configure(
        "http://127.0.0.1:9",
        None,
        "exclude = [\"~/.claude/projects/-home-dev-private\"]
",
    );
    let kept = host.claude("ffffffff-1111-4111-8111-111111111111", "/home/dev/fsa6", 1);
    let private_id = "ffffffff-2222-4222-8222-222222222222";
    let private = host
        .home
        .join(".claude/projects/-home-dev-private")
        .join(format!("{private_id}.jsonl"));
    write_lines(
        &private,
        &claude_lines(private_id, "/home/dev/private", 0, 1, ""),
    );
    quiet(&private);

    let posix_home = host.root.join("posix-home");
    let decoy_id = "ffffffff-3333-4333-8333-333333333333";
    let decoy = posix_home
        .join(".claude/projects/-home-dev-private")
        .join(format!("{decoy_id}.jsonl"));
    write_lines(&decoy, &claude_lines(decoy_id, "/home/dev/fsa6", 0, 1, ""));
    quiet(&decoy);
    let with_posix_home = |mut command: Command| {
        if cfg!(windows) {
            command.env("HOME", &posix_home);
        }
        command
    };

    let command = with_posix_home(host.command(&[
        "session",
        "import",
        "--upload",
        "--server",
        "test",
        "--json",
        "--all",
        "--dry-run",
        "--agents",
        "claude-code",
    ]));
    let output = host.run(&mut log, command, "ah session import --dry-run").await;
    assert!(
        output.status.success(),
        "the dry run failed; log {}",
        log.path().display()
    );
    let dry: Value = serde_json::from_slice(&output.stdout).expect("the report is JSON");
    assert_eq!(
        count(&dry, "left_out", "excluded-by-config"),
        1,
        "the `~` exclude leaves out the session under the store home: {dry:#}"
    );
    assert_eq!(result_for(&dry, &kept)["action"], "would-upload", "{dry:#}");
    assert_eq!(
        count(&dry, "actions", "would-upload"),
        1,
        "only the session under the store home, not the one under HOME: {dry:#}"
    );

    let command = with_posix_home(host.command(&[
        "session-file",
        "audit",
        "--agents",
        "claude-code",
        "--jobs",
        "1",
        "--json",
    ]));
    let output = host.run(&mut log, command, "ah session-file audit").await;
    assert!(
        output.status.success(),
        "the audit failed; log {}",
        log.path().display()
    );
    let audit: Value = serde_json::from_slice(&output.stdout).expect("the audit is JSON");
    assert_eq!(
        audit["totals"]["sessions"].as_u64(),
        Some(2),
        "the audit reads the import's two sessions, not the one under HOME: {audit:#}"
    );
}

/// FSA8: a session with nothing to import is excluded as `empty`, never
/// reported `unconvertible` (Native-Session-Migration.md R2;
/// Fleet-Session-Archive.md §3 "Exclusions"). The fixtures are the structural
/// signatures of the FSA8 dry run's classes: a Codex rollout of its header
/// and the injected instructions and environment context of a session that
/// never got a prompt, and a Claude Code transcript of state records. A real
/// run registers neither, and a dry run after it reports nothing left.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_with_nothing_to_import_is_excluded_as_empty() {
    let mut log = FailureLog::new(SUITE, "empty_sessions");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let conversation = host.claude("eeeeeeee-5555-4555-8555-555555555555", "/home/dev/fsa6", 1);

    let codex_id = "eeeeeeee-6666-4666-8666-666666666666";
    let codex = host.home.join(format!(
        ".codex/sessions/2026/10/02/rollout-2026-10-02T08-00-00-{codex_id}.jsonl"
    ));
    let injected = |second: usize, text: &str| {
        json!({"timestamp": timestamp(second), "type": "response_item",
               "payload": {"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": text}]}})
        .to_string()
    };
    write_lines(
        &codex,
        &[
            json!({"timestamp": timestamp(0), "type": "session_meta", "payload": {
                "id": codex_id, "timestamp": timestamp(0), "cwd": "/home/dev/fsa6-codex",
                "originator": "codex_cli_rs", "cli_version": "0.0.0", "source": "unknown"}})
            .to_string(),
            injected(
                1,
                "# AGENTS.md instructions for /home/dev/fsa6-codex\n\n<INSTRUCTIONS>\nBe brief.\n</INSTRUCTIONS>",
            ),
            injected(
                2,
                "<environment_context>\n  <cwd>/home/dev/fsa6-codex</cwd>\n</environment_context>",
            ),
        ],
    );
    quiet(&codex);

    let claude_id = "eeeeeeee-7777-4777-8777-777777777777";
    let claude = host.claude_dir().join(format!("{claude_id}.jsonl"));
    write_lines(
        &claude,
        &[
            json!({"type": "mode", "mode": "default", "sessionId": claude_id}).to_string(),
            json!({"type": "permission-mode", "permissionMode": "default",
                   "sessionId": claude_id})
            .to_string(),
            // Claude Code 2.1.300+ (m4, FSA8): the account a session belongs
            // to, metadata like the records around it.
            json!({"type": "session-owner", "accountUuid": "acct-1",
                   "organizationUuid": "org-1", "sessionId": claude_id})
            .to_string(),
            claude_record(
                claude_id,
                "/home/dev/fsa6",
                json!({"type": "system", "subtype": "informational",
                                 "content": "note", "uuid": "s1",
                                 "timestamp": timestamp(0)}),
            ),
            json!({"type": "cost-state", "sessionId": claude_id, "totalCostUSD": 0}).to_string(),
        ],
    );
    quiet(&claude);

    let dry = host.upload(&mut log, &["--all", "--dry-run"]).await;
    for empty in [&codex, &claude] {
        let result = result_for(&dry, empty);
        assert_eq!(result["action"], "excluded", "{dry:#}");
        assert_eq!(result["detail"], "empty", "{dry:#}");
    }
    assert_eq!(count(&dry, "excluded", "empty"), 2, "{dry:#}");
    assert_eq!(count(&dry, "actions", "unconvertible"), 0, "{dry:#}");
    assert_eq!(result_for(&dry, &conversation)["action"], "would-upload");

    let run = host.upload(&mut log, &[]).await;
    assert_eq!(
        count(&run, "actions", "created"),
        1,
        "only the conversation: {run:#}"
    );
    assert_eq!(count(&run, "excluded", "empty"), 2, "{run:#}");
    assert_eq!(count(&run, "actions", "unconvertible"), 0, "{run:#}");
    let (status, sessions) = server.get("/api/v1/sessions").await;
    assert_eq!(status, StatusCode::OK);
    let sessions = serde_json::to_string(&sessions).expect("json");
    assert!(
        !sessions.contains(codex_id) && !sessions.contains(claude_id),
        "an empty session is never registered: {sessions}"
    );

    let after = host.upload(&mut log, &["--all", "--dry-run"]).await;
    assert_eq!(count(&after, "actions", "would-upload"), 0, "{after:#}");
    assert_eq!(count(&after, "actions", "unconvertible"), 0, "{after:#}");

    // No state is kept for an empty session: once the Codex session gets a
    // prompt, the next default run imports it. Its mtime is past the quiet
    // period and inside the window that run looks at (since the last run's
    // start, less the quiet period and a minute).
    append_lines(
        &codex,
        &[json!({"timestamp": timestamp(3), "type": "response_item",
                 "payload": {"type": "message", "role": "user",
                             "content": [{"type": "input_text", "text": "Synthetic question."}]}})
        .to_string()],
    );
    std::fs::OpenOptions::new()
        .write(true)
        .open(&codex)
        .expect("open")
        .set_modified(SystemTime::now() - Duration::from_secs(90))
        .expect("set mtime");
    let next = host.upload(&mut log, &[]).await;
    assert_eq!(result_for(&next, &codex)["action"], "created", "{next:#}");
}

/// FSA8 (m4's dry run, 2026-12-05): test pollution is excluded whether or not
/// it converts (Fleet-Session-Archive.md §3 "Exclusions"). An early
/// scenario-mock rollout keeps its `session_meta` under `payload.meta`
/// (originator `mock-agent`, cwd in a test dataset) and writes flat
/// `reasoning` and `agent_message` records, a layout no Codex release wrote,
/// so it converts to no conversation event. Before the fix the import read
/// its pollution facts only from a successful conversion and reported such a
/// rollout `unconvertible` on every run (three on m4).
#[tokio::test(flavor = "multi_thread")]
async fn a_mock_agent_rollout_that_does_not_convert_is_excluded_as_test_pollution() {
    let mut log = FailureLog::new(SUITE, "unconvertible_pollution");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let conversation = host.claude("eeeeeeee-8888-4888-8888-888888888888", "/home/dev/fsa6", 1);

    let mock_id = "eeeeeeee-9999-4999-8999-999999999999";
    let mock = host.home.join(format!(
        ".codex/sessions/2025/10/27/rollout-2025-10-27T23-04-57-{mock_id}.jsonl"
    ));
    write_lines(
        &mock,
        &[
            json!({"timestamp": timestamp(0), "type": "session_meta", "payload": {"meta": {
                "id": mock_id, "timestamp": timestamp(0), "originator": "mock-agent",
                "cli_version": "0.1.0", "cwd": "/home/dev/fsa6-mock"}}})
            .to_string(),
            json!({"timestamp": timestamp(1), "type": "turn_context", "payload": {
                "cwd": "/home/dev/fsa6-mock", "approval_policy": "never",
                "sandbox_policy": "danger-full-access", "model": "mock", "effort": "low",
                "summary": "auto"}})
            .to_string(),
            json!({"timestamp": timestamp(2), "type": "reasoning", "payload": {
                "summary": [{"type": "summary_text", "text": "thinking"}]}})
            .to_string(),
            json!({"timestamp": timestamp(3), "type": "agent_message", "payload": {
                "id": "m1", "message": "done"}})
            .to_string(),
        ],
    );
    quiet(&mock);

    let dry = host.upload(&mut log, &["--all", "--dry-run"]).await;
    let result = result_for(&dry, &mock);
    assert_eq!(result["action"], "excluded", "{dry:#}");
    assert_eq!(
        result["detail"], "test-pollution:mock-agent-originator",
        "{dry:#}"
    );
    assert_eq!(count(&dry, "actions", "unconvertible"), 0, "{dry:#}");
    assert_eq!(result_for(&dry, &conversation)["action"], "would-upload");

    let run = host.upload(&mut log, &[]).await;
    assert_eq!(
        count(&run, "actions", "created"),
        1,
        "only the conversation: {run:#}"
    );
    assert_eq!(
        count(&run, "excluded", "test-pollution:mock-agent-originator"),
        1,
        "{run:#}"
    );
    let (status, sessions) = server.get("/api/v1/sessions").await;
    assert_eq!(status, StatusCode::OK);
    let sessions = serde_json::to_string(&sessions).expect("json");
    assert!(
        !sessions.contains(mock_id),
        "test pollution is never registered: {sessions}"
    );
    let after = host.upload(&mut log, &["--all", "--dry-run"]).await;
    assert_eq!(count(&after, "actions", "unconvertible"), 0, "{after:#}");
    assert_eq!(count(&after, "actions", "would-upload"), 0, "{after:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_output_over_the_default_body_limit_imports_and_is_searchable() {
    let mut log = FailureLog::new(SUITE, "large_frame");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let id = "abababab-7777-4777-8777-777777777777";
    let cwd = "/home/dev/fsa6";
    let head = "FSA6LARGEOUTPUTHEAD";
    let tail_url = "https://example.invalid/fsa6/large-output-tail";
    // About 3.4 MiB of synthetic tool output: one native record, one frame.
    let output = format!(
        "{head}\n{}{tail_url}\n",
        "synthetic filler line of a large tool output\n".repeat(80_000)
    );
    let mut lines = claude_lines(id, cwd, 0, 1, "");
    lines.push(claude_record(
        id,
        cwd,
        json!({"type": "assistant", "uuid": "a-tool", "parentUuid": "a0",
               "timestamp": timestamp(10),
               "message": {"role": "assistant", "model": "claude-synthetic-6",
                           "content": [{"type": "tool_use", "id": "toolu_fsa6_large",
                                        "name": "Bash", "input": {"command": "cat big.log"}}]}}),
    ));
    lines.push(claude_record(
        id,
        cwd,
        json!({"type": "user", "uuid": "u-tool", "parentUuid": "a-tool",
               "timestamp": timestamp(11),
               "message": {"role": "user",
                           "content": [{"type": "tool_result", "tool_use_id": "toolu_fsa6_large",
                                        "content": output}]}}),
    ));
    let path = host.claude_dir().join(format!("{id}.jsonl"));
    write_lines(&path, &lines);
    quiet(&path);
    let converted = convert(&path, SessionFileAgent::ClaudeCode).await;
    let largest = converted.frames.iter().map(|frame| frame.payload.len()).max().expect("frames");
    assert!(
        largest > 3 << 20,
        "one frame is over 3 MiB, past the 2 MiB default body limit: {largest}"
    );
    assert!(
        converted.warnings.is_empty(),
        "nothing was cut: {:?}",
        converted.warnings
    );

    let report = host.upload(&mut log, &[]).await;
    log.note(&format!("report: {report:#}"));
    let result = result_for(&report, &path);
    assert_eq!(result["action"], "created", "{report:#}");
    assert_eq!(
        result["frames_uploaded"].as_u64(),
        Some(converted.frames.len() as u64)
    );
    let session_id = result["session_id"].as_str().expect("id");
    let events = server.events(session_id);
    assert_eq!(
        as_values(&events),
        expected_events(&converted),
        "the recording is the conversion, the large tool output included"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            SessionEvent::ToolResult(result) if result.tool_output == output.as_bytes()
        )),
        "the tool output round-trips byte for byte"
    );

    // The session index read the whole frame: its first word, and the URL at
    // its very end (the index keeps every URL, past its per-turn text bound).
    assert!(
        server.search(head).await.iter().any(|hit| hit == session_id),
        "a search for the output's first word finds the session"
    );
    assert!(
        server.search(tail_url).await.iter().any(|hit| hit == session_id),
        "a search for the output's last URL finds the session"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_upload_rate_limit_is_honoured() {
    let mut log = FailureLog::new(SUITE, "rate_limit");
    let server = TestServer::start().await;
    let host = Host::new();
    const RATE: u64 = 50_000;
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    // Overrides the unthrottled default `configure` writes.
    let config = std::fs::read_to_string(host.ah_home.join("config.toml")).expect("config");
    std::fs::write(
        host.ah_home.join("config.toml"),
        config.replace(
            "max-upload-bytes-per-second = 0",
            &format!("max-upload-bytes-per-second = {RATE}"),
        ),
    )
    .expect("config");
    let padding = "x".repeat(2000);
    let path = host.claude_dir().join("eeeeeeee-5555-4555-8555-555555555555.jsonl");
    write_lines(
        &path,
        &claude_lines(
            "eeeeeeee-5555-4555-8555-555555555555",
            "/home/dev/fsa6",
            0,
            100,
            &padding,
        ),
    );
    quiet(&path);

    let started = Instant::now();
    let report = host.upload(&mut log, &[]).await;
    let elapsed = started.elapsed();
    let bytes = report["bytes_uploaded"].as_u64().expect("bytes");
    assert!(bytes > 4 * RATE, "a meaningful amount was sent: {bytes}");
    // The limiter lets one second's worth through at once; the rest cannot
    // go faster than the rate. A slower machine only adds time.
    let floor = Duration::from_secs_f64((bytes - RATE) as f64 / RATE as f64);
    assert!(
        elapsed >= floor,
        "{bytes} bytes at {RATE} B/s took {elapsed:?}, less than {floor:?}"
    );
}

/// Sends, once, a registration of the same key that grows it (`append`),
/// which raises the recording generation under the upload in flight.
struct Superseding {
    base_url: String,
    request: Value,
    fired: AtomicBool,
}

#[async_trait::async_trait]
impl UploadHooks for Superseding {
    async fn registered(&self, response: &SessionImportResponse) -> anyhow::Result<()> {
        if self.fired.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let mut request = self.request.clone();
        request["native_len"] = json!(response.native_len + 10);
        request["native_sha256"] = json!("1".repeat(64));
        request["native_prefix"] =
            json!({"len": response.native_len, "sha256": response.native_sha256});
        let answer: Value = Client::new()
            .post(format!("{}/api/v1/sessions/import", self.base_url))
            .header("Authorization", format!("ApiKey {OWNER_KEY}"))
            .json(&request)
            .send()
            .await?
            .json()
            .await?;
        anyhow::ensure!(
            answer["action"] == "append",
            "competing registration: {answer}"
        );
        anyhow::ensure!(
            answer["recording_generation"].as_u64() > Some(response.recording_generation),
            "the generation rose: {answer}"
        );
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_superseded_by_a_later_registration_registers_again() {
    let server = TestServer::start().await;
    let host = Host::new();
    let path = host.claude("ffffffff-6666-4666-8666-666666666666", "/home/dev/fsa6", 2);
    let converted = convert(&path, SessionFileAgent::ClaudeCode).await;
    let client = server.rest_client();
    let device_id = ah_device_id::DeviceId::random().as_str().to_string();
    let request = json!({
        "agent": "claude-code",
        "native_session_id": converted.provenance.native_session_id,
        "device_id": device_id,
        "converter_version": converted.provenance.converter_version,
        "native_len": converted.covered.len(),
        "native_sha256": converted.covered.sha256_hex(),
    });
    let hooks = Superseding {
        base_url: server.base_url.clone(),
        request,
        fired: AtomicBool::new(false),
    };
    let mut options = UploadOptions::new(&hooks);
    options.device_id = Some(device_id.clone());
    let outcome = upload_converted_session(&client, &converted, &options)
        .await
        .expect("the upload completes");
    assert_eq!(outcome.stale_generation_retries, 1, "{outcome:#?}");
    // The competing registration stored values this conversion does not
    // match, so the server re-imported it from this conversion.
    assert_eq!(outcome.action, SessionImportAction::Reimport);
    assert_eq!(outcome.frames_uploaded, converted.frames.len() as u64);
    assert_eq!(
        as_values(&server.events(&outcome.session_id)),
        expected_events(&converted)
    );

    // Uploading the same conversion again changes nothing.
    let mut options = UploadOptions::new(&NoHooks);
    options.device_id = Some(device_id);
    let again = upload_converted_session(&client, &converted, &options)
        .await
        .expect("re-upload");
    assert_eq!(again.action, SessionImportAction::Unchanged);
    assert_eq!(again.frames_uploaded, 0);
}

/// The first record of a Claude Code transcript in `workspace`.
fn resumable_transcript(dir: &Path, id: &str, workspace: &Path) -> PathBuf {
    let path = dir.join(format!("{id}.jsonl"));
    write_lines(
        &path,
        &claude_lines(id, workspace.to_str().expect("utf-8"), 0, 2, ""),
    );
    path
}

/// Run the recorder's native-session watcher over `transcript`, named as the
/// resumed session (`--follow-native-session`, in place or installed), with
/// the ledger at `ledger`; wait until an appended turn is forwarded, then stop.
async fn record_resume(
    claude_config: &Path,
    workspace: &Path,
    transcript: &Path,
    ledger: RecordedNativeSessionsLedger,
    in_place: bool,
    id: &str,
) {
    let env = vec![(
        "CLAUDE_CONFIG_DIR".to_string(),
        claude_config.to_string_lossy().into_owned(),
    )];
    let plan = ah_agents::prepare_recorder_session_watcher_resuming(
        &AgentType::ClaudeCode,
        &env,
        workspace,
        Some(transcript),
    )
    .expect("prepare the watch")
    .listing_sessions_in(ledger, in_place);
    let stop = Arc::new(AtomicBool::new(false));
    let mut events =
        ah_agents::spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, Arc::clone(&stop))
            .expect("a Claude Code watcher");
    append_lines(
        transcript,
        &claude_lines(id, workspace.to_str().expect("utf-8"), 2, 1, " (resumed)"),
    );
    let forwarded = tokio::time::timeout(Duration::from_secs(60), events.recv())
        .await
        .expect("the resumed turn is forwarded in time");
    assert!(
        forwarded.is_some(),
        "the watcher forwarded the resumed turn"
    );
    stop.store(true, Ordering::SeqCst);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_recorder_lists_installed_resumes_but_not_in_place_ones_and_the_import_follows() {
    let mut log = FailureLog::new(SUITE, "recorder_ledger");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    // Two workspaces: a recorder holds its workspace's lease on the store
    // while its watcher runs.
    let in_place_work = host.root.join("work-in-place");
    let installed_work = host.root.join("work-installed");
    std::fs::create_dir_all(&in_place_work).expect("workspace");
    std::fs::create_dir_all(&installed_work).expect("workspace");
    let claude_config = host.home.join(".claude");
    let project = claude_config.join("projects").join("-fsa6-work");
    let in_place_id = "12121212-1212-4121-8121-121212121212";
    let installed_id = "34343434-3434-4343-8343-343434343434";
    let in_place = resumable_transcript(&project, in_place_id, &in_place_work);
    let installed = resumable_transcript(&project, installed_id, &installed_work);

    record_resume(
        &claude_config,
        &in_place_work,
        &in_place,
        host.ledger(),
        true,
        in_place_id,
    )
    .await;
    record_resume(
        &claude_config,
        &installed_work,
        &installed,
        host.ledger(),
        false,
        installed_id,
    )
    .await;
    let ledger = std::fs::read_to_string(host.ah_home.join(LEDGER_FILE_NAME)).expect("ledger");
    log.note(&format!("ledger: {ledger}"));
    assert!(
        ledger.contains(installed_id),
        "the installed transcript is listed"
    );
    assert!(
        !ledger.contains(in_place_id),
        "the in-place resume is not listed"
    );

    quiet(&in_place);
    quiet(&installed);
    let report = host.upload(&mut log, &[]).await;
    assert_eq!(
        result_for(&report, &in_place)["action"],
        "created",
        "{report:#}"
    );
    let excluded = result_for(&report, &installed);
    assert_eq!(excluded["action"], "excluded", "{report:#}");
    assert_eq!(excluded["detail"], "recorded-by-agent-harbor");
}

/// A Claude Code sub-agent transcript (`<parent>/subagents/agent-<id>.jsonl`)
/// of the session `parent` in the host's project directory, written and made
/// quiet: `turns` sidechain question-and-answer pairs, carrying the parent's
/// `sessionId` as Claude Code writes them.
fn sub_agent_transcript(host: &Host, parent: &str, agent_id: &str, turns: usize) -> PathBuf {
    let path = host
        .claude_dir()
        .join(parent)
        .join("subagents")
        .join(format!("agent-{agent_id}.jsonl"));
    let lines: Vec<String> = claude_lines(parent, "/home/dev/fsa6", 0, turns, "")
        .into_iter()
        .map(|line| {
            let mut record: Value = serde_json::from_str(&line).expect("record");
            record["isSidechain"] = json!(true);
            record["agentId"] = json!(agent_id);
            record.to_string()
        })
        .collect();
    write_lines(&path, &lines);
    quiet(&path);
    path
}

/// The sub-agents of a session Agent Harbor recorded
/// (`specs/Fleet-Session-Archive.md` §3, "Sub-agents and forks" and
/// "Exclusions"): the recorder's ledger maps the parent's native id to the
/// Agent Harbor session that recorded it, a direct session the host's daemon
/// registered on the server. The import leaves the parent's transcript out
/// and uploads its sub-agent's transcript linked to that session
/// (`parentSessionIds`), not as an orphan.
#[tokio::test(flavor = "multi_thread")]
async fn a_sub_agent_of_a_recorded_session_is_linked_to_the_recording() {
    let mut log = FailureLog::new(SUITE, "recorded_parent_sub_agent");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");

    // The recorded session, as the daemon registers it.
    let recorded = "7a7a7a7a-7a7a-47a7-87a7-7a7a7a7a7a7a";
    let (status, registered) = server
        .put(
            &format!("/api/v1/sessions/{recorded}/direct"),
            &[("x-ah-device-id", "fsa6-recording-host")],
            &json!({"agent": "claude-code", "status": "completed"}),
        )
        .await;
    log.note(&format!("direct registration: {status} {registered}"));
    assert_eq!(status, StatusCode::CREATED, "{registered}");

    let parent_id = "78787878-7878-4787-8787-787878787878";
    let parent = host.claude(parent_id, "/home/dev/fsa6", 2);
    RecordedNativeSessionsLedger::new(host.ah_home.join(LEDGER_FILE_NAME), recorded)
        .record(&AgentType::ClaudeCode, parent_id, &parent)
        .expect("ledger line");
    let sub_agent = sub_agent_transcript(&host, parent_id, "a7a7a7a7", 1);

    let report = host.upload(&mut log, &[]).await;
    let excluded = result_for(&report, &parent);
    assert_eq!(excluded["action"], "excluded", "{report:#}");
    assert_eq!(excluded["detail"], "recorded-by-agent-harbor");
    let imported = result_for(&report, &sub_agent);
    assert_eq!(imported["action"], "created", "{report:#}");
    let child = imported["session_id"].as_str().expect("session id").to_string();

    let (status, session) = server.get(&format!("/api/v1/sessions/{child}")).await;
    log.note(&format!("sub-agent session: {status} {session}"));
    assert_eq!(status, StatusCode::OK, "{session}");
    assert_eq!(
        session["parentSessionIds"],
        json!([recorded]),
        "the sub-agent of a recorded session is linked to the recording: {session:#}"
    );

    // `ah session list` folds it under the recorded session.
    let output = host
        .run(
            &mut log,
            host.command(&["session", "list", "--server", "test"]),
            "ah session list --server test",
        )
        .await;
    assert!(
        output.status.success(),
        "ah session list failed; log {}",
        log.path().display()
    );
    let listed = String::from_utf8_lossy(&output.stdout).into_owned();
    let lines: Vec<&str> = listed.lines().collect();
    let row_of = |id: &str| {
        lines
            .iter()
            .position(|line| {
                line.trim_start()
                    .split('\t')
                    .next()
                    .is_some_and(|short| !short.is_empty() && id.starts_with(short))
            })
            .unwrap_or_else(|| panic!("{id} is not listed: {listed}"))
    };
    let (parent_row, child_row) = (row_of(recorded), row_of(&child));
    assert_eq!(
        child_row,
        parent_row + 1,
        "the sub-agent follows its parent: {listed}"
    );
    assert!(
        lines[child_row].starts_with("  ") && !lines[parent_row].starts_with(' '),
        "the sub-agent is indented under its parent: {listed}"
    );
}

/// The `session_import` token end to end: a real hub, a real enrolled
/// executor, and the import authenticated with the token the enrollment
/// daemon obtained over the fleet connection.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_import_uploads_with_the_enrollments_session_import_token() {
    use oss_hub_harness::{ExecutorHost, Hub, TestLog, server_db, wait_for_connection};

    let mut log = TestLog::create(SUITE, "import_token").expect("log");
    let mut failure_log = FailureLog::new(SUITE, "import_token_client");
    // Under /tmp: the control socket's path must fit `SUN_LEN`.
    let host = Host::under(Path::new("/tmp"));
    let hub = Hub::new(host.root.join("hub-home"), "fsa6").expect("hub");
    let _hub_process = hub.start(&[], &mut log, "hub start").await.expect("hub start");

    let mut executor = ExecutorHost::under(&host.root, "executor").expect("executor");
    // The control socket where every `ah` of this host looks for it
    // (`$XDG_RUNTIME_DIR/agent-harbor/enrollment-daemon.ctl.sock`).
    executor.control_sock = host.root.join("run/agent-harbor/enrollment-daemon.ctl.sock");
    std::fs::create_dir_all(executor.control_sock.parent().expect("dir")).expect("run dir");
    let (token, executor_id) = hub.mint_token("fsa6-executor").await.expect("mint");
    let token_file = host.root.join("executor.token");
    std::fs::write(&token_file, format!("{token}\n")).expect("token file");
    executor.enroll_install(&hub, &token_file, &log).expect("enroll");
    let _daemon = executor.spawn_daemon(&mut log, "executor", &[]).expect("daemon");
    wait_for_connection(&hub.db_path, &executor_id, None, 0, &mut log)
        .await
        .expect("connected");

    // No API key for the hub: the import asks the enrollment daemon.
    host.configure(&hub.rest_base(), None, "");
    let session = host.claude("56565656-5656-4565-8565-565656565656", "/home/dev/fsa6", 2);
    let report = host.upload(&mut failure_log, &[]).await;
    let result = result_for(&report, &session);
    assert_eq!(result["action"], "created", "{report:#}; {}", log.context());
    let session_id = result["session_id"].as_str().expect("id").to_string();

    let pool = server_db(&hub.db_path).await.expect("hub db");
    let (origin_node,): (String,) =
        sqlx::query_as("SELECT origin_node FROM imported_sessions WHERE session_id = ?")
            .bind(&session_id)
            .fetch_one(&pool)
            .await
            .expect("imported session row");
    pool.close().await;
    assert_eq!(
        origin_node, executor_id,
        "keyed under the executor whose token uploaded it"
    );
}

/// The `403` fallback (`specs/Fleet-Session-Archive.md` §3
/// "Authentication"): a multi-tenant server refuses the user's configured
/// credential (the session `ah login` stored) for an import, and the run
/// switches, once, to the `session_import` token of the enrollment of this
/// host that connects to the same server. Without such an enrollment the
/// refusal stands and the token is never asked for.
///
/// The enrollment daemon is a stand-in on the real control socket, speaking
/// the real control protocol: the open-source hub cannot run multi-tenant,
/// so no real daemon can obtain a token a multi-tenant server accepts. The
/// stand-in answers with a token minted by the server's own signer
/// (`RecordingUploadTokens` over its session secret), the token
/// `IssueSessionImportToken` hands a real daemon; the daemon's own path is
/// proven end to end by
/// `the_import_uploads_with_the_enrollments_session_import_token`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_configured_credential_falls_back_to_the_enrollments_token() {
    use ah_cli::enroll::control_protocol::{
        ControlRequest, ControlResponse, EnrollmentStatus, EnrollmentStatusState,
        ImportTokenSecret, bind_control_socket,
    };
    use ah_cli::login::session::{SessionEntry, SessionKind, SessionStore};
    use ah_enroll_config::EnrollmentSource;
    use ah_rest_server::recording_upload_auth::{
        RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadTokens, SessionImportGrant,
    };
    use jsonwebtoken::{EncodingKey, Header, encode};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const ORG: &str = "aaaaaaaa-0000-4000-8000-0000000000f6";
    const EXECUTOR: &str = "fsa6-fallback-executor";

    #[derive(serde::Serialize)]
    struct JwtClaims {
        sub: String,
        exp: usize,
        org_id: Option<String>,
        project_id: Option<String>,
        roles: Vec<String>,
    }

    let mut log = FailureLog::new(SUITE, "forbidden_fallback");
    let server = TestServer::start_in(DeploymentMode::MultiTenant).await;
    // Under /tmp: the control socket's path must fit `SUN_LEN`.
    let host = Host::under(Path::new("/tmp"));
    host.configure(&server.base_url, None, "");

    // The configured credential: a user's session for the server, as
    // `ah login` stores it. The server accepts it, and refuses it for an
    // import with `403`.
    let user_jwt = encode(
        &Header::default(),
        &JwtClaims {
            sub: "fsa6-user".to_string(),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            org_id: Some(ORG.to_string()),
            project_id: None,
            roles: vec!["owner".to_string()],
        },
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("user JWT");
    let mut store = SessionStore::default();
    store.upsert(SessionEntry {
        server: server.base_url.clone(),
        access_token: user_jwt,
        refresh_token: "fsa6-unused-refresh-token".to_string(),
        access_token_expires_at: Some(
            (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
        ),
        device_name: None,
        kind: Some(SessionKind::OssApiKey),
    });
    store
        .save(&SessionStore::path_in(&host.ah_home.join("credentials")))
        .expect("session store");

    // The enrollment daemon stand-in, at the socket every `ah` of this host
    // looks for (`$XDG_RUNTIME_DIR/agent-harbor/enrollment-daemon.ctl.sock`).
    let enrolled_server = Arc::new(Mutex::new("http://127.0.0.1:9".to_string()));
    let token_requests = Arc::new(AtomicUsize::new(0));
    let socket = host.root.join("run/agent-harbor/enrollment-daemon.ctl.sock");
    let mut listener = bind_control_socket(&socket).expect("control socket");
    let daemon = {
        let enrolled_server = Arc::clone(&enrolled_server);
        let token_requests = Arc::clone(&token_requests);
        let tokens = RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET);
        tokio::spawn(async move {
            while let Ok(mut stream) = listener.accept().await {
                // One length-prefixed JSON request and one response per
                // connection (`control_protocol`'s frame format).
                let mut len = [0u8; 4];
                if stream.read_exact(&mut len).await.is_err() {
                    continue;
                }
                let mut payload = vec![0u8; u32::from_be_bytes(len) as usize];
                if stream.read_exact(&mut payload).await.is_err() {
                    continue;
                }
                let remote_server = enrolled_server.lock().expect("lock").clone();
                let response = match serde_json::from_slice(&payload) {
                    Ok(ControlRequest::Status) => ControlResponse::Status {
                        enrollments: vec![EnrollmentStatus {
                            name: "fsa6-hosted".to_string(),
                            remote_server,
                            state: EnrollmentStatusState::Active,
                            spawned_secs: 1,
                            is_default: true,
                            last_error: None,
                            source: EnrollmentSource::default(),
                            remint_attempts: 0,
                            remints_succeeded: 0,
                            ..Default::default()
                        }],
                    },
                    Ok(ControlRequest::ImportToken { name }) => {
                        token_requests.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(name.as_deref(), Some("fsa6-hosted"));
                        let token = tokens
                            .mint_session_import(
                                SessionImportGrant {
                                    executor_id: EXECUTOR,
                                    org_id: ORG,
                                    owner_user_id: Some("fsa6-user"),
                                },
                                RECORDING_UPLOAD_TOKEN_TTL,
                            )
                            .expect("mint");
                        ControlResponse::ImportToken {
                            enrollment: "fsa6-hosted".to_string(),
                            remote_server,
                            token: ImportTokenSecret(token),
                            expires_in_secs: RECORDING_UPLOAD_TOKEN_TTL.as_secs(),
                        }
                    }
                    other => ControlResponse::Error {
                        message: format!("unexpected request {other:?}"),
                    },
                };
                let body = serde_json::to_vec(&response).expect("response");
                let len = u32::try_from(body.len()).expect("frame length");
                let _ = stream.write_all(&len.to_be_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.flush().await;
            }
        })
    };

    let first = host.claude("f6f6f6f6-0403-4403-8403-f6f6f6f6f6f6", "/home/dev/fsa6", 2);
    let second = host.claude("f6f6f6f6-0404-4404-8404-f6f6f6f6f6f6", "/home/dev/fsa6", 1);

    // No enrollment connects this host to the server: the refusal stands.
    let refused = host.upload_output(&mut log, &[], &[]).await;
    assert!(
        !refused.status.success(),
        "a refused import fails; log {}",
        log.path().display()
    );
    let report: Value = serde_json::from_slice(&refused.stdout).expect("the report is JSON");
    for path in [&first, &second] {
        let result = result_for(&report, path);
        assert_eq!(result["action"], "failed", "{report:#}");
        assert!(
            result["detail"].as_str().is_some_and(|detail| detail.contains("403")),
            "the server's refusal is reported: {report:#}"
        );
    }
    assert_eq!(
        token_requests.load(Ordering::SeqCst),
        0,
        "no enrollment of this server, no token"
    );

    // An enrollment of this host connects to the server: the run switches to
    // its token, once, and every session uploads.
    *enrolled_server.lock().expect("lock") = format!("{}/", server.base_url);
    let report = host.upload(&mut log, &[]).await;
    log.note(&format!("report: {report:#}"));
    for path in [&first, &second] {
        let result = result_for(&report, path);
        assert_eq!(result["action"], "created", "{report:#}");
        let converted = convert(path, SessionFileAgent::ClaudeCode).await;
        assert_eq!(
            as_values(&server.events(result["session_id"].as_str().expect("id"))),
            expected_events(&converted),
            "uploaded with the enrollment's token"
        );
    }
    assert_eq!(
        token_requests.load(Ordering::SeqCst),
        1,
        "one switch per run, shared by its sessions"
    );
    daemon.abort();
}

// =============================================================================
// Runs that convert only what changed (issue 2026-12-01: the hourly import
// reconverted every excluded session on every run)
// =============================================================================

/// Every session in scope, without `--all` (which judges excluded sessions
/// again): what an hourly run sees when no earlier run completed.
const SINCE_EPOCH: &[&str] = &["--since", "2000-01-01"];

/// The gate of the issue: a second run over the same sources converts
/// nothing, an uploaded session and an excluded one alike. The excluded
/// session's file is then made unreadable with its length and time kept: a
/// run that trusts the stored verdict reports it excluded again without
/// reading it, `--all` judges it again (and cannot read it), and once the
/// file changes it is converted and judged again.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_run_over_unchanged_sources_converts_nothing() {
    let mut log = FailureLog::new(SUITE, "second_run_converts_nothing");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let plain = host.claude("11111111-1111-4111-8111-111111111111", "/home/dev/fsa6", 2);
    let mock = host.codex("44444444-4444-4444-8444-444444444444", "mock-agent");

    let first = host.upload(&mut log, SINCE_EPOCH).await;
    log.note(&format!("first run: {first:#}"));
    assert_eq!(first["converted"], 2, "{first:#}");
    assert_eq!(result_for(&first, &plain)["action"], "created", "{first:#}");
    assert_eq!(
        result_for(&first, &mock)["detail"],
        "test-pollution:mock-agent-originator",
        "{first:#}"
    );

    let second = host.upload(&mut log, SINCE_EPOCH).await;
    log.note(&format!("second run: {second:#}"));
    assert_eq!(
        second["converted"], 0,
        "nothing changed, nothing converted: {second:#}"
    );
    assert_eq!(
        result_for(&second, &plain)["action"],
        "unchanged",
        "{second:#}"
    );
    let excluded = result_for(&second, &mock);
    assert_eq!(excluded["action"], "excluded", "{second:#}");
    assert_eq!(excluded["detail"], "test-pollution:mock-agent-originator");
    assert_eq!(
        excluded["native_session_id"],
        result_for(&first, &mock)["native_session_id"],
        "the stored verdict keeps the native id: {second:#}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let set_mode = |mode: u32| {
            std::fs::set_permissions(&mock, std::fs::Permissions::from_mode(mode)).expect("chmod");
        };
        set_mode(0o000);
        if std::fs::File::open(&mock).is_ok() {
            // Root reads it anyway; the remaining checks need a refused read.
            log.note("running as a user who can read a mode-000 file; skipped");
            set_mode(0o644);
            return;
        }
        let trusted = host.upload(&mut log, SINCE_EPOCH).await;
        assert_eq!(trusted["converted"], 0, "{trusted:#}");
        assert_eq!(
            result_for(&trusted, &mock)["action"],
            "excluded",
            "{trusted:#}"
        );

        let rejudged = host.upload(&mut log, &["--all"]).await;
        assert_eq!(
            result_for(&rejudged, &mock)["action"],
            "unconvertible",
            "--all converts the session again, and cannot read it: {rejudged:#}"
        );
        set_mode(0o644);
    }

    // A changed file is converted and judged again.
    append_lines(
        &mock,
        &[codex_lines("44444444-4444-4444-8444-444444444444", "mock-agent")[1].clone()],
    );
    quiet(&mock);
    let changed = host.upload(&mut log, SINCE_EPOCH).await;
    log.note(&format!("after the change: {changed:#}"));
    assert_eq!(
        changed["converted"], 1,
        "only the changed session: {changed:#}"
    );
    assert_eq!(
        result_for(&changed, &mock)["action"],
        "excluded",
        "{changed:#}"
    );
}

/// A run whose uploads fail (the server refuses the credential) still
/// completes: the next default run looks only at what changed since, plus the
/// failed sessions, which it uploads; the run after that has nothing in scope.
/// Before, a failed upload withheld the completion, so every later run was a
/// full one: the excluded mock session, which no run uploads, was converted
/// again by each of them. The same server throughout: the state is per server.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_with_failed_uploads_completes_and_the_next_retries_only_those() {
    let mut log = FailureLog::new(SUITE, "failed_uploads_are_retried");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url, Some("not-the-owner-key"), "");
    let first_session = host.claude("11111111-1111-4111-8111-111111111111", "/home/dev/fsa6", 2);
    let second_session = host.claude("22222222-2222-4222-8222-222222222222", "/home/dev/fsa6", 1);
    let mock = host.codex("44444444-4444-4444-8444-444444444444", "mock-agent");

    let output = host.upload_output(&mut log, &[], &[]).await;
    assert!(!output.status.success(), "the failed uploads fail the run");
    let failed: Value = serde_json::from_slice(&output.stdout).expect("the report is JSON");
    assert_eq!(count(&failed, "actions", "failed"), 2, "{failed:#}");
    assert_eq!(
        result_for(&failed, &mock)["action"],
        "excluded",
        "{failed:#}"
    );

    // The credential is right now: only the failed sessions are in scope,
    // though their files are older than the failed run.
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let retried = host.upload(&mut log, &[]).await;
    log.note(&format!("retry run: {retried:#}"));
    assert_eq!(count(&retried, "actions", "created"), 2, "{retried:#}");
    assert_eq!(result_for(&retried, &first_session)["action"], "created");
    assert_eq!(result_for(&retried, &second_session)["action"], "created");
    assert!(
        retried["sessions"].as_array().is_some_and(|sessions| sessions
            .iter()
            .all(|session| session["path"] != mock.to_string_lossy().as_ref())),
        "the excluded session, unchanged since the failed run, is out of scope: {retried:#}"
    );
    assert_eq!(
        count(&retried, "left_out", "unchanged-since-cutoff"),
        1,
        "{retried:#}"
    );

    let quiet_run = host.upload(&mut log, &[]).await;
    log.note(&format!("quiet run: {quiet_run:#}"));
    assert_eq!(quiet_run["converted"], 0, "{quiet_run:#}");
    assert_eq!(
        quiet_run["sessions"].as_array().map(Vec::len),
        Some(0),
        "nothing changed and nothing failed: {quiet_run:#}"
    );
}

/// `[import] conversion-time-limit-secs`: a conversion that does not return
/// (the import's fault injection stalls it) is abandoned at the limit and
/// reported `unconvertible`, the run goes on and completes, and logs what it
/// planned per source and its progress. The next run, without the stall,
/// tries the session once more and uploads it.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversion_over_the_time_limit_is_abandoned_and_retried_by_the_next_run() {
    let mut log = FailureLog::new(SUITE, "conversion_time_limit");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(
        &server.base_url,
        Some(OWNER_KEY),
        "conversion-time-limit-secs = 2\n",
    );
    let stalled = host.claude("33333333-3333-4333-8333-333333333333", "/home/dev/fsa6", 1);
    let plain = host.claude("11111111-1111-4111-8111-111111111111", "/home/dev/fsa6", 1);

    let started = std::time::Instant::now();
    let output = host
        .upload_output(
            &mut log,
            &[],
            &[
                ("AH_SESSION_IMPORT_FAULT", "stall-conversion:33333333-3333"),
                ("RUST_LOG", "info"),
            ],
        )
        .await;
    assert!(
        output.status.success(),
        "an abandoned conversion does not fail the run"
    );
    assert!(
        started.elapsed() < Duration::from_secs(120),
        "the stalled conversion did not hold the run: {:?}",
        started.elapsed()
    );
    let first: Value = serde_json::from_slice(&output.stdout).expect("the report is JSON");
    log.note(&format!("first run: {first:#}"));
    let abandoned = result_for(&first, &stalled);
    assert_eq!(abandoned["action"], "unconvertible", "{first:#}");
    assert_eq!(
        abandoned["detail"], "the conversion took longer than 2 s",
        "{first:#}"
    );
    assert_eq!(result_for(&first, &plain)["action"], "created", "{first:#}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("session import: planned 2 claude-code session file(s)"),
        "the run logs what it plans per source: {stderr}"
    );
    assert!(
        stderr.contains("session import done: 2/2 session(s) done"),
        "the run logs its progress: {stderr}"
    );

    let second = host.upload(&mut log, &[]).await;
    log.note(&format!("second run: {second:#}"));
    assert_eq!(
        result_for(&second, &stalled)["action"],
        "created",
        "the next run tries the abandoned session once more: {second:#}"
    );
    assert_eq!(
        second["converted"], 1,
        "and converts nothing else: {second:#}"
    );
}

/// Fleet-Session-Archive §3, "Request limits of the import routes": against a
/// server that admits two registrations per 2-second window, an upload of five
/// sessions waits out the `429` answers and uploads every one, none `failed`,
/// logging each wait.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_over_the_registration_limit_is_paced_not_failed() {
    let mut log = FailureLog::new(SUITE, "registration_limit_paced");
    let server = TestServer::start_with(
        DeploymentMode::SingleUser,
        SessionImportRateLimitConfig {
            held_per_window: 12,
            register_per_window: 2,
            window: Duration::from_secs(2),
            ..SessionImportRateLimitConfig::default()
        },
    )
    .await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let sessions: Vec<PathBuf> = (1..=5)
        .map(|n| {
            host.claude(
                &format!("5{n}5{n}5{n}5{n}-0000-4000-8000-00000000000{n}"),
                "/home/dev/fsa6",
                1,
            )
        })
        .collect();

    let started = std::time::Instant::now();
    let output = host.upload_output(&mut log, &[], &[("RUST_LOG", "info")]).await;
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "a paced upload succeeds; log {}",
        log.path().display()
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("the report is JSON");
    log.note(&format!("paced run ({elapsed:?}): {report:#}"));
    assert_eq!(count(&report, "actions", "created"), 5, "{report:#}");
    assert_eq!(count(&report, "actions", "failed"), 0, "{report:#}");
    for session in &sessions {
        let result = result_for(&report, session);
        assert_eq!(result["action"], "created", "{report:#}");
        let session_id = result["session_id"].as_str().expect("session id");
        assert!(
            !server.events(session_id).is_empty(),
            "{session_id} has its recording"
        );
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the server limits the registration; waiting"),
        "every wait is logged: {stderr}"
    );
    // Five registrations at two per two seconds take at least one window.
    assert!(
        elapsed >= Duration::from_secs(2),
        "the upload was paced: {elapsed:?}"
    );
}

/// A server that keeps answering `429` past the client's bound ends the
/// session `failed` after a bounded number of waits, not a hang, and the run
/// exits non-zero; the next run retries it. The test hook lowers the 20
/// retries to 2, so the test waits two 1-second windows rather than twenty.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_keeps_refusing_ends_the_session_failed_not_hung() {
    let mut log = FailureLog::new(SUITE, "registration_limit_exhausted");
    let server = TestServer::start_with(
        DeploymentMode::SingleUser,
        SessionImportRateLimitConfig {
            held_per_window: 12,
            register_per_window: 0,
            window: Duration::from_secs(1),
            ..SessionImportRateLimitConfig::default()
        },
    )
    .await;
    let host = Host::new();
    host.configure(&server.base_url, Some(OWNER_KEY), "");
    let session = host.claude("66666666-6666-4666-8666-666666666666", "/home/dev/fsa6", 1);

    let started = std::time::Instant::now();
    let output = host
        .upload_output(
            &mut log,
            &[],
            &[
                ("RUST_LOG", "info"),
                ("_AH_TEST_IMPORT_RATE_LIMIT_RETRIES", "2"),
            ],
        )
        .await;
    let elapsed = started.elapsed();
    assert!(!output.status.success(), "the failed upload fails the run");
    assert!(
        elapsed < Duration::from_secs(60),
        "the bound ended the request: {elapsed:?}"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("the report is JSON");
    log.note(&format!("refused run ({elapsed:?}): {report:#}"));
    let result = result_for(&report, &session);
    assert_eq!(result["action"], "failed", "{report:#}");
    assert!(
        result.to_string().contains("429"),
        "the failure names the 429: {report:#}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("the server limits the registration; waiting").count(),
        2,
        "two waits, each logged: {stderr}"
    );
    assert!(
        stderr.contains("giving up on this request"),
        "giving up is logged: {stderr}"
    );
}

/// Fleet-Session-Archive §3, "Request limits of the import routes" (the
/// 2026-12-04 decision): two hosts importing with the same owner key are
/// counted per device, by the `X-AH-Device-Id` header the upload sends with
/// its body's `device_id`. Against a server that admits three registrations
/// per device (on a manual clock that never moves, so no window ever frees),
/// two devices upload three sessions each, at once: both complete with no
/// `429`, which they could not if they shared one bucket. Afterwards each
/// device's bucket is full, so all six registrations were counted under the
/// device the header named, and a request without the header (the unknown
/// device, as large as the backstop) is still admitted.
#[tokio::test(flavor = "multi_thread")]
async fn two_devices_with_the_owner_key_are_counted_apart() {
    let clock = LimiterClock::manual();
    let server = TestServer::start_with(
        DeploymentMode::SingleUser,
        SessionImportRateLimitConfig {
            register_per_window: 3,
            register_backstop_per_window: 100,
            clock: clock.clone(),
            ..SessionImportRateLimitConfig::default()
        },
    )
    .await;
    let host = Host::new();
    let devices = [
        ah_device_id::DeviceId::random().as_str().to_string(),
        ah_device_id::DeviceId::random().as_str().to_string(),
    ];
    let mut uploads = Vec::new();
    for (index, device_id) in devices.iter().enumerate() {
        let mut converted = Vec::new();
        for n in 1..=3 {
            let path = host.claude(
                &format!("7{index}7{n}7{index}7{n}-0000-4000-8000-0000000000{index}{n}"),
                "/home/dev/fsa6",
                1,
            );
            converted.push(convert(&path, SessionFileAgent::ClaudeCode).await);
        }
        let client = server.rest_client();
        let device_id = device_id.clone();
        uploads.push(tokio::spawn(async move {
            let mut outcomes = Vec::new();
            for session in &converted {
                let mut options = UploadOptions::new(&NoHooks);
                options.device_id = Some(device_id.clone());
                outcomes.push(
                    upload_converted_session(&client, session, &options)
                        .await
                        .map(|outcome| outcome.action),
                );
            }
            outcomes
        }));
    }
    let outcomes = tokio::time::timeout(Duration::from_secs(60), async {
        let mut all = Vec::new();
        for upload in uploads {
            all.extend(upload.await.expect("join"));
        }
        all
    })
    .await
    .expect("both devices finish without waiting on each other's limit");
    assert_eq!(outcomes.len(), 6);
    for outcome in outcomes {
        assert_eq!(
            outcome.expect("every session uploads"),
            SessionImportAction::Created
        );
    }

    // Each device's bucket holds its three registrations, which accounts for
    // all six; the unknown device is not limited by the named devices'
    // buckets, only by the backstop (6 of 100 used).
    let register = |device: Option<&str>, native: &str, body_device: &str| {
        let mut request = server
            .client
            .post(format!("{}/api/v1/sessions/import", server.base_url))
            .header("Authorization", format!("ApiKey {OWNER_KEY}"));
        if let Some(device) = device {
            request = request.header("X-AH-Device-Id", device);
        }
        request.json(&json!({
            "agent": "claude-code",
            "native_session_id": native,
            "device_id": body_device,
            "converter_version": 1,
            "native_len": 1,
            "native_sha256": "0".repeat(63) + "1",
        }))
    };
    for (index, device_id) in devices.iter().enumerate() {
        let status = register(Some(device_id), &format!("probe-{index}"), device_id)
            .send()
            .await
            .expect("probe")
            .status();
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "device {index}'s bucket is full: the upload named it"
        );
    }
    let status = register(None, "probe-unknown", &devices[0])
        .send()
        .await
        .expect("probe")
        .status();
    assert_eq!(
        status,
        StatusCode::OK,
        "the unknown device is admitted beside the full device buckets"
    );
}
