// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(unix)]
use crate::server::get_log_directory;
#[cfg(unix)]
use ah_logging::CliLogLevel;
use anyhow::Result;
#[cfg(unix)]
use anyhow::anyhow;
#[cfg(unix)]
use clap::Parser;
#[cfg(unix)]
use ssz::{Decode, Encode};
#[cfg(unix)]
use std::future::Future;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};
#[cfg(unix)]
use tracing::{debug, error, info};

#[cfg(unix)]
mod containment;
#[cfg(unix)]
mod elevation;
#[cfg(unix)]
mod fuse_manager;
#[cfg(unix)]
mod helper_bin;
// Compiled on every Unix so its tests run on Linux; only macOS calls it.
#[cfg(unix)]
mod install;
#[cfg(unix)]
mod interpose_manager;
#[cfg(unix)]
mod operations;
#[cfg(unix)]
mod replacement;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod supervisor_process;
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
    /// configured. Only a build with the `dev-test-daemon` cargo feature
    /// (the checkout's test daemon) accepts it; a production build, the one
    /// every package ships, refuses to start with it. Without this flag (and
    /// without an allowlist), the daemon fails CLOSED, rejecting every
    /// operation. Only safe behind a trusted socket ACL.
    #[arg(long)]
    unrestricted: bool,

    /// Exit after this long with no live work: no client connection, no
    /// spawned child, no AgentHarborFS mount host or interpose supervisor,
    /// and no unconsumed elevation token. Takes seconds, or a number with an
    /// `s`, `m`/`min` or `h` suffix.
    ///
    /// Only honoured under socket activation, where the service manager
    /// keeps the socket and starts the unit's current binary on the next
    /// connection. That is how a package upgrade replaces this daemon without
    /// stopping it (specs/Daemon-Hot-Upgrades.md, "Privileged Snapshot Daemon
    /// Replacement").
    #[arg(long, value_parser = parse_idle_period)]
    idle_exit_after: Option<std::time::Duration>,

    /// Replace this daemon's image with PATH, in the same process and on the
    /// same listening socket, at its first moment with no live work after a
    /// SIGHUP (idle re-exec). PATH is the service's stable launcher, which
    /// resolves the activated version when it runs.
    ///
    /// This is how the OpenRC service hot-upgrades the daemon, where there is
    /// no socket activation for --idle-exit-after
    /// (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec"). PATH
    /// must be absolute, a regular file owned by root or by the daemon's
    /// user, and writable by neither group nor others; otherwise the feature
    /// is disabled. Ignored under socket activation, and on non-Linux hosts.
    #[arg(long, value_name = "PATH")]
    replace_via: Option<PathBuf>,

    /// How long live work may hold a replacement requested through
    /// --replace-via before it is overdue (24h by default). Takes the syntax
    /// of --idle-exit-after.
    ///
    /// An overdue replacement is not forced: the daemon keeps serving on its
    /// old binary and still replaces itself at its first moment without live
    /// work. It logs `replacement_overdue` at error level, once a day while
    /// overdue, and keeps the overdue state in replacement-status.json beside
    /// its socket, where `ah health` and `rc-service ah-fs-snapshots-daemon
    /// upgrade` read it (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle
    /// re-exec", "Deadline").
    #[arg(
        long,
        value_name = "DURATION",
        value_parser = parse_idle_period,
        default_value = "24h"
    )]
    replacement_deadline: std::time::Duration,

    #[command(flatten)]
    logging: ah_logging::CliLoggingArgs,
}

#[cfg(unix)]
struct PidFileGuard {
    path: PathBuf,
}

#[cfg(unix)]
impl PidFileGuard {
    fn create(path: PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Written under a temporary name and renamed into place, so a reader
        // never sees an empty file and every image that starts, including
        // one an idle re-exec started in the same process, gives the file a
        // new inode. `rc-service ah-fs-snapshots-daemon upgrade` reads that
        // change as "the daemon was replaced".
        let temporary = path.with_extension(format!("pid.{}", std::process::id()));
        std::fs::write(&temporary, std::process::id().to_string())?;
        if let Err(error) = std::fs::rename(&temporary, &path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        Ok(Self { path })
    }
}

#[cfg(unix)]
impl Drop for PidFileGuard {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    error = %error,
                    path = %self.path.display(),
                    "Failed to remove daemon PID file"
                );
            }
        }
    }
}

