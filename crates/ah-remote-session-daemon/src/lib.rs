// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor remote-session daemon.
//!
//! This crate provides the binary that the *remote* host runs during an
//! `ah task --remote` session (see `specs/SSH-Remote-Sessions.md`). It
//! bundles two services behind one process lifecycle:
//!
//! * the **FS service** — an embedded [`agentharborfs_daemon::AgentHarborFsDaemon`] that
//!   serves the FD-less *remote* interpose protocol; and
//! * the **command-exec service** — a second listener reserved for the remote
//!   PTY command-execution service (a placeholder accept loop in milestone M0;
//!   it binds a real socket and is reachable, but only logs accepted
//!   connections until M3 wires the PTY service onto it).
//!
//! Both listeners live in a per-session scratch directory created mode `0700`,
//! and each socket is created mode `0600`. The daemon prints a single
//! machine-readable "ready" line on stdout once both listeners are bound, so a
//! launcher can parse the two socket paths. On `SIGTERM`/`SIGINT`, or when the
//! idle timeout elapses with no live connection, the daemon tears down: it
//! removes the sockets and the scratch directory and reaps spawned children.
//!
//! Every accepted FS connection is subjected to a peer-credential check
//! ([`peer_uid_allowed`]): a connection whose peer uid differs from the
//! daemon's effective uid (and is not `root`) is refused before the handshake.
//!
//! Milestone scope: this is the **M0** skeleton. SSH transport (M1), end-to-end
//! FD-less FS forwarding (M2) and the real command-exec PTY service (M3) are
//! built on top of this lifecycle in later milestones.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

use anyhow::{Result, anyhow};
// Context, and all of the tracing macros, are only used from unix-side
// code paths (the daemon's `bind` / `run` / `teardown` are all
// `#[cfg(unix)]`).
#[cfg(unix)]
use anyhow::Context;
#[cfg(unix)]
use tracing::{error, info, warn};

pub mod command_exec;
pub mod inplace;

use inplace::FsBackend;
#[cfg(unix)]
use inplace::InPlaceConfig;

// Only referenced from the unix-side idle/shutdown loop diagnostics.
#[cfg(unix)]
const COMPONENT: &str = "ah-remote-session-daemon";

/// Which server backend the daemon serves the FS + command-exec services with
/// (SSH-Remote-Sessions §1.1). The **default is [`ServerMode::InPlace`]**: the
/// forwarded `FsRequest` ops and the command-exec children act directly on the
/// remote's real filesystem. [`ServerMode::AgentHarborFs`] selects the M2/M3 overlay
/// (`FsCore` + loopback-shim command-exec) and is opt-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ServerMode {
    /// Real syscalls on the real remote filesystem, rooted at `workdir` (the
    /// default; spec §1.1).
    #[default]
    InPlace,
    /// The embedded AgentHarborFS overlay (`FsCore`) — copy-on-write + snapshots —
    /// with loopback-shim command-exec (the M2/M3 path, now opt-in).
    AgentHarborFs,
}

impl ServerMode {
    /// Parse the `--mode` CLI value (`in-place` | `agentharborfs`).
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "in-place" | "inplace" => Ok(ServerMode::InPlace),
            "agentharborfs" => Ok(ServerMode::AgentHarborFs),
            other => Err(anyhow!(
                "invalid --mode {other:?}: expected `in-place` or `agentharborfs`"
            )),
        }
    }
}

/// Prefix of the machine-readable ready line emitted on stdout once both
/// listeners are bound. A launcher matches on this exact prefix.
pub const READY_LINE_PREFIX: &str = "ah-remote-session-daemon ready";

