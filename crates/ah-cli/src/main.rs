// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_cli::{AgentCommands, Cli, Commands, acp::AcpConfigDefaults, config};
use ah_logging::{CliLogLevel, get_standard_log_path_for_component};
use ah_tui::view::TuiDependencies;
use anyhow::Result;
use clap::{CommandFactory, FromArgMatches};

/// Install process-wide handling for infallible stdout writes to a closed pipe.
///
/// Rust ignores `SIGPIPE` during runtime initialization, so infallible output
/// macros panic when stdout returns `EPIPE`. Restoring the default signal
/// disposition for the whole process would also make recoverable closures of
/// Agent Harbor's internal IPC pipes fatal. Keep Rust's disposition during
/// normal operation, but convert the standard-library stdout panic into the
/// conventional silent Unix termination at the CLI boundary.
///
/// Build the expected panic text from this target's `EPIPE` description instead
/// of assuming libc uses an English error message. Exact matching also avoids
/// converting unrelated application panics that merely mention a broken pipe.
///
/// POSIX `write()` semantics:
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/write.html>
#[cfg(unix)]
fn install_broken_stdout_pipe_handler() {
    let broken_stdout_message = format!(
        "failed printing to stdout: {}",
        std::io::Error::from_raw_os_error(libc::EPIPE)
    );
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let payload = panic_info.payload();
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied());
        if message == Some(broken_stdout_message.as_str()) {
            terminate_for_broken_stdout();
        }
        // A release build aborts after this hook, and the default hook writes
        // only to stderr, which for a viewer may be a terminal that is gone:
        // the panic is recorded in the log file first
        // (`specs/Logging-Guidelines.md` § Panics).
        ah_logging::record_panic(panic_info);
        default_hook(panic_info);
    }));
}

/// Windows has no broken-pipe convention to keep; the hook only records the
/// panic in the log file (`specs/Logging-Guidelines.md` § Panics).
#[cfg(not(unix))]
fn install_broken_stdout_pipe_handler() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        ah_logging::record_panic(panic_info);
        default_hook(panic_info);
    }));
}

fn is_broken_pipe_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_error| io_error.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

/// Terminate as if the failed stdout write had received the POSIX signal.
#[cfg(unix)]
fn terminate_for_broken_stdout() -> ! {
    // SAFETY: termination has already been selected, so changing the process
    // disposition cannot affect subsequent application work. `pthread_sigmask`
    // and `raise` both target the current thread, guaranteeing delivery even if
    // the parent process started `ah` with SIGPIPE blocked. Each failure falls
    // back to the conventional shell status 141 without invoking Rust cleanup
    // or panic machinery.
    unsafe {
        if libc::signal(libc::SIGPIPE, libc::SIG_DFL) == libc::SIG_ERR {
            libc::_exit(128 + libc::SIGPIPE);
        }

        let mut signals = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        if libc::sigemptyset(signals.as_mut_ptr()) != 0 {
            libc::_exit(128 + libc::SIGPIPE);
        }
        let mut signals = signals.assume_init();
        if libc::sigaddset(&mut signals, libc::SIGPIPE) != 0
            || libc::pthread_sigmask(
                libc::SIG_UNBLOCK,
                &signals,
                std::ptr::null_mut::<libc::sigset_t>(),
            ) != 0
        {
            libc::_exit(128 + libc::SIGPIPE);
        }

        if libc::raise(libc::SIGPIPE) != 0 {
            libc::_exit(128 + libc::SIGPIPE);
        }
        libc::_exit(128 + libc::SIGPIPE);
    }
}

/// Windows has no POSIX SIGPIPE status; a closed output consumer is success.
#[cfg(not(unix))]
fn terminate_for_broken_stdout() -> ! {
    std::process::exit(0);
}

/// The supervisor's stderr is the agent's terminal, so an incomplete
/// retirement goes to its own log file. Supervision has ended and lifecycle
/// signals stay blocked, so starting the logging thread here is safe.
#[cfg(unix)]
fn report_command_supervisor_exit(exit: &ah_proc_contain::command_supervisor::Exit) {
    use ah_proc_contain::retirement::RetirementState;
    let RetirementState::TimedOut(survivors) = &exit.retirement else {
        return;
    };
    if let Ok(_guard) = ah_logging::init_to_file(
        "ah-command-supervisor",
        ah_logging::Level::WARN,
        ah_logging::LogFormat::Plaintext,
        &get_standard_log_path_for_component("ah-command-supervisor"),
        None,
    ) {
        tracing::warn!(
            ?survivors,
            code = exit.code,
            "Command supervisor retirement deadline expired with unconfirmed survivors"
        );
    }
}

/// The longest `ah` waits at exit for blocking-pool work still running once
/// its command returned (SESSEND-AREQ1). Every step that is told to stop does
/// so within one Git command (30 s); this leaves room for that.
const RUNTIME_SHUTDOWN_BOUND: std::time::Duration = std::time::Duration::from_secs(60);

