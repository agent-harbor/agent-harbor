// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3 plan step 3 (`specs/Encrypted-Chat-History-Database.md` § "Who loads
//! the daemon key", items 8 and 9): a process in an agent's sandbox reaches
//! its session's rows of an **encrypted** `daemon.sqlite` only through the
//! daemon, and never opens the file itself.
//!
//! - `ah agent notification-hook` drains its session's queue through the
//!   daemon's session-queue route (`POST /api/v1/session-queue/native-hook`).
//! - `ah agent notifications` streams its own session's queue, records its presence
//!   and its deliveries, and withdraws, through the same route's `monitor`
//!   reader.
//! - A retained snapshot's resource intent is committed, allocated and closed
//!   through `/api/v1/session-snapshot-intents`
//!   (`ah_snapshot_service::session_intents`).
//! - With no route, a sandboxed reader does nothing rather than open the file:
//!   the old in-sandbox file fallback is gone. That cell uses a **plaintext**
//!   file the reader could open (and, outside a sandbox, does), so delivering
//!   nothing can only mean it did not try.
//!
//! The daemon is the real REST application (`Server::with_state` over
//! `DefaultServerDependencies`) with its token-only session listener, over a
//! `daemon.sqlite` created encrypted under a fixed test key that only this
//! test process holds. The readers are the real `ah` binary (and, for the
//! snapshot intent, this test binary run again), each a separate process
//! marked sandboxed (`AH_AGENT_SANDBOX=1`) with keying switched on through the
//! debug test hook and an empty injected keys directory
//! (`AH_TEST_INJECTED_KEYS_DIR`): no process reaches an OS keystore, and the
//! children could not open the file even if they tried.
//!
//! **Why the marker and not the real Linux sandbox.** The daemon's route is
//! reached on its session listener, which a real sandbox reaches only through
//! a slirp uplink to the host's loopback; the static sandbox the existing
//! suites run (`notification_drain_endpoint.rs`) has no network. The real
//! sandbox's half — that it marks its workload and hides the key file — is
//! measured in `sandbox_repository_boundary.rs`
//! (`sds3_the_daemon_key_file_is_hidden_and_the_sandbox_is_marked`); what is
//! measured here is what a marked process does.
//!
//! **Mock justification.** The snapshot-intent cell's allocation, cleanup and
//! absence check are closures standing in for the ZFS daemon: the hosts these
//! suites run on have no ZFS dataset an unprivileged test may snapshot (the
//! ZFS-dataset tests are recorded as failing there,
//! `issues/2026-11-17-140-ah-cli-tests-fail-on-a-clean-agents-tree-on-nixos-ci-bare-002.org`).
//! The subject — the ledger rows written through the daemon around that call —
//! is real. Every session, token and event is an invented fixture.

#![cfg(unix)]

use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::{Database, ResourceIntentState, ResourceIntentStore, SymmetricKey};
use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, EventKind, EventSeverity,
    MONITOR_DELIVERED_READER, MonitorPresence, NewEvent,
};
use ah_process_output::ReliableWaitWithOutput;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

const AH: &str = env!("CARGO_BIN_EXE_ah");
const KIND: &str = "session.finished";
/// The single-user daemon's organization.
const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;
/// The Codex payload after a successful tool call.
const POST_TOOL_USE: &str = r#"{"hook_event_name":"PostToolUse","tool_name":"shell"}"#;
/// The child role this binary plays when it runs itself again.
const CHILD_ROLE_ENV: &str = "SDS3_SANDBOXED_CHILD_ROLE";
/// The snapshot plan's operation id the child commits.
const CHILD_OPERATION_ENV: &str = "SDS3_SANDBOXED_CHILD_OPERATION";

/// The daemon of one cell, with what the cell needs to inspect it.
struct Daemon {
    session_url: String,
    sdk_tokens: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    session_store: Arc<dyn ah_rest_server::models::SessionStore>,
    db: Arc<Database>,
    notifications: sqlx::SqlitePool,
    database: PathBuf,
    runtime: tokio::runtime::Runtime,
    temp: tempfile::TempDir,
}

