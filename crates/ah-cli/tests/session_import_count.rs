// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hub-Synced-Session-Search HSS1: `ah session import --count`, this host's
//! sessions against what the server holds of each
//! (`specs/Fleet-Session-Archive.md` §3, "Which of a host's sessions the
//! server holds"; `specs/CLI/session.md` § ah session import).
//!
//! Every test runs the real `ah` binary in an isolated home of synthetic
//! Claude Code transcripts, against a real `ah-rest-server` the test starts on
//! a real SQLite database and recordings directory (single-user,
//! authenticated with the `[servers.<name>]` API key the host's configuration
//! names). The server's state is made by the real import
//! (`ah session import --upload`), not written by the test:
//!
//! * every category at once: a session held as it is now, one appended to
//!   since its upload (held but older), one whose upload a killed run left
//!   unfinished, one never uploaded, and one the server refused (missing,
//!   with the import's retry marker); counts per agent and in total, the
//!   bounded missing sample, the JSON shape, the table, and the same answer in
//!   one request or in batches of two; the counts leave the import state and
//!   the native store as they were;
//! * a session that grew after its upload and whose finalize the import
//!   deferred (its file changed within six hours) counts as growing, not as
//!   held or unfinished; a killed first upload still counts as unfinished;
//! * a host with no sessions (one empty lookup, all zero);
//! * a host whose sessions are all held, and one whose sessions none are;
//! * a server that cannot be reached: a non-zero exit, a message that says
//!   so, and no report on stdout;
//! * a server whose held-lookup limit is lower than the lookups the count
//!   needs: the count waits out the `429` answers, logging each wait, and
//!   reports the same complete answer (§3 "Request limits of the import
//!   routes").
//!
//! # Mocks and fault injection
//!
//! None of the components is mocked. One deliberate test seam, the import's
//! own fault injection (`AH_SESSION_IMPORT_FAULT=abort-after-appends:1`, which
//! ends the run with `SIGKILL` once one append was acknowledged), leaves a
//! registration whose upload never finished, at a deterministic point. The
//! refused upload is a real refusal: a working directory longer than the
//! registration accepts (`400`). The pacing test lowers the server's import
//! limits to a 2-second window (`ServerConfig::session_import_rate_limit`) so
//! it does not wait minutes; the limiter itself is the production code. All
//! transcripts are synthetic.

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/import_child_env.rs"]
mod import_child_env;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ah_local_db::{ChatHistoryKeySource, ChatHistoryResult, SymmetricKey};
use ah_process_output::ReliableOutput;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, config::SessionImportRateLimitConfig,
    dependencies::DefaultServerDependencies,
};
use failure_log::FailureLog;
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const SUITE: &str = "session_import_count";
const OWNER_KEY: &str = "hss1-count-owner-api-key";

/// The session index's master key on the test server: a fixed key instead of
/// the host's keyring, which a test must not touch.
#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x5c; 32]))
    }
}

// =============================================================================
// The server
// =============================================================================

struct TestServer {
    base_url: String,
    handle: JoinHandle<()>,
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
        Self::start_with(SessionImportRateLimitConfig::default()).await
    }

    /// [`Self::start`] with the import routes' per-credential limits `limits`
    /// (the pacing test lowers them to a short window).
    async fn start_with(limits: SessionImportRateLimitConfig) -> Self {
        let tmp = TempDir::new().expect("server dir");
        let recordings_dir = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let config = ServerConfig {
            bind_addr: addr,
            database_path: tmp.path().join("server.sqlite").to_string_lossy().into_owned(),
            recordings_dir: Some(recordings_dir),
            deployment_mode: DeploymentMode::SingleUser,
            api_key: Some(OWNER_KEY.to_string()),
            api_keys: Some(HashMap::new()),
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
            handle,
            _tmp: tmp,
        }
    }
}

// =============================================================================
// The host
// =============================================================================

/// An isolated host: its home (the native stores), `AH_HOME` (configuration
/// and import state) and temporary directory, under a root that is not a
/// temporary root (so the synthetic sessions are not test pollution).
struct Host {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    ah_home: PathBuf,
    tmpdir: PathBuf,
}

