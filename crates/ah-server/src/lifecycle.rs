// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Accept-vs-idle daemon loop and `SocketCleanup` Drop guard.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use ah_ipc::{BoxedIpcStream, IpcListener};
use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tracing::warn;

#[cfg(unix)]
use {std::os::unix::fs::MetadataExt, std::os::unix::fs::PermissionsExt};

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub idle_timeout: Duration,
}

/// Unlinks the bound socket path on drop — but only while the path still
/// names the inode this daemon bound, so an old daemon shutting down never
/// removes the socket a newer daemon has bound at the same path.
///
/// `(st_dev, st_ino)` alone does not identify a file over time: once the old
/// inode is unlinked and freed, the filesystem may hand the very same number
/// to the next file created (Linux tmpfs and ext4 routinely do so at once),
/// and the replacement then looks like the original. So the identity is
/// pinned:
///
/// * **Linux:** an `O_PATH` descriptor (which, unlike a plain `open`, works
///   on a socket) holds a reference to the bound inode for the guard's
///   lifetime. A referenced inode is never freed, so its number cannot be
///   reused, and any other file at the path has a different `(dev, ino)`.
/// * **Elsewhere** a socket cannot be opened at all. APFS allocates inode
///   numbers from a monotonically increasing object id and does not reuse
///   one promptly, and the birth time is compared as well where the
///   filesystem records it.
pub struct SocketCleanup {
    path: PathBuf,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(all(unix, not(target_os = "linux")))]
    created: Option<std::time::SystemTime>,
    /// Keeps the bound inode (and so its number) alive; see the type docs.
    #[cfg(target_os = "linux")]
    _pin: std::os::fd::OwnedFd,
}

impl SocketCleanup {
    fn for_bound_path(path: PathBuf) -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            use std::ffi::CString;
            use std::os::fd::{FromRawFd, OwnedFd};
            use std::os::unix::ffi::OsStrExt as _;

            // OpenOptions masks custom flags with !O_ACCMODE. On musl that
            // mask includes O_PATH, turning this into an ordinary socket open
            // (ENXIO). Pass the flags directly so the inode stays pinned on
            // both libcs; O_CLOEXEC must be set atomically with the open.
            let c_path = CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: c_path is a live NUL-terminated pathname. Neither flag
            // creates a file, so open requires no variadic mode argument.
            let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            if fd == -1 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: a successful open returns a fresh descriptor that we
            // exclusively own. OwnedFd closes it on every subsequent error.
            let pin = unsafe { OwnedFd::from_raw_fd(fd) };
            let metadata = std::fs::File::from(pin.try_clone()?).metadata()?;
            Ok(Self {
                path,
                dev: metadata.dev(),
                ino: metadata.ino(),
                _pin: pin,
            })
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            let metadata = std::fs::metadata(&path)?;
            Ok(Self {
                path,
                dev: metadata.dev(),
                ino: metadata.ino(),
                created: metadata.created().ok(),
            })
        }
        #[cfg(not(unix))]
        {
            Ok(Self { path })
        }
    }

    #[cfg(unix)]
    fn still_owns_path(&self) -> bool {
        std::fs::metadata(&self.path)
            .map(|metadata| {
                metadata.dev() == self.dev
                    && metadata.ino() == self.ino
                    && self.same_birth_time(&metadata)
            })
            .unwrap_or(false)
    }

    /// Where the inode is not pinned, a recorded birth time must match too.
    #[cfg(all(unix, not(target_os = "linux")))]
    fn same_birth_time(&self, metadata: &std::fs::Metadata) -> bool {
        match (self.created, metadata.created().ok()) {
            (Some(bound), Some(now)) => bound == now,
            _ => true,
        }
    }

    /// The pinned inode already makes `(dev, ino)` unambiguous.
    #[cfg(target_os = "linux")]
    fn same_birth_time(&self, _metadata: &std::fs::Metadata) -> bool {
        true
    }
}

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // A daemon that execs in place hands its sockets to the next
            // image: the path must stay (`crate::exec_handover`).
            if crate::exec_handover::endpoints_retained() {
                return;
            }
            if self.still_owns_path() {
                let _ = std::fs::remove_file(&self.path);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = &self.path;
        }
    }
}

