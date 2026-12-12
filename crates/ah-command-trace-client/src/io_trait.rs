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

/// Standard I/O implementation using platform-native syscalls.
pub struct StandardIO;

/// Keep writes on the trace connection `fd` from raising `SIGPIPE` on macOS,
/// where a socket option does what Linux's `MSG_NOSIGNAL` send flag does.
///
/// The client runs inside the traced program (the shim), whose `SIGPIPE`
/// disposition is the program's own: a recorder that exits must not end the
/// program through the client's connection to it
/// (`specs/Clickable-Identifiers.md` § "When tracing fails"). Linux has no
/// socket option for this, so its writes pass `MSG_NOSIGNAL` instead.
#[cfg(unix)]
pub fn suppress_sigpipe(fd: SocketHandle) -> io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let on: libc::c_int = 1;
        // SAFETY: setsockopt on a descriptor the caller owns, with a local
        // option value.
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
            return Err(Error::last_os_error());
        }
    }
    let _ = fd;
    Ok(())
}

/// Write part of `buf` to the trace connection `fd` without raising
/// `SIGPIPE` when its peer is gone: the write then fails with `EPIPE`
/// instead (see [`suppress_sigpipe`]).
#[cfg(unix)]
fn write_without_sigpipe(fd: SocketHandle, buf: &[u8]) -> isize {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: a live buffer the kernel only reads.
        unsafe {
            libc::send(
                fd,
                buf.as_ptr() as *const libc::c_void,
                buf.len(),
                libc::MSG_NOSIGNAL,
            )
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        // SAFETY: as above; the connection carries `SO_NOSIGPIPE`.
        unsafe { libc::write(fd, buf.as_ptr() as *const libc::c_void, buf.len()) }
    }
}

#[cfg(unix)]
impl SocketIO for StandardIO {
    fn connect(&self, path: &Path) -> io::Result<SocketHandle> {
        use std::os::unix::net::UnixStream;
        let stream = UnixStream::connect(path)?;
        use std::os::unix::io::IntoRawFd;
        let fd = stream.into_raw_fd();
        if let Err(error) = suppress_sigpipe(fd) {
            // SAFETY: closes the descriptor this call opened.
            unsafe { libc::close(fd) };
            return Err(error);
        }
        Ok(fd)
    }

    fn write_all(&self, fd: SocketHandle, buf: &[u8]) -> io::Result<()> {
        let mut written = 0;
        while written < buf.len() {
            let result = write_without_sigpipe(fd, &buf[written..]);
            if result < 0 {
                return Err(Error::last_os_error());
            }
            written += result as usize;
        }
        Ok(())
    }

    fn read_exact(&self, fd: SocketHandle, buf: &mut [u8]) -> io::Result<()> {
        let mut read_bytes = 0;
        while read_bytes < buf.len() {
            let result = unsafe {
                libc::read(
                    fd,
                    buf[read_bytes..].as_mut_ptr() as *mut libc::c_void,
                    buf.len() - read_bytes,
                )
            };
            if result < 0 {
                return Err(Error::last_os_error());
            }
            if result == 0 {
                return Err(Error::new(ErrorKind::UnexpectedEof, "unexpected EOF"));
            }
            read_bytes += result as usize;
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
        let timeval = libc::timeval {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_usec: timeout.subsec_micros() as libc::suseconds_t,
        };
        let result = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &timeval as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            )
        };
        if result < 0 {
            Err(Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn set_write_timeout(&self, fd: SocketHandle, timeout: std::time::Duration) -> io::Result<()> {
        let timeval = libc::timeval {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_usec: timeout.subsec_micros() as libc::suseconds_t,
        };
        let result = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_SNDTIMEO,
                &timeval as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            )
        };
        if result < 0 {
            Err(Error::last_os_error())
        } else {
            Ok(())
        }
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
