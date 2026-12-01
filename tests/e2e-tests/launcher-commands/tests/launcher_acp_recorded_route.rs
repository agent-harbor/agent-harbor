// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a **recorded** ACP launch's own structured events go.
//!
//! `ah agent record -- ah agent start --agent acp` runs the Harbor ACP client
//! (`ah tui acp-client`) under a recorder. The client produces metadata the
//! PTY recorder cannot see — most importantly the `model_selected`
//! orchestration event the daemon persists as the session's model. The
//! recorder already owns the daemon's sequence counter for the session, so the
//! client sends that metadata **unsequenced, straight to the daemon's
//! task-manager socket** (the "direct route").
//!
//! The route is only correct for a socket the daemon owns. Two launch shapes
//! hand the recorder a socket that cannot be connected to at the moment the
//! client starts, and both used to end the session as a failure:
//!
//! * a local `ah task create` owns an ephemeral `tm-<pid>-<n>.sock` and exits
//!   right after it opens the task window, so the socket is gone by the time
//!   the agent starts — that socket is not the daemon's, and the direct route
//!   must not be chosen for it;
//! * a **cold** `ah agent record --task-manager-socket <daemon socket>` starts
//!   the daemon itself, so the daemon's socket appears only after the client
//!   is already running — the route must wait for it, not fail on it;
//!   but only while a daemon is running or being started: when the daemon
//!   dies, the launch must fail within seconds and say so.
//!
//! A third shape is a running daemon that serves a task-manager socket other
//! than the default one the recorder was handed: the default socket is not the
//! daemon's, so the launch must keep the daemon-client route it used before
//! the direct route existed rather than fail on a socket nobody binds.
//!
//! The cold-daemon cell also pins what the direct route exists for: the model
//! the agent reported still reaches the session's durable history.
//!
//! ## Determinism
//!
//! Only the LLM is replaced: the ACP agent is the workspace's `mock-agent`
//! playing a one-turn scenario. The launcher, recorder, ACP client, daemon and
//! multiplexer all run for real, each fixture in its own `AH_HOME`, socket
//! directory, database and tmux server. One cell puts `endpoint-probe` in
//! front of that agent to observe, from inside the sandbox, which of the
//! daemon's endpoints the workload can reach; it replaces nothing.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use launcher_commands_e2e::{private_daemon, resolve_ah_bin};

/// How long one `ah` invocation may take before its process group is killed.
const INVOCATION_BUDGET: Duration = Duration::from_secs(240);

/// How long a launched session may take to reach a terminal status.
const SETTLE_BUDGET: Duration = Duration::from_secs(150);

/// How long the daemon may take to apply metadata after the session ended.
const METADATA_BUDGET: Duration = Duration::from_secs(30);

/// How long a recorded launch whose daemon died may take to fail.
///
/// Generous against a loaded host, yet well under the two minutes the direct
/// route grants a daemon that is still starting
/// (`ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT`): a launch that
/// sits out that whole budget waiting for a daemon that is already gone is
/// the failure this bound catches.
const DEAD_DAEMON_FAILURE_BUDGET: Duration = Duration::from_secs(75);

/// The model the scenario's agent reports in its `session/new` answer, which
/// the ACP client forwards as `model_selected` metadata.
const SCENARIO_MODEL: &str = "scenario-route-model";

/// The prompt the scenario waits for and the answer it gives.
const PROMPT: &str = "route probe";
const ANSWER: &str = "ROUTE-ANSWER-5c1";

/// Every `ah` this file runs ([`Fixture::command`]) gets a scratch user
/// environment: a sandboxed launch creates the Agent Harbor directories it
/// protects or hides when they are missing, resolved from `HOME`, the XDG
/// base directories and the `AH_*` overrides, so each of them must be set
/// into the fixture (or removed), never inherited from the test runner, or a
/// launch creates them in the real home. Checked on the command itself
/// rather than by scanning the real home before and after, which proves
/// nothing: the user's live daemon writes to that home on its own.
#[test]
fn every_fixture_command_points_the_user_directories_into_the_fixture() {
    let fixture = Fixture::new("user-dirs");
    let command = fixture.command();
    let explicit: std::collections::HashMap<_, _> = command.get_envs().collect();
    let inside = |key: &str| {
        let value = explicit.get(std::ffi::OsStr::new(key))?;
        Some(value.is_none_or(|path| {
            let path = Path::new(path);
            path.starts_with(fixture.root.path()) || path.starts_with(&fixture.ah_home)
        }))
    };
    let mut offenders = Vec::new();
    for key in ["HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"] {
        // Set, and inside the fixture.
        if !matches!(explicit.get(std::ffi::OsStr::new(key)), Some(Some(_)))
            || inside(key) != Some(true)
        {
            offenders.push(key);
        }
    }
    for key in ["AH_HOME", "AH_DAEMON_DB_PATH", "AH_USER_CONFIG_LOCATION"] {
        // Removed, or set inside the fixture.
        if inside(key) != Some(true) {
            offenders.push(key);
        }
    }
    assert!(
        offenders.is_empty(),
        "the fixture's `ah` would resolve these from the test runner's environment, \
         outside the fixture: {offenders:?}; {}",
        fixture.log_reference()
    );
}

/// A local `ah task create` with an ACP agent from `.agents/config.toml` runs
/// its turn and ends `completed`.
///
/// Before the fix the recorded ACP client was told to connect directly to the
/// task-manager socket the recorder was given. Here that is the launching
/// `ah task create` process's own `tm-<pid>-<n>.sock`, and that process exits
/// as soon as the task window is open; the client's connect failed with
/// `ENOENT` and the session ended `failed`. Fails on that code at the status
/// assertion.
///
/// @tag ah-cli
/// @tag acp
/// @tag recorder
/// @tag e2e
#[test]
fn test_a_local_task_create_with_an_acp_agent_completes() {
    let fixture = Fixture::new("local-task-create");
    fixture.write_acp_default_agent();

    let created = fixture.ah(&[
        "task",
        "create",
        "--working-copy",
        "in-place",
        "--non-interactive",
        "--push-to-remote",
        "false",
        "--prompt",
        PROMPT,
    ]);
    fixture.log_output("task create", &created);
    assert!(
        created.status.success(),
        "`ah task create` opens the task window and returns; log: {}",
        fixture.log_reference()
    );

    let session = fixture.wait_for_only_session_to_settle();
    let window = fixture.capture_task_windows();
    fixture.log_text("task window", &window);
    assert_eq!(
        session["status"],
        "completed",
        "the recorded ACP session finishes its turn instead of failing on the task-manager \
         socket its exited launcher owned: {session}; log: {}",
        fixture.log_reference()
    );
}