/// Drive `ah` from a thread whose stack we size ourselves.
///
/// This replaces `#[tokio::main]`, which runs `block_on` on the process main
/// thread and therefore inherits whatever stack the platform handed that
/// thread — 8 MiB on macOS, Linux and Windows alike. `ah server start` lands
/// close enough to that limit for the target to decide the outcome: the
/// daemon's `run_unified_server` future awaits
/// `ah_rest_server::Server::with_state`, and the resulting chain of `poll`
/// frames measures ~7.8 MiB on x86_64 Windows in a `dev` build — about 3%
/// *under* the default, not over it. On the aarch64 macOS runners the same
/// chain did not fit, and the spawned review-recording daemon died with
///
///     thread 'main' has overflowed its stack
///     fatal runtime error: stack overflow, aborting
///
/// after logging "Runner started" and before it could signal readiness, which
/// surfaced as `remote_review_projects_only_selected_provenance_into_private_child_store`
/// (a test of the since-retired Rust `ah review` loop) failing with "daemon exited during initialisation before signalling
/// readiness after 5 attempt(s)".
///
/// See `ah_core::async_entrypoint` for the bisection this is based on, its
/// methodology, and what is and is not claimed per architecture. The runtime
/// configuration below is exactly what `#[tokio::main]` builds, so nothing
/// about scheduling changes; only the stack under it does.
///
/// # The plugin-host reaper hook comes first
///
/// The first statement is `ah_plugin_host::reaper::main_if_requested()`. On
/// Linux and macOS every plugin process tree a `PluginHost` supervises — in the
/// unified daemon and in each foreground Active Proxy, both this binary — is
/// watched by a small per-generation *reaper* process, and by default
/// (`ReaperExecutable::CurrentExe`) the reaper is this very executable, started
/// with the reserved `argv[1]` `ah_plugin_host::reaper::REAPER_ARGUMENT`. The
/// hook's contract (see `ah_plugin_host::reaper`) is that it runs before the
/// program starts threads, parses arguments, reads configuration or builds an
/// async runtime: in reaper mode it never returns (it serves its generation
/// with raw system calls over an inherited descriptor layout and exits), and
/// in every other run it only records that the hook is installed and returns
/// at once, so ordinary startup is unchanged. It therefore precedes the
/// entrypoint thread, the Tokio runtime, logging and the panic hook. Without
/// it, an `ah`-embedded `PluginHost` would halt every child on Linux / macOS
/// with the persistent `containment-unavailable` condition
/// (`ReaperHookMissing`). On Windows (no reaper: a kill-on-close Job contains
/// the tree) it records the hook and returns.
fn main() -> Result<()> {
    // A runner started as a transient user service takes its environment from
    // the file its launcher wrote (`ah_proc_contain::runner_env`,
    // specs/Live-Upgrades.md § Who starts the runner, rule 2): this re-exec
    // reads and deletes the file, then executes the runner in place under that
    // environment, so it precedes everything else, and it returns only when
    // the file or the exec failed.
    #[cfg(unix)]
    if let Some(status) = ah_proc_contain::runner_env::run_if_requested() {
        std::process::exit(status);
    }
    // A runner's agent joins its session cgroup before it executes anything
    // (`ah_proc_contain::session_join`, Agent Session Supervision §5): this
    // re-exec of this executable writes `0` to the cgroup and then executes
    // the agent in place, so it precedes everything else, and it returns
    // only when the join or the exec failed.
    #[cfg(unix)]
    if let Some(status) = ah_proc_contain::session_join::run_if_requested() {
        std::process::exit(status);
    }
    ah_plugin_host::reaper::main_if_requested();
    // The group watchdog of an ACP access point's adapter (`specs/ACP.md`
    // § "Adapter Process Lifetime"): like the reaper above, a private re-exec
    // of this executable that serves with raw system calls and never returns,
    // so it too precedes threads, arguments, configuration and the runtime.
    #[cfg(unix)]
    ah_agents::agent_process_group::watchdog::main_if_requested();
    // SDS3: a child the daemon started may have been handed the daemon key on
    // an inherited descriptor. It is read once here, before any thread or
    // database open, and the descriptor is closed, so nothing this process
    // starts inherits it. A handoff that cannot be read leaves this process
    // to load the key itself when it opens the encrypted file (below).
    if let Err(error) = ah_local_db::daemon_db_key::install_inherited_daemon_database_key() {
        // Before logging is set up; stderr is where `ah` reports a startup
        // failure.
        let _ =
            std::io::Write::write_all(&mut std::io::stderr(), format!("ah: {error}\n").as_bytes());
    }
    // SDS3 decision 3c': outside an agent's sandbox, an open of the encrypted
    // `daemon.sqlite` loads the daemon key itself, with the daemon's loader
    // and the host's `[history] key-storage`
    // (`ah_local_db::daemon_db_key::key_for_open`).
    ah_local_db::daemon_db_key::install_daemon_database_key_loader(
        ah_cli::chat_history_cmd::daemon_database_key_loader_for_opener,
    );
    // The notification store opens `daemon.sqlite` with its own pool, outside
    // `ah_local_db`: key it the same way.
    ah_notification_routing::store::install_sqlite_connect_hook(
        ah_local_db::daemon_db_key::key_sqlite_connect_options_or_log,
    );
    // Its pools follow `AH_DB_ACQUIRE_TIMEOUT_SECS` like `ah_local_db`'s, so a
    // daemon slowed by a recorder does not fail its startup on the store's
    // 10 s wait for a connection (specs/Auto-Daemonization.md).
    ah_notification_routing::store::install_sqlite_acquire_timeout_hook(
        ah_local_db::connection::db_acquire_timeout_or,
    );
    // This process ends when a daemon it runs returns: its shutdown watchdog
    // covers the runtime teardown too.
    ah_cli::daemon::this_process_exits_after_the_daemon();
    #[cfg(unix)]
    let report_store = std::env::args_os()
        .nth(1)
        .filter(|arg| arg == ah_proc_contain::command_supervisor::ARGUMENT)
        .and_then(|_| ah_cli::session_report::launch_reports_dir());
    #[cfg(unix)]
    if let Some(exit) = ah_proc_contain::command_supervisor::run_if_requested_observed(|event| {
        let Ok(id) = std::env::var("AH_SESSION_ID") else {
            return;
        };
        let Some(dir) = &report_store else {
            return;
        };
        match event {
            ah_proc_contain::command_supervisor::CommandEvent::BeforeTeardown => {
                ah_cli::session_settle::observe_before_teardown(dir, &id);
            }
            ah_proc_contain::command_supervisor::CommandEvent::NotStarted => {
                ah_cli::session_settle::observe_agent_not_started(dir, &id);
            }
            ah_proc_contain::command_supervisor::CommandEvent::Started => {}
        }
    })? {
        report_command_supervisor_exit(&exit);
        std::process::exit(exit.code);
    }
    // Before anything is started and while this is the only thread: nothing this
    // process starts may inherit what the server handed it.
    ah_proc_contain::launch_secrets::take_at_process_start();
    // The gate link a recorder handed this launcher
    // (`specs/Sandboxing/Sudo-Broker.md` § Approval transport): connected and
    // its address removed before anything is started, so nothing this
    // process starts, the agent included, can take it. Still the only thread.
    #[cfg(unix)]
    ah_recorder::gate_link::take_at_process_start();
    // The front-end this launch was started from (FES-AREQ10), taken out of
    // the environment unless it is `manager`, so a session an agent starts
    // does not inherit `ah-lite`. Still the only thread.
    ah_cli::origin_front_end::take_at_process_start();
    // Name the `oq` this package ships beside `ah` in `AH_OQ_BIN` for every
    // process `ah` starts (the TypeScript plan readers run it), unless the
    // operator set the variable. Still the only thread, as `set_var` requires.
    ah_cli::bundled_oq::export_bundled_oq_at_process_start();
    // The built-in plain Git project materializer: `ah` re-executes itself to
    // serve one protocol request, so the adapter exists wherever `ah` is
    // installed. Dispatched before the runtime, Clap, configuration and
    // logging, which a sandboxed `plan` must not touch.
    let arguments = std::env::args_os().collect::<Vec<_>>();
    if let Some(code) = ah_cli::workspace_materialize::maybe_serve_builtin_materializer(&arguments)
    {
        std::process::exit(code);
    }
    // The status line and the recorder-only hooks an agent runs at every
    // update and turn edge (`ah agent status-line`, `ah agent fs snapshot
    // --activity/--subagent`, `ah agent turn-boundary`): dispatched here, on
    // a current-thread runtime, before the command-line grammar, the
    // configuration, logging and the lease sweep, none of which they use
    // (`ah_cli::hook_fast_path`; `specs/Auto-Daemonization.md` R5). After the
    // process-start duties above: the inherited key and launch secrets are
    // already out of this process's reach and its children's.
    if let Some(code) = ah_cli::hook_fast_path::run_if_requested(&arguments) {
        std::process::exit(code);
    }
    // A daemon takes its secrets out of its own environment before anything can
    // start a thread, so that no process it starts inherits one, whatever crate
    // builds the command (`ah_proc_contain::server_secrets::take_at_server_start`;
    // every later read goes through `server_secrets::var`). The command line is
    // parsed first, here, so that its clap `env` attributes still see the
    // variables; `run` uses this parse.
    if ah_cli::preparse_command_line(&arguments) {
        ah_proc_contain::server_secrets::take_at_server_start();
    }
    // The heap bound of every long-lived `ah` process, the daemon and the
    // agent wrappers (`ah_rest_server::allocator`;
    // `specs/Process-Memory-Bounds.md` PMB-AREQ5): the commands whose
    // runtime is sized for a session or the host. Here, before the runtime,
    // because it bounds only the arenas created after it: set once the
    // runtime's workers had started, it left each of them the arena it had
    // taken, and the daemon's peak while indexing was that of no bound
    // (FSA13, `specs/Fleet-Session-Archive.md` §4 "Memory while indexing").
    // `mallopt` changes this process only: the agent a wrapper executes
    // starts with its own allocator's defaults, and no `MALLOC_ARENA_MAX`
    // is exported for it.
    if ah_cli::preparsed_runtime_size() != ah_cli::RuntimeSize::Small {
        ah_rest_server::allocator::bound_malloc_arenas();
    }
    let result = ah_core::async_entrypoint::run_on_entrypoint_stack("ah-main", || {
        // Named workers (`ah-worker-N`) and blocking threads (`ah-blocking-N`),
        // and a bounded blocking pool (HHP-M1, audit X4).
        // Sized by the command (RA-M8, `ah_cli::RuntimeSize`): one worker per
        // CPU only for the daemon; `TOKIO_WORKER_THREADS` overrides.
        let runtime = ah_hub_metrics::runtime::multi_thread_builder(
            ah_cli::preparsed_runtime_size().workers(),
        )
        .build()
        .map_err(|error| anyhow::anyhow!("build the ah tokio runtime: {error}"))?;
        let result = runtime.block_on(async_main());
        // Join normal runtime shutdown before exposing a private workload's full
        // Windows exit status. Stable ExitCode accepts only u8; truncating a crash
        // code would misreport the workload. No leaked runtime.
        //
        // The shutdown is bounded (`specs/CLI/session.md` SESSEND-AREQ1): it
        // waits for every task still on the blocking pool, and one stuck in a
        // child process without a deadline (a badge attribution Git read)
        // would otherwise hold the process's exit forever. Work that stops
        // when told stops well within the bound.
        let started = std::time::Instant::now();
        runtime.shutdown_timeout(RUNTIME_SHUTDOWN_BOUND);
        if started.elapsed() >= RUNTIME_SHUTDOWN_BOUND {
            tracing::warn!(
                bound_ms = RUNTIME_SHUTDOWN_BOUND.as_millis() as u64,
                "blocking work was still running when the runtime's shutdown bound ran out; \
                 exiting without it"
            );
        }
        result
    })
    .map_err(|error| anyhow::anyhow!("spawn the ah entrypoint thread: {error}"))?;
    #[cfg(windows)]
    let result = finish_dispatch(result, |outcome| {
        ah_cli::private_workload::retry_pending_retirement(
            outcome,
            std::time::Duration::from_secs(10),
        )
    });
    #[cfg(not(windows))]
    let result = result.map(|DispatchOutcome::Ordinary| None::<i32>);
    // A daemon start beside a running daemon reports the usual error and
    // exits with its own status (CLI/server.md § `ah server start`), which the
    // per-user login unit counts as success.
    if let Err(error) = &result {
        // A runner whose hand-over to a new runner did not complete ends with
        // `EX_TEMPFAIL` (`specs/Live-Upgrades.md` § Stop and resume, step 6).
        if let Some(exit) = error.downcast_ref::<ah_tui::runner_handover::RunnerExit>() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error}");
            std::process::exit(exit.code);
        }
        // A recorder whose agent ended because it was asked to stop it over
        // its task-manager connection (`ah session stop`) reports the run
        // interrupted and exits with the stop signal's conventional code,
        // `128 + N` (`specs/CLI/server.md` § Signals and exit status,
        // REC-AREQ1). The launch's settlement, which ran before this, read it
        // as no failure of its own.
        if let Some(exit) = error.downcast_ref::<ah_tui::record::RequestedStopExit>() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error}");
            std::process::exit(exit.code);
        }
        // `ah sandbox` whose command failed exits with the command's status
        // (`specs/CLI/sandbox.md` § Exit Codes). The launch has cleaned up
        // (private temporary directory, drain endpoints, workspace) before
        // returning, and the runtime is gone, so exiting here skips nothing.
        if let Some(failed) = error.downcast_ref::<ah_cli::sandbox::SandboxCommandFailed>() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error:?}");
            std::process::exit(failed.exit_code());
        }
        // `ah server restore-barrier`: a refusal exits 3 and a closed
        // barrier's `status` exits 4 (`specs/CLI/server.md`
        // § "ah server restore-barrier"), so the restore hook and scripts can
        // tell them from a failure.
        if let Some(exit) =
            error.downcast_ref::<ah_cli::server::restore_barrier::RestoreBarrierExit>()
        {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error}");
            std::process::exit(exit.code);
        }
        // A repository recipe that names anything outside its checkout is
        // refused with exit 3, `approval_required` (specs/Project-VM-Recipes.md
        // § "Secret + host-file hygiene").
        if error
            .downcast_ref::<ah_vm_recipe::outside::OutsideReferencesRefused>()
            .is_some()
        {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error}");
            std::process::exit(ah_vm_recipe::outside::OutsideReferencesRefused::EXIT_STATUS);
        }
        // A Manager tool run outside a Manager session (specs/CLI/manager.md:
        // "refused (exit 2, naming the reason)").
        if error.downcast_ref::<ah_cli::agent_manager_cmd::ManagerOnlyRefused>().is_some() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error}");
            std::process::exit(ah_cli::agent_manager_cmd::ManagerOnlyRefused::EXIT_STATUS);
        }
        // `ah cloud` prints its error in the command's output form (JSON on
        // stdout under `--json`) and exits with the code of the spec's table
        // (specs/3rd-Party-Agents/Claude-Code-Web.md § Commands).
        if let Some(failed) = error.downcast_ref::<ah_cli::cloud::commands::CloudCommandFailed>() {
            use std::io::Write as _;
            if failed.json {
                // A command that already printed its answer (`land`'s report)
                // prints no second JSON document.
                if !failed.answered {
                    let _ = writeln!(std::io::stdout(), "{}", failed.to_json());
                }
                let _ = std::io::stdout().flush();
            } else {
                let _ = writeln!(std::io::stderr(), "Error: {failed}");
            }
            std::process::exit(failed.exit_status());
        }
        // A refused sandbox selection or resolution exits 2, naming the key,
        // the flag or layer, and the profile (`specs/CLI/sandbox.md` § Sandbox
        // Profile Selection).
        if let Some(refused) =
            error.downcast_ref::<ah_cli::sandbox_selection::SandboxSelectionRefused>()
        {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {refused}");
            std::process::exit(ah_cli::sandbox_selection::SandboxSelectionRefused::EXIT_STATUS);
        }
        // `ah search --sessions` and `ah session show --around` end with the
        // statuses of specs/CLI/search.md § "Exit status": 3 for no hits, 2
        // for a refused query, 1 for a failed request they already reported
        // as JSON. They printed their output; only a message is left.
        if let Some(exit) = error.downcast_ref::<ah_cli::session_search_cmd::SessionSearchExit>() {
            use std::io::Write as _;
            if let Some(message) = &exit.message {
                let _ = writeln!(std::io::stderr(), "Error: {message}");
            }
            let _ = std::io::stdout().flush();
            std::process::exit(exit.status);
        }
        // A desktop session that does not exist ends the command with
        // `EX_UNAVAILABLE`, its message alone on stderr, as it did when the
        // resolution exited the process itself (SEC-520).
        if let Some(missing) =
            error.downcast_ref::<ah_cli::use_cmd::desktop::session::DesktopSessionUnavailable>()
        {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "{missing}");
            std::process::exit(
                ah_cli::use_cmd::desktop::session::DesktopSessionUnavailable::EXIT_STATUS,
            );
        }
        if error.downcast_ref::<ah_cli::daemon::runtime::DaemonAlreadyRunning>().is_some() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error:?}");
            std::process::exit(ah_cli::daemon::runtime::DAEMON_ALREADY_RUNNING_EXIT_STATUS);
        }
    }
    match result? {
        Some(status) => std::process::exit(status),
        None => Ok(()),
    }
}