#[cfg(unix)]
struct ShutdownSignals {
    sigint: Signal,
    sigterm: Signal,
    sighup: Signal,
}

#[cfg(unix)]
impl ShutdownSignals {
    fn install() -> Result<Self> {
        debug!(
            operation = "signal_handlers_setup",
            "Setting up SIGINT, SIGTERM, and SIGHUP signal handlers"
        );
        let signals = Self {
            sigint: signal(SignalKind::interrupt())?,
            sigterm: signal(SignalKind::terminate())?,
            sighup: signal(SignalKind::hangup())?,
        };
        debug!(
            operation = "signal_handlers_ready",
            "Signal handlers configured successfully"
        );
        Ok(signals)
    }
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
    let (log_dir_for_agentharborfs, daemon_log_path) = resolve_daemon_logging_paths(&args.logging);

    let _logging_guard = if should_log_to_file {
        let level = log_level.into();

        let guard = ah_logging::init_to_file(
            "ah-fs-snapshots-daemon",
            level,
            ah_logging::LogFormat::Json,
            &daemon_log_path,
            None,
        )?;
        info!(
            operation = "logging_init",
            log_level = %log_level_str,
            log_format = "json",
            log_destination = %daemon_log_path.display(),
            "Logging initialized to file"
        );
        guard
    } else {
        args.logging
            .init_with_default_level("ah-fs-snapshots-daemon", false, CliLogLevel::Info)?
    };

    // Create a span that sets the component field for all log messages in this daemon
    let span = tracing::info_span!("daemon", component = "ah-fs-snapshots-daemon");
    let _enter = span.enter();

    // Say once which build this is, then decide whether the validators are
    // default-open, before the daemon creates anything. Only a dev-test
    // build (cargo feature `dev-test-daemon`) has the two default-open
    // switches; a production build refuses to start with `--unrestricted`,
    // whoever runs it, and reads `AH_DEV_MODE` as unset
    // (`server::DaemonBuild`, `server::startup_default_open`).
    let build = server::DaemonBuild::CURRENT;
    match build {
        server::DaemonBuild::Production => info!(
            operation = "daemon_build",
            build = build.as_str(),
            "Production build: no default-open mode (--unrestricted is refused, AH_DEV_MODE \
             opens nothing)"
        ),
        server::DaemonBuild::DevTest => tracing::warn!(
            operation = "daemon_build",
            build = build.as_str(),
            "Dev-test build (cargo feature dev-test-daemon): --unrestricted and AH_DEV_MODE can \
             make the validators default-open; for the checkout's test daemon only"
        ),
    }
    let unrestricted =
        server::startup_default_open(args.unrestricted, client::is_dev_mode(), &socket_path)
            .map_err(|refusal| {
                error!(
                    operation = "daemon_startup_refused",
                    build = build.as_str(),
                    reason = %refusal,
                    "Refusing to start"
                );
                anyhow!(refusal)
            })?;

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

    // Keep the PID sidecar scoped to the daemon process. The guard removes it
    // on every ordinary return path, including server and transport cleanup
    // errors that previously bypassed the unlink below `run_socket_mode`.
    let pid_file = socket_path.with_extension("pid");
    let _pid_file_guard = match PidFileGuard::create(pid_file.clone()) {
        Ok(guard) => Some(guard),
        Err(error) => {
            tracing::warn!(error = %error, path = %pid_file.display(), "Failed to write PID file");
            None
        }
    };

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

    // `unrestricted` was decided above, right after logging started.
    let daemon_state = Arc::new(DaemonState::new_with_options(
        log_level_str,
        should_log_to_file,
        log_dir_for_agentharborfs,
        args.allowed_zfs_dataset,
        args.allowed_btrfs_path,
        unrestricted,
    ));
    debug!(
        operation = "daemon_state_init",
        "Daemon state initialized successfully"
    );
    // Install handlers before either transport creates resources. If signal
    // registration itself fails, the PID guard is the only cleanup required.
    let signals = ShutdownSignals::install()?;