/// A cold `ah agent record --task-manager-socket <daemon socket> -- ah agent
/// start --agent acp` succeeds, and the model the agent reported is the
/// session's model.
///
/// No daemon runs when the command starts: the recorder spawns it, so the
/// daemon's task-manager socket appears only after the ACP client has started.
/// Before the fix the client's direct connect failed with `ENOENT` and the
/// command exited 1. Fails on that code at the exit-status assertion.
///
/// The model assertion is the metadata the direct route carries: the recorder
/// alone never sees `model_selected`. It fails if the launch stops choosing the
/// direct route for the daemon's own socket.
///
/// @tag ah-cli
/// @tag acp
/// @tag recorder
/// @tag e2e
#[test]
fn test_a_cold_recorded_acp_launch_waits_for_the_daemon_socket_and_keeps_its_model() {
    let fixture = Fixture::new("cold-daemon-record");
    assert!(
        !fixture.ah_home.join("server.pid").exists(),
        "the fixture starts without a daemon"
    );
    let session_id = fixture.fresh_session_id();
    let (recorded, _) = fixture.record_cold_acp_launch(&session_id);
    fixture.log_output("agent record", &recorded);
    assert!(
        recorded.status.success(),
        "the recorded ACP launch waits for the daemon its recorder starts; log: {}",
        fixture.log_reference()
    );

    let session = fixture.wait_for_session_to_settle(&session_id);
    assert_eq!(
        session["status"],
        "completed",
        "{session}; log: {}",
        fixture.log_reference()
    );
    // The daemon applies the client's metadata from its own connection, which
    // the recorder's exit does not wait for; allow it to land.
    let session = fixture.wait_for_session_model(&session_id, SCENARIO_MODEL);
    assert_eq!(
        session["agent"]["model"],
        SCENARIO_MODEL,
        "the ACP client's model_selected metadata reached the daemon over the direct route: \
         {session}; log: {}",
        fixture.log_reference()
    );
}

/// A cold recorded ACP launch whose daemon dies while starting fails within
/// seconds, and its error names the daemon it waited for.
///
/// The twin of the cold-start cell above with one change: the daemon cannot
/// open its database, so every daemon the recorder spawns exits during
/// initialisation and the daemon's task-manager socket never appears. The
/// direct route waits for that socket only while a daemon is running or being
/// started. Before that, it waited out its whole two-minute budget in silence
/// and then failed with a bare `No such file or directory`. Fails on that code
/// at the duration assertion.
///
/// @tag ah-cli
/// @tag acp
/// @tag recorder
/// @tag e2e
#[test]
fn test_a_cold_recorded_acp_launch_fails_promptly_when_its_daemon_dies() {
    let mut fixture = Fixture::new("cold-daemon-dies");
    fixture.make_daemon_database_unopenable();
    let session_id = fixture.fresh_session_id();

    let (recorded, took) = fixture.record_cold_acp_launch(&session_id);
    fixture.log_output("agent record", &recorded);
    fixture.log_text("agent record took", &format!("{took:?}"));
    assert!(
        !recorded.status.success(),
        "no daemon ever served the session, so the launch cannot succeed; log: {}",
        fixture.log_reference()
    );
    assert!(
        took < DEAD_DAEMON_FAILURE_BUDGET,
        "the launch gives up once its daemon is gone instead of waiting out the direct route's \
         budget: it took {took:?}; log: {}",
        fixture.log_reference()
    );
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&recorded.stdout),
        String::from_utf8_lossy(&recorded.stderr)
    );
    let failure = output
        .lines()
        .find(|line| line.contains("connect direct task-manager socket"))
        .unwrap_or_default();
    assert!(
        failure.contains("for the daemon (PID file") && failure.contains("exited"),
        "the failure says it waited for the daemon and that the daemon exited: {failure:?}; \
         log: {}",
        fixture.log_reference()
    );
}

/// A recorded ACP launch handed the default task-manager socket succeeds
/// while the running daemon serves a custom one.
///
/// The daemon runs before the command starts and publishes
/// `custom-task-manager.sock`; the recorder is handed the default
/// `task-manager.sock`, which nobody binds. That socket is not the daemon's,
/// so the launch keeps the daemon-client route, as every recorded ACP launch
/// did before the direct route existed. Before that distinction the default
/// socket always counted as the daemon's: the client took the direct route,
/// found the running daemon serving another socket and gave up, and the
/// command exited 1. Fails on that code at the exit-status assertion.
///
/// @tag ah-cli
/// @tag acp
/// @tag recorder
/// @tag e2e
#[test]
fn test_a_recorded_acp_launch_beside_a_daemon_on_a_custom_socket_completes() {
    let fixture = Fixture::new("custom-daemon-socket");
    let custom = fixture.start_daemon_on_task_manager_socket("custom-task-manager.sock");
    let session_id = fixture.fresh_session_id();

    let (recorded, _) = fixture.record_cold_acp_launch(&session_id);
    fixture.log_output("agent record", &recorded);
    assert!(
        recorded.status.success(),
        "the launch keeps the daemon-client route beside a daemon serving {}; log: {}",
        custom.display(),
        fixture.log_reference()
    );
    let session = fixture.wait_for_session_to_settle(&session_id);
    assert_eq!(
        session["status"],
        "completed",
        "{session}; log: {}",
        fixture.log_reference()
    );
}

