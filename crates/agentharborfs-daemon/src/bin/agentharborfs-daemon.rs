// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS Daemon executable — thin wrapper around the library daemon.
//!
//! Parses CLI arguments, creates the daemon instance, accepts connections,
//! and delegates all client handling (handshake + request dispatch) to
//! [`agentharborfs_daemon::handle_client_connection`].

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use tracing::{error, info};
// `warn!` is only used in the unix-side `ensure_nofile_limit` /
// `accept_loop` code paths.
#[cfg(unix)]
use tracing::warn;

#[cfg(unix)]
use std::os::unix::net::UnixListener;

use agentharborfs_daemon::AgentHarborFsDaemon;
#[cfg(any(unix, windows))]
use agentharborfs_daemon::handle_client_connection;
use ah_logging::{CliLogLevel, CliLoggingArgs};
use clap::Parser;

const COMPONENT: &str = "agentharborfs-daemon";
#[cfg(unix)]
const MIN_NOFILE_LIMIT: libc::rlim_t = 65_536;

#[derive(Parser)]
#[command(name = "agentharborfs-daemon")]
#[command(
    about = "AgentHarborFS Daemon - Production-ready filesystem daemon with interpose support"
)]
#[command(version, author, long_about = None)]
struct Cli {
    /// IPC endpoint path (Unix socket on macOS/Linux, named pipe path on Windows)
    socket_path: String,

    /// Lower directory for overlay filesystem
    #[arg(long)]
    lower_dir: Option<String>,

    /// Upper directory for overlay filesystem
    #[arg(long)]
    upper_dir: Option<String>,

    /// Work directory for overlay filesystem
    #[arg(long)]
    work_dir: Option<String>,

    /// Backstore mode for data persistence
    #[arg(long, default_value = "InMemory")]
    backstore_mode: String,

    /// Root directory for HostFs backstore mode
    #[arg(long)]
    backstore_root: Option<String>,

    /// Ownership lease of `--backstore-root` (a
    /// `agentharborfs_core::session_backstore` lease file). When given, the
    /// daemon attaches to it before touching the backstore and holds it for
    /// its whole lifetime, so a startup sweep in another process can never
    /// reclaim the backstore while this daemon still uses it — even if the
    /// process that created it has died. The daemon refuses to start if the
    /// lease cannot be attached (the backstore is being, or has been,
    /// reclaimed). See `specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md`
    /// § "Session backstore lifecycle".
    #[arg(long, requires = "backstore_root")]
    backstore_lease: Option<PathBuf>,

    /// Prefer native snapshots for HostFs backstores when the backing filesystem supports them
    #[arg(long, default_value_t = false)]
    prefer_native_snapshots: bool,

    /// Size in MB for RamDisk backstore mode
    #[arg(long, default_value = "64")]
    backstore_size_mb: u64,

    /// Owner UID for filesystem operations
    #[arg(long)]
    owner_uid: Option<u32>,

    /// Owner GID for filesystem operations
    #[arg(long)]
    owner_gid: Option<u32>,

    /// Spec §5.2 row 2 (`OverlayBackedCache`): host paths whose reads
    /// pass through to the host but whose writes copy-up into the
    /// session backstore.  Repeatable.  Matches the shim's
    /// `AGENTHARBORFS_INTERPOSE_OVERLAY` env var and the CLI's `--overlay`
    /// flag; the sandbox launcher forwards both simultaneously.
    #[arg(long = "overlay-path", value_name = "PATH")]
    overlay_paths: Vec<PathBuf>,

    /// Spec §5.2 row 5 (`Blacklisted`): host paths the session may not
    /// read or write.  Repeatable.  Matches the shim's
    /// `AGENTHARBORFS_INTERPOSE_BLACKLIST`; the daemon needs it for the
    /// targets of links in the branch, which only it resolves.
    #[arg(long = "blacklist-path", value_name = "PATH")]
    blacklist_paths: Vec<PathBuf>,

    /// Spec §5.2 row 4 (`WritableCarveout`): host paths the session may
    /// write (`--mount-rw`).  Repeatable.  Matches the shim's
    /// `AGENTHARBORFS_INTERPOSE_CARVEOUT`.
    #[arg(long = "carveout-path", value_name = "PATH")]
    carveout_paths: Vec<PathBuf>,