/// Configuration for a [`RemoteSessionDaemon`].
#[derive(Clone, Debug)]
pub struct RemoteSessionConfig {
    /// Path of the AgentHarborFS (filesystem) Unix socket the daemon binds.
    pub fs_socket: PathBuf,
    /// Path of the command-exec Unix socket the daemon binds. When `None`, a
    /// path is derived next to `fs_socket` inside the scratch directory.
    pub command_exec_socket: Option<PathBuf>,
    /// Optional lower directory for the embedded AgentHarborFS overlay.
    pub lower_dir: Option<PathBuf>,
    /// Optional upper directory for the embedded AgentHarborFS overlay.
    pub upper_dir: Option<PathBuf>,
    /// Optional working directory for the embedded AgentHarborFS overlay.
    pub workdir: Option<PathBuf>,
    /// Idle timeout: after this much time with no live FS or command-exec
    /// connection the daemon tears down. `None` is the low-level standalone
    /// opt-out and requires an external lifecycle supervisor; managed
    /// `ah_remote_session::RemoteSession` launches always provide a finite value.
    pub idle_timeout: Option<Duration>,
    /// Absolute path of the FS interpose shared library on the *remote* host.
    /// Remote children spawned by the command-exec service preload this shim so
    /// their file I/O interposes to the daemon's loopback FS socket (§4.6).
    /// When `None`, command-exec children run without FS interpose.
    pub fs_shim_path: Option<PathBuf>,
    /// When set, the daemon recursively removes this directory on shutdown (M7).
    /// The launcher passes the per-session scratch dir here so an ungraceful
    /// local-side death (no `RemoteSession::close`) still leaves nothing behind
    /// once the daemon idle-times-out — the deployed binary, logs, and dir are
    /// all removed, not just the sockets.
    pub cleanup_scratch_dir: Option<PathBuf>,
    /// Which server backend to serve with (SSH-Remote-Sessions §1.1). Defaults
    /// to [`ServerMode::InPlace`] (real-FS, the spec default).
    pub mode: ServerMode,
    /// In-place mode only: confine `FsRequest` path resolution under `workdir`
    /// (reject `..`/symlink escapes). Defaults to `true`; the daemon's
    /// `--unconfined` flag sets it false for trusted callers. Ignored in
    /// agentharborfs mode.
    pub confine: bool,
    /// Optional routing-witness nonce injected into EVERY command-exec child's
    /// environment as `AH_REMOTE_EXEC_NONCE=<value>`. `None` (the default and
    /// production behavior) injects nothing. A test sets a fresh random value
    /// and asserts a probed marker contains it, proving — decisively, even on a
    /// loopback where the "remote" FS is a real local directory — that the
    /// command executed THROUGH this daemon rather than coincidentally landing
    /// on a shared filesystem.
    pub command_exec_nonce: Option<String>,
}

impl Default for RemoteSessionConfig {
    fn default() -> Self {
        Self {
            fs_socket: PathBuf::new(),
            command_exec_socket: None,
            lower_dir: None,
            upper_dir: None,
            workdir: None,
            idle_timeout: None,
            fs_shim_path: None,
            cleanup_scratch_dir: None,
            mode: ServerMode::InPlace,
            confine: true,
            command_exec_nonce: None,
        }
    }
}

/// Build the machine-readable ready line for the two bound socket paths.
///
/// The format is intentionally simple and stable so a launcher can parse it
/// with a split: `"<prefix> fs=<path> command-exec=<path>"`.
pub fn format_ready_line(fs_socket: &Path, command_exec_socket: &Path) -> String {
    format!(
        "{} fs={} command-exec={}",
        READY_LINE_PREFIX,
        fs_socket.display(),
        command_exec_socket.display()
    )
}

/// Peer-credential authorization predicate.
///
/// Returns `true` when a connection whose peer uid is `peer_uid` may be served
/// by a daemon running as `daemon_uid`. The contract mirrors the precedent in
/// `ah-fs-snapshots-daemon`:
///
/// * a peer matching the daemon's own euid is always allowed;
/// * a peer authenticated as `root` (uid 0) is allowed — root could already
///   reach anything the daemon can;
/// * any other uid is refused;
/// * if the peer uid could not be determined (`None`), the connection is
///   refused, because an unverifiable peer must not be trusted on a socket that
///   is meant to be private to the session user.
pub fn peer_uid_allowed(peer_uid: Option<u32>, daemon_uid: u32) -> bool {
    match peer_uid {
        Some(uid) if uid == daemon_uid => true,
        Some(0) => true,
        Some(_) => false,
        None => false,
    }
}

/// Effective uid of the current process.
#[cfg(unix)]
pub fn current_uid() -> u32 {
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
pub fn current_uid() -> u32 {
    0
}

/// Read the peer uid of a connected Unix socket via `SO_PEERCRED` (Linux) /
/// `getpeereid` (other unices). Returns `None` if the credentials could not be
/// read, which [`peer_uid_allowed`] treats as "refuse".
#[cfg(target_os = "linux")]
fn read_peer_uid(stream: &UnixStream) -> Option<u32> {
    use nix::sys::socket::{getsockopt, sockopt};
    match getsockopt(stream, sockopt::PeerCredentials) {
        Ok(cred) => Some(cred.uid()),
        Err(err) => {
            warn!(
                component = COMPONENT,
                error = %err,
                "failed to read peer credentials via SO_PEERCRED; refusing connection"
            );
            None
        }
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_peer_uid(stream: &UnixStream) -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    let mut peer_uid: libc::uid_t = 0;
    let mut peer_gid: libc::gid_t = 0;
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut peer_uid, &mut peer_gid) };
    if rc == 0 {
        Some(peer_uid as u32)
    } else {
        warn!(
            component = COMPONENT,
            "failed to read peer credentials via getpeereid; refusing connection"
        );
        None
    }
}

