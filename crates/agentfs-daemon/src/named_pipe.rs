// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Synchronous named pipe server for Windows.
//!
//! Provides [`SyncNamedPipeListener`] and [`SyncNamedPipeStream`] that mirror
//! the `std::os::unix::net::UnixListener` / `UnixStream` API surface used by
//! the daemon's accept loop and `handle_client_connection`.

#![cfg(windows)]

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, TRUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, WaitForSingleObject};

/// Maximum buffer size for the named pipe (256 KB).
const PIPE_BUFFER_SIZE: u32 = 256 * 1024;
const CONNECT_RETRY_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_WAIT_SLICE: Duration = Duration::from_millis(50);

fn is_transient_connect_error(code: u32) -> bool {
    matches!(code, ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
}

/// Synchronous named pipe listener, analogous to `UnixListener`.
pub struct SyncNamedPipeListener {
    pipe_name: Vec<u16>,
    pipe_name_str: String,
}

impl SyncNamedPipeListener {
    /// Create a new named pipe listener.
    ///
    /// `pipe_name` should be in `\\.\pipe\<name>` format.
    pub fn bind(pipe_name: &str) -> io::Result<Self> {
        let wide: Vec<u16> =
            OsStr::new(pipe_name).encode_wide().chain(std::iter::once(0)).collect();

        // Verify the pipe can be created by making and immediately closing an instance.
        // This validates the name and ensures no conflicts.
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER_SIZE,
                PIPE_BUFFER_SIZE,
                0,
                std::ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // Close the probe instance; `incoming()` creates fresh ones.
        unsafe { CloseHandle(handle) };

        Ok(Self {
            pipe_name: wide,
            pipe_name_str: pipe_name.to_string(),
        })
    }

    /// Returns the pipe name this listener is bound to.
    pub fn pipe_name(&self) -> &str {
        &self.pipe_name_str
    }

    /// Accept the next client connection (blocking).
    fn accept_one(&self) -> io::Result<SyncNamedPipeStream> {
        // Create a new pipe instance for this connection.
        let handle = unsafe {
            CreateNamedPipeW(
                self.pipe_name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER_SIZE,
                PIPE_BUFFER_SIZE,
                0,
                std::ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }

        // Use an event for the overlapped ConnectNamedPipe so we can block
        // on it synchronously without busy-waiting.
        let event = unsafe { CreateEventW(std::ptr::null(), TRUE, 0, std::ptr::null()) };
        if event.is_null() {
            unsafe { CloseHandle(handle) };
            return Err(io::Error::last_os_error());
        }

        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event;

        let connected = unsafe { ConnectNamedPipe(handle, &mut overlapped) };
        if connected == 0 {
            let err = unsafe { GetLastError() };
            match err {
                ERROR_IO_PENDING => {
                    // Wait for a client to connect.
                    let wait = unsafe { WaitForSingleObject(event, u32::MAX) };
                    unsafe { CloseHandle(event) };
                    if wait != WAIT_OBJECT_0 {
                        unsafe { CloseHandle(handle) };
                        return Err(io::Error::last_os_error());
                    }
                    // Confirm the overlapped operation completed.
                    let mut bytes_transferred = 0u32;
                    let ok = unsafe {
                        GetOverlappedResult(handle, &mut overlapped, &mut bytes_transferred, 0)
                    };
                    if ok == 0 {
                        unsafe { CloseHandle(handle) };
                        return Err(io::Error::last_os_error());
                    }
                }
                ERROR_PIPE_CONNECTED => {
                    // Client already connected before ConnectNamedPipe was called.
                    unsafe { CloseHandle(event) };
                }
                _ => {
                    unsafe { CloseHandle(event) };
                    unsafe { CloseHandle(handle) };
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
            }
        } else {
            unsafe { CloseHandle(event) };
        }

        Ok(SyncNamedPipeStream {
            handle: unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) },
        })
    }

    /// Returns an iterator over incoming connections (blocking), analogous to
    /// `UnixListener::incoming()`.
    pub fn incoming(&self) -> Incoming<'_> {
        Incoming { listener: self }
    }
}

/// Iterator over incoming named pipe connections.
pub struct Incoming<'a> {
    listener: &'a SyncNamedPipeListener,
}

impl<'a> Iterator for Incoming<'a> {
    type Item = io::Result<SyncNamedPipeStream>;

    fn next(&mut self) -> Option<Self::Item> {
        Some(self.listener.accept_one())
    }
}

/// A synchronous named pipe stream that implements `Read + Write`.
pub struct SyncNamedPipeStream {
    handle: OwnedHandle,
}

