// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! I/O abstraction trait for command trace client.
//!
//! Unix uses Unix domain sockets. Windows uses named pipes.
//! The trait allows hook-safe implementations to bypass interposed libc calls.

use std::io::{self, Error, ErrorKind};
use std::path::Path;

#[cfg(unix)]
pub type SocketHandle = std::os::fd::RawFd;
#[cfg(windows)]
pub type SocketHandle = std::os::windows::io::RawHandle;

/// Abstraction for low-level IPC I/O operations.
pub trait SocketIO {
    fn connect(&self, path: &Path) -> io::Result<SocketHandle>;

    /// [`connect`](Self::connect) that waits at most `limit` for the
    /// recorder to take the connection. Linux makes a unix-socket `connect`
    /// wait while the listener's queue is full. An implementation whose
    /// `connect` never waits, or bounds its own wait, keeps this default.
    fn connect_within(
        &self,
        path: &Path,
        limit: Option<std::time::Duration>,
    ) -> io::Result<SocketHandle> {
        let _ = limit;
        self.connect(path)
    }

    fn write_all(&self, fd: SocketHandle, buf: &[u8]) -> io::Result<()>;

    fn read_exact(&self, fd: SocketHandle, buf: &mut [u8]) -> io::Result<()>;

    fn close(&self, fd: SocketHandle) -> io::Result<()>;

    fn set_read_timeout(&self, fd: SocketHandle, timeout: std::time::Duration) -> io::Result<()>;

    fn set_write_timeout(&self, fd: SocketHandle, timeout: std::time::Duration) -> io::Result<()>;

    /// Ask the kernel for `bytes` of send buffer on `fd`.
    ///
    /// A `CommandStart` carries the traced process's whole environment, which
    /// in a Nix development shell is about 190 KB. macOS gives a unix stream
    /// socket an 8 KiB send buffer (`net.local.stream.sendspace`), and on a
    /// unix socket it is the *sender's* buffer that bounds a write, not the
    /// reader's: with the default, one `CommandStart` becomes dozens of
    /// partial writes, each waiting for the recorder to drain the one before.
    /// Measured on macOS 15.5 against a reader that delays 1.5 s, a 187 KB
    /// write waits for all of it with the default buffer and returns in
    /// 0.0 ms with 1 MiB.
    ///
    /// That wait is what a **stalled or oversubscribed** recorder costs the
    /// traced process; it is not a per-exec saving. A traced process start
    /// costs about 2 ms at the median, and the per-exec figures once claimed
    /// for this (0.3-0.5 s, then 130 ms) were withdrawn as artifacts of a
    /// swap-thrashing host (issue #701).
    ///
    /// A send buffer is a high-water mark, not an allocation: the kernel
    /// commits only what is actually queued. Platforms with no equivalent
    /// (Windows named pipes) implement this as a no-op.
    fn set_send_buffer(&self, fd: SocketHandle, bytes: usize) -> io::Result<()>;
}

/// `SO_SNDBUF` on `fd`.
///
/// Shared by every unix [`SocketIO`]: the shim's hook-safe implementation
/// needs the same option, and `setsockopt` is not one of the interposed
/// calls, so one function serves both.
#[cfg(unix)]
pub fn request_send_buffer(fd: SocketHandle, bytes: usize) -> io::Result<()> {
    let size = libc::c_int::try_from(bytes)
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "send buffer size out of range"))?;
    // SAFETY: setsockopt reads `size` as the c_int SO_SNDBUF expects, on a
    // socket the caller owns.
    let result = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &size as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if result < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Make writes to the socket `fd` fail with `EPIPE` when its reader is gone,