/// Create the parent directory of a listener path.
///
/// A Windows named-pipe endpoint (`\\.\pipe\<name>`) has no filesystem parent —
/// its prefix is the NPFS device root — so it is recognised and skipped rather
/// than fed to `create_dir_all`, which would fail. See
/// [`ah_ipc::is_named_pipe_path`].
fn ensure_parent_dir(path: &std::path::Path) -> std::io::Result<()> {
    if ah_ipc::is_named_pipe_path(path) {
        return Ok(());
    }
    #[cfg(unix)]
    if path.starts_with("/dev/null") {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Boxed accept-handler trait object stored inside a [`DaemonListener`].
pub type AcceptHandler =
    Box<dyn Fn(BoxedIpcStream) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static>;

/// An [`AcceptHandler`] that is also given the kernel's account of the peer
/// ([`ah_ipc::IpcListener::accept_with_peer`]).
pub type PeerAcceptHandler = Box<
    dyn Fn(BoxedIpcStream, ah_ipc::PeerProcess) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// Per-listener configuration accepted by [`run_multi`]. Each listener
/// binds an independent platform IPC path and dispatches accepted connections
/// through `accept_handler`. The shared idle timer (carried by
/// [`run_multi`]) resets on every accepted connection across all
/// listeners.
pub struct DaemonListener {
    pub socket_path: PathBuf,
    pub accept_handler: AcceptHandler,
}

impl DaemonListener {
    pub fn new<F, Fut>(socket_path: PathBuf, handler: F) -> Self
    where
        F: Fn(BoxedIpcStream) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self {
            socket_path,
            accept_handler: Box::new(move |stream| Box::pin(handler(stream))),
        }
    }
}

pub async fn run<F, Fut>(config: DaemonConfig, accept_handler: F) -> Result<()>
where
    F: Fn(BoxedIpcStream) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = DaemonListener::new(config.socket_path, accept_handler);
    run_multi(vec![listener], config.idle_timeout).await
}

/// A single IPC listener that has been bound but is not yet accepting.
/// Returned by [`bind_paths`] alongside its [`SocketCleanup`] guard.
pub struct PreBoundListener {
    pub socket_path: PathBuf,
    pub listener: IpcListener,
}

/// Result of [`bind_paths`]: every IPC listener has been bound (so the
/// kernel will queue connections), but no handlers are attached yet and
/// no accept loop is running. Cleanup guards are owned here and unlink
/// their socket files when dropped.
///
/// This split exists so callers like the unified daemon can write their
/// PID file (or any other "the listeners are live" beacon) immediately
/// after binds succeed — closing the race where a fast observer sees
/// the PID file before [`IpcListener::bind`] has taken hold — and only
/// THEN spend time constructing expensive dependencies (e.g. the local
/// `TaskManager`) before attaching handlers and entering the accept
/// loop. The PID file therefore serves as a tight "binds done" beacon,
/// not "binds done plus everything else also wired up" — which is
/// exactly the invariant integration tests rely on.
pub struct PreBoundListeners {
    pub listeners: Vec<PreBoundListener>,
    /// Cleanup guards for the bound socket paths. Held only for their
    /// `Drop` side effect (unlink the socket file), so dead-code lint
    /// warnings against this field are silenced.
    #[allow(dead_code)]
    cleanups: Vec<SocketCleanup>,
}

impl PreBoundListeners {
    /// Take the inner [`IpcListener`]s out, leaving only the cleanup
    /// guards. The returned vec preserves input order. The cleanup
    /// guards remain owned by `self` until it is dropped, which keeps
    /// socket files alive while accepting.
    pub fn take_listeners(&mut self) -> Vec<PreBoundListener> {
        std::mem::take(&mut self.listeners)
    }
}

