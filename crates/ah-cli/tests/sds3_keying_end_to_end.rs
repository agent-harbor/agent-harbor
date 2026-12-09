// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3 plan step 5 (`specs/Encrypted-Chat-History-Database.md` § "Plan:
//! switching keying on in release builds"): one end-to-end run with keying
//! on, against **one** `daemon.sqlite`, in which no opener is refused.
//!
//! Keying is switched on by the debug test hook
//! (`ah_local_db::daemon_db_key::TEST_DAEMON_DB_KEYING_ENV`; a release build
//! ignores it and keys on Linux alone) in every process of the run, and the
//! daemon key lives
//! in the namespace's injected keys directory (`AH_TEST_INJECTED_KEYS_DIR`),
//! so no process reaches the host's OS keystore (decision 3a). In order:
//!
//! 1. **The daemon.** A previous build left a plaintext `daemon.sqlite` (with
//!    a fixture row and an account-limit window). No start converts it
//!    (SDS-AREQ14): the operator runs the gated step, `ah server
//!    encrypt-database`, with the daemon key's escrow outside the namespace
//!    and a backup path, and `ah server start` then serves on the keyed file
//!    and keeps running.
//! 2. **A direct launch.** `ah claude --non-interactive`, run by hand outside
//!    the daemon, with the stand-in agent below, in the default posture: the
//!    real Linux sandbox. The launcher is not a child of the daemon and is
//!    handed no key: it loads the key itself ("Who loads the daemon key"),
//!    registers its session in the keyed file, serves its agent's monitor
//!    endpoint from it, and settles the session there when the agent exits.
//! 3. **A sandboxed agent's hooks.** The stand-in agent runs in that sandbox
//!    and, marked as sandboxed by it (`AH_AGENT_SANDBOX=1`), runs the real
//!    `ah agent notifications` (which reads the event the test queued for its
//!    session through the launch's monitor endpoint, outside the sandbox) and
//!    the real `ah agent notification-hook` (which has no endpoint and no
//!    daemon route there, and does nothing rather than open the file). It
//!    also probes the key file and the database: neither is readable inside.
//!    Then, through **the daemon's routes** (`/api/v1/session-queue/…` on the
//!    session listener of the daemon started in 1), the same two commands
//!    run as processes marked sandboxed, with a session token the daemon
//!    minted, an empty injected keys directory, and no route to the file:
//!    the hook drains its session's queue and the monitor streams it.
//! 4. **An offline command.** With the daemon stopped and none allowed to
//!    start (`AH_DAEMON_INPROC`), `ah credentials status --json` loads the
//!    key itself and reads the account-limit window seeded in 1 from the
//!    keyed file (for an account then added to the registry, which the
//!    command lists).
//!
//! Across the run: no process's log or output contains a refusal of the
//! file (`EncryptedWithoutKey`'s message, "file is not a database"); the file
//! stays encrypted (no plaintext SQLite header, no fixture row in plaintext
//! on disk); the processes outside the sandbox each loaded the key
//! themselves ("loaded the daemon key (SDS3)" in their own logs); and no
//! sandboxed process loaded it, read the key file or had a key in its
//! environment.
//!
//! # Why the daemon routes are reached by marked processes
//!
//! A sandboxed agent reaches the daemon's session listener only with a
//! session capability token and a network uplink to the host's loopback. A
//! session the daemon's executor launches gets the token; a direct launch
//! gets one only with a browser-profile grant (AQ6), and measured here that
//! grant is refused for every direct launch, because the launch registers its
//! session before it asks
//! (`issues/2026-11-26-a-direct-launch-gets-no-browser-session-because-the-launch-registered-its-session-first.org`).
//! So the test plays the launcher's part of AQ6 itself: it asks the daemon,
//! over its control socket, for a direct session (`MintBrowserSession`) under
//! a fresh id, records that id as the launch's session (as the launch would
//! once AQ6 asks before it registers), and hands the session's environment to
//! processes marked sandboxed. What is measured is
//! the daemon's half (the routes serve the keyed file) and the reader's half
//! (a marked process takes the route and never loads a key); the real
//! sandbox's half — that it marks its workload and hides the key file — is
//! measured by part 3's real sandbox here and by
//! `sandbox_repository_boundary.rs`
//! (`sds3_the_daemon_key_file_is_hidden_and_the_sandbox_is_marked`), and the
//! uplink by its `e2e_sandboxed_agent_reaches_granted_source_only_through_daemon`.
//!
//! # `ah agent fs snapshot`
//!
//! Not run: its database work is a retained ZFS snapshot's intent, and the
//! hosts these suites run on have no ZFS dataset an unprivileged test may
//! snapshot. The intent's daemon route is measured, with the ZFS call stood
//! in, by `sds3_sandboxed_daemon_routes.rs`
//! (`a_sandboxed_snapshot_intent_is_committed_and_closed_through_the_daemon`).
//!
//! # Mocks
//!
//! The agent binary only: a shell script stands in for `claude` through the
//! production `AH_CLAUDE_BINARY` override, as in
//! `launched_sub_session_notifications.rs`, because what is under test is
//! what the Agent Harbor processes around it do with the database, not what
//! an LLM does. It never authenticates anywhere; the launch is given a fake
//! API key so its preflight passes. The daemon, the launcher, the recorder,
//! the sandbox, the hooks, the CLI and SQLCipher are real. Every row, event,
//! account and key is an invented fixture.

