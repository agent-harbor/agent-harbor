// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hook-safe I/O implementation for command trace client
//!
//! This implementation uses direct libc calls for all I/O operations,
//! ensuring that we never trigger installed hooks when communicating with the trace server.
//! This prevents infinite recursion when the shim itself hooks the same syscalls.

use ah_command_trace_client::io_trait::{
    BoundedTransfer, SocketHandle, SocketIO, connect_unix, request_send_buffer, set_socket_timeout,
};
use std::io::{self, Error, ErrorKind};
use std::path::Path;

/// Hook-safe I/O implementation using direct libc calls
///
/// All operations use direct `libc::` calls to bypass any installed hooks.
pub struct HookSafeIO;

impl SocketIO for HookSafeIO {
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
        let mut written = 0;
        let mut transfer = BoundedTransfer::write(fd);
        while written < buf.len() {
            let result = transfer.step(|| {
                // SAFETY: sends from a live buffer the kernel only reads.
                unsafe {
                    libc::write(
                        fd,
                        buf[written..].as_ptr() as *const libc::c_void,
                        buf.len() - written,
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

    /// `setsockopt` is not interposed, so the shared implementation is
    /// hook-safe as it stands.
    fn set_send_buffer(&self, fd: SocketHandle, bytes: usize) -> io::Result<()> {
        request_send_buffer(fd, bytes)
    }
}
