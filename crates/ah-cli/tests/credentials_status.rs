// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials status` (milestone AL4 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § CLI; `specs/CLI/credentials.md`).
//!
//! Every test runs the real `ah` binary in a daemon namespace of its own
//! (`common/private_daemon.rs`: `AH_HOME`, the pid file, the sockets and the
//! daemon database all under one temporary directory, plus `HOME` and the XDG
//! directories, so nothing of the developer's own daemon, registry or
//! configuration is read or touched). Against a daemon, the command finds no
//! running daemon and starts one through the real auto-daemonization path,
//! mints its GUI token over the real control socket and reads the real REST
//! API and SSE stream; the daemon is stopped when the test ends.
//!
//! The daemon database is created and migrated by the test, and windows are
//! written with the real `AccountLimitStore` through the test's own
//! connection, which stands in for the `llm-api-proxy` process: the proxy's
//! sink (a) writes the same rows into the same file from another process.
//!
//! The offline test sets `AH_DAEMON_INPROC`, the existing switch that makes
//! the production spawner refuse to start a daemon, so "no daemon can be
//! reached" is real and immediate rather than a two-minute start timeout.
//!
//! # Mocks
//!
//! The provider, where a test needs one: `UsageProvider` and `HeldProvider`
//! replace the provider APIs on loopback, each justified where it is defined.
//! Nothing else. Every account, device and credential is an invented fixture,
//! and the "secrets" in the registry's credential files are marker strings
//! that exist only to be searched for in the output.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_credentials::{
    Account, AgentSoftware, CredentialKind, CredentialsConfig, types::AccountRegistry,
};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use ah_rest_api_contract::AccountLimitsList;
use private_daemon::PrivateDaemon;
use tokio::io::{AsyncBufReadExt as _, BufReader};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// How long one `ah credentials status` may take. It may start the daemon,
/// which opens and checks its database and binds its sockets; under a loaded
/// test host that has taken tens of seconds (`daemon_rest.rs`).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(150);
/// How long a watch may take to print its next line. The SQLite change
/// watcher polls once a second.
const EVENT_TIMEOUT: Duration = Duration::from_secs(60);

/// The marker "secrets" in the registry's credential files.
const SECRET_MARKERS: [&str; 3] = [
    "sk-ant-oat01-AL4MARKER-claude-work-a-access-5e1f",
    "sk-ant-ort01-AL4MARKER-claude-work-a-refresh-77b0",
    "AL4MARKER-codex-work-b-tokens-c0de",
];

/// The marker "secrets" of the AL4b display accounts ([`seed_display_registry`]).
const DISPLAY_MARKERS: [&str; 3] = [
    "sk-ant-oat01-AL4MARKER-claude-setup-c-setup-token-9a1b",
    "sk-ant-api03-AL4MARKER-claude-ci-key-api-key-3c4d",
    "AL4MARKER-grok-web-session-cookie-5e6f",
];

/// The test-only base-URL overrides of the daemon's rank-2 collectors
/// (`ah_account_limits::api_collectors`), all pointed at the fixture provider
/// or all removed, so that no test daemon can call a real provider.
const USAGE_BASE_URL_OVERRIDES: &[&str] = ah_account_limits::api_collectors::BASE_URL_OVERRIDE_ENVS;

/// The device the "proxy" observes from.
const PROXY_DEVICE: &str = "dev-al4-proxy-fixture";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// A daemon namespace with a registry and a seeded daemon database.
struct Fixture {
    daemon: PrivateDaemon,
    /// The test's own connection to the daemon database: the "proxy".
    proxy_db: Database,
    /// Keeps the directory alive; dropped after `daemon` stops the daemon.
    _root: tempfile::TempDir,
}

impl Fixture {
    async fn new(prefix: &str) -> Self {
        // Short, under /tmp: the control socket path must fit `SUN_LEN`.
        let root = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .expect("create the namespace directory");
        let home = root.path().to_path_buf();
        for dir in ["h", "xdg-config", "xdg-state", "xdg-data", "xdg-cache"] {
            std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
        }
        seed_registry(&home).await;
        let proxy_db =
            Database::open_sqlite_path(&home.join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("create and migrate the daemon database");
        Self {
            daemon: PrivateDaemon::new(&home),
            proxy_db,
            _root: root,
        }
    }

    fn home(&self) -> &Path {
        self.daemon.home()
    }

    /// Turn the staleness trigger (milestone AL25) off in this namespace's
    /// user configuration, for tests that count a manual refresh's calls.
    fn without_auto_refresh(&self) {
        std::fs::write(
            self.home().join("config.toml"),
            "[credentials.account-limits]\nauto-refresh = false\n",
        )
        .expect("write the user configuration");
    }

    /// `ah credentials status <args>` in this namespace.
    fn command(&self, args: &[&str]) -> tokio::process::Command {
        self.ah_command(&["credentials", "status"], args, None)
    }

    /// `ah <prefix> <args>` in this namespace. With `usage_provider`, the
    /// daemon the command starts sends its Anthropic, ChatGPT, Code Assist,
    /// GitHub Copilot and OpenRouter usage calls there
    /// (`AH_ACCOUNT_LIMITS_TEST_{ANTHROPIC,CHATGPT,GEMINI,GITHUB,OPENROUTER}_BASE_URL`,
    /// read only by the `test-support` build these tests spawn, and only for
    /// a loopback URL).
    fn ah_command(
        &self,
        prefix: &[&str],
        args: &[&str],
        usage_provider: Option<&str>,
    ) -> tokio::process::Command {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        self.daemon.configure(&mut command);
        let home = self.home();
        for variable in USAGE_BASE_URL_OVERRIDES {
            match usage_provider {
                Some(url) => command.env(variable, url),
                None => command.env_remove(variable),
            };
        }
        command
            .env("HOME", home.join("h"))
            .env("XDG_CONFIG_HOME", home.join("xdg-config"))
            .env("XDG_STATE_HOME", home.join("xdg-state"))
            .env("XDG_DATA_HOME", home.join("xdg-data"))
            .env("XDG_CACHE_HOME", home.join("xdg-cache"))
            .env_remove("RUST_LOG")
            .args(prefix)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        command
    }

    /// Run `ah credentials status <args>` to completion.
    async fn run(&self, args: &[&str], log: &mut TestLog) -> Run {
        self.run_command(self.command(args), args, log).await
    }

    async fn run_command(
        &self,
        mut command: tokio::process::Command,
        args: &[&str],
        log: &mut TestLog,
    ) -> Run {
        let child = command.spawn().expect("spawn ah");
        let output = tokio::time::timeout(COMMAND_TIMEOUT, child.wait_with_output())
            .await
            .unwrap_or_else(|_| panic!("`ah credentials status {args:?}` did not finish"))
            .expect("wait for ah");
        let run = Run {
            success: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.record(&format!("status {args:?}"), &run);
        run
    }

    /// Write a window as the proxy would.
    async fn record(&self, window: Window<'_>) {
        AccountLimitStore::new(self.proxy_db.pool())
            .record_observation(DEFAULT_TENANT_ID, &observation(&window), None, now_ms())
            .await
            .expect("record a window from the proxy connection");
    }

    /// The seeded state of the daemon-backed and offline tests, at `now`:
    ///
    /// - `claude:work-a`: a 5-hour window at 72 % (fresh), and a weekly
    ///   window limited for another 22 minutes (held), so the account is
    ///   available "in 22m";
    /// - `codex:work-b`: a 5-hour window that reset an hour ago and was last
    ///   seen before that (rolled over).
    async fn seed_windows(&self, now: i64) {
        self.record(seeded_work_a_5h(now)).await;
        self.record(Window {
            account_id: "claude:work-a",
            agent: "claude",
            provider: LimitProvider::Anthropic,
            kind: WindowKind::Weekly,
            status: WindowStatus::Limited,
            used_percent: 100.0,
            reset_at_ms: now + 22 * MINUTE_MS,
            observed_at_ms: now - 5 * MINUTE_MS,
        })
        .await;
        self.record(Window {
            account_id: "codex:work-b",
            agent: "codex",
            provider: LimitProvider::OpenAiChatgpt,
            kind: WindowKind::Rolling5h,
            status: WindowStatus::Ok,
            used_percent: 40.0,
            reset_at_ms: now - HOUR_MS,
            observed_at_ms: now - 6 * HOUR_MS,
        })
        .await;
    }
}

/// The registry: two accounts whose credential files hold the markers.
async fn seed_registry(home: &Path) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let work_a = Account::new("work-a".to_string(), AgentSoftware::Claude);
    let work_b = Account::new("work-b".to_string(), AgentSoftware::Codex);
    let mut registry = AccountRegistry::new();
    registry.add_account(work_a.clone());
    registry.add_account(work_b.clone());
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");
    let files = [
        (
            &work_a,
            serde_json::json!({ "claudeAiOauth": {
                "accessToken": SECRET_MARKERS[0],
                "refreshToken": SECRET_MARKERS[1],
                // Epoch milliseconds, as Claude Code stores it: a real
                // access token lives hours, so the badge reads "6h left".
                "expiresAt": now_ms() + 6 * HOUR_MS + 30 * MINUTE_MS
            }}),
        ),
        (
            &work_b,
            serde_json::json!({ "tokens": {
                "id_token": SECRET_MARKERS[2],
                "access_token": SECRET_MARKERS[2],
                "refresh_token": SECRET_MARKERS[2]
            }}),
        ),
    ];
    for (account, data) in files {
        ah_credentials::storage::write_account_credentials(
            &credentials,
            account,
            &data,
            None,
            None,
        )
        .await
        .expect("write fixture credentials");
    }
}

/// The accounts the AL4b display tests add to the registry, one of each
/// credential kind the badges name, with invented marker "secrets":
///
/// - `claude:setup-c`: a Claude setup token expiring in 355 days and 1 hour,
///   with a TOTP and a passkey enrolled (factor sidecars only; no seed);
/// - `claude:ci-key`: an Anthropic API key, whose limit provider
///   (`anthropic-api`) is not the one `claude` implies;
/// - `grok:web`: a browser session whose cookie expires in 9 days and 1 hour.
///
/// None of them has an observation, so each is "no data yet".
async fn seed_display_registry(home: &Path, now: i64) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&credentials)
        .await
        .expect("read the fixture registry");
    let mut setup = Account::new("setup-c".to_string(), AgentSoftware::Claude);
    setup.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
    let mut key = Account::new("ci-key".to_string(), AgentSoftware::Claude);
    key.credential_kind = Some(CredentialKind::StaticKey);
    let mut web = Account::new("web".to_string(), AgentSoftware::Grok);
    web.credential_kind = Some(CredentialKind::BrowserSession);
    for account in [&setup, &key, &web] {
        registry.add_account(account.clone());
    }
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");
    let setup_expiry = now + 355 * DAY_MS + HOUR_MS;
    let cookie_expiry_seconds = (now + 9 * DAY_MS + HOUR_MS) / 1000;
    let files = [
        (
            &setup,
            serde_json::json!({
                "CLAUDE_CODE_OAUTH_TOKEN": DISPLAY_MARKERS[0],
                "expires_at": setup_expiry,
            }),
        ),
        (
            &key,
            serde_json::json!({ "ANTHROPIC_API_KEY": DISPLAY_MARKERS[1] }),
        ),
        (
            &web,
            serde_json::json!({ "cookies": [{
                "name": "session", "value": DISPLAY_MARKERS[2],
                "domain": ".grok.example", "expires": cookie_expiry_seconds
            }]}),
        ),
    ];
    for (account, data) in files {
        ah_credentials::storage::write_account_credentials(
            &credentials,
            account,
            &data,
            None,
            None,
        )
        .await
        .expect("write fixture credentials");
    }
    // The factor sidecars AL6 reads (`keys/{account}/two-factor/*.meta.json`);
    // no sealed seed is written, and none is needed to list a factor.
    let factors = credentials.keys_dir().expect("keys dir").join("setup-c").join("two-factor");
    std::fs::create_dir_all(&factors).expect("create the factor directory");
    for (label, kind) in [("phone", "totp"), ("desk-key", "passkey")] {
        let meta = serde_json::json!({
            "kind": kind, "label": label, "enrolled_at": "2026-09-01T00:00:00Z"
        });
        std::fs::write(
            factors.join(format!("{label}.meta.json")),
            serde_json::to_vec(&meta).expect("encode a sidecar"),
        )
        .expect("write a factor sidecar");
    }
}

struct Window<'a> {
    account_id: &'a str,
    agent: &'a str,
    provider: LimitProvider,
    kind: WindowKind,
    status: WindowStatus,
    used_percent: f64,
    reset_at_ms: i64,
    observed_at_ms: i64,
}

fn observation(window: &Window<'_>) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: window.account_id.into(),
            agent: window.agent.into(),
            limit_provider: window.provider,
            window_kind: window.kind,
            scope: String::new(),
            label: None,
            used_percent: Some(window.used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: window.status,
            reset_at_ms: Some(window.reset_at_ms),
            window_seconds: None,
            observed_at_ms: window.observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: PROXY_DEVICE.into(),
            observation_id: ObservationId::generate(window.observed_at_ms),
        },
        observed_at_raw_ms: window.observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// claude:work-a's 5-hour window as `Fixture::seed_windows` seeds it at
/// `seeded_at`: 72 % (fresh), read three minutes earlier, resetting in an
/// hour and twelve minutes.
fn seeded_work_a_5h(seeded_at: i64) -> Window<'static> {
    Window {
        account_id: "claude:work-a",
        agent: "claude",
        provider: LimitProvider::Anthropic,
        kind: WindowKind::Rolling5h,
        status: WindowStatus::Ok,
        used_percent: 72.0,
        reset_at_ms: seeded_at + HOUR_MS + 12 * MINUTE_MS,
        observed_at_ms: seeded_at - 3 * MINUTE_MS,
    }
}

/// A later reading of claude:work-a's seeded 5-hour window (a fixture seeded
/// at `seeded_at`), observed at `observed_at`, which a watch test writes and
/// expects to see announced.
///
/// It must replace the window's latest row, or the watch has nothing to
/// print. The merge key's first component is the window instance, the 5-hour
/// bucket of the reset time (specs/Account-Limits-Dashboard.md, Merge rule,
/// component 1), so the reading carries the seeded reset time (a running
/// window's reset does not move), not one recomputed from its own
/// observation time: a reset an hour after the reading lies in an earlier
/// bucket than the seeded one whenever a bucket boundary falls between the
/// two, and the reading is then an older instance that never becomes the
/// latest row.
fn work_a_5h_reading(
    seeded_at: i64,
    observed_at: i64,
    status: WindowStatus,
    used_percent: f64,
) -> Window<'static> {
    Window {
        status,
        used_percent,
        observed_at_ms: observed_at,
        ..seeded_work_a_5h(seeded_at)
    }
}

/// The watch tests rely on their claude:work-a reading replacing the seeded
/// row, whatever the time of day. The window instance is a 5-hour bucket of
/// the reset time, so this walks the seeding time across a whole bucket,
/// minute by minute, and checks a reading a few seconds to a minute later
/// replaces the seeded row.
#[test]
fn work_a_readings_replace_the_seeded_row_at_any_time_of_day() {
    const BUCKET_MS: i64 = 5 * HOUR_MS;
    // An invented instant, moved to the start of its 5-hour bucket.
    let bucket_start = 1_800_000_000_000_i64 - 1_800_000_000_000_i64.rem_euclid(BUCKET_MS);
    for offset_minutes in 0..(BUCKET_MS / MINUTE_MS) {
        let seeded_at = bucket_start + offset_minutes * MINUTE_MS;
        let seeded = observation(&seeded_work_a_5h(seeded_at)).values;
        for delay_ms in [1, 3_000, 60_000] {
            let reading = observation(&work_a_5h_reading(
                seeded_at,
                seeded_at + delay_ms,
                WindowStatus::Warning,
                91.0,
            ))
            .values;
            assert!(
                ah_account_limits::merge::replaces(&seeded, &reading),
                "a reading {delay_ms} ms after a fixture seeded {offset_minutes} min into a \
                 5-hour bucket is not the latest row"
            );
        }
    }
}

/// One finished run of the command.
struct Run {
    success: bool,
    /// The exit status; `None` when a signal ended the command.
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// The full output of a test, in a file of its own, named on failure.
struct TestLog {
    path: PathBuf,
    text: String,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/credentials_status");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        Self {
            path: dir.join(format!("{name}-{}.log", std::process::id())),
            text: String::new(),
        }
    }

    fn record(&mut self, label: &str, run: &Run) {
        self.note(&format!(
            "[{label}] success={}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
            run.success, run.stdout, run.stderr
        ));
    }

    fn note(&mut self, text: &str) {
        self.text.push_str(text);
        self.text.push('\n');
        let _ = std::fs::write(&self.path, &self.text);
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            tracing::error!(path = %self.path.display(), size, "credentials_status test log");
        }
    }
}