/// Tracks the PIDs of live command-exec children so the daemon can guarantee no
/// orphaned remote processes survive its shutdown (SSH-Remote-Sessions M7).
///
/// PTY children are session/process-group leaders, so reaping kills the whole
/// group (the command and any grandchildren it spawned).
#[derive(Clone, Default)]
pub struct ChildRegistry {
    inner: Arc<std::sync::Mutex<std::collections::HashSet<i32>>>,
}

impl ChildRegistry {
    /// Record a live child PID.
    pub fn register(&self, pid: i32) {
        if pid > 0 {
            self.inner.lock().unwrap().insert(pid);
        }
    }

    /// Forget a child that exited on its own.
    pub fn unregister(&self, pid: i32) {
        self.inner.lock().unwrap().remove(&pid);
    }

    /// SIGKILL every still-registered child (its process group first, then the
    /// bare PID as a fallback) and clear the set. Best-effort and idempotent.
    pub fn reap_all(&self) {
        #[cfg(unix)]
        for pid in self.inner.lock().unwrap().drain() {
            // SAFETY: `kill(2)` with SIGKILL is always safe; a stale PID just
            // returns ESRCH. Negative pid targets the process group.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::kill(pid, libc::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        self.inner.lock().unwrap().clear();
    }
}

/// Shared shutdown + liveness state for the running daemon.
///
/// The daemon's `bind` / `run` are `#[cfg(unix)]` (they own Unix listeners),
/// so all of `Shared`'s state is only used from unix code paths. On Windows
/// the struct still exists so `RemoteSessionDaemon::shutdown_handle` can
/// compile a shape-compatible signature, but no state is meaningfully
/// mutated there.
struct Shared {
    /// Set when teardown has been requested (signal or idle timeout).
    shutdown: AtomicBool,
    /// Number of FS or command-exec connections currently being served.
    #[cfg_attr(not(unix), allow(dead_code))]
    active_connections: AtomicU64,
    /// Monotonic timestamp (ms since process start) of the last connection
    /// activity, used by the idle-timeout watcher.
    #[cfg_attr(not(unix), allow(dead_code))]
    last_activity_ms: AtomicU64,
    /// Live command-exec child PIDs, reaped on shutdown (M7).
    #[cfg_attr(not(unix), allow(dead_code))]
    children: ChildRegistry,
    #[cfg_attr(not(unix), allow(dead_code))]
    start: Instant,
}

impl Shared {
    #[cfg(unix)]
    fn new() -> Self {
        Self {
            shutdown: AtomicBool::new(false),
            active_connections: AtomicU64::new(0),
            last_activity_ms: AtomicU64::new(0),
            children: ChildRegistry::default(),
            start: Instant::now(),
        }
    }

    #[cfg(unix)]
    fn mark_activity(&self) {
        let elapsed = self.start.elapsed().as_millis() as u64;
        self.last_activity_ms.store(elapsed, Ordering::SeqCst);
    }

    fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    #[cfg(unix)]
    fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
}

/// A bound, runnable remote-session daemon.
///
/// Construct with [`RemoteSessionDaemon::bind`] (which binds both listeners and
/// returns the resolved socket paths), then call [`RemoteSessionDaemon::run`]
/// to serve until shutdown.
pub struct RemoteSessionDaemon {
    #[cfg(unix)]
    fs_listener: UnixListener,
    #[cfg(unix)]
    command_exec_listener: UnixListener,
    fs_socket: PathBuf,
    command_exec_socket: PathBuf,
    /// Scratch directory removed on teardown when the daemon created it.
    #[cfg_attr(not(unix), allow(dead_code))]
    owned_scratch_dir: Option<PathBuf>,
    /// Scratch dir to recursively remove on shutdown regardless of who created
    /// it (M7 ungraceful-kill cleanup).
    #[cfg_attr(not(unix), allow(dead_code))]
    cleanup_scratch_dir: Option<PathBuf>,
    /// The pluggable FS backend (in-place real-FS, or the agentharborfs overlay).
    #[cfg_attr(not(unix), allow(dead_code))]
    fs_backend: FsBackend,
    /// Which server mode is active (governs command-exec shim injection too).
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: ServerMode,
    shared: Arc<Shared>,
    #[cfg_attr(not(unix), allow(dead_code))]
    idle_timeout: Option<Duration>,
    #[cfg_attr(not(unix), allow(dead_code))]
    fs_shim_path: Option<PathBuf>,
    /// Routing-witness nonce injected into command-exec children (see
    /// [`RemoteSessionConfig::command_exec_nonce`]).
    #[cfg_attr(not(unix), allow(dead_code))]
    command_exec_nonce: Option<String>,
}

impl RemoteSessionDaemon {
    /// Bind both listeners and create the embedded AgentHarborFS daemon.
    ///
    /// The parent directory of each socket is created if needed. On unix the
    /// scratch directory is created mode `0700` and each socket mode `0600`.
    #[cfg(unix)]
    pub fn bind(config: RemoteSessionConfig) -> Result<Self> {
        let fs_socket = config.fs_socket.clone();
        let command_exec_socket = match config.command_exec_socket.clone() {
            Some(p) => p,
            None => derive_command_exec_socket(&fs_socket),
        };

        // Determine the scratch dir we own (the common parent of both sockets,
        // when they share one). We create it mode 0700 if it doesn't exist.
        let owned_scratch_dir = ensure_socket_parent(&fs_socket)?;
        ensure_socket_parent(&command_exec_socket)?;

        // Remove stale sockets before binding.
        let _ = std::fs::remove_file(&fs_socket);
        let _ = std::fs::remove_file(&command_exec_socket);

        let fs_listener = UnixListener::bind(&fs_socket)
            .with_context(|| format!("failed to bind FS socket {}", fs_socket.display()))?;
        set_socket_mode_0600(&fs_socket)?;

        let command_exec_listener =
            UnixListener::bind(&command_exec_socket).with_context(|| {
                format!(
                    "failed to bind command-exec socket {}",
                    command_exec_socket.display()
                )
            })?;
        set_socket_mode_0600(&command_exec_socket)?;

        // Build the pluggable FS backend per the selected mode (§1.1). In-place
        // (the default) serves real syscalls rooted at `--workdir`; agentharborfs
        // embeds the `FsCore` overlay (the M2/M3 path).
        let fs_backend = match config.mode {
            ServerMode::InPlace => {
                let workdir = config.workdir.clone().unwrap_or_else(|| PathBuf::from("."));
                let workdir = workdir.canonicalize().unwrap_or(workdir);
                FsBackend::InPlace(Arc::new(InPlaceConfig {
                    workdir,
                    confine: config.confine,
                }))
            }
            ServerMode::AgentHarborFs => {
                let daemon = agentharborfs_daemon::AgentHarborFsDaemon::new_with_overlay(
                    config.lower_dir.clone(),
                    config.upper_dir.clone(),
                    config.workdir.clone(),
                )
                .map_err(|e| anyhow!("failed to create embedded AgentHarborFS daemon: {:?}", e))?;
                FsBackend::AgentHarborFs(Arc::new(std::sync::Mutex::new(daemon)))
            }
        };

        Ok(Self {
            fs_listener,
            command_exec_listener,
            fs_socket,
            command_exec_socket,
            owned_scratch_dir,
            cleanup_scratch_dir: config.cleanup_scratch_dir.clone(),
            fs_backend,
            mode: config.mode,
            shared: Arc::new(Shared::new()),
            idle_timeout: config.idle_timeout,
            fs_shim_path: config.fs_shim_path,
            command_exec_nonce: config.command_exec_nonce,
        })
    }

    /// Resolved FS socket path.
    pub fn fs_socket(&self) -> &Path {
        &self.fs_socket
    }

    /// Resolved command-exec socket path.
    pub fn command_exec_socket(&self) -> &Path {
        &self.command_exec_socket
    }

    /// The machine-readable ready line for this daemon's bound sockets.
    pub fn ready_line(&self) -> String {
        format_ready_line(&self.fs_socket, &self.command_exec_socket)
    }