/// Phase 1a: pre-bind every IPC listener path synchronously, returning
/// the bound handles plus a cleanup-guard set. Returns an error if any
/// bind fails — in that case all already-bound sockets are dropped (and
/// unlinked by [`SocketCleanup`]) before the error propagates.
///
/// Caller is expected to:
/// - write a PID/discovery beacon now (binds are guaranteed live), and
/// - construct any expensive runtime state (task manager, recorder,
///   etc.), then
/// - pair each bound listener with its handler closure and call
///   [`run_bound_with_handlers`].
pub fn bind_paths(paths: Vec<PathBuf>) -> Result<PreBoundListeners> {
    bind_paths_adopting(paths, |_| None)
}

/// [`bind_paths`], except that a path for which `adopt` returns a listener
/// uses that listener (a socket passed across an in-place exec of the daemon,
/// `crate::exec_handover`) instead of unlinking the path and binding afresh,
/// so a client connecting meanwhile never finds the path missing.
pub fn bind_paths_adopting(
    paths: Vec<PathBuf>,
    mut adopt: impl FnMut(&std::path::Path) -> Option<IpcListener>,
) -> Result<PreBoundListeners> {
    if paths.is_empty() {
        anyhow::bail!("bind_paths requires at least one path");
    }

    let mut listeners: Vec<PreBoundListener> = Vec::with_capacity(paths.len());
    let mut cleanups: Vec<SocketCleanup> = Vec::with_capacity(paths.len());

    for path in paths {
        // A path that does not fit `sun_path` fails here, naming the path and
        // the limit, rather than with a bare `InvalidInput` from `bind`
        // (`specs/Auto-Daemonization.md` AD-AREQ10, AQ7 (a)). It is never
        // truncated.
        #[cfg(unix)]
        if !ah_ipc::is_named_pipe_path(&path)
            && !ah_core::task_manager_wire::unix_socket_path_fits(&path)
        {
            return Err(ah_core::task_manager_wire::unix_socket_path_too_long(&path).into());
        }
        ensure_parent_dir(&path)
            .with_context(|| format!("creating parent directory for {}", path.display()))?;
        if let Some(adopted) = adopt(&path) {
            cleanups.push(
                SocketCleanup::for_bound_path(path.clone()).with_context(|| {
                    format!("recording cleanup metadata for {}", path.display())
                })?,
            );
            listeners.push(PreBoundListener {
                socket_path: path,
                listener: adopted,
            });
            continue;
        }
        #[cfg(unix)]
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        let l = bind_ipc_listener_private(&path)
            .map_err(|err| annotate_bind_error(&path, err))
            .with_context(|| format!("binding IPC listener {}", path.display()))?;
        #[cfg(unix)]
        if let Err(err) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(&path);
            return Err(err).with_context(|| {
                format!("setting permissions on IPC listener {}", path.display())
            });
        }
        cleanups.push(
            SocketCleanup::for_bound_path(path.clone())
                .with_context(|| format!("recording cleanup metadata for {}", path.display()))?,
        );
        listeners.push(PreBoundListener {
            socket_path: path,
            listener: l,
        });
    }

    Ok(PreBoundListeners {
        listeners,
        cleanups,
    })
}

/// Bind `path` owner-only (`0600`) from the moment it is reachable, without
/// narrowing the process-wide umask around the bind (which would also narrow
/// every directory and file another thread creates meanwhile).
fn bind_ipc_listener_private(path: &std::path::Path) -> std::io::Result<IpcListener> {
    IpcListener::bind_owner_only(path)
}

