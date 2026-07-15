// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(unix)]
use crate::server::get_log_directory;
#[cfg(unix)]
use ah_logging::CliLogLevel;
use anyhow::Result;
#[cfg(unix)]
use clap::Parser;
#[cfg(unix)]
use ssz::{Decode, Encode};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
#[cfg(unix)]
use tracing::{debug, error, info};

#[cfg(unix)]
mod fuse_manager;
#[cfg(target_os = "macos")]
mod install;
#[cfg(unix)]
mod interpose_manager;
#[cfg(unix)]
mod operations;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod types;

// Re-use the library's client module for socket path computation
#[cfg(unix)]
use ah_fs_snapshots_daemon::client;

#[cfg(unix)]
use server::{DaemonServer, DaemonState};

#[cfg(unix)]
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to the Unix socket for listening.
    ///
    /// When running inside a git worktree, defaults to a worktree-specific path
    /// to prevent socket conflicts between multiple worktrees.
    #[arg(long, global = true)]
    socket_path: Option<PathBuf>,

    /// Run in stdin mode (read SSZ commands from stdin instead of socket)
    #[arg(long, global = true)]
    stdin_mode: bool,

    /// Restrict ZFS operations to datasets under these prefixes (repeatable).
    /// When specified, the daemon will reject ZFS operations on datasets
    /// that don't match any allowed prefix. Snapshot names (with @), child
    /// datasets (with /), and clone/branch names (with -) are matched by prefix.
    /// Example: --allowed-zfs-dataset AH_test_zfs/test_dataset
    #[arg(long)]
    allowed_zfs_dataset: Vec<String>,

    /// Restrict Btrfs operations to paths under these prefixes (repeatable).
    /// When specified, the daemon will reject Btrfs operations on paths
    /// that don't start with any allowed prefix.
    /// Example: --allowed-btrfs-path /home/user/.cache/agent-harbor/btrfs_mount/test_subvol
    #[arg(long)]
    allowed_btrfs_path: Vec<String>,

    /// Explicitly opt into the legacy "default-open" behaviour: permit
    /// snapshot/clone/destroy on ANY dataset/path when no allowlist is
    /// configured. Without this flag (and without an allowlist), the
    /// daemon fails CLOSED in production, rejecting every operation. Only
    /// safe behind a trusted socket ACL.
    #[arg(long)]
    unrestricted: bool,

    #[command(flatten)]
    logging: ah_logging::CliLoggingArgs,
}

#[cfg(unix)]
#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Install the daemon as a macOS LaunchDaemon system service (requires root)
    Install,

    /// Uninstall the daemon and remove LaunchDaemon configuration (requires root)
    Uninstall,

    /// Check installation and runtime status
    Status,

    /// Start the daemon in server mode (invoked by launchd)
    Start,
}