impl Host {
    fn new() -> Self {
        let parent = Path::new(env!("CARGO_TARGET_TMPDIR"));
        std::fs::create_dir_all(parent).expect("parent");
        let tmp = tempfile::Builder::new().prefix("hss1-").tempdir_in(parent).expect("host");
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
    /// the owner key, the import at normal priority, unthrottled, one session
    /// at a time.
    fn configure(&self, server_url: &str) {
        let config = format!(
            "[servers.test]\nurl = \"{server_url}\"\nauth_mode = \"api_key\"\n\
             api_key = \"{OWNER_KEY}\"\n\n[import]\nlow-priority = false\n\
             max-upload-bytes-per-second = 0\nconcurrency = 1\n"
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
        import_child_env::isolate_windows_profile(&mut command, &self.home, &self.tmpdir);
        command
    }

    async fn run(&self, log: &mut FailureLog, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = self.command(args);
        for (key, value) in env {
            command.env(key, value);
        }
        let label = format!("ah {}", args.join(" "));
        let output = tokio::task::spawn_blocking(move || command.reliable_output())
            .await
            .expect("join")
            .expect("run ah");
        log.output(&label, &output);
        output
    }

    /// `ah session import --upload --server test --json`, which must succeed.
    async fn upload(&self, log: &mut FailureLog) {
        let output = self
            .run(
                log,
                &[
                    "session", "import", "--upload", "--server", "test", "--json",
                ],
                &[],
            )
            .await;
        assert!(
            output.status.success(),
            "the upload failed; log {}",
            log.path().display()
        );
    }

    /// `ah session import --count --server test --format json <extra>`: its
    /// report, which must be printed by a successful run.
    async fn count(&self, log: &mut FailureLog, extra: &[&str]) -> Value {
        let mut args = vec![
            "session", "import", "--count", "--server", "test", "--format", "json",
        ];
        args.extend_from_slice(extra);
        let output = self.run(log, &args, &[]).await;
        assert!(
            output.status.success(),
            "the count failed; log {}",
            log.path().display()
        );
        serde_json::from_slice(&output.stdout).expect("the report is JSON")
    }

    /// Every file under the import's state (`$AH_HOME/session-import`) and
    /// the native store, with its bytes and modification time: what a count
    /// must leave as it was.
    fn import_files(&self) -> std::collections::BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
        let mut files = std::collections::BTreeMap::new();
        let mut pending = vec![
            self.ah_home.join("session-import"),
            self.home.join(".claude"),
        ];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries {
                let path = entry.expect("entry").path();
                let meta = std::fs::symlink_metadata(&path).expect("metadata");
                if meta.is_dir() {
                    files.insert(path.clone(), (Vec::new(), meta.modified().expect("mtime")));
                    pending.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap_or_default();
                    files.insert(path, (bytes, meta.modified().expect("mtime")));
                }
            }
        }
        files
    }

    fn claude_dir(&self) -> PathBuf {
        self.home.join(".claude/projects/-home-dev-hss1")
    }

    /// A Claude Code transcript of `turns` question-and-answer pairs in
    /// `cwd`, written and made quiet.
    fn claude(&self, id: &str, cwd: &str, turns: usize) -> PathBuf {
        let path = self.claude_dir().join(format!("{id}.jsonl"));
        write_lines(&path, &claude_lines(id, cwd, 0, turns));
        quiet(&path);
        path
    }
}

// =============================================================================
// Synthetic transcripts
// =============================================================================

const CWD: &str = "/home/dev/hss1";

