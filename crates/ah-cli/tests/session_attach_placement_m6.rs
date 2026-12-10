// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Self-Hosted-Fleet M6: attach placement in the user's multiplexer
//! (`specs/Self-Hosted-Fleet.md` §3.5).
//!
//! * `test_attach_split_none_opens_and_reuses_window` — `ah session attach
//!   --split none --server <name>` opens a window named after the session
//!   whose pane runs the authenticated attach: the agent's terminal is
//!   repainted in it and keystrokes typed into the pane reach the agent. A
//!   second invocation focuses that window instead of opening another.
//! * `test_attach_split_modes_each_backend` — `--split horizontal|vertical|
//!   auto` places the attach as a pane of the current window, in the direction
//!   the dashboard's placement algorithm gives the mode, for every multiplexer
//!   backend this host can run headless (tmux always; zellij, GNU screen and
//!   WezTerm when installed). Backends the suite cannot run are reported as
//!   skipped, with the reason, in the test output.
//! * `test_attach_running_is_idempotent` — `--running` opens one placement per
//!   running session; a second run opens placements only for sessions started
//!   since; `--executor <ID>` restricts it to that executor's sessions.
//! * `test_attach_survives_detach_and_server_restart` — closing the window
//!   leaves the session running; after the server restarts (same port, same
//!   database), the still-open attach shows new output, and a reopened one
//!   repaints and is live.
//! * `test_agent_start_attach_places_the_new_session` — `ah agent start
//!   --server <name> --attach --split none` creates the session and opens an
//!   attached window for it.
//! * `test_attach_split_none_on_zellij_and_screen` — `--split none` on zellij
//!   (a tab named after the session, its pane marked) and GNU screen (a window
//!   titled after the session) runs the attach and is focused, not
//!   duplicated, when placed again.
//! * `test_attach_on_zellij_when_answers_precede_the_pane` — the zellij
//!   split modes and `--split none` again, with `zellij run` and `zellij action
//!   new-tab` answering before the pane exists and printing no id (what
//!   zellij does when spawning the pane takes over a second, i.e. on a loaded
//!   machine): each new pane is still found, marked and focused again.
//! * `test_agent_start_split_without_attach_is_refused` — `ah agent start
//!   --split` without `--attach` is refused before the server sees anything.
//!
//! What is real: the `ah` binary, in an isolated HOME with the server in its
//! `[servers.<name>]` catalog (API key in an `api_key_file`, never on a
//! command line); a real single-user REST server with an API key, in-process
//! but on its own runtime so that stopping it really drops every connection;
//! a real recorded PTY (`ah agent record -- sh -c 'echo …; cat'`) behind a
//! real QUIC executor connection (the Fleet-Connect M11 / Self-Hosted-Fleet M5
//! attach wiring, `common/attach_quic_harness.rs`); and a private multiplexer
//! server per test (`tmux -L <unique>` under a temp `TMUX_TMPDIR`, a zellij
//! session under a temp socket dir, …). Nothing here talks to a multiplexer
//! server it did not start.
//!
//! Why not `common/oss_hub_harness.rs` (an `ah server start` process and a
//! daemon-enrolled executor): the enrollment daemon's fleet connection serves
//! only pull-RPC streams (`server/pull_rpc_dispatcher.rs`), not the
//! `AttachSessionTerminal` stream the terminal WebSocket rides, so no attach
//! can reach a session placed through it. That gap is recorded in the
//! milestone file (M14). The M5 attach suite uses this same in-process path.

use ah_process_output::ReliableOutput;
#[path = "common/attach_quic_harness.rs"]
mod attach_quic_harness;
#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
#[path = "common/private_tmux.rs"]
mod private_tmux;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_rest_api_contract::SessionStatus;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use anyhow::{Context, Result, ensure};
use attach_quic_harness::{ExecutorFixture, RecordedSession, socket_root};
use fleet_connect_harness::{TestLog, UserHost, canonical_root};

const SUITE: &str = "session-attach-placement-m6";

/// Catalog name the tests register the server under.
const SERVER_NAME: &str = "hub-m6";

/// How long a placed attach may take to paint on a loaded host.
const PAINT_TIMEOUT: Duration = Duration::from_secs(90);

// =============================================================================
// The server: in-process, on its own runtime, restartable over one database
// =============================================================================

/// A session the hub routes to an executor serving one recorded PTY.
#[derive(Clone)]
struct RouteSpec {
    /// `None`: create a new session; `Some`: an existing one (after restart).
    session_id: Option<String>,
    /// The id the recorder knows the session by.
    recorder_id: String,
    socket: PathBuf,
    executor_id: String,
    status: SessionStatus,
}

enum HubCommand {
    Route(RouteSpec, std::sync::mpsc::Sender<Result<String>>),
    Stop,
}

/// A single-user, API-key server whose every task lives on a runtime of its
/// own: [`Hub::stop`] shuts that runtime down, which closes every listener
/// and every connection exactly as a process exit would — the only kind of
/// "restart" an attach client can tell apart from a hiccup.
struct Hub {
    rest_url: String,
    commands: tokio::sync::mpsc::UnboundedSender<HubCommand>,
    thread: Option<std::thread::JoinHandle<()>>,
}

struct HubConfig {
    port: u16,
    db_path: PathBuf,
    api_key: String,
    session_secret: String,
    controller: Arc<TestTaskController>,
}

impl HubConfig {
    fn new(root: &Path) -> Result<Self> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        Ok(Self {
            port,
            db_path: root.join("hub.sqlite"),
            api_key: format!("m6-api-key-{}", uuid::Uuid::new_v4().simple()),
            session_secret: format!("m6-session-secret-{}", uuid::Uuid::new_v4().simple()),
            controller: Arc::new(TestTaskController::new()),
        })
    }
}

impl Hub {
    fn start(config: &HubConfig) -> Result<Self> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<String>>();
        let (commands, mut command_rx) = tokio::sync::mpsc::unbounded_channel::<HubCommand>();
        let port = config.port;
        let db_path = config.db_path.clone();
        let api_key = config.api_key.clone();
        let secret = config.session_secret.clone();
        let controller = config.controller.clone();
        let thread = std::thread::Builder::new()
            .name("m6-hub".into())
            // RestHarness boxes its construction, but the server's own frames
            // are still deep in a debug build.
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.into()));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let started: Result<RestHarness> = async {
                        let database = ah_local_db::Database::open_sqlite_path(
                            &db_path,
                            &ah_local_db::PoolConfig::default(),
                        )
                        .await
                        .context("open the hub database")?;
                        Ok(RestHarness::start_with_config_and_database(
                            controller,
                            ah_rest_server::ServerConfig {
                                bind_addr: format!("127.0.0.1:{port}").parse()?,
                                api_key: Some(api_key),
                                jwt_secret: Some(secret),
                                deployment_mode: DeploymentMode::SingleUser,
                                acp: AcpConfig {
                                    enabled: false,
                                    bind_addr: "127.0.0.1:0".parse()?,
                                    ..AcpConfig::default()
                                },
                                ..ah_rest_server::ServerConfig::default()
                            },
                            Arc::new(database),
                        )
                        .await)
                    }
                    .await;
                    let harness = match started {
                        Ok(harness) => harness,
                        Err(err) => {
                            let _ = ready_tx.send(Err(err));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(harness.rest_url.clone()));
                    let mut executors: Vec<ExecutorFixture> = Vec::new();
                    while let Some(command) = command_rx.recv().await {
                        match command {
                            HubCommand::Route(spec, reply) => {
                                let routed = route(&harness, &mut executors, spec).await;
                                let _ = reply.send(routed);
                            }
                            HubCommand::Stop => break,
                        }
                    }
                    for executor in executors {
                        executor.shutdown();
                    }
                    harness.shutdown();
                });
                // Every connection task, listener and QUIC endpoint of this
                // server dies here.
                runtime.shutdown_timeout(Duration::from_secs(10));
            })
            .context("spawn the hub thread")?;
        let rest_url = ready_rx
            .recv_timeout(Duration::from_secs(120))
            .context("the hub never reported ready")??;
        Ok(Self {
            rest_url,
            commands,
            thread: Some(thread),
        })
    }

    /// Create (or re-register, after a restart) a session routed to an
    /// executor serving `spec.socket`; returns the session id.
    fn route(&self, spec: RouteSpec) -> Result<String> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.commands
            .send(HubCommand::Route(spec, reply_tx))
            .map_err(|_| anyhow::anyhow!("the hub is gone"))?;
        reply_rx
            .recv_timeout(Duration::from_secs(60))
            .context("the hub did not answer")?
    }

    fn stop(mut self) {
        let _ = self.commands.send(HubCommand::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.commands.send(HubCommand::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What an executor reconnecting to the hub does, condensed: dial a QUIC
/// connection to the executor serving the PTY, mark the executor present on
/// it, and route the session there.
async fn route(
    harness: &RestHarness,
    executors: &mut Vec<ExecutorFixture>,
    spec: RouteSpec,
) -> Result<String> {
    let executor = ExecutorFixture::connect(spec.socket.clone()).await?;
    let session_id = match spec.session_id {
        Some(session_id) => session_id,
        None => harness.create_session().await,
    };
    harness.set_session_status(&session_id, spec.status).await;
    harness
        .executor_presence
        .register(&spec.executor_id, "m6-vm", Instant::now())
        .await;
    harness
        .executor_presence
        .set_connection(&spec.executor_id, executor.connection.clone())
        .await;
    harness
        .executor_router
        .set_executor_route_alias(
            session_id.clone(),
            &spec.recorder_id,
            &spec.executor_id,
            Arc::new(ah_rest_server::executor_routing::QuicPullClient::new(
                executor.connection.clone(),
            )),
        )
        .await;
    executors.push(executor);
    Ok(session_id)
}

// =============================================================================
// The user: an isolated HOME whose catalog names the hub
// =============================================================================

fn user_with_catalog(root: &Path, hub: &Hub, api_key: &str, log: &mut TestLog) -> Result<UserHost> {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let user = UserHost::new(root)?.with_workspace(workspace);
    let key_file = user.home.join(format!("{SERVER_NAME}.apikey"));
    std::fs::write(&key_file, format!("{api_key}\n")).context("write the API key file")?;
    let add = user.run_ah(
        &[
            "servers",
            "add",
            SERVER_NAME,
            &hub.rest_url,
            "--api-key-file",
            &key_file.to_string_lossy(),
        ],
        log,
    )?;
    ensure!(
        add.status.success(),
        "ah servers add must succeed; {}",
        log.context()
    );
    Ok(user)
}

/// The environment `user.command()` gives an `ah`, to start a multiplexer
/// server under: its panes are the user's terminals and must see the same
/// HOME, catalog and runtime directories. No credential is in it.
fn user_env(user: &UserHost) -> Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> {
    let mut env: Vec<_> = user
        .command()
        .get_envs()
        .map(|(key, value)| (key.to_os_string(), value.map(|v| v.to_os_string())))
        .collect();
    // Everything a multiplexer server runs — the placed attaches — logs to one
    // file, which says why an attach ended when its pane is gone (a GNU screen
    // window closes as its command exits). The `ah` the test runs itself
    // keeps logging to the test log.
    env.push((
        ah_logging::AH_LOG_FILE_ENV.into(),
        Some(pane_log_path(user).into_os_string()),
    ));
    env
}

/// The log the processes placed in this user's multiplexer panes write.
fn pane_log_path(user: &UserHost) -> PathBuf {
    user.home.join("multiplexer-panes.log")
}

/// Copy what the placed attaches logged at WARN or above into the test log.
fn record_pane_log(user: &UserHost, log: &mut TestLog) {
    let path = pane_log_path(user);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) => {
            log.record(format!("pane log {}: {err}", path.display()));
            return;
        }
    };
    let notable: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("ERROR") || line.contains("WARN"))
        .collect();
    log.record(format!(
        "pane log {} ({} lines), WARN and above:\n{}",
        path.display(),
        text.lines().count(),
        notable.join("\n")
    ));
}