    if args.stdin_mode {
        info!("Running in stdin mode");
        run_stdin_mode(daemon_state.clone(), signals).await?;
    } else {
        info!(
            operation = "start_daemon",
            socket_path = %socket_path.display(),
            version = env!("CARGO_PKG_VERSION"),
            runtime_version = std::env::var("AH_RUNTIME_VERSION").unwrap_or_default(),
            idle_exit_after_secs = args.idle_exit_after.map(|period| period.as_secs()),
            replace_via = args.replace_via.as_ref().map(|path| path.display().to_string()),
            replacement_deadline_secs = args.replacement_deadline.as_secs(),
            "Running in socket mode"
        );
        run_socket_mode(
            socket_path,
            daemon_state,
            signals,
            args.idle_exit_after,
            ReplacementOptions {
                replace_via: args.replace_via,
                deadline: args.replacement_deadline,
            },
        )
        .await?;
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

/// Tell systemd the daemon is stopping on its own (idle exit), so it does not
/// count the exit as unexpected.
#[cfg(unix)]
fn notify_stopping() {
    #[cfg(target_os = "linux")]
    {
        use libsystemd::daemon::{self, NotifyState};
        let _ = daemon::notify(false, &[NotifyState::Stopping]);
    }
}

/// Parse `--idle-exit-after` and `--replacement-deadline`: whole seconds, or
/// a whole number with an `s`, `m`/`min` or `h` suffix (`600`, `600s`, `10m`,
/// `10min`, `1h`). Zero is refused: an idle period of zero would exit before
/// the first client could connect, and a deadline of zero would report every
/// deferred replacement as overdue at once.
///
/// Only the unix `Args` parser calls it; tests keep it on every platform.
#[cfg(any(unix, test))]
fn parse_idle_period(value: &str) -> std::result::Result<std::time::Duration, String> {
    let value = value.trim();
    let split = value.find(|c: char| !c.is_ascii_digit()).unwrap_or(value.len());
    let (digits, unit) = value.split_at(split);
    let amount: u64 = digits
        .parse()
        .map_err(|_| format!("'{value}' is not a duration such as 600, 600s, 10min or 1h"))?;
    let unit_secs = match unit {
        "" | "s" => 1,
        "m" | "min" => 60,
        "h" => 3600,
        other => {
            return Err(format!(
                "unknown unit '{other}' in '{value}' (use s, m, min or h)"
            ));
        }
    };
    let secs = amount.checked_mul(unit_secs).ok_or_else(|| format!("'{value}' is too long"))?;
    if secs == 0 {
        return Err("the duration must be longer than zero".to_string());
    }
    Ok(std::time::Duration::from_secs(secs))
}

#[cfg(unix)]
fn log_shutdown_signal(signal_name: &str) {
    // On Linux, capture enough process context to diagnose unexpected signal
    // routing without dumping the full process status into normal logs.
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if line.starts_with("PPid:") || line.starts_with("TracerPid:") {
                tracing::info!(
                    operation = "signal_context",
                    signal = signal_name,
                    detail = line.trim(),
                    "Process status at signal receipt"
                );
            }
        }
    }

    info!(
        operation = "shutdown",
        signal = signal_name,
        pid = std::process::id(),
        "Received {signal_name}, shutting down"
    );
}