/// How long a sandboxed recorded ACP launch that reaches its daemon may take;
/// well under the Harbor ACP wrapper's 120 s connect budget, which a launch
/// whose wrapper cannot reach the socket it is handed waits out.
#[cfg(target_os = "linux")] // Only the Linux sandbox cell uses it.
const SANDBOXED_DIRECT_ROUTE_BUDGET: Duration = Duration::from_secs(90);

/// A **sandboxed** recorded ACP launch beside a running `AH_HOME` daemon
/// (`AH_HOME` set, no `AH_SOCKET_DIR`) completes, and the model the agent
/// reported reaches the session over the direct route.
///
/// The fixture's `AH_HOME` is under the host `/tmp`, which the sandbox hides,
/// and holds the agent's managed home (`$AH_HOME/agents/acp`), which the
/// launch binds read-write.
///
/// The recorder is handed a socket of its own (as a local `ah task create`'s
/// short-lived `tm-<pid>-<n>.sock` is), so the launch hands the Harbor ACP
/// wrapper the daemon's own socket ("Direct to the daemon's own socket",
/// `specs/ACP.md`). The Linux local sandbox carries only the directories of
/// the sockets the workload is handed, and refuses to carry `$AH_HOME`, which
/// holds the agents' writable managed homes. With the daemon's socket at
/// `$AH_HOME/task-manager.sock` the wrapper could not reach it: it waited its
/// whole 120 s connect budget and the launch exited 1 (issue
/// `2026-11-24-a-sandboxed-acp-wrapper-cannot-reach-the-daemons-own-socket-it-is-handed`).
/// With the socket in `$AH_HOME/run/task-manager/`
/// (`specs/Auto-Daemonization.md` AD-AREQ10) the sandbox carries that leaf
/// read-only. Fails on the old layout at
/// the exit-status assertion: on Linux (nixos-ci-bare-001, 2026-11-25) the
/// unfixed `ah` took 124.7 s and failed, the fixed one 5.0 s. The harness
/// unsets `AH_BIN`, so the cell runs the target directory's `ah`.
///
/// @tag ah-cli
/// @tag acp
/// @tag sandbox
/// @tag e2e
/// @spec specs/Auto-Daemonization.md#sockets-and-ports
/// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
#[cfg(target_os = "linux")]
#[test]
fn test_a_sandboxed_recorded_acp_launch_reaches_an_ah_home_daemons_own_socket() {
    // `AH_HOME` under the host `/tmp`, which the sandbox replaces with a
    // private one: the daemon's socket is then visible to the wrapper only
    // through what the sandbox carries, as for an `AH_HOME` below `/tmp` or
    // the runtime directory. Under the test run's own temporary directory (in
    // the user's home, which the sandbox shows) the socket would be reachable
    // without any carry, and the cell passed on the old layout too. The rest
    // of the fixture (the scenario the agent reads) stays visible.
    let fixture = Fixture::new_with_ah_home_in("ah-home-sandboxed", Some(Path::new("/tmp")))
        .without_socket_dir();
    let daemon_socket = fixture.start_daemon_on_default_sockets();
    fixture.log_text("daemon socket", &daemon_socket.display().to_string());
    let recorder_dir = fixture.root.path().join("rec");
    std::fs::create_dir_all(&recorder_dir).expect("the recorder's socket directory");
    let recorder_socket = recorder_dir.join("tm-recorder.sock");
    let session_id = fixture.fresh_session_id();

    let (recorded, took) = fixture.record_acp_launch(&session_id, &recorder_socket, &["--sandbox"]);
    fixture.log_output("agent record", &recorded);
    fixture.log_text("agent record took", &format!("{took:?}"));
    assert!(
        recorded.status.success(),
        "the sandboxed wrapper reaches the daemon's own socket {} (took {took:?}); log: {}",
        daemon_socket.display(),
        fixture.log_reference()
    );
    assert!(
        took < SANDBOXED_DIRECT_ROUTE_BUDGET,
        "the launch took {took:?}, as long as a wrapper that cannot reach its socket waits; \
         log: {}",
        fixture.log_reference()
    );
    let session = fixture.wait_for_session_to_settle(&session_id);
    assert_eq!(
        session["status"],
        "completed",
        "{session}; log: {}",
        fixture.log_reference()
    );
    let session = fixture.wait_for_session_model(&session_id, SCENARIO_MODEL);
    assert_eq!(
        session["agent"]["model"],
        SCENARIO_MODEL,
        "the sandboxed wrapper's model_selected reached the daemon over the direct route: \
         {session}; log: {}",
        fixture.log_reference()
    );
}