/// Turn an opaque platform bind failure into an actionable one.
///
/// The Windows named-pipe transport binds with `FILE_FLAG_FIRST_PIPE_INSTANCE`,
/// which is how the daemon gets mutual exclusion for free: a second daemon
/// asking for the same endpoint is rejected instead of silently stealing it
/// (the Unix path has no equivalent — it unlinks the stale path and rebinds).
/// The rejection surfaces as a bare `ERROR_ACCESS_DENIED` / "Access is denied.
/// (os error 5)", which reads like a permissions problem and sends operators
/// down the wrong path entirely. Name the actual cause instead: some live
/// process already owns this endpoint. That most often means a daemon is
/// running whose discovery beacon (PID file) was removed or does not match, so
/// the client concluded it had to spawn a replacement.
///
/// Unix is unaffected — the annotation is Windows-only and the error value is
/// returned untouched everywhere else.
fn annotate_bind_error(path: &std::path::Path, err: std::io::Error) -> anyhow::Error {
    #[cfg(windows)]
    {
        // `PermissionDenied` is what `ERROR_ACCESS_DENIED` maps to; `AlreadyExists`
        // covers `ERROR_PIPE_BUSY`-shaped rejections from other pipe-creation paths.
        if matches!(
            err.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::AlreadyExists
        ) {
            return anyhow::Error::new(err).context(format!(
                "named pipe {} is already owned by a live process (Windows rejects a second \
                 first-instance bind); a daemon is probably still running without a matching \
                 PID file — stop it before starting another",
                ah_ipc::to_pipe_name(path)
            ));
        }
    }
    // Only the Windows branch consults the path; keep the signature uniform so
    // the call site does not need a `cfg`.
    let _ = path;
    anyhow::Error::new(err)
}

/// A bound listener paired with the handler that will dispatch its
/// accepted connections. Built by callers between [`bind_paths`] and
/// [`run_bound_with_handlers`].
pub struct BoundListenerWithHandler {
    pub socket_path: PathBuf,
    pub listener: IpcListener,
    pub accept_handler: PeerAcceptHandler,
}

impl BoundListenerWithHandler {
    pub fn new<F, Fut>(pre: PreBoundListener, handler: F) -> Self
    where
        F: Fn(BoxedIpcStream) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self::new_with_peer(pre, move |stream, _peer| handler(stream))
    }

    /// [`Self::new`] for a handler that needs to know who connected.
    pub fn new_with_peer<F, Fut>(pre: PreBoundListener, handler: F) -> Self
    where
        F: Fn(BoxedIpcStream, ah_ipc::PeerProcess) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self {
            socket_path: pre.socket_path,
            listener: pre.listener,
            accept_handler: Box::new(move |stream, peer| Box::pin(handler(stream, peer))),
        }
    }
}

/// Phase 2: run the accept loop on already-bound listeners until the
/// idle timer fires. The caller must keep the [`PreBoundListeners`]
/// alive for the duration of the call (its cleanup guards unlink the
/// socket files when dropped after this returns).
pub async fn run_bound_with_handlers(
    handlers: Vec<BoundListenerWithHandler>,
    cleanups: PreBoundListeners,
    idle_timeout: Duration,
) -> Result<()> {
    run_bound_with_handlers_inner(handlers, cleanups, Some(idle_timeout)).await
}

/// Run the accept loop until its owning task is aborted or a listener errors.
///
/// The unified daemon uses this path: its idle shutdown also has to see REST
/// requests, running sessions and fleet enrollments, none of which touch the
/// IPC sockets, so it runs its own idle watcher and records each connection as
/// activity in the handlers it passes here (Auto-Daemonization.md §_Activity
/// and idle shutdown_).
pub async fn run_bound_with_handlers_without_idle(
    handlers: Vec<BoundListenerWithHandler>,
    cleanups: PreBoundListeners,
) -> Result<()> {
    run_bound_with_handlers_inner(handlers, cleanups, None).await
}