    /// Request shutdown (e.g. from a signal handler running on another thread).
    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Serve both listeners until shutdown is requested.
    ///
    /// This spawns one accept thread per listener and an optional idle-timeout
    /// watcher, then blocks until [`Shared::is_shutting_down`] becomes true,
    /// after which it performs teardown (removing sockets and the owned scratch
    /// directory).
    #[cfg(unix)]
    pub fn run(self) -> Result<()> {
        use std::thread;

        let RemoteSessionDaemon {
            fs_listener,
            command_exec_listener,
            fs_socket,
            command_exec_socket,
            owned_scratch_dir,
            cleanup_scratch_dir,
            fs_backend,
            mode,
            shared,
            idle_timeout,
            fs_shim_path,
            command_exec_nonce,
        } = self;

        let daemon_uid = current_uid();

        // Command-exec child wiring depends on the mode (§1.1, §4.6):
        //
        // * **in-place** (default): the command runs DIRECTLY on the real
        //   remote filesystem with NO FS-shim injection — the agent's forwarded
        //   ops and the command both hit the same real FS, so consistency is
        //   automatic. We pass an empty loopback env (no socket, no shim).
        // * **agentharborfs**: the child interposes to the daemon's loopback FS
        //   socket so it shares the `FsCore` overlay (the M2/M3 path).
        //
        // The command's cwd in in-place mode is the resolved `--workdir`.
        let (loopback, command_cwd) = match (mode, &fs_backend) {
            (ServerMode::InPlace, FsBackend::InPlace(cfg)) => (
                command_exec::LoopbackFsEnv {
                    fs_socket: None,
                    fs_shim_path: None,
                },
                Some(cfg.workdir.clone()),
            ),
            _ => (
                command_exec::LoopbackFsEnv {
                    fs_socket: Some(fs_socket.clone()),
                    fs_shim_path: fs_shim_path.clone(),
                },
                None,
            ),
        };

        // Make the listeners non-blocking so the accept loops can poll the
        // shutdown flag rather than blocking forever.
        fs_listener
            .set_nonblocking(true)
            .context("failed to set FS listener non-blocking")?;
        command_exec_listener
            .set_nonblocking(true)
            .context("failed to set command-exec listener non-blocking")?;

        // FS accept loop. The backend (in-place real-FS, or the agentharborfs
        // overlay) is selected at bind time and dispatched per connection.
        let fs_thread = {
            let shared = Arc::clone(&shared);
            let fs_backend = fs_backend.clone();
            thread::Builder::new()
                .name("rsd-fs-accept".into())
                .spawn(move || fs_accept_loop(fs_listener, fs_backend, shared, daemon_uid))
                .context("failed to spawn FS accept thread")?
        };

        // Command-exec service accept loop (M3): each accepted connection is a
        // remote PTY command-execution request.
        let cmd_thread = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("rsd-cmd-accept".into())
                .spawn(move || {
                    command_exec_accept_loop(
                        command_exec_listener,
                        shared,
                        loopback,
                        command_cwd,
                        daemon_uid,
                        command_exec_nonce,
                    )
                })
                .context("failed to spawn command-exec accept thread")?
        };

        // Idle-timeout watcher.
        let idle_thread = idle_timeout.map(|timeout| {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("rsd-idle".into())
                .spawn(move || idle_watch_loop(shared, timeout))
                .expect("failed to spawn idle watch thread")
        });

        // Block until shutdown is requested.
        while !shared.is_shutting_down() {
            std::thread::sleep(Duration::from_millis(50));
        }

        info!(component = COMPONENT, "shutdown requested; tearing down");

        // Reap any in-flight command-exec children BEFORE draining the runtime,
        // so no remote command (or its grandchildren) is orphaned by an
        // idle-timeout or signal-driven shutdown (M7).
        shared.children.reap_all();

        // Join accept threads (they observe the shutdown flag and exit).
        let _ = fs_thread.join();
        let _ = cmd_thread.join();
        if let Some(t) = idle_thread {
            let _ = t.join();
        }

        teardown(
            &fs_socket,
            &command_exec_socket,
            owned_scratch_dir.as_deref(),
            cleanup_scratch_dir.as_deref(),
        );
        Ok(())
    }
}

/// A cloneable handle that can request shutdown of a running daemon from a
/// signal handler or another thread.
#[derive(Clone)]
pub struct ShutdownHandle {
    shared: Arc<Shared>,
}

impl ShutdownHandle {
    /// Request shutdown. The running daemon notices on its next poll (the
    /// accept loops and the main wait loop poll the flag on a short interval)
    /// and tears down.
    pub fn request_shutdown(&self) {
        self.shared.request_shutdown();
    }
}