#[cfg(unix)]
#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    // Handle subcommands first (install, uninstall, status)
    match args.command {
        Some(Command::Install) => {
            #[cfg(target_os = "macos")]
            {
                return install::install();
            }
            #[cfg(not(target_os = "macos"))]
            {
                #[allow(clippy::disallowed_methods)] // CLI message before logging init
                {
                    eprintln!("The 'install' subcommand is only supported on macOS.");
                }
                std::process::exit(1);
            }
        }
        Some(Command::Uninstall) => {
            #[cfg(target_os = "macos")]
            {
                return install::uninstall();
            }
            #[cfg(not(target_os = "macos"))]
            {
                #[allow(clippy::disallowed_methods)] // CLI message before logging init
                {
                    eprintln!("The 'uninstall' subcommand is only supported on macOS.");
                }
                std::process::exit(1);
            }
        }
        Some(Command::Status) => {
            #[cfg(target_os = "macos")]
            {
                return install::status();
            }
            #[cfg(not(target_os = "macos"))]
            {
                #[allow(clippy::disallowed_methods)] // CLI message before logging init
                {
                    eprintln!("The 'status' subcommand is only supported on macOS.");
                }
                std::process::exit(1);
            }
        }
        Some(Command::Start) | None => {
            // Continue with normal daemon startup (socket/stdin mode)
        }
    }

    // Use provided socket path or compute the default (which includes worktree isolation)
    let socket_path = args
        .socket_path
        .unwrap_or_else(|| PathBuf::from(client::get_default_socket_path()));

    // Initialize logging - fs-snapshots-daemon is not a TUI app.
    // It logs to console by default, or to file when --log-file/--log-dir is specified.
    let log_level = args.logging.log_level.unwrap_or(CliLogLevel::Info);
    let log_level_str = log_level.to_string();
    let should_log_to_file = args.logging.log_file.is_some() || args.logging.log_dir.is_some();
    let (log_dir_for_agentfs, daemon_log_path) = resolve_daemon_logging_paths(&args.logging);

    if should_log_to_file {
        let level = log_level.into();

        ah_logging::init_to_file(
            "ah-fs-snapshots-daemon",
            level,
            ah_logging::LogFormat::Json,
            &daemon_log_path,
            Some(0o644),
        )?;
        info!(
            operation = "logging_init",
            log_level = %log_level_str,
            log_format = "json",
            log_destination = %daemon_log_path.display(),
            "Logging initialized to file"
        );
    } else {
        args.logging
            .init_with_default_level("ah-fs-snapshots-daemon", false, CliLogLevel::Info)?;
    }

    // Create a span that sets the component field for all log messages in this daemon
    let span = tracing::info_span!("daemon", component = "ah-fs-snapshots-daemon");
    let _enter = span.enter();

    // Install a panic hook that logs the panic before aborting.
    // Without this, tokio task panics silently kill the process.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic payload".to_string()
        };
        // Use eprintln as a last resort since tracing may not work during panic.
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("ah-fs-snapshots-daemon PANIC at {location}: {payload}");
        }
        // Also try tracing in case the subscriber is still functional.
        tracing::error!(
            operation = "panic",
            location = %location,
            payload = %payload,
            "DAEMON PANIC — this is a bug, please report it"
        );
        default_hook(info);
    }));

    // Write a PID file next to the socket for debugging.
    let pid_file = socket_path.with_extension("pid");
    if let Some(parent) = pid_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(&pid_file, std::process::id().to_string()) {
        tracing::warn!(error = %e, path = %pid_file.display(), "Failed to write PID file");
    }

    // Create a new session so the daemon doesn't receive signals
    // intended for the parent shell's process group (e.g., Ctrl-C in the
    // terminal that ran `just start-ah-fs-snapshots-daemon`).
    #[cfg(unix)]
    {
        // setsid() fails with EPERM if already a session leader (e.g., under systemd).
        // That's fine — we only need it when launched from a shell.
        let result = unsafe { libc::setsid() };
        if result < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EPERM) {
                tracing::warn!(error = %err, "setsid() failed");
            }
        } else {
            debug!(operation = "setsid", sid = result, "Created new session");
        }
    }

    info!(
        pid = std::process::id(),
        "Starting AH filesystem snapshots daemon"
    );
    debug!(
        operation = "daemon_startup",
        socket_path = %socket_path.display(),
        stdin_mode = args.stdin_mode,
        pid = std::process::id(),
        "Daemon startup parameters"
    );

    // Default-open is only acceptable in dev mode or when explicitly
    // opted into with --unrestricted. Otherwise the validators fail closed.
    let unrestricted = args.unrestricted || ah_fs_snapshots_daemon::client::is_dev_mode();
    let daemon_state = Arc::new(DaemonState::new_with_options(
        log_level_str,
        should_log_to_file,
        log_dir_for_agentfs,
        args.allowed_zfs_dataset,
        args.allowed_btrfs_path,
        unrestricted,
    ));
    debug!(
        operation = "daemon_state_init",
        "Daemon state initialized successfully"
    );

    if args.stdin_mode {
        info!("Running in stdin mode");
        run_stdin_mode(daemon_state.clone()).await?;
    } else {
        info!(
            operation = "start_daemon",
            socket_path = %socket_path.display(),
            "Running in socket mode"
        );
        run_socket_mode(socket_path, daemon_state).await?;
    }

    Ok(())
}