    /// A workspace directory the session's branch holds from its start —
    /// the session's `TMP` directory, say — made in the branch before any
    /// client connects and never on the host
    /// (`AgentHarborFsDaemon::create_branch_directories`). Repeatable;
    /// requires `--lower-dir`. The daemon refuses to start if one cannot be
    /// made.
    #[arg(long = "branch-dir", value_name = "PATH", requires = "lower_dir")]
    branch_dirs: Vec<PathBuf>,

    /// Mount the branch view of this daemon's core here (Linux; FUSE): the
    /// session's branch is served at `<PATH>/branches/<id>/`, which the
    /// sandbox binds over the workspace, so what the shim does not reach
    /// reaches the core through the mount
    /// (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § The interpose
    /// transport). Requires `--backstore-mode Persistent`.
    #[arg(long = "branch-view", value_name = "PATH")]
    branch_view: Option<PathBuf>,

    #[command(flatten)]
    logging: CliLoggingArgs,
}

#[cfg(target_os = "linux")]
static BRANCH_VIEW: Mutex<Option<agentharborfs_fuse_host::branch_view::BranchView>> =
    Mutex::new(None);

/// `SIGTERM` / `SIGINT` (how the session supervisor stops the daemon) is a
/// clean stop: a persistent store commits what changed since its last
/// commit and the branch view is unmounted, so nothing written before the
/// stop is lost (`AgentHarborFS-Persistence.md` § Transactions and
/// durability: clean shutdown commits).
#[cfg(unix)]
fn stop_cleanly_on_signal(core: Arc<agentharborfs_core::FsCore>) {
    let mut signals = match signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ]) {
        Ok(signals) => signals,
        Err(e) => {
            error!(
                component = COMPONENT,
                "Refusing to start: cannot handle SIGTERM: {e}"
            );
            exit_after_logging(1);
        }
    };
    thread::spawn(move || {
        if let Some(signal) = signals.forever().next() {
            info!(
                component = COMPONENT,
                signal, "AgentHarborFS Daemon: stopping"
            );
            #[cfg(target_os = "linux")]
            drop(BRANCH_VIEW.lock().unwrap().take());
            let code = match core.commit() {
                Ok(()) => 0,
                Err(e) => {
                    error!(component = COMPONENT, "final commit failed: {e:?}");
                    1
                }
            };
            exit_after_logging(code);
        }
    });
}