#[cfg(unix)]
fn fs_accept_loop(
    listener: UnixListener,
    fs_backend: FsBackend,
    shared: Arc<Shared>,
    daemon_uid: u32,
) {
    use std::thread;

    for stream in incoming_until_shutdown(&listener, &shared) {
        let peer_uid = read_peer_uid(&stream);
        if !peer_uid_allowed(peer_uid, daemon_uid) {
            warn!(
                component = COMPONENT,
                ?peer_uid,
                daemon_uid,
                "refusing FS connection from disallowed peer uid"
            );
            // Drop the stream — refuses the connection.
            drop(stream);
            continue;
        }

        shared.mark_activity();
        shared.active_connections.fetch_add(1, Ordering::SeqCst);

        let fs_backend = fs_backend.clone();
        let shared = Arc::clone(&shared);
        let _ = thread::Builder::new().name("rsd-fs-conn".into()).spawn(move || {
            match fs_backend {
                FsBackend::InPlace(cfg) => {
                    // In-place backend: serve FsRequest verbs with real syscalls
                    // rooted at `--workdir` (SSH-Remote-Sessions M9 / §1.1).
                    inplace::serve_inplace_fs_connection(stream, cfg);
                }
                FsBackend::AgentHarborFs(daemon) => {
                    // AgentHarborFs overlay backend: the M2/M3 `FsCore` path.
                    agentharborfs_daemon::handle_client_connection_with_options(
                        stream,
                        daemon,
                        agentharborfs_daemon::ConnectionOptions {
                            remote_mode: true,
                            ..Default::default()
                        },
                    );
                }
            }
            shared.active_connections.fetch_sub(1, Ordering::SeqCst);
            shared.mark_activity();
        });
    }
}

#[cfg(unix)]
fn command_exec_accept_loop(
    listener: UnixListener,
    shared: Arc<Shared>,
    loopback: command_exec::LoopbackFsEnv,
    command_cwd: Option<PathBuf>,
    daemon_uid: u32,
    command_exec_nonce: Option<String>,
) {
    // The command-exec service spawns PTYs and relays their events over the
    // network using the async ah-recorder backend, so each connection runs on a
    // tokio runtime owned by this accept thread.
    //
    // Cap the worker and blocking pools to a small fixed size. The default
    // multi-thread runtime spawns one worker per CPU plus a large blocking pool;
    // with one runtime *per daemon*, a host running many daemons in parallel
    // (e.g. the full agentharborfs-e2e suite under nextest) would explode the thread
    // count and exhaust system resources — which manifested as the daemon
    // tearing down a serve task before it could send its SpawnAck under heavy
    // load. A session serves only a handful of concurrent commands, so a small
    // fixed pool is ample and keeps total thread usage bounded.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(8)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            error!(component = COMPONENT, error = %e, "failed to build command-exec runtime");
            return;
        }
    };

    // Enter the runtime context for the body of the accept loop: adopting an
    // accepted std `UnixStream` into a `tokio::net::UnixStream` via `from_std`
    // registers it with the I/O reactor, which panics ("there is no reactor
    // running") unless a runtime is entered on the *current* thread. The accept
    // thread is a plain OS thread, so without this guard the `from_std` call
    // below aborts the whole accept loop and every command-exec connection is
    // dropped before the daemon can send its SpawnAck.
    let _runtime_guard = runtime.enter();

    for stream in incoming_until_shutdown(&listener, &shared) {
        let peer_uid = read_peer_uid(&stream);
        if !peer_uid_allowed(peer_uid, daemon_uid) {
            warn!(
                component = COMPONENT,
                ?peer_uid,
                daemon_uid,
                "refusing command-exec connection from disallowed peer uid"
            );
            drop(stream);
            continue;
        }

        // Convert the accepted std stream into a tokio stream for the service.
        if let Err(e) = stream.set_nonblocking(true) {
            warn!(component = COMPONENT, error = %e, "failed to set command-exec stream non-blocking");
            continue;
        }
        let tokio_stream = match tokio::net::UnixStream::from_std(stream) {
            Ok(s) => s,
            Err(e) => {
                warn!(component = COMPONENT, error = %e, "failed to adopt command-exec stream");
                continue;
            }
        };

        shared.mark_activity();
        shared.active_connections.fetch_add(1, Ordering::SeqCst);
        let shared = Arc::clone(&shared);
        let loopback = loopback.clone();
        let children = shared.children.clone();
        let command_cwd = command_cwd.clone();
        let command_exec_nonce = command_exec_nonce.clone();
        runtime.spawn(async move {
            command_exec::serve_command_exec_connection_tracked(
                tokio_stream,
                loopback,
                children,
                command_cwd,
                command_exec_nonce,
            )
            .await;
            shared.active_connections.fetch_sub(1, Ordering::SeqCst);
            shared.mark_activity();
        });
    }

    // Drain in-flight connections briefly before the runtime is dropped.
    runtime.shutdown_timeout(Duration::from_secs(2));
}