async fn run_bound_with_handlers_inner(
    handlers: Vec<BoundListenerWithHandler>,
    cleanups: PreBoundListeners,
    idle_timeout: Option<Duration>,
) -> Result<()> {
    if handlers.is_empty() {
        anyhow::bail!("run_bound_with_handlers requires at least one listener");
    }

    let (activity_tx, mut activity_rx) = mpsc::unbounded_channel::<Result<()>>();
    let mut accept_tasks = Vec::with_capacity(handlers.len());
    for handler in handlers {
        let activity_tx = activity_tx.clone();
        let socket_path = handler.socket_path.clone();
        let mut listener = handler.listener;
        let accept_handler = std::sync::Arc::new(handler.accept_handler);
        accept_tasks.push(tokio::spawn(async move {
            loop {
                match listener.accept_with_peer().await {
                    Ok((stream, peer)) => {
                        let _ = activity_tx.send(Ok(()));
                        let accept_handler = accept_handler.clone();
                        tokio::spawn(async move {
                            (accept_handler)(stream, peer).await;
                        });
                    }
                    Err(err) => {
                        let _ = activity_tx.send(Err(err).with_context(|| {
                            format!("accepting IPC connection on {}", socket_path.display())
                        }));
                        break;
                    }
                }
            }
        }));
    }
    drop(activity_tx);

    let result: Result<()> = loop {
        if let Some(idle_timeout) = idle_timeout {
            let idle = tokio::time::sleep(idle_timeout);
            tokio::pin!(idle);
            tokio::select! {
                activity = activity_rx.recv() => {
                    match activity {
                        Some(Ok(())) => {}
                        Some(Err(err)) => break Err(err),
                        None => break Ok(()),
                    }
                }
                _ = &mut idle => {
                    warn!("daemon idle timeout reached; shutting down");
                    break Ok(());
                }
            }
        } else {
            match activity_rx.recv().await {
                Some(Ok(())) => {}
                Some(Err(err)) => break Err(err),
                None => break Ok(()),
            }
        }
    };

    for task in accept_tasks {
        task.abort();
    }

    // Cleanup guards in `cleanups` are dropped here, removing socket
    // files. Holding them until this point ensures the sockets stay on
    // disk for the entire accept window (matters for shutdown logs and
    // for clients that may still be probing).
    drop(cleanups);
    result
}