enum DispatchOutcome {
    Ordinary,
    #[cfg(windows)]
    PrivateWorkload(Result<i32>),
}

/// Only an explicitly dispatched private workload owns this retry policy.
/// Ordinary errors pass through unchanged without invoking private cleanup.
#[cfg(windows)]
fn finish_dispatch(
    result: Result<DispatchOutcome>,
    retry_private: impl FnOnce(Result<i32>) -> Result<i32>,
) -> Result<Option<i32>> {
    match result? {
        DispatchOutcome::Ordinary => Ok(None),
        DispatchOutcome::PrivateWorkload(outcome) => retry_private(outcome).map(Some),
    }
}

async fn async_main() -> Result<DispatchOutcome> {
    // The exact private-workload modes are dispatched before Clap,
    // configuration, logging or any other application work. Keep failed
    // cleanup's exact owner inside the outcome until normal runtime shutdown
    // has joined; `main` then applies the executable-only retry.
    #[cfg(windows)]
    let arguments = std::env::args_os().collect::<Vec<_>>();
    #[cfg(windows)]
    if let Some(operation) = ah_cli::private_workload::maybe_run(&arguments) {
        return Ok(DispatchOutcome::PrivateWorkload(operation.await));
    }
    install_broken_stdout_pipe_handler();
    match run().await {
        Err(error) if is_broken_pipe_error(&error) => terminate_for_broken_stdout(),
        result => result.map(|()| DispatchOutcome::Ordinary),
    }
}