/// The table row of `account_id`.
fn row<'a>(table: &'a str, account_id: &str) -> &'a str {
    table
        .lines()
        .find(|line| line.starts_with(account_id))
        .unwrap_or_else(|| panic!("no row for {account_id} in\n{table}"))
}

/// The `in <duration>` of a row: a held window's wait.
fn assert_waits_minutes(row: &str) {
    let words: Vec<&str> = row.split_whitespace().collect();
    let at = words
        .iter()
        .position(|word| *word == "in")
        .unwrap_or_else(|| panic!("no wait in {row}"));
    let minutes = words
        .get(at + 1)
        .and_then(|word| word.strip_suffix('m'))
        .and_then(|minutes| minutes.parse::<i64>().ok())
        .unwrap_or_else(|| panic!("no minutes after `in` in {row}"));
    assert!((15..=22).contains(&minutes), "a 22-minute hold: {row}");
}

fn assert_no_secret(label: &str, text: &str) {
    for marker in SECRET_MARKERS {
        assert!(
            !text.contains(marker),
            "{label} printed a stored credential"
        );
    }
    assert!(
        !text.contains("AL4MARKER"),
        "{label} printed part of a stored credential"
    );
}

/// The GUI token the command minted would be 43 base64url characters; no such
/// word may appear (the account and window values are all shorter or contain
/// other characters).
fn assert_no_token_shaped_word(label: &str, text: &str) {
    let token_shaped = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .any(|word| word.len() == 43);
    assert!(
        !token_shaped,
        "{label} printed something shaped like a UI token"
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The real `ah` against a daemon it starts: the table has the spec's columns,
/// a held window's account waits "in <duration>", a rolled-over window
/// shows its reset time only (milestone AL51), and `--json` is the REST list
/// shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_table_and_json_against_daemon() {
    let mut log = TestLog::new("table_and_json");
    let fixture = Fixture::new("ah-al4-t-").await;
    fixture.seed_windows(now_ms()).await;

    let table = fixture.run(&[], &mut log).await;
    assert!(
        table.success,
        "the table run failed; see {}",
        log.path.display()
    );
    assert!(
        !table.stderr.contains(status_note()),
        "a running daemon is not the offline fallback"
    );
    assert!(
        fixture.daemon.pid_file().exists(),
        "the command started the daemon"
    );
    let header = table.stdout.lines().next().expect("a header");
    for column in ["ACCOUNT", "5H", "WEEKLY", "AVAILABLE", "CREDENTIAL"] {
        assert!(header.contains(column), "column {column} in {header}");
    }
    let work_a = row(&table.stdout, "claude:work-a");
    assert!(
        work_a.contains("72% ↺1h"),
        "the fresh 5-hour window: {work_a}"
    );
    assert!(
        work_a.contains("100% ↺"),
        "the held weekly window: {work_a}"
    );
    assert_waits_minutes(work_a);
    let work_b = row(&table.stdout, "codex:work-b");
    assert!(
        work_b.contains("reset at ") && !work_b.contains("0%"),
        "the rolled-over window, its reset time only (AL51): {work_b}"
    );

    let json = fixture.run(&["--json"], &mut log).await;
    assert!(
        json.success,
        "the JSON run failed; see {}",
        log.path.display()
    );
    let list: AccountLimitsList =
        serde_json::from_str(&json.stdout).expect("--json prints the REST list shape");
    let work_a = list
        .accounts
        .iter()
        .find(|account| account.account_id == "claude:work-a")
        .expect("claude:work-a is listed");
    assert_eq!(work_a.availability.state, "at");
    assert!(
        work_a
            .windows
            .iter()
            .any(|window| window.window_kind == "weekly" && window.freshness == "held"),
        "the weekly window is held"
    );
    let work_b = list
        .accounts
        .iter()
        .find(|account| account.account_id == "codex:work-b")
        .expect("codex:work-b is listed");
    assert_eq!(work_b.windows[0].freshness, "rolled_over");
    assert_eq!(
        work_b.windows[0].used_percent,
        Some(0.0),
        "presumed 0 after the reset"
    );

    // One account, by its registry name, and the filters.
    let one = fixture.run(&["work-b", "--json"], &mut log).await;
    assert!(
        one.success,
        "the one-account run failed; see {}",
        log.path.display()
    );
    let one: AccountLimitsList = serde_json::from_str(&one.stdout).expect("JSON");
    let ids: Vec<&str> = one.accounts.iter().map(|account| account.account_id.as_str()).collect();
    assert_eq!(ids, ["codex:work-b"]);
    let filtered = fixture.run(&["--agent", "claude", "--json"], &mut log).await;
    let filtered: AccountLimitsList = serde_json::from_str(&filtered.stdout).expect("JSON");
    assert!(filtered.accounts.iter().all(|account| account.agent == "claude"));
    assert!(!filtered.accounts.is_empty());
    let unknown = fixture.run(&["no-such-account"], &mut log).await;
    assert!(!unknown.success, "an unknown account is an error");
}

/// `--watch --json` prints the snapshot, then one line for each observation
/// recorded while it runs (written from another process's connection, as the
/// proxy writes them), and exits with status 0 on SIGINT.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_watch_emits_ndjson_on_updates() {
    let mut log = TestLog::new("watch");
    let fixture = Fixture::new("ah-al4-w-").await;
    let seeded_at = now_ms();
    fixture.seed_windows(seeded_at).await;

    let mut child = fixture.command(&["--watch", "--json"]).spawn().expect("spawn the watch");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();

    let snapshot = next_json_line(&mut lines, &mut log).await;
    assert_eq!(snapshot["event"], "snapshot");
    let list: AccountLimitsList =
        serde_json::from_value(snapshot["data"].clone()).expect("the snapshot is the list");
    assert!(list.accounts.iter().any(|account| account.account_id == "claude:work-a"));

    // Two observations, one at a time, each a line of its own.
    let now = now_ms();
    fixture
        .record(Window {
            account_id: "codex:work-b",
            agent: "codex",
            provider: LimitProvider::OpenAiChatgpt,
            kind: WindowKind::Rolling5h,
            status: WindowStatus::Ok,
            used_percent: 12.0,
            reset_at_ms: now + 4 * HOUR_MS,
            observed_at_ms: now,
        })
        .await;
    let first = next_json_line(&mut lines, &mut log).await;
    assert_eq!(first["event"], "window_updated", "{first}");
    assert_eq!(first["data"]["account_id"], "codex:work-b");
    assert_eq!(first["data"]["window"]["used_percent"], 12.0);
    assert_eq!(first["data"]["window"]["freshness"], "fresh");

    let now = now_ms();
    fixture
        .record(work_a_5h_reading(
            seeded_at,
            now,
            WindowStatus::Warning,
            91.0,
        ))
        .await;
    let second = next_json_line(&mut lines, &mut log).await;
    assert_eq!(second["event"], "window_updated", "{second}");
    assert_eq!(second["data"]["account_id"], "claude:work-a");
    assert_eq!(second["data"]["window"]["used_percent"], 91.0);

    let pid = child.id().expect("the watch's pid") as libc::pid_t;
    // SAFETY: `pid` is this test's own child, still running (it just printed).
    let sent = unsafe { libc::kill(pid, libc::SIGINT) };
    assert_eq!(sent, 0, "send SIGINT");
    let status = tokio::time::timeout(EVENT_TIMEOUT, child.wait())
        .await
        .expect("the watch exits after SIGINT")
        .expect("wait for the watch");
    assert!(
        status.success(),
        "SIGINT ends the watch cleanly, not by the signal: {status:?}"
    );
    let rest = tokio::time::timeout(EVENT_TIMEOUT, lines.next_line())
        .await
        .expect("stdout closes")
        .expect("read stdout");
    assert_eq!(rest, None, "nothing after the two updates");
}

/// With no daemon reachable, the command prints the stored windows and the
/// "daemon not running" note, starts no daemon, and exits 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_offline_reads_stored_state() {
    let mut log = TestLog::new("offline");
    let fixture = Fixture::new("ah-al4-o-").await;
    fixture.seed_windows(now_ms()).await;

    let offline = |args: &[&str]| {
        let mut command = fixture.command(args);
        command.env("AH_DAEMON_INPROC", "1");
        command
    };
    let table = fixture.run_command(offline(&[]), &[], &mut log).await;
    assert!(
        table.success,
        "the offline run exits 0; see {}",
        log.path.display()
    );
    assert!(table.stderr.contains(status_note()), "the note is printed");
    assert!(!fixture.daemon.pid_file().exists(), "no daemon was started");
    let work_a = row(&table.stdout, "claude:work-a");
    assert!(work_a.contains("72% ↺1h"), "{work_a}");
    assert_waits_minutes(work_a);
    let work_b = row(&table.stdout, "codex:work-b");
    assert!(work_b.contains("reset at "), "{work_b}");

    let json = fixture.run_command(offline(&["--json"]), &["--json"], &mut log).await;
    assert!(json.success, "the offline JSON run exits 0");
    assert!(json.stderr.contains(status_note()));
    let list: AccountLimitsList =
        serde_json::from_str(&json.stdout).expect("offline --json is the same list shape");
    let ids: Vec<&str> = list.accounts.iter().map(|account| account.account_id.as_str()).collect();
    assert!(
        ids.contains(&"claude:work-a") && ids.contains(&"codex:work-b"),
        "{ids:?}"
    );

    // The fallback only reads: the database is unchanged by it.
    let windows = AccountLimitStore::new(fixture.proxy_db.pool())
        .latest_windows(DEFAULT_TENANT_ID, None)
        .await
        .expect("read the windows back");
    assert_eq!(windows.len(), 3);

    // A database a daemon last opened before the account limits store
    // existed is not migrated by the reader: the command says why it has
    // nothing to show, and the file gains no table.
    let old = fixture.home().join("old.sqlite");
    {
        use sqlx::ConnectOptions as _;
        let mut connection = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&old)
            .create_if_missing(true)
            .connect()
            .await
            .expect("create an old-schema database");
        sqlx::query("CREATE TABLE tasks (id TEXT PRIMARY KEY)")
            .execute(&mut connection)
            .await
            .expect("create a table of the old schema");
    }
    let mut command = offline(&[]);
    command.env("AH_DAEMON_DB_PATH", &old);
    let refused = fixture.run_command(command, &["(old schema)"], &mut log).await;
    assert!(!refused.success, "an old schema is an error");
    // With no hub configured the local store is the whole view: none to
    // read is "no local copy exists", exit status 4 (milestone AL42;
    // `specs/CLI/account-limits.md` § Exit status), not a generic error.
    assert_eq!(
        refused.code,
        Some(4),
        "nothing printed: exit status 4; {}",
        refused.stderr
    );
    assert!(refused.stdout.is_empty(), "{}", refused.stdout);
    assert!(
        refused.stderr.contains("has no account limits store yet"),
        "the error says why: {}",
        refused.stderr
    );
    let mut connection = {
        use sqlx::ConnectOptions as _;
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&old)
            .connect()
            .await
            .expect("reopen the old-schema database")
    };
    let (tables,) =
        sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'")
            .fetch_one(&mut connection)
            .await
            .expect("count the tables");
    assert_eq!(tables, 1, "the reader created or migrated nothing");
}

/// `MAS-AREQ7` (`specs/Credentials-Management.md` § Expiry-weighted ordering,
/// "Observation"): `ah credentials status` shows an account's weekly reset, the
/// unspent share of its weekly quota and whether the weekly reset ordering
/// decided its latest binding, and `--json` is unchanged.
///
/// The windows are written with the real `AccountLimitStore` and the proxy's
/// latest bindings with the real `ah_credentials::account_bindings` writer the
/// proxy uses, and read back through the real
/// offline reader of the `ah` binary. The 5-hour window resets in an hour: it
/// must never stand in for the weekly reset. The latest binding comes from the
/// proxy host's store file, so no API payload gains a field (the operator's
/// no-wire-change rule for EWS5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_shows_the_weekly_reset_the_unspent_share_and_the_latest_binding() {
    let mut log = TestLog::new("expiry");
    let fixture = Fixture::new("ah-ews5-").await;
    let now = now_ms();
    // claude:work-a: 30 % of its week used, the week resets in 3d12h10m; its
    // 5-hour window resets in an hour. The proxy bound it 30 minutes ago and
    // the weekly reset ordering decided that binding.
    fixture
        .record(Window {
            account_id: "claude:work-a",
            agent: "claude",
            provider: LimitProvider::Anthropic,
            kind: WindowKind::Rolling5h,
            status: WindowStatus::Ok,
            used_percent: 72.0,
            reset_at_ms: now + HOUR_MS,
            observed_at_ms: now - 3 * MINUTE_MS,
        })
        .await;
    fixture
        .record(Window {
            account_id: "claude:work-a",
            agent: "claude",
            provider: LimitProvider::Anthropic,
            kind: WindowKind::Weekly,
            status: WindowStatus::Ok,
            used_percent: 30.0,
            reset_at_ms: now + 3 * DAY_MS + 12 * HOUR_MS + 10 * MINUTE_MS,
            observed_at_ms: now - 3 * MINUTE_MS,
        })
        .await;
    // codex:work-b: 95 % of its week used, resetting in 20 hours; its latest
    // binding was a load fallback the ordering did not decide.
    fixture
        .record(Window {
            account_id: "codex:work-b",
            agent: "codex",
            provider: LimitProvider::OpenAiChatgpt,
            kind: WindowKind::Weekly,
            status: WindowStatus::Ok,
            used_percent: 95.0,
            reset_at_ms: now + 20 * HOUR_MS,
            observed_at_ms: now - 3 * MINUTE_MS,
        })
        .await;
    // The proxy host's record of each account's latest binding, written as the
    // proxy writes it (`record_binding`): in its store, on no wire.
    for (account_id, reason, decided, at) in [
        ("claude:work-a", "policy", true, now - 30 * MINUTE_MS),
        ("codex:work-b", "load_fallback", false, now - 2 * HOUR_MS),
    ] {
        ah_credentials::account_bindings::record_account_binding(
            &fixture_store(&fixture),
            account_id,
            ah_account_limits::LatestBinding {
                reason: reason.to_string(),
                reset_ordering_decided: decided,
                at_ms: at,
            },
        )
        .await
        .expect("record a binding in the store");
    }

    // The value of a detail line of the single-account view.
    let detail = |text: &str, key: &str| -> String {
        text.lines()
            .find_map(|line| line.trim_start().strip_prefix(key))
            .unwrap_or_else(|| panic!("no {key:?} line in\n{text}"))
            .trim()
            .to_string()
    };
    let offline = |args: &[&str]| {
        let mut command = fixture.command(args);
        command.env("AH_DAEMON_INPROC", "1");
        command
    };

    let work_a = fixture
        .run_command(offline(&["claude:work-a"]), &["claude:work-a"], &mut log)
        .await;
    assert!(
        work_a.success,
        "the single-account view failed; see {}",
        log.path.display()
    );
    let reset = detail(&work_a.stdout, "Weekly reset");
    assert!(
        reset.ends_with("(in 3d12h)"),
        "the weekly reset, not the 5-hour one: {reset}"
    );
    assert_eq!(detail(&work_a.stdout, "Unspent"), "70% of the weekly quota");
    let binding = detail(&work_a.stdout, "Last binding");
    assert!(
        binding.starts_with("policy 3")
            && binding.ends_with("m ago, decided by the weekly reset ordering"),
        "{binding}"
    );
    assert!(
        !work_a.stdout.contains("binding/"),
        "a binding report is no window: {}",
        work_a.stdout
    );

    let work_b = fixture
        .run_command(offline(&["codex:work-b"]), &["codex:work-b"], &mut log)
        .await;
    assert!(work_b.success);
    assert_eq!(detail(&work_b.stdout, "Unspent"), "5% of the weekly quota");
    let binding = detail(&work_b.stdout, "Last binding");
    assert!(
        binding.starts_with("load_fallback 2h")
            && binding.ends_with(" ago, not decided by the weekly reset ordering"),
        "{binding}"
    );

    // The table lists no binding report as a window either.
    let table = fixture.run_command(offline(&[]), &[], &mut log).await;
    assert!(table.success);
    assert!(!table.stdout.contains("binding"), "{}", table.stdout);

    // `--json` stays the list shape: no new field, no binding report as a window.
    let json = fixture.run_command(offline(&["--json"]), &["--json"], &mut log).await;
    assert!(json.success);
    let raw: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON");
    assert!(
        raw["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .all(|account| account.get("expiry").is_none() && account.get("last_binding").is_none()),
        "no field was added to the account limits answer"
    );
    let list: AccountLimitsList = serde_json::from_str(&json.stdout).expect("the list shape");
    assert!(
        list.accounts
            .iter()
            .all(|account| { account.windows.iter().all(|window| window.window_kind != "other") })
    );
}

