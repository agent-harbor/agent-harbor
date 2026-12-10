// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform IPC transport primitives.
//!
//! Unix uses Unix domain sockets. Windows uses named pipes.

pub mod codesign;
pub mod peer;
pub mod pipe_security;
pub mod readiness;
pub use peer::{
    CodeSignatureAttestation, PeerProcess, SandboxAttestation, this_process_sandbox_attestation,
};
pub use readiness::{
    ReadinessChannel, ReadinessError, ReadinessNotifier, ReadinessWaiter, ReadyProbe,
};

use std::io;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(windows)]
use pipe_security::WindowsPipeOs;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeServer;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

pub trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T> IpcStream for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

pub type BoxedIpcStream = Box<dyn IpcStream>;

pub struct IpcListener {
    #[cfg(unix)]
    inner: UnixListener,
    #[cfg(windows)]
    pipe_name: String,
    /// The instance currently waiting for a client to connect.
    #[cfg(windows)]
    pending: NamedPipeServer,
    // NOTE: We intentionally do NOT pre-create spare pipe instances.
    // A newly-created `NamedPipeServer` can accept client connections
    // immediately (before `connect()` is called on it), which means
    // spares "steal" clients from the `pending` instance and `accept()`
    // never sees those connections.  The client-side `connect()` function
    // already retries on ERROR_PIPE_BUSY, so the brief window between
    // accept iterations is handled gracefully.
}

impl IpcListener {
    /// Listen at `path`: a Unix-domain socket there, or on Windows the named
    /// pipe of this user for it ([`pipe_security::endpoint_pipe_name`]).
    ///
    /// On Windows every instance is created owner-only (a protected DACL
    /// that allows this user and LocalSystem alone, remote clients
    /// rejected), and the first one creates the name: when another process
    /// already holds it, which may be a squatter, this fails and nothing else
    /// is tried ([`pipe_security::create_owner_only_pipe`]).
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                inner: UnixListener::bind(path)?,
            })
        }
        #[cfg(windows)]
        {
            let pipe_name = pipe_security::endpoint_pipe_name(&WindowsPipeOs, path)?;
            let pending = pipe_security::create_owner_only_pipe(&WindowsPipeOs, &pipe_name, true)?;
            Ok(Self { pipe_name, pending })
        }
    }

    /// [`Self::bind`], with the Unix socket file owner-only (`0600`) from the
    /// moment it is reachable at `path`, without touching the process umask.
    ///
    /// `bind(2)` creates the socket file with `0777 & !umask`, and `umask` is
    /// process-wide: narrowing it around the bind also narrows every
    /// directory and file any other thread creates meanwhile (a directory
    /// born `0600` that its owner cannot enter). Instead the socket is bound
    /// inside a fresh `0700` staging directory beside `path` — nobody else can
    /// reach it there, whatever its mode — restricted to `0600`, and only then
    /// hard-linked onto `path` (same directory, so same filesystem). A
    /// listening socket follows its inode, so connections through `path`
    /// reach this listener. Like `bind`, it fails with
    /// [`io::ErrorKind::AddrInUse`] when `path` already exists. On Windows it
    /// is [`Self::bind`], whose pipes are owner-only already.
    pub fn bind_owner_only(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                inner: bind_unix_owner_only(path)?,
            })
        }
        #[cfg(windows)]
        {
            Self::bind(path)
        }
    }

    /// A listener over an already bound and listening Unix socket, such as
    /// one passed across an in-place exec of the daemon
    /// (`ah_server::exec_handover`). The socket is switched to non-blocking.
    ///
    /// # Errors
    /// The socket cannot be registered with the runtime.
    #[cfg(unix)]
    pub fn from_std_unix(listener: std::os::unix::net::UnixListener) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        Ok(Self {
            inner: UnixListener::from_std(listener)?,
        })
    }

    pub async fn accept(&mut self) -> io::Result<BoxedIpcStream> {
        Ok(self.accept_with_peer().await?.0)
    }

    /// [`Self::accept`], together with the kernel's account of the peer (see
    /// [`PeerProcess`]).
    pub async fn accept_with_peer(&mut self) -> io::Result<(BoxedIpcStream, PeerProcess)> {
        #[cfg(unix)]
        {
            let (stream, _addr) = self.inner.accept().await?;
            let peer = PeerProcess::of_unix_stream(&stream);
            Ok((Box::new(stream), peer))
        }
        #[cfg(windows)]
        {
            self.pending.connect().await?;
            // Each later instance gets the same owner-only descriptor; only
            // the first one created the name.
            let next =
                pipe_security::create_owner_only_pipe(&WindowsPipeOs, &self.pipe_name, false)?;
            let connected = std::mem::replace(&mut self.pending, next);
            Ok((Box::new(connected), PeerProcess::unknown()))
        }
    }
}

