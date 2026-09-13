// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor remote-session daemon executable.
//!
//! Binds the FS and command-exec listeners, prints a machine-readable "ready"
//! line on stdout (so a launcher can parse both socket paths), and serves until
//! `SIGTERM`/`SIGINT` or the idle timeout. See
//! `specs/Public/SSH-Remote-Sessions.md` and `lib.rs` for the design.
//!
//! The whole daemon impl (`RemoteSessionDaemon::bind` and everything it drives)
//! is `#[cfg(unix)]` in the library — it binds Unix-domain sockets and sets
//! POSIX mode bits on them, with no Windows path wired up yet. Gate this bin
//! target to unix and land a Windows stub `main()` that exits with a clear
//! diagnostic so the workspace still builds and tests can still run on
//! Windows.

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    // User-facing "not supported" message; goes to stderr directly since
    // this stub main has no tracing subscriber wired up.
    let _ = writeln!(
        std::io::stderr(),
        "ah-remote-session-daemon is not supported on this platform"
    );
    std::process::ExitCode::from(1)
}

// Everything from here on down (CLI, config, logging init, signal handlers,
// bind + run) lives behind the unix cfg — see the module-level comment.
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use ah_logging::{CliLogLevel, CliLoggingArgs};
#[cfg(unix)]
use ah_remote_session_daemon::{
    RemoteSessionConfig, RemoteSessionDaemon, ServerMode, print_ready_line,
};
#[cfg(unix)]
use clap::Parser;
#[cfg(unix)]
use tracing::{error, info};

#[cfg(unix)]
const COMPONENT: &str = "ah-remote-session-daemon";

#[cfg(unix)]
#[derive(Parser)]
#[command(name = "ah-remote-session-daemon")]
#[command(
    about = "Agent Harbor remote-session daemon: AgentHarborFS FS service + command-exec service for SSH remote sessions"
)]
#[command(version, author, long_about = None)]
struct Cli {
    /// Path of the AgentHarborFS (filesystem) Unix socket to bind.
    socket_path: String,

    /// Path of the command-exec Unix socket to bind. Defaults to
    /// `command-exec.sock` next to the FS socket.
    #[arg(long)]
    command_exec_socket: Option<String>,

    /// Server backend mode (SSH-Remote-Sessions §1.1): `in-place` (default) —
    /// serve FsRequest verbs + commands directly on the real remote filesystem
    /// rooted at `--workdir`; or `agentharborfs` — the embedded AgentHarborFS overlay
    /// (`FsCore`, copy-on-write + snapshots) with loopback-shim command-exec.
    #[arg(long, default_value = "in-place")]
    mode: String,

    /// In-place mode only: disable `--workdir` path confinement so a forwarded
    /// `FsRequest` path may escape the workdir (`..`/symlink). Off by default;
    /// use only for trusted callers.
    #[arg(long)]
    unconfined: bool,

    /// In-place mode: the real directory every forwarded `FsRequest` path is
    /// resolved (and confined) under, and the default cwd for command-exec
    /// children. In agentharborfs mode: the working directory for the overlay.
    #[arg(long)]
    workdir: Option<String>,

    /// Lower directory for the embedded AgentHarborFS overlay.
    #[arg(long)]
    lower_dir: Option<String>,

    /// Upper directory for the embedded AgentHarborFS overlay.
    #[arg(long)]
    upper_dir: Option<String>,

    /// Idle timeout in seconds. After this many seconds with no live connection
    /// the daemon tears down. Omit or set to 0 only when an external supervisor
    /// owns the complete standalone-daemon lifecycle. Managed `RemoteSession`
    /// launches always pass a validated finite value.
    #[arg(long)]
    idle_timeout: Option<u64>,

    /// Absolute path of the FS interpose shared library on this (remote) host.
    /// Children launched by the command-exec service preload it so their file
    /// I/O interposes to the daemon's loopback FS socket (SSH-Remote-Sessions
    /// §4.6). Omit to run command-exec children without FS interpose.
    #[arg(long)]
    fs_shim_path: Option<String>,

    /// Per-session scratch dir to remove recursively on shutdown (M7). The
    /// launcher passes this so an ungraceful local-side death still leaves
    /// nothing behind once the daemon idle-times-out.
    #[arg(long)]
    cleanup_scratch_dir: Option<String>,