/// The gate's decision on the weekly worked case of
/// `specs/Credentials-Management.md` § Weekly-window admission, The rule
/// (`C-hat_w = 100`, `used` percent spent, 27 hours to the reset, live
/// sessions `(1.0/h, 4 h)`, `(0.5/h, 10 h)`, `(0.25/h, 26 h)`, a candidate at
/// 0.5/h for 48 hours), made by the production gate
/// (`ah_credentials::admission::admit`) at `now_ms`.
fn weekly_worked_case(used: f64, now_ms: i64) -> ah_credentials::admission::AdmissionDecision {
    use ah_credentials::admission::{
        AccountGateInput, AdmissionConfig, EstimatorLevel, GateWindow, LiveSession, ResetRule,
        SessionForecast, WindowReading, admit,
    };
    let input = AccountGateInput {
        windows: vec![GateWindow {
            kind: WindowKind::Weekly,
            length_ms: 7 * DAY_MS,
            reset_rule: ResetRule::Fixed,
            capacity: Some(100.0),
            readings: vec![WindowReading {
                observed_at_ms: now_ms,
                used_percent: used,
                limited: false,
                reset_at_ms: Some(now_ms + 27 * HOUR_MS),
            }],
            first_request_after_reset_ms: None,
            served_since_reset: 0.0,
        }],
        live: [(1.0, 4), (0.5, 10), (0.25, 26)]
            .into_iter()
            .map(|(burn, hours)| LiveSession {
                burn_per_hour: burn,
                spent: 0.0,
                total: None,
                remaining_ms: Some(hours * HOUR_MS),
            })
            .collect(),
        background_drain_per_hour: None,
        five_hour_limit: ah_account_limits::FiveHourLimitState::Absent,
    };
    let candidate = SessionForecast {
        burn_p50: 0.5,
        burn_p90: 0.5,
        total_p50: None,
        total_p90: None,
        level: Some(EstimatorLevel::AgentPool),
        duration_ms: Some(48 * HOUR_MS),
    };
    admit(
        &input,
        &candidate,
        None,
        now_ms,
        &AdmissionConfig::default(),
    )
}

/// `e2e_credentials_status_shows_the_gating_window_and_the_headroom`
/// (SEL-T-139, EWS9 S7; `specs/Credentials-Management.md` `MAS-AREQ9`
/// Observation and § Weekly-window admission, **Observation**): on a proxy
/// host, the proxy's record of each account's latest admission decision
/// (`account-admissions.json`, written here with the proxy's own writer from
/// the production gate's decisions on the seeded worked case) is shown by the
/// single-account view and `--json`: the gating window, the outcome with its
/// reason, and the headroom the gate used (the remaining weekly quota less
/// the reserve) against the projected consumption, to the digit. At 66 %
/// spent the gate admits at equality (headroom 29 = 34 - 5, projected 29);
/// at 67 % it refuses, `over_budget` (headroom 28 = 33 - 5, projected 29).
/// The run is offline: the record is read from the store.
///
/// Vacuity guard: one admitted and one refused account, each record with its
/// weekly terms, and a reserve that is not 0.
///
/// Falsified by MUT-123: the status computes the headroom itself instead of
/// printing the gate's (e.g. the reserve dropped in the status only).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_shows_the_gating_window_and_the_headroom() {
    use ah_credentials::account_admissions::{LatestAdmission, record_account_admissions};
    let mut log = TestLog::new("admission");
    let fixture = Fixture::new("ah-ews9-s7-").await;
    let now = now_ms();
    for (account_id, agent, provider, used) in [
        ("claude:work-a", "claude", LimitProvider::Anthropic, 66.0),
        ("codex:work-b", "codex", LimitProvider::OpenAiChatgpt, 67.0),
    ] {
        fixture
            .record(Window {
                account_id,
                agent,
                provider,
                kind: WindowKind::Weekly,
                status: WindowStatus::Ok,
                used_percent: used,
                reset_at_ms: now + 27 * HOUR_MS,
                observed_at_ms: now - 3 * MINUTE_MS,
            })
            .await;
    }
    // The gate's own decisions, recorded as the proxy records them.
    let decided_at = now - 5 * MINUTE_MS;
    let admitted = weekly_worked_case(66.0, decided_at);
    let refused = weekly_worked_case(67.0, decided_at);
    assert!(admitted.outcome.is_admitted(), "{admitted:?}");
    assert!(
        matches!(
            refused.outcome,
            ah_credentials::admission::AdmissionOutcome::Denied { .. }
        ),
        "{refused:?}"
    );
    let reserve = admitted.weekly.expect("weekly terms").reserve;
    assert!(reserve > 0.0, "vacuity: the reserve is not 0");
    record_account_admissions(
        &fixture_store(&fixture),
        [
            (
                "claude:work-a".to_string(),
                LatestAdmission::of(&admitted, 3, decided_at),
            ),
            (
                "codex:work-b".to_string(),
                LatestAdmission::of(&refused, 3, decided_at),
            ),
        ],
    )
    .await
    .expect("record the admissions in the store");

    let detail = |text: &str, key: &str| -> String {
        text.lines()
            .find_map(|line| line.trim_start().strip_prefix(key))
            .unwrap_or_else(|| panic!("no {key:?} line in\n{text}"))
            .trim()
            .to_string()
    };
    let offline = |args: &[&str]| {
        let mut command = fixture.command(args);
        command.env("AH_DAEMON_INPROC", "1");
        command
    };

    let ok = fixture
        .run_command(offline(&["claude:work-a"]), &["claude:work-a"], &mut log)
        .await;
    assert!(
        ok.success,
        "the single-account view failed; see {}",
        log.path.display()
    );
    assert_eq!(detail(&ok.stdout, "Gating window"), "weekly");
    assert_eq!(
        detail(&ok.stdout, "Admission"),
        "admitted 5m ago by the weekly gate, 3 live sessions"
    );
    assert_eq!(
        detail(&ok.stdout, "headroom"),
        "29.0 (remaining 34.0 less reserve 5.0)"
    );
    assert_eq!(
        detail(&ok.stdout, "projected"),
        "29.0 up to the weekly reset in 1d (load 1.000)"
    );

    let short = fixture
        .run_command(offline(&["codex:work-b"]), &["codex:work-b"], &mut log)
        .await;
    assert!(short.success);
    assert_eq!(detail(&short.stdout, "Gating window"), "weekly");
    assert_eq!(
        detail(&short.stdout, "Admission"),
        "refused (over_budget) 5m ago by the weekly gate, 3 live sessions"
    );
    assert_eq!(
        detail(&short.stdout, "headroom"),
        "28.0 (remaining 33.0 less reserve 5.0)"
    );
    assert_eq!(
        detail(&short.stdout, "projected"),
        "29.0 up to the weekly reset in 1d (load 1.036)"
    );

    // `--json`: each account's `admission` object, the gate's numbers.
    let json = fixture.run_command(offline(&["--json"]), &["--json"], &mut log).await;
    assert!(json.success);
    let raw: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON");
    let admission = |account_id: &str| -> serde_json::Value {
        raw["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .find(|account| account["account_id"] == account_id)
            .unwrap_or_else(|| panic!("{account_id} listed: {raw}"))["admission"]
            .clone()
    };
    let ok = admission("claude:work-a");
    assert_eq!(ok["window"], "weekly", "{ok}");
    assert_eq!(ok["outcome"], "admitted", "{ok}");
    assert!(ok.get("reason").is_none(), "{ok}");
    let close = |value: &serde_json::Value, expected: f64| {
        value.as_f64().is_some_and(|value| (value - expected).abs() < 1e-9)
    };
    assert!(
        close(&ok["budget"], 29.0) && close(&ok["projected"], 29.0),
        "{ok}"
    );
    assert!(
        close(&ok["weekly"]["remaining"], 34.0) && close(&ok["weekly"]["reserve"], 5.0),
        "{ok}"
    );
    let short = admission("codex:work-b");
    assert_eq!(short["outcome"], "denied", "{short}");
    assert_eq!(short["reason"], "over_budget", "{short}");
    assert!(
        close(&short["budget"], 28.0)
            && close(&short["weekly"]["remaining"], 33.0)
            && close(&short["weekly"]["reserve"], 5.0),
        "{short}"
    );
    // The list shape is otherwise unchanged.
    let _: AccountLimitsList = serde_json::from_str(&json.stdout).expect("the list shape");
}

/// Decision Q95 (`specs/Remote-LLM-Proxy-Account-Selection.md` § Account
/// health; `specs/CLI/credentials.md` § `ah credentials status`): on a proxy
/// host, the health file the remote LLM proxy keeps in the store
/// (`account-health.json`, written here with the proxy's own types) is shown
/// by the table (AVAILABLE), the single-account view ("Health" block: state,
/// since, why, the 401s and the window, the second channel) and `--json`
/// (each account's `health` object). The run is offline, which also proves
/// the health is read from the store and not from the daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_shows_account_health_and_its_evidence() {
    use ah_credentials::account_health::{
        AccountHealthBook, HealthSettings, SecondChannelResult, write_account_health,
    };
    let mut log = TestLog::new("account_health");
    let fixture = Fixture::new("ah-q95-").await;
    let now = now_ms();
    fixture.seed_windows(now).await;

    // What the proxy recorded: claude:work-a met the persistence rule (three
    // 401s over 3m10s, no account-page check on this host); codex:work-b
    // answered one 401 a minute ago and is only suspect.
    let settings = HealthSettings::default();
    let mut book = AccountHealthBook::new();
    let first = now - 4 * MINUTE_MS;
    book.record_auth_failure("claude:work-a", "authentication_error", first, &settings);
    book.record_second_channel(
        "claude:work-a",
        first,
        SecondChannelResult::unavailable(
            first,
            "no account-page check is available on this proxy host",
        ),
    );
    book.record_auth_failure(
        "claude:work-a",
        "authentication_error",
        first + 2 * MINUTE_MS,
        &settings,
    );
    book.record_auth_failure(
        "claude:work-a",
        "authentication_error",
        first + 3 * MINUTE_MS + 10_000,
        &settings,
    );
    book.record_auth_failure(
        "codex:work-b",
        "invalid_api_key",
        now - MINUTE_MS,
        &settings,
    );
    assert!(book.is_unhealthy("claude:work-a"));
    let store = CredentialsConfig {
        ah_home_override: Some(fixture.home().to_path_buf()),
        ..CredentialsConfig::default()
    }
    .storage_dir()
    .expect("the store directory");
    write_account_health(&store, &book.to_file(now))
        .await
        .expect("write the health file");

    let offline = |args: &[&str]| {
        let mut command = fixture.command(args);
        command.env("AH_DAEMON_INPROC", "1");
        command
    };
    let table = fixture.run_command(offline(&[]), &[], &mut log).await;
    assert!(
        table.success,
        "the table run failed; see {}",
        log.path.display()
    );
    let work_a = row(&table.stdout, "claude:work-a");
    assert!(work_a.contains("unhealthy (401)"), "{work_a}");
    let work_b = row(&table.stdout, "codex:work-b");
    assert!(work_b.contains("· 401 suspect"), "{work_b}");

    let detail = fixture
        .run_command(offline(&["claude:work-a"]), &["claude:work-a"], &mut log)
        .await;
    assert!(
        detail.success,
        "the detail run failed; see {}",
        log.path.display()
    );
    let text = &detail.stdout;
    for expected in [
        "  Available          unhealthy (401)\n",
        "  Health             unhealthy since ",
        "    why              3 × 401 (authentication_error) over 3m10s, persisting past the 3m \
         window\n",
        "    401s             3 from ",
        "(window 3m, at least 2)\n",
        "    second channel   unavailable via none at ",
        ": no account-page check is available on this proxy host\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }

    let json = fixture.run_command(offline(&["--json"]), &["--json"], &mut log).await;
    assert!(
        json.success,
        "the JSON run failed; see {}",
        log.path.display()
    );
    let list: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON");
    let health = &account_json(&list, "claude:work-a")["health"];
    assert_eq!(health["state"], "unhealthy", "{health}");
    assert_eq!(health["cause"], "persisted", "{health}");
    assert_eq!(health["failures"], 3, "{health}");
    assert_eq!(health["window_ms"], 180_000, "{health}");
    assert_eq!(health["first_failure_at_ms"], first, "{health}");
    assert_eq!(
        health["second_channel"]["outcome"], "unavailable",
        "{health}"
    );
    assert!(
        health["why"]
            .as_str()
            .is_some_and(|why| why.contains("persisting past the 3m window")),
        "{health}"
    );
    let suspect = &account_json(&list, "codex:work-b")["health"];
    assert_eq!(suspect["state"], "suspect", "{suspect}");
    assert_eq!(suspect["failure_class"], "invalid_api_key", "{suspect}");
    // The JSON stays the REST list shape for every other field.
    let _: AccountLimitsList =
        serde_json::from_str(&json.stdout).expect("--json is still the list shape");
    for (label, text) in [
        ("table", &table.stdout),
        ("detail", text),
        ("json", &json.stdout),
    ] {
        assert_no_secret(label, text);
    }
}

/// The store directory of the fixture's registry (where the proxy keeps
/// `account-health.json`).
fn fixture_store(fixture: &Fixture) -> PathBuf {
    CredentialsConfig {
        ah_home_override: Some(fixture.home().to_path_buf()),
        ..CredentialsConfig::default()
    }
    .storage_dir()
    .expect("the store directory")
}

/// `at_ms` as the view prints it: `2026-11-08 09:12 UTC`.
fn utc_clock(at_ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Utc
        .timestamp_millis_opt(at_ms)
        .single()
        .expect("a valid time")
        .format("%Y-%m-%d %H:%M UTC")
        .to_string()
}

/// `ah credentials status` run without a daemon (`AH_DAEMON_INPROC`), which
/// also proves the note and the health come from this host's store.
async fn offline_status(fixture: &Fixture, args: &[&str], log: &mut TestLog) -> Run {
    let mut command = fixture.command(args);
    command.env("AH_DAEMON_INPROC", "1");
    let run = fixture.run_command(command, args, log).await;
    assert!(
        run.success,
        "`status {args:?}` failed; see {}",
        log.path.display()
    );
    run
}

/// `ah credentials note <args>`.
async fn note_command(fixture: &Fixture, args: &[&str], log: &mut TestLog) -> Run {
    let command = fixture.ah_command(&["credentials", "note"], args, None);
    fixture.run_command(command, args, log).await
}