#[cfg(target_os = "linux")]
fn mount_branch_view(
    daemon: &Arc<Mutex<AgentHarborFsDaemon>>,
    mount_point: &std::path::Path,
    backstore_mode: &str,
) -> agentharborfs_fuse_host::branch_view::BranchView {
    if backstore_mode != "Persistent" {
        error!(
            component = COMPONENT,
            "Refusing to start: --branch-view requires --backstore-mode Persistent"
        );
        exit_after_logging(1);
    }
    let core = daemon.lock().unwrap().core().shared();
    let config = core.config().clone();
    match agentharborfs_fuse_host::branch_view::BranchView::mount(core, config, mount_point) {
        Ok(view) => {
            info!(
                component = COMPONENT,
                mount_point = %mount_point.display(),
                "AgentHarborFS Daemon: branch view mounted"
            );
            view
        }
        Err(e) => {
            error!(
                component = COMPONENT,
                mount_point = %mount_point.display(),
                "Refusing to start: cannot mount the branch view: {e}"
            );
            exit_after_logging(1);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn mount_branch_view(
    _daemon: &Arc<Mutex<AgentHarborFsDaemon>>,
    _mount_point: &std::path::Path,
    _backstore_mode: &str,
) {
    error!(
        component = COMPONENT,
        "Refusing to start: --branch-view is only available on Linux"
    );
    exit_after_logging(1);
}

fn main() {
    let cli = Cli::parse();

    // Initialize logging
    let _logging_guard =
        match cli
            .logging
            .init_with_default_level("agentharborfs-daemon", false, CliLogLevel::Info)
        {
            Ok(guard) => guard,
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "Failed to initialize logging: {error}");
                exit_after_logging(1);
            }
        };

    #[cfg(unix)]
    ensure_nofile_limit();

    // Parse backstore mode
    let backstore_mode = match cli.backstore_mode.as_str() {
        "InMemory" => agentharborfs_core::config::BackstoreMode::InMemory,
        "HostFs" => {
            let root = cli
                .backstore_root
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/agentharborfs-backstore"));
            agentharborfs_core::config::BackstoreMode::HostFs {
                root,
                prefer_native_snapshots: cli.prefer_native_snapshots,
            }
        }
        "Persistent" => {
            let Some(root) = cli.backstore_root.as_ref().map(PathBuf::from) else {
                error!(
                    component = COMPONENT,
                    "--backstore-mode Persistent requires --backstore-root"
                );
                exit_after_logging(1);
            };
            agentharborfs_core::config::BackstoreMode::Persistent { root }
        }
        "RamDisk" => {
            let size_mb = cli.backstore_size_mb as u32;
            agentharborfs_core::config::BackstoreMode::RamDisk { size_mb }
        }
        _ => {
            error!(
                component = COMPONENT,
                "Invalid backstore mode: {}", cli.backstore_mode
            );
            exit_after_logging(1);
        }
    };

    // Attach to the backstore's lease BEFORE anything can create or write
    // under the root: `HostFsBackstore::new` would happily recreate a
    // directory a sweep has just reclaimed. Held until the process exits.
    let _backstore_lease = match (&cli.backstore_lease, &cli.backstore_root) {
        (Some(lease), Some(root)) => {
            match agentharborfs_core::session_backstore::attach(lease, std::path::Path::new(root)) {
                Ok(attachment) => Some(attachment),
                Err(e) => {
                    error!(
                        component = COMPONENT,
                        lease = %lease.display(),
                        root = %root,
                        "Refusing to start: cannot attach to the backstore lease: {e}"
                    );
                    exit_after_logging(1);
                }
            }
        }
        _ => None,
    };

    let socket_path = cli.socket_path.clone();

    // Resolve the owner's HOME so `default_writable_carveouts()` (called
    // inside `new_with_backstore`) can derive per-user cache directories
    // (`~/.cache`, `~/.cargo`, `~/.npm`, `~/.nimble`). The daemon runs as
    // root via systemd-run with `Environment=` strictly listing PATH and
    // XDG_RUNTIME_DIR — there's no inherited HOME — so without this lookup
    // the carve-out list silently omits per-user dirs and any toolchain
    // that scribbles to its cache (nim writing
    // `$XDG_CACHE_HOME/nim/<proj>_d/`, cargo writing
    // `~/.cargo/registry/`, etc.) hits the daemon's ReadOnlyPassthrough
    // and fails with EACCES on the very first mkdir.
    #[cfg(unix)]
    if let Some(uid) = cli.owner_uid {
        if std::env::var_os("HOME").is_none() {
            if let Some(home) = lookup_home_for_uid(uid) {
                // SAFETY: set_var is safe in a single-threaded context (we're
                // pre-`new_with_backstore`, before any threads spawn).
                unsafe {
                    std::env::set_var("HOME", &home);
                }
                info!(
                    component = COMPONENT,
                    uid,
                    home = %home.display(),
                    "resolved owner HOME from /etc/passwd for writable-carveout derivation"
                );
            }
        }
    }

    // Create the daemon instance
    let daemon = match AgentHarborFsDaemon::new_with_backstore_and_policy(
        cli.lower_dir.as_ref().map(PathBuf::from),
        cli.upper_dir.as_ref().map(PathBuf::from),
        cli.work_dir.as_ref().map(PathBuf::from),
        backstore_mode,
        cli.owner_uid.zip(cli.owner_gid),
        agentharborfs_daemon::daemon::SessionPathClasses {
            overlay_paths: cli.overlay_paths.clone(),
            blacklisted_paths: cli.blacklist_paths.clone(),
            writable_carveouts: cli.carveout_paths.clone(),
        },
    ) {
        Ok(daemon) => Arc::new(Mutex::new(daemon)),
        Err(e) => {
            error!(
                component = COMPONENT,
                "Failed to create AgentHarborFS daemon: {:?}", e
            );
            exit_after_logging(1);
        }
    };

    // Scoped endpoints (`branch.endpoint`) live beside the daemon's socket,
    // in a directory only the daemon's user can enter, and go with it.
    #[cfg(unix)]
    {
        let dir = agentharborfs_daemon::daemon::scoped_endpoint_dir_for(std::path::Path::new(
            &socket_path,
        ));
        let _ = std::fs::remove_dir_all(&dir);
        daemon.lock().unwrap().set_scoped_endpoint_dir(dir);
        // Exports go beside the socket too, in the session's runtime
        // directory, never in a shared `/tmp` (audit-mgr #361).
        daemon
            .lock()
            .unwrap()
            .set_export_root(agentharborfs_daemon::export_dir::export_root_for(
                std::path::Path::new(&socket_path),
            ));
    }

    // Before the listener exists, so no client can name the workspace
    // before these are there.
    if let Err(e) = daemon.lock().unwrap().create_branch_directories(&cli.branch_dirs) {
        error!(
            component = COMPONENT,
            dirs = ?cli.branch_dirs,
            "Refusing to start: cannot make the session's branch directories: {e}"
        );
        exit_after_logging(1);
    }

    // The branch view serves the same core, so it is mounted before any
    // client can reach the daemon and lives as long as the daemon does.
    #[cfg(target_os = "linux")]
    if let Some(mount_point) = &cli.branch_view {
        let view = mount_branch_view(&daemon, mount_point, &cli.backstore_mode);
        *BRANCH_VIEW.lock().unwrap() = Some(view);
    }
    #[cfg(not(target_os = "linux"))]
    if let Some(mount_point) = &cli.branch_view {
        mount_branch_view(&daemon, mount_point, &cli.backstore_mode);
    }
    #[cfg(unix)]
    stop_cleanly_on_signal(daemon.lock().unwrap().core().shared());

    info!(
        component = COMPONENT,
        "AgentHarborFS Daemon: initialized successfully"
    );

    // Platform-specific listener setup and accept loop
    #[cfg(unix)]
    {
        // Clean up any existing socket file
        let _ = std::fs::remove_file(&socket_path);

        let listener = UnixListener::bind(&socket_path).expect("failed to bind socket");
        info!(
            component = COMPONENT,
            "AgentHarborFS Daemon: listening on {}", socket_path
        );

        accept_loop(listener.incoming(), daemon);
    }

    #[cfg(windows)]
    {
        let pipe_name = ah_ipc::to_pipe_name(std::path::Path::new(&socket_path));
        let listener = agentharborfs_daemon::named_pipe::SyncNamedPipeListener::bind(&pipe_name)
            .expect("failed to bind named pipe");
        info!(
            component = COMPONENT,
            "AgentHarborFS Daemon: listening on {}", pipe_name
        );

        accept_loop(listener.incoming(), daemon);
    }

    #[cfg(not(any(unix, windows)))]
    {
        error!(
            component = COMPONENT,
            "AgentHarborFS Daemon is not supported on this platform"
        );
        exit_after_logging(1);
    }

    info!(component = COMPONENT, "AgentHarborFS Daemon: shutting down");
}

#[cfg(unix)]
fn ensure_nofile_limit() {
    let mut limits = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limits.as_mut_ptr()) };
    if rc != 0 {
        warn!(
            component = COMPONENT,
            error = %std::io::Error::last_os_error(),
            "failed to read RLIMIT_NOFILE"
        );
        return;
    }

    let mut limits = unsafe { limits.assume_init() };
    if limits.rlim_cur >= MIN_NOFILE_LIMIT {
        return;
    }

    let target = limits.rlim_max.min(MIN_NOFILE_LIMIT);
    if target <= limits.rlim_cur {
        warn!(
            component = COMPONENT,
            current = limits.rlim_cur,
            hard = limits.rlim_max,
            target = MIN_NOFILE_LIMIT,
            "unable to raise RLIMIT_NOFILE because hard limit is not higher"
        );
        return;
    }

    let previous = limits.rlim_cur;
    limits.rlim_cur = target;
    let rc = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limits) };
    if rc == 0 {
        info!(
            component = COMPONENT,
            previous,
            current = target,
            hard = limits.rlim_max,
            "raised RLIMIT_NOFILE for concurrent AgentHarborFS clients"
        );
    } else {
        warn!(
            component = COMPONENT,
            previous,
            target,
            hard = limits.rlim_max,
            error = %std::io::Error::last_os_error(),
            "failed to raise RLIMIT_NOFILE"
        );
    }
}