/// Poll one long-lived operation until it completes or a shutdown signal
/// arrives. The operation future remains pinned across ignored SIGHUPs; this
/// matters for the socket listener and gives stdin identical signal semantics.
#[cfg(unix)]
async fn run_until_shutdown<F>(
    operation: F,
    signals: &mut ShutdownSignals,
    replacement: Option<&replacement::ReplacementRequest>,
) -> (Result<()>, Option<&'static str>)
where
    F: Future<Output = Result<()>>,
{
    tokio::pin!(operation);
    loop {
        tokio::select! {
            result = &mut operation => return (result, None),
            Some(()) = signals.sigint.recv() => {
                log_shutdown_signal("SIGINT");
                return (Ok(()), Some("SIGINT"));
            }
            Some(()) = signals.sigterm.recv() => {
                log_shutdown_signal("SIGTERM");
                return (Ok(()), Some("SIGTERM"));
            }
            Some(()) = signals.sighup.recv() => {
                if let Some(request) = replacement {
                    // Idle re-exec: the server loop replaces the image at its
                    // first moment without live work.
                    info!(
                        operation = "replacement_requested",
                        signal = "SIGHUP",
                        version = env!("CARGO_PKG_VERSION"),
                        pid = std::process::id(),
                        "Received SIGHUP: replacing the daemon's image once it has no live work"
                    );
                    request.request();
                } else {
                    info!(
                        operation = "signal_ignored",
                        signal = "SIGHUP",
                        pid = std::process::id(),
                        "Received SIGHUP, ignoring (daemon is a background service)"
                    );
                }
            }
        }
    }
}

/// The listener this daemon starts on: one a service manager passed
/// (systemd socket activation), one its previous image left open across an
/// idle re-exec, or none, in which case the server binds the socket itself.
#[cfg(unix)]
fn inherited_listener(
    socket_path: &Path,
    state: &Arc<DaemonState>,
) -> Option<(DaemonServer, Option<String>)> {
    if let Some(listener) = try_systemd_listener() {
        info!(operation = "systemd_activation", socket_path = %socket_path.display(), "Using systemd socket activation");
        return Some((
            DaemonServer::from_listener(listener, socket_path.to_path_buf(), state.clone()),
            None,
        ));
    }
    let fd_var = std::env::var_os(replacement::LISTEN_FD_ENV);
    let pid_var = std::env::var_os(replacement::LISTEN_PID_ENV);
    match replacement::adopt_inherited_listener(
        fd_var.as_deref(),
        pid_var.as_deref(),
        std::process::id(),
        socket_path,
    ) {
        Ok(None) => None,
        Ok(Some(fd)) => {
            let std_listener = std::os::unix::net::UnixListener::from(fd);
            let listener = std_listener
                .set_nonblocking(true)
                .and_then(|()| tokio::net::UnixListener::from_std(std_listener));
            match listener {
                Ok(listener) => {
                    let replaced = std::env::var(replacement::REPLACED_VERSION_ENV).ok();
                    Some((
                        DaemonServer::from_reexec_listener(
                            listener,
                            socket_path.to_path_buf(),
                            state.clone(),
                        ),
                        replaced,
                    ))
                }
                Err(error) => {
                    tracing::warn!(
                        operation = "reexec_intake_refused",
                        reason = %error,
                        "Cannot serve on the listener of the previous image; binding the socket"
                    );
                    None
                }
            }
        }
        Err(reason) => {
            tracing::warn!(
                operation = "reexec_intake_refused",
                reason = %reason,
                "Not adopting an inherited listener; binding the socket"
            );
            None
        }
    }
}

/// Check `--replace-via` and return the launcher idle re-exec executes, or
/// `None` (with the reason logged) when the feature stays off.
#[cfg(unix)]
fn trusted_replace_via(replace_via: Option<PathBuf>) -> Option<PathBuf> {
    let path = replace_via?;
    if !cfg!(target_os = "linux") {
        tracing::warn!(
            operation = "replace_via_disabled",
            reason = "idle re-exec is only supported on Linux",
            "Ignoring --replace-via"
        );
        return None;
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let daemon_uid = unsafe { libc::geteuid() };
    match replacement::validate_replace_via(&path, daemon_uid) {
        Ok(path) => Some(path),
        Err(reason) => {
            tracing::warn!(
                operation = "replace_via_disabled",
                reason = %reason,
                "Ignoring --replace-via: the launcher is not trusted"
            );
            None
        }
    }
}

/// Replace this process's image with `launcher` (idle re-exec), keeping
/// `listener` open for the next image. Returns only when the replacement
/// failed, handing the listener back with the reason, so the old image can
/// keep serving on it (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle
/// re-exec", "Validation and failure").
#[cfg(unix)]
fn replace_image(
    launcher: &Path,
    listener: std::os::unix::net::UnixListener,
    waited: std::time::Duration,
) -> (std::os::unix::net::UnixListener, String) {
    if let Err(reason) = replacement::probe_launcher(launcher, replacement::PROBE_TIMEOUT) {
        return (listener, reason);
    }
    let fd = listener.as_raw_fd();
    if let Err(error) = replacement::prepare_descriptors(fd) {
        let _ = replacement::restore_listener(fd);
        return (
            listener,
            format!("cannot prepare descriptors for the exec: {error}"),
        );
    }
    let previous_sighup = match replacement::ignore_sighup() {
        Ok(previous) => previous,
        Err(error) => {
            let _ = replacement::restore_listener(fd);
            return (
                listener,
                format!("cannot ignore SIGHUP for the exec: {error}"),
            );
        }
    };
    let version = env!("CARGO_PKG_VERSION");
    let runtime_version = std::env::var("AH_RUNTIME_VERSION").unwrap_or_default();
    let replaced_version = replacement::running_version();
    let environment = replacement::reexec_environment(
        std::env::vars_os(),
        fd,
        std::process::id(),
        &replaced_version,
    );
    let arguments: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    info!(
        operation = "idle_reexec",
        version,
        runtime_version = %runtime_version,
        payload_root = %std::env::var("AH_RUNTIME_ROOT").unwrap_or_default(),
        waited_secs = waited.as_secs(),
        launcher = %launcher.display(),
        "Replacing the daemon's image with the activated version"
    );
    ah_logging::flush_before_exit();
    let reason = replacement::exec_launcher(launcher, &arguments, &environment);

    // Still here: the exec failed, and this image keeps serving.
    if let Err(error) = replacement::restore_sighup(&previous_sighup) {
        tracing::error!(operation = "idle_reexec_failed", error = %error, "Cannot restore the SIGHUP handler");
    }
    if let Err(error) = replacement::restore_listener(fd) {
        tracing::error!(operation = "idle_reexec_failed", error = %error, "Cannot restore the listener's flags");
    }
    (listener, reason)
}

/// How idle re-exec is configured: `--replace-via` and
/// `--replacement-deadline`.
#[cfg(unix)]
struct ReplacementOptions {
    replace_via: Option<PathBuf>,
    deadline: std::time::Duration,
}

#[cfg(unix)]
async fn run_socket_mode(
    socket_path: PathBuf,
    state: Arc<DaemonState>,
    mut signals: ShutdownSignals,
    idle_exit_after: Option<std::time::Duration>,
    replacement_options: ReplacementOptions,
) -> Result<()> {
    debug!(operation = "server_init", socket_path = %socket_path.display(), "Initializing daemon server");

    let (server, replaced_version) = match inherited_listener(&socket_path, &state) {
        Some((server, replaced_version)) => (server, replaced_version),
        None => (DaemonServer::new(socket_path.clone(), state)?, None),
    };
    if let Some(replaced_version) = &replaced_version {
        info!(
            operation = "start_daemon",
            version = env!("CARGO_PKG_VERSION"),
            runtime_version = %std::env::var("AH_RUNTIME_VERSION").unwrap_or_default(),
            replaced_version = %replaced_version,
            "Replaced the previous image on its listening socket (idle re-exec)"
        );
    }
    // This image is the one the launcher resolved, so any replacement state
    // an earlier image kept (pending, overdue or failed) is settled: a new
    // image runs (specs/Daemon-Hot-Upgrades.md, "Deadline": the state is
    // removed once replaced).
    let status_path = replacement::status_file_for(&socket_path);
    if let Err(error) = replacement::remove_status(&status_path) {
        tracing::warn!(
            operation = "replacement_status_remove_failed",
            path = %status_path.display(),
            error = %error,
            "Cannot remove the replacement status file of an earlier image"
        );
    }
    let launcher = trusted_replace_via(replacement_options.replace_via);
    let mut server = server
        .with_idle_exit_after(idle_exit_after)
        .with_replacement(launcher.as_ref().map(|_| replacement::ReplacementRequest::new()))
        .with_replacement_reporter(replacement::ReplacementReporter::new(
            replacement_options.deadline,
            Some(status_path),
            launcher.clone(),
        ));
    let request = server.replacement_request().cloned();
    debug!(
        operation = "server_created",
        socket_path = %socket_path.display(),
        listener_origin = ?server.listener_origin(),
        idle_reexec = request.is_some(),
        "Daemon server created successfully"
    );

    notify_ready();

    debug!(
        operation = "server_run_loop_start",
        "Entering server run loop with signal handling"
    );

    let (serve_result, shutdown_signal) = loop {
        // `DaemonServer::run` takes ownership of the listener the first time
        // it is polled. Keep that one future alive across ignored SIGHUPs;
        // recreating it would drop the listener and make the next call fail
        // as uninitialized.
        let (serve_result, shutdown_signal) =
            run_until_shutdown(server.run(), &mut signals, request.as_ref()).await;
        let (Some(launcher), Some(listener)) = (&launcher, server.take_replacement_listener())
        else {
            break (serve_result, shutdown_signal);
        };
        let waited = request.as_ref().map(|request| request.waited()).unwrap_or_default();
        let (listener, reason) = replace_image(launcher, listener, waited);
        error!(
            operation = "idle_reexec_failed",
            reason = %reason,
            launcher = %launcher.display(),
            "The daemon's image was not replaced; the running version keeps serving"
        );
        server.report_replacement_failed(&reason);
        if let Some(request) = &request {
            request.clear();
        }
        let listener = listener
            .set_nonblocking(true)
            .and_then(|()| tokio::net::UnixListener::from_std(listener));
        match listener {
            Ok(listener) => server.resume_with_listener(listener),
            Err(error) => {
                break (
                    Err(anyhow!(
                        "cannot resume on the listener after a failed replacement: {error}"
                    )),
                    None,
                );
            }
        }
    };
    if server.exited_idle() {
        notify_stopping();
    }

    if let Err(error) = &serve_result {
        error!(error = %error, operation = "server_run", "Server error during execution");
    } else if shutdown_signal.is_none() {
        debug!(operation = "server_run", "Server run completed normally");
    }

    // Shutdown is unconditional: normal listener completion and serve errors
    // own the same transport/process cleanup obligations as SIGINT/SIGTERM.
    let shutdown_result = server.shutdown().await;
    if let Some(signal) = shutdown_signal {
        if shutdown_result.is_ok() {
            debug!(
                operation = "shutdown_completed",
                signal, "Graceful shutdown completed"
            );
        }
    }

    combine_results(serve_result, shutdown_result, "socket server shutdown")
}

#[cfg(unix)]
async fn run_stdin_mode(state: Arc<DaemonState>, signals: ShutdownSignals) -> Result<()> {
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
    let stdin = async_stdin()?;
    let mut stdout = tokio::io::stdout();
    let mut request_count = 0;

    let processing = async {
        loop {
            // Read [4-byte BE length][SSZ bytes]
            let mut len_buf = [0u8; 4];
            match read_exact_async_fd(&stdin, &mut len_buf).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(error.into()),
            }
            let req_len = u32::from_be_bytes(len_buf) as usize;

            let mut request_bytes = vec![0u8; req_len];
            read_exact_async_fd(&stdin, &mut request_bytes).await?;

            request_count += 1;
            debug!(operation = "stdin_request_received", request_count = %request_count, bytes_len = %req_len, "Received binary SSZ request from stdin");

            let request: Request = Request::from_ssz_bytes(&request_bytes).map_err(|error| {
                debug!(operation = "stdin_ssz_decode_error", request_count = %request_count, error = ?error, "SSZ decode error");
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("SSZ decode error: {error:?}"),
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
    };

    // Leave the reader blocked on the next frame while still responding to
    // SIGINT/SIGTERM. SIGHUP is ignored without recreating or dropping the
    // in-flight processing future.
    let mut signals = signals;
    let (processing_result, shutdown_signal) =
        run_until_shutdown(processing, &mut signals, None).await;

    state.begin_shutdown();
    // Both cleanup branches are unconditional. A failed session kill must not
    // prevent managed filesystem transports from receiving their own shutdown.
    let session_result = active_sessions.shutdown(std::time::Duration::from_secs(30)).await;
    let transport_result = state.shutdown_agentharborfs_transports().await;
    let shutdown_result = combine_results(
        session_result,
        transport_result,
        "stdin active-session and AgentHarborFS transport cleanup",
    );
    if let Some(signal) = shutdown_signal {
        if shutdown_result.is_ok() {
            debug!(
                operation = "shutdown_completed",
                signal, "Graceful stdin-mode shutdown completed"
            );
        }
    }
    combine_results(processing_result, shutdown_result, "stdin daemon shutdown")
}

/// Duplicate stdin and make the duplicate nonblocking before registering it
/// with Tokio's readiness reactor.
///
/// Tokio's portable [`tokio::io::stdin`] uses a blocking thread for regular
/// pipes. Dropping an in-flight read does not stop that thread, so runtime
/// shutdown can wait indefinitely while a parent keeps the pipe open. A Unix
/// `AsyncFd` read is cancellation-safe and lets SIGINT/SIGTERM actually finish
/// the process while stdin is idle.
#[cfg(unix)]
fn async_stdin() -> std::io::Result<tokio::io::unix::AsyncFd<OwnedFd>> {
    // SAFETY: F_DUPFD_CLOEXEC duplicates the process-owned stdin descriptor and
    // returns a new descriptor whose ownership is transferred to OwnedFd.
    let duplicated = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, 0) };
    if duplicated == -1 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `duplicated` is a newly created descriptor not owned elsewhere.
    let stdin = unsafe { OwnedFd::from_raw_fd(duplicated) };

    // SAFETY: fcntl reads and updates only the status flags of this valid fd.
    let flags = unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_GETFL) };
    if flags == -1 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the descriptor is valid and O_NONBLOCK is a supported status
    // flag for the pipe/socket inputs used by stdin mode.
    if unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(std::io::Error::last_os_error());
    }

    tokio::io::unix::AsyncFd::new(stdin)
}