#[cfg(unix)]
fn resolve_daemon_logging_paths(logging: &ah_logging::CliLoggingArgs) -> (PathBuf, PathBuf) {
    let log_dir = logging.log_dir.as_ref().map(PathBuf::from).unwrap_or_else(get_log_directory);

    let daemon_log_path = match logging.log_file.as_deref() {
        Some(path) if Path::new(path).is_absolute() => PathBuf::from(path),
        Some(path) => log_dir.join(path),
        None => log_dir.join("ah-fs-snapshots-daemon.log"),
    };

    if let Some(parent) = daemon_log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    (log_dir, daemon_log_path)
}

#[cfg(not(unix))]
fn main() -> Result<()> {
    use std::io::Write;
    // User-facing "not supported" message: goes to stderr directly since a
    // stub main has no reason to spin up a tracing subscriber.
    let _ = writeln!(
        std::io::stderr(),
        "ah-fs-snapshots-daemon is only supported on Unix platforms."
    );
    Ok(())
}

/// Try to receive a pre-bound Unix listener from systemd socket activation.
/// Returns `None` if not running under systemd or no file descriptors were passed.
#[cfg(target_os = "linux")]
fn try_systemd_listener() -> Option<tokio::net::UnixListener> {
    use libsystemd::activation::receive_descriptors;
    use std::os::unix::io::{FromRawFd, IntoRawFd};

    let fds = receive_descriptors(true).ok()?;
    if fds.len() != 1 {
        if !fds.is_empty() {
            tracing::warn!(
                fd_count = fds.len(),
                "Expected exactly 1 socket from systemd, got {}; falling back to self-bind",
                fds.len()
            );
        }
        return None;
    }

    let raw_fd = fds.into_iter().next().unwrap().into_raw_fd();
    let std_listener = unsafe { std::os::unix::net::UnixListener::from_raw_fd(raw_fd) };
    std_listener.set_nonblocking(true).ok()?;
    tokio::net::UnixListener::from_std(std_listener).ok()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn try_systemd_listener() -> Option<tokio::net::UnixListener> {
    None
}

/// Notify systemd that the daemon is ready to accept connections.
/// Only called from `run_socket_mode`, which is `#[cfg(unix)]`.
#[cfg(unix)]
fn notify_ready() {
    #[cfg(target_os = "linux")]
    {
        use libsystemd::daemon::{self, NotifyState};
        let _ = daemon::notify(false, &[NotifyState::Ready]);
    }
}

#[cfg(unix)]
async fn run_socket_mode(socket_path: PathBuf, state: Arc<DaemonState>) -> Result<()> {
    debug!(operation = "server_init", socket_path = %socket_path.display(), "Initializing daemon server");

    let mut server = if let Some(listener) = try_systemd_listener() {
        info!(operation = "systemd_activation", socket_path = %socket_path.display(), "Using systemd socket activation");
        DaemonServer::from_listener(listener, socket_path.clone(), state)
    } else {
        DaemonServer::new(socket_path.clone(), state)?
    };
    debug!(operation = "server_created", socket_path = %socket_path.display(), "Daemon server created successfully");

    notify_ready();

    // Set up signal handlers for graceful shutdown.
    // SIGHUP is explicitly ignored so that terminal disconnects don't kill
    // the daemon (it's a long-running background service).
    debug!(
        operation = "signal_handlers_setup",
        "Setting up SIGINT, SIGTERM, and SIGHUP signal handlers"
    );
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sighup = signal(SignalKind::hangup())?;
    debug!(
        operation = "signal_handlers_ready",
        "Signal handlers configured successfully"
    );

    debug!(
        operation = "server_run_loop_start",
        "Entering server run loop with signal handling"
    );

    // Helper to log signal details — captures /proc/self/status for debugging.
    let log_signal = |sig_name: &str| {
        // On Linux, try to read /proc/self/status for SigPnd/SigBlk info.
        #[cfg(target_os = "linux")]
        {
            if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
                for line in status.lines() {
                    if line.starts_with("PPid:") || line.starts_with("TracerPid:") {
                        tracing::info!(
                            operation = "signal_context",
                            signal = sig_name,
                            detail = line.trim(),
                            "Process status at signal receipt"
                        );
                    }
                }
            }
        }
        tracing::info!(
            operation = "shutdown",
            signal = sig_name,
            pid = std::process::id(),
            "Received {sig_name}, shutting down"
        );
    };

    loop {
        tokio::select! {
            result = server.run() => {
                if let Err(e) = result {
                    error!(error = %e, operation = "server_run", "Server error during execution");
                    return Err(e);
                } else {
                    debug!(operation = "server_run", "Server run completed normally");
                }
                break;
            }
            _ = sigint.recv() => {
                log_signal("SIGINT");
                server.shutdown().await?;
                debug!(operation = "shutdown_completed", signal = "SIGINT", "Graceful shutdown completed");
                break;
            }
            _ = sigterm.recv() => {
                log_signal("SIGTERM");
                server.shutdown().await?;
                debug!(operation = "shutdown_completed", signal = "SIGTERM", "Graceful shutdown completed");
                break;
            }
            _ = sighup.recv() => {
                // Ignore SIGHUP — daemon should survive terminal disconnects.
                info!(
                    operation = "signal_ignored",
                    signal = "SIGHUP",
                    pid = std::process::id(),
                    "Received SIGHUP, ignoring (daemon is a background service)"
                );
                // Continue the loop — don't shut down.
                continue;
            }
        }
    }

    // Clean up PID file.
    let pid_file = socket_path.with_extension("pid");
    let _ = std::fs::remove_file(&pid_file);

    Ok(())
}

