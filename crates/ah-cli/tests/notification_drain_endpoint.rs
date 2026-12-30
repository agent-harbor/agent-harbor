// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The sandbox cells in this file are `#[cfg(target_os = "linux")]`, but the
// helpers they call -- `Ledger::dir`, `run_hook`, `socket_dir_visible_to_the_sandbox`,
// `AH`, `POST_TOOL_USE` -- are compiled on every platform. rustc's dead-code
// pass therefore walks the whole chain on macOS and reports each one unused,
// which `-D warnings` turns into a failure of the entire `ah-cli` test build
// there, blocking every commit from a macOS checkout.
//
// A file-level allow rather than an attribute per item: the dead set is one
// connected cluster behind those cells, and gating the items instead breaks the
// build, because the code referencing them is compiled even where it is
// unreachable.
#![allow(dead_code)]

//! The notification hook's **drain endpoint**, over a real Unix socket, a real
//! notification store and — for the regression cell — a real static Linux
//! sandbox (`specs/Agent-Notification-Channel.md` § "The drain endpoint";
//! milestone M4).
//!
//! The residual these cells close: in the static sandbox posture every write
//! outside the workspace and `mount_rw` is denied, the hook's drain advances a
//! cursor in the daemon database, and so a statically sandboxed hook answered
//! `{}` on every tool call. The fix is an endpoint bound outside the sandbox
//! that drains on the trusted side; these cells prove that it delivers there,
//! that it cannot be steered to another session's queue, and that parallel
//! hook runs never receive one event twice.
//!
//! Nothing is faked: the endpoint, the listener, the store, the queue and the
//! `ah` binary (run as the agent would run it, inside `ah sandbox --mode static
//! --no-escape`) are the production ones. Each cell writes its trail to a
//! unique log under `target/test-logs/notification_drain_endpoint/`, printed
//! only when it fails.
//!
//! @tag notifications
//! @tag agent-notification-channel

#![cfg(unix)]

#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
#[cfg(target_os = "linux")]
use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::BTreeSet;
#[cfg(target_os = "linux")]
use std::io::Write as _;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

use ah_agents::notification_capability::hook::render_context;
use ah_agents::notification_capability::{HookFormat, MAX_EVENTS_PER_DELIVERY};
use ah_cli::notification_drain::{
    DrainReader, DrainResponse, NotificationDrainEndpoint, NotificationDrainScope, QueueDrain,
    drain_session_queue, request_drain,
};
use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, EventKind, EventSeverity, NewEvent,
    NotificationStore, SupersessionKind,
};

/// The default tenant, which is what an unauthenticated single-user deployment
/// resolves — and what the sandboxed hook resolves with no `AH_TENANT_ID`.
const ORG: &str = "00000000-0000-0000-0000-000000000000";

/// A second organization, for the cross-tenant cell.
const OTHER_ORG: &str = "44444444-4444-4444-4444-444444444444";

const KIND: &str = "session.finished";

#[cfg(target_os = "linux")]
const AH: &str = env!("CARGO_BIN_EXE_ah");

/// A migrated daemon database holding session records and their queues.
///
/// It lives under `CARGO_TARGET_TMPDIR` rather than `/tmp` so the static
/// sandbox sees its directory, like a real `$AH_HOME` under `$HOME`, instead of
/// hiding it behind its private `/tmp`. The database file itself is hidden by
/// every sandbox (`Sensitive-Data-Sources.md` § "The sandbox removes every
/// other path"), which is why every reader inside reaches it through an
/// endpoint.
struct Ledger {
    /// The scratch directory `database` lives in; dropping it deletes the
    /// directory, so it outlives every test.
    root: tempfile::TempDir,
    database: PathBuf,
    store: NotificationStore,
}

impl Ledger {
    async fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("drn-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch directory");
        let database = root.path().join("ah-home").join("daemon.sqlite");
        std::fs::create_dir_all(database.parent().expect("parent")).expect("AH_HOME");
        let url = format!("sqlite:{}", database.display());
        drop(
            ah_local_db::Database::open(&url, &Default::default())
                .await
                .expect("migrate the local database"),
        );
        let store = NotificationStore::open_at_url(&url).await.expect("migrate notifications");
        Self {
            root,
            database,
            store,
        }
    }

    async fn record_session(&self, session_id: &str, org_id: &str) {
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind(session_id)
            .bind("running")
            .bind("2026-10-16T00:00:00Z")
            .bind(org_id)
            .execute(self.store.pool())
            .await
            .expect("record a session");
    }

    /// The session queues in this database, admitting [`KIND`].
    fn queue(&self) -> AgentEventQueue {
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            EventKind::new(KIND).expect("kind"),
            AdmissionClass::SpawnedSessionProgress,
        );
        AgentEventQueue::new(self.store.pool().clone(), allowlist)
    }

    async fn append(&self, org_id: &str, session_id: &str, summary: &str) -> u64 {
        self.queue()
            .append(org_id, session_id, event(summary))
            .await
            .expect("append")
            .id
    }

    /// Bind the production hook endpoint for `session_id` in `org_id`.
    fn bind(&self, session_id: &str, org_id: &str) -> NotificationDrainEndpoint {
        self.bind_for(session_id, org_id, DrainReader::Hook)
    }

    /// Bind the production endpoint of `reader` for `session_id` in `org_id`.
    fn bind_for(
        &self,
        session_id: &str,
        org_id: &str,
        reader: DrainReader,
    ) -> NotificationDrainEndpoint {
        NotificationDrainEndpoint::bind(NotificationDrainScope::new(
            session_id,
            org_id,
            self.database.clone(),
            reader,
        ))
        .expect("bind the production drain endpoint")
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.root.path().join(name);
        std::fs::create_dir_all(&path).expect("create a scratch directory");
        path
    }
}

/// A substrate [`KIND`] event, as [`Ledger::append`] publishes it.
fn event(summary: &str) -> NewEvent {
    NewEvent::substrate(
        EventKind::new(KIND).expect("kind"),
        EventSeverity::Info,
        "executor:builder-02",
        summary,
    )
}

/// Point the socket allocator at a short directory the static sandbox can
/// see, as `ah agent start`'s sandbox arm makes the real one visible by
/// carrying its directory in. Each cell runs in its own process under
/// nextest, so the variable cannot leak between cells.
#[cfg(target_os = "linux")]
fn socket_dir_visible_to_the_sandbox(ledger: &Ledger) {
    let dir = ledger.dir("s");
    // SAFETY: set before any thread of this cell reads the environment; each
    // cell is its own process under nextest.
    unsafe { std::env::set_var("AH_SOCKET_DIR", &dir) };
}

/// The hook payload Codex sends after a successful tool call.
#[cfg(target_os = "linux")]
const POST_TOOL_USE: &str = r#"{"hook_event_name":"PostToolUse","tool_name":"shell"}"#;

/// Run `ah agent notification-hook --format codex <binding…>` with the Codex
/// payload on stdin — inside `ah sandbox --mode static --no-escape` when
/// `sandboxed`, else directly on the host — and return its stdout.
#[cfg(target_os = "linux")]
fn run_hook(
    ledger: &Ledger,
    log: &mut FailureLog,
    label: &str,
    sandboxed: bool,
    binding: &[String],
) -> String {
    let workspace = ledger.dir("ws");
    let home = ledger.dir("home");
    let mut command = if sandboxed {
        let mut command = Command::new(AH);
        command.args([
            "sandbox",
            "--mode",
            "static",
            "--no-escape",
            "--fs-snapshots",
            "disable",
            "--",
            AH,
        ]);
        command
    } else {
        Command::new(AH)
    };
    command
        .args(["agent", "notification-hook", "--format", "codex"])
        .args(binding)
        .current_dir(&workspace)
        .env("HOME", &home)
        // The hook logs to a file; inside the static sandbox only the
        // workspace is writable, so the log goes there and the trail survives.
        .env("AH_LOG_FILE", workspace.join(format!("{label}.log")))
        .env("RUST_LOG", "debug")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        .env_remove("AH_TENANT_ID")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_HOME")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SANDBOX_VIA_DAEMON")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_SESSION_SOCKET")
        .env_remove("AH_CMDTRACE_PARENT_SOCKET")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn the hook");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(POST_TOOL_USE.as_bytes())
        .expect("write the hook payload");
    let output = child.reliable_wait_with_output().expect("wait for the hook");
    log.output(label, &output);
    if let Ok(trail) = std::fs::read_to_string(workspace.join(format!("{label}.log"))) {
        log.note(&format!("{label} hook log:\n{trail}"));
    }
    assert!(
        output.status.success(),
        "{label}: the hook (or the sandbox around it) failed; a hook must exit 0"
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The ids of the `[event N]` headers in a hook's rendered output.
#[cfg(target_os = "linux")]
fn delivered_ids(stdout: &str) -> Vec<u64> {
    stdout
        .match_indices("[event ")
        .filter_map(|(at, _)| {
            stdout[at + "[event ".len()..].split(']').next().and_then(|id| id.parse().ok())
        })
        .collect()
}

/// **The regression.** A statically sandboxed hook delivers a queued event,
/// because it drains through the endpoint bound outside the sandbox.
///
/// Two controls keep it honest. The same binding *without* the endpoint, in
/// the same static sandbox, delivers nothing — so the posture really does deny
/// the database write and the cell is not passing for some other reason. And
/// the endpoint's own drain does not double-deliver: the event the sandboxed
/// hook received is gone from the queue afterwards.
///
/// Fails before the drain endpoint existed — and with the hook's endpoint
/// preference removed (`drain` ignoring `environment.endpoint`): the hook takes
/// the database route, the static sandbox denies its cursor write, and it
/// answers `{}`: "a statically sandboxed hook must deliver the queued event
/// through its drain endpoint".
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag sandbox
/// @tag e2e
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_statically_sandboxed_hook_delivers_through_the_drain_endpoint() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = FailureLog::new("notification_drain_endpoint", "static_sandbox");
    let ledger = Ledger::new().await;
    socket_dir_visible_to_the_sandbox(&ledger);
    let session = "ses-static";
    ledger.record_session(session, ORG).await;
    let first = ledger.append(ORG, session, "builder-02 finished the release build").await;

    let database = format!("--database={}", ledger.database.display());
    let session_flag = format!("--session={session}");

    // Control: the database route, inside the same static sandbox, cannot
    // drain — its cursor write is denied — and must answer the no-op output.
    let ledger_ref = &ledger;
    let control = {
        let binding = [session_flag.clone(), database.clone()];
        tokio::task::block_in_place(|| run_hook(ledger_ref, &mut log, "control", true, &binding))
    };
    log.note(&format!("control stdout: {control}"));
    assert_eq!(
        control.trim(),
        "{}",
        "control: in the static posture the hook's direct database drain must be denied, or this \
         cell proves nothing about the endpoint"
    );

    let endpoint = ledger.bind(session, ORG);
    let binding = [
        session_flag,
        database,
        format!("--endpoint={}", endpoint.socket_path().display()),
    ];
    let stdout =
        tokio::task::block_in_place(|| run_hook(ledger_ref, &mut log, "sandboxed", true, &binding));
    assert_eq!(
        delivered_ids(&stdout),
        vec![first],
        "a statically sandboxed hook must deliver the queued event through its drain endpoint: \
         {stdout}"
    );
    assert!(
        stdout.contains("builder-02 finished the release build"),
        "the event's summary must reach the agent's context: {stdout}"
    );

    // Delivered once: the trusted side advanced the cursor.
    match drain_session_queue(&ledger.database, ORG, session).await.expect("drain") {
        QueueDrain::Drained { notices, .. } => assert!(
            notices.is_empty(),
            "the event the sandboxed hook received must not be delivered again: {notices:?}"
        ),
        other => panic!("the session must still resolve: {other:?}"),
    }
}