fn timestamp(second: usize) -> String {
    let base = chrono::DateTime::parse_from_rfc3339("2026-11-02T08:00:00Z").expect("base");
    (base + chrono::Duration::seconds(i64::try_from(second).expect("seconds")))
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Turns `first..first + turns` of a Claude Code session.
fn claude_lines(session: &str, cwd: &str, first: usize, turns: usize) -> Vec<String> {
    let record = |fields: Value| {
        let mut record = json!({
            "parentUuid": null, "isSidechain": false, "userType": "external",
            "cwd": cwd, "sessionId": session, "version": "9.9.6", "gitBranch": "hss1",
        });
        for (key, value) in fields.as_object().expect("object") {
            record[key] = value.clone();
        }
        record.to_string()
    };
    let mut lines = Vec::new();
    for turn in first..first + turns {
        let second = turn * 2;
        lines.push(record(json!({
            "type": "user", "uuid": format!("u{turn}"), "timestamp": timestamp(second),
            "message": {"role": "user", "content": format!("Question {turn}?")}})));
        lines.push(record(json!({
            "type": "assistant", "uuid": format!("a{turn}"), "parentUuid": format!("u{turn}"),
            "timestamp": timestamp(second + 1),
            "message": {"role": "assistant", "model": "claude-synthetic-6",
                        "content": [{"type": "text", "text": format!("Answer {turn}.")}]}})));
    }
    lines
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

/// The counts object `report[field]` as `(local, current, older, unfinished,
/// missing)`.
fn counts(report: &Value, pointer: &str) -> (u64, u64, u64, u64, u64) {
    let counts = report.pointer(pointer).unwrap_or_else(|| panic!("{pointer} in {report:#}"));
    let field = |name: &str| {
        counts[name]
            .as_u64()
            .unwrap_or_else(|| panic!("{pointer}/{name} in {report:#}"))
    };
    (
        field("local"),
        field("held_current"),
        field("held_older"),
        field("upload_unfinished"),
        field("missing"),
    )
}

// =============================================================================
// Tests
// =============================================================================

const CURRENT: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const APPENDED: &str = "bbbbbbbb-2222-4222-8222-222222222222";
const UNFINISHED: &str = "cccccccc-3333-4333-8333-333333333333";
const REFUSED: &str = "dddddddd-4444-4444-8444-444444444444";
const NEVER: &str = "eeeeeeee-5555-4555-8555-555555555555";

#[tokio::test(flavor = "multi_thread")]
async fn the_count_sorts_every_session_into_its_category() {
    let mut log = FailureLog::new(SUITE, "every_category");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url);

    // The first run uploads two sessions and is refused the third: its
    // working directory is longer than a registration accepts.
    host.claude(CURRENT, CWD, 2);
    let appended = host.claude(APPENDED, CWD, 2);
    let long_cwd = format!("/home/dev/{}", "x".repeat(5000));
    host.claude(REFUSED, &long_cwd, 1);
    let first = host
        .run(
            &mut log,
            &[
                "session", "import", "--upload", "--server", "test", "--json",
            ],
            &[],
        )
        .await;
    assert!(
        !first.status.success(),
        "the refused session fails the run; log {}",
        log.path().display()
    );

    // A killed run registers a new session and appends to it, but never
    // finalizes it. `--all`, because the new file is made quiet with a time
    // before the first run's cutoff; the uploaded sessions are unchanged and
    // send nothing.
    host.claude(UNFINISHED, CWD, 2);
    let killed = host
        .run(
            &mut log,
            &[
                "session", "import", "--upload", "--server", "test", "--json", "--all",
            ],
            &[("AH_SESSION_IMPORT_FAULT", "abort-after-appends:1")],
        )
        .await;
    assert!(!killed.status.success(), "the run was aborted");

    // One session grows after its upload; one is never uploaded.
    append_lines(&appended, &claude_lines(APPENDED, CWD, 2, 2));
    quiet(&appended);
    host.claude(NEVER, CWD, 1);

    let files_before = host.import_files();
    assert!(
        files_before
            .keys()
            .any(|path| path.starts_with(host.ah_home.join("session-import"))),
        "the earlier runs left an import state to compare"
    );
    let report = host.count(&mut log, &["--missing-sample", "1"]).await;
    log.note(&format!("count: {report:#}"));
    assert_eq!(report["schema"], "ah.session-import-count.v1");
    assert_eq!(report["server"], server.base_url.as_str());
    assert!(report["host"].as_str().is_some_and(|host| !host.is_empty()));
    assert!(
        report["origin_node"].as_str().is_some_and(|node| node.starts_with("byo-")),
        "the origin node the import's registrations were keyed under: {report:#}"
    );
    assert_eq!(counts(&report, "/totals"), (5, 1, 1, 1, 2), "{report:#}");
    assert_eq!(
        report["totals"]["growing"], 0,
        "no finalize is deferred here: {report:#}"
    );
    assert_eq!(
        counts(&report, "/agents/claude-code"),
        (5, 1, 1, 1, 2),
        "{report:#}"
    );
    assert_eq!(
        report["agents"].as_object().map(|agents| agents.len()),
        Some(1)
    );
    assert_eq!(
        report["markers"]["retry"], 1,
        "the refused upload: {report:#}"
    );
    assert_eq!(report["requests"], 1);
    assert_eq!(report["missing_sample_limit"], 1);
    let sample = report["missing_sample"].as_array().expect("sample");
    assert_eq!(sample.len(), 1, "bounded by --missing-sample: {report:#}");
    let missing = &sample[0];
    assert_eq!(missing["agent"], "claude-code");
    assert!(
        [REFUSED, NEVER].contains(&missing["native_session_id"].as_str().expect("id")),
        "{missing}"
    );
    assert!(missing["path"].as_str().is_some_and(|path| path.ends_with(".jsonl")));
    assert!(missing["retry"].is_boolean());

    // The same answer in batches of two keys: three requests.
    let batched = host.count(&mut log, &["--batch-size", "2", "--missing-sample", "5"]).await;
    assert_eq!(batched["requests"], 3, "{batched:#}");
    assert_eq!(counts(&batched, "/totals"), (5, 1, 1, 1, 2));
    let sample = batched["missing_sample"].as_array().expect("sample");
    let mut ids: Vec<(&str, bool)> = sample
        .iter()
        .map(|missing| {
            (
                missing["native_session_id"].as_str().expect("id"),
                missing["retry"].as_bool().expect("retry"),
            )
        })
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, [(REFUSED, true), (NEVER, false)]);

    // The table for a person.
    let table = host
        .run(
            &mut log,
            &["session", "import", "--count", "--server", "test"],
            &[],
        )
        .await;
    assert!(table.status.success());
    let text = String::from_utf8_lossy(&table.stdout);
    assert!(text.contains("claude-code"), "{text}");
    assert!(
        text.lines().any(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            fields == ["total", "5", "1", "1", "0", "1", "2"]
        }),
        "{text}"
    );
    assert!(text.contains("1 failed upload(s) to retry"), "{text}");
    assert!(text.contains(NEVER), "{text}");

    // Three counts later, the import state (journal, run lock, conversion
    // markers) and the native store are as they were.
    assert!(
        host.import_files() == files_before,
        "a count wrote to the import state or the native store; log {}",
        log.path().display()
    );
}