/// Install the opener hooks `ah` installs at start: the notification store's
/// pools are keyed like every other opener of the file.
fn install_opener_hooks() {
    ah_notification_routing::store::install_sqlite_connect_hook(
        ah_local_db::daemon_db_key::key_sqlite_connect_options_or_log,
    );
}

impl Daemon {
    /// A daemon serving a `daemon.sqlite` created encrypted under a fixed key
    /// that only this process holds.
    fn start() -> Self {
        install_opener_hooks();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let temp = tempfile::Builder::new()
            .prefix("sds3-routes-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("tempdir");
        let database = temp.path().join("daemon.sqlite");
        let key = SymmetricKey::from_bytes([0x5D; 32]);
        runtime.block_on(async {
            let (db, keying) =
                Database::open_daemon_database(&database, &Default::default(), key.clone())
                    .await
                    .expect("create the encrypted daemon database");
            assert_eq!(keying, ah_local_db::DaemonDatabaseKeying::Keyed);
            db.close().await;
        });
        assert!(
            !ah_local_db::sqlite_file_is_plaintext(&database).expect("header"),
            "the fixture database is encrypted"
        );
        ah_local_db::daemon_db_key::install_daemon_database_key(&database, key);
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: database.to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            ..ServerConfig::default()
        };
        let (session_url, sdk_tokens, session_store, db, notifications) = runtime.block_on(async {
            let deps =
                DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
            let (state, _aborts) = deps.into_state_with_abort_handles();
            let sdk_tokens = Arc::clone(&state.sdk_tokens);
            let session_store = Arc::clone(&state.session_store);
            let db = Arc::clone(&state.db);
            let notifications = state
                .notification_routes
                .as_ref()
                .expect("the daemon opened its notification store on the keyed file")
                .pool()
                .clone();
            let server = Server::with_state(config, state).await.expect("server");
            let bound = server.bind().await.expect("bind");
            let base = format!("http://{}", bound.local_addr());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
            let session_url = ah_rest_server::data_auth::session_listener_url(
                listener.local_addr().expect("addr"),
            );
            let bound = bound.with_session_listener(listener);
            tokio::spawn(async move {
                let _ = bound.serve().await;
            });
            let http = reqwest::Client::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            loop {
                if let Ok(response) = http.get(format!("{base}/api/v1/healthz")).send().await {
                    if response.status().is_success() {
                        break;
                    }
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the daemon did not start"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            (session_url, sdk_tokens, session_store, db, notifications)
        });
        Self {
            session_url,
            sdk_tokens,
            session_store,
            db,
            notifications,
            database,
            runtime,
            temp,
        }
    }

    /// A live session of the daemon, and its capability token.
    fn session(&self) -> (String, String) {
        let id = self.runtime.block_on(async {
            self.session_store
                .create_session(&task_request())
                .await
                .expect("session")
                .pop()
                .expect("id")
        });
        let token = self.sdk_tokens.mint_session_capability_token(&id, &[]).expect("token");
        (id, token)
    }

    fn queue(&self) -> AgentEventQueue {
        queue_over(self.notifications.clone())
    }

    fn append(&self, session: &str, summary: &str) -> u64 {
        self.runtime.block_on(async {
            self.queue().append(ORG, session, event(summary)).await.expect("append").id
        })
    }

    fn position(&self, session: &str, reader: &str) -> u64 {
        self.runtime.block_on(async {
            self.queue().reader_position(ORG, session, reader).await.expect("position")
        })
    }

    fn monitor_attached(&self, session: &str) -> bool {
        self.runtime.block_on(async {
            MonitorPresence::new(self.notifications.clone())
                .attached(ORG, session, chrono::Utc::now())
                .await
                .expect("presence")
        })
    }

    fn end_session(&self, session: &str) {
        self.runtime.block_on(async {
            sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
                .bind(session)
                .execute(&self.notifications)
                .await
                .expect("end the session");
        });
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.temp.path().join(name);
        std::fs::create_dir_all(&path).expect("create a scratch directory");
        path
    }
}

/// The session queues behind `pool`, admitting [`KIND`].
fn queue_over(pool: sqlx::SqlitePool) -> AgentEventQueue {
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(
        EventKind::new(KIND).expect("kind"),
        AdmissionClass::SpawnedSessionProgress,
    );
    AgentEventQueue::new(pool, allowlist)
}

fn event(summary: &str) -> NewEvent {
    NewEvent::substrate(
        EventKind::new(KIND).expect("kind"),
        EventSeverity::Info,
        "executor:builder-07",
        summary,
    )
}

/// `ah` as a process in `session`'s sandbox runs it: marked sandboxed, keying
/// on, an empty injected keys directory, the daemon database the default
/// one, and — when `route` — the session's token and listener.
fn sandboxed_ah(
    home: &Path,
    database: &Path,
    session: &str,
    route: Option<(&str, &str)>,
    log: &Path,
) -> Command {
    let mut command = Command::new(AH);
    let keys = home.join("injected-keys");
    std::fs::create_dir_all(&keys).expect("keys directory");
    command
        .env("HOME", home)
        .env("AH_HOME", home.join("ah-home"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("AH_DAEMON_DB_PATH", database)
        .env(ah_local_db::daemon_db_key::TEST_DAEMON_DB_KEYING_ENV, "1")
        .env(ah_local_db::TEST_INJECTED_KEYS_DIR_ENV, &keys)
        .env(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV, "1")
        .env("AH_SESSION_ID", session)
        .env("AH_LOG_FILE", log)
        .env("RUST_LOG", "debug")
        .env_remove("AH_TENANT_ID")
        .env_remove("AH_USER_CONFIG_LOCATION")
        .env_remove("AH_SESSION_TOKEN")
        .env_remove("AH_DAEMON_SESSION_URL")
        .env_remove("AH_NOTIFICATION_DRAIN_SOCKET")
        .env_remove("AH_NOTIFICATION_MONITOR_SOCKET")
        .env_remove("AH_NOTIFICATION_DRAIN_SESSION_ID")
        .env_remove("GEMINI_CLI_AH_NOTIFICATION_SESSION_ID")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .env_remove("AH_TASK_MANAGER_SOCKET");
    if let Some((token, url)) = route {
        command.env("AH_SESSION_TOKEN", token).env("AH_DAEMON_SESSION_URL", url);
    }
    command
}

/// Run the hook for `session` with the Codex payload; its stdout.
fn run_hook(mut command: Command, session: &str, database: &Path, log: &Path) -> String {
    command
        .args([
            "agent",
            "notification-hook",
            "--format",
            "codex",
            "--session",
            session,
        ])
        .arg("--database")
        .arg(database)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn the hook");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(POST_TOOL_USE.as_bytes())
        .expect("write the payload");
    let output = child.reliable_wait_with_output().expect("wait for the hook");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "a hook always exits 0\nstdout: {stdout}\nstderr: {}\nlog: {}",
        String::from_utf8_lossy(&output.stderr),
        std::fs::read_to_string(log).unwrap_or_default()
    );
    stdout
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

/// The hook in a sandbox drains its session's queue through the daemon: both
/// events are delivered once, the cursor stands at the last, and the encrypted
/// file it never opened is unchanged in kind. The route serves only the
/// token's session and only the stateless readers.
#[test]
fn a_sandboxed_hook_drains_through_the_daemon_without_opening_the_file() {
    let daemon = Daemon::start();
    let (session, token) = daemon.session();
    let first = daemon.append(&session, "builder-07 finished the release build");
    let second = daemon.append(&session, "builder-07 published the release notes");
    let home = daemon.dir("home");
    let log = daemon.dir("logs").join("hook.log");

    let stdout = run_hook(
        sandboxed_ah(
            &home,
            &daemon.database,
            &session,
            Some((&token, &daemon.session_url)),
            &log,
        ),
        &session,
        &daemon.database,
        &log,
    );
    let trail = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(
        delivered_ids(&stdout),
        vec![first, second],
        "the sandboxed hook delivers its queue through the daemon\nstdout: {stdout}\nlog: {trail}"
    );
    // The log names the route (its field formatting may carry colour codes).
    assert!(
        trail.contains("delivered notifications") && trail.contains("\"daemon\""),
        "the hook says it delivered through the daemon\n{trail}"
    );
    assert_eq!(
        daemon.position(&session, ah_domain_types::notification_readers::HOOK_READER),
        second
    );

    // Drained once: a second run delivers nothing.
    let again = run_hook(
        sandboxed_ah(
            &home,
            &daemon.database,
            &session,
            Some((&token, &daemon.session_url)),
            &log,
        ),
        &session,
        &daemon.database,
        &log,
    );
    assert!(delivered_ids(&again).is_empty(), "{again}");
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&daemon.database).expect("header"),
        "the file stays encrypted"
    );

    // The route's own bounds: a token is required, and the two-phase readers
    // (which keep per-endpoint state) are not served here.
    daemon.runtime.block_on(async {
        let http = reqwest::Client::builder().no_proxy().build().expect("client");
        let root =
            ah_rest_server::data_auth::session_listener_root(&daemon.session_url).expect("root");
        let url = |reader: &str| format!("{root}api/v1/session-queue/{reader}");
        let anonymous = http
            .post(url("native-hook"))
            .json(&serde_json::json!({"protocol": 1}))
            .send()
            .await
            .expect("send");
        assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED);
        let two_phase = http
            .post(url("proxy-inject"))
            .header("Authorization", format!("AhSessionToken {token}"))
            .json(&serde_json::json!({"protocol": 1, "op": "peek"}))
            .send()
            .await
            .expect("send");
        assert_eq!(two_phase.status(), reqwest::StatusCode::NOT_FOUND);
        let named = http
            .post(url("native-hook"))
            .header("Authorization", format!("AhSessionToken {token}"))
            .json(&serde_json::json!({"protocol": 1, "session_id": "another"}))
            .send()
            .await
            .expect("send");
        let named: serde_json::Value = named.json().await.expect("json");
        assert_eq!(
            named["result"], "refused",
            "a request cannot name a session: {named}"
        );
    });
}

/// The session's own monitor in a sandbox reads its queue, records its
/// presence and its deliveries through the daemon, sees the session end, and
/// withdraws its presence, all without opening the encrypted file.
#[test]
fn a_sandboxed_monitor_streams_and_reports_presence_through_the_daemon() {
    let daemon = Daemon::start();
    let (session, token) = daemon.session();
    let first = daemon.append(&session, "review run_1 finished");
    let second = daemon.append(&session, "review run_2 finished");
    let home = daemon.dir("home");
    let log = daemon.dir("logs").join("monitor.log");

    let mut command = sandboxed_ah(
        &home,
        &daemon.database,
        &session,
        Some((&token, &daemon.session_url)),
        &log,
    );
    command
        .args(["agent", "monitor", "--session", &session])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn the monitor");
    let stdout = child.stdout.take().expect("stdout");
    let (lines_tx, lines) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut streamed = Vec::new();
    while streamed.len() < 2 {
        match lines.recv_timeout(Duration::from_secs(60)) {
            Ok(line) => {
                let event: serde_json::Value = serde_json::from_str(&line).expect("one event");
                streamed.push(event["id"].as_u64().expect("id"));
            }
            Err(error) => {
                let _ = child.kill();
                panic!(
                    "the monitor streamed {streamed:?} and then nothing ({error})\nlog: {}",
                    std::fs::read_to_string(&log).unwrap_or_default()
                );
            }
        }
    }
    assert_eq!(streamed, vec![first, second]);

    // Presence and the delivery record reached the daemon's rows.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !(daemon.monitor_attached(&session)
        && daemon.position(&session, MONITOR_DELIVERED_READER) == second)
    {
        assert!(
            Instant::now() < deadline,
            "the monitor's presence and delivery record did not reach the daemon\nlog: {}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // The session ends: the monitor sees it through the daemon and exits,
    // withdrawing its presence.
    daemon.end_session(&session);
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!(
                "the monitor did not exit after the session ended\nlog: {}",
                std::fs::read_to_string(&log).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        status.success(),
        "{status}\nlog: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    assert!(
        !daemon.monitor_attached(&session),
        "the presence is withdrawn"
    );
    assert!(!ah_local_db::sqlite_file_is_plaintext(&daemon.database).expect("header"));
}

/// RA-M7a, 3a: the recorder's injection waits on the daemon for its
/// session's queue to change (`tui-inject`, its wait alone). The wait wakes
/// on a write to its own session's queue and not on another session's; it
/// ends unchanged at its bound when nothing is written; and it records
/// nothing, so no monitor is ever marked attached by it (a monitor's
/// presence would make the injector's own claims refused). The reader's
/// other requests, a wait naming a position, and the monitor's wait without
/// one are all refused.
#[test]
fn a_tui_inject_wait_wakes_on_its_sessions_queue_and_records_no_presence() {
    use ah_notification_routing::drain_endpoint::{DrainOp, DrainRequest, DrainResponse};
    let daemon = Daemon::start();
    let (session, token) = daemon.session();
    let (other, _) = daemon.session();
    let root = ah_rest_server::data_auth::session_listener_root(&daemon.session_url).expect("root");
    let http = reqwest::Client::builder().no_proxy().build().expect("client");
    let post = |reader: &'static str, request: DrainRequest| {
        let http = http.clone();
        let url = format!("{root}api/v1/session-queue/{reader}");
        let token = token.clone();
        async move {
            let response = http
                .post(url)
                .header("Authorization", format!("AhSessionToken {token}"))
                .json(&request)
                .send()
                .await
                .expect("send");
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            response.json::<DrainResponse>().await.expect("a drain response")
        }
    };
    let version = |answer: &DrainResponse| match answer {
        DrainResponse::Waited { version, .. } => *version,
        other => panic!("not a wait's answer: {other:?}"),
    };
    let queue = daemon.queue();
    daemon.runtime.block_on(async {
        // Where the queue stands, without holding.
        let seen = version(&post("tui-inject", DrainRequest::watch(0, Duration::ZERO)).await);

        // Nothing written: the wait ends at its bound, unchanged.
        let started = Instant::now();
        let quiet = post(
            "tui-inject",
            DrainRequest::watch(seen, Duration::from_millis(400)),
        )
        .await;
        assert!(
            matches!(quiet, DrainResponse::Waited { changed: false, .. }),
            "{quiet:?}"
        );
        assert!(started.elapsed() >= Duration::from_millis(350), "it held");

        // Another session's write does not wake it; its own session's does.
        let held = tokio::spawn(post(
            "tui-inject",
            DrainRequest::watch(seen, Duration::from_secs(8)),
        ));
        tokio::time::sleep(Duration::from_millis(300)).await;
        queue.append(ORG, &other, event("another session's")).await.expect("append");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!held.is_finished(), "another session's write woke the wait");
        let written = Instant::now();
        queue.append(ORG, &session, event("its own session's")).await.expect("append");
        let woken = tokio::time::timeout(Duration::from_secs(2), held)
            .await
            .expect("the wait woke")
            .expect("join");
        assert!(
            matches!(woken, DrainResponse::Waited { changed: true, .. }),
            "{woken:?}"
        );
        assert!(
            written.elapsed() < Duration::from_millis(500),
            "woken {:?} after the write",
            written.elapsed()
        );

        // The reader only waits here, and only without a position.
        let refused = |answer: DrainResponse| {
            assert!(
                matches!(answer, DrainResponse::Refused { .. }),
                "{answer:?}"
            );
        };
        refused(post("tui-inject", DrainRequest::wait(0, seen, Duration::ZERO)).await);
        refused(post("tui-inject", DrainRequest::monitor(DrainOp::Read, Some(0))).await);
        refused(
            post(
                "tui-inject",
                DrainRequest::monitor(DrainOp::Heartbeat, Some(0)),
            )
            .await,
        );
        // And the monitor's wait names its position.
        refused(post("monitor", DrainRequest::watch(seen, Duration::ZERO)).await);
    });
    assert!(
        !daemon.monitor_attached(&session),
        "the injector's waits marked a monitor attached"
    );
    assert_eq!(
        daemon.position(&session, "monitor"),
        0,
        "no monitor position recorded"
    );
}