/// RLP-AREQ7, the operator's note (`specs/CLI/credentials.md` § `ah
/// credentials note`): `ah credentials note` sets a note on an account of
/// this host's registry with its time, a new note replaces the old one,
/// `--clear` removes it, text over 500 characters is refused and leaves the
/// note as it was; `ah credentials status` shows it in the single-account
/// view and `--json` as `note` and `note_at_ms`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credentials_note_set_clear_and_shown() {
    let mut log = TestLog::new("credentials_note");
    let fixture = Fixture::new("ah-ort1-n-").await;
    fixture.seed_windows(now_ms()).await;

    // No note yet: nothing is shown.
    let before = offline_status(&fixture, &["claude:work-a"], &mut log).await;
    assert!(
        !before.stdout.contains("Note"),
        "no note yet:\n{}",
        before.stdout
    );

    // Set.
    let started = now_ms();
    let first = "unpaid invoice; owner pays by Nov 10";
    let set = note_command(&fixture, &["claude:work-a", first], &mut log).await;
    assert!(set.success, "setting the note failed: {}", set.stderr);
    let finished = now_ms();
    let detail = offline_status(&fixture, &["claude:work-a"], &mut log).await;
    let note_line = detail
        .stdout
        .lines()
        .find(|line| line.trim_start().starts_with("Note"))
        .unwrap_or_else(|| panic!("no Note line in\n{}", detail.stdout));
    assert!(note_line.contains(first), "{note_line}");
    assert!(
        note_line.contains(&utc_clock(started)) || note_line.contains(&utc_clock(finished)),
        "{note_line}"
    );
    let json = offline_status(&fixture, &["--json"], &mut log).await;
    let list: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON");
    let account = account_json(&list, "claude:work-a");
    assert_eq!(account["note"], first, "{account}");
    let note_at = account["note_at_ms"].as_i64().expect("note_at_ms");
    assert!(
        (started..=finished).contains(&note_at),
        "{note_at} not in {started}..{finished}"
    );
    assert!(
        account_json(&list, "codex:work-b")
            .get("note")
            .is_none_or(serde_json::Value::is_null),
        "the other account has no note"
    );
    let note_of = |stdout: &str| -> serde_json::Value {
        let list: serde_json::Value = serde_json::from_str(stdout).expect("JSON");
        account_json(&list, "claude:work-a").clone()
    };

    // Replace.
    let second = "paid; waiting for the provider";
    let replaced = note_command(&fixture, &["claude:work-a", second], &mut log).await;
    assert!(replaced.success, "replacing failed: {}", replaced.stderr);
    let json = offline_status(&fixture, &["--json"], &mut log).await;
    let account = note_of(&json.stdout);
    assert_eq!(account["note"], second, "{account}");
    assert!(account["note_at_ms"].as_i64().expect("note_at_ms") >= note_at);
    let detail = offline_status(&fixture, &["claude:work-a"], &mut log).await;
    assert!(
        detail.stdout.contains(second) && !detail.stdout.contains(first),
        "{}",
        detail.stdout
    );

    // Over-long text is refused and the note stays.
    let too_long = "x".repeat(501);
    let refused = note_command(&fixture, &["claude:work-a", &too_long], &mut log).await;
    assert!(!refused.success, "501 characters must be refused");
    assert!(
        refused.stderr.contains("500"),
        "the error names the limit: {}",
        refused.stderr
    );
    let exactly = "y".repeat(500);
    let accepted = note_command(&fixture, &["claude:work-a", &exactly], &mut log).await;
    assert!(
        accepted.success,
        "500 characters are allowed: {}",
        accepted.stderr
    );
    let restore = note_command(&fixture, &["claude:work-a", second], &mut log).await;
    assert!(restore.success);
    let refused = note_command(&fixture, &["claude:work-a", &too_long], &mut log).await;
    assert!(!refused.success);
    let json = offline_status(&fixture, &["--json"], &mut log).await;
    assert_eq!(
        note_of(&json.stdout)["note"],
        second,
        "a refused note changes nothing"
    );

    // Misuse: an unknown account, no text, text with --clear.
    let unknown = note_command(&fixture, &["claude:nobody", "text"], &mut log).await;
    assert!(!unknown.success, "an unknown account is an error");
    let no_text = note_command(&fixture, &["claude:work-a"], &mut log).await;
    assert!(!no_text.success, "neither text nor --clear is an error");
    let both = note_command(&fixture, &["claude:work-a", "text", "--clear"], &mut log).await;
    assert!(!both.success, "text with --clear is an error");

    // Clear.
    let cleared = note_command(&fixture, &["claude:work-a", "--clear"], &mut log).await;
    assert!(cleared.success, "clearing failed: {}", cleared.stderr);
    let json = offline_status(&fixture, &["--json"], &mut log).await;
    let account = note_of(&json.stdout);
    assert!(
        account.get("note").is_none_or(serde_json::Value::is_null)
            && account.get("note_at_ms").is_none_or(serde_json::Value::is_null),
        "{account}"
    );
    let detail = offline_status(&fixture, &["claude:work-a"], &mut log).await;
    assert!(
        !detail.stdout.contains("Note") && !detail.stdout.contains(second),
        "{}",
        detail.stdout
    );
    // The views hide a note that has no time, so the saved registry is read
    // too: neither the text nor its time may remain there.
    let saved = ah_credentials::storage::load_registry(&CredentialsConfig {
        ah_home_override: Some(fixture.home().to_path_buf()),
        ..CredentialsConfig::default()
    })
    .await
    .expect("read the fixture registry");
    let saved = saved
        .accounts
        .iter()
        .find(|account| account.name == "work-a" && account.agent == AgentSoftware::Claude)
        .expect("the account is still registered");
    assert_eq!(
        (&saved.note, saved.note_at_ms),
        (&None, None),
        "clearing removes the note from the registry"
    );
    // Clearing a note that is not there is harmless.
    let again = note_command(&fixture, &["claude:work-a", "--clear"], &mut log).await;
    assert!(
        again.success,
        "clearing no note is not an error: {}",
        again.stderr
    );
}

/// RLP-AREQ7 (`specs/CLI/credentials.md` § `ah credentials status`): an
/// account its organization refuses reads "refused by its organization since
/// <time>" in AVAILABLE; the single-account view adds the re-checks (count,
/// the last one's time and outcome, the next one's time) and the note; an
/// episode resolved within the retention reads "refusal resolved <time> by
/// <recheck|verification> after <duration>"; `--json` carries the record's
/// new fields. The health file is written as the proxy writes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_shows_organization_refusal_and_its_resolution() {
    let mut log = TestLog::new("organization_refusal_views");
    let fixture = Fixture::new("ah-ort1-v-").await;
    let now = now_ms();
    fixture.seed_windows(now).await;
    let refused_since = now - 3 * HOUR_MS;
    let last_recheck = now - 30 * MINUTE_MS;
    let next_recheck = now + 30 * MINUTE_MS;
    let resolved_at = now - 2 * HOUR_MS;
    let record = |account: &str, extra: serde_json::Value| {
        let mut record = serde_json::json!({
            "account_id": account,
            "state": "unhealthy",
            "first_failure_at_ms": refused_since,
            "last_failure_at_ms": refused_since,
            "failures": 1,
            "failure_class": "oauth_org_not_allowed",
            "window_ms": 180_000,
            "min_failures": 2,
            "unhealthy_at_ms": refused_since,
            "cause": "organization_refused",
            "refused_since_ms": refused_since,
        });
        record
            .as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        record
    };
    let file = serde_json::json!({
        "format": ah_credentials::account_health::ACCOUNT_HEALTH_FORMAT,
        "written_at_ms": now,
        "accounts": [
            record("claude:work-a", serde_json::json!({
                "rechecks": 2,
                "last_recheck_at_ms": last_recheck,
                "last_recheck_outcome": "refused",
                "last_recheck_detail": "permission_error",
                "next_recheck_at_ms": next_recheck,
            })),
            record("codex:work-b", serde_json::json!({
                "state": "healthy",
                "rechecks": 3,
                "last_recheck_at_ms": resolved_at,
                "last_recheck_outcome": "restored",
                "last_recheck_detail": "200",
                "recovered": { "cause": "recheck", "at_ms": resolved_at },
            })),
        ],
    });
    let store = fixture_store(&fixture);
    std::fs::create_dir_all(&store).expect("the store directory");
    std::fs::write(
        store.join(ah_credentials::account_health::ACCOUNT_HEALTH_FILE),
        serde_json::to_vec_pretty(&file).expect("serialize"),
    )
    .expect("write the health file");
    let noted = note_command(
        &fixture,
        &["claude:work-a", "unpaid invoice; owner pays by Nov 10"],
        &mut log,
    )
    .await;
    assert!(noted.success, "{}", noted.stderr);

    let table = offline_status(&fixture, &[], &mut log).await;
    let work_a = row(&table.stdout, "claude:work-a");
    assert!(
        work_a.contains(&format!(
            "refused by its organization since {}",
            utc_clock(refused_since)
        )),
        "{work_a}"
    );
    assert!(!work_a.contains("unhealthy (401)"), "{work_a}");

    let detail = offline_status(&fixture, &["claude:work-a"], &mut log).await;
    for expected in [
        format!(
            "  Available          refused by its organization since {}\n",
            utc_clock(refused_since)
        ),
        format!(
            "  Health             unhealthy since {}\n",
            utc_clock(refused_since)
        ),
        format!(
            "    re-checks        2, last {} refused (permission_error), next {}\n",
            utc_clock(last_recheck),
            utc_clock(next_recheck)
        ),
        "  Note               unpaid invoice; owner pays by Nov 10".to_string(),
    ] {
        assert!(
            detail.stdout.contains(&expected),
            "missing {expected:?} in\n{}",
            detail.stdout
        );
    }

    let resolved = offline_status(&fixture, &["codex:work-b"], &mut log).await;
    let expected = format!(
        "refusal resolved {} by recheck after 1h",
        utc_clock(resolved_at)
    );
    assert!(
        resolved.stdout.contains(&expected),
        "missing {expected:?} in\n{}",
        resolved.stdout
    );
    assert!(
        !resolved.stdout.contains("refused by its organization since"),
        "{}",
        resolved.stdout
    );

    let json = offline_status(&fixture, &["--json"], &mut log).await;
    let list: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON");
    let health = &account_json(&list, "claude:work-a")["health"];
    assert_eq!(health["state"], "unhealthy", "{health}");
    assert_eq!(health["cause"], "organization_refused", "{health}");
    assert_eq!(health["rechecks"], 2, "{health}");
    assert_eq!(health["last_recheck_at_ms"], last_recheck, "{health}");
    assert_eq!(health["last_recheck_outcome"], "refused", "{health}");
    assert_eq!(
        health["last_recheck_detail"], "permission_error",
        "{health}"
    );
    assert_eq!(health["next_recheck_at_ms"], next_recheck, "{health}");
    assert_eq!(
        account_json(&list, "claude:work-a")["note"],
        "unpaid invoice; owner pays by Nov 10"
    );
    let health = &account_json(&list, "codex:work-b")["health"];
    assert_eq!(health["state"], "healthy", "{health}");
    assert_eq!(health["recovered"]["cause"], "recheck", "{health}");
    for (label, text) in [
        ("table", &table.stdout),
        ("detail", &detail.stdout),
        ("json", &json.stdout),
    ] {
        assert_no_secret(label, text);
    }
}

/// With registry credential files holding marker secrets, the table, the JSON
/// and the watch's NDJSON contain no marker and nothing shaped like the GUI
/// token the command minted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_output_contains_no_secret_bytes() {
    let mut log = TestLog::new("no_secret");
    let fixture = Fixture::new("ah-al4-s-").await;
    let seeded_at = now_ms();
    fixture.seed_windows(seeded_at).await;

    for args in [&[][..], &["--json"][..], &["work-a", "--json"][..]] {
        let run = fixture.run(args, &mut log).await;
        assert!(run.success, "{args:?} failed; see {}", log.path.display());
        for (stream, text) in [("stdout", &run.stdout), ("stderr", &run.stderr)] {
            let label = format!("status {args:?} {stream}");
            assert_no_secret(&label, text);
            assert_no_token_shaped_word(&label, text);
        }
    }

    let mut child = fixture.command(&["--watch", "--json"]).spawn().expect("spawn the watch");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();
    let mut printed = String::new();
    let snapshot = tokio::time::timeout(COMMAND_TIMEOUT, lines.next_line())
        .await
        .expect("the snapshot in time")
        .expect("read")
        .expect("a snapshot line");
    printed.push_str(&snapshot);
    let now = now_ms();
    fixture.record(work_a_5h_reading(seeded_at, now, WindowStatus::Ok, 30.0)).await;
    let update = tokio::time::timeout(EVENT_TIMEOUT, lines.next_line())
        .await
        .expect("the update in time")
        .expect("read")
        .expect("an update line");
    printed.push('\n');
    printed.push_str(&update);
    log.note(&format!("watch output:\n{printed}"));
    let pid = child.id().expect("the watch's pid") as libc::pid_t;
    // SAFETY: `pid` is this test's own child, still running.
    unsafe { libc::kill(pid, libc::SIGINT) };
    let _ = tokio::time::timeout(EVENT_TIMEOUT, child.wait()).await;
    assert!(update.contains("window_updated"), "{update}");
    assert_no_secret("the watch's NDJSON", &printed);
    assert_no_token_shaped_word("the watch's NDJSON", &printed);
}

/// No run leaves a live UI token behind. Each run mints a connection-bound
/// GUI token, and the daemon revokes it when the run's control connection
/// closes: after an ordinary run, and after a watch killed with SIGKILL
/// (which runs no cleanup of its own). The daemon's audit log reports the
/// number of outstanding UI secrets after each revocation, and it is 0 every
/// time; a 12-hour token per run would make it grow by one per run (and a
/// script polling every 10 seconds would reach the daemon's cap of 4096, and
/// lock the WebUI and the GUI out, in about 11 hours).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_leaves_no_live_ui_token_behind() {
    let mut log = TestLog::new("no_token_left");
    let fixture = Fixture::new("ah-al4-k-").await;
    fixture.seed_windows(now_ms()).await;
    let daemon_log = fixture.daemon.log_file();

    for run in 1..=3 {
        let json = fixture.run(&["--json"], &mut log).await;
        assert!(json.success, "run {run} failed; see {}", log.path.display());
        let revoked = wait_for_revocations(&daemon_log, run, &mut log).await;
        assert_eq!(
            outstanding_after(&revoked[run - 1]),
            0,
            "run {run} left a live UI secret: {}",
            revoked[run - 1]
        );
    }

    // A watch killed outright: only the kernel closes its connection.
    let mut child = fixture.command(&["--watch", "--json"]).spawn().expect("spawn the watch");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();
    let snapshot = next_json_line(&mut lines, &mut log).await;
    assert_eq!(snapshot["event"], "snapshot");
    child.start_kill().expect("SIGKILL the watch");
    let _ = tokio::time::timeout(EVENT_TIMEOUT, child.wait()).await;
    let revoked = wait_for_revocations(&daemon_log, 4, &mut log).await;
    assert_eq!(
        outstanding_after(&revoked[3]),
        0,
        "the killed watch left a live UI secret: {}",
        revoked[3]
    );

    let text = std::fs::read_to_string(&daemon_log).expect("read the daemon log");
    let minted = text.lines().filter(|line| line.contains("ui_credential_minted")).count();
    assert_eq!(minted, 4, "one token per run, each revoked");
}

// ---------------------------------------------------------------------------
// AL4b: the display revision
// ---------------------------------------------------------------------------

/// The fields every account of `--json` carried before AL4b. None may be
/// renamed or removed (the WebUI and the Electron app read them).
const AL4_ACCOUNT_FIELDS: [&str; 11] = [
    "account_id",
    "agent",
    "name",
    "limit_provider",
    "plan_tier",
    "signed_in",
    "availability",
    "windows",
    "credentials",
    "collectors",
    "no_limit_source",
];