#![cfg(target_os = "linux")]

#[path = "common/history_db.rs"]
mod history_db;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::io::{BufRead as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::read_pid_file_opt;
use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, EventKind, EventSeverity, NewEvent,
};
use ah_process_output::{ReliableOutput as _, ReliableWaitWithOutput as _};
use private_daemon::PrivateDaemon;

const AH: &str = env!("CARGO_BIN_EXE_ah");
const SENTINEL: &str = "fixture-sentinel-sds3-end-to-end-7e41";
/// The account whose limit window the offline command must read back.
const ACCOUNT: &str = "claude:sds3-e2e";
const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;
const KIND: &str = "session.finished";
/// The browser profile the configuration offers to agents, so the daemon
/// mints a direct session for it.
const PROFILE: &str = "browser-profile:sds3-e2e";
const FAKE_ANTHROPIC_API_KEY: &str = "sk-ant-not-a-real-key";
/// The Codex payload after a successful tool call.
const POST_TOOL_USE: &str = r#"{"hook_event_name":"PostToolUse","tool_name":"shell"}"#;
/// A cold daemon start runs the migrations; on a loaded host that is slow.
const READY_WITHIN: Duration = Duration::from_secs(150);
const LAUNCH_WITHIN: Duration = Duration::from_secs(300);
/// What a process that met the keyed file without its key would log or
/// print: `ah_local_db::Error::EncryptedWithoutKey`'s message, SQLite's
/// answer to an unkeyed read, and the connect hook's fallback.
const REFUSALS: &[&str] = &[
    "is encrypted and this process has no key for it",
    "file is not a database",
    "opening without the daemon key",
    "EncryptedWithoutKey",
];
/// What an opener that loaded the key itself logs
/// (`ah_local_db::daemon_db_key`).
const LOADED: &str = "loaded the daemon key (SDS3)";
const ENCRYPTED: &str = "encrypted under the daemon key";

/// A short namespace root under `/tmp`: the control socket must fit `SUN_LEN`.
fn namespace_root() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-e2e-")
        .tempdir_in("/tmp")
        .expect("create the namespace directory")
}

/// Everything one run keeps: the namespace, the workspace (not under `/tmp`,
/// which the sandbox replaces with a private tmpfs, so the in-place
/// workspace is the host's), and the logs of each process.
struct Run {
    daemon: PrivateDaemon,
    database: PathBuf,
    workspace: PathBuf,
    records: PathBuf,
    logs: PathBuf,
    _namespace: tempfile::TempDir,
    _fixture: tempfile::TempDir,
}