/// Backwards-compatible single-step API for callers that don't need a
/// "binds succeeded" checkpoint between bind and accept. Equivalent to
/// [`bind_paths`] + [`run_bound_with_handlers`] threaded together.
pub async fn run_multi(listeners: Vec<DaemonListener>, idle_timeout: Duration) -> Result<()> {
    if listeners.is_empty() {
        anyhow::bail!("run_multi requires at least one listener");
    }

    let paths: Vec<PathBuf> = listeners.iter().map(|l| l.socket_path.clone()).collect();
    let mut bound = bind_paths(paths)?;
    let pre_listeners = bound.take_listeners();

    let handlers: Vec<BoundListenerWithHandler> = listeners
        .into_iter()
        .zip(pre_listeners.into_iter())
        .map(|(cfg, pre)| {
            let handler = cfg.accept_handler;
            BoundListenerWithHandler {
                socket_path: pre.socket_path,
                listener: pre.listener,
                accept_handler: Box::new(move |stream, _peer| handler(stream)),
            }
        })
        .collect();

    run_bound_with_handlers(handlers, bound, idle_timeout).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// AD-AREQ10, AQ7 (a): binding a socket path that does not fit `sun_path`
    /// fails with an error naming the path and the limit, creates nothing,
    /// and never binds a truncated path.
    #[cfg(unix)]
    #[test]
    fn a_socket_path_too_long_for_sun_path_is_refused_by_name() {
        let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        let limit = ah_core::task_manager_wire::UNIX_SOCKET_PATH_SIZE;
        let long = dir.path().join("x".repeat(limit)).join("task-manager.sock");
        let error = match bind_paths(vec![long.clone()]) {
            Ok(_) => panic!("an overlong path was bound"),
            Err(error) => format!("{error:#}"),
        };
        assert!(
            error.contains(&long.display().to_string()) && error.contains(&limit.to_string()),
            "{error}"
        );
        assert!(!long.parent().unwrap().exists(), "nothing was created");
    }
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::tempdir;
    use tokio::io::AsyncWriteExt;
    use tokio::net::UnixStream as TokioUnixStream;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn idle_timeout_fires_when_no_connection() {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("idle.sock");
        let cfg = DaemonConfig {
            socket_path: sock.clone(),
            idle_timeout: Duration::from_millis(200),
        };

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_millis(800),
            run(cfg, |_stream| async move {}),
        )
        .await
        .expect("run did not return within timeout window");
        result.expect("run returned error");

        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(180),
            "elapsed {:?} should be at least the idle timeout",
            elapsed
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "elapsed {:?} should be near the idle timeout, not much longer",
            elapsed
        );
        assert!(!sock.exists(), "socket should be cleaned up on exit");
    }

    #[tokio::test]
    async fn bind_paths_creates_private_socket_path() {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("private.sock");

        let bound = bind_paths(vec![sock.clone()]).expect("bind private socket");
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket mode should be private");

        drop(bound);
        assert!(!sock.exists(), "socket should be cleaned up on drop");
    }

    #[tokio::test]
    async fn idle_timer_resets_on_accepted_connection() {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("reset.sock");
        let cfg = DaemonConfig {
            socket_path: sock.clone(),
            idle_timeout: Duration::from_millis(200),
        };

        let connect_path = sock.clone();
        let connect_count = Arc::new(AtomicUsize::new(0));
        let connect_count_handler = connect_count.clone();

        let connector = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            for _ in 0..30 {
                if connect_path.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            if let Ok(mut s) = TokioUnixStream::connect(&connect_path).await {
                let _ = s.write_all(b"x").await;
                let _ = s.shutdown().await;
            }
        });

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_millis(1500),
            run(cfg, move |_stream| {
                let counter = connect_count_handler.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            }),
        )
        .await
        .expect("run did not return within outer timeout");
        result.expect("run returned error");
        let elapsed = started.elapsed();
        let _ = connector.await;

        assert_eq!(
            connect_count.load(Ordering::SeqCst),
            1,
            "handler should have observed one connection"
        );
        assert!(
            elapsed >= Duration::from_millis(280),
            "idle timer should have been reset, elapsed {:?}",
            elapsed
        );
        assert!(
            elapsed < Duration::from_millis(600),
            "elapsed {:?} should not extend much beyond reset window",
            elapsed
        );
    }

    #[test]
    fn socket_cleanup_drops_file() {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("cleanup.sock");
        std::fs::write(&sock, b"placeholder").unwrap();
        assert!(sock.exists());
        {
            let _guard = SocketCleanup::for_bound_path(sock.clone()).unwrap();
        }
        assert!(
            !sock.exists(),
            "SocketCleanup should remove the file on drop"
        );
    }

    #[test]
    fn socket_cleanup_does_not_remove_replacement_file() {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("cleanup.sock");
        std::fs::write(&sock, b"old").unwrap();
        let guard = SocketCleanup::for_bound_path(sock.clone()).unwrap();

        std::fs::remove_file(&sock).unwrap();
        std::fs::write(&sock, b"new").unwrap();
        drop(guard);

        assert_eq!(
            std::fs::read(&sock).unwrap(),
            b"new",
            "old daemon cleanup must not unlink a newer daemon socket path"
        );
    }

    // Exercise the production guard with real Linux sockets and descriptors.
    // No syscall or filesystem is mocked: musl's OpenOptions flag masking is
    // observable only at the actual open boundary, not in a metadata fixture.
    #[cfg(target_os = "linux")]
    mod socket_cleanup_linux {
        use super::*;
        use std::io::Write as _;
        use std::os::fd::AsRawFd as _;
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::FileTypeExt as _;
        use std::os::unix::net::{UnixListener, UnixStream};

        struct TestLog {
            file: std::fs::File,
            path: PathBuf,
        }

        impl TestLog {
            fn new(name: &str) -> Self {
                // A dev shell may remove TMPDIR when it exits. Keep evidence
                // in the workspace (also retained by Nix's --keep-failed), or
                // in the test runner's explicitly retained log directory.
                let log_dir =
                    std::env::var_os("AH_TEST_LOG_DIR").map(PathBuf::from).unwrap_or_else(|| {
                        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.result/test-logs")
                    });
                std::fs::create_dir_all(&log_dir).unwrap();
                let (file, path) = tempfile::Builder::new()
                    .prefix(&format!("ah-server-{name}-"))
                    .suffix(".log")
                    .tempfile_in(log_dir)
                    .unwrap()
                    .keep()
                    .unwrap();
                Self { file, path }
            }

            fn note(&mut self, message: impl std::fmt::Display) {
                writeln!(self.file, "{message}").unwrap();
            }
        }

        impl Drop for TestLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
                    // Do not double-panic if the runner has closed stderr.
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "test log: {} ({size} bytes)",
                        self.path.display()
                    );
                }
            }
        }

        #[test]
        fn socket_cleanup_pins_real_socket_with_cloexec() {
            let mut log = TestLog::new("socket-pin");
            // Linux paths are bytes: a direct libc open must not lose them.
            // tmpfs permits arbitrary filename bytes; the user's home mount
            // may enforce UTF-8 (for example ZFS with utf8only enabled).
            let dir = tempfile::tempdir_in("/dev/shm").unwrap();
            let sock = dir.path().join(std::ffi::OsStr::from_bytes(b"daemon-\xff.sock"));
            log.note(format!("binding {}", sock.display()));
            let listener = UnixListener::bind(&sock).unwrap();
            log.note(format!("bound {}", sock.display()));
            let guard = SocketCleanup::for_bound_path(sock.clone()).unwrap();
            let fd = guard._pin.as_raw_fd();
            // SAFETY: the guard owns this live fd; both fcntl queries take no
            // third argument and do not mutate its ownership or flags.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            let descriptor_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            log.note(format!(
                "pin fd={fd}, flags={flags:#x}, fd_flags={descriptor_flags:#x}"
            ));
            assert_ne!(flags, -1);
            assert_ne!(descriptor_flags, -1);
            assert_ne!(flags & libc::O_PATH, 0, "pin must be an O_PATH descriptor");
            assert_ne!(descriptor_flags & libc::FD_CLOEXEC, 0);
            let metadata = std::fs::File::from(guard._pin.try_clone().unwrap()).metadata().unwrap();
            assert!(metadata.file_type().is_socket());
            assert_eq!((metadata.dev(), metadata.ino()), (guard.dev, guard.ino));
            assert!(guard.still_owns_path());
            drop(listener);
            drop(guard);
            assert!(!sock.exists(), "original socket must be removed on drop");
            log.note("original socket removed after listener and guard dropped");
        }

        #[test]
        fn socket_cleanup_pin_prevents_aba_and_preserves_replacement_socket() {
            let mut log = TestLog::new("socket-replacement");
            let dir = tempdir().unwrap();
            let sock = dir.path().join("daemon.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            let guard = SocketCleanup::for_bound_path(sock.clone()).unwrap();
            let original = (guard.dev, guard.ino);
            log.note(format!("original identity {original:?}"));
            drop(listener);
            std::fs::remove_file(&sock).unwrap();
            assert!(!guard.still_owns_path());

            // The guard must retain the now-unlinked inode even with no live
            // listener. Otherwise inode-number reuse can create an ABA match.
            // Do not keep a cloned fd alive across the churn: that would pin
            // the inode on the test's behalf and hide a broken guard.
            let metadata = std::fs::File::from(guard._pin.try_clone().unwrap()).metadata().unwrap();
            assert_eq!((metadata.dev(), metadata.ino()), original);
            assert_eq!(metadata.nlink(), 0);
            for generation in 0..64 {
                let replacement = UnixListener::bind(&sock).unwrap();
                let metadata = std::fs::metadata(&sock).unwrap();
                let identity = (metadata.dev(), metadata.ino());
                log.note(format!("replacement {generation}: {identity:?}"));
                assert_ne!(identity, original, "pinned inode cannot be recycled");
                assert!(!guard.still_owns_path());
                drop(replacement);
                std::fs::remove_file(&sock).unwrap();
            }
            let replacement = UnixListener::bind(&sock).unwrap();
            drop(guard);
            let _connection = UnixStream::connect(&sock)
                .expect("old guard must leave the replacement listener reachable");
            let _accepted = replacement.accept().unwrap();
            log.note("replacement accepts a real connection after original guard drops");
        }

        #[test]
        fn socket_cleanup_reports_path_open_errors() {
            let mut log = TestLog::new("socket-open-errors");
            let dir = tempdir().unwrap();
            let missing = dir.path().join("missing.sock");
            let error = SocketCleanup::for_bound_path(missing).err().unwrap();
            log.note(format!("missing path: {error}"));
            assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
            let sock = dir.path().join("daemon.sock");
            let _listener = UnixListener::bind(&sock).unwrap();
            let mut bytes = sock.as_os_str().as_bytes().to_vec();
            bytes.extend_from_slice(b"\0suffix");
            let invalid = PathBuf::from(std::ffi::OsStr::from_bytes(&bytes));
            let error = SocketCleanup::for_bound_path(invalid).err().unwrap();
            log.note(format!("embedded NUL: {error}"));
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert!(sock.exists(), "a NUL path must not open its valid prefix");
        }
    }

    /// `run_multi` accepts on multiple sockets, dispatches to the right
    /// handler, and shares one idle timer that resets on any connection.
    #[tokio::test]
    async fn run_multi_dispatches_per_listener_and_shares_idle() {
        let dir = tempdir().unwrap();
        let sock_a = dir.path().join("a.sock");
        let sock_b = dir.path().join("b.sock");

        let count_a = Arc::new(AtomicUsize::new(0));
        let count_b = Arc::new(AtomicUsize::new(0));
        let accepted_a = Arc::new(Notify::new());

        let count_a_h = count_a.clone();
        let count_b_h = count_b.clone();
        let accepted_a_h = accepted_a.clone();

        let listener_a = DaemonListener::new(sock_a.clone(), move |_stream| {
            let c = count_a_h.clone();
            let accepted = accepted_a_h.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                accepted.notify_one();
            }
        });
        let listener_b = DaemonListener::new(sock_b.clone(), move |_stream| {
            let c = count_b_h.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
            }
        });

        let connect_a = sock_a.clone();
        let connect_b = sock_b.clone();
        let wait_for_accept_a = accepted_a.clone();
        let connector = tokio::spawn(async move {
            for _ in 0..200 {
                if connect_a.exists() && connect_b.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                connect_a.exists() && connect_b.exists(),
                "daemon sockets were not created before connector timeout"
            );

            let mut s = TokioUnixStream::connect(&connect_a).await.expect("connect to listener A");
            s.write_all(b"x").await.expect("write listener A");
            s.shutdown().await.expect("shutdown listener A");

            tokio::time::timeout(Duration::from_secs(2), wait_for_accept_a.notified())
                .await
                .expect("listener A handler did not run");
            tokio::time::sleep(Duration::from_millis(100)).await;

            let mut s = TokioUnixStream::connect(&connect_b).await.expect("connect to listener B");
            s.write_all(b"y").await.expect("write listener B");
            s.shutdown().await.expect("shutdown listener B");
        });

        let started = std::time::Instant::now();
        let idle_timeout = Duration::from_millis(1000);
        let result = tokio::time::timeout(
            Duration::from_millis(4000),
            run_multi(vec![listener_a, listener_b], idle_timeout),
        )
        .await
        .expect("run_multi did not return within outer timeout");
        result.expect("run_multi returned error");
        let elapsed = started.elapsed();
        connector.await.expect("connector task panicked");

        assert_eq!(count_a.load(Ordering::SeqCst), 1);
        assert_eq!(count_b.load(Ordering::SeqCst), 1);
        assert!(
            elapsed >= idle_timeout + Duration::from_millis(50),
            "idle timer should have been reset by the second accept, elapsed {:?}",
            elapsed
        );
        assert!(!sock_a.exists());
        assert!(!sock_b.exists());
    }
}