/// A sandboxed recorded ACP launch under a daemon whose `AH_HOME` the
/// workload can **see** cannot reach that daemon's control socket
/// (`daemon.sock`) or ACP socket (`acp.sock`), nor read its PID file
/// (`server.pid`), and still reaches the task-manager socket it is handed in
/// `$AH_HOME/run/task-manager/` (`specs/Sensitive-Data-Sources.md` SDS1, note
/// of 2026-11-25; `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1).
///
/// `AH_HOME` lies in a directory of this checkout's `target/`, under the
/// user's home, which the sandbox shows read-only, as it shows
/// `~/.agent-harbor`: the case the cell above, with `AH_HOME` under the host
/// `/tmp` the sandbox replaces, cannot reach. The daemon is a real `AH_HOME`
/// daemon on its default sockets (`daemon.sock`, `acp.sock`, and the
/// task-manager socket in `run/task-manager/` with its transition path).
///
/// The workload's probe is `endpoint-probe`, run as the front of the ACP
/// agent's command, so it runs inside the launch's real sandbox; it records
/// what it reached in the working copy and then executes the scenario's
/// `mock-agent`. The same probe run unsandboxed reaches every endpoint, so
/// each refusal is the sandbox's. Before the fix the probe connected to
/// `daemon.sock` and `acp.sock` and read `server.pid`, and a connect to
/// `daemon.sock` is enough to send `SetMcpConfigPath`
/// (`issues/2026-11-25-a-sandboxed-workload-sees-all-of-a-visible-ah-home-daemon-sock-included-and-may-repoint-the-next-agents-mcp-config.org`,
/// removed with the fix). The session must also complete with the model the
/// wrapper reported over the handed socket, so the hiding takes nothing the
/// launch needs.
///
/// @tag ah-cli
/// @tag acp
/// @tag sandbox
/// @tag security
/// @tag e2e
/// @spec specs/Sensitive-Data-Sources.md
/// @spec specs/Sandboxing/Local-Sandboxing-on-Linux.md
#[cfg(target_os = "linux")]
#[test]
fn test_a_sandboxed_launch_cannot_reach_the_endpoints_of_a_visible_ah_home_daemon() {
    let visible_base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/ahv");
    std::fs::create_dir_all(&visible_base).expect("the visible AH_HOME base");
    let visible_base = visible_base.canonicalize().expect("canonical AH_HOME base");
    let fixture = Fixture::new_with_ah_home_in("ah-home-visible", Some(&visible_base))
        .without_socket_dir()
        .with_default_control_socket();
    // The `AH_HOME` lies under this checkout, so a long checkout path makes
    // its sockets too long for `sun_path` (108 bytes with the NUL on Linux,
    // unix(7)): the daemon then serves no `run/` socket, and refuses to start
    // once even `$AH_HOME/task-manager.sock` does not fit. Say so here, not
    // as a daemon that exited.
    let run_socket = fixture.ah_home.join("run").join("task-manager").join("task-manager.sock");
    assert!(
        run_socket.as_os_str().len() < 108,
        "this checkout's path is too long for the test: {} is {} bytes, and a Unix socket \
         path must be shorter than 108 (unix(7)); run it from a checkout with a shorter path",
        run_socket.display(),
        run_socket.as_os_str().len()
    );
    let task_manager = fixture.start_daemon_on_default_sockets();
    fixture.log_text("daemon socket", &task_manager.display().to_string());
    assert_eq!(
        task_manager,
        fixture.ah_home.join("run").join("task-manager").join("task-manager.sock"),
        "an AH_HOME daemon serves its task-manager socket in run/task-manager (AD-AREQ10)"
    );
    let endpoints = [
        format!(
            "socket:daemon_sock={}",
            fixture.ah_home.join("daemon.sock").display()
        ),
        format!(
            "socket:acp_sock={}",
            fixture.ah_home.join("acp.sock").display()
        ),
        format!("socket:task_manager={}", task_manager.display()),
        format!(
            "file:server_pid={}",
            fixture.ah_home.join("server.pid").display()
        ),
    ];
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_endpoint-probe"));
    let run_probe = |report: &Path| -> std::collections::HashMap<String, String> {
        std::fs::read_to_string(report)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    };

    // The control: unsandboxed, the probe reaches every endpoint.
    let control_report = fixture.root.path().join("control-probe.txt");
    let control = Command::new(&probe)
        .arg(&control_report)
        .args(&endpoints)
        .reliable_output()
        .expect("run the probe unsandboxed");
    assert!(control.status.success(), "the unsandboxed probe ran");
    let control = run_probe(&control_report);
    fixture.log_text("unsandboxed probe", &format!("{control:#?}"));
    for (key, want) in [
        ("daemon_sock_connect", "ok"),
        ("acp_sock_connect", "ok"),
        ("task_manager_connect", "ok"),
    ] {
        assert_eq!(
            control.get(key).map(String::as_str),
            Some(want),
            "control: {key} ({control:#?}); log: {}",
            fixture.log_reference()
        );
    }
    assert!(
        control
            .get("server_pid_bytes")
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0)
            > 0,
        "control: the PID file is readable ({control:#?})"
    );

    // The workload: the same probe, inside the launch's sandbox.
    let report = fixture.repo.join("endpoint-probe.txt");
    let mut prefix = vec![
        probe.to_string_lossy().into_owned(),
        report.to_string_lossy().into_owned(),
    ];
    prefix.extend(endpoints.iter().cloned());
    prefix.push("--".to_string());
    let recorder_dir = fixture.root.path().join("rec");
    std::fs::create_dir_all(&recorder_dir).expect("the recorder's socket directory");
    let recorder_socket = recorder_dir.join("tm-recorder.sock");
    let session_id = fixture.fresh_session_id();
    let (recorded, took) =
        fixture.record_acp_launch_running(&session_id, &recorder_socket, &["--sandbox"], &prefix);
    fixture.log_output("agent record", &recorded);
    fixture.log_text("agent record took", &format!("{took:?}"));
    let seen = run_probe(&report);
    fixture.log_text("sandboxed probe", &format!("{seen:#?}"));
    assert!(
        !seen.is_empty(),
        "the probe ran inside the sandbox and wrote {}; log: {}",
        report.display(),
        fixture.log_reference()
    );
    let mut exposed = Vec::new();
    for (key, want) in [
        ("daemon_sock_connect", "failed"),
        ("daemon_sock_is_socket", "no"),
        ("acp_sock_connect", "failed"),
        ("acp_sock_is_socket", "no"),
    ] {
        if seen.get(key).map(String::as_str) != Some(want) {
            exposed.push(format!("{key}={:?}, want {want}", seen.get(key)));
        }
    }
    if !matches!(
        seen.get("server_pid_bytes").map(String::as_str),
        Some("0" | "unreadable")
    ) {
        exposed.push(format!(
            "server_pid_bytes={:?}, want 0 or unreadable",
            seen.get("server_pid_bytes")
        ));
    }
    assert!(
        exposed.is_empty(),
        "the sandboxed workload reaches the daemon's endpoints in a visible AH_HOME:\n- {}\nlog: {}",
        exposed.join("\n- "),
        fixture.log_reference()
    );
    assert_eq!(
        seen.get("task_manager_connect").map(String::as_str),
        Some("ok"),
        "the handed run/task-manager socket stays reachable ({seen:#?}); log: {}",
        fixture.log_reference()
    );
    assert!(
        recorded.status.success(),
        "the sandboxed launch completes (took {took:?}); log: {}",
        fixture.log_reference()
    );
    let session = fixture.wait_for_session_to_settle(&session_id);
    assert_eq!(
        session["status"],
        "completed",
        "{session}; log: {}",
        fixture.log_reference()
    );
    let session = fixture.wait_for_session_model(&session_id, SCENARIO_MODEL);
    assert_eq!(
        session["agent"]["model"],
        SCENARIO_MODEL,
        "the sandboxed wrapper's model_selected reached the daemon over the handed socket: \
         {session}; log: {}",
        fixture.log_reference()
    );
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// One isolated Agent Harbor namespace: repository, `AH_HOME`, database,
/// socket directory, detached-runs directory and tmux server.
struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
    socket_dir: PathBuf,
    daemon_db: PathBuf,
    tmux_socket: String,
    log: PathBuf,
    /// Whether the fixture names its socket directory (`AH_SOCKET_DIR`);
    /// without one the daemon is an `AH_HOME` daemon, whose task-manager
    /// sockets are below `AH_HOME` ([`Self::without_socket_dir`]).
    socket_dir_env: bool,
    /// The file name of the daemon's control socket in `AH_HOME`:
    /// `control.sock`, or the daemon's default `daemon.sock`
    /// ([`Self::with_default_control_socket`]).
    control_sock_name: &'static str,
    /// The directory `AH_HOME` lives in when it is not below `root`
    /// ([`Self::new_with_ah_home_in`]); removed with the fixture.
    _ah_home_root: Option<tempfile::TempDir>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        Self::new_with_ah_home_in(name, None)
    }

    /// [`Self::new`] with `AH_HOME` (and the daemon database in it) in a
    /// directory of its own under `ah_home_base` instead of below the
    /// fixture's root. Everything else (the repository, the scenario the
    /// agent reads) stays under the temporary directory.
    fn new_with_ah_home_in(name: &str, ah_home_base: Option<&Path>) -> Self {
        let root = tempfile::Builder::new().prefix("ah-acp-route-").tempdir().expect("tempdir");
        let ah_home_root = ah_home_base.map(|base| {
            tempfile::Builder::new()
                // Short: `$AH_HOME/run/task-manager/task-manager.sock` must
                // fit a Unix socket path under a deeper base than `/tmp`.
                .prefix("ahr-")
                .tempdir_in(base)
                .expect("AH_HOME parent")
        });
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create the repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("subject.txt"), "the subject\n").expect("seed");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        let ah_home = ah_home_root
            .as_ref()
            .map_or_else(|| root.path(), tempfile::TempDir::path)
            .join("ah-home");
        let socket_dir = root.path().join("s");
        for dir in [&ah_home, &socket_dir, &root.path().join("home")] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }
        let unique = unique_suffix();
        let log = std::env::temp_dir().join(format!("launcher-acp-route-{name}-{unique}.log"));
        std::fs::write(
            &log,
            format!(
                "fixture root: {}\nAH_HOME: {}\n",
                root.path().display(),
                ah_home.display()
            ),
        )
        .expect("create the test log");
        Self {
            daemon_db: ah_home.join("daemon.sqlite"),
            root,
            repo,
            ah_home,
            socket_dir,
            tmux_socket: format!("ah-acp-route-{unique}"),
            log,
            socket_dir_env: true,
            control_sock_name: "control.sock",
            _ah_home_root: ah_home_root,
        }
    }

    /// This fixture without `AH_SOCKET_DIR`: its daemon is an `AH_HOME`
    /// daemon, serving `$AH_HOME/run/task-manager/task-manager.sock` and the transition
    /// path `$AH_HOME/task-manager.sock` (`specs/Auto-Daemonization.md`
    /// AD-AREQ10).
    #[cfg(target_os = "linux")] // Only the Linux sandbox cell uses it.
    fn without_socket_dir(mut self) -> Self {
        self.socket_dir_env = false;
        self
    }

    /// This fixture with the daemon's control socket at its default name,
    /// `$AH_HOME/daemon.sock` (`ah_server::paths::default_control_socket_path`),
    /// so what a sandbox shows of `AH_HOME` is what it shows of a default
    /// `AH_HOME` daemon.
    #[cfg(target_os = "linux")] // Only the Linux sandbox cells use it.
    fn with_default_control_socket(mut self) -> Self {
        self.control_sock_name = "daemon.sock";
        self
    }

    /// Start this fixture's daemon on its default sockets, spawned as a
    /// recorder spawns a cold daemon apart from the task-manager socket,
    /// which it leaves to the daemon's default. Returns the task-manager
    /// socket a current client prefers once it is published: `run/` for an
    /// `AH_HOME` daemon, or the one socket a daemon without it names.
    ///
    /// The daemon's stderr goes to `default-daemon.stderr` in the fixture
    /// root and into the failure message: a daemon that refuses to start
    /// says why only there (its `--log-file` holds only what it logged before
    /// it gave up).
    #[cfg(target_os = "linux")] // Only the Linux sandbox cell uses it.
    fn start_daemon_on_default_sockets(&self) -> PathBuf {
        let stderr_path = self.root.path().join("default-daemon.stderr");
        let stderr = std::fs::File::create(&stderr_path).expect("the fixture daemon's stderr file");
        let mut daemon = self.command();
        daemon
            .args(["--log-file"])
            .arg(self.root.path().join("default-daemon.log"))
            .args(["daemon", "serve", "--daemon-child", "--pid-file"])
            .arg(self.ah_home.join("server.pid"))
            .arg("--control-sock")
            .arg(self.ah_home.join(self.control_sock_name))
            .args(["--rest-port", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);
        let mut child = daemon.spawn().expect("spawn the fixture daemon");
        let deadline = Instant::now() + SETTLE_BUDGET;
        loop {
            let published = std::fs::read_to_string(self.ah_home.join("server.pid"))
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|pid| {
                    pid["task_manager_run_sock"]
                        .as_str()
                        .or_else(|| pid["task_manager_sock"].as_str())
                        .map(PathBuf::from)
                });
            if let Some(socket) = published.filter(|socket| socket.exists()) {
                self.log_text("default daemon", &format!("serving {}", socket.display()));
                std::thread::spawn(move || child.wait());
                return socket;
            }
            if let Ok(Some(status)) = child.try_wait() {
                let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                self.log_text("default daemon stderr", &stderr);
                panic!(
                    "the fixture daemon exited before publishing its socket: {status}; \
                     stderr: {}; log: {}",
                    stderr.trim(),
                    self.log_reference()
                );
            }
            assert!(
                Instant::now() < deadline,
                "the fixture daemon did not publish its socket in time; log: {}",
                self.log_reference()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// `ah agent record --task-manager-socket <recorder_socket> -- ah agent
    /// start --agent acp <start_args>` for `session_id`, and how long it took.
    #[cfg(target_os = "linux")] // Only the Linux sandbox cell uses it.
    fn record_acp_launch(
        &self,
        session_id: &str,
        recorder_socket: &Path,
        start_args: &[&str],
    ) -> (Output, Duration) {
        self.record_acp_launch_running(session_id, recorder_socket, start_args, &[])
    }

    /// [`Self::record_acp_launch`] with `prefix` in front of the scenario
    /// agent's command line (a program that runs first and then executes the
    /// agent, as `endpoint-probe` does).
    #[cfg(target_os = "linux")] // Only the Linux sandbox cells use it.
    fn record_acp_launch_running(
        &self,
        session_id: &str,
        recorder_socket: &Path,
        start_args: &[&str],
        prefix: &[String],
    ) -> (Output, Duration) {
        let mut agent_command: Vec<String> = prefix.iter().map(|arg| shell_quote(arg)).collect();
        agent_command.extend([
            shell_quote(&mock_agent().to_string_lossy()),
            "--scenario".to_string(),
            shell_quote(&self.scenario().to_string_lossy()),
        ]);
        let agent_command = agent_command.join(" ");
        let ah = resolve_ah_bin();
        let ah = ah.to_string_lossy();
        let recorder_socket = recorder_socket.to_string_lossy();
        let mut argv = vec![
            "agent",
            "record",
            "--session-id",
            session_id,
            "--headless",
            "--task-manager-socket",
            &recorder_socket,
            "--",
            &ah,
            "agent",
            "start",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            &agent_command,
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--prompt",
            PROMPT,
        ];
        argv.extend_from_slice(start_args);
        let started = Instant::now();
        let recorded = self.ah(&argv);
        (recorded, started.elapsed())
    }

    /// Point the daemon at a database below a regular file, which no
    /// platform can create: every daemon started for this fixture exits
    /// during initialisation.
    fn make_daemon_database_unopenable(&mut self) {
        let not_a_directory = self.root.path().join("not-a-directory");
        std::fs::write(
            &not_a_directory,
            "a file where the database directory would be\n",
        )
        .expect("block the daemon database directory");
        self.daemon_db = not_a_directory.join("daemon.sqlite");
    }

    /// Start this fixture's daemon serving the task-manager socket `name` in
    /// the fixture's socket directory, and wait until it has published it.
    ///
    /// Spawned exactly as a recorder spawns a cold daemon
    /// (`ah_tui::record::daemon_spawn_args_for_recording`) apart from the
    /// socket; [`Drop`] stops it through its PID file.
    fn start_daemon_on_task_manager_socket(&self, name: &str) -> PathBuf {
        let socket = self.socket_dir.join(name);
        let mut daemon = self.command();
        daemon
            .args(["--log-file"])
            .arg(self.root.path().join("custom-daemon.log"))
            .args(["daemon", "serve", "--daemon-child", "--pid-file"])
            .arg(self.ah_home.join("server.pid"))
            .arg("--control-sock")
            .arg(self.ah_home.join(self.control_sock_name))
            .arg("--task-manager-sock")
            .arg(&socket)
            .args(["--rest-port", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = daemon.spawn().expect("spawn the fixture daemon");
        let deadline = Instant::now() + SETTLE_BUDGET;
        loop {
            let published = std::fs::read_to_string(self.ah_home.join("server.pid"))
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|pid| pid["task_manager_sock"].as_str().map(PathBuf::from));
            if published.as_deref() == Some(socket.as_path()) && socket.exists() {
                self.log_text("custom daemon", &format!("serving {}", socket.display()));
                // The daemon detaches into its own lifetime; the fixture stops
                // it through the PID file.
                std::thread::spawn(move || child.wait());
                return socket;
            }
            if let Ok(Some(status)) = child.try_wait() {
                panic!(
                    "the fixture daemon exited before publishing {}: {status}; log: {}",
                    socket.display(),
                    self.log_reference()
                );
            }
            assert!(
                Instant::now() < deadline,
                "the fixture daemon did not publish {} in time; log: {}",
                socket.display(),
                self.log_reference()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// `ah agent record --task-manager-socket <default daemon socket> -- ah
    /// agent start --agent acp` for `session_id`, and how long it took. The
    /// cold-start cells run it with no daemon running yet.
    fn record_cold_acp_launch(&self, session_id: &str) -> (Output, Duration) {
        let daemon_socket = self.socket_dir.join("task-manager.sock");
        let agent_command = format!(
            "{} --scenario {}",
            shell_quote(&mock_agent().to_string_lossy()),
            shell_quote(&self.scenario().to_string_lossy())
        );
        let ah = resolve_ah_bin();
        let ah = ah.to_string_lossy();
        let started = Instant::now();
        let recorded = self.ah(&[
            "agent",
            "record",
            "--session-id",
            session_id,
            "--headless",
            "--task-manager-socket",
            &daemon_socket.to_string_lossy(),
            "--",
            &ah,
            "agent",
            "start",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            &agent_command,
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--prompt",
            PROMPT,
        ]);
        (recorded, started.elapsed())
    }

    /// `ah <argv>` in the fixture repository with this fixture's isolation.
    fn ah(&self, argv: &[&str]) -> Output {
        let mut invocation = self.command();
        invocation.args(argv);
        run_within_budget(invocation)
    }

    /// An `ah` command in the fixture repository with this fixture's
    /// isolation, before its arguments.
    fn command(&self) -> Command {
        let mut invocation = Command::new(resolve_ah_bin());
        invocation
            .current_dir(&self.repo)
            // A scratch user environment: a sandboxed launch creates the
            // Agent Harbor directories it protects or hides under these when
            // they are missing, so none may be inherited from the runner
            // (`every_fixture_command_points_the_user_directories_into_the_fixture`).
            .env("HOME", self.root.path().join("home"))
            .env("XDG_CONFIG_HOME", self.root.path().join("home/.config"))
            .env("XDG_STATE_HOME", self.root.path().join("home/.local/state"))
            .env("XDG_DATA_HOME", self.root.path().join("home/.local/share"))
            .env_remove("AH_USER_CONFIG_LOCATION")
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.daemon_db)
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env(
                "AH_DAEMON_CONTROL_SOCK",
                self.ah_home.join(self.control_sock_name),
            )
            .env("AH_DETACHED_RUNS_DIR", self.root.path().join("detached"))
            // No managed layer from the host (`/etc/agent-harbor/users/…`),
            // so a host whose file declares a fleet server does not have this
            // fixture's daemon sign in to it with the host's declared API key
            // (`private_daemon::no_managed_config` says why the file must not
            // exist). Seen on nixos-ci-bare-003, 2026-11-26.
            .env(
                private_daemon::MANAGED_CONFIG_ENV,
                private_daemon::absent_managed_config(&self.ah_home),
            )
            .env("TMUX_TEST_SOCKET", &self.tmux_socket);
        if self.socket_dir_env {
            invocation.env("AH_SOCKET_DIR", &self.socket_dir);
        } else {
            invocation.env_remove("AH_SOCKET_DIR");
        }
        // Coordinates an enclosing agent shell or test runner may export would
        // point this launch at a session, daemon or route it did not create.
        for inherited in [
            "AH_TASK_MANAGER_SOCKET",
            "AH_TASK_MANAGER_DIRECT_SOCKET",
            "AH_SESSION_ID",
            "AH_API_BASE_URL",
            "AH_REMOTE_SERVER",
            "AH_REST_BASE_URL",
            "AH_REST_BEARER",
            "AH_REST_TOKEN",
            "AH_SDK_BASE_URL",
            "AH_SDK_TOKEN",
            "AH_ACP_TEST_INPROC_DAEMON",
            "AH_DAEMON_CLIENT_NO_AUTOSPAWN",
            "AH_DAEMON_INPROC",
            "AH_DAEMON_PAYLOAD_ROOT",
            "AH_DAEMON_SOCKET",
            "AH_DAEMON_URL",
            "AH_FLEET_URL",
            "AH_NOTIFICATION_SOCKET",
            "AH_WEBUI_PID_FILE",
            "AH_DETACH_AGENTS",
            "IN_AGENT_SHELL",
            "TMUX",
            "TMUX_PANE",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
        ] {
            invocation.env_remove(inherited);
        }
        invocation
    }

    /// Make the scenario-driven `mock-agent` the repository's default ACP
    /// agent, the way a project configures one in `.agents/config.toml`.
    fn write_acp_default_agent(&self) {
        let agents = self.repo.join(".agents");
        std::fs::create_dir_all(&agents).expect("create .agents");
        std::fs::write(
            agents.join("config.toml"),
            format!(
                "[[default-agents]]\nmodel = \"default\"\ncount = 1\n\n\
                 [default-agents.agent]\nsoftware = \"Acp\"\nversion = \"latest\"\n\n\
                 [default-agents.acp_stdio_launch_command]\nbinary = {:?}\nargs = [\"--scenario\", {:?}]\n",
                mock_agent().to_string_lossy(),
                self.scenario().to_string_lossy()
            ),
        )
        .expect("write .agents/config.toml");
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-qm", "agents"]);
        git(&self.repo, &["checkout", "-q", "-b", "work"]);
    }

    /// A one-turn scenario whose agent advertises [`SCENARIO_MODEL`].
    fn scenario(&self) -> PathBuf {
        let scenario = self.root.path().join("route.yaml");
        if !scenario.is_file() {
            std::fs::write(
                &scenario,
                format!(
                    "name: recorded_acp_route\n\
                     acp:\n\
                     \x20 models:\n\
                     \x20   - modelId: {SCENARIO_MODEL}\n\
                     timeline:\n\
                     \x20 - userInputs:\n\
                     \x20     - relativeTime: 0\n\
                     \x20       input: '{PROMPT}'\n\
                     \x20 - llmResponse:\n\
                     \x20     - assistant:\n\
                     \x20         - content: {ANSWER}\n\
                     \x20           relativeTime: 10\n"
                ),
            )
            .expect("write the scenario");
        }
        scenario
    }

    /// A session id no other fixture uses, in the UUID shape the CLI mints.
    fn fresh_session_id(&self) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or_default();
        let pid = u64::from(std::process::id());
        format!(
            "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
            pid as u32,
            (nanos >> 48) as u16,
            ((nanos >> 36) as u16) & 0x0fff,
            ((nanos >> 24) as u16) & 0x0fff,
            nanos & 0xffff_ffff_ffff
        )
    }

    /// The single session this fixture launched, once it reached a terminal
    /// status (or the last row seen when the budget ran out).
    fn wait_for_only_session_to_settle(&self) -> serde_json::Value {
        let deadline = Instant::now() + SETTLE_BUDGET;
        let mut last = serde_json::Value::Null;
        loop {
            let rows = self.list_rows();
            if let [row] = rows.as_slice() {
                if let Some(id) = row["id"].as_str() {
                    last = self.show(id).unwrap_or_else(|| row.clone());
                    if is_terminal(&last) {
                        return last;
                    }
                }
            } else if !rows.is_empty() {
                self.log_text("session list", &serde_json::Value::Array(rows).to_string());
                panic!("one task is one session; log: {}", self.log_reference());
            }
            if Instant::now() >= deadline {
                self.log_text("last session", &last.to_string());
                return last;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// `ah session show <id>` once the session reached a terminal status (or
    /// the last answer when the budget ran out).
    fn wait_for_session_to_settle(&self, session_id: &str) -> serde_json::Value {
        let deadline = Instant::now() + SETTLE_BUDGET;
        loop {
            let shown = self.show(session_id).unwrap_or(serde_json::Value::Null);
            if is_terminal(&shown) || Instant::now() >= deadline {
                self.log_text("session show", &shown.to_string());
                return shown;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// The session's `ah session list` row once its model is `model` (or the
    /// last row seen when [`METADATA_BUDGET`] ran out).
    ///
    /// The list row, because it is projected from the session's durable event
    /// history, which is where the direct route delivers `model_selected` for
    /// a standalone recorded session: such a session has no database row yet
    /// when the event arrives, so the daemon has no row to persist it into,
    /// and `ah session show` keeps the recorder's placeholder model (a
    /// separate, pre-existing gap of the standalone recorder path).
    fn wait_for_session_model(&self, session_id: &str, model: &str) -> serde_json::Value {
        let deadline = Instant::now() + METADATA_BUDGET;
        loop {
            let row = self
                .list_rows()
                .into_iter()
                .find(|row| row["id"] == session_id)
                .unwrap_or(serde_json::Value::Null);
            if row["agent"]["model"] == model || Instant::now() >= deadline {
                self.log_text("session list row (model)", &row.to_string());
                return row;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    fn list_rows(&self) -> Vec<serde_json::Value> {
        let listed = self.ah(&["--json", "session", "list"]);
        serde_json::from_slice::<serde_json::Value>(&listed.stdout)
            .ok()
            .and_then(|value| {
                value
                    .get("items")
                    .or_else(|| value.get("sessions"))
                    .cloned()
                    .or_else(|| value.is_array().then_some(value))
            })
            .and_then(|rows| rows.as_array().cloned())
            .unwrap_or_default()
    }

    fn show(&self, session_id: &str) -> Option<serde_json::Value> {
        let shown = self.ah(&["--json", "session", "show", session_id]);
        serde_json::from_slice(&shown.stdout).ok()
    }

    /// The visible text of every task window on this fixture's tmux server.
    fn capture_task_windows(&self) -> String {
        let windows = Command::new("tmux")
            .args([
                "-L",
                &self.tmux_socket,
                "list-windows",
                "-a",
                "-F",
                "#{window_id}",
            ])
            .reliable_output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        windows
            .lines()
            .filter_map(|window| {
                Command::new("tmux")
                    .args([
                        "-L",
                        &self.tmux_socket,
                        "capture-pane",
                        "-p",
                        "-S",
                        "-",
                        "-t",
                    ])
                    .arg(window.trim())
                    .reliable_output()
                    .ok()
            })
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .collect::<Vec<_>>()
            .join("\n----\n")
    }

    fn log_output(&self, label: &str, output: &Output) {
        self.log_text(
            label,
            &format!(
                "status: {}\n--- stdout\n{}\n--- stderr\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        );
    }

    fn log_text(&self, label: &str, text: &str) {
        use std::io::Write as _;
        if let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(&self.log) {
            let _ = writeln!(log, "===== {label}\n{text}");
        }
    }

    /// The test log's path and size, plus the daemon's log appended to it, for
    /// a failure message.
    fn log_reference(&self) -> String {
        // A daemon isolated by `AH_HOME` logs inside it
        // (`ah_logging::daemon_log_path`).
        let daemon_log = self.ah_home.join("daemon.log");
        if let Ok(text) = std::fs::read_to_string(&daemon_log) {
            self.log_text("daemon log", &text);
        }
        let size = std::fs::metadata(&self.log).map(|meta| meta.len()).unwrap_or(0);
        format!("{} ({size} bytes)", self.log.display())
    }
}

impl Drop for Fixture {
    /// Release the fixture's tmux server and daemon, which outlive the
    /// invocations that started them.
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .args(["-L", &self.tmux_socket, "kill-server"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        private_daemon::stop_private_daemon(&self.ah_home);
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The workspace's `mock-agent`; a missing one fails the cell rather than
/// skipping it, because passing without driving an agent proves nothing.
fn mock_agent() -> PathBuf {
    ah_test_paths::find_executable("mock-agent").unwrap_or_else(|| {
        panic!("this cell drives a real ACP session; build `mock-agent` first (`cargo build -p mock-agent`)")
    })
}

fn is_terminal(session: &serde_json::Value) -> bool {
    matches!(
        session["status"].as_str(),
        Some("completed" | "failed" | "cancelled" | "stopped" | "merged")
    )
}

fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!("{}-{:x}", std::process::id(), nanos & 0xffff_ffff_ffff)
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Run `invocation`, killing its whole process group if it outstays the budget.
fn run_within_budget(mut invocation: Command) -> Output {
    use std::os::unix::process::CommandExt as _;

    invocation.process_group(0);
    let mut child = invocation
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = out_tx.send(buffer);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        let _ = err_tx.send(buffer);
    });

    let deadline = Instant::now() + INVOCATION_BUDGET;
    let status = loop {
        match child.try_wait().expect("wait on ah") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
                break child.wait().expect("reap the killed ah");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    // A daemon or task window this invocation started keeps the pipes open,
    // so collect only what was written while the invocation itself ran.
    Output {
        status,
        stdout: out_rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default(),
        stderr: err_rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