/// Iterate accepted connections on a non-blocking listener until shutdown is
/// requested, sleeping briefly when no connection is pending.
#[cfg(unix)]
fn incoming_until_shutdown<'a>(
    listener: &'a UnixListener,
    shared: &'a Arc<Shared>,
) -> impl Iterator<Item = UnixStream> + 'a {
    std::iter::from_fn(move || {
        loop {
            if shared.is_shutting_down() {
                return None;
            }
            match listener.accept() {
                Ok((stream, _addr)) => {
                    if let Err(e) = stream.set_nonblocking(false) {
                        error!(
                            component = COMPONENT,
                            error = %e,
                            "failed to restore accepted stream to blocking mode"
                        );
                        continue;
                    }
                    return Some(stream);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
                Err(e) => {
                    error!(component = COMPONENT, error = %e, "accept error");
                    return None;
                }
            }
        }
    })
}

#[cfg(unix)]
fn idle_watch_loop(shared: Arc<Shared>, timeout: Duration) {
    let timeout_ms = timeout.as_millis() as u64;
    // Seed the activity clock so a daemon that never receives a connection
    // still tears down after the idle timeout.
    shared.mark_activity();
    loop {
        if shared.is_shutting_down() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
        if shared.active_connections.load(Ordering::SeqCst) > 0 {
            continue;
        }
        let now_ms = shared.start.elapsed().as_millis() as u64;
        let last = shared.last_activity_ms.load(Ordering::SeqCst);
        if now_ms.saturating_sub(last) >= timeout_ms {
            info!(
                component = COMPONENT,
                idle_ms = now_ms.saturating_sub(last),
                "idle timeout elapsed; requesting shutdown"
            );
            shared.request_shutdown();
            return;
        }
    }
}

/// Remove the sockets and, when we created it, the scratch directory.
///
/// Called from `RemoteSessionDaemon::run`, which is `#[cfg(unix)]`.
#[cfg(unix)]
fn teardown(
    fs_socket: &Path,
    command_exec_socket: &Path,
    owned_scratch_dir: Option<&Path>,
    cleanup_scratch_dir: Option<&Path>,
) {
    let _ = std::fs::remove_file(fs_socket);
    let _ = std::fs::remove_file(command_exec_socket);
    if let Some(dir) = cleanup_scratch_dir {
        // The launcher explicitly handed us this per-session scratch dir to own,
        // so remove it recursively (deployed binary, logs, sockets, and all) —
        // this is what guarantees nothing lingers after an ungraceful local-side
        // death where `RemoteSession::close` never ran (M7).
        let _ = std::fs::remove_dir_all(dir);
    } else if let Some(dir) = owned_scratch_dir {
        // Only remove the directory if it is now empty (best-effort): we never
        // recursively delete a directory we did not create from scratch.
        let _ = std::fs::remove_dir(dir);
    }
    info!(component = COMPONENT, "teardown complete");
}

/// Derive a command-exec socket path adjacent to the FS socket.
/// Derive the command-exec socket path from a given FS socket path.
///
/// Only called from unix-side code (`RemoteSessionDaemon::bind`) and from
/// unit tests, so gate accordingly to avoid `dead_code` on the Windows lib
/// build (which has no `bind`).
#[cfg(any(unix, test))]
fn derive_command_exec_socket(fs_socket: &Path) -> PathBuf {
    let parent = fs_socket.parent().unwrap_or_else(|| Path::new("."));
    parent.join("command-exec.sock")
}

/// Ensure the parent directory of a socket exists. Returns `Some(parent)` when
/// this call created the directory (so the caller can clean it up on teardown),
/// `None` when it already existed.
#[cfg(unix)]
fn ensure_socket_parent(socket: &Path) -> Result<Option<PathBuf>> {
    let parent = match socket.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => return Ok(None),
    };
    if parent.exists() {
        return Ok(None);
    }
    std::fs::create_dir_all(&parent)
        .with_context(|| format!("failed to create scratch dir {}", parent.display()))?;
    // Restrict the scratch dir to the owner (0700).
    let perms = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(&parent, perms)
        .with_context(|| format!("failed to chmod scratch dir {}", parent.display()))?;
    Ok(Some(parent))
}