/// Accept loop for Unix domain sockets.
#[cfg(unix)]
fn accept_loop(
    incoming: impl Iterator<Item = std::io::Result<std::os::unix::net::UnixStream>>,
    daemon: Arc<Mutex<AgentHarborFsDaemon>>,
) {
    for stream in incoming {
        match stream {
            Ok(stream) => {
                let daemon_clone = daemon.clone();
                thread::spawn(move || {
                    handle_client_connection(stream, daemon_clone);
                });
            }
            Err(e) => {
                if is_transient_accept_resource_exhaustion(&e) {
                    warn!(
                        component = COMPONENT,
                        error = %e,
                        "AgentHarborFS Daemon: transient accept resource exhaustion; backing off"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    continue;
                }
                error!(
                    component = COMPONENT,
                    "AgentHarborFS Daemon: accept error: {}", e
                );
                break;
            }
        }
    }
}

#[cfg(unix)]
fn is_transient_accept_resource_exhaustion(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code) if code == libc::EMFILE || code == libc::ENFILE
    )
}

/// Accept loop for Windows named pipes.
/// Resolve the home directory for `uid` from /etc/passwd. Returns `None`
/// if the user isn't in passwd or the home field is empty. Used by the
/// daemon's CLI to set `HOME` so writable-carveout derivation can find
/// per-user cache dirs (the systemd-run unit deliberately does not
/// inherit HOME).
#[cfg(unix)]
fn lookup_home_for_uid(uid: u32) -> Option<PathBuf> {
    // SAFETY: getpwuid_r is the thread-safe variant; the buffer must
    // outlive the returned pointer. We size the buffer per the sysconf
    // recommendation, falling back to a generous default.
    let bufsize = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let bufsize = if bufsize <= 0 {
        16 * 1024
    } else {
        bufsize as usize
    };
    let mut buf = vec![0u8; bufsize];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid as libc::uid_t,
            &mut pwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) };
    let dir = dir.to_string_lossy();
    if dir.is_empty() {
        None
    } else {
        Some(PathBuf::from(dir.into_owned()))
    }
}