async fn run() -> Result<()> {
    // Install the default rustls CryptoProvider before any code path
    // tries to build a rustls ClientConfig / ServerConfig (M14 + LR4
    // both do, indirectly via the QUIC enrollment client). rustls 0.23+
    // refuses to pick a provider implicitly; install once at startup
    // and ignore the error if some other component already did so (the
    // call is idempotent — install_default returns Err if a provider
    // is already in place).
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    // `--self-digest` prints the SHA-256 of the running `ah` binary and
    // exits without requiring a subcommand. We special-case this BEFORE
    // clap's strict subcommand check so the user can run `ah --self-digest`
    // standalone (used by the SC4 recipe driver's cache-key composition).
    if std::env::args().any(|a| a == "--self-digest") {
        let digest = ah_cli::vm::recipe::self_digest().unwrap_or_else(|_| "unknown".to_string());
        // Direct stdout write — Logging-Guidelines.md exempts CLI commands
        // whose entire purpose is to print to stdout.
        #[allow(clippy::disallowed_methods)]
        {
            println!("{digest}");
        }
        return Ok(());
    }

    let command = Cli::command();
    // `main` parsed it already when it could (`preparse_command_line`).
    let matches = ah_cli::take_preparsed_matches().unwrap_or_else(|| command.clone().get_matches());
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());

    // The built-in Extensions resolve through the ah-lib chain the global
    // `--ah-lib` / `--ah-lib-overlay` flags name, in every configuration
    // resolution this process makes (Enabled-Practices EP1).
    ah_cli::extensions_resolve::set_command_line_ah_lib(
        cli.ah_lib.as_ref().map(std::path::PathBuf::from),
        cli.ah_lib_overlay.as_ref().map(std::path::PathBuf::from),
    );

    // Remote Mode: the canonical `--api-base-url` flag is global on `ah`, but
    // the per-subcommand `RestTargetArgs` that every REST client builds from
    // does not see the top-level parser's fields. Re-export the resolved value
    // (flag OR `AH_API_BASE_URL` env; clap already merged the two into
    // `cli.api_base_url`) so `rest_cli::resolve_target_endpoint` picks it up
    // from the ambient environment uniformly, regardless of flag position.
    // See `specs/Remote-Mode.md` §4.
    if let Some(api_base_url) = cli.api_base_url.as_deref().filter(|s| !s.is_empty()) {
        // SAFETY: single-threaded startup, before any subsystem spawns threads
        // that read the environment.
        unsafe {
            std::env::set_var("AH_API_BASE_URL", api_base_url);
        }
    }

    // The per-user daemon's in-place hand-over (`ah_server::exec_handover`,
    // `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)"): before
    // anything else, an image started by an in-place exec takes the sockets
    // passed to it, and a restart after a new build died before it was ready
    // runs the previous build instead (this call then does not return).
    #[cfg(unix)]
    if let Some(Commands::Server(args)) = &cli.command {
        if let Some(pid_file) = args.in_place_daemon_pid_file() {
            ah_server::exec_handover::startup(&pid_file);
        }
    }

    // Shell completions are self-contained: generate output and exit immediately
    // without loading configuration, setting up logging, or any other subsystem.
    if let Some(Commands::ShellCompletion(ref args)) = cli.command {
        ah_cli::completions::run_shell_completion(args)?;
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    if std::env::var_os("AH_AGENT_START_WITH_DESKTOP_PROBE").is_some() {
        if let Some(Commands::Agent { subcommand }) = &cli.command {
            if let AgentCommands::Start(args) = subcommand.as_ref() {
                if args.with_desktop.is_some() {
                    let session_name = args.with_desktop.as_deref().filter(|s| *s != "auto");
                    let lifecycle =
                        ah_cli::use_cmd::desktop::lifecycle::DesktopSessionLifecycle::new_agent_owned(
                            session_name,
                        )?;
                    {
                        use std::io::Write as _;
                        let mut stdout = std::io::stdout();
                        // Line 1: the session id. Line 2: the environment
                        // the agent would receive, for the tests of the
                        // agent-owned session. One write, so a reader that
                        // takes only the first line and closes the pipe
                        // cannot make the second one fail.
                        let set: std::collections::BTreeMap<String, String> =
                            lifecycle.env_pairs().into_iter().collect();
                        let env = serde_json::json!({"set": set, "unset": lifecycle.env_unset()});
                        stdout
                            .write_all(format!("{}\n{env}\n", lifecycle.session_id()).as_bytes())?;
                        stdout.flush()?;
                    }
                    let hold_ms = std::env::var("AH_AGENT_START_WITH_DESKTOP_PROBE_HOLD_MS")
                        .ok()
                        .and_then(|raw| raw.parse::<u64>().ok())
                        .unwrap_or(1000);
                    tokio::time::sleep(std::time::Duration::from_millis(hold_ms)).await;
                    return Ok(());
                }
            }
        }
    }

    // Load configuration from all sources (system, user, repo, repo-user, env, CLI)
    // Convert CLI arguments to JSON overrides following TOML naming conventions
    let cli_overrides = cli.to_json_overrides();
    let mut config_result = match config::load_config(
        cli.repo.as_deref(),
        cli.config.as_deref(),
        Some(&cli_overrides),
    ) {
        Ok(config_result) => config_result,
        // The startup service's gate reads `daemon.autostart` out of this very
        // configuration. When it cannot be loaded the setting is unknown, and
        // the safe reading is "off": exit 0 with the reason, rather than fail
        // and have the supervisor restart the service forever on a file only
        // the user can fix (CLI/server.md § `ah server start`).
        Err(error) if matches!(&cli.command, Some(Commands::Server(args)) if args.is_startup_service()) =>
        {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "{}",
                ah_cli::server::startup_service_unreadable_config_message(&error)
            );
            return Ok(());
        }
        Err(error) => return Err(error),
    };

    ah_cli::shield_refusal::note_the_config_flag(&config_result);

    // The configured `fs-snapshots` value (files, `AH_FS_SNAPSHOTS`, the global
    // flag) is one of the two opt-ins to continuous snapshots; launches and
    // `ah agent fs snapshot` read it from here. Not the merged value: the flags
    // layer carries every launcher's propagated `--fs-snapshots auto` default,
    // which would mask the configuration
    // (`continuous_snapshots::opt_in_selector_from_layers`).
    ah_cli::continuous_snapshots::set_configured_fs_snapshots(
        ah_cli::continuous_snapshots::opt_in_selector_from_layers(
            config_result
                .provenance
                .changes
                .get("fs-snapshots")
                .map(Vec::as_slice)
                .unwrap_or_default(),
        ),
    );

    // The files this process read its settings from, `--config` included: a
    // server reads them again before an operation of a sandboxed task starts
    // (`ah_rest_server::operation_execution::hub_key_file_setting`).
    ah_rest_server::operation_execution::hub_key_file_setting::note_server_config_paths(
        &config_result.paths,
    );

    // Resolve the effective static-syscall-interception method (CLI > env >
    // repo-user > repo > user > system > default `supervisor`) and export it to
    // this process's environment as the canonical
    // `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`. Both read sites consume it from
    // the ambient environment: the in-process PTY launcher
    // (`ah-agents::pty_running_agent`) reads `ah`'s own env, and the LLM proxy
    // (`llm-api-proxy`) is a subprocess that inherits it. The CLI/env values
    // already participated in `load_config`'s precedence merge (both surfaces
    // land on the top-level `static-syscall-interception-method` key), so
    // re-exporting the resolved value is idempotent and gives the read sites one
    // canonical name to read.
    {
        let resolved = config_result
            .config
            .static_syscall_interception_method()
            .unwrap_or(ah_domain_types::DEFAULT_STATIC_SYSCALL_INTERCEPTION_METHOD);
        // Safety: single-threaded startup, before any agent/proxy launch.
        unsafe {
            std::env::set_var(
                "AH_STATIC_SYSCALL_INTERCEPTION_METHOD",
                resolved.to_string(),
            );
        }
    }

    // LRC-AREQ8 (`specs/LLM-Request-Capture.md`): the local capture keys of
    // `[llm-proxy]`, exported so every process this one starts (the capture
    // wrapper's launcher, the recorder, the daemon) finds a session's capture
    // directory in the same place and applies the same cap, retention and
    // body policy. A variable already set for this launch wins.
    // Safety: single-threaded startup, before any agent/proxy launch.
    unsafe { ah_cli::llm_proxy_client::export_local_capture_settings(&config_result) };

    // Determine if this is a command that should log to file
    let should_log_to_file = match &cli.command {
        None => true,
        Some(Commands::Tui(_)) => true,
        Some(Commands::Health(_)) => true,
        Some(Commands::Onboard(_)) => true,
        // ask/research use Electron+Playwright under the hood and produce
        // noisy debug output that should go to a log file, not the terminal.
        Some(Commands::Ask(_)) => true,
        Some(Commands::Threads(_)) => true,
        Some(Commands::Research(_)) => true,
        Some(Commands::Spec(_)) => true,
        Some(Commands::Plan(_)) => true,
        Some(Commands::Exec(_)) => true,
        Some(Commands::Design(_)) => true,
        // `ah branch` exec/enter (and `create --exec`) hand the terminal to a
        // command of the user's choosing. `ah`'s own tracing must not interleave
        // with that command's stderr, so it goes to a file instead — the same
        // reason the agent launchers do.
        Some(Commands::Branch(args)) => args.runs_a_command(),
        // browser-profiles reads cookie databases which produces debug output
        Some(Commands::BrowserProfiles(_)) => true,
        // browser automation lifecycle/doctor checks may launch Electron.
        Some(Commands::Browser(_)) => true,
        // Server runs are long-lived services; harnesses and service managers
        // pass AH_LOG_FILE so startup and health evidence lands in a file.
        // `restore-barrier` is the exception: a one-shot hook command.
        Some(Commands::Server(args)) => !args.logs_to_stderr(),
        Some(Commands::Daemon(_)) => true,
        Some(Commands::Agent { subcommand }) => matches!(
            subcommand.as_ref(),
            AgentCommands::Record(_)
                | AgentCommands::Start(_)
                | AgentCommands::StaticSupervise(_)
                | AgentCommands::StaticHybrid(_)
                | AgentCommands::Replay(_)
                | AgentCommands::BranchPoints(_)
                | AgentCommands::Workspace(_)
                | AgentCommands::AskExpert(_)
                // The notification hook runs inside a coding agent, which shows
                // or parses its stdout and stderr; diagnostics must not land
                // on either (specs/Agent-Notification-Channel.md, M4).
                | AgentCommands::NotificationHook(_)
                // So does the turn-boundary hook (M6).
                | AgentCommands::TurnBoundary(_)
                // And the status line, whose stdout Claude Code draws.
                | AgentCommands::StatusLine(_)
                // The Manager's tools run inside its agent, which reads their stdout.
                | AgentCommands::Areq { .. }
                | AgentCommands::Conversation { .. }
        ),
        // ACP client (bridges to external agent) logs to file
        Some(Commands::Acp(ref args))
            if matches!(
                args.command,
                ah_cli::acp::AcpSubcommands::Client(_) | ah_cli::acp::AcpSubcommands::Agent(_)
            ) =>
        {
            true
        }
        // Direct agent launchers log to file (same as Agent Start)
        Some(Commands::Claude(_))
        | Some(Commands::Codex(_))
        | Some(Commands::Copilot(_))
        | Some(Commands::GeminiAgent(_))
        | Some(Commands::GooseAgent(_))
        | Some(Commands::GrokAgent(_))
        | Some(Commands::MuseAgent(_))
        | Some(Commands::ZcodeAgent(_))
        | Some(Commands::MinimaxCodeAgent(_))
        | Some(Commands::AmpAgent(_))
        | Some(Commands::Cursor(_))
        | Some(Commands::CursorAgent(_))
        | Some(Commands::CursorGui(_))
        | Some(Commands::AntigravityGui(_))
        | Some(Commands::OpencodeAgent(_))
        | Some(Commands::QwenAgent(_))
        | Some(Commands::AgyAgent(_))
        | Some(Commands::Code(_))
        | Some(Commands::Implement(_)) => true,
        _ => false,
    };

    // Determine if we should force log-to-file (ACP access point needs clean stdout)
    let mut is_access_point = matches!(
        cli.command,
        Some(Commands::Acp(ref args))
            if matches!(&args.command, ah_cli::acp::AcpSubcommands::Server(ref s)
                if s.daemon_child
                    || matches!(s.daemonize, ah_cli::acp::DaemonizeMode::Auto | ah_cli::acp::DaemonizeMode::Never))
    );
    is_access_point = is_access_point
        || matches!(cli.command, Some(Commands::Server(ref args)) if !args.logs_to_stderr())
        || matches!(
            cli.command,
            Some(Commands::Agent { ref subcommand }) if matches!(subcommand.as_ref(), AgentCommands::AccessPoint(_))
        );

    // Set up centralized logging using the merged configuration, with ACP override for log file.
    let default_level = if cfg!(debug_assertions) {
        CliLogLevel::Debug
    } else {
        CliLogLevel::Info
    };
    // Interactive answer commands (`ah ask`) are quiet by default so the answer is
    // the only thing on stdout/stderr — even in debug builds, where the global default
    // is Debug. `-v/--verbose` opts back into the full log stream; an explicit
    // `--log-level` still wins (see `init_with_default_level`).
    let default_level = match cli.command {
        Some(Commands::Ask(ref args)) if !args.verbose => CliLogLevel::Warn,
        Some(Commands::Research(ref args)) if !args.verbose() => CliLogLevel::Warn,
        // `ah threads` prints thread lists / conversation content to stdout; keep
        // the browser-automation logs quiet so that output stays clean.
        Some(Commands::Threads(_)) => CliLogLevel::Warn,
        _ => default_level,
    };
    let mut logging_args = config_result.config.logging().to_cli_logging_args();
    if is_access_point && logging_args.log_file.is_none() && logging_args.log_dir.is_none() {
        let log_path = get_standard_log_path_for_component("acp-access-point");
        logging_args.log_file = Some(log_path.to_string_lossy().into_owned());
    }
    // A daemon of a test never uses the user's own daemon's state or log
    // (`ah_server::primary_state_guard`). Checked before the log is opened,
    // and before anything opens the daemon's database.
    if let Some(pid_file) = ah_cli::daemon_run_pid_file(&cli.command) {
        let log_file = logging_args.resolve_log_path("agent-harbor");
        ah_server::primary_state_guard::check_daemon_under_test(Some(&log_file), pid_file)
            .map_err(anyhow::Error::msg)?;
    }
    // A server's request, job and stall timing lines go to stderr as well as
    // its log file, so a service manager's journal carries them (HHP-M1).
    ah_logging::hub_perf::copy_perf_lines_to_stderr(is_access_point);
    let _logging_guard =
        logging_args.init_with_default_level("agent-harbor", should_log_to_file, default_level)?;

    // OpenTelemetry export (M4): hand this process's `[telemetry.otel]` table
    // to every process it launches (`AH_TELEMETRY_OTEL`), unless a launcher
    // already handed it one (then re-apply this host's enforced pins to it).
    // A process that runs the daemon serves every repository on the host: it
    // drops what it inherited and exports the host's own table. After the
    // logger, so a refused table is reported; before any agent, proxy or
    // recorder is launched.
    if ah_cli::runs_the_daemon(&cli.command) {
        ah_cli::telemetry::export_daemon_launch_env();
    } else {
        ah_cli::telemetry::export_launch_env(
            &config_result.resolved_json,
            &config_result.provenance,
        );
    }

    // Reap what a crashed Agent Harbor left running, before this command does
    // anything of its own (`specs/Agent-Anti-Halting.md` § "Cleanup Safety
    // Guarantees" item 3) — when it is due: the daemon sweeps on its own
    // period and stamps the lease directory, and without a daemon the host's
    // processes sweep at most once per interval between them, so the ordinary
    // cost is one `stat` (`specs/Auto-Daemonization.md` R5). Bounded: a sweep
    // that cannot finish in its budget leaves the rest, and the directory
    // due, for the next one rather than delaying the command the user typed.
    #[cfg(unix)]
    ah_cli::live_anti_halting::reap_orphaned_processes_if_due();

    // Helper function to get TUI dependencies for record/replay commands
    async fn get_record_tui_dependencies(
        cli: &Cli,
        config: &ah_cli::config::Config,
        headless: bool,
    ) -> Result<TuiDependencies> {
        use ah_cli::tui::TuiArgs;

        if headless {
            // Headless recorder does not need a task manager/multiplexer; use lightweight deps.
            TuiArgs::get_headless_record_dependencies(
                cli.repo.clone(),
                cli.experimental_features.clone(),
                config.tui().clone(),
            )
            .await
        } else {
            // Full viewer mode uses normal dependency wiring (multiplexer, task manager, etc.)
            TuiArgs::get_tui_dependencies(
                cli.repo.clone(),
                None,
                None,
                None,
                None,
                cli.fs_snapshots,
                cli.experimental_features.clone(),
                config.repositories().cloned(),
                config.tui().clone(),
            )
            .await
        }
    }

    // First-use onboarding. An interactive `ah`, `ah tui` or `ah webui` on a
    // machine without a completed onboarding record runs the wizard first, then
    // continues into the requested UI on the reloaded configuration
    // (specs/User-Onboarding.md, Automatic CLI Trigger).
    {
        use std::io::IsTerminal;
        let interactive_terminal =
            std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        let skip_env = std::env::var("AH_SKIP_ONBOARDING").ok();
        if should_auto_run_onboarding(
            &cli,
            ah_core::onboard::is_onboarding_completed(),
            interactive_terminal,
            skip_env.as_deref(),
        ) {
            ah_cli::onboard::OnboardArgs.run(&config_result).await?;
            // A wizard the user cancelled records nothing. Exit here rather than
            // open a UI on a machine that was never set up.
            if !ah_core::onboard::is_onboarding_completed() {
                return Ok(());
            }
            config_result = config::load_config(
                cli.repo.as_deref(),
                cli.config.as_deref(),
                Some(&cli_overrides),
            )?;
        }
    }

    // Construct the AhLib loader once, before the match moves cli.command.
    let ah_lib = cli.ah_lib_with_trusted_config(&config_result, &mut std::io::stderr());
    // The interface language of every TUI surface this process shows (the
    // dashboard, the recorder's palette, an attach), resolved once from the
    // final configuration before anything renders (specs/Localization.md §
    // TUI). A refused catalog entry is logged; its text falls back to the next
    // provider or English. The CLIs' own output stays English (D-L10N-2 A).
    let (locale, l10n_dir) = config_result.config.interface_locale();
    for refusal in ah_tui::l10n::init(locale.as_deref(), l10n_dir) {
        tracing::warn!(%refusal, "localization catalog entry refused");
    }
    // What the operator named on THIS command line, kept apart from what a
    // configuration file (repository scope included) contributed: `ah review`
    // runs loop code only from the former (`review::CommandLineAhLib`).
    let command_line_ah_lib = ah_cli::review::CommandLineAhLib {
        base: cli.ah_lib.as_ref().map(std::path::PathBuf::from),
        overlay: cli.ah_lib_overlay.as_ref().map(std::path::PathBuf::from),
    };

    // The wrappers and the daemon watch their own memory and stop themselves
    // cleanly before they can take the host down
    // (specs/Process-Memory-Bounds.md, PMB-AREQ2). Started after logging is
    // set up, so that the guard's warnings reach the log file.
    ah_cli::memory_guard::start_for(cli.command.as_ref());

    match cli.command {
        None => match config_result.config.startup().ui.as_deref().unwrap_or("tui") {
            "webui" => {
                let args = ah_cli::webui::WebuiArgs {
                    host: "127.0.0.1".parse().expect("valid loopback address"),
                    port: None,
                    open: true,
                    login_url: false,
                    gui_token: false,
                };
                args.run().await
            }
            "tui" | "" => {
                let args = ah_cli::tui::TuiArgs::default_entrypoint();
                args.run(
                    cli.repo.clone(),
                    cli.fs_snapshots,
                    cli.experimental_features.clone(),
                    &config_result.config,
                )
                .await
            }
            other => anyhow::bail!("unsupported ui value {other:?}; expected `tui` or `webui`"),
        },
        Some(Commands::Acp(args)) => match args.command {
            ah_cli::acp::AcpSubcommands::Server(server_args) => {
                let defaults = AcpConfigDefaults::from_config(
                    &config_result.config,
                    &config_result.resolved_json,
                );
                server_args.apply_config_defaults(defaults).run().await
            }
            ah_cli::acp::AcpSubcommands::Client(client_args) => client_args.run().await,
            ah_cli::acp::AcpSubcommands::Agent(agent_args) => {
                agent_args.run(&config_result.config).await
            }
        },
        Some(Commands::Config {
            subcommand: Some(ah_cli::config_commands::ConfigCommands::Reload { rest, subsystem }),
            ..
        }) => {
            ah_cli::config_commands::run_reload(&rest, &subsystem, cli.json, &config_result.config)
                .await
        }
        Some(Commands::Config {
            subcommand,
            key,
            value,
            delete,
            show_origin,
            user,
            explain_security,
            explain,
        }) => {
            if explain && subcommand.is_none() {
                ah_cli::config_commands::explain(
                    key.as_deref(),
                    cli.repo.clone(),
                    cli.config.as_deref(),
                )
                .await
            } else if explain_security {
                ah_cli::config_commands::explain_security(cli.repo.clone(), cli.config.as_deref())
                    .await
            } else {
                ah_cli::config_commands::run_positional(
                    subcommand,
                    key,
                    value,
                    delete,
                    show_origin,
                    user,
                    cli.repo.as_deref(),
                    cli.config.as_deref(),
                )
                .await
            }
        }
        Some(Commands::Task { subcommand }) => {
            let fs_snapshots = cli.fs_snapshots.unwrap_or_default();
            subcommand
                .run(
                    cli.config.as_deref(),
                    cli.repo.clone(),
                    fs_snapshots,
                    &config_result.config,
                    cli.json,
                )
                .await
        }
        Some(Commands::Ssh(args)) => {
            let fs_snapshots = cli.fs_snapshots.unwrap_or_default();
            args.run(cli.config.as_deref(), cli.repo.clone(), fs_snapshots).await
        }
        Some(Commands::Winrm(args)) => {
            let fs_snapshots = cli.fs_snapshots.unwrap_or_default();
            args.run(cli.config.as_deref(), cli.repo.clone(), fs_snapshots).await
        }
        Some(Commands::ScheduledTask(args)) => args.subcommand.run(&config_result.config).await,
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Branch(ref args) => args.clone().run(cli.fs_snapshots).await,
            AgentCommands::Fs {
                subcommand: ref cmd,
            } => cmd.clone().run(cli.fs_snapshots).await,
            AgentCommands::Workspace(ref args) => args.clone().run(cli.fs_snapshots).await,
            AgentCommands::Areq { ref subcommand } => {
                ah_cli::agent_manager_cmd::run_areq(
                    subcommand.clone(),
                    &config_result.config,
                    cli.json,
                )
                .await
            }
            AgentCommands::Conversation { ref subcommand } => {
                ah_cli::agent_manager_cmd::run_conversation(
                    subcommand.clone(),
                    &config_result.config,
                    cli.json,
                )
                .await
            }
            AgentCommands::AccessPoint(ref args) => (**args).clone().run().await,
            AgentCommands::Enroll(ref args) => args.clone().run().await,
            AgentCommands::Start(ref args) => {
                let mut args = *args.clone();
                // `--agent` named on the command line is the agent that runs;
                // only a defaulted one lets `--account` decide it.
                args.launch_affinity.agent_pinned = matches
                    .subcommand_matches("agent")
                    .and_then(|agent| agent.subcommand_matches("start"))
                    .and_then(|start| start.value_source("agent"))
                    .is_some_and(|source| source != clap::parser::ValueSource::DefaultValue);
                // Apply global --non-interactive flag
                if cli.non_interactive {
                    args.non_interactive = true;
                }
                // Apply global --json flag
                if cli.json {
                    args.output_format = ah_domain_types::OutputFormat::Json;
                }
                // Apply ah-lib loader from global flags, falling back to config
                args.ah_lib = ah_lib.clone();
                // Surface the resolved `[sudo]` config section to the launch path
                // so broker arming honors config-file values (flags/env still take
                // precedence). Passed via env to avoid threading config through the
                // large AgentStartArgs::run signature.
                // A server that starts the session has decided on them already.
                let settled = std::env::var_os(ah_config_types::sudo::SUDO_SETTLED_VAR).is_some();
                if let Some(sudo_cfg) = config_result.config.sudo().filter(|_| !settled) {
                    if let Ok(json) = serde_json::to_string(sudo_cfg) {
                        // SAFETY: set before the agent launch path reads it; this
                        // process is single-threaded at dispatch time.
                        unsafe { std::env::set_var("AH_SUDO_CONFIG_JSON", json) };
                    }
                }
                // Same for the `[network]` egress-broker section (EG0). The
                // config is already clamped by the monotonic policy floor at load
                // time, so the launch path may honor it directly.
                if let Some(net_cfg) = config_result.config.network_access() {
                    if let Ok(json) = serde_json::to_string(net_cfg) {
                        // SAFETY: single-threaded at dispatch time.
                        unsafe { std::env::set_var("AH_NET_CONFIG_JSON", json) };
                    }
                }
                // `--priority` of the command itself (the launchers resolve
                // their own): validated before any side effect, and reported
                // when this launch has no session record to store it on.
                let adopted = args.settle_local_session_priority().await?;
                adopted.hand_to(&mut args);
                // Boxed: the launch future is the largest of this dispatch, and
                // inline it set the debug-build frame of every `ah` command
                // within kilobytes of the entrypoint stack
                // (`ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES`).
                let result = Box::pin(args.run()).await;
                adopted.settle(&result).await;
                result
            }
            AgentCommands::Models(ref args) => {
                let mut args = args.clone();
                // Apply global --json flag
                if cli.json {
                    args.output_format = ah_domain_types::OutputFormat::Json;
                }
                args.run().await
            }
            AgentCommands::Record(args) => {
                if ah_cli::record_snapshot_cmd::dispatch_record_word(
                    &args.command,
                    &args.args,
                    &config_result.config,
                    cli.json,
                )
                .await?
                {
                    return Ok(());
                }
                // M10: the recorded session's live Anti-Halting Monitor, from
                // the `[anti_halting]` configuration and the session's queue.
                let mut args = args.clone();
                // A runner started with `--adopt` takes its session, command
                // and recorder settings from the hand-off file; the monitor
                // below is built from them, so they are applied first. (The
                // recorder applies them again: idempotent.)
                ah_tui::runner_adopt::apply(&mut args)?;
                ah_cli::shield_refusal::refuse_a_recorded_agent(&args.command)?;
                // A runner that adopted a detached launch's session is the
                // runner that ends it, so it settles the launch (the report,
                // `session.finished`, the row) when its agent ends, and owns
                // the run directory from now on: the launch that started the
                // session settled nothing when its runner handed over
                // (`specs/Live-Upgrades.md` § Stop and resume, step 3).
                let settlement = if args.adoption.adopted.is_some() {
                    let unit = args
                        .agent_software
                        .as_deref()
                        .and_then(|value| value.parse::<ah_domain_types::AgentSoftware>().ok())
                        .map_or("agent", |agent| agent.cli_arg());
                    ah_cli::detach::LaunchSettlement::for_this_process(unit, None).await
                } else {
                    None
                };
                if let Some(settlement) = &settlement {
                    args.terminal_status = Some(settlement.recorder_status());
                    settlement.own_run_directory();
                }
                let anti_halting_settings =
                    ah_cli::live_anti_halting::with_process_timeouts_mode_flag(
                        ah_cli::live_anti_halting::settings_from_resolved(
                            &config_result.resolved_json,
                        ),
                        args.process_timeouts_mode.as_deref(),
                    );
                // HD-AREQ3/HD-AREQ9: what an `investigate` incident launches,
                // floored and gated as the recorded launch's proxy flags are.
                // A direct launcher hands it over itself; here — the
                // unattended path, where the recorded command is
                // `ah agent start` — nothing else would, and the recorder
                // would investigate with the defaults instead of the trusted
                // `issue_repository` and `prompt_file`.
                if args.silence_investigator.is_none() {
                    args.silence_investigator =
                        ah_cli::agent_launchers::recorder_silence_investigator_json(&config_result);
                }
                // HD-AREQ6: the recording's overload-resume rule runs under
                // `[anti_halting.overload_resume]`.
                args.overload_resume =
                    Some(ah_cli::live_anti_halting::floored_overload_resume_config(
                        &config_result,
                        &anti_halting_settings,
                    ));
                args.anti_halting = ah_cli::live_anti_halting::setup_for_recording(
                    args.session_id.as_deref(),
                    args.no_monitoring,
                    args.repo.as_deref().map(std::path::Path::new),
                    &anti_halting_settings,
                    args.agent_software.as_deref(),
                )
                .await
                .map(Box::new);
                // HD-AREQ2/HD-AREQ6: the session's Class 1 publisher, for its
                // silence incidents and its exhausted overload resumes.
                if args.proxy_silence_notifier.is_none() {
                    args.proxy_silence_notifier =
                        ah_cli::live_anti_halting::recording_notifier(args.session_id.as_deref())
                            .await;
                }
                // LRC-AREQ1: a recorded agent in remote-proxy mode has its
                // usage records from the hub that vouches for the proxy. A
                // direct launcher that runs the recorder in-process hands it
                // the feed itself; this recorder resolves it from the same
                // configuration the recorded launch reads.
                if args.remote_usage.is_none() && args.session_id.is_some() {
                    if let Some(agent) = args
                        .agent_software
                        .as_deref()
                        .and_then(|value| value.parse::<ah_domain_types::AgentSoftware>().ok())
                    {
                        args.remote_usage = ah_cli::agent::remote_llm_proxy::recorder_usage_feed(
                            args.repo.as_deref().map(std::path::Path::new),
                            agent,
                        );
                    }
                }
                // The live viewer's version item and popup name this binary's
                // version (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ12).
                args.ah_version = Some(ah_cli::long_version_string());
                args.resume_launch = Some(ah_cli::resume_launch::resume_args);
                args.launch_sandbox = Some(ah_cli::resume_launch::launch_sandbox);
                // For headless passthrough mode, skip expensive TuiDependencies initialization
                // since execute_with_passthrough_api doesn't use them. This avoids blocking
                // operations like VcsRepo::new() and DatabaseManager::new() that can fail
                // or hang when the recorder is spawned in non-standard environments.
                // OpenTelemetry M4: the recording's exporter, from the
                // `[telemetry.otel]` table (inherited from the launcher, or
                // this process's own) and the session attributes the launcher
                // handed over; flushed when the recording ends.
                let otel_export = ah_cli::telemetry::recorder_otel_setup();
                if let Some(export) = &otel_export {
                    args.otel = Some(export.setup.clone());
                }
                let result = if args.passthrough && args.headless {
                    ah_tui::record::execute_with_passthrough_api(args).await
                } else {
                    match get_record_tui_dependencies(&cli, &config_result.config, args.headless)
                        .await
                    {
                        Ok(deps) => ah_tui::record::execute(deps, args).await,
                        Err(error) => Err(error),
                    }
                };
                if let Some(export) = &otel_export {
                    export.finish().await;
                }
                if let Some(settlement) = settlement {
                    settlement.settle(&result).await;
                }
                result
            }
            AgentCommands::Replay(args) => {
                let mut args = args.clone();
                // The replay viewer's version item and popup name this
                // binary's version (`specs/Session-Viewer-Status-Bar.md`
                // § Version popup, "In a replay").
                args.ah_version = Some(ah_cli::long_version_string());
                // The `[tui]` settings' theme, which `--theme` overrides
                // (`specs/TUI-Color-Theme.md` TCT-AREQ1).
                args.tui_config = Some(config_result.config.tui().clone());
                ah_tui::replay::execute(args).await
            }
            AgentCommands::BranchPoints(args) => {
                ah_tui::record::execute_branch_points(args.clone()).await
            }
            AgentCommands::FollowCloudTask(args) => args.clone().run().await,
            AgentCommands::AskExpert(args) => {
                args.clone().run(config_result.config.research.as_ref()).await
            }
            AgentCommands::Audit(args) => ah_cli::agent::audit::execute(args.clone()).await,
            AgentCommands::EmailThread { command } => {
                let sdk = ah_cli::email_threads_cmd::SdkHttp::from_env()?;
                ah_cli::email_threads_cmd::run(
                    command.clone(),
                    ah_cli::email_threads_cmd::Transport::Sdk(&sdk),
                    cli.json,
                )
                .await?;
                Ok(())
            }
            AgentCommands::SendEmail(args) => {
                // Sent = 0; nothing sent (rejected, expired, withdrawn,
                // suppressed) = 2 with the reason printed; any failure = 1.
                let status = ah_cli::agent::send_email::execute(args.clone()).await?;
                if status == 0 {
                    return Ok(());
                }
                std::process::exit(status);
            }
            AgentCommands::RequestSudo(args) => {
                // The grant/deny outcome is carried by the process exit code
                // (0 = granted, non-zero = denied/error), per the spec.
                let status = args.clone().run();
                if status == 0 {
                    return Ok(());
                }
                let code = if (0..=255).contains(&status) {
                    status
                } else {
                    1
                };
                std::process::exit(code);
            }
            #[cfg(unix)]
            AgentCommands::RequestDomain(args) => {
                // Grant/deny outcome carried by the exit code (0 = granted), per
                // the egress-broker spec.
                let status = args.clone().run();
                if status == 0 {
                    return Ok(());
                }
                let code = if (0..=255).contains(&status) {
                    status
                } else {
                    1
                };
                std::process::exit(code);
            }
            AgentCommands::Followers { ref subcommand } => match subcommand {
                ah_cli::agent::followers::FollowersCommands::Run(args) => args.clone().run().await,
                ah_cli::agent::followers::FollowersCommands::SyncFence(args) => {
                    args.clone().run().await
                }
                ah_cli::agent::followers::FollowersCommands::List(args) => args.clone().run().await,
                ah_cli::agent::followers::FollowersCommands::Slurp(args) => {
                    args.clone().run().await
                }
            },
            AgentCommands::Command { ref subcommand } => match subcommand {
                ah_cli::agent::command::CommandCommands::SwitchOs(args) => args.clone().run().await,
                ah_cli::agent::command::CommandCommands::Message(args) => args.clone().run().await,
                ah_cli::agent::command::CommandCommands::Fork(args) => {
                    args.run(&config_result.config).await
                }
                ah_cli::agent::command::CommandCommands::Reply(args) => {
                    args.run(&config_result.config, cli.json).await
                }
            },
            AgentCommands::Monitor(ref args) => args.clone().run().await,
            AgentCommands::NotificationHook(ref args) => args.clone().run().await,
            AgentCommands::TurnBoundary(ref args) => args.clone().run().await,
            AgentCommands::StatusLine(ref args) => args.clone().run().await,
            AgentCommands::Issue { ref subcommand } => match subcommand {
                ah_cli::agent::issue::IssueCommands::Confirmed(args) => args.clone().run().await,
                ah_cli::agent::issue::IssueCommands::Withdrawn(args) => args.clone().run().await,
                ah_cli::agent::issue::IssueCommands::Show(args) => args.clone().run(),
            },
            #[cfg(unix)]
            AgentCommands::PtySnapshot(ref args) => args.run(cli.json),
            #[cfg(unix)]
            AgentCommands::SendKeys(ref args) => args.run(cli.json),
            #[cfg(unix)]
            AgentCommands::Kill(ref args) => args.run(cli.json),
            #[cfg(unix)]
            AgentCommands::AskUser(ref args) => args.run(cli.json),
            #[cfg(unix)]
            AgentCommands::ListBackground(ref args) => args.run(cli.json),
            AgentCommands::Evidence { ref subcommand } => match subcommand {
                ah_cli::agent::evidence::EvidenceCommands::Show(args) => args.run(cli.json),
            },
            AgentCommands::SilenceVerdict(ref args) => args.run(),
            AgentCommands::Status(ref args) => args.clone().run().await,
            AgentCommands::StaticSupervise(ref args) => args.clone().run(),
            AgentCommands::StaticHybrid(ref args) => args.clone().run(),
        },
        Some(Commands::Bundle(args)) => args.run(&config_result.config, cli.repo.as_deref()).await,
        Some(Commands::Ask(mut args)) => {
            // Apply the global `--non-interactive` flag so a headless caller
            // never diverts into an interactive login surface.
            if cli.non_interactive {
                args.non_interactive = true;
            }
            // And the global `--repo`, the repository `--attach-bundle` packs from.
            args.repo = cli.repo.clone();
            args.run(&config_result.config).await
        }
        Some(Commands::Threads(args)) => args.run(&config_result).await,
        Some(Commands::ChatHistory(args)) => args.run(cli.json, &config_result).await,
        Some(Commands::History(args)) => args.run(cli.json).await,
        Some(Commands::Mcp(args)) => args.run().await,
        Some(Commands::Research(args)) => args.run(&config_result.config, &ah_lib).await,
        Some(Commands::Spec(args)) => {
            args.with_repo_flag(cli.repo.clone())
                .run(&config_result.config, &ah_lib, cli.json)
                .await
        }
        Some(Commands::Plan(args)) => args.run(&config_result.config, &ah_lib, cli.json).await,
        Some(Commands::Exec(args)) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
                });
            args.run(&repo_root, &config_result.config, &ah_lib).await
        }
        Some(Commands::Design(args)) => args.run(&config_result.config, &ah_lib).await,
        // `--print-sandbox-spec` answers before anything is launched, the
        // daemon route included. The spec resolves against the layers of the
        // repository the command runs in (`--repo`, else the current one).
        Some(Commands::Sandbox(ref args))
            if args.selection.print_sandbox_spec || !ah_cli::sandbox_jobs::wants_daemon(args) =>
        {
            let effective = ah_cli::sandbox_selection::load_effective_config_with(
                cli.repo.as_deref().map(std::path::Path::new),
                cli.config.as_deref(),
            )?;
            args.clone().run(cli.fs_snapshots, &effective).await
        }
        Some(Commands::Sandbox(ref args)) => {
            ah_cli::sandbox_jobs::run_via_daemon(args, &config_result.config).await
        }
        Some(Commands::ShowSandboxExecution(args)) => args.run().await,
        Some(Commands::Tui(args)) => {
            args.run(
                cli.repo.clone(),
                cli.fs_snapshots,
                cli.experimental_features.clone(),
                &config_result.config,
            )
            .await
        }
        Some(Commands::Health(args)) => args.run(cli.fs_snapshots).await,
        Some(Commands::Onboard(args)) => args.run(&config_result).await,
        Some(Commands::Open(args)) => args.run(&config_result).await,
        Some(Commands::Login(args)) => args.run(&config_result).await,
        Some(Commands::Logout(args)) => args.run(&config_result).await,
        Some(Commands::Credentials(args)) => match args.run(&config_result).await {
            // `credentials login` printed why it failed; exit with its status
            // rather than adding a second, vaguer line under it.
            Err(error) => match error.downcast_ref::<ah_cli::credentials::login::LoginExit>() {
                Some(exit) => std::process::exit(exit.code),
                // `credentials status` (milestone AL42): the fallback (3) or
                // nothing printed (4), said on stderr already.
                None => match error.downcast_ref::<ah_cli::credentials::status::LimitsExit>() {
                    Some(exit) => std::process::exit(exit.code),
                    None => match error
                        .downcast_ref::<ah_cli::credentials::standing_cmd::StandingExit>()
                    {
                        Some(exit) => std::process::exit(exit.code),
                        None => Err(error),
                    },
                },
            },
            Ok(()) => Ok(()),
        },
        // `disable` and `enable` (`specs/Account-Onboarding.md` § Exit
        // codes) said why on stderr already.
        Some(Commands::Accounts(args)) => match args.run(&config_result).await {
            Err(error) => {
                match error.downcast_ref::<ah_cli::credentials::standing_cmd::StandingExit>() {
                    Some(exit) => std::process::exit(exit.code),
                    None => Err(error),
                }
            }
            Ok(()) => Ok(()),
        },
        // Exit statuses 2, 3 and 4 (`specs/CLI/account-limits.md` § Exit
        // status), each said on stderr already.
        Some(Commands::AccountLimits(args)) => match args.run(&config_result).await {
            Err(error) => match error.downcast_ref::<ah_cli::credentials::status::LimitsExit>() {
                Some(exit) => std::process::exit(exit.code),
                None => Err(error),
            },
            Ok(()) => Ok(()),
        },
        // Exit statuses 2 to 5 (`specs/CLI/fleet.md`, choices of 2026-12-13),
        // said on stderr.
        Some(Commands::Fleet(args)) => match args.run(&config_result).await {
            Err(error) => match error.downcast_ref::<ah_cli::fleet_balance_cli::FleetBalanceExit>()
            {
                Some(exit) => {
                    use std::io::Write as _;
                    let _ = writeln!(std::io::stderr(), "Error: {}", exit.message);
                    std::process::exit(exit.code);
                }
                None => Err(error),
            },
            Ok(()) => Ok(()),
        },
        Some(Commands::Policy(args)) => args.run().await,
        Some(Commands::Extensions(args)) => args.run(&config_result).await,
        Some(Commands::AgentConfig(args)) => {
            args.run(cli.repo.clone(), cli.config.as_deref(), cli.json).await
        }
        // Normally answered on the argv fast path before this point; the
        // full path runs the same function (with `AH_HOOK_FAST_PATH=0`).
        Some(Commands::AgentHook(args)) => std::process::exit(args.run()),
        Some(Commands::BrowserProfiles(args)) => args.run().await,
        Some(Commands::Browser(args)) => args.run(cli.json).await,
        Some(Commands::Daemon(args)) => args.run(&config_result, cli.json).await,
        Some(Commands::Upgrade(args)) => args.run(&config_result, cli.json).await,
        Some(Commands::Webui(args)) => args.run().await,
        Some(Commands::Audit(args)) => args.run(cli.json).await,
        Some(Commands::BreakageReports(args)) => args.run(&config_result, cli.json).await,
        Some(Commands::VcsActivity(args)) => args.run(cli.json).await,
        // Handled via early return above; this arm is unreachable but required
        // for exhaustiveness.
        Some(Commands::ShellCompletion(_)) => {
            unreachable!("completions handled before config loading")
        }
        Some(Commands::Autocomplete(ref args)) => ah_cli::autocomplete::run(args, cli.json).await,
        Some(Commands::Repo(args)) => {
            args.run(cli.config.as_deref(), &ah_lib, cli.fs_snapshots).await
        }
        Some(Commands::Snapshot(args)) => args.run(&config_result.config, cli.json).await,
        Some(Commands::Branch(args)) => args.run(&config_result, cli.json).await,
        Some(Commands::Feedback(args)) => args.run(&config_result.config, cli.json).await,
        Some(Commands::Search(ref args)) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::search::run(args, &repo_root, &config_result).await
        }
        Some(Commands::Server(args)) => args.run(&config_result, cli.json).await,
        Some(Commands::Servers(args)) => args.run(&config_result, cli.json).await,
        Some(Commands::Executor(args)) => args.run(&config_result, cli.json).await,
        Some(Commands::Editor(args)) => args.run().await,
        Some(Commands::EditorMux(args)) => args.run().await,
        Some(Commands::Gc(args)) => args.run().await,
        Some(Commands::Telemetry(args)) => args.run(&config_result.resolved_json, cli.json).await,
        Some(Commands::Lint(ref args)) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            // Schemas resolve through the same ah-lib chain as every other
            // command (`--ah-lib`, `--ah-lib-overlay`, configuration), and
            // journal entries are found under the configured journal dirs.
            let context = ah_cli::lint::LintContext::new(
                &repo_root,
                ah_lib.clone(),
                &ah_cli::lint::configured_journal_dirs(&config_result.config),
            );
            ah_cli::lint::run_with_context(args, &repo_root, &context).await
        }
        Some(Commands::Manager(ref args)) => {
            let workspace_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::manager::run(
                args,
                &workspace_root,
                &ah_lib,
                &config_result.config,
                cli.json,
            )
            .await
        }
        Some(Commands::Messages(ref args)) => {
            ah_cli::messages::run(args, &config_result.config, cli.json).await
        }
        Some(Commands::Milestone(ref args)) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::milestone::run(args, &repo_root, &config_result.config, &ah_lib).await
        }
        Some(Commands::StartingPoints(args)) => args.run(&config_result.config).await,
        Some(Commands::Session { subcommand }) => {
            ah_cli::session_cmd::handle_session_command(
                subcommand,
                &config_result.config,
                cli.json,
                cli.repo.as_deref(),
                cli.config.as_deref(),
            )
            .await
        }
        Some(Commands::Inbox { subcommand }) => {
            ah_cli::inbox_cmd::handle_inbox_command(subcommand, &config_result.config, cli.json)
                .await
        }
        Some(Commands::Notify(args)) => {
            ah_cli::notify_cmd::run(&config_result.config, cli.json, args).await
        }
        Some(Commands::Cloud {
            subcommand,
            service,
        }) => ah_cli::cloud::commands::handle_cloud_command_on(
            subcommand,
            service,
            &config_result.config,
            cli.json,
        )
        .await
        .map_err(anyhow::Error::new),
        Some(Commands::Proposals { subcommand }) => {
            ah_cli::proposals_cmd::handle_proposals_command(
                subcommand,
                &config_result.config,
                cli.json,
            )
            .await
        }
        Some(Commands::SessionFile(args)) => args.run(cli.json).await,
        Some(Commands::Replay { subcommand }) => {
            ah_cli::replay_canvas::run(&subcommand, cli.json).await
        }
        Some(Commands::ForeignHelper(args)) => args.run(),
        Some(Commands::System { subcommand }) => subcommand.run().await,
        Some(Commands::Team(args)) => args.run(&config_result.config, cli.json).await,
        Some(Commands::Grants(args)) => args.run(&config_result.config).await,
        Some(Commands::Capabilities(args)) => args.run(&config_result.config).await,
        Some(Commands::Approvals(args)) => args.run(&config_result.config).await,
        Some(Commands::Profile(args)) => args.run(&config_result.config).await,
        Some(Commands::Vm(args)) => args.run(),
        Some(Commands::Voice(ref args)) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::voice::run(args, &repo_root).await
        }
        Some(Commands::Workspace(ref args)) => {
            let cwd = std::env::current_dir()?;
            ah_cli::workspace_cmd::run(args, &cwd, &config_result).await
        }
        Some(Commands::ExecutionProfile(ref args)) => {
            let cwd = std::env::current_dir()?;
            ah_cli::execution_profile_cmd::run(args, &cwd, &config_result).await
        }
        // The desktop substrate (`--substrate`, `AH_DESKTOP_SUBSTRATE`) is resolved
        // before any verb runs, so a verb that is not routed through the selected
        // substrate is refused instead of silently running natively.
        Some(Commands::Desktop(ref desktop_args)) => {
            match ah_cli::use_cmd::desktop::substrate::prepare(desktop_args) {
                Err(error) => Err(error),
                Ok(()) => match desktop_args.subcommand {
                    ah_cli::use_cmd::desktop::DesktopCommands::Session(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Doctor(ref doctor_args) => {
                        doctor_args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Tree(ref tree_args) => {
                        tree_args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Windows(ref windows_args) => {
                        windows_args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::FocusWindow(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Find(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Element(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Text(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Wait(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Action(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Focus(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Type(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Key(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Click(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::StopAll(ref args) => {
                        args.clone().stop().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Resume(ref args) => {
                        args.clone().resume().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Scroll(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Drag(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::RunScript(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Launch(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::ListApps(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Screenshot(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::CapturePass(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Record(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::RecordStart(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::RecordStop(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::LoginSession(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Ocr(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::Snapshot(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::DetectChanges(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::DetectWindows(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::SrStart(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::SrStop(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::SrGetSpeech(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::SrLastUtterance(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::SrNavigate(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::SrSpeakElement(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::SrAssertSpeech(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::ProfileCreate(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::ProfileLogin(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::McpServer(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::InternalSessionHost(ref args) => {
                        args.clone().run().await
                    }
                    ah_cli::use_cmd::desktop::DesktopCommands::WebdriverRun(ref args) => {
                        args.clone().run().await
                    }
                },
            }
        }

        // Direct agent launchers. Each is handed the global `--json` because
        // each is detachable, and a detached launch has to answer a machine
        // caller machine-readably rather than with the human coordinate block.
        Some(Commands::Claude(args)) => args.run(cli.json).await,
        Some(Commands::Codex(args)) => args.run(cli.json).await,
        Some(Commands::Copilot(args)) => args.run(cli.json).await,
        Some(Commands::GeminiAgent(args)) => args.run(cli.json).await,
        Some(Commands::GooseAgent(args)) => args.run(cli.json).await,
        Some(Commands::GrokAgent(args)) => args.run(cli.json).await,
        Some(Commands::MuseAgent(args)) => args.run(cli.json).await,
        Some(Commands::ZcodeAgent(args)) => args.run(cli.json).await,
        Some(Commands::MinimaxCodeAgent(args)) => args.run(cli.json).await,
        Some(Commands::AmpAgent(args)) => args.run(cli.json).await,
        Some(Commands::Cursor(args)) => args.run(cli.json).await,
        Some(Commands::CursorAgent(args)) => args.run(cli.json).await,
        Some(Commands::CursorGui(args)) => args.run(cli.json).await,
        Some(Commands::AntigravityGui(args)) => args.run(cli.json).await,
        Some(Commands::OpencodeAgent(args)) => args.run(cli.json).await,
        Some(Commands::QwenAgent(args)) => args.run(cli.json).await,
        Some(Commands::AgyAgent(args)) => args.run(cli.json).await,

        // Workflow commands
        Some(Commands::Code(args)) => args.run().await,
        Some(Commands::Review(args)) => {
            match args.run(&ah_lib, &config_result.config, &command_line_ah_lib).await {
                // The review loop printed the run's error itself; exit with its
                // status rather than adding a second, vaguer line under it.
                Err(error) => match error.downcast_ref::<ah_cli::review::LoopExit>() {
                    Some(exit) => std::process::exit(exit.code),
                    None => Err(error),
                },
                Ok(()) => Ok(()),
            }
        }
        Some(Commands::Implement(ref args)) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            args.clone().run(&repo_root, &config_result.config, &ah_lib, cli.json).await
        }
    }
}

/// Whether this invocation runs the first-use onboarding wizard before its UI
/// (specs/User-Onboarding.md, Automatic CLI Trigger).
///
/// Only the user-facing entrypoints qualify: bare `ah` (the configured `tui` or
/// `webui`), `ah tui` and `ah webui`. Every other subcommand keeps its own
/// behaviour, and that includes the subcommands of `ah tui`: `ah tui dashboard`
/// and `ah tui acp-client` are what Agent Harbor itself runs inside multiplexer
/// panes (an agent launch spawns `ah tui acp-client`), so on a machine that was
/// never onboarded a wizard there would stand in front of the agent the user
/// started. So does any run a script or harness drives: `--non-interactive`,
/// `--json`, non-terminal stdio, or `AH_SKIP_ONBOARDING` set to `1` or `true`.
fn should_auto_run_onboarding(
    cli: &Cli,
    onboarding_completed: bool,
    interactive_terminal: bool,
    skip_env: Option<&str>,
) -> bool {
    let entrypoint = match &cli.command {
        None | Some(Commands::Webui(_)) => true,
        Some(Commands::Tui(args)) => args.subcommand.is_none(),
        Some(_) => false,
    };
    let skipped = skip_env
        .map(str::trim)
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
    entrypoint
        && !onboarding_completed
        && interactive_terminal
        && !cli.non_interactive
        && !cli.json
        && !skipped
}

#[cfg(test)]
mod tests {
    /// First-use onboarding runs only for the interactive UI entrypoints, and
    /// only while onboarding is not recorded as complete. The argv goes through
    /// the real `Cli` grammar, so the global flags and subcommand names are the
    /// ones a user types. No mock: the decision reads the parsed command line.
    #[test]
    fn test_first_use_auto_triggers_onboarding_only_for_interactive_ui_entrypoints() {
        use ah_cli::Cli;
        use clap::Parser;

        let parse = |argv: &[&str]| {
            Cli::try_parse_from(argv).unwrap_or_else(|e| panic!("{argv:?} did not parse: {e}"))
        };
        let trigger = |argv: &[&str], completed: bool, tty: bool, skip: Option<&str>| {
            super::should_auto_run_onboarding(&parse(argv), completed, tty, skip)
        };

        let entrypoints: [&[&str]; 3] = [&["ah"], &["ah", "tui"], &["ah", "webui"]];
        for argv in entrypoints {
            assert!(
                trigger(argv, false, true, None),
                "{argv:?} should run onboarding"
            );
        }

        assert!(
            !trigger(&["ah"], true, true, None),
            "completed onboarding is not repeated"
        );
        assert!(
            !trigger(&["ah", "tui"], false, false, None),
            "non-TTY never prompts"
        );
        assert!(
            !trigger(&["ah"], false, true, Some("1")),
            "AH_SKIP_ONBOARDING=1 skips"
        );
        assert!(
            !trigger(&["ah", "webui"], false, true, Some("true")),
            "AH_SKIP_ONBOARDING=true skips"
        );
        assert!(
            trigger(&["ah"], false, true, Some("0")),
            "AH_SKIP_ONBOARDING=0 is not a skip"
        );

        // The automation flags bypass the trigger on either side of the subcommand.
        let automation: [&[&str]; 4] = [
            &["ah", "--non-interactive"],
            &["ah", "--json"],
            &["ah", "tui", "--non-interactive"],
            &["ah", "--json", "webui"],
        ];
        for argv in automation {
            assert!(
                !trigger(argv, false, true, None),
                "{argv:?} must not prompt"
            );
        }

        // Other subcommands never trigger the wizard, interactive or not. That
        // includes the `ah tui` subcommands Agent Harbor runs in its own panes.
        let subcommands: [&[&str]; 4] = [
            &["ah", "onboard"],
            &["ah", "health"],
            &["ah", "tui", "dashboard"],
            &["ah", "tui", "acp-client", "--acp-agent-cmd", "codex-acp"],
        ];
        for argv in subcommands {
            assert!(
                !trigger(argv, false, true, None),
                "{argv:?} must not auto-run onboarding"
            );
        }
    }

    #[cfg(windows)]
    fn log_directory() -> std::path::PathBuf {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/cli-private-dispatch");
        std::fs::create_dir_all(&directory).expect("create durable dispatch log directory");
        directory
    }

    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_private_workload_dispatch_retry_does_not_change_ordinary_outcomes() -> anyhow::Result<()>
    {
        use std::io::Write;
        let path =
            log_directory().join(format!("ah-private-dispatch-{}.log", uuid::Uuid::new_v4()));
        let mut log = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        writeln!(log, "starting private/ordinary dispatch outcome separation")?;
        log.flush()?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let ordinary = super::finish_dispatch(Ok(super::DispatchOutcome::Ordinary), |_| {
                panic!("ordinary success invoked private cleanup")
            })?;
            assert_eq!(ordinary, None);
            let ordinary =
                super::finish_dispatch(Err(std::io::Error::from_raw_os_error(1234).into()), |_| {
                    panic!("ordinary error invoked private cleanup")
                });
            assert_eq!(
                ordinary.unwrap_err().downcast_ref::<std::io::Error>().unwrap().raw_os_error(),
                Some(1234)
            );
            for code in [0, 37, 130, 259, 0xc0000005_u32 as i32] {
                let result = super::finish_dispatch(
                    Ok(super::DispatchOutcome::PrivateWorkload(Ok(code))),
                    |outcome| outcome,
                )?;
                assert_eq!(result, Some(code));
            }
            let failed = super::finish_dispatch(
                Ok(super::DispatchOutcome::PrivateWorkload(Err(
                    anyhow::anyhow!("original private failure"),
                ))),
                |outcome| outcome,
            );
            assert_eq!(failed.unwrap_err().to_string(), "original private failure");
            let unconfirmed =
                super::finish_dispatch(Ok(super::DispatchOutcome::PrivateWorkload(Ok(0))), |_| {
                    Err(anyhow::anyhow!("cleanup still unconfirmed"))
                });
            assert_eq!(
                unconfirmed.unwrap_err().to_string(),
                "cleanup still unconfirmed"
            );
            writeln!(
                log,
                "ordinary outcomes bypass retry; private full-width/cancel/error outcomes retain exact values"
            )?;
            Ok::<(), anyhow::Error>(())
        }));
        log.flush()?;
        match result {
            Ok(Ok(())) => Ok(()),
            failure => {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "private dispatch log: {} ({} bytes)",
                    path.display(),
                    log.metadata()?.len()
                );
                match failure {
                    Ok(Err(error)) => Err(error),
                    Err(panic) => std::panic::resume_unwind(panic),
                    Ok(Ok(())) => unreachable!(),
                }
            }
        }
    }
}