/// The listening socket's descriptor, so the daemon can keep it across an
/// in-place exec (`ah_server::exec_handover::register_listener`).
#[cfg(unix)]
impl std::os::fd::AsFd for IpcListener {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.inner.as_fd()
    }
}

/// A private staging directory for [`IpcListener::bind_owner_only`]; it and
/// the staged socket name are removed when it drops (the socket itself lives
/// on under its final name).
#[cfg(unix)]
struct OwnerOnlyStaging {
    dir: PathBuf,
    socket: PathBuf,
}

#[cfg(unix)]
impl OwnerOnlyStaging {
    /// Create a fresh `0700` directory in `parent`. `mkdir` fails on any
    /// existing entry (and never follows a symlink there), so a name another
    /// process planted is skipped, never reused. The name is kept no longer
    /// than `final_name` allows, so the staged socket path is not longer than
    /// the final one and still fits `sun_path`.
    fn create(parent: &Path, final_name_len: usize) -> io::Result<Self> {
        use std::hash::BuildHasher;
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
        // `.<random>/s` adds `random + 3` bytes; keep that within the final
        // name's length while it allows at least 4 random characters.
        let random_len = final_name_len.saturating_sub(3).clamp(4, 10);
        let state = std::collections::hash_map::RandomState::new();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        for attempt in 0u32..64 {
            let mut name = String::with_capacity(random_len + 1);
            name.push('.');
            for index in 0..random_len {
                let bits = state.hash_one((std::process::id(), nanos, attempt, index));
                name.push(ALPHABET[(bits % ALPHABET.len() as u64) as usize] as char);
            }
            let dir = parent.join(name);
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    let staging = Self {
                        socket: dir.join("s"),
                        dir,
                    };
                    // The umask can only have removed bits; give the owner
                    // back what `bind` needs. Group and other stay empty.
                    std::fs::set_permissions(&staging.dir, std::fs::Permissions::from_mode(0o700))?;
                    return Ok(staging);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "could not create a private staging directory for a socket in {}",
                parent.display()
            ),
        ))
    }
}

#[cfg(unix)]
impl Drop for OwnerOnlyStaging {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

#[cfg(unix)]
fn bind_unix_owner_only(path: &Path) -> io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;

    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("socket path {} names no file", path.display()),
        )
    })?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    // `bind` refuses an existing path; fail the same way before staging.
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(address_in_use(path));
    }
    let staging = OwnerOnlyStaging::create(parent, file_name.len())?;
    let listener = UnixListener::bind(&staging.socket)?;
    std::fs::set_permissions(&staging.socket, std::fs::Permissions::from_mode(0o600))?;
    // `link(2)`, unlike `rename(2)`, never replaces an entry that appeared at
    // `path` meanwhile.
    match std::fs::hard_link(&staging.socket, path) {
        Ok(()) => Ok(listener),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(address_in_use(path)),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn address_in_use(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AddrInUse,
        format!("{} already exists", path.display()),
    )
}

/// Connect to the listener at `path` (on Windows, this user's pipe for it),
/// retrying a missing or busy pipe on Windows. Nothing is checked about the
/// listener: a client that sends it anything it must not see, or acts on
/// what it answers, uses [`connect_trusted`].
pub async fn connect(path: &Path) -> io::Result<BoxedIpcStream> {
    #[cfg(unix)]
    {
        Ok(Box::new(UnixStream::connect(path).await?))
    }
    #[cfg(windows)]
    {
        let client = pipe_security::connect_endpoint(&WindowsPipeOs, path, false).await?;
        Ok(Box::new(client))
    }
}

/// [`connect`], refusing a listener this process must not trust before
/// anything is written to it. For clients that send the listener secrets or
/// output, or act on what it answers.
///
/// - **Unix**: the kernel's account of the listener must pass
///   [`PeerProcess::trusted_listener`]: it runs as this process's user
///   (`SO_PEERCRED` / `getpeereid`), and not inside a sandbox below this
///   process, so a sandboxed process that bound the path first gets a closed
///   connection and nothing else.
/// - **Windows**: the process serving the pipe must run as this process's
///   user ([`pipe_security::verify_pipe_server`]:
///   `GetNamedPipeServerProcessId`, then that process's token), so another
///   account that created the pipe name first gets nothing.
pub async fn connect_trusted(path: &Path) -> io::Result<BoxedIpcStream> {
    #[cfg(unix)]
    {
        let stream = UnixStream::connect(path).await?;
        if let Err(reason) = PeerProcess::of_unix_stream(&stream).trusted_listener() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("refusing the listener at {}: {reason}", path.display()),
            ));
        }
        Ok(Box::new(stream))
    }
    #[cfg(windows)]
    {
        let client = pipe_security::connect_endpoint(&WindowsPipeOs, path, true).await?;
        Ok(Box::new(client))
    }
}

