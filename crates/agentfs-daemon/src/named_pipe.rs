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

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, GetLastError, DUPLICATE_SAME_ACCESS, ERROR_IO_PENDING,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, TRUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, WaitForSingleObject};

/// Maximum buffer size for the named pipe (256 KB).
const PIPE_BUFFER_SIZE: u32 = 256 * 1024;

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
        let wide: Vec<u16> = OsStr::new(pipe_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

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
                    let ok =
                        unsafe { GetOverlappedResult(handle, &mut overlapped, &mut bytes_transferred, 0) };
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
        let wide: Vec<u16> = OsStr::new(pipe_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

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
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }

        Ok(Self {
            handle: unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) },
        })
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

    fn raw_handle(&self) -> HANDLE {
        use std::os::windows::io::AsRawHandle;
        self.handle.as_raw_handle() as HANDLE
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