/// instead of raising `SIGPIPE`, which by default ends the process. Apple
/// platforms set this on the socket; elsewhere each send asks for it
/// (`MSG_NOSIGNAL`).
///
/// The client runs inside programs it does not own, so it can neither let the
/// signal through nor change what it means to them.
#[cfg(target_vendor = "apple")]
pub fn write_without_sigpipe(fd: SocketHandle) -> io::Result<()> {
    let on: libc::c_int = 1;
    // SAFETY: setsockopt reads `on` as the c_int SO_NOSIGPIPE expects, on a
    // socket the caller owns.
    let result = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            &on as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if result < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Whether `error` means that the peer did nothing for as long as the socket's
/// timeout allows.
pub fn is_timeout(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

/// One read or write of a whole message on the non-blocking socket `fd`, which
/// may take several system calls.
///
/// All its waits together end after the socket's timeout, or never when it has
/// none. The kernel's own timeout cannot give that bound inside a program that
/// receives signals: each one starts it anew, on Linux when the call is
/// repeated after `EINTR`, and on macOS inside the kernel when the handler was
/// installed with `SA_RESTART`. `poll` ends with `EINTR` on both, whatever the
/// handler's flags.
///
/// The program may close the descriptor during a wait and get its number back
/// for a file or socket of its own. So `fd` is compared after each wait with
/// what it named before, and not touched again when that changed.
#[cfg(unix)]
pub struct BoundedTransfer {
    fd: SocketHandle,
    timeout_option: libc::c_int,
    waiting: Option<Waiting>,
}

/// Set when a [`BoundedTransfer`] waits for the first time.
#[cfg(unix)]
struct Waiting {
    deadline: Option<std::time::Instant>,
    socket: Option<crate::DescriptorIdentity>,
}

#[cfg(unix)]
impl BoundedTransfer {
    /// A read, bounded by the socket's `SO_RCVTIMEO`.
    pub fn read(fd: SocketHandle) -> Self {
        Self {
            fd,
            timeout_option: libc::SO_RCVTIMEO,
            waiting: None,
        }
    }

    /// A write, bounded by the socket's `SO_SNDTIMEO`.
    pub fn write(fd: SocketHandle) -> Self {
        Self {
            fd,
            timeout_option: libc::SO_SNDTIMEO,
            waiting: None,
        }
    }

    /// Repeat `call`, a system call on the socket, until it does something,
    /// waiting between two attempts until the socket is ready.
    pub fn step(&mut self, mut call: impl FnMut() -> isize) -> io::Result<usize> {
        let (fd, option) = (self.fd, self.timeout_option);
        let events = if option == libc::SO_RCVTIMEO {
            libc::POLLIN
        } else {
            libc::POLLOUT
        };
        loop {
            if let Ok(done) = usize::try_from(call()) {
                return Ok(done);
            }
            let error = Error::last_os_error();
            match error.kind() {
                ErrorKind::Interrupted => continue,
                ErrorKind::WouldBlock => {}
                _ => return Err(error),
            }
            let waiting = self.waiting.get_or_insert_with(|| Waiting {
                deadline: socket_timeout(fd, option).map(|limit| std::time::Instant::now() + limit),
                socket: crate::descriptor_identity(fd),
            });
            wait_until_ready(fd, events, waiting.deadline)?;
            if crate::descriptor_identity(fd) != waiting.socket {
                return Err(no_longer_ours());
            }
        }
    }
}

#[cfg(unix)]
fn no_longer_ours() -> io::Error {
    Error::new(
        ErrorKind::NotConnected,
        "the program closed or reused the connection's descriptor",
    )
}

/// Wait until `fd` is ready for `events`, has failed, or a signal arrived; an
/// error once `deadline` has passed.
#[cfg(unix)]
fn wait_until_ready(
    fd: SocketHandle,
    events: libc::c_short,
    deadline: Option<std::time::Instant>,
) -> io::Result<()> {
    let wait_ms = match deadline {
        None => -1,
        Some(deadline) => {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            // Rounded up, so that the last wait does not become a busy loop.
            libc::c_int::try_from(left.as_millis() + 1).unwrap_or(libc::c_int::MAX)
        }
    };
    let mut watched = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    // SAFETY: one live pollfd.
    if unsafe { libc::poll(&raw mut watched, 1, wait_ms) } < 0 {
        let error = Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}

/// The timeout set on `fd`, `None` when there is none.
#[cfg(unix)]
fn socket_timeout(fd: SocketHandle, option: libc::c_int) -> Option<std::time::Duration> {
    // SAFETY: getsockopt fills a zeroed timeval of the size it is told.
    let timeout = unsafe {
        let mut timeout: libc::timeval = std::mem::zeroed();
        let mut size = std::mem::size_of::<libc::timeval>() as libc::socklen_t;
        let failed = libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            (&raw mut timeout).cast(),
            &raw mut size,
        );
        if failed != 0 {
            return None;
        }
        timeout
    };
    let limit = std::time::Duration::from_secs(u64::try_from(timeout.tv_sec).ok()?)
        + std::time::Duration::from_micros(u64::try_from(timeout.tv_usec).ok()?);
    (!limit.is_zero()).then_some(limit)
}

/// Connect to the unix socket at `path`, waiting at most `limit` for room in
/// the listener's queue. The descriptor is close-on-exec and non-blocking (see
/// [`BoundedTransfer`]), and writing to it raises no `SIGPIPE` on Apple platforms
/// (see [`write_without_sigpipe`]).
#[cfg(unix)]
pub fn connect_unix(path: &Path, limit: Option<std::time::Duration>) -> io::Result<SocketHandle> {
    use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    #[cfg(target_vendor = "apple")]
    const TYPE: libc::c_int = libc::SOCK_STREAM;
    #[cfg(not(target_vendor = "apple"))]
    const TYPE: libc::c_int = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;

    let bytes = path.as_os_str().as_bytes();
    // SAFETY: an all-zero sockaddr_un is valid.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    // The last byte stays the terminating NUL.
    if bytes.contains(&0) || bytes.len() >= address.sun_path.len() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "not a usable socket path",
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    #[cfg(target_vendor = "apple")]
    {
        address.sun_len = std::mem::size_of::<libc::sockaddr_un>() as u8;
    }

    // SAFETY: creates a descriptor; no pointers involved.
    let raw = unsafe { libc::socket(libc::AF_UNIX, TYPE, 0) };
    if raw < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: just created and owned by nobody else. Closed on every error
    // below.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: sets a flag on a descriptor this function owns.
        if unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(Error::last_os_error());
        }
        write_without_sigpipe(raw)?;
    }
    // The connect itself blocks: Linux has no way to wait for room in the
    // queue of a unix socket's listener. Its timeout is one that signals
    // interrupt, so each attempt gets what is left. Apple platforms refuse the
    // connection at once instead.
    //
    // The program may close this descriptor meanwhile and reuse its number;
    // then it is the program's, and nothing here may change or close it.
    let identity = crate::descriptor_identity(raw);
    let deadline = limit.map(|limit| std::time::Instant::now() + limit);
    loop {
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left < std::time::Duration::from_micros(1) {
                // Zero would mean no timeout at all.
                return Err(ErrorKind::TimedOut.into());
            }
            set_socket_timeout(raw, libc::SO_SNDTIMEO, left)?;
        }
        // SAFETY: `address` is a live sockaddr_un of the size given.
        let result = unsafe {
            libc::connect(
                raw,
                (&raw const address).cast(),
                std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
            )
        };
        let error = Error::last_os_error();
        if crate::descriptor_identity(raw) != identity {
            let _ = socket.into_raw_fd();
            return Err(no_longer_ours());
        }
        if result == 0 {
            break;
        }
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
    if deadline.is_some() {
        set_socket_timeout(raw, libc::SO_SNDTIMEO, std::time::Duration::ZERO)?;
    }
    // SAFETY: reads and sets the flags of a descriptor this function owns.
    unsafe {
        let flags = libc::fcntl(raw, libc::F_GETFL);
        if flags < 0 || libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(socket.into_raw_fd())
}

/// Set `SO_RCVTIMEO` or `SO_SNDTIMEO` on `fd`.
#[cfg(unix)]
pub fn set_socket_timeout(
    fd: SocketHandle,
    option: libc::c_int,
    timeout: std::time::Duration,
) -> io::Result<()> {
    let timeval = libc::timeval {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    };
    // SAFETY: setsockopt reads a live timeval of the size given.
    let result = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            (&raw const timeval).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        )
    };
    if result < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Standard I/O implementation using platform-native syscalls.