/// A session that grew after its upload, whose new frames the import
/// uploaded without a finalize because its file changed within six hours
/// (Fleet-Session-Archive.md §3 "Bulk import" step 5), is counted as growing
/// (finalize deferred): the server acknowledges every frame the import
/// uploaded, so its upload is not unfinished, and it is not counted held.
/// A first upload a killed run left unfinished still counts as unfinished.
#[tokio::test(flavor = "multi_thread")]
async fn a_grown_session_whose_finalize_waits_counts_as_growing() {
    let mut log = FailureLog::new(SUITE, "growing");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url);
    host.claude(CURRENT, CWD, 2);
    let appended = host.claude(APPENDED, CWD, 2);
    host.upload(&mut log).await;

    // A minute and a half ago: past the 60-second quiet period, after the
    // first run's cutoff.
    append_lines(&appended, &claude_lines(APPENDED, CWD, 2, 2));
    let file = std::fs::OpenOptions::new().write(true).open(&appended).expect("open");
    file.set_modified(SystemTime::now() - Duration::from_secs(90))
        .expect("set mtime");
    drop(file);
    host.upload(&mut log).await;

    // A first upload killed after one append (more than 256 frames).
    host.claude(UNFINISHED, CWD, 200);
    let killed = host
        .run(
            &mut log,
            &[
                "session", "import", "--upload", "--server", "test", "--json", "--all",
            ],
            &[("AH_SESSION_IMPORT_FAULT", "abort-after-appends:1")],
        )
        .await;
    assert!(!killed.status.success(), "the run was aborted");

    let report = host.count(&mut log, &[]).await;
    log.note(&format!("count: {report:#}"));
    let growing = |pointer: &str| {
        report
            .pointer(pointer)
            .and_then(Value::as_u64)
            .unwrap_or_else(|| panic!("{pointer} in {report:#}"))
    };
    assert_eq!(growing("/totals/growing"), 1, "{report:#}");
    assert_eq!(growing("/agents/claude-code/growing"), 1, "{report:#}");
    assert_eq!(
        counts(&report, "/totals"),
        (3, 1, 0, 1, 0),
        "the grown session is neither held nor unfinished: {report:#}"
    );

    let table = host
        .run(
            &mut log,
            &["session", "import", "--count", "--server", "test"],
            &[],
        )
        .await;
    assert!(table.status.success());
    let text = String::from_utf8_lossy(&table.stdout);
    assert!(text.contains("growing"), "{text}");
    assert!(
        text.lines().any(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            fields == ["total", "3", "1", "0", "1", "1", "0"]
        }),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_with_no_sessions_counts_zero() {
    let mut log = FailureLog::new(SUITE, "zero_local");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url);
    let report = host.count(&mut log, &[]).await;
    assert_eq!(counts(&report, "/totals"), (0, 0, 0, 0, 0), "{report:#}");
    assert_eq!(report["agents"], json!({}));
    assert_eq!(report["missing_sample"], json!([]));
    assert_eq!(
        report["requests"], 1,
        "one empty lookup proves the server answers"
    );
    assert!(report["origin_node"].as_str().is_some_and(|node| !node.is_empty()));
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_all_held_and_none_held() {
    let mut log = FailureLog::new(SUITE, "all_and_none");
    let server = TestServer::start().await;
    let host = Host::new();
    host.configure(&server.base_url);
    host.claude(CURRENT, CWD, 2);
    host.claude(APPENDED, CWD, 3);

    let none = host.count(&mut log, &[]).await;
    assert_eq!(counts(&none, "/totals"), (2, 0, 0, 0, 2), "{none:#}");
    assert_eq!(none["markers"]["retry"], 0);
    assert_eq!(none["missing_sample"].as_array().map(Vec::len), Some(2));

    host.upload(&mut log).await;
    let all = host.count(&mut log, &["--batch-size", "1"]).await;
    assert_eq!(counts(&all, "/totals"), (2, 2, 0, 0, 0), "{all:#}");
    assert_eq!(all["requests"], 2);
    assert_eq!(all["missing_sample"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_server_fails_the_count_without_a_report() {
    let mut log = FailureLog::new(SUITE, "unreachable");
    // A port nothing listens on: bound, then released.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    };
    let host = Host::new();
    host.configure(&format!("http://127.0.0.1:{port}"));
    host.claude(CURRENT, CWD, 1);
    let output = host
        .run(
            &mut log,
            &[
                "session", "import", "--count", "--server", "test", "--format", "json",
            ],
            &[],
        )
        .await;
    assert!(
        !output.status.success(),
        "an unreachable server fails the count"
    );
    assert!(
        output.stdout.is_empty(),
        "no partial report: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the server did not answer the held lookup"),
        "{stderr}"
    );
}

/// The server admits two held lookups per 2-second window here; a count of
/// five sessions in batches of one needs five, so it waits out the `429`
/// answers, logs each wait, and still reports every session held.
#[tokio::test(flavor = "multi_thread")]
async fn the_count_paces_its_lookups_to_the_servers_limit() {
    let mut log = FailureLog::new(SUITE, "paced_lookups");
    let server = TestServer::start_with(SessionImportRateLimitConfig {
        held_per_window: 2,
        register_per_window: 120,
        window: Duration::from_secs(2),
        ..SessionImportRateLimitConfig::default()
    })
    .await;
    let host = Host::new();
    host.configure(&server.base_url);
    for id in [CURRENT, APPENDED, UNFINISHED, REFUSED, NEVER] {
        host.claude(id, CWD, 1);
    }
    host.upload(&mut log).await;

    let started = std::time::Instant::now();
    let output = host
        .run(
            &mut log,
            &[
                "session",
                "import",
                "--count",
                "--server",
                "test",
                "--format",
                "json",
                "--batch-size",
                "1",
            ],
            &[("RUST_LOG", "info")],
        )
        .await;
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "a paced count succeeds; log {}",
        log.path().display()
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("the report is JSON");
    log.note(&format!("paced count ({elapsed:?}): {report:#}"));
    assert_eq!(report["requests"], 5, "{report:#}");
    assert_eq!(counts(&report, "/totals"), (5, 5, 0, 0, 0), "{report:#}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the server limits the held lookup; waiting"),
        "every wait is logged: {stderr}"
    );
    assert!(
        elapsed >= Duration::from_secs(2),
        "five lookups at two per two seconds were paced: {elapsed:?}"
    );
}