/// A namespace with the AL4 registry and windows plus the AL4b display
/// accounts, once the daemon has derived every account's credential facts
/// (AL6 runs at daemon start and on every registry change; the command
/// starts the daemon, so the first runs may come before the facts).
async fn display_fixture(prefix: &str, log: &mut TestLog) -> (Fixture, serde_json::Value) {
    let fixture = Fixture::new(prefix).await;
    let now = now_ms();
    seed_display_registry(fixture.home(), now).await;
    fixture.seed_windows(now).await;
    let deadline = tokio::time::Instant::now() + COMMAND_TIMEOUT;
    loop {
        let run = fixture.run(&["--json"], log).await;
        assert!(run.success, "--json failed; see {}", log.path.display());
        let list: serde_json::Value = serde_json::from_str(&run.stdout).expect("JSON");
        let ready = list["accounts"].as_array().is_some_and(|accounts| {
            accounts.len() == 5
                && accounts.iter().all(|account| {
                    account["credentials"].as_array().is_some_and(|facts| !facts.is_empty())
                })
                && accounts.iter().any(|account| {
                    account["account_id"] == "claude:setup-c"
                        && account["credential_summary"]["hard"]["factor_count"] == 2
                })
        });
        if ready {
            return (fixture, list);
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "the daemon never derived the fixture's credential facts; see {}",
                log.path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn account_json<'a>(list: &'a serde_json::Value, account_id: &str) -> &'a serde_json::Value {
    list["accounts"]
        .as_array()
        .and_then(|accounts| accounts.iter().find(|account| account["account_id"] == account_id))
        .unwrap_or_else(|| panic!("no {account_id} in {list}"))
}

/// The real `ah` against a daemon it starts (AL4b): the table has no
/// PROVIDER column, names a differing provider inline, hides PLAN when no
/// account has a tier, prints the credential badge and the SESSION · 2FA badge
/// derived from the real registry and factor sidecars, tells "no data yet"
/// from "no limit source", ends with the footer, and keeps `--provider`
/// working; `--json` keeps every AL4 field and adds `credential_summary`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_table_shows_al4b_badges_and_no_data_yet() {
    let mut log = TestLog::new("al4b_table");
    let (fixture, list) = display_fixture("ah-al4b-t-", &mut log).await;

    let table = fixture.run(&[], &mut log).await;
    assert!(
        table.success,
        "the table run failed; see {}",
        log.path.display()
    );
    let header = table.stdout.lines().next().expect("a header");
    let columns: Vec<&str> = header.split_whitespace().collect();
    assert_eq!(
        columns,
        [
            "ACCOUNT",
            "5H",
            "WEEKLY",
            "OTHER",
            "AVAILABLE",
            "CREDENTIAL",
            "SESSION",
            "·",
            "2FA",
            "AGE"
        ],
        "no PROVIDER, and no PLAN while no account has a tier"
    );

    let setup = row(&table.stdout, "claude:setup-c ");
    assert!(setup.contains("setup token · 355d left"), "{setup}");
    assert!(setup.contains("none · TOTP+passkey"), "{setup}");
    assert!(
        setup.contains("no data yet") && setup.contains('—'),
        "{setup}"
    );
    assert!(!setup.contains("unknown"), "{setup}");
    let key = row(&table.stdout, "claude:ci-key (anthropic-api) ");
    assert!(key.contains("API key · no expiry"), "{key}");
    let web = row(&table.stdout, "grok:web ");
    assert!(web.contains("session · 9d left"), "{web}");
    assert!(web.contains("9d · none"), "{web}");
    // The subscription login: a Claude OAuth access token whose `expiresAt`
    // (epoch milliseconds) is 6h30m ahead.
    let work_a = row(&table.stdout, "claude:work-a ");
    assert!(work_a.contains("OAuth access · 6h left"), "{work_a}");
    assert!(work_a.contains("72% ↺1h"), "{work_a}");
    assert!(
        !work_a.contains("anthropic"),
        "the implied provider is not repeated: {work_a}"
    );
    assert!(
        table
            .stdout
            .lines()
            .last()
            .is_some_and(|line| line.starts_with("— no data yet: run a prompt")),
        "the footer ends the table:\n{}",
        table.stdout
    );
    assert_no_secret("the AL4b table", &table.stdout);
    for marker in DISPLAY_MARKERS {
        assert!(
            !table.stdout.contains(marker),
            "the table printed a stored credential"
        );
    }

    // --json: every AL4 field, unchanged in kind, plus the summary and the
    // account's credentials (`vault_credentials`, decision Q90 of
    // `specs/Vault-Account-Credentials-Operations.md`).
    for account in list["accounts"].as_array().expect("accounts") {
        let object = account.as_object().expect("an account object");
        for field in AL4_ACCOUNT_FIELDS {
            assert!(object.contains_key(field), "{field} in {account}");
        }
        let mut extra: Vec<&String> = object
            .keys()
            .filter(|key| !AL4_ACCOUNT_FIELDS.contains(&key.as_str()))
            .collect();
        extra.sort_unstable();
        // AL31 adds the plan read by the subscription model, for an account
        // whose limit provider has a modelled subscription family
        // (`ah_subscriptions::account_plan`; here only the Grok account's
        // `xai`) and for no other.
        assert_eq!(
            object.contains_key("subscription"),
            account["limit_provider"] == "xai",
            "subscription in {account}"
        );
        extra.retain(|key| key.as_str() != "subscription");
        // AL48 adds the 5-hour limit and the renamed plan tier, served for
        // `anthropic` accounts and no other.
        for field in ["five_hour_limit", "plan"] {
            assert_eq!(
                object.contains_key(field),
                account["limit_provider"] == "anthropic",
                "{field} in {account}"
            );
        }
        extra.retain(|key| !matches!(key.as_str(), "five_hour_limit" | "plan"));
        // AL28 adds the pacing (the dashboard's default order) and the
        // registry account's creation time; AL44 the ETA to each limit;
        // ASC3 the account's standing record (`specs/Account-Onboarding.md`
        // § Shown), for every account of this host's registry.
        assert_eq!(
            extra,
            [
                "created_at_ms",
                "credential_summary",
                "limit_eta",
                "pacing",
                "standing",
                "vault_credentials"
            ],
            "only additions: {account}"
        );
        assert!(
            account["vault_credentials"].as_array().is_some_and(|credentials| credentials
                .iter()
                .all(|credential| credential["in_vault"] == false
                    && credential["secret_here"] == true)),
            "a login of this device not yet in the vault: {account}"
        );
        assert!(account["no_limit_source"].is_boolean());
        assert!(account["limit_provider"].is_string());
    }
    let parsed: AccountLimitsList =
        serde_json::from_value(list.clone()).expect("--json is still the REST list shape");
    assert_eq!(parsed.accounts.len(), 5);
    let setup = account_json(&list, "claude:setup-c");
    assert_eq!(
        setup["credential_summary"]["agent_credential"]["kind"],
        "setup_token"
    );
    assert_eq!(
        setup["credential_summary"]["agent_credential"]["label"],
        "setup token"
    );
    assert_eq!(
        setup["credential_summary"]["hard"]["factor_kinds"],
        serde_json::json!(["totp", "passkey"])
    );
    assert_eq!(setup["credential_summary"]["soft"]["present"], false);
    assert_eq!(setup["no_limit_source"], false);
    let key = account_json(&list, "claude:ci-key");
    assert_eq!(key["limit_provider"], "anthropic-api");
    assert_eq!(
        key["credential_summary"]["agent_credential"]["kind"],
        "api_key"
    );
    let web = account_json(&list, "grok:web");
    assert_eq!(
        web["credential_summary"]["agent_credential"]["kind"],
        "browser_session"
    );
    assert_eq!(web["credential_summary"]["soft"]["present"], true);
    assert!(web["credential_summary"]["soft"]["expires_at_ms"].is_i64());
    let work_a = account_json(&list, "claude:work-a");
    assert_eq!(
        work_a["credential_summary"]["agent_credential"]["kind"],
        "oauth"
    );
    let json_text = serde_json::to_string(&list).expect("encode");
    assert_no_secret("the AL4b JSON", &json_text);

    // --provider still filters on the limit provider, in the table and JSON.
    let api = fixture.run(&["--provider", "anthropic-api"], &mut log).await;
    assert!(api.success, "--provider failed; see {}", log.path.display());
    let rows: Vec<&str> =
        api.stdout.lines().skip(1).filter(|line| !line.starts_with('—')).collect();
    assert_eq!(rows.len(), 1, "{}", api.stdout);
    assert!(
        rows[0].starts_with("claude:ci-key (anthropic-api) "),
        "{}",
        api.stdout
    );
    let chatgpt = fixture.run(&["--provider", "openai-chatgpt", "--json"], &mut log).await;
    let chatgpt: AccountLimitsList = serde_json::from_str(&chatgpt.stdout).expect("JSON");
    let ids: Vec<&str> =
        chatgpt.accounts.iter().map(|account| account.account_id.as_str()).collect();
    assert_eq!(ids, ["codex:work-b"]);

    log.note(&format!("AL4B SAMPLE TABLE\n{}", table.stdout));
}

/// `ah credentials status <account>` prints the single-account view: the
/// agent credential's kind and expiries, the soft session, the hard factors
/// by kind and label, the plan, and the windows or "no data yet".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_status_single_account_view_breaks_down_credentials() {
    let mut log = TestLog::new("al4b_detail");
    let (fixture, _) = display_fixture("ah-al4b-d-", &mut log).await;

    let setup = fixture.run(&["setup-c"], &mut log).await;
    assert!(
        setup.success,
        "the setup-c view failed; see {}",
        log.path.display()
    );
    let text = &setup.stdout;
    assert!(text.starts_with("claude:setup-c\n"), "{text}");
    for line in [
        "  Limit provider     anthropic\n",
        "  Plan               not reported yet\n",
        "  Available          no data yet\n",
        "  Agent credential   setup token · 355d left\n",
        "    kind             setup token (long-lived-issued-token)\n",
        "    access token     -\n",
        "  Soft credential    no browser session\n",
        "  Hard credentials   TOTP+passkey enrolled\n",
        "    passkey          \"desk-key\", enrolled 2026-09-01\n",
        "    TOTP             \"phone\", enrolled 2026-09-01\n",
        "  Windows            no data yet\n",
    ] {
        assert!(text.contains(line), "{line:?} in\n{text}");
    }
    assert!(text.contains("    issued token     in 355d"), "{text}");
    assert!(text.contains("— no data yet: run a prompt"), "{text}");
    assert!(!text.contains("ACCOUNT "), "not the table: {text}");

    let web = fixture.run(&["grok:web"], &mut log).await;
    assert!(
        web.success,
        "the grok:web view failed; see {}",
        log.path.display()
    );
    assert!(
        web.stdout.contains("  Agent credential   session · 9d left\n"),
        "{}",
        web.stdout
    );
    assert!(
        web.stdout.contains("  Soft credential    browser session, expires in 9d"),
        "{}",
        web.stdout
    );
    assert!(
        web.stdout.contains("  Hard credentials   none enrolled\n"),
        "{}",
        web.stdout
    );

    let work_a = fixture.run(&["claude:work-a"], &mut log).await;
    assert!(work_a.success);
    assert!(
        work_a.stdout.contains("  Agent credential   OAuth access · 6h left\n")
            && work_a.stdout.contains("    access token     in 6h"),
        "{}",
        work_a.stdout
    );
    assert!(
        work_a.stdout.contains("    refresh token    not stated\n"),
        "{}",
        work_a.stdout
    );
    assert!(
        work_a.stdout.contains("    5h               72% ↺1h"),
        "{}",
        work_a.stdout
    );

    // --json with ACCOUNT stays the list shape.
    let json = fixture.run(&["setup-c", "--json"], &mut log).await;
    let one: AccountLimitsList = serde_json::from_str(&json.stdout).expect("JSON");
    assert_eq!(one.accounts.len(), 1);
    assert!(one.accounts[0].credential_summary.is_some());

    for run in [&setup, &web, &work_a, &json] {
        assert_no_secret("the single-account view", &run.stdout);
        assert_no_secret("the single-account view's stderr", &run.stderr);
        for marker in DISPLAY_MARKERS {
            assert!(!run.stdout.contains(marker), "printed a stored credential");
        }
    }
    log.note(&format!(
        "AL4B SAMPLE DETAIL\n{}\n{}\n{}",
        setup.stdout, web.stdout, work_a.stdout
    ));
}

/// The daemon log's `ui_credential_revoked` audit lines, once there are at
/// least `count`.
async fn wait_for_revocations(path: &Path, count: usize, log: &mut TestLog) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + EVENT_TIMEOUT;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let revoked: Vec<String> = text
            .lines()
            .filter(|line| line.contains("ui_credential_revoked"))
            .map(str::to_string)
            .collect();
        if revoked.len() >= count {
            return revoked;
        }
        if tokio::time::Instant::now() >= deadline {
            log.note(&format!("daemon log:\n{text}"));
            panic!(
                "{} of {count} revocations in the daemon log; see {}",
                revoked.len(),
                log.path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The `outstanding` field of a `ui_credential_revoked` audit line, in either
/// of the log's formats (`outstanding=0` or `"outstanding":0`), with or
/// without the ANSI styling the log's text format puts around `=`.
fn outstanding_after(line: &str) -> u64 {
    let at = line.find("outstanding").unwrap_or_else(|| panic!("no count in {line}"));
    let rest = &line[at + "outstanding".len()..];
    let mut chars = rest.chars().peekable();
    let mut value = String::new();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Skip a CSI sequence: ESC [ parameters final-byte.
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else if c.is_ascii_digit() {
            value.push(c);
            while let Some(c) = chars.next_if(char::is_ascii_digit) {
                value.push(c);
            }
            break;
        } else if !matches!(c, '=' | '"' | ':' | ' ') {
            break;
        }
    }
    value.parse().unwrap_or_else(|_| panic!("no count in {line:?}"))
}

/// The watch's next stdout line, parsed as one JSON object.
async fn next_json_line(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    log: &mut TestLog,
) -> serde_json::Value {
    let line = tokio::time::timeout(COMMAND_TIMEOUT, lines.next_line())
        .await
        .expect("the watch printed its next line in time")
        .expect("read the watch's stdout")
        .expect("the watch is still running");
    log.note(&format!("watch line: {line}"));
    serde_json::from_str(&line).expect("each line is one JSON object")
}

/// The note, as the command prints it.
fn status_note() -> &'static str {
    "daemon not running; showing stored observations"
}

// ---------------------------------------------------------------------------
// Manual refresh (milestone AL11)
// ---------------------------------------------------------------------------

/// `ah-cred-test-server` as `api.anthropic.com`, on loopback: the provider
/// the daemon's Anthropic usage collector calls in the refresh test (no real
/// accounts in CI, external determinism, blast radius on the operator's
/// accounts). Its answer is the fixture body with resets moved into the
/// future, so the windows are current.
struct UsageProvider {
    state: ah_cred_test_server::AppState,
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl UsageProvider {
    async fn start() -> Self {
        let state =
            ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
        let (address, task) = ah_cred_test_server::serve(
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            state.clone(),
        )
        .await
        .expect("serve the usage fixture");
        let mut body = ah_cred_test_server::usage::anthropic_usage_body();
        let in_two_hours = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
        let in_three_days = (chrono::Utc::now() + chrono::Duration::days(3)).to_rfc3339();
        body["five_hour"]["resets_at"] = in_two_hours.into();
        for key in ["seven_day", "seven_day_opus", "seven_day_sonnet"] {
            body[key]["resets_at"] = in_three_days.clone().into();
        }
        // ChatGPT (AL12b): the windows' Unix-second resets, likewise moved.
        let mut chatgpt = ah_cred_test_server::usage::chatgpt_usage_body();
        let seconds_from_now =
            |hours: i64| (chrono::Utc::now() + chrono::Duration::hours(hours)).timestamp();
        chatgpt["rate_limit"]["primary_window"]["reset_at"] = seconds_from_now(2).into();
        chatgpt["rate_limit"]["secondary_window"]["reset_at"] = seconds_from_now(72).into();
        chatgpt["additional_rate_limits"][0]["rate_limit"]["primary_window"]["reset_at"] =
            seconds_from_now(3).into();
        // Gemini (AL12b): every bucket resets a day from now.
        let mut gemini = ah_cred_test_server::usage::gemini_quota_body();
        let in_a_day = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
        for bucket in gemini["buckets"].as_array_mut().expect("the fixture's buckets") {
            bucket["resetTime"] = in_a_day.clone().into();
        }
        // Copilot (AL14): the quota renews on the first of next month.
        let mut copilot = ah_cred_test_server::usage::copilot_user_body();
        let today = chrono::Utc::now().date_naive();
        let next_month = chrono::Datelike::with_day(&today, 1)
            .and_then(|first| first.checked_add_months(chrono::Months::new(1)))
            .expect("the first of next month");
        copilot["quota_reset_date"] = next_month.format("%Y-%m-%d").to_string().into();
        // Z.ai (AL20): the five-hour window resets in two hours, the weekly
        // one in three days (a reset further ahead than its window is drift),
        // the MCP quota in three weeks; Unix milliseconds.
        let mut zai = ah_cred_test_server::usage::zai_quota_limit_body();
        let ms_from_now =
            |hours: i64| (chrono::Utc::now() + chrono::Duration::hours(hours)).timestamp_millis();
        for (index, hours) in [2, 72, 21 * 24].into_iter().enumerate() {
            zai["data"]["limits"][index]["nextResetTime"] = ms_from_now(hours).into();
        }
        use ah_cred_test_server::usage::{UsageFixture, UsageReply, UsageScript};
        state.set_usage_script(
            UsageScript::default()
                .with(UsageFixture::Anthropic, UsageReply::json(body))
                .with(UsageFixture::Chatgpt, UsageReply::json(chatgpt))
                .with(UsageFixture::Gemini, UsageReply::json(gemini))
                .with(UsageFixture::Copilot, UsageReply::json(copilot))
                .with(UsageFixture::Zai, UsageReply::json(zai)),
        );
        Self {
            state,
            url: format!("http://{address}"),
            task,
        }
    }

    fn calls(&self) -> u64 {
        self.calls_of("anthropic")
    }

    /// The calls counted under `key` (a usage fixture or a token endpoint).
    fn calls_of(&self, key: &str) -> u64 {
        self.state.usage_calls().get(key).copied().unwrap_or(0)
    }
}

impl Drop for UsageProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// `refresh-usage <account>` triggers one manual refresh through the daemon it
/// starts, with `refresh-enabled` off (no configuration sets it), and returns
/// (`--once` accepted and ignored): the provider is called once and the table
/// shows the provider's windows with AGE "api". `status --refresh` then
/// prints the refreshed windows for every account, and says plainly that the
/// Codex account, whose login names no ChatGPT account id, has no refresh
/// source instead of failing (AL12b: the ChatGPT collector needs the id).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_refresh_usage_alias_runs_one_manual_pass() {
    let mut log = TestLog::new("refresh_usage_alias");
    let provider = UsageProvider::start().await;
    let fixture = Fixture::new("ah-al11-r-").await;
    // These tests count the manual refresh's calls exactly; the staleness
    // trigger (AL25) of the daemon the command starts would add its own.
    fixture.without_auto_refresh();
    let alias_args = ["work-a", "--once", "--timeout-seconds", "90"];
    let alias = fixture
        .run_command(
            fixture.ah_command(
                &["credentials", "refresh-usage"],
                &alias_args,
                Some(&provider.url),
            ),
            &alias_args,
            &mut log,
        )
        .await;
    assert!(
        alias.success,
        "refresh-usage failed; see {}",
        log.path.display()
    );
    assert_eq!(provider.calls(), 1, "one manual refresh, one provider call");
    assert!(
        alias.stderr.contains("refresh claude:work-a: refreshed from the provider API"),
        "the refresh is reported: {}",
        alias.stderr
    );
    // One ACCOUNT prints the single-account view: each window with its
    // source and age.
    let view = &alias.stdout;
    assert!(
        view.contains("31% ↺"),
        "the provider's 5-hour reading: {view}"
    );
    assert!(
        view.contains("58% ↺"),
        "the provider's weekly reading: {view}"
    );
    assert!(
        view.contains("(api, "),
        "the windows come from the API: {view}"
    );
    assert!(
        !alias.stdout.contains("codex:work-b"),
        "the alias refreshed and showed only the named account"
    );

    // The operator's command: the table, AGE "api".
    let table_args = ["--refresh", "--provider", "anthropic"];
    let table = fixture
        .run_command(
            fixture.ah_command(&["credentials", "status"], &table_args, Some(&provider.url)),
            &table_args,
            &mut log,
        )
        .await;
    assert!(
        table.success,
        "status --refresh --provider anthropic failed; see {}",
        log.path.display()
    );
    assert_eq!(provider.calls(), 2, "refreshed again");
    let work_a = row(&table.stdout, "claude:work-a");
    assert!(work_a.contains("31% ↺"), "5H: {work_a}");
    assert!(work_a.contains("58% ↺"), "WEEKLY: {work_a}");
    assert!(
        work_a.trim_end().ends_with(" api"),
        "AGE reads api: {work_a}"
    );
    assert!(
        !table.stdout.contains("codex:work-b"),
        "--provider narrows the refresh and the table"
    );

    let refresh_args = ["--refresh", "--json", "--timeout-seconds", "90"];
    let all = fixture
        .run_command(
            fixture.ah_command(
                &["credentials", "status"],
                &refresh_args,
                Some(&provider.url),
            ),
            &refresh_args,
            &mut log,
        )
        .await;
    assert!(
        all.success,
        "status --refresh failed; see {}",
        log.path.display()
    );
    assert_eq!(
        provider.calls(),
        3,
        "the Claude account was refreshed again"
    );
    assert!(
        all.stderr.contains(
            "refresh codex:work-b: no refresh source: the usage API needs the ChatGPT account id"
        ),
        "an account without a collector is reported, not an error: {}",
        all.stderr
    );
    assert_eq!(
        provider.calls_of("chatgpt"),
        0,
        "a login without its ChatGPT account id is never called"
    );
    let list: AccountLimitsList =
        serde_json::from_str(&all.stdout).expect("--json prints the list alone on stdout");
    let work_a = list
        .accounts
        .iter()
        .find(|account| account.account_id == "claude:work-a")
        .expect("claude:work-a is listed");
    let five_hour = work_a
        .windows
        .iter()
        .find(|window| window.window_kind == "rolling_5h")
        .expect("a 5-hour window");
    assert_eq!(five_hour.source, "provider_api");
    assert_eq!(five_hour.used_percent, Some(31.0));
    assert!(
        work_a
            .windows
            .iter()
            .any(|window| window.window_kind == "weekly" && window.scope == "opus"),
        "the per-model weekly window"
    );

    // Unattended refresh stays off: no further call over a few ticks' worth
    // of the scheduler's polling.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(provider.calls(), 3, "no unattended call");
    for run in [&alias, &table, &all] {
        assert_no_secret("refresh", &run.stdout);
        assert_no_secret("refresh", &run.stderr);
        assert_no_token_shaped_word("refresh", &run.stdout);
    }
}

/// Marker "secrets" of the AL12b accounts: each starts as the real kind does
/// (a JWT's `eyJ`, Google's `ya29.`, an OpenAI key's `sk-`), so that the
/// operator's leak count below would catch a leaked one.
const AL12B_MARKERS: [&str; 4] = [
    "eyJAL12BMARKER-codex-work-c-access-7a1c",
    "eyJAL12BMARKER-codex-work-c-refresh-1b2d",
    "ya29.AL12BMARKER-gemini-work-g-access-3e4f",
    "1//AL12BMARKER-gemini-work-g-refresh-5a6b",
];

/// Adds the AL12b accounts to the namespace's registry: `codex:work-c`, a
/// ChatGPT login that stores its account id, and `gemini:work-g`, a Gemini
/// CLI OAuth login (`oauth_creds.json`) whose access token is valid for an
/// hour. Both hold a refresh token, which nothing may use.
async fn seed_al12b_registry(home: &Path) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&credentials)
        .await
        .expect("read the fixture registry");
    let codex = Account::new("work-c".to_string(), AgentSoftware::Codex);
    let gemini = Account::new("work-g".to_string(), AgentSoftware::Gemini);
    registry.add_account(codex.clone());
    registry.add_account(gemini.clone());
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");
    let files = [
        (
            &codex,
            serde_json::json!({ "auth_mode": "chatgpt", "tokens": {
                "access_token": AL12B_MARKERS[0],
                "refresh_token": AL12B_MARKERS[1],
                "account_id": "acct-fixture-al12b-c"
            }}),
        ),
        (
            &gemini,
            serde_json::json!({ "oauth_creds.json": {
                "access_token": AL12B_MARKERS[2],
                "refresh_token": AL12B_MARKERS[3],
                "token_type": "Bearer",
                "expiry_date": now_ms() + HOUR_MS
            }}),
        ),
    ];
    for (account, data) in files {
        ah_credentials::storage::write_account_credentials(
            &credentials,
            account,
            &data,
            None,
            None,
        )
        .await
        .expect("write fixture credentials");
    }
}