fn apply_env(command: &mut Command, env: &[(std::ffi::OsString, Option<std::ffi::OsString>)]) {
    for (key, value) in env {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
}

/// Run `ah <args>` as `user`, inside the multiplexer described by `mux_env`.
fn run_ah_in(
    user: &UserHost,
    mux_env: &[(String, String)],
    args: &[&str],
    log: &mut TestLog,
) -> Result<std::process::Output> {
    let mut command = user.command();
    // Only the multiplexer this test placed the user in.
    for var in [
        "TMUX",
        "TMUX_PANE",
        "ZELLIJ",
        "ZELLIJ_SESSION_NAME",
        "ZELLIJ_PANE_ID",
        "STY",
        "WINDOW",
        "WEZTERM_PANE",
        "WEZTERM_UNIX_SOCKET",
        "KITTY_LISTEN_ON",
        "KITTY_WINDOW_ID",
    ] {
        command.env_remove(var);
    }
    command.envs(mux_env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let output = command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()
        .with_context(|| format!("run ah {}", args.join(" ")))?;
    log.record(format!(
        "$ ah {}\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
        args.join(" "),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    Ok(output)
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `ah session attach --running --server <catalog name> <extra…>`.
fn attach_running(
    user: &UserHost,
    mux_env: &[(String, String)],
    log: &mut TestLog,
    extra: &[&str],
) -> Result<std::process::Output> {
    let mut args = vec!["session", "attach", "--running", "--server", SERVER_NAME];
    args.extend_from_slice(extra);
    run_ah_in(user, mux_env, &args, log)
}

// =============================================================================
// A private tmux server
// =============================================================================

/// One live pane of the private tmux server.
#[derive(Debug, Clone)]
struct TmuxPane {
    id: String,
    window: String,
    window_name: String,
    marker: String,
    top: u32,
    left: u32,
    start_command: String,
}

/// A tmux server on its own socket under its own `TMUX_TMPDIR`, started with
/// the user's environment. Killed on drop, or by its owner watchdog when the
/// test process dies; nothing else is ever addressed.
struct TmuxServer {
    socket: String,
    tmpdir: PathBuf,
    initial_pane: String,
    /// The server process, killed directly if `kill-server` cannot reach it.
    pid: Option<libc::pid_t>,
}

impl TmuxServer {
    fn start(root: &Path, user: &UserHost, log: &mut TestLog) -> Result<Self> {
        Self::start_running(root, user, log, None)
    }

    /// [`Self::start`], with the initial pane running `program` (a shell
    /// command line) instead of a shell: how a test gives another
    /// multiplexer's client a terminal to run in.
    fn start_running(
        root: &Path,
        user: &UserHost,
        log: &mut TestLog,
        program: Option<&str>,
    ) -> Result<Self> {
        let tmpdir = root.join("tmux");
        std::fs::create_dir_all(&tmpdir)?;
        // A test socket name with the owner watchdog (`common/private_tmux.rs`):
        // a killed test runs no `Drop`, and the daemonized server would
        // outlive it.
        let socket = private_tmux::test_socket_name("m6");
        let mut command = ah_mux::tmux::new_tmux_command();
        apply_env(&mut command, &user_env(user));
        command
            .env("TMUX_TMPDIR", &tmpdir)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["-L", &socket, "-f", "/dev/null"])
            .args(["new-session", "-d", "-s", "main", "-x", "200", "-y", "60"])
            .args(program)
            .args(private_tmux::owner_watchdog_args())
            .stdin(Stdio::null());
        let output = command.reliable_output().context("start the private tmux server")?;
        log.record(format!(
            "tmux -L {socket} new-session: {:?} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
        ensure!(
            output.status.success(),
            "the private tmux server did not start; {}",
            log.context()
        );
        let mut server = Self {
            socket,
            tmpdir,
            initial_pane: String::new(),
            pid: None,
        };
        server.initial_pane = server.query("main:0", "#{pane_id}")?;
        server.pid = server.query("main:0", "#{pid}")?.parse().ok();
        Ok(server)
    }

    fn command(&self) -> Command {
        let mut command = ah_mux::tmux::new_tmux_command();
        command
            .env("TMUX_TMPDIR", &self.tmpdir)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["-L", &self.socket])
            .stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let output = self.command().args(args).reliable_output().context("run tmux")?;
        ensure!(
            output.status.success(),
            "tmux {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn query(&self, target: &str, format: &str) -> Result<String> {
        Ok(self.run(&["display-message", "-p", "-t", target, format])?.trim().to_string())
    }

    /// The environment of a process running inside the initial pane, which is
    /// what `ah` started from that pane would see (`$TMUX`, `$TMUX_PANE`;
    /// <https://man.openbsd.org/tmux.1#ENVIRONMENT>).
    fn client_env(&self) -> Result<Vec<(String, String)>> {
        let socket_path = self.query("main:0", "#{socket_path}")?;
        let pid = self.query("main:0", "#{pid}")?;
        Ok(vec![
            ("TMUX".into(), format!("{socket_path},{pid},0")),
            ("TMUX_PANE".into(), self.initial_pane.clone()),
            (
                "TMUX_TMPDIR".into(),
                self.tmpdir.to_string_lossy().into_owned(),
            ),
        ])
    }

    fn window_count(&self) -> Result<usize> {
        Ok(self.run(&["list-windows", "-a", "-F", "#{window_id}"])?.lines().count())
    }

    fn panes(&self) -> Result<Vec<TmuxPane>> {
        let format = "#{pane_dead}\t#{pane_id}\t#{session_name}:#{window_index}\t#{window_name}\t\
                      #{@ah_attach_session}\t#{pane_top}\t#{pane_left}\t#{pane_start_command}";
        Ok(self
            .run(&["list-panes", "-a", "-F", format])?
            .lines()
            .filter_map(|line| {
                let fields: Vec<&str> = line.splitn(8, '\t').collect();
                (fields.len() == 8 && fields[0] == "0").then(|| TmuxPane {
                    id: fields[1].into(),
                    window: fields[2].into(),
                    window_name: fields[3].into(),
                    marker: fields[4].into(),
                    top: fields[5].parse().unwrap_or(0),
                    left: fields[6].parse().unwrap_or(0),
                    start_command: fields[7].into(),
                })
            })
            .collect())
    }

    fn panes_marked(&self, session_id: &str) -> Result<Vec<TmuxPane>> {
        Ok(self.panes()?.into_iter().filter(|p| p.marker == session_id).collect())
    }

    /// The pane's screen and scrollback, lines joined.
    fn capture(&self, pane: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-J", "-S", "-", "-t", pane])
    }

    /// Type `text` and Enter into the pane, as a user would.
    fn type_line(&self, pane: &str, text: &str) -> Result<()> {
        self.run(&["send-keys", "-t", pane, "-l", text])?;
        self.run(&["send-keys", "-t", pane, "Enter"])?;
        Ok(())
    }

    /// Wait until the pane shows `needle` at least `times` times.
    async fn wait_for_text(&self, pane: &str, needle: &str, times: usize) -> Result<bool> {
        let deadline = Instant::now() + PAINT_TIMEOUT;
        while Instant::now() < deadline {
            if self.capture(pane).unwrap_or_default().matches(needle).count() >= times {
                return Ok(true);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok(false)
    }
}

impl Drop for TmuxServer {
    fn drop(&mut self) {
        // Our own private server only (`-L <unique>` under our TMUX_TMPDIR).
        let killed = self
            .command()
            .arg("kill-server")
            .reliable_output()
            .is_ok_and(|o| o.status.success());
        if !killed {
            // The socket is gone (its directory was removed first): the
            // server this test started is still its own, by pid.
            if let Some(pid) = self.pid {
                // SAFETY: `kill` takes no pointers.
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
            }
        }
    }
}

/// The one live pane attached to `session_id`; fails if there is not
/// exactly one.
fn the_marked_pane(tmux: &TmuxServer, session_id: &str, log: &TestLog) -> Result<TmuxPane> {
    let marked = tmux.panes_marked(session_id)?;
    ensure!(
        marked.len() == 1,
        "expected exactly one pane attached to {session_id}, found {marked:?}; {}",
        log.context()
    );
    Ok(marked.into_iter().next().expect("one pane"))
}

/// The pane runs the plain attach addressed at the catalog name — and carries
/// no credential on its command line.
fn assert_pane_runs_plain_attach(
    pane: &TmuxPane,
    session_id: &str,
    api_key: &str,
    log: &TestLog,
) -> Result<()> {
    let command = &pane.start_command;
    ensure!(
        command.contains("session attach")
            && command.contains(&format!("--server {SERVER_NAME}"))
            && command.contains(session_id)
            && !command.contains("--split")
            && !command.contains("--running"),
        "the pane must run the plain attach with --server {SERVER_NAME}: {command:?}; {}",
        log.context()
    );
    ensure!(
        !command.contains(api_key)
            && !command.contains("--api-key")
            && !command.contains("--token"),
        "no credential may be on the pane's command line; {}",
        log.context()
    );
    Ok(())
}

// =============================================================================
// Processes (the evidence for backends whose screens this suite does not read)
// =============================================================================

/// PIDs of live plain `ah session attach … -- <session_id>` processes.
fn attach_processes(session_id: &str) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let raw = std::fs::read(entry.path().join("cmdline")).ok()?;
            let argv: Vec<String> = raw
                .split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect();
            let is_attach = argv.windows(2).any(|w| w[0] == "session" && w[1] == "attach")
                && argv.last().is_some_and(|last| last == session_id)
                && !argv.iter().any(|arg| arg == "--split" || arg == "--running");
            is_attach.then_some(pid)
        })
        .collect()
}

/// Wait until `count` attach processes for `session_id` have connected.
///
/// An attach that logs to a file (`AH_LOG_FILE` in its environment: the
/// multiplexer servers this suite starts pass the pane log on, see
/// [`user_env`]) logs `terminal attach connected` with its pid once its
/// terminal WebSocket is open, and that line is the evidence. Being alive is
/// not: an attach retries a first connection that fails transiently
/// (`specs/CLI/session.md` § FIRST CONNECTION), so one that cannot connect
/// stays alive for its whole --connect-timeout. Only for an attach without
/// `AH_LOG_FILE` (a multiplexer that does not pass its environment on to
/// the panes it spawns; seen with headless WezTerm) is surviving a few
/// seconds taken as the evidence, as before the retry existed. Returns the
/// connected attaches.
async fn wait_for_connected_attaches(session_id: &str, count: usize) -> Vec<u32> {
    let deadline = Instant::now() + PAINT_TIMEOUT;
    let mut alive_since: std::collections::HashMap<u32, Instant> = Default::default();
    loop {
        let now = Instant::now();
        let running = attach_processes(session_id);
        alive_since.retain(|pid, _| running.contains(pid));
        let connected: Vec<u32> = running
            .into_iter()
            .filter(|pid| match attach_log_file(*pid) {
                Some(log) => logged_connected(&log, *pid, session_id),
                None => {
                    now.duration_since(*alive_since.entry(*pid).or_insert(now))
                        >= Duration::from_secs(3)
                }
            })
            .collect();
        if connected.len() >= count || now >= deadline {
            return connected;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// The `AH_LOG_FILE` in process `pid`'s environment, if any.
fn attach_log_file(pid: u32) -> Option<PathBuf> {
    let environ = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    environ.split(|byte| *byte == 0).find_map(|entry| {
        let value = entry.strip_prefix(format!("{}=", ah_logging::AH_LOG_FILE_ENV).as_bytes())?;
        Some(PathBuf::from(String::from_utf8_lossy(value).into_owned()))
    })
}

/// Whether `log` has the line attach `pid` writes once connected to
/// `session_id`.
fn logged_connected(log: &Path, pid: u32, session_id: &str) -> bool {
    // The attaches run on a terminal, so their log lines carry SGR colour.
    let text = strip_sgr(&std::fs::read_to_string(log).unwrap_or_default());
    let pid_field = format!("pid={pid}");
    text.lines().any(|line| {
        line.contains(ATTACH_CONNECTED_LOG)
            && line.contains(session_id)
            && line.split_whitespace().any(|word| word == pid_field)
    })
}

/// `text` without its SGR escape sequences (`ESC [ … m`).
fn strip_sgr(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

#[test]
fn strip_sgr_removes_colour_only() {
    assert_eq!(
        strip_sgr("\u{1b}[3mpid\u{1b}[0m\u{1b}[2m=\u{1b}[0m42 done"),
        "pid=42 done"
    );
}

/// What an attach logs once its terminal WebSocket is open
/// (`session_attach::connect_within`).
const ATTACH_CONNECTED_LOG: &str = "terminal attach connected";

/// Record each remaining attach process of `session_id` (state, parent,
/// what it waits in) in the test log, to say why one did not end.
fn record_attach_processes(session_id: &str, log: &mut TestLog) {
    for pid in attach_processes(session_id) {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let field = |name: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .unwrap_or("?")
                .trim()
                .to_string()
        };
        let wchan = std::fs::read_to_string(format!("/proc/{pid}/wchan")).unwrap_or_default();
        log.record(format!(
            "attach process {pid}: state={} ppid={} wchan={wchan} sigcgt={} sigign={}",
            field("State:"),
            field("PPid:"),
            field("SigCgt:"),
            field("SigIgn:")
        ));
    }
}

/// Kill attach processes left for `session_id` (they are this test's own:
/// the session id is unique to it).
fn reap_attaches(session_id: &str) {
    for pid in attach_processes(session_id) {
        if let Ok(pid) = libc::pid_t::try_from(pid) {
            // SAFETY: `kill` takes no pointers.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }
}

/// Every live attach process for `session_id` runs the plain attach
/// addressed at the catalog name, and neither its command line nor its
/// environment carries the API key (`/proc/<pid>/cmdline`, `/proc/<pid>/environ`).
fn assert_attaches_carry_no_credential(
    session_id: &str,
    api_key: &str,
    log: &TestLog,
) -> Result<()> {
    let pids = attach_processes(session_id);
    ensure!(
        !pids.is_empty(),
        "no attach process for {session_id} to inspect; {}",
        log.context()
    );
    for pid in pids {
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let argv: Vec<String> = cmdline
            .split(|byte| *byte == 0)
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        ensure!(
            argv.windows(2).any(|w| w[0] == "--server" && w[1] == SERVER_NAME),
            "attach {pid} must address --server {SERVER_NAME}: {argv:?}; {}",
            log.context()
        );
        ensure!(
            !argv.iter().any(|arg| arg.contains(api_key)
                || arg == "--api-key"
                || arg == "--bearer-token"
                || arg == "--token"),
            "attach {pid} has a credential on its command line; {}",
            log.context()
        );
        // The process may have exited between the listing and this read;
        // only an environment actually read is judged.
        if let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) {
            ensure!(
                !String::from_utf8_lossy(&environ).contains(api_key),
                "attach {pid} has the API key in its environment; {}",
                log.context()
            );
        }
    }
    Ok(())
}

/// Wait until no attach process for `session_id` is left (its window or
/// pane was closed).
async fn wait_for_no_attaches(session_id: &str) -> bool {
    let deadline = Instant::now() + PAINT_TIMEOUT;
    while Instant::now() < deadline {
        if attach_processes(session_id).is_empty() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    false
}

/// The standard fixture: a hub, one routed recorded session, and the user.
struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    config: HubConfig,
    hub: Option<Hub>,
    recorded: Vec<RecordedSession>,
    user: UserHost,
}

impl Fixture {
    async fn new(log: &mut TestLog) -> Result<Self> {
        let tmp = tempfile::Builder::new().prefix("ah-m6-").tempdir_in("/tmp")?;
        let root = canonical_root(&tmp)?;
        let config = HubConfig::new(&root)?;
        let hub = Hub::start(&config)?;
        log.record(format!("hub at {}", hub.rest_url));
        let user = user_with_catalog(&root, &hub, &config.api_key, log)?;
        Ok(Self {
            _tmp: tmp,
            root,
            config,
            hub: Some(hub),
            recorded: Vec::new(),
            user,
        })
    }

    fn hub(&self) -> &Hub {
        self.hub.as_ref().expect("the hub is running")
    }

    /// A new running session: a recorded PTY that prints `marker` and then
    /// echoes what it is sent, routed through executor `executor_id`.
    async fn running_session(&mut self, marker: &str, executor_id: &str) -> Result<String> {
        let recorder_id = format!("m6-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let recorded =
            RecordedSession::start(socket_root("ah-m6-pty-")?, &recorder_id, marker).await?;
        let session_id = self.hub().route(RouteSpec {
            session_id: None,
            recorder_id,
            socket: recorded.socket.clone(),
            executor_id: executor_id.to_string(),
            status: SessionStatus::Running,
        })?;
        self.recorded.push(recorded);
        Ok(session_id)
    }

    async fn tear_down(mut self, session_ids: &[String]) {
        for session_id in session_ids {
            reap_attaches(session_id);
        }
        if let Some(hub) = self.hub.take() {
            hub.stop();
        }
        for recorded in self.recorded.drain(..) {
            recorded.cleanup().await;
        }
    }
}

// =============================================================================
// The tests
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_attach_split_none_opens_and_reuses_window() -> Result<()> {
    const MARKER: &str = "M6-AGENT-TUI-IS-UP";
    let mut log = TestLog::create(SUITE, "test_attach_split_none_opens_and_reuses_window")?;
    let mut fixture = Fixture::new(&mut log).await?;
    let session_id = fixture.running_session(MARKER, "m6-executor").await?;
    let tmux = TmuxServer::start(&fixture.root, &fixture.user, &mut log)?;
    let inside_tmux = tmux.client_env()?;
    let windows_before = tmux.window_count()?;

    // --- First placement: a new window named after the session ------------
    let first = run_ah_in(
        &fixture.user,
        &inside_tmux,
        &[
            "session",
            "attach",
            "--split",
            "none",
            "--server",
            SERVER_NAME,
            &session_id,
        ],
        &mut log,
    )?;
    ensure!(
        first.status.success() && stdout_of(&first).contains("Attached session"),
        "attach --split none must open a window; {}",
        log.context()
    );
    ensure!(
        tmux.window_count()? == windows_before + 1,
        "exactly one window must have been opened; {}",
        log.context()
    );
    let pane = the_marked_pane(&tmux, &session_id, &log)?;
    ensure!(
        pane.window_name == format!("ah-attach-{session_id}"),
        "the window is named after the session: {:?}; {}",
        pane.window_name,
        log.context()
    );
    assert_pane_runs_plain_attach(&pane, &session_id, &fixture.config.api_key, &log)?;

    // The agent's terminal is repainted in the window...
    ensure!(
        tmux.wait_for_text(&pane.id, MARKER, 1).await?,
        "the placed attach must repaint the agent's terminal; pane shows {:?}; {}",
        tmux.capture(&pane.id).unwrap_or_default(),
        log.context()
    );
    assert_attaches_carry_no_credential(&session_id, &fixture.config.api_key, &log)?;
    // ...and accepts input: what is typed into the pane reaches the agent's
    // PTY, whose `cat` sends it back (tty echo + cat = two copies; a local
    // echo alone would be one).
    tmux.type_line(&pane.id, "TYPED-INTO-THE-PANE")?;
    ensure!(
        tmux.wait_for_text(&pane.id, "TYPED-INTO-THE-PANE", 2).await?,
        "keystrokes typed into the pane must reach the agent; pane shows {:?}; {}",
        tmux.capture(&pane.id).unwrap_or_default(),
        log.context()
    );

    // --- Second invocation: the existing window is focused, not duplicated -
    let second = run_ah_in(
        &fixture.user,
        &inside_tmux,
        &[
            "session",
            "attach",
            "--split",
            "none",
            "--server",
            SERVER_NAME,
            &session_id,
        ],
        &mut log,
    )?;
    ensure!(
        second.status.success() && stdout_of(&second).contains("already attached"),
        "a second attach --split none must focus the existing window; {}",
        log.context()
    );
    ensure!(
        tmux.window_count()? == windows_before + 1,
        "no second window may be opened; {}",
        log.context()
    );
    let again = the_marked_pane(&tmux, &session_id, &log)?;
    ensure!(
        again.id == pane.id,
        "still the same pane; {}",
        log.context()
    );

    // Before the fixture's temp root (which holds its socket) is removed.
    drop(tmux);
    fixture.tear_down(&[session_id]).await;
    log.record("passed");
    Ok(())
}

/// What one backend's run of the split modes came to.
enum BackendRun {
    Tested,
    Skipped(String),
}

const SPLIT_MODES: [&str; 3] = ["horizontal", "vertical", "auto"];

/// Run `ah session attach --split <mode> --multiplexer <backend> --server
/// <catalog name> <session>` from inside `mux_env`; it must succeed. Returns
/// its stdout.
fn run_place(
    fixture: &Fixture,
    mux_env: &[(String, String)],
    backend: &str,
    mode: &str,
    session_id: &str,
    log: &mut TestLog,
) -> Result<String> {
    let output = run_ah_in(
        &fixture.user,
        mux_env,
        &[
            "session",
            "attach",
            "--split",
            mode,
            "--multiplexer",
            backend,
            "--server",
            SERVER_NAME,
            session_id,
        ],
        log,
    )?;
    let stdout = stdout_of(&output);
    ensure!(
        output.status.success(),
        "{backend} --split {mode} failed: {stdout:?}; {}",
        log.context()
    );
    Ok(stdout)
}

/// [`run_place`], expecting a new pane (not a window fallback). Returns its
/// stdout.
fn place_split(
    fixture: &Fixture,
    mux_env: &[(String, String)],
    backend: &str,
    mode: &str,
    session_id: &str,
    log: &mut TestLog,
) -> Result<String> {
    let stdout = run_place(fixture, mux_env, backend, mode, session_id, log)?;
    ensure!(
        stdout.contains("Attached session") && stdout.contains("pane"),
        "{backend} --split {mode} must place the attach as a pane: {stdout:?}; {}",
        log.context()
    );
    ensure!(
        !stdout.contains("split was not possible"),
        "{backend} --split {mode} fell back to a window: {stdout:?}; {}",
        log.context()
    );
    Ok(stdout)
}

/// Placing `session_id` again with the same mode must focus the existing
/// placement: the command says so, and after a while there is still exactly
/// one attach process for the session.
async fn place_again_focuses(
    fixture: &Fixture,
    mux_env: &[(String, String)],
    backend: &str,
    mode: &str,
    session_id: &str,
    log: &mut TestLog,
) -> Result<()> {
    let stdout = run_place(fixture, mux_env, backend, mode, session_id, log)?;
    ensure!(
        stdout.contains("already attached"),
        "{backend} --split {mode} again must focus the existing placement: {stdout:?}; {}",
        log.context()
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    let live = attach_processes(session_id);
    ensure!(
        live.len() == 1,
        "{backend} --split {mode} again must not start a second attach: {live:?}; {}",
        log.context()
    );
    Ok(())
}

/// One placement's evidence on a backend whose screens this suite does not
/// read: exactly one attach process for the session, still alive a few
/// seconds later (connected), with no credential on it.
async fn expect_one_connected_attach(
    fixture: &Fixture,
    backend: &str,
    mode: &str,
    session_id: &str,
    log: &mut TestLog,
) -> Result<()> {
    let live = wait_for_connected_attaches(session_id, 1).await;
    if live.len() != 1 {
        record_pane_log(&fixture.user, log);
    }
    ensure!(
        live.len() == 1,
        "{backend} --split {mode}: expected one connected attach process, found {live:?}; {}",
        log.context()
    );
    assert_attaches_carry_no_credential(session_id, &fixture.config.api_key, log)
}

/// The marker name zellij panes and screen windows carry
/// (`ah_mux_core::pane_marker_name`).
fn marker_name(session_id: &str) -> String {
    format!("{}={session_id}", ah_tui_multiplexer::ATTACH_SESSION_MARKER)
}

/// The first executable `name` on this process's PATH.
fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(name)).find(|candidate| {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(candidate)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

fn binary_on_path(name: &str) -> bool {
    find_on_path(name).is_some()
}

// =============================================================================
// A private zellij session, with a client
// =============================================================================

/// A zellij session on a private socket directory, with a real client
/// attached to it — running in a private tmux server, as the user's own
/// terminal would run it. zellij lays out (and lists) the panes `zellij run`
/// opens only in a session with a client.
struct ZellijHost {
    socket_dir: PathBuf,
    name: String,
    env: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)>,
    /// The terminal the client runs in (set once the session exists).
    client: Option<TmuxServer>,
}

impl ZellijHost {
    /// `None` when zellij is not installed.
    async fn start(fixture: &Fixture, log: &mut TestLog) -> Result<Option<Self>> {
        if !binary_on_path("zellij") {
            return Ok(None);
        }
        let socket_dir = socket_root("m6z-")?;
        let name = format!("m6-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        // A fresh zellij greets its first client with a floating "About
        // Zellij" release-notes pane, and while that is focused the panes
        // `zellij run` opens in the tab are never laid out (zellij 0.44.1):
        // run it as a configured user's zellij is, without the greeting.
        let config = socket_dir.join("config.kdl");
        std::fs::write(
            &config,
            "show_startup_tips false\nshow_release_notes false\n",
        )
        .context("write the zellij configuration")?;
        let mut env = user_env(&fixture.user);
        env.push((
            "ZELLIJ_CONFIG_FILE".into(),
            Some(config.clone().into_os_string()),
        ));
        // A bounded retry: an attach that races the session's start-up exits
        // at once, and with it the only pane of the client's tmux server.
        let attach = shell_words::join(["zellij", "attach", name.as_str()]);
        let client_program = shell_words::join([
            "env".to_string(),
            format!("ZELLIJ_SOCKET_DIR={}", socket_dir.display()),
            format!("ZELLIJ_CONFIG_FILE={}", config.display()),
            "sh".to_string(),
            "-c".to_string(),
            format!("for i in $(seq 1 40); do {attach} && exit 0; sleep 0.5; done; sleep 600"),
        ]);
        // The session first (so its server has the user's environment, not
        // tmux's), then the client.
        let mut host = Self {
            socket_dir,
            name,
            env,
            client: None,
        };
        let created = host.command(&["attach", "--create-background", &host.name])?;
        log.record(format!("zellij create-background: {:?}", created.status));
        ensure!(
            created.status.success(),
            "the private zellij session did not start: {}; {}",
            String::from_utf8_lossy(&created.stderr),
            log.context()
        );
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let listed = host.command(&["list-sessions", "--short"])?;
            if String::from_utf8_lossy(&listed.stdout)
                .lines()
                .any(|line| line.trim() == host.name)
            {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "zellij session {} was never listed; {}",
                host.name,
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        host.client = Some(TmuxServer::start_running(
            &fixture.root,
            &fixture.user,
            log,
            Some(&client_program),
        )?);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !host.has_client() {
            if Instant::now() >= deadline {
                // What the client's terminal shows says why it is not there.
                let screen = host
                    .client
                    .as_ref()
                    .and_then(|tmux| tmux.capture("main:0").ok())
                    .unwrap_or_else(|| "(the client's tmux server is gone)".into());
                log.record(format!("zellij client terminal:\n{screen}"));
            }
            ensure!(
                Instant::now() < deadline,
                "the zellij client never attached to {}; {}",
                host.name,
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Ok(Some(host))
    }

    fn command(&self, args: &[&str]) -> Result<std::process::Output> {
        let mut command = Command::new("zellij");
        apply_env(&mut command, &self.env);
        command
            .env("ZELLIJ_SOCKET_DIR", &self.socket_dir)
            .env_remove("ZELLIJ")
            .env_remove("ZELLIJ_SESSION_NAME")
            .env_remove("ZELLIJ_PANE_ID")
            .args(args)
            .stdin(Stdio::null());
        Ok(command.reliable_output()?)
    }

    fn action(&self, args: &[&str]) -> Result<String> {
        let mut argv = vec!["--session", self.name.as_str(), "action"];
        argv.extend_from_slice(args);
        let output = self.command(&argv)?;
        ensure!(
            output.status.success(),
            "zellij action {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// A JSON listing action (`list-tabs --json`, `list-panes --json`).
    /// zellij 0.44.1 exits 0 printing nothing when its server answers a CLI
    /// action before the action produced its output (the server waits at
    /// most a second, which a loaded machine exceeds); a listing always
    /// prints at least `[]`, so an empty answer is asked again (bounded).
    fn listing(&self, args: &[&str]) -> Result<serde_json::Value> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let json = self.action(args)?;
            if !json.trim().is_empty() {
                return serde_json::from_str(&json)
                    .with_context(|| format!("zellij action {args:?} printed {json:?}"));
            }
            ensure!(
                Instant::now() < deadline,
                "zellij action {args:?} printed nothing for 30 s"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Whether a client is looking at a tab of the session.
    fn has_client(&self) -> bool {
        self.listing(&["list-tabs", "--json", "--state"])
            .ok()
            .and_then(|tabs| {
                tabs.as_array().map(|tabs| tabs.iter().any(|tab| tab["active"] == true))
            })
            .unwrap_or(false)
    }

    /// The environment of `ah` started in the client's first pane.
    fn inside(&self) -> Vec<(String, String)> {
        vec![
            (
                "ZELLIJ_TEST_SOCKET_DIR".to_string(),
                self.socket_dir.to_string_lossy().into_owned(),
            ),
            ("ZELLIJ_SESSION_NAME".to_string(), self.name.clone()),
            ("ZELLIJ_PANE_ID".to_string(), "0".to_string()),
            ("ZELLIJ".to_string(), "0".to_string()),
        ]
    }

    /// [`Self::inside`], with the `zellij` that `ah` runs answering as
    /// `answers` says. Only the `ah` processes see a wrapper; the test's own
    /// `zellij` calls (listing the panes) use the installed one.
    fn inside_with(&self, answers: ZellijAnswers) -> Result<Vec<(String, String)>> {
        let mut inside = self.inside();
        if answers == ZellijAnswers::Late {
            let wrapper_dir = zellij_answering_late(&self.socket_dir.join("bin"))?;
            let path = std::env::var_os("PATH").unwrap_or_default();
            let path = std::env::join_paths(
                std::iter::once(wrapper_dir).chain(std::env::split_paths(&path)),
            )
            .context("build PATH with the zellij wrapper first")?;
            inside.push(("PATH".to_string(), path.to_string_lossy().into_owned()));
        }
        Ok(inside)
    }

    /// Record what the session shows (its panes, with their exit status, and
    /// the client's screen) in the test log, to say why a placement failed.
    fn record_state(&self, log: &mut TestLog) {
        let panes = self
            .action(&["list-panes", "--json", "--all"])
            .unwrap_or_else(|err| format!("(list-panes failed: {err})"));
        log.record(format!("zellij panes:\n{panes}"));
        let screen = self
            .client
            .as_ref()
            .and_then(|tmux| tmux.capture("main:0").ok())
            .unwrap_or_else(|| "(the client's tmux server is gone)".into());
        log.record(format!("zellij client terminal:\n{screen}"));
    }

    /// The live terminal panes named `name` (`list-panes --json`).
    fn live_panes_named(&self, name: &str) -> Result<Vec<serde_json::Value>> {
        let panes: Vec<serde_json::Value> =
            serde_json::from_value(self.listing(&["list-panes", "--json", "--all"])?)?;
        Ok(panes
            .into_iter()
            .filter(|pane| {
                pane["is_plugin"] == false && pane["exited"] == false && pane["title"] == name
            })
            .collect())
    }
}

impl Drop for ZellijHost {
    fn drop(&mut self) {
        // Our own session on our own socket directory only.
        let _ = self.command(&["kill-session", &self.name]);
        let _ = self.command(&["delete-session", &self.name, "--force"]);
        let _ = std::fs::remove_dir_all(&self.socket_dir);
    }
}

/// zellij `--split none`: a new tab named after the session, running the
/// attach in a pane the marker names; placing it again focuses it; closing
/// the tab ends the attach.
async fn split_none_zellij(
    fixture: &Fixture,
    session_id: &str,
    answers: ZellijAnswers,
    log: &mut TestLog,
) -> Result<BackendRun> {
    let Some(host) = ZellijHost::start(fixture, log).await? else {
        return Ok(BackendRun::Skipped("zellij is not installed".into()));
    };
    let inside = host.inside_with(answers)?;
    let result = async {
        let stdout = run_place(fixture, &inside, "zellij", "none", session_id, log)?;
        ensure!(
            stdout.contains("Attached session") && stdout.contains("window"),
            "zellij --split none must open a tab: {stdout:?}; {}",
            log.context()
        );
        expect_one_connected_attach(fixture, "zellij", "none", session_id, log).await?;
        let named = host.live_panes_named(&marker_name(session_id))?;
        ensure!(
            named.len() == 1 && named[0]["tab_name"] == format!("ah-attach-{session_id}").as_str(),
            "zellij --split none: one marked pane in a tab named after the session, found \
             {named:?}; {}",
            log.context()
        );
        place_again_focuses(fixture, &inside, "zellij", "none", session_id, log).await?;
        ensure!(
            host.live_panes_named(&marker_name(session_id))?.len() == 1,
            "zellij --split none again must not open a second tab; {}",
            log.context()
        );
        let tab_id = named[0]["tab_id"].as_u64().context("tab_id")?.to_string();
        host.action(&["close-tab-by-id", &tab_id])?;
        ensure!(
            wait_for_no_attaches(session_id).await,
            "closing the zellij tab must end its attach; {}",
            log.context()
        );
        Ok(BackendRun::Tested)
    }
    .await;
    if result.is_err() {
        host.record_state(log);
        record_pane_log(&fixture.user, log);
        record_attach_processes(session_id, log);
    }
    reap_attaches(session_id);
    drop(host);
    result
}

/// When the `zellij` that `ah` runs answers the actions that open a pane.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ZellijAnswers {
    /// As installed.
    AsInstalled,
    /// Before the pane exists, with no id. zellij 0.44.1's server answers a
    /// CLI action after at most one second (`ACTION_COMPLETION_TIMEOUT`,
    /// zellij-server/src/route.rs); on a loaded machine spawning the pane
    /// takes longer, so `zellij run` and `zellij action new-tab` exit 0
    /// printing no id, and the pane (or tab) appears some time later. A
    /// wrapper makes that deterministic: it answers at once, printing
    /// nothing, and performs the real action two seconds later. It also
    /// answers every other `list-panes` / `list-tabs` with nothing, as the
    /// server does when producing the listing takes over its second.
    Late,
}

/// A directory holding a `zellij` that answers `run` and `action new-tab`
/// early and every other listing with nothing (see [`ZellijAnswers::Late`]),
/// and runs every other command as the installed one does.
fn zellij_answering_late(dir: &Path) -> Result<PathBuf> {
    let real = find_on_path("zellij").context("zellij is not on PATH")?;
    let real = shell_words::quote(&real.to_string_lossy()).into_owned();
    std::fs::create_dir_all(dir).context("create the zellij wrapper directory")?;
    // Flips on each listing: present means the next listing is answered empty.
    let empty_next = shell_words::quote(&dir.join("empty-next").to_string_lossy()).into_owned();
    let wrapper = dir.join("zellij");
    ah_test_process_tree::write_executable(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --session ]; then a=$3; b=$4; else a=$1; b=$2; fi\n\
             if [ \"$a\" = run ] || {{ [ \"$a\" = action ] && [ \"$b\" = new-tab ]; }}; then\n\
             \x20 ( sleep 2; exec {real} \"$@\" ) </dev/null >/dev/null 2>&1 &\n\
             \x20 exit 0\n\
             fi\n\
             if [ \"$a\" = action ] && {{ [ \"$b\" = list-panes ] || [ \"$b\" = list-tabs ]; }}; then\n\
             \x20 if [ -e {empty_next} ]; then rm -f {empty_next}; exit 0; fi\n\
             \x20 : > {empty_next}\n\
             fi\n\
             exec {real} \"$@\"\n"
        ),
    )
    .context("write the zellij wrapper")?;
    Ok(dir.to_path_buf())
}

/// zellij split modes: each opens one marked pane running the attach;
/// placing it again focuses it; once its attach has ended, the pane no longer
/// counts and the next mode opens a new one.
async fn split_modes_zellij(
    fixture: &Fixture,
    session_id: &str,
    answers: ZellijAnswers,
    log: &mut TestLog,
) -> Result<BackendRun> {
    let Some(host) = ZellijHost::start(fixture, log).await? else {
        return Ok(BackendRun::Skipped("zellij is not installed".into()));
    };
    let inside = host.inside_with(answers)?;
    let result = async {
        for mode in SPLIT_MODES {
            place_split(fixture, &inside, "zellij", mode, session_id, log)?;
            expect_one_connected_attach(fixture, "zellij", mode, session_id, log).await?;
            ensure!(
                host.live_panes_named(&marker_name(session_id))?.len() == 1,
                "zellij --split {mode}: the new pane must carry the marker; {}",
                log.context()
            );
            place_again_focuses(fixture, &inside, "zellij", mode, session_id, log).await?;
            reap_attaches(session_id);
            ensure!(
                wait_for_no_attaches(session_id).await,
                "zellij --split {mode}: the attach did not end; {}",
                log.context()
            );
            let deadline = Instant::now() + PAINT_TIMEOUT;
            while !host.live_panes_named(&marker_name(session_id))?.is_empty() {
                ensure!(
                    Instant::now() < deadline,
                    "zellij --split {mode}: a pane whose attach ended still counts as live; {}",
                    log.context()
                );
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
        Ok(BackendRun::Tested)
    }
    .await;
    if result.is_err() {
        host.record_state(log);
        record_pane_log(&fixture.user, log);
        record_attach_processes(session_id, log);
    }
    reap_attaches(session_id);
    drop(host);
    result
}

// =============================================================================
// A private GNU screen session
// =============================================================================

/// A detached GNU screen session under a private `SCREENDIR`.
struct ScreenHost {
    dir: PathBuf,
    sty: String,
    env: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)>,
}

impl ScreenHost {
    /// `None` when screen is not installed.
    async fn start(fixture: &Fixture, log: &mut TestLog) -> Result<Option<Self>> {
        if !binary_on_path("screen") {
            return Ok(None);
        }
        let dir = socket_root("m6s-")?;
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let name = format!("m6-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let mut host = Self {
            dir,
            sty: String::new(),
            env: user_env(&fixture.user),
        };
        let started = host.command(&["-d", "-m", "-S", &name])?;
        ensure!(
            started.status.success(),
            "the private screen session did not start: {}; {}",
            String::from_utf8_lossy(&started.stderr),
            log.context()
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        while host.sty.is_empty() {
            ensure!(
                Instant::now() < deadline,
                "screen session {name} never listed; {}",
                log.context()
            );
            let listed = host.command(&["-ls"])?;
            if let Some(full) = String::from_utf8_lossy(&listed.stdout)
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .find(|full| full.ends_with(&format!(".{name}")))
            {
                host.sty = full.to_string();
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(Some(host))
    }

    fn command(&self, args: &[&str]) -> Result<std::process::Output> {
        let mut command = Command::new("screen");
        apply_env(&mut command, &self.env);
        command
            .env("SCREENDIR", &self.dir)
            .env_remove("STY")
            .env_remove("WINDOW")
            .args(args)
            .stdin(Stdio::null());
        Ok(command.reliable_output()?)
    }

    fn inside(&self) -> Vec<(String, String)> {
        vec![
            (
                "SCREENDIR".to_string(),
                self.dir.to_string_lossy().into_owned(),
            ),
            ("STY".to_string(), self.sty.clone()),
            ("WINDOW".to_string(), "0".to_string()),
        ]
    }

    /// Record the session's window listing in the test log, to say why a
    /// placement failed.
    fn record_state(&self, log: &mut TestLog) {
        let listing = match self.command(&["-S", &self.sty, "-Q", "windows", "%n\\t%t\\n"]) {
            Ok(output) => format!(
                "{:?} stdout={:?} stderr={:?}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
            Err(err) => format!("(screen -Q windows failed: {err})"),
        };
        log.record(format!("screen windows: {listing}"));
    }

    /// Numbers of the windows titled exactly `title`.
    ///
    /// A live session always lists at least one window, so an answer listing
    /// none is a query screen did not get to answer (seen under heavy load):
    /// it is asked again, bounded.
    fn windows_titled(&self, title: &str) -> Result<Vec<String>> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let listing = loop {
            let output = self.command(&["-S", &self.sty, "-Q", "windows", "%n\\t%t\\n"])?;
            let listing = String::from_utf8_lossy(&output.stdout).into_owned();
            if listing.contains('\t') {
                break listing;
            }
            ensure!(
                Instant::now() < deadline,
                "screen -Q windows listed no window for 30 s: {:?} {listing:?} {:?}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            std::thread::sleep(Duration::from_millis(200));
        };
        Ok(listing
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(_, window_title)| *window_title == title)
            .map(|(number, _)| number.to_string())
            .collect())
    }

    fn kill_window(&self, number: &str) -> Result<()> {
        let output = self.command(&["-S", &self.sty, "-p", number, "-X", "kill"])?;
        ensure!(
            output.status.success(),
            "screen kill window {number}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
}

impl Drop for ScreenHost {
    fn drop(&mut self) {
        // Our own session under our own SCREENDIR only.
        if !self.sty.is_empty() {
            let _ = self.command(&["-S", &self.sty, "-X", "quit"]);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// GNU screen `--split none`: a new window titled after the session running
/// the attach; placing it again focuses it (found by that title, which is
/// kept); killing the window ends the attach.
async fn split_none_screen(
    fixture: &Fixture,
    session_id: &str,
    log: &mut TestLog,
) -> Result<BackendRun> {
    let Some(host) = ScreenHost::start(fixture, log).await? else {
        return Ok(BackendRun::Skipped("GNU screen is not installed".into()));
    };
    let inside = host.inside();
    let title = format!("ah-attach-{session_id}");
    let result = async {
        let stdout = run_place(fixture, &inside, "screen", "none", session_id, log)?;
        ensure!(
            stdout.contains("Attached session") && stdout.contains("window"),
            "screen --split none must open a window: {stdout:?}; {}",
            log.context()
        );
        expect_one_connected_attach(fixture, "screen", "none", session_id, log).await?;
        let windows = host.windows_titled(&title)?;
        ensure!(
            windows.len() == 1,
            "screen --split none: one window titled {title}, found {windows:?}; {}",
            log.context()
        );
        place_again_focuses(fixture, &inside, "screen", "none", session_id, log).await?;
        ensure!(
            host.windows_titled(&title)? == windows,
            "screen --split none again must keep the one window and its title; {}",
            log.context()
        );
        host.kill_window(&windows[0])?;
        ensure!(
            wait_for_no_attaches(session_id).await,
            "killing the screen window must end its attach; {}",
            log.context()
        );
        Ok(BackendRun::Tested)
    }
    .await;
    if result.is_err() {
        host.record_state(log);
        record_pane_log(&fixture.user, log);
        record_attach_processes(session_id, log);
    }
    reap_attaches(session_id);
    drop(host);
    result
}

/// GNU screen split modes: each opens one region whose window runs the
/// attach and is titled with the marker; placing it again focuses it;
/// killing the window ends the attach.
async fn split_modes_screen(
    fixture: &Fixture,
    session_id: &str,
    log: &mut TestLog,
) -> Result<BackendRun> {
    let Some(host) = ScreenHost::start(fixture, log).await? else {
        return Ok(BackendRun::Skipped("GNU screen is not installed".into()));
    };
    let inside = host.inside();
    let result = async {
        for mode in SPLIT_MODES {
            place_split(fixture, &inside, "screen", mode, session_id, log)?;
            expect_one_connected_attach(fixture, "screen", mode, session_id, log).await?;
            let windows = host.windows_titled(&marker_name(session_id))?;
            ensure!(
                windows.len() == 1,
                "screen --split {mode}: one window titled with the marker, found {windows:?}; {}",
                log.context()
            );
            place_again_focuses(fixture, &inside, "screen", mode, session_id, log).await?;
            host.kill_window(&windows[0])?;
            ensure!(
                wait_for_no_attaches(session_id).await,
                "screen --split {mode}: killing the window must end its attach; {}",
                log.context()
            );
        }
        Ok(BackendRun::Tested)
    }
    .await;
    if result.is_err() {
        host.record_state(log);
        record_pane_log(&fixture.user, log);
        record_attach_processes(session_id, log);
    }
    reap_attaches(session_id);
    drop(host);
    result
}

async fn split_modes_tmux(
    fixture: &Fixture,
    session_id: &str,
    marker: &str,
    log: &mut TestLog,
) -> Result<BackendRun> {
    let tmux = TmuxServer::start(&fixture.root, &fixture.user, log)?;
    let inside = tmux.client_env()?;
    for mode in SPLIT_MODES {
        place_split(fixture, &inside, "tmux", mode, session_id, log)?;
        ensure!(
            tmux.window_count()? == 1,
            "tmux --split {mode} must split the current window, not open one; {}",
            log.context()
        );
        let pane = the_marked_pane(&tmux, session_id, log)?;
        ensure!(
            pane.window == "main:0",
            "tmux --split {mode} must split the window the command ran in: {pane:?}; {}",
            log.context()
        );
        // The dashboard's direction for the mode (view_placement): horizontal
        // puts the new pane below, vertical and auto beside.
        let (below, beside) = (
            pane.top > 0 && pane.left == 0,
            pane.left > 0 && pane.top == 0,
        );
        let expected = if mode == "horizontal" { below } else { beside };
        ensure!(
            expected,
            "tmux --split {mode} placed the pane at top={} left={}; {}",
            pane.top,
            pane.left,
            log.context()
        );
        assert_pane_runs_plain_attach(&pane, session_id, &fixture.config.api_key, log)?;
        ensure!(
            tmux.wait_for_text(&pane.id, marker, 1).await?,
            "the tmux {mode} pane must repaint the agent's terminal; {}",
            log.context()
        );
        // Close it, so the next mode places a new pane rather than focusing
        // this one.
        tmux.run(&["kill-pane", "-t", &pane.id])?;
    }
    Ok(BackendRun::Tested)
}

/// WezTerm: a headless `wezterm-mux-server` on a private socket and runtime
/// directory (no GUI, no display needed).
async fn split_modes_wezterm(
    fixture: &Fixture,
    session_id: &str,
    log: &mut TestLog,
) -> Result<BackendRun> {
    if !binary_on_path("wezterm") || !binary_on_path("wezterm-mux-server") {
        return Ok(BackendRun::Skipped(
            "wezterm / wezterm-mux-server is not installed".into(),
        ));
    }
    let base = socket_root("m6w-")?;
    let runtime = base.join("run");
    std::fs::create_dir_all(&runtime)?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700))?;
    }
    let socket = runtime.join("srv.sock");
    let wez_env = |command: &mut Command| {
        apply_env(command, &user_env(&fixture.user));
        command
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WEZTERM_UNIX_SOCKET", &socket)
            .env_remove("WEZTERM_PANE")
            .stdin(Stdio::null());
    };
    let mut daemon = Command::new("wezterm-mux-server");
    wez_env(&mut daemon);
    let started = daemon
        .args([
            "--config",
            &format!(
                "unix_domains = {{ {{ name = 'm6', socket_path = '{}' }} }}",
                socket.display()
            ),
            "--daemonize",
        ])
        .reliable_output()?;
    ensure!(
        started.status.success(),
        "the private wezterm mux server did not start: {}; {}",
        String::from_utf8_lossy(&started.stderr),
        log.context()
    );
    let list = || -> Option<serde_json::Value> {
        let mut command = Command::new("wezterm");
        wez_env(&mut command);
        let output = command
            .args(["cli", "--prefer-mux", "list", "--format", "json"])
            .reliable_output()
            .ok()?;
        output
            .status
            .success()
            .then(|| serde_json::from_slice(&output.stdout).ok())
            .flatten()
    };
    let mut first_pane = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while first_pane.is_none() && Instant::now() < deadline {
        first_pane = list().and_then(|panes| panes.as_array()?.first()?.get("pane_id")?.as_u64());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let result = async {
        let first_pane = first_pane.with_context(|| {
            format!(
                "the wezterm mux server never listed a pane; {}",
                log.context()
            )
        })?;
        let inside = vec![
            (
                "WEZTERM_TEST_UNIX_SOCKET".to_string(),
                socket.to_string_lossy().into_owned(),
            ),
            (
                "WEZTERM_TEST_RUNTIME_DIR".to_string(),
                runtime.to_string_lossy().into_owned(),
            ),
            ("WEZTERM_PANE".to_string(), first_pane.to_string()),
        ];
        for (index, mode) in SPLIT_MODES.into_iter().enumerate() {
            let stdout = place_split(fixture, &inside, "wezterm", mode, session_id, log)?;
            // WezTerm has no pane markers: the split is placed, and the user
            // is told that placing it again will not find it.
            ensure!(
                stdout.contains("Warning: wezterm cannot mark this pane"),
                "wezterm --split {mode} must warn that the pane is not found again: {stdout:?}; {}",
                log.context()
            );
            let live = wait_for_connected_attaches(session_id, index + 1).await;
            ensure!(
                live.len() == index + 1,
                "wezterm --split {mode}: expected {} connected attach process(es) in its panes, \
                 found {live:?}; {}",
                index + 1,
                log.context()
            );
        }
        Ok(BackendRun::Tested)
    }
    .await;
    // The daemonized server is ours: it lives in our private runtime dir.
    if let Some(pid) = std::fs::read_to_string(runtime.join("wezterm").join("pid"))
        .ok()
        .and_then(|raw| raw.trim().parse::<libc::pid_t>().ok())
    {
        // SAFETY: `kill` takes no pointers.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    reap_attaches(session_id);
    let _ = std::fs::remove_dir_all(&base);
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_attach_split_modes_each_backend() -> Result<()> {
    const MARKER: &str = "M6-SPLIT-PANE-IS-UP";
    let mut log = TestLog::create(SUITE, "test_attach_split_modes_each_backend")?;
    let mut fixture = Fixture::new(&mut log).await?;
    let session_id = fixture.running_session(MARKER, "m6-executor").await?;

    let mut report: Vec<(&str, BackendRun)> = Vec::new();
    // tmux runs unconditionally: it is the backend every host of this suite
    // has, and the only one whose pane contents are read back here.
    report.push((
        "tmux",
        split_modes_tmux(&fixture, &session_id, MARKER, &mut log).await?,
    ));
    reap_attaches(&session_id);
    report.push((
        "zellij",
        split_modes_zellij(&fixture, &session_id, ZellijAnswers::AsInstalled, &mut log).await?,
    ));
    report.push((
        "screen",
        split_modes_screen(&fixture, &session_id, &mut log).await?,
    ));
    report.push((
        "wezterm",
        split_modes_wezterm(&fixture, &session_id, &mut log).await?,
    ));
    // Backends this suite does not launch. Each is named with the reason, so
    // a green run says exactly what it covered.
    report.push((
        "kitty",
        BackendRun::Skipped(
            "a GUI terminal emulator: its remote-control instance needs a display server, and \
             this suite starts only headless multiplexer servers"
                .into(),
        ),
    ));
    report.push((
        "tilix / ghostty / iterm2 / windows-terminal",
        BackendRun::Skipped("GUI terminals, or not this OS".into()),
    ));
    report.push((
        "vim / neovim / emacs",
        BackendRun::Skipped("editor-hosted backends: they need a running editor instance".into()),
    ));

    for (backend, run) in &report {
        let line = match run {
            BackendRun::Tested => {
                format!("M6 backend {backend}: tested (horizontal, vertical, auto)")
            }
            BackendRun::Skipped(why) => format!("M6 backend {backend}: SKIPPED — {why}"),
        };
        eprintln!("{line}");
        log.record(line);
    }
    ensure!(
        matches!(report[0], ("tmux", BackendRun::Tested)),
        "tmux must always be tested; {}",
        log.context()
    );

    fixture.tear_down(&[session_id]).await;
    log.record("passed");
    Ok(())
}

/// Regression: on a loaded machine zellij answers `run` and `action new-tab`
/// before the new pane exists, printing no id (see [`ZellijAnswers::Late`]).
/// A split used to be reported with a placeholder pane id, left unmarked and
/// placed again as a duplicate ("the new pane must carry the marker"), and a
/// `none` placement marked the pane of the tab the user was in instead of the
/// new tab's. Every split mode, and `none`, must still mark the new pane and
/// focus it when placed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_attach_on_zellij_when_answers_precede_the_pane() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_attach_on_zellij_when_answers_precede_the_pane")?;
    let mut fixture = Fixture::new(&mut log).await?;
    let session_id = fixture.running_session("M6-ZELLIJ-LATE-PANE", "m6-executor").await?;
    let report = [
        (
            "split modes",
            split_modes_zellij(&fixture, &session_id, ZellijAnswers::Late, &mut log).await?,
        ),
        (
            "--split none",
            split_none_zellij(&fixture, &session_id, ZellijAnswers::Late, &mut log).await?,
        ),
    ];
    for (what, run) in &report {
        let line = match run {
            BackendRun::Tested => format!("M6 backend zellij (late answers), {what}: tested"),
            BackendRun::Skipped(why) => {
                format!("M6 backend zellij (late answers), {what}: SKIPPED — {why}")
            }
        };
        eprintln!("{line}");
        log.record(line);
    }
    fixture.tear_down(&[session_id]).await;
    log.record("passed");
    Ok(())
}

/// `--split none` on the backends whose window placement is not tmux's:
/// zellij opens a tab named after the session whose pane runs the attach
/// (and carries the marker), GNU screen a window titled after the session
/// running it. On both, placing the session again focuses that placement,
/// and closing it ends the attach. (tmux: `test_attach_split_none_opens_and_
/// reuses_window`.) A backend that is not installed is reported as skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_attach_split_none_on_zellij_and_screen() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_attach_split_none_on_zellij_and_screen")?;
    let mut fixture = Fixture::new(&mut log).await?;
    let session_id = fixture.running_session("M6-NONE-ELSEWHERE", "m6-executor").await?;

    let mut report: Vec<(&str, BackendRun)> = Vec::new();
    report.push((
        "zellij",
        split_none_zellij(&fixture, &session_id, ZellijAnswers::AsInstalled, &mut log).await?,
    ));
    report.push((
        "screen",
        split_none_screen(&fixture, &session_id, &mut log).await?,
    ));
    for (backend, run) in &report {
        let line = match run {
            BackendRun::Tested => format!("M6 backend {backend}: --split none tested"),
            BackendRun::Skipped(why) => format!("M6 backend {backend}: SKIPPED — {why}"),
        };
        eprintln!("{line}");
        log.record(line);
    }

    fixture.tear_down(&[session_id]).await;
    log.record("passed");
    Ok(())
}

/// Regression: the hub ↔ executor QUIC connection of the fixture closed
/// after 30 s without an attach stream (quinn's default idle timeout, no
/// keep-alive), and every later attach was answered `503 executor_unreachable`
/// — on a loaded host the next placement routinely came more than 30 s later
/// ("expected one connected attach process, found []"). The connection must
/// outlive the idle timeout with nothing on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_executor_fixture_connection_outlives_the_quic_idle_timeout() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_executor_fixture_connection_outlives_the_quic_idle_timeout",
    )?;
    let root = socket_root("ah-m6-idle-")?;
    let executor = ExecutorFixture::connect(root.join("unused.sock")).await?;
    tokio::time::sleep(Duration::from_secs(35)).await;
    let closed = executor.connection.close_reason();
    log.record(format!("close reason after 35 s idle: {closed:?}"));
    executor.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    ensure!(
        closed.is_none(),
        "the idle executor connection closed: {closed:?}; {}",
        log.context()
    );
    log.record("passed");
    Ok(())
}

/// `ah agent start --split` without `--attach` is refused, saying why,
/// before anything is sent to the server: the server has no session after
/// it. (The rule itself: `test_attach_flag_rules_are_enforced`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_agent_start_split_without_attach_is_refused() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_agent_start_split_without_attach_is_refused")?;
    let mut fixture = Fixture::new(&mut log).await?;
    // One session the listing must show, so an empty listing cannot pass for
    // "nothing was created".
    let existing = fixture.running_session("M6-EXISTING", "m6-executor").await?;
    let refused = run_ah_in(
        &fixture.user,
        &[],
        &[
            "agent",
            "start",
            "--no-sandbox",
            "--server",
            SERVER_NAME,
            "--agent",
            "claude",
            "--non-interactive",
            "--prompt",
            "Self-Hosted-Fleet M6 probe",
            "--split",
            "none",
        ],
        &mut log,
    )?;
    let stderr = String::from_utf8_lossy(&refused.stderr);
    ensure!(
        !refused.status.success() && stderr.contains("--split places the attachment of --attach"),
        "agent start --split without --attach must be refused with the reason; {}",
        log.context()
    );

    // Nothing reached the server.
    let listing: serde_json::Value = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/sessions?perPage=0",
            fixture.hub().rest_url
        ))
        .header(
            "Authorization",
            format!("ApiKey {}", fixture.config.api_key),
        )
        .send()
        .await
        .context("list the hub's sessions")?
        .error_for_status()
        .context("list the hub's sessions")?
        .json()
        .await
        .context("decode the session listing")?;
    let items = listing["items"]
        .as_array()
        .with_context(|| format!("no items in {listing}; {}", log.context()))?;
    ensure!(
        items.len() == 1 && items[0]["id"] == existing.as_str(),
        "a refused agent start must not create a session (only {existing} may be listed): \
         {items:?}; {}",
        log.context()
    );

    fixture.tear_down(&[existing]).await;
    log.record("passed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_attach_running_is_idempotent() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_attach_running_is_idempotent")?;
    let mut fixture = Fixture::new(&mut log).await?;
    // Each executor connection of this fixture bridges to one PTY, and the
    // presence registry holds one connection per executor id, so a second
    // session routed to `m6-exec-b` below takes that executor's connection
    // over. This test counts placements, not what they show, so that is
    // immaterial here; the other tests give every session its own executor.
    let first = fixture.running_session("M6-RUNNING-ONE", "m6-exec-a").await?;
    let second = fixture.running_session("M6-RUNNING-TWO", "m6-exec-b").await?;
    // A session that is not running gets no placement.
    let finished_pty =
        RecordedSession::start(socket_root("ah-m6-pty-")?, "m6-finished", "M6-DONE").await?;
    let finished = fixture.hub().route(RouteSpec {
        session_id: None,
        recorder_id: "m6-finished".into(),
        socket: finished_pty.socket.clone(),
        executor_id: "m6-exec-c".into(),
        status: SessionStatus::Completed,
    })?;
    fixture.recorded.push(finished_pty);

    let tmux = TmuxServer::start(&fixture.root, &fixture.user, &mut log)?;
    let inside = tmux.client_env()?;

    // --- One placement per running session -------------------------------
    let opened = attach_running(&fixture.user, &inside, &mut log, &[])?;
    ensure!(
        opened.status.success() && stdout_of(&opened).contains("2 attachment(s) opened"),
        "--running must open one placement per running session; {}",
        log.context()
    );
    for session in [&first, &second] {
        let pane = the_marked_pane(&tmux, session, &log)?;
        ensure!(
            pane.window_name == format!("ah-attach-{session}"),
            "--split defaults to none: one window per session; {pane:?}; {}",
            log.context()
        );
    }
    ensure!(
        tmux.panes_marked(&finished)?.is_empty(),
        "a finished session gets no placement; {}",
        log.context()
    );
    let windows = tmux.window_count()?;

    // --- Idempotent: nothing new to open ---------------------------------
    let again = attach_running(&fixture.user, &inside, &mut log, &[])?;
    ensure!(
        again.status.success() && stdout_of(&again).contains("0 attachment(s) opened, 2"),
        "a second --running must open nothing; {}",
        log.context()
    );
    ensure!(
        tmux.window_count()? == windows,
        "no window added; {}",
        log.context()
    );

    // --- Only the session started since ----------------------------------
    let third = fixture.running_session("M6-RUNNING-THREE", "m6-exec-b").await?;
    let later = attach_running(&fixture.user, &inside, &mut log, &[])?;
    ensure!(
        later.status.success() && stdout_of(&later).contains("1 attachment(s) opened, 2"),
        "--running must open a placement only for the session started since; {}",
        log.context()
    );
    ensure!(
        tmux.window_count()? == windows + 1,
        "one window added; {}",
        log.context()
    );
    for session in [&first, &second, &third] {
        the_marked_pane(&tmux, session, &log)?;
    }

    // --- --executor: only that executor's sessions -----------------------
    for session in [&first, &second, &third] {
        let pane = the_marked_pane(&tmux, session, &log)?;
        tmux.run(&["kill-window", "-t", &pane.window])?;
    }
    let only_b = attach_running(
        &fixture.user,
        &inside,
        &mut log,
        &["--executor", "m6-exec-b"],
    )?;
    ensure!(
        only_b.status.success() && stdout_of(&only_b).contains("2 attachment(s) opened, 0"),
        "--executor m6-exec-b must open its two sessions only; {}",
        log.context()
    );
    ensure!(
        tmux.panes_marked(&first)?.is_empty(),
        "a session on another executor is not placed; {}",
        log.context()
    );
    the_marked_pane(&tmux, &second, &log)?;
    the_marked_pane(&tmux, &third, &log)?;

    // Before the fixture's temp root (which holds its socket) is removed.
    drop(tmux);
    fixture.tear_down(&[first, second, third, finished]).await;
    log.record("passed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_attach_survives_detach_and_server_restart() -> Result<()> {
    const MARKER: &str = "M6-SURVIVES";
    let mut log = TestLog::create(SUITE, "test_attach_survives_detach_and_server_restart")?;
    let mut fixture = Fixture::new(&mut log).await?;
    let recorder_id = "m6-restart".to_string();
    let recorded = RecordedSession::start(socket_root("ah-m6-pty-")?, &recorder_id, MARKER).await?;
    let socket = recorded.socket.clone();
    fixture.recorded.push(recorded);
    let session_id = fixture.hub().route(RouteSpec {
        session_id: None,
        recorder_id: recorder_id.clone(),
        socket: socket.clone(),
        executor_id: "m6-executor".into(),
        status: SessionStatus::Running,
    })?;
    let tmux = TmuxServer::start(&fixture.root, &fixture.user, &mut log)?;
    let inside = tmux.client_env()?;
    let place = |log: &mut TestLog| -> Result<TmuxPane> {
        let output = run_ah_in(
            &fixture.user,
            &inside,
            &[
                "session",
                "attach",
                "--split",
                "none",
                "--server",
                SERVER_NAME,
                &session_id,
            ],
            log,
        )?;
        ensure!(
            output.status.success() && stdout_of(&output).contains("Attached session"),
            "attach --split none must open a window; {}",
            log.context()
        );
        the_marked_pane(&tmux, &session_id, log)
    };

    // --- Closing the window leaves the session running --------------------
    let first = place(&mut log)?;
    ensure!(
        tmux.wait_for_text(&first.id, MARKER, 1).await?,
        "the first window must repaint the session; {}",
        log.context()
    );
    tmux.run(&["kill-window", "-t", &first.window])?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    ensure!(
        fixture.recorded.iter_mut().all(|r| r.is_running()),
        "closing the attached window must not stop the session; {}",
        log.context()
    );

    // --- A reopened attach repaints and is live ---------------------------
    let reopened = place(&mut log)?;
    ensure!(
        tmux.wait_for_text(&reopened.id, MARKER, 1).await?,
        "a reopened window must repaint the session; {}",
        log.context()
    );
    tmux.type_line(&reopened.id, "BEFORE-RESTART")?;
    ensure!(
        tmux.wait_for_text(&reopened.id, "BEFORE-RESTART", 2).await?,
        "the reopened attach must be live; {}",
        log.context()
    );

    // --- The server restarts: same port, same database --------------------
    fixture.hub.take().expect("hub").stop();
    log.record("hub stopped");
    tokio::time::sleep(Duration::from_secs(1)).await;
    ensure!(
        fixture.recorded.iter_mut().all(|r| r.is_running()),
        "a server restart must not stop the session; {}",
        log.context()
    );
    let hub = Hub::start(&fixture.config)?;
    log.record(format!("hub restarted at {}", hub.rest_url));
    // The executor reconnects and the session is routed to it again; its row
    // survived in the database.
    let rerouted = hub.route(RouteSpec {
        session_id: Some(session_id.clone()),
        recorder_id: recorder_id.clone(),
        socket: socket.clone(),
        executor_id: "m6-executor".into(),
        status: SessionStatus::Running,
    })?;
    ensure!(
        rerouted == session_id,
        "the same session; {}",
        log.context()
    );
    fixture.hub = Some(hub);

    // The still-open attach reconnects by itself (its backoff is capped) and
    // shows new output. Keystrokes typed while it was disconnected are
    // dropped by design, so type until one round-trips.
    let deadline = Instant::now() + PAINT_TIMEOUT;
    let mut live = false;
    let mut attempt = 0;
    while !live && Instant::now() < deadline {
        attempt += 1;
        let line = format!("AFTER-RESTART-{attempt}");
        tmux.type_line(&reopened.id, &line)?;
        tokio::time::sleep(Duration::from_secs(2)).await;
        live = tmux.capture(&reopened.id)?.matches(&line).count() >= 2;
    }
    ensure!(
        live,
        "the still-open attach must show new output after the server restart; pane shows {:?}; {}",
        tmux.capture(&reopened.id).unwrap_or_default(),
        log.context()
    );
    ensure!(
        the_marked_pane(&tmux, &session_id, &log)?.id == reopened.id,
        "the attach in the still-open window must be the same pane, not a new one; {}",
        log.context()
    );

    // --- And a window reopened after the restart repaints and is live -----
    tmux.run(&["kill-window", "-t", &reopened.window])?;
    let after = place(&mut log)?;
    ensure!(
        tmux.wait_for_text(&after.id, "AFTER-RESTART-", 1).await?,
        "a window opened after the restart must repaint what happened before it; {}",
        log.context()
    );
    tmux.type_line(&after.id, "IN-A-NEW-WINDOW")?;
    ensure!(
        tmux.wait_for_text(&after.id, "IN-A-NEW-WINDOW", 2).await?,
        "the attach opened after the restart must be live; {}",
        log.context()
    );

    // Before the fixture's temp root (which holds its socket) is removed.
    drop(tmux);
    fixture.tear_down(&[session_id]).await;
    log.record("passed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_agent_start_attach_places_the_new_session() -> Result<()> {
    use ah_core::task_manager_wire::TaskManagerMessage;
    const MARKER: &str = "M6-STARTED-AND-ATTACHED";
    let mut log = TestLog::create(SUITE, "test_agent_start_attach_places_the_new_session")?;
    let fixture = Fixture::new(&mut log).await?;
    let tmux = TmuxServer::start(&fixture.root, &fixture.user, &mut log)?;
    let inside = tmux.client_env()?;

    let started = run_ah_in(
        &fixture.user,
        &inside,
        &[
            "agent",
            "start",
            "--no-sandbox",
            "--server",
            SERVER_NAME,
            "--agent",
            "claude",
            "--non-interactive",
            "--prompt",
            "Self-Hosted-Fleet M6 probe",
            "--output-format",
            "json",
            "--attach",
            "--split",
            "none",
        ],
        &mut log,
    )?;
    let stdout = stdout_of(&started);
    ensure!(
        started.status.success() && stdout.contains("Attached session"),
        "agent start --attach --split none must start and place the session; {}",
        log.context()
    );
    // The CreateTaskResponse (pretty-printed JSON), then the attach's line.
    let json: String = stdout
        .lines()
        .take_while(|line| !line.starts_with("Attached session"))
        .collect::<Vec<_>>()
        .join("\n");
    let response: serde_json::Value = serde_json::from_str(&json)
        .with_context(|| format!("decode the CreateTaskResponse; {}", log.context()))?;
    let session_id = response["session_ids"]
        .as_array()
        .or_else(|| response["sessionIds"].as_array())
        .and_then(|ids| ids.first())
        .and_then(serde_json::Value::as_str)
        .with_context(|| format!("no session id in {response}; {}", log.context()))?
        .to_string();

    let pane = the_marked_pane(&tmux, &session_id, &log)?;
    assert_pane_runs_plain_attach(&pane, &session_id, &fixture.config.api_key, &log)?;
    // The window's attach is live: what the session's terminal prints shows
    // up in it, and what is typed into it reaches the session.
    let deadline = Instant::now() + PAINT_TIMEOUT;
    let mut painted = false;
    while !painted && Instant::now() < deadline {
        fixture
            .config
            .controller
            .push(
                &session_id,
                TaskManagerMessage::PtyData(format!("{MARKER}\r\n").into_bytes()),
            )
            .await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        painted = tmux.capture(&pane.id)?.contains(MARKER);
    }
    ensure!(
        painted,
        "the attached window must show the new session's terminal; {}",
        log.context()
    );
    tmux.type_line(&pane.id, "typed-after-start")?;
    let deadline = Instant::now() + PAINT_TIMEOUT;
    let mut delivered = false;
    while !delivered && Instant::now() < deadline {
        // Keystrokes may arrive one frame per read; join them before looking.
        let typed: Vec<u8> = fixture
            .config
            .controller
            .injected_frames(&session_id)
            .await
            .into_iter()
            .filter_map(|frame| match frame {
                ah_rest_server::test_harness::test_controller::InjectedFrame::Bytes(bytes) => {
                    Some(bytes)
                }
                _ => None,
            })
            .flatten()
            .collect();
        delivered = String::from_utf8_lossy(&typed).contains("typed-after-start");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    ensure!(
        delivered,
        "keystrokes typed into the window must reach the new session; {}",
        log.context()
    );

    // Before the fixture's temp root (which holds its socket) is removed.
    drop(tmux);
    fixture.tear_down(&[session_id]).await;
    log.record("passed");
    Ok(())
}