#[cfg(windows)]
fn accept_loop(
    incoming: impl Iterator<
        Item = std::io::Result<agentharborfs_daemon::named_pipe::SyncNamedPipeStream>,
    >,
    daemon: Arc<Mutex<AgentHarborFsDaemon>>,
) {
    for stream in incoming {
        match stream {
            Ok(stream) => {
                let daemon_clone = daemon.clone();
                thread::spawn(move || {
                    handle_client_connection(stream, daemon_clone);
                });
            }
            Err(e) => {
                error!(
                    component = COMPONENT,
                    "AgentHarborFS Daemon: accept error: {}", e
                );
                break;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn accept_resource_exhaustion_is_transient() {
        assert!(is_transient_accept_resource_exhaustion(
            &std::io::Error::from_raw_os_error(libc::EMFILE)
        ));
        assert!(is_transient_accept_resource_exhaustion(
            &std::io::Error::from_raw_os_error(libc::ENFILE)
        ));
        assert!(!is_transient_accept_resource_exhaustion(
            &std::io::Error::from_raw_os_error(libc::ECONNABORTED)
        ));
    }
}

/// End the daemon with `code` once the records it logged have reached the
/// log: `std::process::exit` runs no destructors, so the logging guard's
/// queue would otherwise be dropped with them, and a refusal to start would
/// leave no reason (`issues/2026-11-21-agentharborfs-daemon-loses-its-refusal-reason-when-it-exits-at-startup.org`).
fn exit_after_logging(code: i32) -> ! {
    ah_logging::flush_before_exit();
    std::process::exit(code)
}