/// Set a Unix socket file to mode `0600`.
#[cfg(unix)]
fn set_socket_mode_0600(socket: &Path) -> Result<()> {
    let perms = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(socket, perms)
        .with_context(|| format!("failed to chmod socket {} to 0600", socket.display()))
}

/// Print the ready line to the given writer and flush.
pub fn print_ready_line(mut out: impl Write, line: &str) -> std::io::Result<()> {
    writeln!(out, "{}", line)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// @tag ah-remote-session-daemon ssh-remote-sessions m0
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn peer_uid_allowed_admits_same_uid_and_root_refuses_others() {
        let daemon_uid = 1000;
        assert!(
            peer_uid_allowed(Some(1000), daemon_uid),
            "same uid admitted"
        );
        assert!(peer_uid_allowed(Some(0), daemon_uid), "root admitted");
        assert!(
            !peer_uid_allowed(Some(1001), daemon_uid),
            "other uid refused"
        );
        assert!(
            !peer_uid_allowed(None, daemon_uid),
            "unverifiable peer refused"
        );
    }

    /// @tag ah-remote-session-daemon ssh-remote-sessions m0
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn ready_line_round_trips_both_paths() {
        let line = format_ready_line(Path::new("/tmp/fs.sock"), Path::new("/tmp/cmd.sock"));
        assert!(line.starts_with(READY_LINE_PREFIX));
        assert!(line.contains("fs=/tmp/fs.sock"));
        assert!(line.contains("command-exec=/tmp/cmd.sock"));
    }

    /// @tag ah-remote-session-daemon ssh-remote-sessions m0
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn derive_command_exec_socket_sits_beside_fs_socket() {
        let derived = derive_command_exec_socket(Path::new("/run/session/fs.sock"));
        assert_eq!(derived, PathBuf::from("/run/session/command-exec.sock"));
    }

    /// @tag ah-remote-session-daemon ssh-remote-sessions m2
    /// @spec specs/SSH-Remote-Sessions.md
    #[cfg(unix)]
    #[test]
    fn agentharborfs_remote_socket_accepts_stat_then_fsrequest() {
        use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
        use agentharborfs_proto::Response;
        use agentharborfs_proto::messages::{FsRequest, FsResponse};

        let scratch = tempfile::tempdir().expect("scratch");
        let fs_socket = scratch.path().join("fs.sock");
        let command_exec_socket = scratch.path().join("command-exec.sock");
        let workdir = scratch.path().join("ws");
        std::fs::create_dir(&workdir).expect("workdir");

        let daemon = RemoteSessionDaemon::bind(RemoteSessionConfig {
            fs_socket: fs_socket.clone(),
            command_exec_socket: Some(command_exec_socket),
            lower_dir: Some(workdir.clone()),
            upper_dir: None,
            workdir: Some(workdir.clone()),
            idle_timeout: None,
            fs_shim_path: None,
            cleanup_scratch_dir: None,
            mode: ServerMode::AgentHarborFs,
            confine: true,
            command_exec_nonce: None,
        })
        .expect("bind remote-session daemon");
        let shutdown = daemon.shutdown_handle();
        let server = std::thread::spawn(move || daemon.run().expect("daemon run"));

        let config = ClientConfig::builder("remote-session-socket-test", env!("CARGO_PKG_VERSION"))
            .feature("remote")
            .read_timeout(Duration::from_secs(5))
            .write_timeout(Duration::from_secs(5))
            .build()
            .expect("client config");
        let mut client = AgentHarborFsClient::connect(&fs_socket, &config).expect("connect");
        assert_eq!(
            std::str::from_utf8(client.handshake_ack()).unwrap(),
            "OK remote fdless command-exec\n"
        );

        let file_path = workdir.join("socket.txt").to_string_lossy().to_string();
        match client
            .send_request(agentharborfs_proto::Request::stat(file_path.clone()))
            .expect("stat request")
        {
            Response::Stat(_) | Response::Error(_) => {}
            other => panic!("expected Stat/Error response, got {other:?}"),
        }
        let response = client
            .send_request(agentharborfs_proto::Request::fs(FsRequest::create(
                file_path, true, true,
            )))
            .expect("FsRequest create");
        match response {
            Response::Fs(FsResponse::Handle(handle)) => assert_ne!(handle.handle, 0),
            other => panic!("expected Fs Handle response, got {other:?}"),
        }

        drop(client);
        shutdown.request_shutdown();
        server.join().expect("server join");
    }
}