/// A stand-in for Codex 0.162.1 (inside the verified range, so `ah agent
/// start` installs the hook): it answers the version probe and otherwise reads
/// its one `-c hooks={…}` override the way Codex does, runs the installed
/// `PostToolUse` command with Codex's payload on stdin, as Codex runs a hook
/// after a successful tool call, and records what the hook printed in
/// `hook-output.txt` in its working directory — the workspace, the one place a
/// static sandbox lets it write.
#[cfg(target_os = "linux")]
fn fake_codex(bin: &Path) -> PathBuf {
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("python3"))
        .find(|candidate| candidate.is_file())
        .expect("python3 on PATH (the dev shell provides it)");
    let path = bin.join("codex");
    ah_test_process_tree::write_executable(
        &path,
        format!(
            r#"#!{python}
import os, subprocess, sys, tomllib
if len(sys.argv) > 1 and sys.argv[1] in ("--version", "-v"):
    print("codex-cli 0.162.1")
    sys.exit(0)
args = sys.argv[1:]
out = os.path.join(os.getcwd(), "hook-output.txt")
hooks = [args[i + 1] for i in range(len(args) - 1)
         if args[i] == "-c" and args[i + 1].startswith("hooks=")]
if len(hooks) != 1:
    open(out, "w").write("NO HOOK INSTALLED: %r" % (args,))
    sys.exit(0)
command = tomllib.loads(hooks[0])["hooks"]["PostToolUse"][0]["hooks"][0]["command"]
open(out + ".command", "w").write(command)
payload = '{{"hook_event_name":"PostToolUse","tool_name":"shell"}}'
run = subprocess.run(["sh", "-c", command], input=payload, capture_output=True, text=True)
open(out, "w").write(run.stdout)
open(out + ".status", "w").write(str(run.returncode))
"#,
            python = python.display()
        ),
    )
    .expect("write the stand-in Codex");
    path
}

/// Run `ah sandbox --mode static --no-escape -- ah agent start --agent codex`
/// with the stand-in Codex, and return what the installed hook printed.
///
/// `AH_HOME` holds the daemon database and is **not** writable in the sandbox;
/// only the agent's home in it, `agents/codex/`, is (`--mount-rw`), because the
/// launcher must write there. That is the configuration in which the launch
/// works and the ledger stays out of the workload's reach — exactly where the
/// hook's own drain write is denied. `declared_session` is given to `ah
/// sandbox` as `--session-id`: the workload is declared to run as that
/// session. `ambient_session` is set as `AH_SESSION_ID` in `ah sandbox`'s
/// environment, the way an enclosing agent session's bootstrap exports it into
/// everything it runs; the nested `ah agent start` takes it as its session,
/// but it is no declaration.
#[cfg(target_os = "linux")]
fn run_agent_in_static_sandbox(
    ledger: &Ledger,
    log: &mut FailureLog,
    label: &str,
    declared_session: Option<&str>,
    ambient_session: Option<&str>,
) -> String {
    let root = ledger.dir(label);
    let workspace = root.join("ws");
    let home = root.join("home");
    let bin = root.join("bin");
    for dir in [&workspace, &home, &bin] {
        std::fs::create_dir_all(dir).expect("create a scratch directory");
    }
    let git = Command::new("git")
        .args(["init", "-q", "."])
        .current_dir(&workspace)
        .reliable_output()
        .expect("git init");
    assert!(git.status.success(), "git init failed: {git:?}");
    let codex = fake_codex(&bin);
    let ah_home = ledger.database.parent().expect("AH_HOME").to_path_buf();
    let agent_home = ah_home.join("agents").join("codex");
    std::fs::create_dir_all(&agent_home).expect("create the agent's home");
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .expect("PATH");

    let mut command = Command::new(AH);
    command
        .args([
            "sandbox",
            "--mode",
            "static",
            "--no-escape",
            "--fs-snapshots",
            "disable",
            "--mount-rw",
        ])
        .arg(&agent_home)
        .args(declared_session.map(|session| format!("--session-id={session}")))
        .args([
            "--",
            AH,
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "codex",
        ])
        .args(["--prompt", "do the task", "--working-copy", "in-place"]);
    command
        .current_dir(&workspace)
        .env("HOME", &home)
        .env("AH_HOME", &ah_home)
        .env("PATH", path)
        .env("AH_CODEX_BINARY", &codex)
        .env("OPENAI_API_KEY", "sk-notification-drain-fixture")
        .env("AH_LOG_FILE", workspace.join("ah.log"))
        .env("RUST_LOG", "debug")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_SUPERVISOR_SESSION_ID")
        .env_remove("AH_NOTIFY_SESSION_ID")
        .env_remove("AH_PARENT_SESSION_ID")
        .env_remove("AH_TENANT_ID")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SOCKET_DIR")
        .env_remove("AH_SANDBOX_VIA_DAEMON")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_SESSION_SOCKET")
        .env_remove("AH_CMDTRACE_PARENT_SOCKET")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .env_remove("AH_NOTIFICATION_DRAIN_SOCKET")
        .env_remove("AH_NOTIFICATION_DRAIN_SESSION_ID")
        .env_remove("AH_SANDBOX_SESSION_ID")
        .env_remove("IN_AGENT_SHELL")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(session) = ambient_session {
        command.env("AH_SESSION_ID", session);
    }
    let output = command.reliable_output().expect("run ah sandbox");
    log.output(label, &output);
    for name in [
        "hook-output.txt.command",
        "hook-output.txt.status",
        "ah.log",
    ] {
        if let Ok(text) = std::fs::read_to_string(workspace.join(name)) {
            log.note(&format!("{label} {name}:\n{text}"));
        }
    }
    assert!(
        output.status.success(),
        "{label}: the static-sandboxed launch failed"
    );
    std::fs::read_to_string(workspace.join("hook-output.txt"))
        .unwrap_or_else(|error| panic!("{label}: the stand-in Codex recorded no hook run: {error}"))
}

/// **The production regression, end to end.** `ah agent start`, launched by
/// `ah sandbox --mode static --no-escape` — the static posture's only
/// launcher — installs the notification hook into a stand-in Codex, which runs
/// it after a tool call; the queued event reaches the agent's context.
///
/// Nothing in the chain is pointed at the endpoint by hand. `ah sandbox
/// --session-id`, outside the sandbox, binds the drain endpoint for the
/// declared session, carries its directory in (it is allocated under the
/// session runtime directory, which the static sandbox otherwise hides) and
/// hands it down; the nested `ah agent start` — inside, where an endpoint of
/// its own would be denied the same write — binds the hook to it.
///
/// The control is the same launch with the session only **ambient** — set as
/// `AH_SESSION_ID`, the way an enclosing agent's bootstrap exports it — and no
/// declaration. The nested `ah agent start` still runs as that session and
/// installs the hook, but `ah sandbox` hosts nothing for an ambient session (it
/// would otherwise hand the enclosing agent's queue to any sandboxed
/// workload), so the hook takes the database route, the static sandbox denies
/// its cursor write, and the agent gets `{}`. That proves both the opt-in and
/// that the cell cannot pass because the ledger happened to be writable.
///
/// Fails before the launcher hosted the endpoint — and with
/// `bind_sandbox_drain_endpoint` returning `None`, or with `ah agent start`
/// ignoring the inherited endpoint: the hook answers `{}`: "the hook inside a
/// statically sandboxed `ah agent start` must deliver the queued event".
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag sandbox
/// @tag e2e
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn test_agent_start_in_a_static_sandbox_delivers_through_the_launchers_endpoint() {
    let mut log = FailureLog::new("notification_drain_endpoint", "static_agent_start");
    let ledger = Ledger::new().await;
    let session = "ses-static-launch";
    ledger.record_session(session, ORG).await;
    let first = ledger.append(ORG, session, "builder-02 finished the release build").await;

    let ledger_ref = &ledger;
    let control = tokio::task::block_in_place(|| {
        run_agent_in_static_sandbox(ledger_ref, &mut log, "control", None, Some(session))
    });
    log.note(&format!("control hook output: {control}"));
    assert_eq!(
        control.trim(),
        "{}",
        "control: an ambient AH_SESSION_ID must host no endpoint, and without one the hook's \
         database drain must be denied by the static sandbox, or this cell proves nothing"
    );

    let stdout = tokio::task::block_in_place(|| {
        run_agent_in_static_sandbox(ledger_ref, &mut log, "hosted", Some(session), None)
    });
    assert_eq!(
        delivered_ids(&stdout),
        vec![first],
        "the hook inside a statically sandboxed `ah agent start` must deliver the queued event: \
         {stdout}"
    );
    assert!(
        stdout.contains("builder-02 finished the release build"),
        "the event's summary must reach the agent's context: {stdout}"
    );
    match drain_session_queue(&ledger.database, ORG, session).await.expect("drain") {
        QueueDrain::Drained { notices, .. } => assert!(
            notices.is_empty(),
            "the delivered event must not be delivered again: {notices:?}"
        ),
        other => panic!("the session must still resolve: {other:?}"),
    }
}

/// An endpoint bound for one session drains that session's queue and no
/// other, whatever the request says.
///
/// A request naming another session, organization, database, reader or batch
/// size is refused and drains nothing; an honest request takes only the
/// bound session's events, leaving a sibling's queue untouched for its own
/// reader; and an endpoint whose session belongs to another organization
/// drains nothing at all.
///
/// Fails if the request grows a field that chooses a queue (the forged
/// request is served and session B's event is gone), if the endpoint resolves
/// the session outside its bound organization, or if its drain is not scoped
/// to the bound session.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_drain_endpoint_cannot_reach_another_sessions_queue() {
    let mut log = FailureLog::new("notification_drain_endpoint", "scoping");
    let ledger = Ledger::new().await;
    ledger.record_session("ses-a", ORG).await;
    ledger.record_session("ses-b", ORG).await;
    ledger.record_session("ses-elsewhere", OTHER_ORG).await;
    let a = ledger.append(ORG, "ses-a", "for A").await;
    let b = ledger.append(ORG, "ses-b", "for B").await;
    let elsewhere = ledger.append(OTHER_ORG, "ses-elsewhere", "for another org").await;
    let endpoint = ledger.bind("ses-a", ORG);

    // A forged request, sent raw over the socket as a sandboxed agent could.
    for forged in [
        r#"{"protocol":1,"session_id":"ses-b"}"#,
        r#"{"protocol":1,"org_id":"44444444-4444-4444-4444-444444444444"}"#,
        r#"{"protocol":1,"database":"/elsewhere.sqlite"}"#,
        r#"{"protocol":1,"reader":"monitor"}"#,
        r#"{"protocol":1,"max_events":100000}"#,
        r#"{"protocol":2}"#,
        "not json",
    ] {
        let answer = raw_exchange(endpoint.socket_path(), forged).await;
        log.note(&format!("forged {forged} -> {answer}"));
        let response: DrainResponse = serde_json::from_str(answer.trim()).expect("one response");
        assert!(
            matches!(response, DrainResponse::Refused { .. }),
            "a forged request must be refused, not served: {forged} -> {response:?}"
        );
    }

    let honest = request_drain(endpoint.socket_path()).await.expect("reach the endpoint");
    log.note(&format!("honest -> {honest:?}"));
    match honest {
        DrainResponse::Drained {
            session_id,
            notices,
            remaining,
        } => {
            assert_eq!(session_id, "ses-a");
            assert_eq!(
                notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
                vec![a],
                "the endpoint drains only the session it is bound to"
            );
            assert_eq!(remaining, 0);
        }
        other => panic!("an honest request must be served: {other:?}"),
    }

    // Session B's event and the other organization's are still waiting for
    // their own readers: nothing above reached them.
    for (org, session, id) in [(ORG, "ses-b", b), (OTHER_ORG, "ses-elsewhere", elsewhere)] {
        match drain_session_queue(&ledger.database, org, session).await.expect("drain") {
            QueueDrain::Drained { notices, .. } => assert_eq!(
                notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
                vec![id],
                "{session}'s queue must be untouched by an endpoint bound for ses-a"
            ),
            other => panic!("{session} must resolve: {other:?}"),
        }
    }

    // An endpoint bound for a session id that exists only in another
    // organization resolves nothing and drains nothing.
    let other_org_event = ledger.append(OTHER_ORG, "ses-elsewhere", "second").await;
    let cross = ledger.bind("ses-elsewhere", ORG);
    let response = request_drain(cross.socket_path()).await.expect("reach the endpoint");
    log.note(&format!("cross-org -> {response:?}"));
    assert!(
        matches!(response, DrainResponse::Refused { .. }),
        "an endpoint must resolve its session only within its bound organization: {response:?}"
    );
    match drain_session_queue(&ledger.database, OTHER_ORG, "ses-elsewhere")
        .await
        .expect("drain")
    {
        QueueDrain::Drained { notices, .. } => assert_eq!(
            notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
            vec![other_org_event]
        ),
        other => panic!("ses-elsewhere must resolve in its own organization: {other:?}"),
    }
}