/// The operator's leak count (`ah credentials status --json | grep -ciE
/// 'bearer|sk-|ya29|eyJ'`), plus `gho_`, the prefix of the GitHub OAuth token
/// an OpenCode Copilot login stores (AL14): lines matching any of the
/// shapes, case-blind.
fn leak_count(text: &str) -> usize {
    text.lines()
        .filter(|line| {
            let line = line.to_ascii_lowercase();
            ["bearer", "sk-", "ya29", "eyj", "gho_"]
                .iter()
                .any(|shape| line.contains(shape))
        })
        .count()
}

/// Milestone AL12b: the operator's commands against the daemon they start,
/// with the ChatGPT and Code Assist collectors pointed at the fixture
/// provider. `status --refresh --provider openai-chatgpt` calls
/// `wham/usage` once for the login that names its account id (and says why
/// the one that does not has no refresh source), and the table shows the
/// provider's windows with AGE "api" and the plan; `--provider
/// google-code-assist` calls `loadCodeAssist` then `retrieveUserQuota` and
/// lists the buckets as `provider_api` windows with the Code Assist tier as
/// the plan. No token endpoint is called, the retired cookie `GET` is never
/// issued, and the JSON passes the operator's leak count.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_manual_refresh_reaches_the_chatgpt_and_gemini_fixtures() {
    let mut log = TestLog::new("manual_refresh_chatgpt_and_gemini");
    let provider = UsageProvider::start().await;
    let fixture = Fixture::new("ah-al12b-r-").await;
    // These tests count the manual refresh's calls exactly; the staleness
    // trigger (AL25) of the daemon the command starts would add its own.
    fixture.without_auto_refresh();
    seed_al12b_registry(fixture.home()).await;

    let chatgpt_args = [
        "--refresh",
        "--provider",
        "openai-chatgpt",
        "--timeout-seconds",
        "90",
    ];
    let chatgpt = fixture
        .run_command(
            fixture.ah_command(
                &["credentials", "status"],
                &chatgpt_args,
                Some(&provider.url),
            ),
            &chatgpt_args,
            &mut log,
        )
        .await;
    assert!(
        chatgpt.success,
        "status --refresh --provider openai-chatgpt failed; see {}",
        log.path.display()
    );
    assert_eq!(provider.calls_of("chatgpt"), 1, "one wham/usage call");
    assert!(
        chatgpt.stderr.contains("refresh codex:work-c: refreshed from the provider API"),
        "the ChatGPT login is refreshed: {}",
        chatgpt.stderr
    );
    assert!(
        chatgpt.stderr.contains(
            "refresh codex:work-b: no refresh source: the usage API needs the ChatGPT account id"
        ),
        "the login without an account id is explained: {}",
        chatgpt.stderr
    );
    let work_c = row(&chatgpt.stdout, "codex:work-c");
    assert!(work_c.contains("23% ↺"), "5H: {work_c}");
    assert!(work_c.contains("47% ↺"), "WEEKLY: {work_c}");
    assert!(work_c.contains("pro"), "PLAN: {work_c}");
    assert!(
        work_c.trim_end().ends_with(" api"),
        "AGE reads api: {work_c}"
    );

    let gemini_args = [
        "--refresh",
        "--provider",
        "google-code-assist",
        "--json",
        "--timeout-seconds",
        "90",
    ];
    let gemini = fixture
        .run_command(
            fixture.ah_command(
                &["credentials", "status"],
                &gemini_args,
                Some(&provider.url),
            ),
            &gemini_args,
            &mut log,
        )
        .await;
    assert!(
        gemini.success,
        "status --refresh --provider google-code-assist failed; see {}",
        log.path.display()
    );
    assert_eq!(provider.calls_of("gemini_load_code_assist"), 1);
    assert_eq!(provider.calls_of("gemini"), 1, "one retrieveUserQuota call");
    assert!(
        gemini.stderr.contains("refresh gemini:work-g: refreshed from the provider API"),
        "the Gemini login is refreshed: {}",
        gemini.stderr
    );
    let list: AccountLimitsList =
        serde_json::from_str(&gemini.stdout).expect("--json prints the list alone on stdout");
    let work_g = list
        .accounts
        .iter()
        .find(|account| account.account_id == "gemini:work-g")
        .expect("gemini:work-g is listed");
    assert_eq!(work_g.limit_provider, "google-code-assist");
    assert_eq!(work_g.plan_tier.as_deref(), Some("standard-tier"));
    let pro = work_g
        .windows
        .iter()
        .find(|window| window.scope == "gemini-2.5-pro/REQUESTS")
        .expect("the gemini-2.5-pro bucket");
    assert_eq!(pro.source, "provider_api");
    let used = pro.used_percent.expect("a used percentage");
    assert!((used - 20.0).abs() < 1e-9, "(1 - 0.8) * 100: {used}");
    assert!(
        list.accounts
            .iter()
            .all(|account| account.limit_provider == "google-code-assist"),
        "--provider narrows the list"
    );

    // The whole list, as the operator's leak count reads it.
    let all_args = ["--json"];
    let all = fixture
        .run_command(
            fixture.ah_command(&["credentials", "status"], &all_args, Some(&provider.url)),
            &all_args,
            &mut log,
        )
        .await;
    assert!(
        all.success,
        "status --json failed; see {}",
        log.path.display()
    );
    let list: AccountLimitsList = serde_json::from_str(&all.stdout).expect("the list");
    let work_c = list
        .accounts
        .iter()
        .find(|account| account.account_id == "codex:work-c")
        .expect("codex:work-c is listed");
    assert_eq!(
        work_c.plan_tier.as_deref(),
        Some("pro"),
        "ChatGPT's plan_type"
    );
    assert_eq!(leak_count(&all.stdout), 0, "the operator's leak count");

    for key in [
        ah_cred_test_server::usage::OPENAI_OAUTH_TOKEN_CALLS,
        ah_cred_test_server::usage::GOOGLE_OAUTH_TOKEN_CALLS,
        ah_cred_test_server::usage::ANTHROPIC_OAUTH_TOKEN_CALLS,
        ah_cred_test_server::usage::GEMINI_QUOTA_GET_CALLS,
    ] {
        assert_eq!(provider.calls_of(key), 0, "no call counted under {key}");
    }
    for run in [&chatgpt, &gemini, &all] {
        for marker in AL12B_MARKERS {
            assert!(
                !run.stdout.contains(marker),
                "a stored credential was printed"
            );
            assert!(
                !run.stderr.contains(marker),
                "a stored credential was printed"
            );
        }
        assert!(
            !run.stdout.contains("AL12BMARKER"),
            "part of a credential was printed"
        );
        assert_no_token_shaped_word("al12b refresh", &run.stdout);
    }
}

/// The invented credentials of the AL14 accounts: an OpenCode GitHub Copilot
/// login's `gho_` token and an OpenCode OpenRouter key. The key's `sk-`
/// prefix is one the operator's leak count catches; the GitHub token is
/// searched for by name.
const AL14_MARKERS: [&str; 2] = [
    "gho_AL14MARKER-opencode-work-p-token-4b8d",
    "sk-or-v1-AL14MARKER-opencode-work-r-key-9e2a",
];

/// Adds the AL14 accounts to the namespace's registry, both OpenCode (the
/// agent whose stored credentials the registry holds for these providers):
/// `opencode:work-p`, OpenCode's GitHub Copilot login (`auth.json`
/// `github-copilot`), and `opencode:work-r`, an OpenRouter key.
async fn seed_al14_registry(home: &Path) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&credentials)
        .await
        .expect("read the fixture registry");
    let copilot = Account::new("work-p".to_string(), AgentSoftware::Opencode);
    let openrouter = Account::new("work-r".to_string(), AgentSoftware::Opencode);
    registry.add_account(copilot.clone());
    registry.add_account(openrouter.clone());
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");
    let files = [
        (
            &copilot,
            serde_json::json!({ "github-copilot": {
                "type": "oauth", "refresh": AL14_MARKERS[0], "access": AL14_MARKERS[0],
                "expires": 0
            }}),
        ),
        (
            &openrouter,
            serde_json::json!({ "openrouter": { "type": "api", "key": AL14_MARKERS[1] } }),
        ),
    ];
    for (account, data) in files {
        ah_credentials::storage::write_account_credentials(
            &credentials,
            account,
            &data,
            None,
            None,
        )
        .await
        .expect("write fixture credentials");
    }
}

/// Milestone AL14: the operator's commands against the daemon they start,
/// with the Copilot and OpenRouter collectors pointed at the fixture
/// provider. Before its first window an OpenCode account's row names no
/// limit provider (the registry does not say which provider an OpenCode
/// credential serves), so the first refresh selects the accounts by agent:
/// `status --refresh --agent opencode` calls `/copilot_internal/user` and
/// `/api/v1/key` once each. Then `--provider github-copilot` lists the
/// monthly quota windows as `provider_api` with the Copilot plan, and
/// `--refresh --provider openrouter` refreshes the key again (its row now
/// names the provider) and lists the credits, spend and free-request
/// windows. Neither the Copilot token exchange nor any token endpoint is
/// called, and no output carries a stored credential or fails the
/// operator's leak count.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_manual_refresh_reaches_the_copilot_and_openrouter_fixtures() {
    let mut log = TestLog::new("manual_refresh_copilot_and_openrouter");
    let provider = UsageProvider::start().await;
    let fixture = Fixture::new("ah-al14-r-").await;
    // These tests count the manual refresh's calls exactly; the staleness
    // trigger (AL25) of the daemon the command starts would add its own.
    fixture.without_auto_refresh();
    seed_al14_registry(fixture.home()).await;
    let command = |args: &'static [&'static str]| {
        fixture.ah_command(&["credentials", "status"], args, Some(&provider.url))
    };

    const FIRST_ARGS: &[&str] = &[
        "--refresh",
        "--agent",
        "opencode",
        "--timeout-seconds",
        "90",
    ];
    let first = fixture.run_command(command(FIRST_ARGS), FIRST_ARGS, &mut log).await;
    assert!(
        first.success,
        "status --refresh --agent opencode failed; see {}",
        log.path.display()
    );
    assert_eq!(
        provider.calls_of("copilot"),
        1,
        "one copilot_internal/user call"
    );
    assert_eq!(provider.calls_of("openrouter"), 1, "one /api/v1/key call");
    for account in ["opencode:work-p", "opencode:work-r"] {
        assert!(
            first.stderr.contains(&format!(
                "refresh {account}: refreshed from the provider API"
            )),
            "{account} is refreshed: {}",
            first.stderr
        );
    }

    const COPILOT_ARGS: &[&str] = &["--provider", "github-copilot", "--json"];
    let copilot = fixture.run_command(command(COPILOT_ARGS), COPILOT_ARGS, &mut log).await;
    assert!(
        copilot.success,
        "status --provider github-copilot failed; see {}",
        log.path.display()
    );
    let list: AccountLimitsList =
        serde_json::from_str(&copilot.stdout).expect("--json prints the list alone on stdout");
    assert_eq!(list.accounts.len(), 1, "--provider narrows the list");
    let work_p = &list.accounts[0];
    assert_eq!(work_p.account_id, "opencode:work-p");
    assert_eq!(work_p.limit_provider, "github-copilot");
    assert!(!work_p.no_limit_source);
    assert_eq!(work_p.plan_tier.as_deref(), Some("individual"));
    let premium = work_p
        .windows
        .iter()
        .find(|window| window.scope == "premium_interactions")
        .expect("the premium-request window");
    assert_eq!(premium.window_kind, "monthly");
    assert_eq!(premium.source, "provider_api");
    assert_eq!(premium.used_percent, Some(28.0));
    assert_eq!(premium.limit_value, Some(300.0));
    for scope in ["chat", "completions"] {
        let window = work_p
            .windows
            .iter()
            .find(|window| window.scope == scope)
            .unwrap_or_else(|| panic!("the {scope} window"));
        assert_eq!(window.status, "ok", "{scope} is unlimited");
        assert_eq!(window.used_percent, None, "{scope}");
    }

    const OPENROUTER_ARGS: &[&str] = &[
        "--refresh",
        "--provider",
        "openrouter",
        "--json",
        "--timeout-seconds",
        "90",
    ];
    let openrouter = fixture.run_command(command(OPENROUTER_ARGS), OPENROUTER_ARGS, &mut log).await;
    assert!(
        openrouter.success,
        "status --refresh --provider openrouter failed; see {}",
        log.path.display()
    );
    assert_eq!(
        provider.calls_of("openrouter"),
        2,
        "a second /api/v1/key call"
    );
    assert_eq!(
        provider.calls_of("copilot"),
        1,
        "--provider narrows the refresh"
    );
    let list: AccountLimitsList = serde_json::from_str(&openrouter.stdout).expect("the list");
    assert_eq!(list.accounts.len(), 1, "--provider narrows the list");
    let work_r = &list.accounts[0];
    assert_eq!(work_r.account_id, "opencode:work-r");
    assert_eq!(work_r.limit_provider, "openrouter");
    let kinds: std::collections::BTreeSet<(String, String)> = work_r
        .windows
        .iter()
        .map(|window| (window.window_kind.clone(), window.scope.clone()))
        .collect();
    for (kind, scope) in [
        ("credits", ""),
        ("daily", ""),
        ("weekly", ""),
        ("monthly", ""),
        ("daily", "free_requests"),
    ] {
        assert!(
            kinds.contains(&(kind.to_string(), scope.to_string())),
            "{kind}/{scope} in {kinds:?}"
        );
    }
    let credits = work_r
        .windows
        .iter()
        .find(|window| window.window_kind == "credits")
        .expect("the credits window");
    assert_eq!(credits.limit_value, Some(15.0));
    assert_eq!(credits.unit.as_deref(), Some("credits"));
    assert_eq!(credits.source, "provider_api");

    let all_args = ["--json"];
    let all = fixture
        .run_command(
            fixture.ah_command(&["credentials", "status"], &all_args, Some(&provider.url)),
            &all_args,
            &mut log,
        )
        .await;
    assert!(
        all.success,
        "status --json failed; see {}",
        log.path.display()
    );
    assert_eq!(leak_count(&all.stdout), 0, "the operator's leak count");

    for key in [
        ah_cred_test_server::usage::GITHUB_COPILOT_TOKEN_CALLS,
        ah_cred_test_server::usage::GITHUB_OAUTH_TOKEN_CALLS,
        ah_cred_test_server::usage::OPENAI_OAUTH_TOKEN_CALLS,
        ah_cred_test_server::usage::ANTHROPIC_OAUTH_TOKEN_CALLS,
    ] {
        assert_eq!(provider.calls_of(key), 0, "no call counted under {key}");
    }
    for run in [&first, &copilot, &openrouter, &all] {
        for marker in AL14_MARKERS {
            assert!(
                !run.stdout.contains(marker),
                "a stored credential was printed"
            );
            assert!(
                !run.stderr.contains(marker),
                "a stored credential was printed"
            );
        }
        assert!(
            !run.stdout.contains("AL14MARKER") && !run.stderr.contains("AL14MARKER"),
            "part of a credential was printed"
        );
        assert_no_token_shaped_word("al14 refresh", &run.stdout);
    }
}