pub struct StandardIO;

#[cfg(unix)]
impl SocketIO for StandardIO {
    fn connect(&self, path: &Path) -> io::Result<SocketHandle> {
        self.connect_within(path, None)
    }

    fn connect_within(
        &self,
        path: &Path,
        limit: Option<std::time::Duration>,
    ) -> io::Result<SocketHandle> {
        connect_unix(path, limit)
    }

    fn write_all(&self, fd: SocketHandle, buf: &[u8]) -> io::Result<()> {
        #[cfg(target_vendor = "apple")]
        const FLAGS: libc::c_int = 0;
        #[cfg(not(target_vendor = "apple"))]
        const FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
        let mut written = 0;
        let mut transfer = BoundedTransfer::write(fd);
        while written < buf.len() {
            let result = transfer.step(|| {
                // SAFETY: sends from a live buffer the kernel only reads.
                unsafe {
                    libc::send(
                        fd,
                        buf[written..].as_ptr() as *const libc::c_void,
                        buf.len() - written,
                        FLAGS,
                    )
                }
            })?;
            written += result;
        }
        Ok(())
    }

    fn read_exact(&self, fd: SocketHandle, buf: &mut [u8]) -> io::Result<()> {
        let mut read_bytes = 0;
        let mut transfer = BoundedTransfer::read(fd);
        while read_bytes < buf.len() {
            let result = transfer.step(|| {
                // SAFETY: reads into a live buffer of the size given.
                unsafe {
                    libc::read(
                        fd,
                        buf[read_bytes..].as_mut_ptr() as *mut libc::c_void,
                        buf.len() - read_bytes,
                    )
                }
            })?;
            if result == 0 {
                return Err(Error::new(ErrorKind::UnexpectedEof, "unexpected EOF"));
            }
            read_bytes += result;
        }
        Ok(())
    }