/// A hook draining through its endpoint is told a **replacement** — a stalled
/// command's reminder, which restates a condition that still holds — as one,
/// and a **retraction** as one: the notices carry which (`supersession`)
/// across the socket, and the context the hook renders from them says "replaces
/// event N: the same condition still holds" for the first and "withdraws event
/// N: its condition no longer holds" for the second. Before, both rendered as
/// "withdraws", so an agent read a still-stuck command's reminder as the stall
/// being over.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_drained_replacement_is_rendered_as_a_replacement() {
    let mut log = FailureLog::new("notification_drain_endpoint", "supersession");
    let ledger = Ledger::new().await;
    let session = "ses-reminders";
    ledger.record_session(session, ORG).await;
    let queue = ledger.queue();
    // One command is still stuck: its conclusion is replaced by a reminder.
    let concluded = queue
        .append(
            ORG,
            session,
            event("command 4100 is stuck").with_correlation_id("cmd-1"),
        )
        .await
        .expect("conclude");
    let reminder = queue
        .supersede(
            ORG,
            session,
            concluded.id,
            event("command 4100 is still stuck after 3m").with_correlation_id("cmd-1"),
        )
        .await
        .expect("remind")
        .replacement;
    // Another one ended: its conclusion is retracted.
    let ended = queue
        .append(
            ORG,
            session,
            event("command 4200 is stuck").with_correlation_id("cmd-2"),
        )
        .await
        .expect("conclude");
    let retraction = queue.retract(ORG, session, ended.id).await.expect("retract").retraction;

    let endpoint = ledger.bind(session, ORG);
    let response = request_drain(endpoint.socket_path()).await.expect("reach the endpoint");
    log.note(&format!("drained -> {response:?}"));
    let DrainResponse::Drained {
        notices, remaining, ..
    } = response
    else {
        panic!("the bound session's queue must be drained: {response:?}");
    };
    assert_eq!(
        notices
            .iter()
            .map(|notice| (notice.id, notice.superseded()))
            .collect::<Vec<_>>(),
        vec![
            (
                reminder.id,
                Some((concluded.id, SupersessionKind::Replacement))
            ),
            (ended.id, None),
            (
                retraction.id,
                Some((ended.id, SupersessionKind::Retraction))
            ),
        ],
        "the endpoint carries which change each superseding notice is"
    );

    let context = render_context(HookFormat::Codex, &notices, remaining).expect("context");
    log.note(&format!("rendered:\n{context}"));
    let header = |id: u64| {
        context
            .lines()
            .find(|line| line.starts_with(&format!("[event {id}]")))
            .unwrap_or_else(|| panic!("no header for event {id} in\n{context}"))
    };
    assert!(
        header(reminder.id).contains(&format!(
            "replaces event {}: the same condition still holds",
            concluded.id
        )),
        "the reminder is a replacement: {context}"
    );
    assert!(
        !header(reminder.id).contains("withdraws"),
        "a still-stuck command's reminder must not read as withdrawing the stall: {context}"
    );
    assert!(
        header(retraction.id).contains(&format!(
            "withdraws event {}: its condition no longer holds, no action needed",
            ended.id
        )),
        "{context}"
    );
}

/// Parallel hook runs split the queue between them: every event is handed to
/// exactly one run, no batch exceeds the per-delivery bound, and nothing is
/// lost.
///
/// Fails if the endpoint stops draining through the transactional cursor (or
/// stops serializing its answers) so two connections read the same batch:
/// "event N was delivered to two hook runs".
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag integration
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_concurrent_drains_never_duplicate_an_event() {
    let mut log = FailureLog::new("notification_drain_endpoint", "concurrent");
    let ledger = Ledger::new().await;
    ledger.record_session("ses-busy", ORG).await;
    let mut appended = BTreeSet::new();
    for n in 0..40 {
        appended.insert(ledger.append(ORG, "ses-busy", &format!("event {n}")).await);
    }
    let endpoint = ledger.bind("ses-busy", ORG);
    let socket = endpoint.socket_path().to_path_buf();

    let runs: Vec<_> = (0..12)
        .map(|_| {
            let socket = socket.clone();
            tokio::spawn(async move { request_drain(&socket).await })
        })
        .collect();
    let mut seen = BTreeSet::new();
    for run in runs {
        let response = run.await.expect("join").expect("reach the endpoint");
        log.note(&format!("{response:?}"));
        let DrainResponse::Drained { notices, .. } = response else {
            panic!("every parallel run must be served: {response:?}");
        };
        assert!(
            notices.len() <= MAX_EVENTS_PER_DELIVERY,
            "a batch exceeded the bound"
        );
        for notice in notices {
            assert!(
                seen.insert(notice.id),
                "event {} was delivered to two hook runs",
                notice.id
            );
        }
    }
    assert_eq!(
        seen, appended,
        "twelve runs of at most eight cover forty events exactly once"
    );
}

/// Dropping the endpoint — what happens when the launch returns — closes the
/// socket and removes its private directory, so nothing outlives the session.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_drain_endpoint_is_torn_down_with_its_launch() {
    let ledger = Ledger::new().await;
    ledger.record_session("ses-gone", ORG).await;
    let endpoint = ledger.bind("ses-gone", ORG);
    let socket = endpoint.socket_path().to_path_buf();
    let dir = endpoint.socket_dir().to_path_buf();
    assert!(
        socket.exists(),
        "the bound socket must exist while the launch runs"
    );
    drop(endpoint);
    assert!(
        !dir.exists(),
        "the endpoint's private directory must be removed with it"
    );
    assert!(
        matches!(
            request_drain(&socket).await,
            Err(ah_cli::notification_drain::DrainClientError::Unreachable { .. })
        ),
        "a torn-down endpoint must be unreachable, which sends the hook to its fallback"
    );
}

/// Send one raw line and read the raw answer, as an untrusted peer would.
async fn raw_exchange(socket: &Path, line: &str) -> String {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let stream = tokio::net::UnixStream::connect(socket).await.expect("connect");
    let (reader, mut writer) = stream.into_split();
    writer.write_all(line.as_bytes()).await.expect("send");
    writer.write_all(b"\n").await.expect("send");
    writer.shutdown().await.expect("close the request half");
    let mut answer = String::new();
    BufReader::new(reader).read_line(&mut answer).await.expect("read the answer");
    answer
}

/// Agent Notification Channel M5: an Active Proxy note whose proxy runs inside
/// the agent's sandbox claims its events through a `proxy-inject` drain
/// endpoint bound outside. The proxy's view of the daemon database here is
/// one it cannot open at all — inside a static sandbox the cursor write is
/// denied, which leaves the proxy no database route either — so a delivered
/// note can only have come through the endpoint. The note carries the events,
/// is recorded with `route: endpoint`, and the endpoint's reader is the
/// `proxy-inject` one: the hook's position is untouched. The control, with the
/// same view and no endpoint, delivers nothing and the events stay queued; and
/// an endpoint that is gone sends the proxy back to the database route, as it
/// does the hook.
///
/// Fails if the note ignores its endpoint (the control's result, no note), if
/// the endpoint drains the hook's reader instead of the note's, or if an
/// unreachable endpoint is not answered by the database route.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_sandboxed_proxy_note_claims_through_its_drain_endpoint() {
    use ah_domain_types::proxy_note::{PROXY_INJECT_READER, ProxyNoteSpec};
    use llm_api_proxy::notification_injection::{NoteInjector, NoteWire, note_complete_body};
    use std::sync::Arc;

    let mut log = FailureLog::new("notification_drain_endpoint", "proxy-note-endpoint");
    let ledger = Ledger::new().await;
    let session = "ses-sandboxed-proxy";
    ledger.record_session(session, ORG).await;
    let first = ledger.append(ORG, session, "review run_1 finished").await;
    let second = ledger.append(ORG, session, "review run_2 finished").await;
    let endpoint = ledger.bind_for(session, ORG, DrainReader::ProxyInject);
    let unusable = ledger.root.path().join("not-visible-in-the-sandbox").join("daemon.sqlite");
    let ledger_dir = ledger.dir("capture");
    let spec = |database: PathBuf, endpoint: Option<PathBuf>, ledger_file: &str| ProxyNoteSpec {
        agent: "goose".into(),
        agent_version: None,
        session_id: session.into(),
        org_id: ORG.into(),
        database,
        ledger: Some(ledger_dir.join(ledger_file)),
        endpoint,
    };
    let body = serde_json::json!({
        "id": "msg_provider", "type": "message", "role": "assistant", "model": "m",
        "content": [{"type": "text", "text": "done"}], "stop_reason": "end_turn",
        "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}
    })
    .to_string();
    let note_of = |noted: &[u8]| -> Option<String> {
        let message: serde_json::Value = serde_json::from_slice(noted).expect("JSON");
        message["content"].as_array()?.get(1)?["text"].as_str().map(str::to_string)
    };

    // Control: no endpoint, no usable database: nothing is delivered.
    let control = Arc::new(
        NoteInjector::new(spec(unusable.clone(), None, "control.jsonl")).expect("injector"),
    );
    let noted =
        note_complete_body(control, NoteWire::AnthropicMessages, false, body.as_bytes()).await;
    log.note(&format!("control: {noted:?}"));
    assert!(
        noted.is_none(),
        "without its endpoint the proxy has no way to claim the events"
    );

    // Through the endpoint.
    let through = Arc::new(
        NoteInjector::new(spec(
            unusable.clone(),
            Some(endpoint.socket_path().to_path_buf()),
            "synthesized-turns.jsonl",
        ))
        .expect("injector"),
    );
    let noted = note_complete_body(through, NoteWire::AnthropicMessages, false, body.as_bytes())
        .await
        .expect("the note is delivered through the endpoint");
    let note = note_of(&noted).expect("a trailing note block");
    log.note(&format!("note: {note}"));
    assert_eq!(
        note,
        format!(
            "<harness-info>{KIND}: review run_1 finished</harness-info>\n\
             <harness-info>{KIND}: review run_2 finished</harness-info>"
        ),
        "one harness element per event (ANC-AREQ5)"
    );
    let record: serde_json::Value = serde_json::from_str(
        std::fs::read_to_string(ledger_dir.join("synthesized-turns.jsonl"))
            .expect("ledger")
            .lines()
            .next()
            .expect("one record"),
    )
    .expect("JSON");
    assert_eq!(record["route"], "endpoint");
    assert_eq!(
        record["notification_ids"],
        serde_json::json!([first, second])
    );

    // The endpoint advanced the note's reader, never the hook's.
    let store = &ledger.store;
    let queue = AgentEventQueue::new(store.pool().clone(), AdmissionAllowlist::new());
    let proxy = queue
        .peek_for_reader(ORG, session, PROXY_INJECT_READER, 10)
        .await
        .expect("peek");
    assert!(
        proxy.events.is_empty(),
        "the note's events are claimed: {proxy:?}"
    );
    let hook = queue.peek_for_reader(ORG, session, "native-hook", 10).await.expect("peek");
    assert_eq!(hook.events.len(), 2, "the hook's position is untouched");

    // An endpoint that is gone: the database route answers instead.
    let third = ledger.append(ORG, session, "review run_3 finished").await;
    let gone = ledger.root.path().join("gone").join("drain.sock");
    let fallback = Arc::new(
        NoteInjector::new(spec(ledger.database.clone(), Some(gone), "fallback.jsonl"))
            .expect("injector"),
    );
    let noted = note_complete_body(
        fallback,
        NoteWire::AnthropicMessages,
        false,
        body.as_bytes(),
    )
    .await
    .expect("an unreachable endpoint falls back to the database");
    let note = note_of(&noted).expect("a trailing note block");
    assert_eq!(
        note,
        format!("<harness-info>{KIND}: review run_3 finished</harness-info>"),
        "event {third}"
    );
    drop(endpoint);
}

