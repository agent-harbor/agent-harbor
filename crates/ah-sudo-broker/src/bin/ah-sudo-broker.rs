// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-sudo-broker` binary: the per-session PATH-shim broker.
//!
//! Subcommands:
//! - `serve` — bind the Unix socket, arm (`sudo -v` + keepalive), and run the
//!   policy engine over each shim request, executing allowlisted commands.
//! - `client` — what the `sudo` PATH stand-in execs; forwards argv + cwd + stdio
//!   FDs to the broker and returns its exit status.

// This is a user-facing CLI front-end; diagnostics go to stderr via the
// standard print macros, the documented exception to the logging-method lint.
#![allow(clippy::disallowed_methods)]

// The M1..M7 broker is Unix-only (socket + `SCM_RIGHTS` + signal handling).
// The Windows port is tracked in the Sudo-Broker Windows milestone. Until
// then the Windows target ships a stub `main` that exits with a clear
// message rather than pulling in the unix-only symbol tree.
#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!(
        "ah-sudo-broker: the Windows implementation is not yet available (Sudo-Broker Windows milestone)."
    );
    std::process::ExitCode::from(2)
}

#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::ExitCode;

#[cfg(unix)]
use ah_sudo_broker::{Broker, BrokerConfig, run_client};
#[cfg(unix)]
use clap::{Args, Parser, Subcommand};

#[cfg(unix)]
#[derive(Parser)]
#[command(
    name = "ah-sudo-broker",
    about = "Per-session sudo broker (PATH shim + policy engine)",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[cfg(unix)]
#[derive(Subcommand)]
enum Cmd {
    /// Run the broker server over a Unix socket.
    Serve(ServeArgs),
    /// Forward a `sudo` invocation to the broker (used by the PATH shim).
    ///
    /// All arguments after `client` are the verbatim `sudo` argv.
    Client(ClientArgs),
}

#[cfg(unix)]
#[derive(Args)]
struct ServeArgs {
    /// Path to bind the Unix listening socket (forced to mode 0600).
    #[arg(long)]
    socket: PathBuf,
    /// File written with the broker pid once it is listening.
    #[arg(long)]
    ready_file: Option<PathBuf>,
    /// Comma-separated allowlist of pre-approved commands.
    #[arg(long, env = "AH_SUDO_ALLOWED_COMMANDS", default_value = "")]
    allowed_commands: String,
    /// Permit runtime dynamic requests (M2; in M1 this only affects messaging).
    #[arg(long, env = "AH_SUDO_ALLOW_DYNAMIC", default_value_t = false)]
    allow_dynamic: bool,
    /// Keepalive interval in seconds for `sudo -n -v`.
    #[arg(long, env = "AH_SUDO_KEEPALIVE_SECS", default_value_t = 60)]
    keepalive_secs: u64,
    /// Force the per-session `sudo -n` backend even if a privileged daemon is
    /// reachable (M7). Without this, an approved command prefers the daemon's
    /// `RunElevated` path. Mirrors the `--no-sudo-daemon` CLI flag /
    /// `AH_SUDO_USE_DAEMON=false`.
    #[arg(long, default_value_t = false)]
    no_daemon: bool,
}

#[cfg(unix)]
#[derive(Args)]
struct ClientArgs {
    /// The verbatim `sudo` argv (argv[0] is conventionally `sudo`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    argv: Vec<String>,
}

#[cfg(unix)]
fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Cmd::Serve(args) => serve(args),
        Cmd::Client(args) => client(args),
    }
}

#[cfg(unix)]
fn serve(args: ServeArgs) -> ExitCode {
    let mut config = BrokerConfig::new(args.socket, args.allowed_commands, args.allow_dynamic);
    config.ready_file = args.ready_file;
    config.keepalive_secs = args.keepalive_secs;
    config.use_daemon = !args.no_daemon;

    let broker = match Broker::bind(config) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("ah-sudo-broker: failed to start: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Install SIGTERM/SIGINT handlers that flip the broker's stop flag.
    install_signal_stop(broker.stop_flag());

    match broker.serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ah-sudo-broker: serve error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn client(args: ClientArgs) -> ExitCode {
    // The shim execs `ah-sudo-broker client "$@"`, so argv[0] is the first
    // forwarded token. Prepend a synthetic "sudo" front-end name so the policy
    // engine's parser (which skips argv[0]) sees the expected shape.
    let mut argv = Vec::with_capacity(args.argv.len() + 1);
    argv.push("sudo".to_string());
    argv.extend(args.argv);
    let status = run_client(&argv);
    ExitCode::from(clamp_exit(status))
}

/// Clamp an arbitrary process exit code into the 0..=255 range a `u8` exit code
/// can carry, preserving the common 126/127/128+sig conventions.
#[cfg(unix)]
fn clamp_exit(status: i32) -> u8 {
    if (0..=255).contains(&status) {
        status as u8
    } else {
        1
    }
}

/// Install best-effort SIGTERM/SIGINT handlers that set the stop flag so the
/// broker disarms cleanly on shutdown.
#[cfg(unix)]
fn install_signal_stop(stop: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::OnceLock;
    static STOP: OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> = OnceLock::new();
    if STOP.set(stop).is_err() {
        return;
    }

    extern "C" fn handler(_sig: libc::c_int) {
        if let Some(flag) = STOP.get() {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    // SAFETY: `signal` installs an async-signal-safe handler that only performs
    // a relaxed atomic store on a 'static flag — no allocation or non-reentrant
    // calls. We ignore the previous-handler return value.
    #[allow(unsafe_code)]
    unsafe {
        libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
    }
}