impl Run {
    fn new() -> Self {
        let namespace = namespace_root();
        let fixture = tempfile::Builder::new()
            .prefix("sds3-e2e-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("create the fixture directory");
        let daemon = PrivateDaemon::new(namespace.path());
        let home = daemon.home().to_path_buf();
        for dir in ["h", "xdg-config", "xdg-state", "xdg-data", "xdg-cache"] {
            std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
        }
        let workspace = fixture.path().join("workspace");
        let records = workspace.join(".sds3-records");
        let logs = fixture.path().join("logs");
        for dir in [&workspace, &records, &logs] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }
        Self {
            database: home.join("daemon.sqlite"),
            daemon,
            workspace,
            records,
            logs,
            _namespace: namespace,
            _fixture: fixture,
        }
    }

    /// `ah` in the namespace, keying on, logging to `log`.
    fn ah(&self, log: &Path) -> Command {
        let home = self.daemon.home();
        let mut command = Command::new(AH);
        self.daemon.configure(&mut command);
        command
            .env(ah_local_db::daemon_db_key::TEST_DAEMON_DB_KEYING_ENV, "1")
            .env("AH_LOG_FILE", log)
            .env("RUST_LOG", "info")
            .env("HOME", home.join("h"))
            .env("XDG_CONFIG_HOME", home.join("xdg-config"))
            .env("XDG_STATE_HOME", home.join("xdg-state"))
            .env("XDG_DATA_HOME", home.join("xdg-data"))
            .env("XDG_CACHE_HOME", home.join("xdg-cache"))
            .env_remove("TMUX")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_DAEMON_SESSION_URL")
            .env_remove(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV)
            .env_remove("container");
        command
    }

    fn log(&self, name: &str) -> PathBuf {
        self.logs.join(name)
    }

    /// Every log and record of the run, for a failure's message.
    fn diagnostics(&self) -> String {
        let mut text = String::new();
        for dir in [&self.logs, &self.records] {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let content = std::fs::read_to_string(entry.path()).unwrap_or_default();
                let tail: String = content
                    .lines()
                    .rev()
                    .take(60)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n");
                text.push_str(&format!("\n== {} ==\n{tail}\n", entry.path().display()));
            }
        }
        text
    }
}

/// The plaintext, migrated `daemon.sqlite` a previous build's daemon left,
/// with a fixture row and one account-limit window.
fn plaintext_database(path: &Path) {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(path, &Default::default())
            .await
            .expect("open plaintext");
        sqlx::query("CREATE TABLE fixture_notes (id INTEGER PRIMARY KEY, body TEXT)")
            .execute(db.pool())
            .await
            .expect("create the fixture table");
        sqlx::query("INSERT INTO fixture_notes (id, body) VALUES (1, ?)")
            .bind(SENTINEL)
            .execute(db.pool())
            .await
            .expect("insert the sentinel");
        let now = chrono::Utc::now().timestamp_millis();
        ah_local_db::AccountLimitStore::new(db.pool())
            .record_observation(ORG, &limit_window(now), None, now)
            .await
            .expect("record the fixture window");
        db.close().await;
    });
    assert!(ah_local_db::sqlite_file_is_plaintext(path).expect("header"));
}

/// [`ACCOUNT`]'s 5-hour window at 41 %, observed a minute ago.
fn limit_window(now: i64) -> ah_account_limits::WindowObservation {
    use ah_account_limits::{
        LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
        WindowStatus, WindowValues,
    };
    let observed = now - 60_000;
    WindowObservation {
        values: WindowValues {
            account_id: ACCOUNT.into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(41.0),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(now + 3_600_000),
            window_seconds: None,
            observed_at_ms: observed,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "sds3-e2e-device".into(),
            observation_id: ObservationId::generate(observed),
        },
        observed_at_raw_ms: observed,
        reset_basis: ResetBasis::Absolute,
    }
}