/// M5: the proxy note's endpoint speaks its two phases and nothing else, over
/// the real socket. A single-shot drain is refused (that is the hook's); a
/// peek hands the batch over without consuming it; a claim may only take
/// events of the batch a peek shows, from the position it showed; a release
/// may only undo the last claim the endpoint granted, once; a request naming a
/// session is refused; and the hook's endpoint refuses every phase.
///
/// Fails if a holder of the endpoint can skip ahead past events it was not
/// shown, rewind past its own claim, or reach another reader or session.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_proxy_note_endpoint_admits_only_its_own_two_phases() {
    use ah_cli::notification_drain::{ClaimAnswer, DrainOp, DrainRequest, exchange};
    let mut log = FailureLog::new("notification_drain_endpoint", "proxy-note-phases");
    let ledger = Ledger::new().await;
    let session = "ses-two-phase";
    ledger.record_session(session, ORG).await;
    let mut ids = Vec::new();
    for summary in ["one", "two", "three"] {
        ids.push(ledger.append(ORG, session, summary).await);
    }
    let endpoint = ledger.bind_for(session, ORG, DrainReader::ProxyInject);
    let socket = endpoint.socket_path().to_path_buf();
    let ask = |request: DrainRequest| {
        let socket = socket.clone();
        async move { exchange(&socket, &request).await.expect("an answer") }
    };
    let refused = |response: &DrainResponse| matches!(response, DrainResponse::Refused { .. });

    let single = request_drain(&socket).await.expect("an answer");
    log.note(&format!("single-shot -> {single:?}"));
    assert!(
        refused(&single),
        "the note's endpoint never drains in one shot"
    );
    for forged in [
        r#"{"protocol":1,"op":"peek","session_id":"ses-other"}"#,
        r#"{"protocol":1,"op":"peek","reader":"native-hook"}"#,
        r#"{"protocol":1,"op":"claim","from":0}"#,
        r#"{"protocol":1,"op":"peek","from":0,"to":3}"#,
    ] {
        let answer: DrainResponse =
            serde_json::from_str(raw_exchange(&socket, forged).await.trim()).expect("one response");
        assert!(refused(&answer), "{forged} must be refused: {answer:?}");
    }

    let peek = ask(DrainRequest::phase(DrainOp::Peek, None, None)).await;
    log.note(&format!("peek -> {peek:?}"));
    let DrainResponse::Peeked {
        cursor, notices, ..
    } = peek
    else {
        panic!("a peek answers with the batch: {peek:?}");
    };
    assert_eq!(cursor, 0);
    assert_eq!(notices.iter().map(|n| n.id).collect::<Vec<_>>(), ids);
    let again = ask(DrainRequest::phase(DrainOp::Peek, None, None)).await;
    assert!(
        matches!(again, DrainResponse::Peeked { ref notices, .. } if notices.len() == 3),
        "a peek consumes nothing"
    );

    let beyond = ask(DrainRequest::phase(
        DrainOp::Claim,
        Some(0),
        Some(ids[2] + 10),
    ))
    .await;
    assert!(
        refused(&beyond),
        "a claim past the shown batch is refused: {beyond:?}"
    );
    let stale = ask(DrainRequest::phase(DrainOp::Claim, Some(1), Some(ids[2]))).await;
    assert_eq!(
        stale,
        DrainResponse::Claimed {
            outcome: ClaimAnswer::Lost
        }
    );
    let unclaimed = ask(DrainRequest::phase(DrainOp::Release, Some(ids[1]), Some(0))).await;
    assert!(
        refused(&unclaimed),
        "nothing was claimed, so nothing may be released"
    );

    let claimed = ask(DrainRequest::phase(DrainOp::Claim, Some(0), Some(ids[1]))).await;
    assert_eq!(
        claimed,
        DrainResponse::Claimed {
            outcome: ClaimAnswer::Claimed
        }
    );
    let wrong = ask(DrainRequest::phase(DrainOp::Release, Some(ids[2]), Some(0))).await;
    assert!(
        refused(&wrong),
        "only the last claim may be released: {wrong:?}"
    );
    let released = ask(DrainRequest::phase(DrainOp::Release, Some(ids[1]), Some(0))).await;
    assert_eq!(released, DrainResponse::Released { released: true });
    let twice = ask(DrainRequest::phase(DrainOp::Release, Some(ids[1]), Some(0))).await;
    assert!(refused(&twice), "a claim is released once");
    let after = ask(DrainRequest::phase(DrainOp::Peek, None, None)).await;
    assert!(
        matches!(after, DrainResponse::Peeked { cursor: 0, ref notices, .. } if notices.len() == 3),
        "the released batch is queued again: {after:?}"
    );

    let hook = ledger.bind(session, ORG);
    let phased = exchange(
        hook.socket_path(),
        &DrainRequest::phase(DrainOp::Peek, None, None),
    )
    .await
    .expect("an answer");
    assert!(
        refused(&phased),
        "the hook's endpoint admits no phase: {phased:?}"
    );
}

/// M5: the proxy note's endpoint claims only the batch it last **showed**,
/// and judges the claim against what the session's own monitor delivered
/// since: a claim with no peek before it is refused; a monitor that wrote
/// part of the shown batch out (and withdrew, leaving no heartbeat) between
/// the peek and the claim makes the claim lose, and a fresh peek starts after
/// what it wrote. The hook's endpoint refuses the note's phases.
///
/// Fails if the endpoint judges a claim against a fresh read instead of the
/// batch it showed (the note would deliver what the monitor wrote out).
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_proxy_note_endpoint_claims_only_what_it_showed_and_what_no_monitor_delivered() {
    use ah_cli::notification_drain::{ClaimAnswer, DrainOp, DrainRequest, exchange};
    use ah_notification_routing::MonitorPresence;
    let mut log = FailureLog::new("notification_drain_endpoint", "proxy-note-shown-batch");
    let ledger = Ledger::new().await;
    let session = "ses-shown-batch";
    ledger.record_session(session, ORG).await;
    let mut ids = Vec::new();
    for summary in ["one", "two", "three"] {
        ids.push(ledger.append(ORG, session, summary).await);
    }
    let endpoint = ledger.bind_for(session, ORG, DrainReader::ProxyInject);
    let socket = endpoint.socket_path().to_path_buf();
    let ask = |request: DrainRequest| {
        let socket = socket.clone();
        async move { exchange(&socket, &request).await.expect("an answer") }
    };
    let refused = |response: &DrainResponse| matches!(response, DrainResponse::Refused { .. });

    let unshown = ask(DrainRequest::phase(DrainOp::Claim, Some(0), Some(ids[0]))).await;
    log.note(&format!("claim before any peek -> {unshown:?}"));
    assert!(
        refused(&unshown),
        "nothing was shown, so nothing may be claimed"
    );

    let peek = ask(DrainRequest::phase(DrainOp::Peek, None, None)).await;
    assert!(
        matches!(
            peek,
            DrainResponse::Peeked {
                cursor: 0,
                start: 0,
                ..
            }
        ),
        "{peek:?}"
    );
    let presence = MonitorPresence::new(ledger.store.pool().clone());
    presence
        .record_delivery(ORG, session, "proxy-inject", ids[0], chrono::Utc::now())
        .await
        .expect("the monitor records its delivery");
    presence.withdraw(ORG, session).await.expect("withdraw");
    let stale = ask(DrainRequest::phase(DrainOp::Claim, Some(0), Some(ids[2]))).await;
    log.note(&format!(
        "claim after the monitor wrote event 1 -> {stale:?}"
    ));
    assert_eq!(
        stale,
        DrainResponse::Claimed {
            outcome: ClaimAnswer::Lost
        },
        "the monitor wrote part of the shown batch out"
    );
    let fresh = ask(DrainRequest::phase(DrainOp::Peek, None, None)).await;
    let DrainResponse::Peeked { start, notices, .. } = &fresh else {
        panic!("a peek answers with the batch: {fresh:?}");
    };
    assert_eq!(*start, ids[0]);
    assert_eq!(notices.iter().map(|n| n.id).collect::<Vec<_>>(), ids[1..]);
    let claimed = ask(DrainRequest::phase(DrainOp::Claim, Some(0), Some(ids[2]))).await;
    assert_eq!(
        claimed,
        DrainResponse::Claimed {
            outcome: ClaimAnswer::Claimed
        }
    );

    let hook = ledger.bind(session, ORG);
    let answer = exchange(
        hook.socket_path(),
        &DrainRequest::phase(DrainOp::Peek, None, None),
    )
    .await
    .expect("an answer");
    assert!(
        refused(&answer),
        "the hook's endpoint drains in one shot only: {answer:?}"
    );
}