/// The invented keys of the AL20 accounts: an OpenCode DeepSeek, Kimi and
/// Z.ai Coding Plan key. The `sk-` prefixes are ones the operator's leak
/// count catches; every key is also searched for by its marker.
const AL20_MARKERS: [&str; 3] = [
    "sk-AL20MARKER-opencode-work-d-key-1a2b",
    "sk-AL20MARKER-opencode-work-k-key-3c4d",
    "AL20MARKER-opencode-work-z-key-5e6f",
];

/// Adds the AL20 accounts to the namespace's registry, all OpenCode:
/// `opencode:work-d` (`auth.json` `deepseek`), `opencode:work-k`
/// (`moonshotai`) and `opencode:work-z` (`zai-coding-plan`), each `{type:
/// "api", key}`.
async fn seed_al20_registry(home: &Path) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&credentials)
        .await
        .expect("read the fixture registry");
    let accounts = [
        ("work-d", "deepseek", AL20_MARKERS[0]),
        ("work-k", "moonshotai", AL20_MARKERS[1]),
        ("work-z", "zai-coding-plan", AL20_MARKERS[2]),
    ];
    for (name, _, _) in accounts {
        registry.add_account(Account::new(name.to_string(), AgentSoftware::Opencode));
    }
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");
    for (name, entry, key) in accounts {
        let account = Account::new(name.to_string(), AgentSoftware::Opencode);
        let mut data = serde_json::Map::new();
        data.insert(
            entry.to_string(),
            serde_json::json!({ "type": "api", "key": key }),
        );
        ah_credentials::storage::write_account_credentials(
            &credentials,
            &account,
            &serde_json::Value::Object(data),
            None,
            None,
        )
        .await
        .expect("write fixture credentials");
    }
}

/// Milestone AL20: the operator's commands against the daemon they start,
/// with the DeepSeek, Kimi and Z.ai collectors pointed at the fixture
/// provider (the daemon's own collector list, through the `test-support`
/// base-URL overrides). The first refresh selects the OpenCode accounts by
/// agent (before their first window their rows name no provider) and calls
/// each balance or quota endpoint once; then `--refresh --provider deepseek`
/// (and `moonshot`, `zai`, the NEEDS-LIVE step's commands) refresh only
/// that account and list its windows as `provider_api`: the DeepSeek
/// balances in `cny` and `usd`, the Kimi balance in `usd`, Z.ai's
/// `rolling_5h` and `weekly` windows with the plan. No inference or token
/// endpoint is called, and no output carries a key or fails the operator's
/// leak count.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_manual_refresh_reaches_the_deepseek_kimi_and_zai_fixtures() {
    let mut log = TestLog::new("manual_refresh_deepseek_kimi_and_zai");
    let provider = UsageProvider::start().await;
    let fixture = Fixture::new("ah-al20-r-").await;
    // The calls are counted exactly; the staleness trigger (AL25) would add
    // its own.
    fixture.without_auto_refresh();
    seed_al20_registry(fixture.home()).await;
    let command = |args: &'static [&'static str]| {
        fixture.ah_command(&["credentials", "status"], args, Some(&provider.url))
    };

    const FIRST_ARGS: &[&str] = &[
        "--refresh",
        "--agent",
        "opencode",
        "--timeout-seconds",
        "90",
    ];
    let first = fixture.run_command(command(FIRST_ARGS), FIRST_ARGS, &mut log).await;
    assert!(
        first.success,
        "status --refresh --agent opencode failed; see {}",
        log.path.display()
    );
    for (key, account) in [
        ("deepseek", "opencode:work-d"),
        ("moonshot", "opencode:work-k"),
        ("zai", "opencode:work-z"),
    ] {
        assert_eq!(provider.calls_of(key), 1, "one {key} call");
        assert!(
            first.stderr.contains(&format!(
                "refresh {account}: refreshed from the provider API"
            )),
            "{account} is refreshed: {}",
            first.stderr
        );
    }

    const DEEPSEEK_ARGS: &[&str] = &[
        "--refresh",
        "--provider",
        "deepseek",
        "--json",
        "--timeout-seconds",
        "90",
    ];
    const MOONSHOT_ARGS: &[&str] = &[
        "--refresh",
        "--provider",
        "moonshot",
        "--json",
        "--timeout-seconds",
        "90",
    ];
    const ZAI_ARGS: &[&str] = &[
        "--refresh",
        "--provider",
        "zai",
        "--json",
        "--timeout-seconds",
        "90",
    ];
    let mut runs = vec![first];
    for (args, key, account_id, expected) in [
        (
            DEEPSEEK_ARGS,
            "deepseek",
            "opencode:work-d",
            &[("credits", "cny"), ("credits", "usd")][..],
        ),
        (
            MOONSHOT_ARGS,
            "moonshot",
            "opencode:work-k",
            &[("credits", "")][..],
        ),
        (
            ZAI_ARGS,
            "zai",
            "opencode:work-z",
            &[("rolling_5h", ""), ("weekly", ""), ("other", "mcp")][..],
        ),
    ] {
        let run = fixture.run_command(command(args), args, &mut log).await;
        assert!(
            run.success,
            "status --refresh --provider {key} failed; see {}",
            log.path.display()
        );
        assert_eq!(provider.calls_of(key), 2, "a second {key} call");
        let list: AccountLimitsList =
            serde_json::from_str(&run.stdout).expect("--json prints the list alone on stdout");
        assert_eq!(list.accounts.len(), 1, "--provider narrows the list");
        let account = &list.accounts[0];
        assert_eq!(account.account_id, account_id);
        assert_eq!(account.limit_provider, key);
        assert!(!account.no_limit_source, "{key}");
        let kinds: std::collections::BTreeSet<(String, String)> = account
            .windows
            .iter()
            .map(|window| (window.window_kind.clone(), window.scope.clone()))
            .collect();
        for (kind, scope) in expected {
            assert!(
                kinds.contains(&(kind.to_string(), scope.to_string())),
                "{key}: {kind}/{scope} in {kinds:?}"
            );
        }
        assert!(
            account.windows.iter().all(|window| window.source == "provider_api"),
            "{key}"
        );
        match key {
            "deepseek" => {
                for (currency, balance) in [("cny", 110.0), ("usd", 4.5)] {
                    let window = account
                        .windows
                        .iter()
                        .find(|window| window.scope == currency)
                        .expect("a balance per currency");
                    assert_eq!(window.unit.as_deref(), Some(currency));
                    assert_eq!(window.limit_value, Some(balance));
                }
            }
            "moonshot" => {
                assert_eq!(account.windows[0].unit.as_deref(), Some("usd"));
                assert_eq!(account.windows[0].limit_value, Some(49.58894));
            }
            _ => {
                assert_eq!(account.plan_tier.as_deref(), Some("pro"));
                let weekly = account
                    .windows
                    .iter()
                    .find(|window| window.window_kind == "weekly")
                    .expect("the weekly window");
                assert_eq!(weekly.used_percent, Some(25.0));
            }
        }
        runs.push(run);
    }
    // Each `--provider` refresh reached only its own account.
    for key in ["deepseek", "moonshot", "zai"] {
        assert_eq!(provider.calls_of(key), 2, "{key}");
    }

    let all_args = ["--json"];
    let all = fixture
        .run_command(
            fixture.ah_command(&["credentials", "status"], &all_args, Some(&provider.url)),
            &all_args,
            &mut log,
        )
        .await;
    assert!(
        all.success,
        "status --json failed; see {}",
        log.path.display()
    );
    assert_eq!(leak_count(&all.stdout), 0, "the operator's leak count");
    for key in [
        ah_cred_test_server::usage::OPENAI_OAUTH_TOKEN_CALLS,
        ah_cred_test_server::usage::ANTHROPIC_OAUTH_TOKEN_CALLS,
        ah_cred_test_server::usage::GOOGLE_OAUTH_TOKEN_CALLS,
    ] {
        assert_eq!(provider.calls_of(key), 0, "no call counted under {key}");
    }
    runs.push(all);
    for run in &runs {
        assert!(
            !run.stdout.contains("AL20MARKER") && !run.stderr.contains("AL20MARKER"),
            "part of a key was printed"
        );
        assert_no_token_shaped_word("al20 refresh", &run.stdout);
    }
}

// ---------------------------------------------------------------------------
// AL-INVALID-FIX: a setup token that served a turn after a failed verify
// ---------------------------------------------------------------------------

/// A window as the proxy records it from one response, with optional values
/// (an `overage` that is `rejected` on a 200 carries neither a share nor a
/// reset).
fn proxy_observation(
    account_id: &str,
    kind: WindowKind,
    status: WindowStatus,
    used_percent: Option<f64>,
    reset_at_ms: Option<i64>,
    observed_at_ms: i64,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account_id.into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: (kind == WindowKind::Overage).then(|| "overage".to_string()),
            used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status,
            reset_at_ms,
            window_seconds: None,
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: PROXY_DEVICE.into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// The operator's report, rebuilt from invented fixtures: a Claude setup
/// token (352 days left) that `ah credentials verify` had recorded `invalid`
/// an hour ago, and one successful turn through the proxy three minutes ago
/// (5-hour 13 % ok, weekly 4 % ok, `overage` rejected with no reset). The
/// table must read AVAILABLE `now`, keep `setup token · 352d left` under
/// CREDENTIAL, show the overage as extra usage that is not available rather
/// than a limit, and `--json` must say `signed_in` and `now`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_setup_token_that_served_a_turn_after_a_failed_verify_is_not_invalid() {
    let mut log = TestLog::new("al_invalid_fix");
    let fixture = Fixture::new("ah-alif-").await;
    let now = now_ms();
    let account_id = "claude:invented-setup";
    let credentials = CredentialsConfig {
        ah_home_override: Some(fixture.home().to_path_buf()),
        ..CredentialsConfig::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&credentials)
        .await
        .expect("read the registry");
    let mut setup = Account::new("invented-setup".to_string(), AgentSoftware::Claude);
    setup.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
    registry.add_account(setup);
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the registry");

    let store = AccountLimitStore::new(fixture.proxy_db.pool());
    let verified_at = now - HOUR_MS;
    let facts = ah_account_limits::CredentialFacts {
        account_id: account_id.into(),
        device_id: PROXY_DEVICE.into(),
        signed_in: ah_account_limits::SignedInState::Invalid,
        credential_kind: Some(ah_account_limits::CredentialKindFact::LongLivedIssuedToken),
        access_expires_at_ms: None,
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: Some(now + 352 * DAY_MS + HOUR_MS),
        session_expires_at_ms: None,
        plan_tier: None,
        last_verified_at_ms: Some(verified_at),
        last_verify_result: Some(ah_account_limits::VerifyResultFact::Invalid),
        refresh_urgency: None,
        factors: Vec::new(),
        observed_at_ms: verified_at,
        source: LimitSource::CredentialMetadata,
        observation_id: ObservationId::generate(verified_at),
    };
    store
        .upsert_credential_facts(DEFAULT_TENANT_ID, &facts, now)
        .await
        .expect("store the invalid verdict");
    let turn = now - 3 * MINUTE_MS;
    for observation in [
        proxy_observation(
            account_id,
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(13.0),
            Some(now + 2 * HOUR_MS),
            turn,
        ),
        proxy_observation(
            account_id,
            WindowKind::Weekly,
            WindowStatus::Ok,
            Some(4.0),
            Some(now + 3 * DAY_MS),
            turn,
        ),
        proxy_observation(
            account_id,
            WindowKind::Overage,
            WindowStatus::Limited,
            None,
            None,
            turn,
        ),
    ] {
        store
            .record_observation(DEFAULT_TENANT_ID, &observation, None, now)
            .await
            .expect("record a window from the proxy connection");
    }

    let offline = |args: &[&str]| {
        let mut command = fixture.command(args);
        command.env("AH_DAEMON_INPROC", "1");
        command
    };
    let table = fixture.run_command(offline(&[]), &[], &mut log).await;
    assert!(
        table.success,
        "the table run failed; see {}",
        log.path.display()
    );
    let line = row(&table.stdout, "claude:invented-setup ");
    assert!(line.contains("13%") && line.contains("4%"), "{line}");
    assert!(line.contains(" now "), "AVAILABLE is now: {line}");
    assert!(line.contains("setup token · 352d left"), "{line}");
    assert!(line.contains("extra usage: not available"), "{line}");
    assert!(
        !line.contains("invalid") && !line.contains("limited"),
        "{line}"
    );

    let single = fixture.run_command(offline(&[account_id]), &[account_id], &mut log).await;
    assert!(
        single.success,
        "the single-account run failed; see {}",
        log.path.display()
    );
    assert!(
        single.stdout.contains("extra usage: not available"),
        "{}",
        single.stdout
    );
    assert!(
        !single.stdout.contains("invalid (the provider"),
        "{}",
        single.stdout
    );

    let json = fixture.run_command(offline(&["--json"]), &["--json"], &mut log).await;
    assert!(
        json.success,
        "the JSON run failed; see {}",
        log.path.display()
    );
    let list: AccountLimitsList = serde_json::from_str(&json.stdout).expect("the list shape");
    let account = list
        .accounts
        .iter()
        .find(|account| account.account_id == account_id)
        .expect("the setup-token account is listed");
    assert_eq!(account.signed_in, "signed_in");
    assert_eq!(account.availability.state, "now");
    assert_eq!(account.availability.reason, None);
    assert!(account.credentials.iter().all(|facts| facts.signed_in == "signed_in"));
    for text in [&table.stdout, &single.stdout, &json.stdout] {
        assert_eq!(leak_count(text), 0, "a token-shaped string was printed");
    }
}

// ---------------------------------------------------------------------------
// Staleness-triggered refresh and the setup-token probe (milestone AL25)
// ---------------------------------------------------------------------------

/// The invented setup token of the AL25 probe test's account.
const PROBE_SETUP_TOKEN: &str = "sk-ant-oat01-AL25MARKER-cli-setup-probe-3e9f";

/// Add a Claude setup-token account `name` holding `token` to the fixture's
/// registry, as `ah credentials mint` stores one.
async fn add_setup_token_account(home: &Path, name: &str, token: &str) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&credentials)
        .await
        .expect("load the registry");
    let account = Account::new(name.to_string(), AgentSoftware::Claude);
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the registry");
    ah_credentials::storage::write_account_credentials(
        &credentials,
        &account,
        &serde_json::json!({ "CLAUDE_CODE_OAUTH_TOKEN": token, "token_kind": "setup-token" }),
        None,
        None,
    )
    .await
    .expect("write the setup token");
}