    fn close(&self, fd: SocketHandle) -> io::Result<()> {
        let result = unsafe { libc::close(fd) };
        if result < 0 {
            Err(Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn set_read_timeout(&self, fd: SocketHandle, timeout: std::time::Duration) -> io::Result<()> {
        set_socket_timeout(fd, libc::SO_RCVTIMEO, timeout)
    }

    fn set_write_timeout(&self, fd: SocketHandle, timeout: std::time::Duration) -> io::Result<()> {
        set_socket_timeout(fd, libc::SO_SNDTIMEO, timeout)
    }

    fn set_send_buffer(&self, fd: SocketHandle, bytes: usize) -> io::Result<()> {
        request_send_buffer(fd, bytes)
    }
}

#[cfg(windows)]
impl SocketIO for StandardIO {
    fn connect(&self, path: &Path) -> io::Result<SocketHandle> {
        use std::fs::OpenOptions;
        use std::os::windows::io::IntoRawHandle;
        use std::thread;
        use std::time::Duration;

        let pipe_name = ah_ipc::to_pipe_name(path);
        let mut last_err: Option<io::Error> = None;
        for _ in 0..100 {
            match OpenOptions::new().read(true).write(true).open(&pipe_name) {
                Ok(file) => return Ok(file.into_raw_handle()),
                Err(err) => {
                    last_err = Some(err);
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Failed to connect to named pipe {}", pipe_name),
            )
        }))
    }

    fn write_all(&self, fd: SocketHandle, buf: &[u8]) -> io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::WriteFile;

        let mut written = 0usize;
        while written < buf.len() {
            let mut n = 0u32;
            let chunk = (buf.len() - written).min(u32::MAX as usize);
            let ok = unsafe {
                WriteFile(
                    fd as _,
                    buf[written..written + chunk].as_ptr() as _,
                    chunk as u32,
                    &mut n,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(Error::last_os_error());
            }
            if n == 0 {
                return Err(Error::new(
                    ErrorKind::WriteZero,
                    "named pipe wrote zero bytes",
                ));
            }
            written += n as usize;
        }
        Ok(())
    }

    fn read_exact(&self, fd: SocketHandle, buf: &mut [u8]) -> io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::ReadFile;

        let mut read_bytes = 0usize;
        while read_bytes < buf.len() {
            let mut n = 0u32;
            let chunk = (buf.len() - read_bytes).min(u32::MAX as usize);
            let ok = unsafe {
                ReadFile(
                    fd as _,
                    buf[read_bytes..read_bytes + chunk].as_mut_ptr() as _,
                    chunk as u32,
                    &mut n,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(Error::last_os_error());
            }
            if n == 0 {
                return Err(Error::new(ErrorKind::UnexpectedEof, "unexpected EOF"));
            }
            read_bytes += n as usize;
        }
        Ok(())
    }

    fn close(&self, fd: SocketHandle) -> io::Result<()> {
        use windows_sys::Win32::Foundation::CloseHandle;
        let ok = unsafe { CloseHandle(fd as _) };
        if ok == 0 {
            Err(Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn set_read_timeout(&self, _fd: SocketHandle, _timeout: std::time::Duration) -> io::Result<()> {
        Ok(())
    }

    fn set_write_timeout(
        &self,
        _fd: SocketHandle,
        _timeout: std::time::Duration,
    ) -> io::Result<()> {
        Ok(())
    }

    /// A named pipe has no caller-settable send buffer: `WriteFile` to one is
    /// already a single call, so there is nothing here to size.
    fn set_send_buffer(&self, _fd: SocketHandle, _bytes: usize) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    const LIMIT: Duration = Duration::from_millis(500);
    /// The signals end then, and with them a wait that only they prolong.
    const SIGNALS_END: Duration = Duration::from_secs(20);

    extern "C" fn on_signal(_: libc::c_int) {}

    /// Run `wait` while a signal whose handler has `SA_RESTART` arrives on
    /// this thread every 5 ms, and require it to time out before they end.
    fn times_out_under_signals(wait: impl FnOnce() -> io::Result<()>) {
        // SAFETY: installs a handler that does nothing, for a signal nothing
        // else in this test binary uses.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            assert_eq!(
                libc::sigaction(libc::SIGUSR2, &raw const action, std::ptr::null_mut()),
                0
            );
        }
        let done = Arc::new(AtomicBool::new(false));
        let signals_done = Arc::clone(&done);
        // SAFETY: names the calling thread, which outlives the one below.
        let waiting = unsafe { libc::pthread_self() } as usize;
        let signals = std::thread::spawn(move || {
            let end = Instant::now() + SIGNALS_END;
            while !signals_done.load(Ordering::Relaxed) && Instant::now() < end {
                // SAFETY: the thread is alive until this one is joined.
                unsafe { libc::pthread_kill(waiting as libc::pthread_t, libc::SIGUSR2) };
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let start = Instant::now();
        let result = wait();
        let waited = start.elapsed();
        done.store(true, Ordering::Relaxed);
        signals.join().expect("the signalling thread");
        assert!(
            is_timeout(&result.expect_err("the wait must time out")),
            "not a timeout"
        );
        assert!(waited >= LIMIT, "gave up after {waited:?}");
        assert!(
            waited < SIGNALS_END,
            "signals prolonged the wait to {waited:?}"
        );
    }

    fn connected(name: &str) -> (std::os::unix::net::UnixListener, SocketHandle) {
        let path = std::env::temp_dir().join(format!("ah-io-{}-{name}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let fd = connect_unix(&path, Some(LIMIT)).expect("connect");
        let _ = std::fs::remove_file(&path);
        (listener, fd)
    }

    #[test]
    fn signals_do_not_prolong_a_read() {
        let (_listener, fd) = connected("read");
        StandardIO.set_read_timeout(fd, LIMIT).expect("timeout");
        times_out_under_signals(|| StandardIO.read_exact(fd, &mut [0; 4]));
        StandardIO.close(fd).expect("close");
    }

    #[test]
    fn signals_do_not_prolong_a_write() {
        let (_listener, fd) = connected("write");
        StandardIO.set_write_timeout(fd, LIMIT).expect("timeout");
        times_out_under_signals(|| StandardIO.write_all(fd, &vec![0; 16 * 1024 * 1024]));
        StandardIO.close(fd).expect("close");
    }

    fn errno_slot() -> *mut libc::c_int {
        // SAFETY: each returns this thread's slot.
        unsafe {
            #[cfg(target_os = "linux")]
            {
                libc::__errno_location()
            }
            #[cfg(target_os = "macos")]
            {
                libc::__error()
            }
        }
    }

    /// The program closes the connection's descriptor during a wait and opens a
    /// file, which gets the same number: nothing is written to it or read from
    /// it.
    #[test]
    fn a_descriptor_replaced_during_a_wait_is_left_alone() {
        use std::io::{Read as _, Seek as _, Write as _};
        use std::os::fd::AsRawFd as _;

        for writes in [true, false] {
            let (_listener, fd) = connected(if writes { "wreplaced" } else { "rreplaced" });
            let mut file = std::env::temp_dir();
            file.push(format!("ah-io-{}-{writes}-replacement", std::process::id()));
            let mut theirs = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&file)
                .expect("the program's file");
            let _ = std::fs::remove_file(&file);
            theirs.write_all(b"theirs").expect("fill the file");
            theirs.rewind().expect("rewind");
            // Long enough that the replacement comes first on a busy host.
            let limit = Duration::from_secs(5);
            StandardIO.set_read_timeout(fd, limit).expect("timeout");
            StandardIO.set_write_timeout(fd, limit).expect("timeout");

            let descriptor = theirs.as_raw_fd();
            let (tried, first_try) = std::sync::mpsc::channel();
            let program = std::thread::spawn(move || {
                first_try.recv().expect("the first attempt");
                std::thread::sleep(LIMIT);
                // SAFETY: replaces a descriptor this test owns.
                assert_eq!(unsafe { libc::dup2(descriptor, fd) }, fd);
            });
            let mut bytes = [0u8; 4096];
            let mut transfer = if writes {
                BoundedTransfer::write(fd)
            } else {
                BoundedTransfer::read(fd)
            };
            let error = loop {
                let step = transfer.step(|| {
                    // SAFETY: a live buffer of the length given.
                    let result = unsafe {
                        if writes {
                            libc::write(fd, bytes.as_ptr().cast(), bytes.len())
                        } else {
                            libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len())
                        }
                    };
                    if result < 0 {
                        let error = Error::last_os_error();
                        let _ = tried.send(());
                        // The caller reads `errno`, which the send may change.
                        // SAFETY: this thread's errno slot.
                        unsafe { *errno_slot() = error.raw_os_error().unwrap_or(0) };
                    }
                    result
                });
                if let Err(error) = step {
                    break error;
                }
            };
            program.join().expect("the program's thread");
            assert_eq!(error.kind(), ErrorKind::NotConnected, "writes: {writes}");
            assert_eq!(theirs.stream_position().expect("position"), 0);
            let mut content = String::new();
            theirs.read_to_string(&mut content).expect("read back");
            assert_eq!(content, "theirs", "writes: {writes}");
            StandardIO.close(fd).expect("close");
        }
    }

    /// Only Linux makes a `connect` wait for room in the queue.
    #[cfg(target_os = "linux")]
    #[test]
    fn signals_do_not_prolong_a_connect() {
        use std::os::fd::AsRawFd as _;
        let path = std::env::temp_dir().join(format!("ah-io-{}-connect.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        // SAFETY: shortens the queue of a listening socket this test owns.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let first = connect_unix(&path, Some(LIMIT)).expect("fill the queue");
        times_out_under_signals(|| connect_unix(&path, Some(LIMIT)).map(drop));
        StandardIO.close(first).expect("close");
        let _ = std::fs::remove_file(&path);
    }
}