impl SyncNamedPipeStream {
    /// Open a named pipe as a client (for testing/client use).
    pub fn connect(pipe_name: &str) -> io::Result<Self> {
        let wide: Vec<u16> =
            OsStr::new(pipe_name).encode_wide().chain(std::iter::once(0)).collect();

        let started = Instant::now();
        loop {
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                return Ok(Self {
                    handle: unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) },
                });
            }

            let code = unsafe { GetLastError() };
            if !is_transient_connect_error(code) || started.elapsed() >= CONNECT_RETRY_TIMEOUT {
                return Err(io::Error::from_raw_os_error(code as i32));
            }

            let remaining = CONNECT_RETRY_TIMEOUT.saturating_sub(started.elapsed());
            let wait = remaining.min(CONNECT_WAIT_SLICE);
            let wait_ms = wait.as_millis().max(1).min(u32::MAX as u128) as u32;
            let wait_ok = unsafe { WaitNamedPipeW(wide.as_ptr(), wait_ms) };

            // ERROR_FILE_NOT_FOUND means the daemon is between pipe instances
            // or still starting; WaitNamedPipe cannot wait on a pipe name that
            // does not currently exist, so add a short cooperative sleep.
            if wait_ok == 0 && code == ERROR_FILE_NOT_FOUND {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Duplicate the handle so the stream can be used from multiple places.
    /// Analogous to `UnixStream::try_clone()`.
    pub fn try_clone(&self) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        let mut new_handle: HANDLE = std::ptr::null_mut();
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.handle.as_raw_handle() as HANDLE,
                GetCurrentProcess(),
                &mut new_handle,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            handle: unsafe { OwnedHandle::from_raw_handle(new_handle as RawHandle) },
        })
    }

    /// Returns the underlying raw HANDLE for the pipe instance.
    ///
    /// The handle remains owned by `self`; callers must not close it.  Exposed
    /// publicly so the daemon's request dispatch can invoke
    /// `GetNamedPipeClientProcessId` on it to discover the connected client's
    /// PID independently of any (untrusted) value the shim sent in the
    /// handshake.
    pub fn raw_handle(&self) -> HANDLE {
        use std::os::windows::io::AsRawHandle;
        self.handle.as_raw_handle() as HANDLE
    }

    /// Look up the PID of the process currently connected to this pipe via
    /// `GetNamedPipeClientProcessId`.
    ///
    /// This is the canonical (kernel-attested) PID for the client — the shim
    /// also sends its PID in the handshake message, but that value is
    /// shim-controlled and not safe for security-relevant decisions like
    /// `OpenProcess(PROCESS_DUP_HANDLE)`.
    pub fn client_process_id(&self) -> io::Result<u32> {
        let mut pid: u32 = 0;
        let ok = unsafe { GetNamedPipeClientProcessId(self.raw_handle(), &mut pid) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }
}

impl Read for SyncNamedPipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut bytes_read = 0u32;
        let ok = unsafe {
            ReadFile(
                self.raw_handle(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(bytes_read as usize)
        }
    }
}

impl Write for SyncNamedPipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut bytes_written = 0u32;
        let ok = unsafe {
            WriteFile(
                self.raw_handle(),
                buf.as_ptr(),
                buf.len() as u32,
                &mut bytes_written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(bytes_written as usize)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let ok = unsafe { FlushFileBuffers(self.raw_handle()) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::path::PathBuf;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_pipe_name(test_name: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after epoch")
            .as_nanos();
        format!(
            r"\\.\pipe\agentfs-{test_name}-{}-{nanos}",
            std::process::id()
        )
    }

    fn test_log(test_name: &str) -> (PathBuf, File) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "agentfs-{test_name}-{}-{nanos}.log",
            std::process::id()
        ));
        let file = File::create(&path).expect("create test log");
        (path, file)
    }

    #[test]
    fn connect_retries_during_concurrent_client_burst() {
        const CLIENTS: usize = 16;
        let (log_path, mut log) = test_log("named-pipe-connect-burst");
        let pipe_name = unique_pipe_name("named-pipe-connect-burst");
        writeln!(log, "pipe={pipe_name} clients={CLIENTS}").expect("write test log");

        let listener = SyncNamedPipeListener::bind(&pipe_name).unwrap_or_else(|err| {
            panic!(
                "failed to bind named pipe for retry regression: {err}; log={}",
                log_path.display()
            )
        });

        let server = thread::spawn(move || -> Result<(), String> {
            let mut streams = Vec::with_capacity(CLIENTS);
            for idx in 0..CLIENTS {
                let stream = listener.accept_one().map_err(|err| format!("accept {idx}: {err}"))?;
                streams.push(stream);
            }
            Ok(())
        });

        let barrier = Arc::new(Barrier::new(CLIENTS + 1));
        let mut clients = Vec::with_capacity(CLIENTS);
        for idx in 0..CLIENTS {
            let pipe_name = pipe_name.clone();
            let barrier = Arc::clone(&barrier);
            clients.push(thread::spawn(move || -> Result<(), String> {
                barrier.wait();
                let stream = SyncNamedPipeStream::connect(&pipe_name)
                    .map_err(|err| format!("client {idx}: {err}"))?;
                std::thread::sleep(Duration::from_millis(25));
                drop(stream);
                Ok(())
            }));
        }

        barrier.wait();
        let mut errors = Vec::new();
        for client in clients {
            match client.join() {
                Ok(Ok(())) => {}
                Ok(Err(err)) => errors.push(err),
                Err(_) => errors.push("client thread panicked".to_string()),
            }
        }

        // If a regression makes some burst clients lose the single pending
        // pipe-instance race, unblock the server accept loop so the test can
        // report the actual client failures instead of hanging.
        for _ in 0..errors.len() {
            let _ = SyncNamedPipeStream::connect(&pipe_name);
        }

        match server.join() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => errors.push(err),
            Err(_) => errors.push("server thread panicked".to_string()),
        }

        if !errors.is_empty() {
            writeln!(log, "errors={errors:?}").expect("write test log");
            log.flush().expect("flush test log");
            let size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
            panic!(
                "concurrent named-pipe clients should all connect after retry; log={} size={} errors={errors:?}",
                log_path.display(),
                size
            );
        }
    }
}
