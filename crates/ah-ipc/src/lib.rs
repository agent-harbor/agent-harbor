// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform IPC transport primitives.
//!
//! Unix uses Unix domain sockets. Windows uses named pipes.

pub mod codesign;
pub mod peer;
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
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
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
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                inner: UnixListener::bind(path)?,
            })
        }
        #[cfg(windows)]
        {
            let pipe_name = to_pipe_name(path);
            let pending = create_pipe_instance(&pipe_name, true)?;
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
    /// is [`Self::bind`].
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
            let next = create_pipe_instance(&self.pipe_name, false)?;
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

pub async fn connect(path: &Path) -> io::Result<BoxedIpcStream> {
    #[cfg(unix)]
    {
        Ok(Box::new(UnixStream::connect(path).await?))
    }
    #[cfg(windows)]
    {
        let pipe_name = to_pipe_name(path);
        let mut last_err: Option<io::Error> = None;
        for _ in 0..100 {
            match ClientOptions::new().open(&pipe_name) {
                Ok(client) => return Ok(Box::new(client)),
                Err(e) => {
                    last_err = Some(e);
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Failed to connect to pipe {}", pipe_name),
            )
        }))
    }
}

/// [`connect`], refusing a listener this process must not trust (see
/// [`PeerProcess::trusted_listener`]) before anything is written to it: a
/// sandboxed process that bound the path first gets a closed connection and
/// nothing else. For clients that send the listener secrets or output, or act
/// on what it answers.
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
        connect(path).await
    }
}

#[cfg(windows)]
pub fn to_pipe_name(path: &Path) -> String {
    let raw = path.to_string_lossy().to_string();
    if raw.starts_with(r"\\.\pipe\") {
        return raw;
    }
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!(r"\\.\pipe\{}", sanitized)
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

/// One instance of the named pipe `name`, with an explicit descriptor that
/// grants SYSTEM and the user running this process all access
/// ([`UserAndSystemDescriptor`]), so the pipe's permissions never come from this process's default
/// DACL, which a sandboxing launcher or the daemon may narrow
/// (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.3.1). Processes of
/// the same user, sandboxed ones included, connect as before.
#[cfg(windows)]
fn create_pipe_instance(
    name: &str,
    first: bool,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    let security = UserAndSystemDescriptor::new()?;
    let mut attributes = security.attributes();
    // SAFETY: `attributes` points at a valid descriptor that outlives the call.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .create_with_security_attributes_raw(
                name,
                (&raw mut attributes).cast::<std::ffi::c_void>(),
            )
    }
}

/// A self-relative security descriptor owned by the user running this
/// process and granting that user and SYSTEM all access
/// (`O:<user>D:P(A;;GA;;;SY)(A;;GA;;;<user>)`), freed on drop: the explicit
/// descriptor of a named pipe (or other object) the same user's processes,
/// sandboxed ones included, must open, so its permissions never come from
/// the creating process's default DACL, which a sandboxing launcher or the
/// daemon narrows (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
/// § 5.3.1). The user is named, not the owner, so it holds when this process
/// runs elevated (whose default owner is Administrators).
#[cfg(windows)]
pub struct UserAndSystemDescriptor(windows_sys::Win32::Security::PSECURITY_DESCRIPTOR);

#[cfg(windows)]
impl UserAndSystemDescriptor {
    /// The descriptor for the user running this process.
    pub fn new() -> io::Result<Self> {
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        let user = current_user_sid_string()?;
        let sddl: Vec<u16> = format!("O:{user}D:P(A;;GA;;;SY)(A;;GA;;;{user})")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated; the descriptor is freed on drop.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }

    /// `SECURITY_ATTRIBUTES` naming this descriptor (not inheritable); valid
    /// while `self` lives.
    pub fn attributes(&self) -> windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>()
                as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

/// The string form (`S-1-…`) of the SID of the user running this process.
#[cfg(windows)]
fn current_user_sid_string() -> io::Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle of this process; `token` is closed below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut needed = 0_u32;
    // SAFETY: the documented size probe (null buffer, zero length).
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    // `u64` units keep the buffer aligned for `TOKEN_USER`.
    let mut buffer = vec![0_u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: the buffer holds at least `needed` bytes.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    // SAFETY: a handle this function opened.
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: the buffer holds an aligned `TOKEN_USER` whose SID points into
    // it; `text` is allocated by the system and freed below.
    if unsafe {
        ConvertSidToStringSidW((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `text` is a NUL-terminated string the system allocated.
    let len = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    // SAFETY: `len` UTF-16 units precede the NUL.
    let sid = String::from_utf16(unsafe { std::slice::from_raw_parts(text, len) });
    // SAFETY: allocated by `ConvertSidToStringSidW`.
    unsafe { LocalFree(text.cast()) };
    sid.map_err(|_| io::Error::other("the user SID is not UTF-16 text"))
}

#[cfg(windows)]
impl Drop for UserAndSystemDescriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor was allocated by
        // `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
        unsafe { windows_sys::Win32::Foundation::LocalFree(self.0) };
    }
}