/// Milestone AL25: `ah credentials status <setup-token account> --refresh`
/// reads the account through the daemon's bounded probe, against
/// `ah-cred-test-server`'s Messages API (justified on `UsageProvider`): one
/// request of one output token, whose unified headers become the account's
/// `proxy` windows, though unattended probes are off (a production device).
/// A second refresh within the account's `probe.min-interval` is refused in
/// plain words and sends nothing. No token is printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_status_refresh_probes_a_setup_token_account() {
    let mut log = TestLog::new("refresh_probe");
    let provider = UsageProvider::start().await;
    let fixture = Fixture::new("ah-al25-p-").await;
    add_setup_token_account(fixture.home(), "setup-p", PROBE_SETUP_TOKEN).await;
    let now_secs = now_ms() / 1000;
    let mut script = ah_cred_test_server::inference::InferenceScript::default();
    script.by_credential.insert(
        PROBE_SETUP_TOKEN.to_string(),
        ah_cred_test_server::inference::InferenceReply::ok(
            ah_cred_test_server::inference::unified_headers(&[
                ah_cred_test_server::inference::UnifiedWindow {
                    label: "5h",
                    utilization: 0.37,
                    reset_unix_secs: now_secs + 2 * 3600,
                    status: "allowed",
                },
                ah_cred_test_server::inference::UnifiedWindow {
                    label: "7d",
                    utilization: 0.64,
                    reset_unix_secs: now_secs + 3 * 24 * 3600,
                    status: "allowed",
                },
            ]),
        )
        .for_account("setup-p"),
    );
    provider.state.set_inference_script(script);

    let args = ["claude:setup-p", "--refresh", "--timeout-seconds", "90"];
    let first = fixture
        .run_command(
            fixture.ah_command(&["credentials", "status"], &args, Some(&provider.url)),
            &args,
            &mut log,
        )
        .await;
    assert!(
        first.success,
        "status --refresh failed; see {}",
        log.path.display()
    );
    assert!(
        first.stderr.contains(
            "refresh claude:setup-p: refreshed by a one-token probe of the Messages API (2 windows)"
        ),
        "{}",
        first.stderr
    );
    let requests = provider.state.messages_requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].account, "setup-p");
    assert_eq!(requests[0].max_tokens, Some(1));
    assert_eq!(requests[0].messages, Some(1));
    assert!(first.stdout.contains("37% ↺"), "{}", first.stdout);
    assert!(first.stdout.contains("64% ↺"), "{}", first.stdout);
    assert!(first.stdout.contains("(proxy, "), "{}", first.stdout);

    let second = fixture
        .run_command(
            fixture.ah_command(&["credentials", "status"], &args, Some(&provider.url)),
            &args,
            &mut log,
        )
        .await;
    assert!(
        second.success,
        "the second refresh failed; see {}",
        log.path.display()
    );
    assert!(
        second.stderr.contains(
            "refresh claude:setup-p: not refreshed: probed recently; next probe allowed at "
        ),
        "{}",
        second.stderr
    );
    assert_eq!(
        provider.state.messages_requests().len(),
        1,
        "nothing sent within min-interval"
    );
    for text in [&first.stdout, &first.stderr, &second.stdout, &second.stderr] {
        assert!(!text.contains(PROBE_SETUP_TOKEN), "the token was printed");
        assert_eq!(leak_count(text), 0, "a token-shaped string was printed");
    }
}

/// Milestone AL25: with no flag and `refresh-enabled` off, the daemon that
/// `ah credentials status --watch --json` starts refreshes the stale Claude
/// OAuth account through its free usage API on its own: the watch prints a
/// `window_updated` with source `provider_api` for it, and the unattended
/// run's `refresh_started` and `refresh_finished` carry `trigger: stale`.
/// The fixture provider is `UsageProvider` (justified there).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_stale_account_is_refreshed_without_a_flag() {
    let mut log = TestLog::new("auto_refresh");
    let provider = UsageProvider::start().await;
    let fixture = Fixture::new("ah-al25-a-").await;
    let now = now_ms();
    // Read three hours ago and never since: stale.
    fixture
        .record(Window {
            account_id: "claude:work-a",
            agent: "claude",
            provider: LimitProvider::Anthropic,
            kind: WindowKind::Rolling5h,
            status: WindowStatus::Ok,
            used_percent: 20.0,
            reset_at_ms: now + 2 * HOUR_MS,
            observed_at_ms: now - 3 * HOUR_MS,
        })
        .await;

    let args = ["--watch", "--json"];
    let mut child = fixture
        .ah_command(&["credentials", "status"], &args, Some(&provider.url))
        .spawn()
        .expect("spawn the watch");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();
    let snapshot = next_json_line(&mut lines, &mut log).await;
    assert_eq!(snapshot["event"], "snapshot");

    // The daemon's scheduler refreshes the stale account as soon as it
    // starts, which can be before the watch reads its snapshot: then the
    // snapshot already holds the provider's reading and no update follows
    // (AL16 review: waiting for an update made this test fail whenever the
    // refresh won that race, about one run in five under parallel load).
    let provider_window_in_snapshot = snapshot["data"]["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|account| account["account_id"] == "claude:work-a")
        .flat_map(|account| account["windows"].as_array().into_iter().flatten())
        .find(|window| window["source"] == "provider_api")
        .cloned();
    let mut events = Vec::new();
    let refreshed = match provider_window_in_snapshot {
        Some(window) => serde_json::json!({ "event": "snapshot", "data": { "window": window } }),
        None => loop {
            let line = next_json_line(&mut lines, &mut log).await;
            let is_update = line["event"] == "window_updated"
                && line["data"]["account_id"] == "claude:work-a"
                && line["data"]["window"]["source"] == "provider_api";
            events.push(line["event"].as_str().unwrap_or_default().to_string());
            if line["event"] == "refresh_started" || line["event"] == "refresh_finished" {
                assert_eq!(line["data"]["trigger"], "stale", "{line}");
            }
            if is_update {
                break line;
            }
            assert!(events.len() < 50, "no provider reading after {events:?}");
        },
    };
    assert_eq!(
        refreshed["data"]["window"]["freshness"], "fresh",
        "{refreshed}"
    );
    assert!(provider.calls() >= 1, "the usage API was called");
    assert_eq!(
        provider.state.messages_requests().len(),
        0,
        "a quota-free path: no inference request"
    );
    let _ = child.kill().await;
}

// ---------------------------------------------------------------------------
// History (milestone AL18)
// ---------------------------------------------------------------------------

/// The observation times of a `--history --json` answer, in order.
fn history_times(history: &ah_rest_api_contract::AccountLimitHistory) -> Vec<i64> {
    history.rows.iter().map(|row| row.observed_at_ms).collect()
}

/// `ah credentials status <account> --history weekly --since 7d` against the
/// daemon it starts, which answers it through the history route: the seeded
/// weekly rows of the last seven days come back oldest first (a row nine
/// days old and the 5-hour window's rows do not), `--limit` bounds them to
/// the newest with `truncated`, the table prints one line per row, and the
/// offline reading of the database answers the same rows. A name several
/// agents share, a missing ACCOUNT, an unknown window and `--watch` are
/// refused, and no output carries a byte of a stored credential.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_history_route_and_cli() {
    let mut log = TestLog::new("history");
    let fixture = Fixture::new("ah-al18-h-").await;
    let now = now_ms();
    fixture.seed_windows(now).await;
    let weekly = |used: f64, at: i64| Window {
        account_id: "claude:work-a",
        agent: "claude",
        provider: LimitProvider::Anthropic,
        kind: WindowKind::Weekly,
        status: WindowStatus::Ok,
        used_percent: used,
        reset_at_ms: now + 3 * DAY_MS,
        observed_at_ms: at,
    };
    // Outside `--since 7d`.
    fixture.record(weekly(5.0, now - 9 * DAY_MS)).await;
    let mut expected = Vec::new();
    for (used, at) in [
        (10.0, now - 6 * DAY_MS),
        (20.0, now - 4 * DAY_MS),
        (30.0, now - 2 * DAY_MS),
        (40.0, now - DAY_MS),
        (50.0, now - 3 * HOUR_MS),
    ] {
        fixture.record(weekly(used, at)).await;
        expected.push(at);
    }
    // The seeded weekly reading (limited, five minutes old) is the newest.
    expected.push(now - 5 * MINUTE_MS);
    let since = ["work-a", "--history", "weekly", "--since", "7d"];

    let json = fixture.run(&[&since[..], &["--json"]].concat(), &mut log).await;
    assert!(
        json.success,
        "the --json run failed; see {}",
        log.path.display()
    );
    assert!(!json.stderr.contains(status_note()), "the daemon answered");
    assert!(
        fixture.daemon.pid_file().exists(),
        "the command started the daemon"
    );
    let history: ah_rest_api_contract::AccountLimitHistory =
        serde_json::from_str(&json.stdout).expect("--json prints the history shape");
    assert_eq!(history.account_id, "claude:work-a");
    assert_eq!(history.window_kind, "weekly");
    assert_eq!(
        history_times(&history),
        expected,
        "the rows of the last 7 days, in order"
    );
    assert!(!history.truncated);
    assert_eq!(history.rows[0].used_percent, Some(10.0));
    assert_eq!(history.rows.last().expect("rows").status, "limited");

    let bounded = fixture
        .run(
            &[&since[..], &["--json", "--limit", "2"]].concat(),
            &mut log,
        )
        .await;
    assert!(
        bounded.success,
        "the --limit run failed; see {}",
        log.path.display()
    );
    let bounded: ah_rest_api_contract::AccountLimitHistory =
        serde_json::from_str(&bounded.stdout).expect("JSON");
    assert_eq!(
        history_times(&bounded),
        expected[4..],
        "the newest two, oldest first"
    );
    assert!(bounded.truncated, "older rows were left out");
    assert_eq!(bounded.limit, 2);

    // `5h` names the 5-hour window, which has one row of its own.
    let five_hour = fixture.run(&["claude:work-a", "--history", "5h", "--json"], &mut log).await;
    assert!(
        five_hour.success,
        "the 5h run failed; see {}",
        log.path.display()
    );
    let five_hour: ah_rest_api_contract::AccountLimitHistory =
        serde_json::from_str(&five_hour.stdout).expect("JSON");
    assert_eq!(five_hour.window_kind, "rolling_5h");
    assert_eq!(five_hour.rows.len(), 1);

    let table = fixture.run(&since, &mut log).await;
    assert!(
        table.success,
        "the table run failed; see {}",
        log.path.display()
    );
    let lines: Vec<&str> = table.stdout.lines().collect();
    assert!(
        lines[0].contains("claude:work-a") && lines[0].contains("weekly"),
        "{}",
        lines[0]
    );
    for column in ["OBSERVED", "USED", "STATUS", "RESET", "SOURCE", "DEVICE"] {
        assert!(lines[1].contains(column), "column {column} in {}", lines[1]);
    }
    let rows: Vec<&str> = lines[2..].to_vec();
    assert_eq!(
        rows.len(),
        expected.len(),
        "one line per row:\n{}",
        table.stdout
    );
    assert!(
        rows[0].contains("10%") && rows[0].contains("proxy"),
        "{}",
        rows[0]
    );
    assert!(
        rows.last().expect("rows").contains("limited"),
        "{}",
        table.stdout
    );

    // The database read-only, with no daemon: the same rows.
    fixture.daemon.stop();
    let mut offline = fixture.command(&[&since[..], &["--json"]].concat());
    offline.env("AH_DAEMON_INPROC", "1");
    let offline = fixture.run_command(offline, &["(offline)"], &mut log).await;
    assert!(
        offline.success,
        "the offline run failed; see {}",
        log.path.display()
    );
    assert!(offline.stderr.contains(status_note()), "the offline note");
    let offline: ah_rest_api_contract::AccountLimitHistory =
        serde_json::from_str(&offline.stdout).expect("JSON");
    assert_eq!(
        history_times(&offline),
        expected,
        "the offline reading answers the same rows"
    );

    for (args, why) in [
        (&["--history", "weekly"][..], "no ACCOUNT"),
        (
            &["work-a", "--history", "fortnightly"][..],
            "an unknown window",
        ),
        (&["work-a", "--history", "weekly", "--watch"][..], "--watch"),
        (
            &["work-a", "--history", "weekly", "--since", "soon"][..],
            "an unreadable --since",
        ),
        (
            &["work-a", "--history", "weekly", "--limit", "5001"][..],
            "a limit above 5000",
        ),
    ] {
        let mut command = fixture.command(args);
        command.env("AH_DAEMON_INPROC", "1");
        let refused = fixture.run_command(command, args, &mut log).await;
        assert!(!refused.success, "{why} is refused");
    }

    for run in [&json, &table] {
        for (stream, text) in [("stdout", &run.stdout), ("stderr", &run.stderr)] {
            assert_no_secret(&format!("--history {stream}"), text);
            assert_no_token_shaped_word(&format!("--history {stream}"), text);
        }
    }
}

// ---------------------------------------------------------------------------
// A refresh in flight does not hold the status (milestone AL25, review R1)
// ---------------------------------------------------------------------------

/// A provider usage API that accepts each connection and never answers
/// until released, so a refresh is held in flight for as long as the call's
/// own timeout (`ah_account_limits::api_collectors::CALL_TIMEOUT`) allows.
/// No fixture server can hold a call open deterministically; this one
/// replaces `api.anthropic.com` on loopback for the same reasons as
/// `UsageProvider` (no real accounts in CI, blast radius).
struct HeldProvider {
    url: String,
    accepted: tokio::sync::mpsc::UnboundedReceiver<std::time::Instant>,
    held: std::sync::Arc<std::sync::Mutex<Vec<tokio::net::TcpStream>>>,
    task: tokio::task::JoinHandle<()>,
}

impl HeldProvider {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind the held provider");
        let url = format!("http://{}", listener.local_addr().expect("its address"));
        let (sender, accepted) = tokio::sync::mpsc::unbounded_channel();
        let held = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let task = tokio::spawn({
            let held = held.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    held.lock().expect("the held connections").push(stream);
                    let _ = sender.send(std::time::Instant::now());
                }
            }
        });
        Self {
            url,
            accepted,
            held,
            task,
        }
    }

    /// Close every held connection: each call held open fails at once.
    fn release(&self) {
        self.held.lock().expect("the held connections").clear();
    }
}

impl Drop for HeldProvider {
    fn drop(&mut self) {
        self.task.abort();
        self.release();
    }
}

/// Milestone AL25: plain `ah credentials status` (no `--refresh`) never waits
/// for a refresh in flight. The daemon's staleness trigger refreshes the
/// never-read `claude:work-a` through the usage API, which holds the call
/// open; the command meanwhile prints the stored state at once, the account's
/// AGE marked `refreshing…` (spec § Staleness-triggered refresh and the
/// setup-token probe, "In-flight refreshes"). The trigger is off while the
/// daemon starts and turned on after (the daemon re-reads its configuration
/// every tick), so the held call starts while the test waits for it, and
/// its call timeout cannot run out during the daemon's start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_plain_status_does_not_wait_for_a_refresh_in_flight() {
    let mut log = TestLog::new("refresh_in_flight");
    let mut provider = HeldProvider::start().await;
    let fixture = Fixture::new("ah-al25-i-").await;
    fixture.without_auto_refresh();
    let start = fixture
        .run_command(
            fixture.ah_command(&["credentials", "status"], &[], Some(&provider.url)),
            &[],
            &mut log,
        )
        .await;
    assert!(
        start.success,
        "the daemon's first status failed; see {}",
        log.path.display()
    );
    assert!(
        !row(&start.stdout, "claude:work-a").contains("refreshing"),
        "no refresh while the trigger is off: {}",
        start.stdout
    );

    // The trigger's default (on); the next tick (every 30 s) refreshes.
    std::fs::remove_file(fixture.home().join("config.toml")).expect("drop the configuration");
    let accepted_at = tokio::time::timeout(Duration::from_secs(120), provider.accepted.recv())
        .await
        .expect("the staleness trigger calls the usage API")
        .expect("the held provider runs");
    log.note(&format!(
        "held call accepted {:?} ago",
        accepted_at.elapsed()
    ));

    let started = std::time::Instant::now();
    let status = fixture
        .run_command(
            fixture.ah_command(&["credentials", "status"], &[], Some(&provider.url)),
            &[],
            &mut log,
        )
        .await;
    let took = started.elapsed();
    log.note(&format!("plain status took {took:?}"));
    assert!(
        status.success,
        "plain status failed; see {}",
        log.path.display()
    );
    // The mark is the proof: a status that waited for the refresh would
    // print the account after it ended, unmarked.
    let work_a = row(&status.stdout, "claude:work-a");
    assert!(
        work_a.contains("refreshing…"),
        "the held refresh is marked: {work_a}"
    );
    assert!(
        took < ah_account_limits::api_collectors::CALL_TIMEOUT,
        "the status did not wait out the held call ({took:?})"
    );
    assert!(
        !row(&status.stdout, "codex:work-b").contains("refreshing"),
        "an account no collector serves is not marked: {}",
        status.stdout
    );
    provider.release();
}