#[cfg(unix)]
async fn run_stdin_mode(state: Arc<DaemonState>) -> Result<()> {
    use server::ActiveSessions;
    use types::Request;

    debug!(
        operation = "stdin_mode_init",
        "Initializing stdin mode for SSZ command processing"
    );
    debug!(
        operation = "stdin_reader_ready",
        "Stdin reader initialized and ready for input"
    );

    // Create active sessions tracker for stdin mode
    let active_sessions = ActiveSessions::new();

    // Read length-prefixed binary SSZ requests from stdin.
    let mut stdin = tokio::io::BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut request_count = 0;

    loop {
        // Read [4-byte BE length][SSZ bytes]
        let mut len_buf = [0u8; 4];
        match tokio::io::AsyncReadExt::read_exact(&mut stdin, &mut len_buf).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break, // EOF
            Err(e) => return Err(e.into()),
        }
        let req_len = u32::from_be_bytes(len_buf) as usize;

        let mut request_bytes = vec![0u8; req_len];
        tokio::io::AsyncReadExt::read_exact(&mut stdin, &mut request_bytes).await?;

        request_count += 1;
        debug!(operation = "stdin_request_received", request_count = %request_count, bytes_len = %req_len, "Received binary SSZ request from stdin");

        let request: Request = Request::from_ssz_bytes(&request_bytes).map_err(|e| {
            debug!(operation = "stdin_ssz_decode_error", request_count = %request_count, error = ?e, "SSZ decode error");
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("SSZ decode error: {:?}", e),
            )
        })?;
        debug!(operation = "stdin_request_parsed", request_count = %request_count, "Successfully parsed SSZ request");

        // Process the request
        let response = state
            .process_request(
                request,
                "stdin-session".to_string(),
                Vec::new(),
                active_sessions.clone(),
                None,
            )
            .await;
        debug!(operation = "stdin_request_processed", request_count = %request_count, "Request processed by daemon state");

        // Write response: [4-byte BE length][SSZ bytes]
        let response_bytes = Encode::as_ssz_bytes(&response);
        let resp_len_bytes = (response_bytes.len() as u32).to_be_bytes();
        tokio::io::AsyncWriteExt::write_all(&mut stdout, &resp_len_bytes).await?;
        tokio::io::AsyncWriteExt::write_all(&mut stdout, &response_bytes).await?;
        tokio::io::AsyncWriteExt::flush(&mut stdout).await?;
        debug!(operation = "stdin_response_sent", request_count = %request_count, response_bytes_len = %response_bytes.len(), "Response sent as binary SSZ");
    }

    debug!(operation = "stdin_mode_complete", total_requests = %request_count, "Stdin mode processing completed");

    Ok(())
}