/// Start `ah server start` and wait until it serves; the child is returned
/// running.
fn start_daemon(run: &Run) -> Child {
    let home = run.daemon.home();
    let mut server = run
        .ah(&run.daemon.log_file())
        .args(["server", "start", "--no-access-point-loop", "--acp-uds"])
        .arg(home.join("acp.sock"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(run.log("daemon.stderr")).expect("stderr log"))
        .process_group(0)
        .spawn()
        .expect("spawn ah server start");
    let deadline = Instant::now() + READY_WITHIN;
    loop {
        if let Ok(Some(record)) = read_pid_file_opt(&run.daemon.pid_file()) {
            if record.rest.is_some() {
                break;
            }
        }
        if let Ok(Some(status)) = server.try_wait() {
            panic!(
                "the daemon exited ({status}) before it served{}\n{}",
                run.diagnostics(),
                std::fs::read_to_string(run.daemon.log_file()).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < deadline,
            "the daemon did not serve within {READY_WITHIN:?}{}",
            run.diagnostics()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    server
}

/// Stop the daemon gracefully (its log is then flushed).
fn stop_daemon(run: &Run, mut server: Child) {
    let _ = Command::new("kill").args(["-TERM", &server.id().to_string()]).status();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && matches!(server.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(100));
    }
    run.daemon.stop();
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_file(run.daemon.pid_file());
}

/// The daemon key, as the test (a process outside any sandbox) holds it.
fn daemon_key(run: &Run) -> [u8; 32] {
    let hex = history_db::daemon_key_hex_from(&run.database, Some(&run.daemon.injected_keys_dir()))
        .expect("the daemon key is in the namespace's injected keys");
    hex::decode(hex).expect("hex").try_into().expect("32 bytes")
}

/// The session queues of the keyed file, through this process's keyed pool.
fn queue(runtime: &tokio::runtime::Runtime, run: &Run) -> (AgentEventQueue, sqlx::SqlitePool) {
    let url = format!("sqlite:{}", run.database.display());
    let store = runtime
        .block_on(ah_notification_routing::NotificationStore::open_at_url(
            &url,
        ))
        .expect("open the notification store on the keyed file");
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(
        EventKind::new(KIND).expect("kind"),
        AdmissionClass::SpawnedSessionProgress,
    );
    let pool = store.pool().clone();
    (AgentEventQueue::new(pool.clone(), allowlist), pool)
}

fn append(
    runtime: &tokio::runtime::Runtime,
    queue: &AgentEventQueue,
    session: &str,
    summary: &str,
) -> u64 {
    runtime
        .block_on(queue.append(
            ORG,
            session,
            NewEvent::substrate(
                EventKind::new(KIND).expect("kind"),
                EventSeverity::Info,
                "executor:sds3-e2e",
                summary,
            ),
        ))
        .expect("append to the session's queue")
        .id
}

/// The stand-in `claude` (module docs, "Mocks"). Inside the sandbox it
/// records its marker, probes the key files and the database, publishes its
/// session id, waits for the test to queue an event, then runs the real
/// hook and monitor. Everything it writes goes under the workspace, the one
/// directory the sandbox lets it write.
fn write_stand_in(run: &Run) -> PathBuf {
    let bin = run.workspace.join(".stand-in");
    std::fs::create_dir_all(&bin).expect("create the stand-in directory");
    let key_beside = run
        .database
        .with_file_name(ah_local_db::history::migration::DAEMON_DB_KEY_FILE_NAME);
    let injected = run.daemon.injected_keys_dir().join(
        ah_local_db::chat_history_keys::injected_key_file_name(
            ah_local_db::history::migration::DAEMON_DB_KEYCHAIN_SERVICE,
            ah_local_db::history::migration::DAEMON_DB_KEYCHAIN_ACCOUNT,
        ),
    );
    let path = bin.join("claude");
    ah_test_process_tree::write_executable(
        &path,
        format!(
            r#"#!/bin/sh
case "$1" in
  --version) echo '1.2.3 (Claude Code)'; exit 0 ;;
esac
R='{records}'
export AH_LOG_FILE="$R/sandboxed-ah.log" RUST_LOG=info
{{
  printf 'sandbox-marker=%s\n' "${{AH_AGENT_SANDBOX:-unset}}"
  printf 'injected-keys-env=%s\n' "${{AH_TEST_INJECTED_KEYS_DIR:+set}}"
  for f in '{key_beside}' '{injected}'; do
    if cat "$f" >/dev/null 2>&1; then echo "key-readable $f"; else echo "key-unreadable $f"; fi
  done
  if head -c 16 '{database}' >/dev/null 2>&1; then echo database-readable; else echo database-unreadable; fi
}} > "$R/probes"
printf '%s' "$AH_SESSION_ID" > "$R/session.tmp" && mv "$R/session.tmp" "$R/session"
i=0
while [ ! -e "$R/go" ] && [ $i -lt 1200 ]; do sleep 0.1; i=$((i+1)); done
printf '%s' '{payload}' | '{ah}' agent notification-hook --format codex > "$R/hook.out" 2> "$R/hook.err"
echo "hook=$?" >> "$R/status"
timeout 20 '{ah}' agent monitor > "$R/monitor.out" 2> "$R/monitor.err"
echo "monitor=$?" >> "$R/status"
exit 0
"#,
            records = run.records.display(),
            key_beside = key_beside.display(),
            injected = injected.display(),
            database = run.database.display(),
            payload = POST_TOOL_USE,
            ah = AH,
        ),
    )
    .expect("write the stand-in agent");
    path
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wait_for_file(path: &Path, within: Duration, launch: &mut Child, run: &Run) -> String {
    let deadline = Instant::now() + within;
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
        if let Ok(Some(status)) = launch.try_wait() {
            panic!(
                "the launch exited ({status}) before {} appeared{}",
                path.display(),
                run.diagnostics()
            );
        }
        assert!(
            Instant::now() < deadline,
            "{} did not appear{}",
            path.display(),
            run.diagnostics()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The JSON event ids on `text`'s lines.
fn streamed_ids(text: &str) -> Vec<u64> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|event| event["id"].as_u64())
        .collect()
}

/// The ids of the `[event N]` headers in a hook's rendered output.
fn delivered_ids(stdout: &str) -> Vec<u64> {
    stdout
        .match_indices("[event ")
        .filter_map(|(at, _)| {
            stdout[at + "[event ".len()..].split(']').next().and_then(|id| id.parse().ok())
        })
        .collect()
}

/// `ah` as a process in a sandbox runs it against the daemon's route: marked
/// sandboxed, keying on, an empty injected keys directory, the session's
/// token and listener from `grant`, and no launch endpoint.
fn marked_sandboxed(run: &Run, grant: &[(String, String)], log: &Path) -> Command {
    let home = run.workspace.join(".marked-home");
    let keys = home.join("injected-keys");
    std::fs::create_dir_all(&keys).expect("keys directory");
    let mut command = Command::new(AH);
    for key in private_daemon::INHERITED_DAEMON_ENDPOINTS {
        command.env_remove(key);
    }
    command
        .env("HOME", &home)
        .env("AH_HOME", home.join("ah-home"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        // The file is named, as a sandbox's environment might leak it: the
        // route must still be the daemon's.
        .env("AH_DAEMON_DB_PATH", &run.database)
        .env(ah_local_db::daemon_db_key::TEST_DAEMON_DB_KEYING_ENV, "1")
        .env(ah_local_db::TEST_INJECTED_KEYS_DIR_ENV, &keys)
        .env(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV, "1")
        .env("AH_LOG_FILE", log)
        .env("RUST_LOG", "info")
        .env_remove("AH_TENANT_ID")
        .env_remove("AH_USER_CONFIG_LOCATION")
        .env_remove("AH_NOTIFICATION_DRAIN_SOCKET")
        .env_remove("AH_NOTIFICATION_MONITOR_SOCKET")
        .env_remove("AH_NOTIFICATION_DRAIN_SESSION_ID")
        .env_remove("AH_RECORDER_IPC_SOCKET");
    for (key, value) in grant {
        command.env(key, value);
    }
    command
}

/// The four parts of the module docs, in order, on one keyed file.
#[test]
fn the_daemon_a_direct_launch_a_sandboxed_agent_and_an_offline_command_share_one_keyed_file() {
    let run = Run::new();
    plaintext_database(&run.database);
    // The configuration offers the fixture browser profile to agents, so the
    // daemon mints a direct session for it (part 3).
    std::fs::write(
        run.daemon.home().join("config.toml"),
        format!("[data-sources.\"{PROFILE}\"]\nagent-access = \"granted\"\n"),
    )
    .expect("write the user configuration");

    // 1. The operator converts the plaintext file with the gated step (no
    // start converts one, SDS-AREQ14); the daemon then serves on it.
    let escrow_dir = tempfile::tempdir().expect("escrow directory");
    {
        let key: [u8; 32] = [0x3c; 32];
        let keys = run.daemon.injected_keys_dir();
        std::fs::create_dir_all(&keys).expect("create the injected keys directory");
        ah_local_db::secret_file::create_secret_file(
            &keys.join(ah_local_db::chat_history_keys::injected_key_file_name(
                ah_local_db::history::migration::DAEMON_DB_KEYCHAIN_SERVICE,
                ah_local_db::history::migration::DAEMON_DB_KEYCHAIN_ACCOUNT,
            )),
            &key,
        )
        .expect("seed the daemon key");
        let escrow = escrow_dir.path().join("daemon-db.key.escrow");
        std::fs::write(&escrow, key).expect("write the escrow");
        let log = run.log("encrypt-database.log");
        let status = run
            .ah(&log)
            .args(["server", "encrypt-database", "--db-path"])
            .arg(&run.database)
            .arg("--backup")
            .arg(escrow_dir.path().join("daemon.sqlite.pre-encrypt"))
            .arg("--key-escrow")
            .arg(&escrow)
            .arg("--server-is-stopped")
            .stdin(Stdio::null())
            .status()
            .expect("run ah server encrypt-database");
        assert!(
            status.success(),
            "the gated conversion failed{}",
            run.diagnostics()
        );
    }
    let server = start_daemon(&run);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !std::fs::read_to_string(run.daemon.log_file())
        .unwrap_or_default()
        .contains(ENCRYPTED)
    {
        assert!(
            Instant::now() < deadline,
            "the daemon did not report the keyed file{}\n{}",
            run.diagnostics(),
            std::fs::read_to_string(run.daemon.log_file()).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&run.database).expect("header"),
        "the file is encrypted"
    );

    // The test, a process outside any sandbox, holds the key as any such
    // process may, to queue the events the readers must deliver.
    ah_notification_routing::store::install_sqlite_connect_hook(
        ah_local_db::daemon_db_key::key_sqlite_connect_options_or_log,
    );
    ah_local_db::daemon_db_key::install_daemon_database_key(
        &run.database,
        ah_local_db::SymmetricKey::from_bytes(daemon_key(&run)),
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (queue, pool) = queue(&runtime, &run);

    // 2 and 3. A direct, sandboxed launch with the stand-in agent.
    git(&run.workspace, &["init", "-q", "-b", "main"]);
    git(
        &run.workspace,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@test.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let stand_in = write_stand_in(&run);
    let launch_log = run.log("launch.log");
    let mut launch = run.ah(&launch_log);
    launch
        .current_dir(&run.workspace)
        .env("AH_CLAUDE_BINARY", &stand_in)
        .env("ANTHROPIC_API_KEY", FAKE_ANTHROPIC_API_KEY)
        .env_remove("AH_RECORDINGS_DIR_OVERRIDE")
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("AH_RECORD_OUT_FILE");
    for name in [
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_API_KEY_FILE",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "AH_CLAUDE_CREDENTIALS_JSON_FILE",
    ] {
        launch.env_remove(name);
    }
    let mut launch = launch
        .args([
            "claude",
            "--non-interactive",
            "--no-viewer",
            "--working-copy",
            "in-place",
        ])
        .arg("--cwd")
        .arg(&run.workspace)
        .arg("find the defect")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(run.log("launch.stdout")).expect("stdout log"))
        .stderr(std::fs::File::create(run.log("launch.stderr")).expect("stderr log"))
        .spawn()
        .expect("spawn ah claude");
    let launched = wait_for_file(
        &run.records.join("session"),
        Duration::from_secs(180),
        &mut launch,
        &run,
    );
    let for_monitor = append(
        &runtime,
        &queue,
        &launched,
        "sds3-e2e: the release build passed",
    );
    std::fs::write(run.records.join("go"), "go").expect("release the stand-in");
    let deadline = Instant::now() + LAUNCH_WITHIN;
    let status = loop {
        if let Some(status) = launch.try_wait().expect("poll the launch") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = launch.kill();
            panic!("the launch did not finish{}", run.diagnostics());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(
        status.success(),
        "the direct launch succeeds against the stand-in ({status}){}",
        run.diagnostics()
    );
    let read = |name: &str| std::fs::read_to_string(run.records.join(name)).unwrap_or_default();
    let probes = read("probes");
    for expected in [
        "sandbox-marker=1",
        "injected-keys-env=\n",
        "database-unreadable",
    ] {
        assert!(
            probes.contains(expected),
            "the agent ran sandboxed and could reach neither key nor file: {expected:?} in\n\
             {probes}{}",
            run.diagnostics()
        );
    }
    assert!(
        !probes.contains("key-readable"),
        "a key file is readable in the sandbox\n{probes}"
    );
    assert!(
        streamed_ids(&read("monitor.out")).contains(&for_monitor),
        "the sandboxed monitor streamed the queued event through its launch's endpoint{}",
        run.diagnostics()
    );
    assert_eq!(
        read("hook.out").trim(),
        "{}",
        "with no endpoint and no daemon route the sandboxed hook does nothing{}",
        run.diagnostics()
    );
    assert!(
        read("sandboxed-ah.log").contains("never opens the daemon"),
        "and says it never opens the file{}",
        run.diagnostics()
    );
    // The launcher settled its session in the keyed file.
    let hex = hex::encode(daemon_key(&run));
    let settled: String = {
        let connection = rusqlite::Connection::open(&run.database).expect("open");
        let _: String = connection
            .query_row(&format!("PRAGMA key = \"x'{hex}'\""), [], |row| row.get(0))
            .expect("key the connection");
        connection
            .query_row(
                "SELECT status FROM sessions WHERE id = ?1",
                [&launched],
                |row| row.get(0),
            )
            .unwrap_or_else(|error| {
                panic!(
                    "the launch registered its session in the keyed file: {error}{}",
                    run.diagnostics()
                )
            })
    };
    assert_ne!(
        settled,
        "running",
        "the launch settled its session{}",
        run.diagnostics()
    );
    assert!(
        std::fs::read_to_string(&launch_log).unwrap_or_default().contains(LOADED),
        "the direct launch loaded the key itself{}",
        run.diagnostics()
    );

    // 3, through the daemon's routes: a direct session the daemon mints, as a
    // launcher outside the sandbox asks for it (module docs), under the
    // launch's own id, which the launch then records as its session (the
    // session-queue route serves only a recorded session's rows). The order
    // is the one AQ6 needs and does not have yet (the issue in the docs).
    let requested = uuid::Uuid::new_v4().to_string();
    let (grant, control) = runtime.block_on(async {
        let mut stream = ah_ipc::connect(&run.daemon.home().join("d.sock"))
            .await
            .expect("connect to the daemon's control socket");
        let grant = ah_server::rpc::client::request_browser_session_on_stream(
            &mut stream,
            &requested,
            &[PROFILE.to_string()],
            false,
        )
        .await
        .unwrap_or_else(|error| panic!("the daemon mints a direct session: {error}"));
        (grant, stream)
    });
    let session = grant.session_id.clone();
    assert_eq!(session, requested);
    runtime.block_on(async {
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind(&session)
            .bind("running")
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(ORG)
            .execute(&pool)
            .await
            .expect("record the direct session in the keyed file");
    });
    let first = append(&runtime, &queue, &session, "sds3-e2e: builder-07 finished");
    let hook_log = run.log("marked-hook.log");
    let mut hook = marked_sandboxed(&run, &grant.env, &hook_log);
    let mut child = hook
        .args(["agent", "notification-hook", "--format", "codex"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the hook");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(POST_TOOL_USE.as_bytes())
        .expect("write the payload");
    let output = child.reliable_wait_with_output().expect("wait for the hook");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_eq!(
        delivered_ids(&stdout),
        vec![first],
        "the hook drains its session's queue through the daemon\n{stdout}{}",
        run.diagnostics()
    );
    let trail = std::fs::read_to_string(&hook_log).unwrap_or_default();
    assert!(
        trail.contains("delivered notifications") && trail.contains("\"daemon\""),
        "through the daemon's route{}",
        run.diagnostics()
    );

    let second = append(&runtime, &queue, &session, "sds3-e2e: builder-07 published");
    let monitor_log = run.log("marked-monitor.log");
    let mut monitor = marked_sandboxed(&run, &grant.env, &monitor_log)
        .args(["agent", "monitor"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(run.log("marked-monitor.stderr")).expect("stderr log"))
        .spawn()
        .expect("spawn the monitor");
    let stdout = monitor.stdout.take().expect("stdout");
    let (lines_tx, lines) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut streamed = Vec::new();
    while !streamed.contains(&second) {
        match lines.recv_timeout(Duration::from_secs(60)) {
            Ok(line) => streamed.extend(streamed_ids(&line)),
            Err(error) => {
                let _ = monitor.kill();
                panic!(
                    "the monitor streamed {streamed:?} and then nothing ({error}){}",
                    run.diagnostics()
                );
            }
        }
    }
    let _ = monitor.kill();
    let _ = monitor.wait();
    drop(control);

    // 4. The daemon stops; an offline command reads the keyed file itself.
    // It lists the registry's accounts, so the account is registered now,
    // after the launch (whose account selection it would otherwise enter).
    stop_daemon(&run, server);
    runtime.block_on(async {
        let credentials = ah_credentials::CredentialsConfig {
            ah_home_override: Some(run.daemon.home().to_path_buf()),
            ..ah_credentials::CredentialsConfig::default()
        };
        let mut registry = ah_credentials::types::AccountRegistry::new();
        registry.add_account(ah_credentials::Account::new(
            ACCOUNT.trim_start_matches("claude:").to_string(),
            ah_credentials::AgentSoftware::Claude,
        ));
        ah_credentials::storage::save_registry(&credentials, &registry)
            .await
            .expect("write the fixture registry");
    });
    let offline_log = run.log("offline.log");
    let offline = run
        .ah(&offline_log)
        .args(["credentials", "status", "--json"])
        .env("AH_DAEMON_INPROC", "1")
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run ah credentials status");
    let offline_stdout = String::from_utf8_lossy(&offline.stdout).into_owned();
    std::fs::write(
        run.log("offline.out"),
        format!(
            "{offline_stdout}\n{}",
            String::from_utf8_lossy(&offline.stderr)
        ),
    )
    .expect("record the offline output");
    assert!(
        offline.status.success() && offline_stdout.contains(ACCOUNT),
        "the offline command read the seeded window from the keyed file{}",
        run.diagnostics()
    );
    assert!(
        std::fs::read_to_string(&offline_log).unwrap_or_default().contains(LOADED),
        "the offline command loaded the key itself{}",
        run.diagnostics()
    );

    // Across the run. A refusal names the log and quotes its line, so the
    // process that was refused is known without the run's files.
    let mut logs = vec![run.daemon.log_file()];
    for dir in [&run.logs, &run.records] {
        logs.extend(
            std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()),
        );
    }
    for log in &logs {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        for refusal in REFUSALS {
            if let Some(line) = text.lines().find(|line| line.contains(refusal)) {
                panic!(
                    "no opener is refused, but {refusal:?} is in {}:\n{line}{}",
                    log.display(),
                    run.diagnostics()
                );
            }
        }
    }
    for marked in [run.records.join("sandboxed-ah.log"), hook_log, monitor_log] {
        let log = std::fs::read_to_string(&marked).unwrap_or_default();
        assert!(
            !log.contains(LOADED),
            "a sandboxed or marked process loaded the key: {}",
            marked.display()
        );
    }
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&run.database).expect("header"),
        "the file stays encrypted"
    );
    for suffix in ["", "-wal"] {
        let mut name = run.database.as_os_str().to_os_string();
        name.push(suffix);
        let bytes = std::fs::read(&name).unwrap_or_default();
        assert!(
            !bytes.windows(SENTINEL.len()).any(|w| w == SENTINEL.as_bytes()),
            "no fixture row in plaintext on disk"
        );
    }
}