/// [`connect`], refusing a listener that does not run as this process's user
/// before anything is written to it: the check every client of an Agent
/// Harbor endpoint runs, so another account that created the socket or the
/// pipe name first receives nothing. Unlike [`connect_trusted`] it does not
/// ask whether the listener runs in a sandbox.
///
/// - **Unix**: the listener's uid, as the kernel reports it (`SO_PEERCRED`,
///   `getpeereid`; [`PeerProcess::check_same_user`]).
/// - **Windows**: the user of the process serving the pipe
///   ([`pipe_security::verify_pipe_server`]).
pub async fn connect_same_user(path: &Path) -> io::Result<BoxedIpcStream> {
    #[cfg(unix)]
    {
        connect_same_user_as(path, PeerProcess::effective_uid()).await
    }
    #[cfg(windows)]
    {
        let client = pipe_security::connect_endpoint(&WindowsPipeOs, path, true).await?;
        Ok(Box::new(client))
    }
}

/// [`connect_same_user`] for a process whose uid is `own_uid`.
#[cfg(unix)]
async fn connect_same_user_as(path: &Path, own_uid: u32) -> io::Result<BoxedIpcStream> {
    let stream = UnixStream::connect(path).await?;
    if let Err(reason) = PeerProcess::of_unix_stream(&stream).check_same_user_as(own_uid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing the listener at {}: {reason}", path.display()),
        ));
    }
    Ok(Box::new(stream))
}

/// The named pipe ah-ipc serves and connects to for `path` on Windows: a
/// literal `\\.\pipe\` name as it is, else the path's text, sanitized, with
/// this user's SID ([`pipe_security::endpoint_pipe_name`]), so the endpoints
/// of two accounts never share a name.
///
/// For code that opens such a pipe without [`connect`] or reports its name.
/// Should this process's SID be unreadable (it never is in practice), the
/// name has no SID; [`IpcListener::bind`] and [`connect`] fail then instead.
#[cfg(windows)]
pub fn to_pipe_name(path: &Path) -> String {
    pipe_security::endpoint_pipe_name(&WindowsPipeOs, path).unwrap_or_else(|_| {
        let raw = path.to_string_lossy();
        if raw.starts_with(pipe_security::PIPE_PREFIX) {
            raw.into_owned()
        } else {
            format!(
                "{}{}",
                pipe_security::PIPE_PREFIX,
                pipe_security::sanitize_pipe_component(&raw)
            )
        }
    })
}

#[cfg(not(windows))]
pub fn to_pipe_name(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

pub fn is_named_pipe_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with(r"\\.\pipe\")
}

pub fn normalize_ipc_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(to_pipe_name(path))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// The peer-uid check every client runs before it sends
/// ([`connect_same_user`]): a listener of another uid gets nothing, one of
/// this user is connected to.
#[cfg(all(test, unix))]
mod same_user_connect_tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    /// A socket another account put where this user's clients connect (a
    /// swapped socket in a shared directory) is refused before anything is
    /// written to it. Through the peer-cred fake: the listener is this very
    /// process, and the client takes its own uid to be another one, so what
    /// the kernel reports for the listener (`SO_PEERCRED`, `getpeereid`) is
    /// a uid that is not the client's.
    #[tokio::test]
    async fn a_listener_of_another_uid_is_refused_before_anything_is_sent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("swapped.sock");
        let listener = UnixListener::bind(&path).expect("bind");
        let received = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).await.expect("read");
            bytes
        });

        let listener_uid = PeerProcess::effective_uid();
        let client_uid = listener_uid ^ 1;
        let error = match connect_same_user_as(&path, client_uid).await {
            Ok(_) => panic!("a listener of uid {listener_uid} was trusted by uid {client_uid}"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        let message = error.to_string();
        assert!(
            message.contains("refusing the listener")
                && message.contains(&format!("uid {listener_uid}")),
            "the refusal names the listener's uid: {message}"
        );
        assert!(
            received.await.expect("listener task").is_empty(),
            "nothing reaches a listener of another uid"
        );
    }

    /// The same, against a real second account: a child of this process
    /// that became `nobody` listens at the path, and [`connect_same_user`]
    /// (and [`connect_trusted`]) refuse it and send it nothing. Taking another
    /// uid needs root; without it the helper must say so (and the fake above
    /// is the evidence).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_socket_swapped_in_by_another_account_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        // A shared, sticky directory, like /tmp: the other account may
        // create its socket there.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o1777))
            .expect("chmod 1777");
        let path = dir.path().join("daemon.sock");
        if PeerProcess::effective_uid() != 0 {
            let refused = peer::other_user_peer::listen(&path, peer::other_user_peer::NOBODY, b"")
                .map(drop)
                .expect_err("listening as another uid needs root");
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");
            return;
        }
        let mut squatter = peer::other_user_peer::listen(
            &path,
            peer::other_user_peer::NOBODY,
            b"a forged answer\n",
        )
        .expect("listen as nobody");

        let error = match connect_same_user(&path).await {
            Ok(_) => panic!("a listener of uid 65534 was trusted"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(
            error.to_string().contains("uid 65534"),
            "the refusal names the other account's uid: {error}"
        );
        let refused_trusted = connect_trusted(&path).await;
        assert!(
            refused_trusted.is_err(),
            "connect_trusted refuses it too: the same check"
        );
        let received = squatter.read_until_closed().expect("squatter output");
        assert!(
            received.is_empty(),
            "nothing reaches the other account: {received:?}"
        );
    }

    /// The control: a listener of this user is connected to, and what the
    /// client writes reaches it.
    #[tokio::test]
    async fn a_listener_of_this_user_is_connected_to() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("own.sock");
        let mut listener = IpcListener::bind_owner_only(&path).expect("bind");
        let received = tokio::spawn(async move {
            let mut stream = listener.accept().await.expect("accept");
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).await.expect("read");
            bytes
        });
        let mut stream = connect_same_user(&path).await.expect("this user's listener");
        stream.write_all(b"hello").await.expect("write");
        stream.shutdown().await.expect("shutdown");
        drop(stream);
        assert_eq!(received.await.expect("listener task"), b"hello");
    }
}