    /// Routing-witness nonce injected into EVERY command-exec child's
    /// environment as `AH_REMOTE_EXEC_NONCE=<value>`. Omitted in production (no
    /// nonce is injected). Loopback tests set a fresh random value and assert a
    /// probed marker contains it, proving the command actually ran through this
    /// daemon's command-exec service rather than coincidentally landing on a
    /// shared filesystem.
    #[arg(long)]
    command_exec_nonce: Option<String>,

    #[command(flatten)]
    logging: CliLoggingArgs,
}

#[cfg(unix)]
fn main() {
    let cli = Cli::parse();

    let _logging_guard =
        match cli.logging.init_with_default_level(COMPONENT, false, CliLogLevel::Info) {
            Ok(guard) => guard,
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "Failed to initialize logging: {error}");
                std::process::exit(1);
            }
        };

    // Note: `--log-file` (and `--log-dir`/`--log-level`/`--log-format`) are
    // provided by the flattened `CliLoggingArgs` and wired by
    // `init_with_default_level` above, satisfying the M0 CLI surface.

    let idle_timeout = match cli.idle_timeout {
        Some(0) | None => None,
        Some(secs) => Some(Duration::from_secs(secs)),
    };

    let mode = match ServerMode::parse(&cli.mode) {
        Ok(m) => m,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{}: {:#}", COMPONENT, e);
            std::process::exit(2);
        }
    };

    let config = RemoteSessionConfig {
        fs_socket: PathBuf::from(&cli.socket_path),
        command_exec_socket: cli.command_exec_socket.as_ref().map(PathBuf::from),
        lower_dir: cli.lower_dir.as_ref().map(PathBuf::from),
        upper_dir: cli.upper_dir.as_ref().map(PathBuf::from),
        workdir: cli.workdir.as_ref().map(PathBuf::from),
        idle_timeout,
        fs_shim_path: cli.fs_shim_path.as_ref().map(PathBuf::from),
        cleanup_scratch_dir: cli.cleanup_scratch_dir.as_ref().map(PathBuf::from),
        mode,
        confine: !cli.unconfined,
        command_exec_nonce: cli.command_exec_nonce.clone(),
    };

    let daemon = match RemoteSessionDaemon::bind(config) {
        Ok(d) => d,
        Err(e) => {
            error!(component = COMPONENT, error = %e, "failed to bind remote-session daemon");
            let _ = writeln!(std::io::stderr(), "{}: {:#}", COMPONENT, e);
            std::process::exit(1);
        }
    };

    // Install signal handlers for graceful teardown *before* announcing
    // readiness. A launcher that parses the ready line may send SIGTERM the
    // instant it reads it; if the handler were installed after the ready line,
    // an early SIGTERM would hit the default disposition and kill the daemon
    // without running teardown (leaking the sockets and scratch dir).
    #[cfg(unix)]
    {
        let handle = daemon.shutdown_handle();
        let mut signals = match signal_hook::iterator::Signals::new([
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
        ]) {
            Ok(s) => s,
            Err(e) => {
                error!(component = COMPONENT, error = %e, "failed to install signal handlers");
                std::process::exit(1);
            }
        };
        std::thread::Builder::new()
            .name("rsd-signals".into())
            .spawn(move || {
                // Wait for the first SIGTERM/SIGINT, then request shutdown. A
                // single delivery is enough to start teardown.
                if let Some(signal) = signals.forever().next() {
                    info!(component = COMPONENT, signal, "received termination signal");
                    handle.request_shutdown();
                }
            })
            .expect("failed to spawn signal thread");
    }

    // Print the machine-readable ready line to stdout for the launcher.
    let ready = daemon.ready_line();
    if let Err(e) = print_ready_line(std::io::stdout(), &ready) {
        error!(component = COMPONENT, error = %e, "failed to print ready line");
        std::process::exit(1);
    }
    info!(component = COMPONENT, ready = %ready, "remote-session daemon ready");

    if let Err(e) = daemon.run() {
        error!(component = COMPONENT, error = %e, "remote-session daemon exited with error");
        std::process::exit(1);
    }

    info!(
        component = COMPONENT,
        "remote-session daemon shut down cleanly"
    );
}