#[cfg(unix)]
async fn read_exact_async_fd(
    input: &tokio::io::unix::AsyncFd<OwnedFd>,
    buffer: &mut [u8],
) -> std::io::Result<()> {
    let mut offset = 0;
    while offset < buffer.len() {
        let mut readiness = input.readable().await?;
        let read_result = readiness.try_io(|input| {
            let remaining = buffer.len() - offset;
            // SAFETY: the descriptor is valid, and the pointer addresses
            // `remaining` writable bytes in `buffer` for the duration of read.
            let read = unsafe {
                libc::read(
                    input.get_ref().as_raw_fd(),
                    buffer[offset..].as_mut_ptr().cast(),
                    remaining,
                )
            };
            if read == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(read as usize)
            }
        });

        match read_result {
            Ok(Ok(0)) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "stdin closed before the complete frame was read",
                ));
            }
            Ok(Ok(read)) => offset += read,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(Err(error)) => return Err(error),
            Err(_would_block) => {}
        }
    }
    Ok(())
}

#[cfg(unix)]
fn combine_results(primary: Result<()>, cleanup: Result<()>, context: &str) -> Result<()> {
    match (primary, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(primary_error), Err(cleanup_error)) => Err(anyhow!(
            "{context}: primary operation failed: {primary_error}; cleanup failed: {cleanup_error}"
        )),
    }
}

#[cfg(test)]
mod idle_period_tests {
    use super::parse_idle_period;
    use std::time::Duration;

    #[test]
    fn accepts_seconds_and_suffixed_periods() {
        for (text, secs) in [
            ("600", 600),
            ("600s", 600),
            ("10m", 600),
            ("10min", 600),
            ("1h", 3600),
        ] {
            assert_eq!(
                parse_idle_period(text),
                Ok(Duration::from_secs(secs)),
                "{text}"
            );
        }
    }

    #[test]
    fn refuses_zero_unknown_units_and_garbage() {
        for text in [
            "0",
            "0min",
            "10d",
            "ten",
            "",
            "m",
            "-5",
            "99999999999999999999h",
        ] {
            assert!(parse_idle_period(text).is_err(), "accepted {text:?}");
        }
    }
}
