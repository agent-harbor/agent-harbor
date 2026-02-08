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

    fn set_write_timeout(
        &self,
        fd: SocketHandle,
        timeout: std::time::Duration,
    ) -> io::Result<()>;
}

/// Standard I/O implementation using platform-native syscalls.
pub struct StandardIO;

#[cfg(unix)]
impl SocketIO for StandardIO {
    fn connect(&self, path: &Path) -> io::Result<SocketHandle> {
        use std::os::unix::net::UnixStream;
        let stream = UnixStream::connect(path)?;
        use std::os::unix::io::IntoRawFd;
        Ok(stream.into_raw_fd())
    }

    fn write_all(&self, fd: SocketHandle, buf: &[u8]) -> io::Result<()> {
        let mut written = 0;
        while written < buf.len() {
            let result = unsafe {
                libc::write(
                    fd,
                    buf[written..].as_ptr() as *const libc::c_void,
                    buf.len() - written,
                )
            };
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

    fn set_write_timeout(
        &self,
        fd: SocketHandle,
        timeout: std::time::Duration,
    ) -> io::Result<()> {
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
                return Err(Error::new(ErrorKind::WriteZero, "named pipe wrote zero bytes"));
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

    fn set_read_timeout(
        &self,
        _fd: SocketHandle,
        _timeout: std::time::Duration,
    ) -> io::Result<()> {
        Ok(())
    }

    fn set_write_timeout(
        &self,
        _fd: SocketHandle,
        _timeout: std::time::Duration,
    ) -> io::Result<()> {
        Ok(())
    }
}