/// The old in-sandbox file fallback is gone. Against a **plaintext**
/// `daemon.sqlite` the readers could open, with no endpoint and no daemon
/// route: the sandboxed hook delivers nothing and moves no cursor, and the
/// sandboxed monitor refuses without streaming. The control — the same hook
/// outside a sandbox — delivers from the same file, so the sandboxed run's
/// silence is the rule, not a broken file.
#[test]
fn a_sandboxed_reader_never_falls_back_to_the_file() {
    install_opener_hooks();
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let temp = tempfile::Builder::new()
        .prefix("sds3-nofallback-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("tempdir");
    let database = temp.path().join("daemon.sqlite");
    let session = "ses-sds3-no-fallback";
    let pool = runtime.block_on(async {
        let url = format!("sqlite:{}", database.display());
        Database::open(&url, &Default::default()).await.expect("migrate").close().await;
        let store = ah_notification_routing::NotificationStore::open_at_url(&url)
            .await
            .expect("notification store");
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind(session)
            .bind("running")
            .bind("2026-11-25T00:00:00Z")
            .bind(ORG)
            .execute(store.pool())
            .await
            .expect("record the session");
        store.pool().clone()
    });
    let queued = runtime.block_on(async {
        queue_over(pool.clone())
            .append(ORG, session, event("builder-07 finished"))
            .await
            .expect("append")
            .id
    });
    assert!(ah_local_db::sqlite_file_is_plaintext(&database).expect("header"));
    let home = temp.path().join("home");
    let logs = temp.path().join("logs");
    std::fs::create_dir_all(&logs).expect("logs");
    let hook_position = || {
        runtime.block_on(async {
            queue_over(pool.clone())
                .reader_position(
                    ORG,
                    session,
                    ah_domain_types::notification_readers::HOOK_READER,
                )
                .await
                .expect("position")
        })
    };

    let log = logs.join("hook-sandboxed.log");
    let stdout = run_hook(
        sandboxed_ah(&home, &database, session, None, &log),
        session,
        &database,
        &log,
    );
    let trail = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        delivered_ids(&stdout).is_empty(),
        "a sandboxed hook with no route delivers nothing\nstdout: {stdout}\nlog: {trail}"
    );
    assert_eq!(
        hook_position(),
        0,
        "and moves no cursor in the file\nlog: {trail}"
    );
    assert!(
        trail.contains("never opens the daemon"),
        "it says why\nlog: {trail}"
    );

    let log = logs.join("monitor-sandboxed.log");
    let mut monitor = sandboxed_ah(&home, &database, session, None, &log);
    monitor
        .args(["agent", "monitor", "--session", session])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = monitor
        .spawn()
        .expect("spawn the monitor")
        .reliable_wait_with_output()
        .expect("wait for the monitor");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let trail = format!(
        "{stderr}\n{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    assert!(
        !output.status.success(),
        "the sandboxed monitor refuses\n{trail}"
    );
    assert!(output.stdout.is_empty(), "and streams nothing\n{trail}");
    assert!(trail.contains("never opens the daemon database"), "{trail}");

    // Control: outside a sandbox the same hook drains the same file.
    let log = logs.join("hook-host.log");
    let mut host = sandboxed_ah(&home, &database, session, None, &log);
    host.env_remove(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV)
        .env_remove("container");
    let stdout = run_hook(host, session, &database, &log);
    assert_eq!(
        delivered_ids(&stdout),
        vec![queued],
        "outside a sandbox the file route delivers\nlog: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
}

/// A retained snapshot's resource intent, from a process marked sandboxed
/// (this binary run again as [`sandboxed_snapshot_intent_child`]): committed,
/// its identity recorded, moved to terminating and closed, all through the
/// daemon. The child cannot open the encrypted file; the ledger rows are in
/// it afterwards.
#[test]
fn a_sandboxed_snapshot_intent_is_committed_and_closed_through_the_daemon() {
    let daemon = Daemon::start();
    let (session, token) = daemon.session();
    let operation = format!("sds3-{}", std::process::id());
    let home = daemon.dir("home");
    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "sandboxed_snapshot_intent_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ROLE_ENV, "snapshot-intent")
        .env(CHILD_OPERATION_ENV, &operation)
        .env("HOME", &home)
        .env("AH_DAEMON_DB_PATH", &daemon.database)
        .env(ah_local_db::daemon_db_key::TEST_DAEMON_DB_KEYING_ENV, "1")
        .env(
            ah_local_db::TEST_INJECTED_KEYS_DIR_ENV,
            daemon.dir("injected-keys"),
        )
        .env(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV, "1")
        .env("AH_SESSION_ID", &session)
        .env("AH_SESSION_TOKEN", &token)
        .env("AH_DAEMON_SESSION_URL", &daemon.session_url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run the sandboxed child")
        .reliable_wait_with_output()
        .expect("wait for the child");
    let report = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "the sandboxed child failed\n{report}"
    );
    assert!(
        report.contains("1 passed"),
        "the child ran its cell\n{report}"
    );

    let token_of = format!("zfs-retained-snapshot-{operation}");
    let intent = daemon.runtime.block_on(async {
        ResourceIntentStore::new(daemon.db.pool())
            .get_by_token(&token_of)
            .await
            .expect("read the ledger")
            .expect("the intent is in the daemon's ledger")
    });
    assert_eq!(intent.state, ResourceIntentState::Terminated, "{intent:?}");
    assert_eq!(
        intent.resource_identity.as_deref(),
        Some(intent.planned_name.as_str())
    );
    assert_eq!(intent.resource_kind, "persistent-retained-snapshot");
}

/// The child half of
/// [`a_sandboxed_snapshot_intent_is_committed_and_closed_through_the_daemon`]:
/// runs only when that cell runs this binary again with the child role.
#[tokio::test]
#[ignore = "the sandboxed child of a_sandboxed_snapshot_intent_is_committed_and_closed_through_the_daemon"]
async fn sandboxed_snapshot_intent_child() {
    use ah_snapshot_service::session_intents::{
        RetainedSnapshotIntentPlan, SessionSnapshotIntents,
    };
    if std::env::var(CHILD_ROLE_ENV).as_deref() != Ok("snapshot-intent") {
        return;
    }
    assert!(ah_local_db::daemon_db_key::process_runs_in_agent_sandbox());
    // This process cannot open the file: it holds no key and, marked
    // sandboxed, never loads one.
    let database = PathBuf::from(std::env::var("AH_DAEMON_DB_PATH").expect("database"));
    match Database::open_sqlite_path(&database, &Default::default()).await {
        Err(ah_local_db::Error::EncryptedWithoutKey { .. }) => {}
        other => panic!(
            "a sandboxed process opened the daemon database: {:?}",
            other.map(|_| ())
        ),
    }

    let operation = std::env::var(CHILD_OPERATION_ENV).expect("operation");
    let branch_id = format!("retained-snapshot-{operation}");
    let plan = RetainedSnapshotIntentPlan {
        planned_name: ah_fs_snapshots::resource_provider::zfs_identity::plan_snapshot_name(
            "tank/sds3-fixture",
            &branch_id,
        ),
        branch_id: branch_id.clone(),
        idempotency_token: format!("zfs-retained-snapshot-{operation}"),
    };
    let intents = SessionSnapshotIntents::from_env().expect("the session's route");
    let planned = plan.planned_name.clone();
    let (allocated, intent) = intents
        .provision(&plan, |intent| async move {
            assert_eq!(intent.state, "creating", "allocated only after R1");
            Ok((planned.clone(), planned))
        })
        .await
        .expect("provision through the daemon");
    assert_eq!(allocated, plan.planned_name);
    assert_eq!(intent.state, "running");
    assert_eq!(
        intent.resource_identity.as_deref(),
        Some(plan.planned_name.as_str())
    );

    // Idempotent: committing the same plan again answers the same intent.
    assert_eq!(
        intents.commit(&plan).await.expect("commit again").id,
        intent.id
    );

    let closed = intents
        .retire(
            &plan.planned_name,
            &branch_id,
            &plan.idempotency_token,
            |intent| async move {
                assert_eq!(
                    intent.state, "terminating",
                    "cleaned up only after terminating"
                );
                Ok(())
            },
            |_| async { Ok(true) },
        )
        .await
        .expect("retire through the daemon");
    assert_eq!(closed.state, "terminated");

    // The route touches only a retained snapshot's exact plan.
    let mut foreign = plan.clone();
    foreign.idempotency_token = "zfs-retained-snapshot-another".to_string();
    assert!(intents.commit(&foreign).await.is_err());
}

fn task_request() -> ah_rest_api_contract::CreateTaskRequest {
    use ah_rest_api_contract::{OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType};
    ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS3 sandboxed routes fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds3-routes-fixture".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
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
        labels: std::collections::HashMap::new(),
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
