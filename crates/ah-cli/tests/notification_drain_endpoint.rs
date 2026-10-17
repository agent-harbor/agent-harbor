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

use std::collections::BTreeSet;
#[cfg(target_os = "linux")]
use std::io::Write as _;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

use ah_agents::notification_capability::MAX_EVENTS_PER_DELIVERY;
use ah_cli::notification_drain::{
    DrainResponse, NotificationDrainEndpoint, NotificationDrainScope, QueueDrain,
    drain_session_queue, request_drain,
};
use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, EventKind, EventSeverity, NewEvent,
    NotificationStore,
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
/// sandbox sees it — read-only, like a real daemon database under `$HOME` —
/// instead of hiding it behind its private `/tmp`: the regression is the
/// *write* being denied, not the file being invisible.
struct Ledger {
    /// The scratch directory `database` lives in. Held, not read: dropping
    /// it deletes the directory, so it must outlive every test on every
    /// platform, while the only read (`dir`) is Linux-only.
    #[allow(dead_code)]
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

    async fn append(&self, org_id: &str, session_id: &str, summary: &str) -> u64 {
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            EventKind::new(KIND).expect("kind"),
            AdmissionClass::SpawnedSessionProgress,
        );
        AgentEventQueue::new(self.store.pool().clone(), allowlist)
            .append(
                org_id,
                session_id,
                NewEvent::substrate(
                    EventKind::new(KIND).expect("kind"),
                    EventSeverity::Info,
                    "executor:builder-02",
                    summary,
                ),
            )
            .await
            .expect("append")
            .id
    }

    /// Bind the production endpoint for `session_id` in `org_id`.
    fn bind(&self, session_id: &str, org_id: &str) -> NotificationDrainEndpoint {
        NotificationDrainEndpoint::bind(NotificationDrainScope {
            session_id: session_id.to_string(),
            org_id: org_id.to_string(),
            database: self.database.clone(),
        })
        .expect("bind the production drain endpoint")
    }

    #[cfg(target_os = "linux")]
    fn dir(&self, name: &str) -> PathBuf {
        let path = self.root.path().join(name);
        std::fs::create_dir_all(&path).expect("create a scratch directory");
        path
    }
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
    let output = child.wait_with_output().expect("wait for the hook");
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
async fn test_statically_sandboxed_hook_delivers_through_the_drain_endpoint() {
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
    std::fs::write(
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
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in executable");
    path
}

/// Run `ah sandbox --mode static --no-escape -- ah agent start --agent codex`
/// with the stand-in Codex, and return what the installed hook printed.
///
/// `AH_HOME` holds the daemon database and is **not** writable in the sandbox;
/// only its `agents/` directory is (`--mount-rw`), because the launcher must
/// write the agent's home there. That is the configuration in which the launch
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
        .output()
        .expect("git init");
    assert!(git.status.success(), "git init failed: {git:?}");
    let codex = fake_codex(&bin);
    let ah_home = ledger.database.parent().expect("AH_HOME").to_path_buf();
    let agents = ah_home.join("agents");
    std::fs::create_dir_all(&agents).expect("create the agents directory");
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
        .arg(&agents)
        .args(declared_session.map(|session| format!("--session-id={session}")))
        .args(["--", AH, "agent", "start", "--agent", "codex"])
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
    let output = command.output().expect("run ah sandbox");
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