/// M5: the session's own monitor, inside a sandbox that denies it the database
/// write, records its presence and deliveries through a **monitor endpoint**
/// bound outside — and that endpoint admits exactly those three phases, for
/// exactly its own session, under the `monitor` reader. Over the real socket:
/// a record returns the note's position from the same transaction and writes
/// the `monitor` and `monitor-delivered` rows of the bound session only (a
/// second session in the same database, and the same session id in another
/// organization, are untouched); a position past the session's newest event is
/// recorded as the newest, so a holder cannot mark not-yet-queued events
/// delivered; a heartbeat makes the monitor attached and a withdrawal detaches
/// it; every drain or note phase, every forged key (session, organization,
/// reader, database) and every phase missing its position is refused and
/// writes nothing; and neither the hook's nor the note's endpoint admits a
/// monitor phase.
///
/// Fails if the monitor endpoint can be steered to another session, reader or
/// organization, or lets a holder skip the note past events that do not exist.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_monitor_endpoint_records_only_its_own_sessions_monitor() {
    use ah_cli::notification_drain::{DrainOp, DrainRequest, exchange};
    use ah_domain_types::proxy_note::PROXY_INJECT_READER;
    use ah_notification_routing::{MONITOR_DELIVERED_READER, MonitorPresence};
    let mut log = FailureLog::new("notification_drain_endpoint", "monitor-endpoint");
    let ledger = Ledger::new().await;
    let session = "ses-monitor-endpoint";
    let neighbour = "ses-monitor-endpoint-neighbour";
    ledger.record_session(session, ORG).await;
    ledger.record_session(neighbour, ORG).await;
    let first = ledger.append(ORG, session, "one").await;
    let second = ledger.append(ORG, session, "two").await;
    ledger.append(ORG, neighbour, "theirs").await;
    ledger.append(OTHER_ORG, session, "other tenant").await;
    let queue = AgentEventQueue::new(ledger.store.pool().clone(), AdmissionAllowlist::new());
    // The note has delivered event 1.
    assert!(
        queue
            .advance_reader_cursor(ORG, session, PROXY_INJECT_READER, 0, first)
            .await
            .expect("advance")
    );
    let rows = |org: &'static str, session: &'static str| {
        let queue = &queue;
        async move {
            let mut rows = Vec::new();
            for reader in ["monitor", MONITOR_DELIVERED_READER] {
                rows.push(queue.reader_position(org, session, reader).await.expect("row"));
            }
            rows
        }
    };
    let presence = MonitorPresence::new(ledger.store.pool().clone());
    let attached = |session: &'static str, org: &'static str| {
        let presence = presence.clone();
        async move { presence.attached(org, session, chrono::Utc::now()).await.expect("read") }
    };
    let endpoint = ledger.bind_for(session, ORG, DrainReader::Monitor);
    let socket = endpoint.socket_path().to_path_buf();
    let ask = |request: DrainRequest| {
        let socket = socket.clone();
        async move { exchange(&socket, &request).await.expect("an answer") }
    };
    let refused = |response: &DrainResponse| matches!(response, DrainResponse::Refused { .. });

    // Refused, and nothing written.
    for forged in [
        r#"{"protocol":1}"#.to_string(),
        r#"{"protocol":1,"op":"peek"}"#.to_string(),
        format!(r#"{{"protocol":1,"op":"claim","from":0,"to":{second}}}"#),
        r#"{"protocol":1,"op":"release","from":1,"to":0}"#.to_string(),
        r#"{"protocol":1,"op":"record_delivery"}"#.to_string(),
        r#"{"protocol":1,"op":"heartbeat"}"#.to_string(),
        r#"{"protocol":1,"op":"withdraw","through":1}"#.to_string(),
        r#"{"protocol":1,"op":"record_delivery","through":1,"from":0}"#.to_string(),
        format!(
            r#"{{"protocol":1,"op":"record_delivery","through":1,"session_id":"{neighbour}"}}"#
        ),
        format!(r#"{{"protocol":1,"op":"heartbeat","through":1,"org_id":"{OTHER_ORG}"}}"#),
        r#"{"protocol":1,"op":"heartbeat","through":1,"reader":"proxy-inject"}"#.to_string(),
        r#"{"protocol":1,"op":"heartbeat","through":1,"database":"/elsewhere.sqlite"}"#.to_string(),
        r#"{"protocol":2,"op":"heartbeat","through":1}"#.to_string(),
    ] {
        let answer = raw_exchange(&socket, &forged).await;
        log.note(&format!("[monitor] {forged} -> {}", answer.trim()));
        assert!(
            answer.contains(r#""result":"refused""#),
            "the monitor endpoint must refuse {forged}: {answer}"
        );
    }
    assert_eq!(rows(ORG, session).await, [0, 0], "a refusal writes nothing");

    // A record: the note's position from the same transaction, and the bound
    // session's own rows.
    let recorded = ask(DrainRequest::monitor(DrainOp::RecordDelivery, Some(second))).await;
    log.note(&format!("record_delivery({second}) -> {recorded:?}"));
    assert_eq!(
        recorded,
        DrainResponse::MonitorRecorded {
            note_position: first
        }
    );
    assert_eq!(rows(ORG, session).await, [second, second]);
    assert!(attached(session, ORG).await, "a record is a heartbeat too");
    assert_eq!(
        rows(ORG, neighbour).await,
        [0, 0],
        "another session is untouched"
    );
    assert_eq!(
        rows(OTHER_ORG, session).await,
        [0, 0],
        "the same id in another organization is untouched"
    );

    // Past the newest event: recorded as the newest.
    let ahead = ask(DrainRequest::monitor(
        DrainOp::RecordDelivery,
        Some(u64::MAX / 2),
    ))
    .await;
    log.note(&format!("record_delivery(far ahead) -> {ahead:?}"));
    assert!(
        matches!(ahead, DrainResponse::MonitorRecorded { .. }),
        "{ahead:?}"
    );
    let ahead = ask(DrainRequest::monitor(
        DrainOp::Heartbeat,
        Some(u64::MAX / 2),
    ))
    .await;
    assert_eq!(ahead, DrainResponse::Acknowledged);
    assert_eq!(
        rows(ORG, session).await,
        [second, second],
        "a monitor can only have written out events that exist"
    );
    let third = ledger.append(ORG, session, "three").await;
    let peek = queue
        .peek_for_reader_above(
            ORG,
            session,
            PROXY_INJECT_READER,
            &[MONITOR_DELIVERED_READER],
            8,
        )
        .await
        .expect("peek");
    assert_eq!(
        peek.events.iter().map(|event| event.id).collect::<Vec<_>>(),
        vec![third],
        "the note still delivers the event queued after the far-ahead record"
    );

    // Withdraw detaches; the delivery record outlives it.
    assert_eq!(
        ask(DrainRequest::monitor(DrainOp::Withdraw, None)).await,
        DrainResponse::Acknowledged
    );
    assert!(!attached(session, ORG).await);
    assert_eq!(
        queue
            .reader_position(ORG, session, MONITOR_DELIVERED_READER)
            .await
            .expect("row"),
        second
    );

    // The hook's and the note's endpoints admit no monitor phase.
    for reader in [DrainReader::Hook, DrainReader::ProxyInject] {
        let other = ledger.bind_for(neighbour, ORG, reader);
        for request in [
            DrainRequest::monitor(DrainOp::RecordDelivery, Some(1)),
            DrainRequest::monitor(DrainOp::Heartbeat, Some(1)),
            DrainRequest::monitor(DrainOp::Withdraw, None),
        ] {
            let answer = exchange(other.socket_path(), &request).await.expect("an answer");
            assert!(
                refused(&answer),
                "{reader:?}'s endpoint must refuse {request:?}: {answer:?}"
            );
        }
    }
    assert_eq!(rows(ORG, neighbour).await, [0, 0]);
}

/// The session's own monitor inside a sandbox cannot open the daemon database
/// (every sandbox hides it), so it **reads** its queue through its monitor
/// endpoint too. Over the real socket: a read answers the bound session's
/// events after the position it names — never a neighbour's or another
/// organization's — in the queue's own event shape, consumes and records
/// nothing, reports `ended` once the session ended, and hands out at most
/// `MAX_EVENTS_PER_MONITOR_READ` events with the rest as `remaining`; a read
/// without its position or with a forged key is refused, and neither the
/// hook's nor the note's endpoint admits a read.
///
/// Fails if the read can be steered to another session or organization, if it
/// moves a reader or presence row, if `ended` is reported while the session is
/// live, or if one answer is unbounded.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_monitor_endpoint_reads_only_its_own_sessions_queue() {
    use ah_cli::notification_drain::{DrainOp, DrainRequest, exchange};
    use ah_domain_types::proxy_note::PROXY_INJECT_READER;
    use ah_notification_routing::MONITOR_DELIVERED_READER;
    use ah_notification_routing::drain_endpoint::MAX_EVENTS_PER_MONITOR_READ;
    let mut log = FailureLog::new("notification_drain_endpoint", "monitor-read");
    let ledger = Ledger::new().await;
    let session = "ses-monitor-read";
    let neighbour = "ses-monitor-read-neighbour";
    ledger.record_session(session, ORG).await;
    ledger.record_session(neighbour, ORG).await;
    let first = ledger.append(ORG, session, "one").await;
    let second = ledger.append(ORG, session, "two").await;
    ledger.append(ORG, neighbour, "theirs").await;
    ledger.append(OTHER_ORG, session, "other tenant").await;
    let queue = AgentEventQueue::new(ledger.store.pool().clone(), AdmissionAllowlist::new());
    let rows = || {
        let queue = &queue;
        async move {
            let mut rows = Vec::new();
            for reader in ["monitor", MONITOR_DELIVERED_READER, PROXY_INJECT_READER] {
                rows.push(queue.reader_position(ORG, session, reader).await.expect("row"));
            }
            rows
        }
    };
    let endpoint = ledger.bind_for(session, ORG, DrainReader::Monitor);
    let socket = endpoint.socket_path().to_path_buf();
    let read = |after: u64| {
        let socket = socket.clone();
        async move {
            match exchange(&socket, &DrainRequest::monitor(DrainOp::Read, Some(after)))
                .await
                .expect("an answer")
            {
                DrainResponse::MonitorEvents {
                    session_id,
                    ended,
                    events,
                    remaining,
                } => (
                    session_id,
                    ended,
                    events.iter().map(|event| event.id).collect::<Vec<_>>(),
                    events.iter().map(|event| event.summary.clone()).collect::<Vec<_>>(),
                    remaining,
                ),
                other => panic!("a read must answer with events: {other:?}"),
            }
        }
    };

    let (scoped, ended, ids, summaries, remaining) = read(0).await;
    log.note(&format!(
        "read(0) -> {scoped} {ended} {ids:?} {summaries:?} {remaining}"
    ));
    assert_eq!(scoped, session);
    assert!(!ended, "the session is live");
    assert_eq!(ids, vec![first, second], "only the bound session's events");
    assert_eq!(summaries, vec!["one", "two"]);
    assert_eq!(remaining, 0);
    let (_, _, ids, _, _) = read(first).await;
    assert_eq!(
        ids,
        vec![second],
        "a read starts after the position it names"
    );
    assert_eq!(
        rows().await,
        [0, 0, 0],
        "a read consumes and records nothing"
    );

    for forged in [
        r#"{"protocol":1,"op":"read"}"#.to_string(),
        r#"{"protocol":1,"op":"read","through":0,"from":0}"#.to_string(),
        format!(r#"{{"protocol":1,"op":"read","through":0,"session_id":"{neighbour}"}}"#),
        format!(r#"{{"protocol":1,"op":"read","through":0,"org_id":"{OTHER_ORG}"}}"#),
        r#"{"protocol":1,"op":"read","through":0,"database":"/elsewhere.sqlite"}"#.to_string(),
    ] {
        let answer = raw_exchange(&socket, &forged).await;
        log.note(&format!("[monitor-read] {forged} -> {}", answer.trim()));
        assert!(
            answer.contains(r#""result":"refused""#),
            "the monitor endpoint must refuse {forged}: {answer}"
        );
    }
    for reader in [DrainReader::Hook, DrainReader::ProxyInject] {
        let other = ledger.bind_for(session, ORG, reader);
        let answer = exchange(
            other.socket_path(),
            &DrainRequest::monitor(DrainOp::Read, Some(0)),
        )
        .await
        .expect("an answer");
        assert!(
            matches!(answer, DrainResponse::Refused { .. }),
            "{reader:?}'s endpoint must refuse a read: {answer:?}"
        );
    }

    // Bounded: a long queue is read in batches.
    let mut appended = Vec::new();
    for index in 0..MAX_EVENTS_PER_MONITOR_READ + 3 {
        appended.push(ledger.append(ORG, session, &format!("burst {index}")).await);
    }
    let (_, _, ids, _, remaining) = read(second).await;
    assert_eq!(ids, appended[..MAX_EVENTS_PER_MONITOR_READ].to_vec());
    assert_eq!(remaining, 3);
    let (_, _, ids, _, remaining) = read(*ids.last().expect("a batch")).await;
    assert_eq!(ids, appended[MAX_EVENTS_PER_MONITOR_READ..].to_vec());
    assert_eq!(remaining, 0);

    sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ? AND org_id = ?")
        .bind(session)
        .bind(ORG)
        .execute(ledger.store.pool())
        .await
        .expect("end the session");
    let (_, ended, ids, _, _) = read(*appended.last().expect("appended")).await;
    assert!(ended, "a read after the session ended says so");
    assert!(ids.is_empty());
}

/// M5: a note the audit ledger cannot record leaves its batch queued, on both
/// claim routes — the database and the drain endpoint — because the proxy
/// gives the claim back. The ledger opens, so the injector is built, but every
/// append to it fails, after the claim: it is a FIFO whose only reader closed
/// ([`unrecordable_ledger`], every Unix) and, on Linux, also `/dev/full`.
///
/// Fails if a failed record keeps the claim (the events would be consumed but
/// never delivered).
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_note_the_ledger_cannot_record_leaves_its_batch_queued() {
    use ah_domain_types::proxy_note::{PROXY_INJECT_READER, ProxyNoteSpec};
    use llm_api_proxy::notification_injection::{NoteInjector, NoteWire, note_complete_body};
    use std::sync::Arc;

    let mut log = FailureLog::new("notification_drain_endpoint", "proxy-note-ledger-failure");
    let ledger = Ledger::new().await;
    let session = "ses-unrecordable";
    ledger.record_session(session, ORG).await;
    let event = ledger.append(ORG, session, "review run_1 finished").await;
    let endpoint = ledger.bind_for(session, ORG, DrainReader::ProxyInject);
    let body = serde_json::json!({
        "id": "msg_provider", "type": "message", "role": "assistant", "model": "m",
        "content": [{"type": "text", "text": "done"}], "stop_reason": "end_turn",
        "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}
    })
    .to_string();
    let queue = AgentEventQueue::new(ledger.store.pool().clone(), AdmissionAllowlist::new());
    let fifo = ledger.root.path().join("unrecordable").join("synthesized-turns.jsonl");
    let mut ledgers = vec![("fifo", fifo)];
    if cfg!(target_os = "linux") {
        ledgers.push(("dev-full", PathBuf::from("/dev/full")));
    }
    for (kind, ledger_path) in ledgers {
        for (route, endpoint) in [
            ("database", None),
            ("endpoint", Some(endpoint.socket_path().to_path_buf())),
        ] {
            let route = format!("{kind}/{route}");
            let spec = ProxyNoteSpec {
                agent: "goose".into(),
                agent_version: None,
                session_id: session.into(),
                org_id: ORG.into(),
                database: ledger.database.clone(),
                ledger: Some(ledger_path.clone()),
                endpoint,
            };
            let injector = Arc::new(
                if kind == "fifo" {
                    unrecordable_ledger(&ledger_path, || NoteInjector::new(spec))
                } else {
                    NoteInjector::new(spec)
                }
                .expect("injector"),
            );
            assert!(
                injector.ledger().append(&serde_json::json!({"kind": "probe"})).is_err(),
                "{route}: the ledger opened but must refuse every append"
            );
            let noted = note_complete_body(
                injector,
                NoteWire::AnthropicMessages,
                false,
                body.as_bytes(),
            )
            .await;
            log.note(&format!("{route}: {noted:?}"));
            assert!(
                noted.is_none(),
                "{route}: a note that cannot be recorded is not delivered"
            );
            let peek =
                queue.peek_for_reader(ORG, session, PROXY_INJECT_READER, 8).await.expect("peek");
            assert_eq!(peek.cursor, 0, "{route}: the claim was given back");
            assert_eq!(
                peek.events.iter().map(|e| e.id).collect::<Vec<_>>(),
                vec![event],
                "{route}: the batch stays queued"
            );
        }
    }
}

/// Run `open` — which opens the audit ledger at `path` for appending — on a
/// ledger that opens but refuses every append: a FIFO (created at `path` if
/// absent) that has a reader while `open` runs, and none afterwards. Each
/// append then fails with `EPIPE` (Rust ignores `SIGPIPE`), after the open and
/// at the append that follows the claim, as on `/dev/full`, which macOS lacks.
fn unrecordable_ledger<T>(path: &Path, open: impl FnOnce() -> T) -> T {
    use nix::sys::stat::Mode;
    use std::os::unix::fs::OpenOptionsExt as _;

    if !path.exists() {
        std::fs::create_dir_all(path.parent().expect("ledger directory")).expect("ledger dir");
        nix::unistd::mkfifo(path, Mode::S_IRUSR | Mode::S_IWUSR).expect("create the FIFO ledger");
    }
    // Without a reader, opening a FIFO for writing blocks (or fails with
    // `ENXIO` when non-blocking).
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .expect("open the FIFO ledger's reader");
    let opened = open();
    drop(reader);
    opened
}

/// The `llm-api-proxy` binary built from this tree.
///
/// Like every helper binary an integration test executes, it is prebuilt by
/// `just build-rust-test-binaries` (a dependency of the `just test-*`
/// recipes) and handed in by `scripts/rust-test-binary-env.sh` as
/// `LLM_API_PROXY_BIN`; a run outside the recipes finds it next to `ah` in the
/// same target directory. A test never runs `cargo build` itself: inside
/// `cargo nextest` that contends for the build lock and can rebuild with a
/// different feature set.
#[cfg(target_os = "linux")]
fn llm_api_proxy_binary() -> PathBuf {
    let proxy = std::env::var_os("LLM_API_PROXY_BIN")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .unwrap_or_else(|| Path::new(AH).with_file_name("llm-api-proxy"));
    assert!(
        proxy.is_file(),
        "llm-api-proxy is not built at {}; build the test helpers with `just \
         build-rust-test-binaries` (the `just test-*` recipes do)",
        proxy.display()
    );
    proxy
}

/// Run the real transparent-capture proxy (`llm-api-proxy
/// raw-tls-mitm-launch --proxy-note`) with an agent stand-in as its child,
/// inside `ah sandbox --mode static --no-escape`, the way a statically
/// sandboxed `proxy-inject` session runs. The stand-in sends two Anthropic
/// Messages requests through the proxy and records what it received. The
/// note spec names the endpoint the sandbox handed down, exactly as the
/// nested `ah agent start` puts it into the spec.
#[cfg(target_os = "linux")]
fn run_proxy_in_static_sandbox(
    ledger: &Ledger,
    log: &mut FailureLog,
    label: &str,
    declared_session: Option<&str>,
    session: &str,
) -> (Vec<String>, usize) {
    let root = ledger.dir(label);
    let workspace = root.join("ws");
    let home = root.join("home");
    for dir in [&workspace, &home] {
        std::fs::create_dir_all(dir).expect("create a scratch directory");
    }
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("python3"))
        .find(|candidate| candidate.is_file())
        .expect("python3 on PATH (the dev shell provides it)");
    let agent = workspace.join("agent.py");
    std::fs::write(
        &agent,
        r#"import http.client, json, os, ssl
ctx = ssl.create_default_context(cafile=os.environ["SSL_CERT_FILE"])
out = []
for turn in range(2):
    conn = http.client.HTTPSConnection(os.environ["MITM_HOST"], int(os.environ["MITM_PORT"]),
                                       context=ctx, timeout=60)
    # A connection to the MITM whose SNI names the provider host.
    conn.sock = ctx.wrap_socket(__import__("socket").create_connection(
        (os.environ["MITM_HOST"], int(os.environ["MITM_PORT"]))), server_hostname="api.provider.test")
    body = json.dumps({"model": "m", "max_tokens": 64, "stream": False,
                       "messages": [{"role": "user", "content": "go"}]})
    conn.request("POST", "/v1/messages", body=body,
                 headers={"Host": "api.provider.test", "content-type": "application/json",
                          "x-api-key": "sk-test"})
    out.append(conn.getresponse().read().decode())
open("responses.json", "w").write(json.dumps(out))
"#,
    )
    .expect("write the stand-in agent");
    // The provider stand-in runs inside the sandbox too: the static sandbox
    // has a network namespace of its own. It answers every request with one
    // text block and counts what it served.
    std::fs::write(
        workspace.join("upstream.py"),
        r#"import http.server, json
class Provider(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers.get("content-length", 0)))
        with open("served", "a") as served:
            served.write("x")
        body = json.dumps({"id": "msg_provider", "type": "message", "role": "assistant",
                           "model": "m", "content": [{"type": "text", "text": "done"}],
                           "stop_reason": "end_turn", "stop_sequence": None,
                           "usage": {"input_tokens": 1, "output_tokens": 1}}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
server = http.server.HTTPServer(("127.0.0.1", 0), Provider)
open("upstream.port.tmp", "w").write(str(server.server_address[1]))
__import__("os").rename("upstream.port.tmp", "upstream.port")
server.serve_forever()
"#,
    )
    .expect("write the provider stand-in");
    let spec = serde_json::json!({
        "agent": "goose", "agent_version": null, "session_id": session, "org_id": ORG,
        "database": ledger.database, "ledger": workspace.join("capture").join("synthesized-turns.jsonl"),
        "endpoint": "__ENDPOINT__",
    })
    .to_string();
    // The endpoint is the one `ah sandbox` hands the workload; without one
    // the spec names none.
    let script = format!(
        "'{python}' upstream.py & while [ ! -s upstream.port ]; do sleep 0.1; done; \
         upstream=127.0.0.1:$(cat upstream.port); \
         spec='{spec}'; if [ -n \"$AH_NOTIFICATION_PROXY_DRAIN_SOCKET\" ]; then \
         spec=$(printf '%s' \"$spec\" | sed \"s|__ENDPOINT__|$AH_NOTIFICATION_PROXY_DRAIN_SOCKET|\"); \
         else spec=$(printf '%s' \"$spec\" | sed 's|\"__ENDPOINT__\"|null|'); fi; \
         exec '{proxy}' raw-tls-mitm-launch --origin 127.0.0.1:9 --out-dir capture \
         --route \"api.provider.test=http://$upstream\" --node-connect-shim /nonexistent.js \
         --inject-curl-ca --child-env-template 'MITM_HOST={{mitm_host}}' \
         --child-env-template 'MITM_PORT={{mitm_port}}' --proxy-note \"$spec\" -- '{python}' agent.py",
        proxy = llm_api_proxy_binary().display(),
        python = python.display(),
    );
    let ah_home = ledger.database.parent().expect("AH_HOME").to_path_buf();
    let mut command = Command::new(AH);
    command
        .args([
            "sandbox",
            "--mode",
            "static",
            "--no-escape",
            "--fs-snapshots",
            "disable",
        ])
        .args(declared_session.map(|session| format!("--session-id={session}")))
        .args(["--", "sh", "-c", &script]);
    command
        .current_dir(&workspace)
        .env("HOME", &home)
        .env("AH_HOME", &ah_home)
        .env("AH_LOG_FILE", workspace.join("ah.log"))
        .env("RUST_LOG", "debug")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TENANT_ID")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SOCKET_DIR")
        .env_remove("AH_SANDBOX_VIA_DAEMON")
        .env_remove("AH_NOTIFICATION_DRAIN_SOCKET")
        .env_remove("AH_NOTIFICATION_PROXY_DRAIN_SOCKET")
        .env_remove("AH_NOTIFICATION_DRAIN_SESSION_ID")
        .env_remove("AH_SANDBOX_SESSION_ID")
        .env_remove("IN_AGENT_SHELL")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = command.reliable_output().expect("run ah sandbox");
    log.output(label, &output);
    if let Ok(text) = std::fs::read_to_string(workspace.join("ah.log")) {
        log.note(&format!("{label} ah.log:\n{text}"));
    }
    assert!(
        output.status.success(),
        "{label}: the static-sandboxed proxy launch failed"
    );
    let responses = std::fs::read_to_string(workspace.join("responses.json"))
        .unwrap_or_else(|error| panic!("{label}: the stand-in agent recorded nothing: {error}"));
    let served = std::fs::read_to_string(workspace.join("served")).unwrap_or_default().len();
    (
        serde_json::from_str(&responses).expect("the stand-in's record"),
        served,
    )
}

/// **The production path, end to end, in a real static sandbox.** The real
/// transparent-capture proxy runs inside `ah sandbox --mode static
/// --no-escape --session-id <S>` with an agent stand-in, against a daemon
/// database the sandbox sees read-only. The note spec names the
/// `proxy-inject` endpoint `ah sandbox` hosts outside and hands down
/// (`AH_NOTIFICATION_PROXY_DRAIN_SOCKET`). The queued event reaches the agent
/// in the first response's note, recorded with `route: endpoint`, the second
/// response carries no note, and the event is consumed exactly once. The
/// control declares no session, so no endpoint is hosted and the spec names
/// none: the proxy's own claim is denied by the static sandbox, nothing is
/// noted, and the event stays queued — which proves the posture really denies
/// the database route.
///
/// Fails if `ah sandbox` stops hosting the note's endpoint, if the note
/// ignores it, or if a delivered event is delivered again.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag integration
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn test_a_statically_sandboxed_proxy_delivers_its_note_through_the_hosted_endpoint() {
    use ah_domain_types::proxy_note::PROXY_INJECT_READER;
    let mut log = FailureLog::new("notification_drain_endpoint", "static_proxy_note");
    let ledger = Ledger::new().await;
    let session = "ses-static-proxy";
    ledger.record_session(session, ORG).await;
    let event = ledger.append(ORG, session, "builder-03 finished the integration run").await;
    let queue = AgentEventQueue::new(ledger.store.pool().clone(), AdmissionAllowlist::new());
    let note_of = |response: &str| -> Option<String> {
        let message: serde_json::Value = serde_json::from_str(response).ok()?;
        message["content"].as_array()?.get(1)?["text"].as_str().map(str::to_string)
    };

    let ledger_ref = &ledger;
    let (control, served) = tokio::task::block_in_place(|| {
        run_proxy_in_static_sandbox(ledger_ref, &mut log, "control", None, session)
    });
    assert_eq!(served, 2, "control: every request went upstream");
    log.note(&format!("control responses: {control:?}"));
    assert!(
        control.iter().all(|response| note_of(response).is_none()),
        "control: without the hosted endpoint the static sandbox must deny the proxy's claim, \
         or this cell proves nothing: {control:?}"
    );
    let waiting = queue.peek_for_reader(ORG, session, PROXY_INJECT_READER, 8).await.expect("peek");
    assert_eq!(
        waiting.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![event]
    );

    let (hosted, served) = tokio::task::block_in_place(|| {
        run_proxy_in_static_sandbox(ledger_ref, &mut log, "hosted", Some(session), session)
    });
    log.note(&format!("hosted responses: {hosted:?}"));
    assert_eq!(served, 2, "every request went upstream");
    let note = note_of(&hosted[0]).unwrap_or_else(|| {
        panic!("the first response inside the static sandbox must carry the note: {hosted:?}")
    });
    assert_eq!(
        note,
        format!("<harness-info>{KIND}: builder-03 finished the integration run</harness-info>"),
        "event {event}"
    );
    assert_eq!(
        note_of(&hosted[1]),
        None,
        "the event is not delivered again"
    );
    let after = queue.peek_for_reader(ORG, session, PROXY_INJECT_READER, 8).await.expect("peek");
    assert!(after.events.is_empty(), "the event is consumed: {after:?}");
    assert_eq!(
        after.cursor, event,
        "consumed exactly once, by the note's reader"
    );
}

/// Spawn the session's own `ah agent notifications` inside `ah sandbox --mode
/// static --no-escape --session-id <session>`, the way an agent of that
/// session starts it itself — no bootstrap, no flags beyond the database it
/// names (which the sandbox hides from it: `Sensitive-Data-Sources.md` § "The
/// sandbox removes every other path"). Its stdout goes to `monitor.out` in the workspace,
/// the one place the static sandbox lets it write. Returns the child and the
/// workspace.
#[cfg(target_os = "linux")]
fn spawn_monitor_in_static_sandbox(
    ledger: &Ledger,
    label: &str,
    session: &str,
) -> (std::process::Child, PathBuf) {
    spawn_monitor_in_static_sandbox_with(ledger, label, session, "")
}

/// [`spawn_monitor_in_static_sandbox`], with `monitor_args` (shell words)
/// added to the monitor's command line.
#[cfg(target_os = "linux")]
fn spawn_monitor_in_static_sandbox_with(
    ledger: &Ledger,
    label: &str,
    session: &str,
    monitor_args: &str,
) -> (std::process::Child, PathBuf) {
    let root = ledger.dir(label);
    let workspace = root.join("ws");
    let home = root.join("home");
    for dir in [&workspace, &home] {
        std::fs::create_dir_all(dir).expect("create a scratch directory");
    }
    let script = format!(
        "exec '{AH}' agent monitor --database '{}' {monitor_args} > monitor.out",
        ledger.database.display()
    );
    let mut command = Command::new(AH);
    command
        .args([
            "sandbox",
            "--mode",
            "static",
            "--no-escape",
            "--fs-snapshots",
            "disable",
        ])
        .arg(format!("--session-id={session}"))
        .args(["--", "sh", "-c", &script])
        .current_dir(&workspace)
        .env("HOME", &home)
        .env("AH_LOG_FILE", workspace.join("ah.log"))
        .env("RUST_LOG", "debug")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        // `ah sandbox` scopes the hosted endpoints to the daemon database it
        // resolves from its own environment, as for the proxy cell.
        .env("AH_HOME", ledger.database.parent().expect("AH_HOME"))
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TENANT_ID")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SOCKET_DIR")
        .env_remove("AH_SANDBOX_VIA_DAEMON")
        .env_remove("AH_NOTIFICATION_DRAIN_SOCKET")
        .env_remove("AH_NOTIFICATION_PROXY_DRAIN_SOCKET")
        .env_remove("AH_NOTIFICATION_MONITOR_SOCKET")
        .env_remove("AH_NOTIFICATION_DRAIN_SESSION_ID")
        .env_remove("AH_SANDBOX_SESSION_ID")
        .env_remove("GEMINI_CLI_AH_NOTIFICATION_SESSION_ID")
        .env_remove("IN_AGENT_SHELL")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_SESSION_SOCKET")
        .env_remove("AH_CMDTRACE_PARENT_SOCKET")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    (command.spawn().expect("spawn ah sandbox"), workspace)
}

/// The event ids the monitor has written to `monitor.out` so far.
#[cfg(target_os = "linux")]
fn monitor_wrote(workspace: &Path) -> Vec<u64> {
    std::fs::read_to_string(workspace.join("monitor.out"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|event| event["id"].as_u64())
        .collect()
}

/// **The sandboxed self-started monitor, end to end.** The session's own `ah
/// agent monitor`, started by the agent itself (no bootstrap) inside a real
/// `ah sandbox --mode static --no-escape --session-id <S>`, cannot open the
/// daemon database at all (every sandbox hides it), so it can neither read its
/// queue there nor write its presence or delivery rows. Beside it, the
/// session's Active Proxy note runs on the database route (as the managed
/// proxy does, outside the sandbox). The monitor reads and records through the
/// monitor endpoint `ah sandbox` hosts and hands down
/// (`AH_NOTIFICATION_MONITOR_SOCKET`), so the note sees it: while the monitor
/// streams events 1 and 2 the note delivers nothing, the monitor's delivery
/// row says 2, and after the monitor exits with the session the note delivers
/// only event 3. No event reaches the agent twice.
///
/// Fails before the monitor endpoint existed — and with `ah sandbox` not
/// hosting it, or the monitor not using it: the monitor can read nothing
/// (`disk I/O error` on the hidden database) and its records are denied, the
/// note sees no monitor and delivers event 1 beside it.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag sandbox
/// @tag e2e
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn test_a_statically_sandboxed_own_monitor_and_the_note_never_deliver_one_event_twice() {
    use ah_domain_types::proxy_note::ProxyNoteSpec;
    use ah_notification_routing::MONITOR_DELIVERED_READER;
    use llm_api_proxy::notification_injection::{NoteInjector, NoteWire, note_complete_body};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    const DEADLINE: Duration = Duration::from_secs(120);

    let mut log = FailureLog::new("notification_drain_endpoint", "static_own_monitor");
    let ledger = Ledger::new().await;
    let session = "ses-static-own-monitor";
    ledger.record_session(session, ORG).await;
    let ledger_dir = ledger.dir("note-ledger");
    let injector = Arc::new(
        NoteInjector::new(ProxyNoteSpec {
            agent: "goose".into(),
            agent_version: None,
            session_id: session.into(),
            org_id: ORG.into(),
            database: ledger.database.clone(),
            ledger: Some(ledger_dir.join("synthesized-turns.jsonl")),
            endpoint: None,
        })
        .expect("injector"),
    );
    let body = serde_json::json!({
        "id": "msg_provider", "type": "message", "role": "assistant", "model": "m",
        "content": [{"type": "text", "text": "done"}], "stop_reason": "end_turn",
        "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}
    })
    .to_string();
    let note_ids = |injector: Arc<NoteInjector>| {
        let body = body.clone();
        async move {
            let ledger = injector.spec().ledger.clone().expect("a ledger");
            let noted = note_complete_body(
                injector,
                NoteWire::AnthropicMessages,
                false,
                body.as_bytes(),
            )
            .await?;
            let message: serde_json::Value = serde_json::from_slice(&noted).ok()?;
            let note = message["content"][1]["text"].as_str()?.to_string();
            // The note's elements carry no event id (ANC-AREQ5): its audit
            // record names the events it delivered.
            let record = std::fs::read_to_string(&ledger)
                .expect("ledger")
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .rfind(|record| record["kind"] == "notification_note")
                .expect("a note record");
            assert_eq!(
                record["note_text"],
                note.as_str(),
                "the record is this note's"
            );
            Some(
                record["notification_ids"]
                    .as_array()
                    .expect("notification ids")
                    .iter()
                    .filter_map(serde_json::Value::as_u64)
                    .collect::<Vec<_>>(),
            )
        }
    };
    let wait_until = |workspace: &Path, ids: &[u64]| {
        let started = Instant::now();
        while started.elapsed() < DEADLINE {
            if monitor_wrote(workspace).len() >= ids.len() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let first = ledger.append(ORG, session, "one").await;
    let (mut child, workspace) = spawn_monitor_in_static_sandbox(&ledger, "own", session);
    tokio::task::block_in_place(|| wait_until(&workspace, &[first]));
    let mut noted = Vec::new();
    let during_first = note_ids(injector.clone()).await;
    log.note(&format!(
        "monitor wrote {:?}; note while it streams event 1: {during_first:?}",
        monitor_wrote(&workspace)
    ));
    noted.extend(during_first.clone().unwrap_or_default());
    let second = ledger.append(ORG, session, "two").await;
    tokio::task::block_in_place(|| wait_until(&workspace, &[first, second]));
    let during_second = note_ids(injector.clone()).await;
    noted.extend(during_second.clone().unwrap_or_default());
    let queue = AgentEventQueue::new(ledger.store.pool().clone(), AdmissionAllowlist::new());
    let delivered_row = queue
        .reader_position(ORG, session, MONITOR_DELIVERED_READER)
        .await
        .expect("row");

    sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ? AND org_id = ?")
        .bind(session)
        .bind(ORG)
        .execute(ledger.store.pool())
        .await
        .expect("end the session");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll the sandbox") {
            break Some(status);
        }
        if started.elapsed() > DEADLINE {
            let _ = child.kill();
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let output = child.reliable_wait_with_output().expect("collect the sandbox");
    log.output("sandbox", &output);
    if let Ok(text) = std::fs::read_to_string(workspace.join("ah.log")) {
        log.note(&format!("ah.log:\n{text}"));
    }
    let monitor = monitor_wrote(&workspace);
    log.note(&format!(
        "monitor wrote {monitor:?}; note during: {during_first:?} / {during_second:?}; \
         monitor-delivered row {delivered_row}; exit {status:?}"
    ));
    assert!(
        status.is_some_and(|status| status.success()),
        "the sandboxed monitor exits with its session"
    );
    assert_eq!(
        monitor,
        vec![first, second],
        "the monitor streams both events"
    );
    assert_eq!(
        during_first, None,
        "the note must see the sandboxed monitor and deliver nothing beside it"
    );
    assert_eq!(during_second, None);
    assert_eq!(
        delivered_row, second,
        "the sandboxed monitor recorded its deliveries through its endpoint"
    );

    let third = ledger.append(ORG, session, "three").await;
    let after = note_ids(injector).await;
    noted.extend(after.clone().unwrap_or_default());
    assert_eq!(
        after,
        Some(vec![third]),
        "after the monitor exits, the note delivers only what it did not"
    );
    let both: Vec<u64> = noted.iter().filter(|id| monitor.contains(id)).copied().collect();
    assert!(both.is_empty(), "delivered twice: {both:?}");
}

/// **A sandboxed monitor following another session is refused, and says
/// why.** An agent of session S, inside `ah sandbox --mode static --no-escape
/// --session-id S`, runs `ah agent notifications --session C` for a session C it
/// launched. The sandbox hides the daemon database, and the monitor endpoint
/// `ah sandbox` hosts is scoped to S, so no route reads C's queue in there
/// (`specs/Agent-Notification-Channel.md` § "The command"). The monitor exits
/// non-zero with a refusal that names the hidden database and where C's
/// progress does arrive (S's own queue), writes no event, and never reads C's
/// queue through S's endpoint.
///
/// Fails without the refusal: the monitor dies on SQLite's `disk I/O error`
/// opening the `/dev/null` bound over the database, which names neither the
/// sandbox nor the route.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag sandbox
/// @tag e2e
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn test_a_sandboxed_monitor_following_another_session_is_refused_with_its_reason() {
    use std::time::{Duration, Instant};
    const DEADLINE: Duration = Duration::from_secs(120);

    let mut log = FailureLog::new(
        "notification_drain_endpoint",
        "sandboxed_cross_session_monitor",
    );
    let ledger = Ledger::new().await;
    let own = "ses-static-supervisor";
    let child_session = "ses-static-child";
    ledger.record_session(own, ORG).await;
    ledger.record_session(child_session, ORG).await;
    ledger.append(ORG, child_session, "child progress").await;

    let (mut child, workspace) = spawn_monitor_in_static_sandbox_with(
        &ledger,
        "cross-session",
        own,
        &format!("--session '{child_session}'"),
    );
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll the sandbox") {
            break Some(status);
        }
        if started.elapsed() > DEADLINE {
            let _ = child.kill();
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let output = child.reliable_wait_with_output().expect("collect the sandbox");
    log.output("sandbox", &output);
    let ah_log = std::fs::read_to_string(workspace.join("ah.log")).unwrap_or_default();
    log.note(&format!("ah.log:\n{ah_log}"));
    let said = format!("{}\n{ah_log}", String::from_utf8_lossy(&output.stderr));
    assert!(
        status.is_some_and(|status| !status.success()),
        "the monitor refuses rather than streaming: exit {status:?}"
    );
    assert!(
        said.contains(&format!(
            "cannot follow session `{child_session}` from inside this sandbox"
        )),
        "the refusal names the session and the sandbox"
    );
    assert!(
        said.contains("hides the daemon database"),
        "the refusal names what the sandbox removed"
    );
    assert!(
        said.contains("this agent's own queue"),
        "the refusal says where a launched session's progress arrives"
    );
    assert!(
        !said.contains("disk I/O error"),
        "the monitor does not fail on the hidden file itself"
    );
    assert!(monitor_wrote(&workspace).is_empty(), "no event is written");
}

/// M6: a recorder inside a sandbox claims TUI injection's batches through a
/// `tui-inject` drain endpoint. Over the real socket, the production client
/// (`ah_notification_routing::InjectionClaimer` on its endpoint route) peeks
/// a batch that skips what the Active Proxy note delivered, claims it under
/// `tui-inject` — not the note's reader, not the hook's — and a release puts
/// it back. The endpoint refuses a single-shot drain and forged keys, the
/// note's endpoint never moves TUI injection's position, and the session's
/// own monitor, recording through its endpoint, learns how far TUI injection
/// typed (so it never streams those events again).
///
/// Fails if `DrainReader::TuiInject` is given the note's reader name (the
/// claim moves `proxy-inject`: "the claim moves TUI injection's position"),
/// or if the monitor endpoint reads only the note's position ("the monitor
/// learns how far TUI injection typed").
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_tui_inject_endpoint_claims_for_its_own_reader() {
    use ah_cli::notification_drain::{DrainOp, DrainRequest, exchange};
    use ah_domain_types::notification_readers::TUI_INJECT_FLOORS;
    use ah_domain_types::notification_readers::{HOOK_READER, PROXY_INJECT_READER};
    use ah_domain_types::tui_inject::{MAX_EVENTS_PER_INJECTION, TUI_INJECT_READER};
    use ah_notification_routing::{
        InjectionClaim, InjectionClaimer, InjectionReader, InjectionRoute,
    };
    let mut log = FailureLog::new("notification_drain_endpoint", "tui-inject-endpoint");
    let ledger = Ledger::new().await;
    let session = "ses-tui-endpoint";
    ledger.record_session(session, ORG).await;
    let mut ids = Vec::new();
    for summary in ["one", "two", "three", "four"] {
        ids.push(ledger.append(ORG, session, summary).await);
    }
    let queue = AgentEventQueue::new(ledger.store.pool().clone(), AdmissionAllowlist::new());
    // An earlier, proxied launch's note delivered event 1.
    assert!(
        queue
            .advance_reader_cursor(ORG, session, PROXY_INJECT_READER, 0, ids[0])
            .await
            .expect("note position")
    );
    let endpoint = ledger.bind_for(session, ORG, DrainReader::TuiInject);
    let socket = endpoint.socket_path().to_path_buf();
    let refused = |response: &DrainResponse| matches!(response, DrainResponse::Refused { .. });
    let single = request_drain(&socket).await.expect("an answer");
    assert!(
        refused(&single),
        "TUI injection's endpoint never drains in one shot"
    );
    for forged in [
        r#"{"protocol":1,"op":"peek","session_id":"ses-other"}"#,
        r#"{"protocol":1,"op":"peek","reader":"proxy-inject"}"#,
        r#"{"protocol":1,"op":"heartbeat","through":1}"#,
    ] {
        let answer: DrainResponse =
            serde_json::from_str(raw_exchange(&socket, forged).await.trim()).expect("one response");
        log.note(&format!("{forged} -> {answer:?}"));
        assert!(refused(&answer), "{forged} must be refused: {answer:?}");
    }

    let claimer = InjectionClaimer::new(
        InjectionReader {
            reader: TUI_INJECT_READER,
            floors: &TUI_INJECT_FLOORS,
            batch: MAX_EVENTS_PER_INJECTION,
            backstop: false,
        },
        InjectionRoute::Endpoint(socket.clone()),
    );
    let batch = claimer.peek().await.expect("peek").expect("a batch");
    log.note(&format!("peek -> {batch:?}"));
    assert_eq!(
        batch.notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
        ids[1..].to_vec(),
        "what the note delivered is skipped"
    );
    assert_eq!(claimer.claim(&batch).await, InjectionClaim::Claimed);
    let position = |reader: &'static str| {
        let queue = queue.clone();
        async move { queue.reader_position(ORG, session, reader).await.expect("position") }
    };
    assert_eq!(
        position(TUI_INJECT_READER).await,
        ids[3],
        "the claim moves TUI injection's position"
    );
    assert_eq!(
        position(PROXY_INJECT_READER).await,
        ids[0],
        "the note's is untouched"
    );
    assert_eq!(position(HOOK_READER).await, 0, "the hook's is untouched");

    // The session's own monitor, recording through its endpoint, learns how
    // far TUI injection typed.
    let monitor = ledger.bind_for(session, ORG, DrainReader::Monitor);
    let recorded = exchange(
        monitor.socket_path(),
        &DrainRequest::monitor(DrainOp::RecordDelivery, Some(ids[3])),
    )
    .await
    .expect("an answer");
    assert_eq!(
        recorded,
        DrainResponse::MonitorRecorded {
            note_position: ids[3]
        },
        "the monitor learns how far TUI injection typed"
    );
    let _ = exchange(
        monitor.socket_path(),
        &DrainRequest::monitor(DrainOp::Withdraw, None),
    )
    .await;

    assert!(claimer.release(&batch).await, "the claim is given back");
    assert_eq!(position(TUI_INJECT_READER).await, 0);
    assert!(!claimer.release(&batch).await, "a claim is given back once");

    // The note's endpoint speaks the same phases but never for TUI injection.
    let note = ledger.bind_for(session, ORG, DrainReader::ProxyInject);
    let peek = exchange(
        note.socket_path(),
        &DrainRequest::phase(DrainOp::Peek, None, None),
    )
    .await
    .expect("an answer");
    assert!(matches!(peek, DrainResponse::Peeked { .. }), "{peek:?}");
    assert_eq!(position(TUI_INJECT_READER).await, 0);
}