#[cfg(all(test, unix))]
mod owner_only_bind_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).expect("stat").permissions().mode() & 0o7777
    }

    /// The socket is owner-only at its final path, accepts connections made
    /// through that path, and leaves no staging entry behind.
    #[tokio::test]
    async fn owner_only_socket_is_0600_and_serves_its_final_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.sock");
        let mut listener = IpcListener::bind_owner_only(&path).expect("bind");

        let meta = std::fs::symlink_metadata(&path).expect("stat socket");
        assert!(std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type()));
        assert_eq!(mode(&path), 0o600, "the socket must be owner-only");
        assert_eq!(meta.nlink(), 1, "the staged name must be gone");
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("session.sock")]);

        let client = tokio::spawn({
            let path = path.clone();
            async move {
                let mut stream = connect(&path).await.expect("connect");
                stream.write_all(b"ping").await.expect("write");
            }
        });
        let mut accepted = listener.accept().await.expect("accept");
        let mut buf = [0u8; 4];
        accepted.read_exact(&mut buf).await.expect("read");
        assert_eq!(&buf, b"ping");
        client.await.expect("client");
    }

    /// Like `bind`, an existing entry at the path is refused, not replaced.
    #[tokio::test]
    async fn owner_only_bind_refuses_an_existing_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("taken.sock");
        std::fs::write(&path, b"keep").expect("write");
        let err = IpcListener::bind_owner_only(&path).err().expect("bind must fail");
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        assert_eq!(std::fs::read(&path).expect("read"), b"keep");
        assert_eq!(std::fs::read_dir(dir.path()).expect("read dir").count(), 1);
    }

    /// Binding owner-only sockets must not change the mode of directories
    /// other threads create meanwhile (a process-wide umask would: a
    /// directory born `0600` cannot be entered by its owner).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owner_only_bind_leaves_concurrent_mkdir_modes_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let reference = dir.path().join("reference");
        std::fs::create_dir(&reference).expect("reference dir");
        let expected = mode(&reference);
        assert_ne!(expected & 0o100, 0, "the reference dir must be enterable");

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let maker = std::thread::spawn({
            let root = dir.path().join("made");
            let stop = stop.clone();
            move || {
                std::fs::create_dir(&root).expect("made root");
                let mut bad = Vec::new();
                let mut index = 0u32;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) || index < 200 {
                    let made = root.join(index.to_string());
                    std::fs::create_dir(&made).expect("mkdir");
                    let got = std::fs::metadata(&made).expect("stat").permissions().mode() & 0o7777;
                    if got != expected {
                        bad.push((made, got));
                    }
                    index += 1;
                }
                bad
            }
        });
        let sockets = dir.path().join("sockets");
        std::fs::create_dir(&sockets).expect("sockets dir");
        for index in 0..200 {
            let path = sockets.join(format!("socket-{index}.sock"));
            let _listener = IpcListener::bind_owner_only(&path).expect("bind");
            assert_eq!(mode(&path), 0o600);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let bad = maker.join().expect("mkdir thread");
        assert!(
            bad.is_empty(),
            "directories created during the binds got the wrong mode (expected {expected:o}): {bad:?}"
        );
    }
}
