// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Synchronous named pipe server for Windows.
//!
//! Provides [`SyncNamedPipeListener`] and [`SyncNamedPipeStream`] that mirror
//! the `std::os::unix::net::UnixListener` / `UnixStream` API surface used by
//! the daemon's accept loop and `handle_client_connection`.
//!
//! # Overlapped I/O contract
//!
//! Server-side pipe instances are created with `FILE_FLAG_OVERLAPPED`, and
//! that flag is **load-bearing**, not incidental: the daemon duplicates
//! every accepted stream (`AgentHarborFsDaemon::register_connection` stores a
//! `try_clone()` of it) so that `send_to_process` can push unsolicited
//! messages — watch events — to a client while that client's dispatch
//! thread is blocked in `read_exact`.  Two threads therefore issue I/O
//! against **one file object** concurrently, which a synchronous handle
//! cannot express: the I/O manager serialises all requests on an
//! `FO_SYNCHRONOUS_IO` file object, so the pending read would block the
//! notification write indefinitely.
//!
//! The corollary is that every `ReadFile` / `WriteFile` on such a handle
//! **must** pass a valid, per-operation `OVERLAPPED`.  Passing `NULL`
//! instead is explicitly documented as unsound:
//!
//! > If `hFile` is opened with `FILE_FLAG_OVERLAPPED`, the `lpOverlapped`
//! > parameter must point to a valid and unique `OVERLAPPED` structure,
//! > otherwise the function can incorrectly report that the read
//! > operation is complete.
//!
//! — <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-readfile>
//! (the same wording appears in the `WriteFile` remarks).
//!
//! The mechanism behind "incorrectly report complete" is that kernel32's
//! `NULL`-`lpOverlapped` path waits on the *file handle itself* when
//! `NtReadFile` returns `STATUS_PENDING`.  A file object is signalled by
//! **any** completing I/O, so with a second operation in flight the wait
//! can be satisfied by the wrong completion; the caller then reads a
//! stack `IO_STATUS_BLOCK` the kernel has not filled in yet and observes a
//! zero or stale transfer count.  A zero-length read surfaces one frame
//! later as a short read / bogus length prefix, i.e. as a *transport
//! failure* — which the interpose shim maps to `ERROR_GEN_FAILURE`
//! ("A device attached to the system is not functioning").  Because it
//! needs two overlapping operations it only appears under concurrency,
//! and it appears at a different call site on every run.
//!
//! [`SyncNamedPipeStream`] therefore owns one manual-reset event and
//! threads a fresh `OVERLAPPED` referencing it through every transfer,
//! blocking on `GetOverlappedResult` when the operation goes pending.
//! One event per stream is sufficient because `Read`/`Write` take
//! `&mut self`: a single `SyncNamedPipeStream` value can only have one
//! transfer in flight at a time, and a `try_clone()` gets its own event
//! even though it shares the file object.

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
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FlushFileBuffers,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    WaitNamedPipeW,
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
                // The first instance of the name: fails when another process
                // already holds it, so no one can stand up the pipe first.
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER_SIZE,
                PIPE_BUFFER_SIZE,
                0,
                &ah_ipc::UserAndSystemDescriptor::new()?.attributes(),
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
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER_SIZE,
                PIPE_BUFFER_SIZE,
                0,
                &ah_ipc::UserAndSystemDescriptor::new()?.attributes(),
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
                        GetOverlappedResult(handle, &overlapped, &mut bytes_transferred, 0)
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

        SyncNamedPipeStream::from_raw(handle)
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

/// A blocking named pipe stream that implements `Read + Write`.
///
/// "Sync" describes the *API* (every transfer completes before the call
/// returns), not the underlying handle: server-side handles are opened for
/// overlapped I/O and each transfer threads its own `OVERLAPPED` through
/// the kernel.  See the module docs for why that is mandatory.
pub struct SyncNamedPipeStream {
    handle: OwnedHandle,
    /// Manual-reset event this stream's `OVERLAPPED` structures point at.
    ///
    /// One per stream, not one per transfer: `Read`/`Write` take
    /// `&mut self`, so a single value can never have two transfers in
    /// flight, and creating an event per call would put a kernel-object
    /// allocation on the daemon's hot path.  The I/O manager resets the
    /// event when it queues each request, so no manual reset is needed.
    event: OwnedHandle,
}

impl SyncNamedPipeStream {
    /// Wrap a freshly created pipe HANDLE, allocating this stream's
    /// completion event.  Takes ownership: on failure the handle is closed
    /// so a failed event allocation cannot leak a pipe instance.
    fn from_raw(handle: HANDLE) -> io::Result<Self> {
        // Manual-reset (`bManualReset = TRUE`), initially non-signalled —
        // the shape `OVERLAPPED::hEvent` expects.
        let event = unsafe { CreateEventW(std::ptr::null(), TRUE, 0, std::ptr::null()) };
        if event.is_null() {
            let err = io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            return Err(err);
        }
        Ok(Self {
            // SAFETY: both handles were just created and are not owned
            // anywhere else.
            handle: unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) },
            event: unsafe { OwnedHandle::from_raw_handle(event as RawHandle) },
        })
    }

    fn event_handle(&self) -> HANDLE {
        use std::os::windows::io::AsRawHandle;
        self.event.as_raw_handle() as HANDLE
    }

    /// Open a named pipe as a client (for testing/client use).
    pub fn connect(pipe_name: &str) -> io::Result<Self> {
        let wide: Vec<u16> =
            OsStr::new(pipe_name).encode_wide().chain(std::iter::once(0)).collect();

        let started = Instant::now();
        loop {
            // The client end is opened for *overlapped* I/O for the same
            // reason the server end is: the interpose shim shares one
            // connection across every thread in the hooked process, and a
            // synchronous file object would serialise a pending read
            // against a concurrent write on the same object.  With
            // `FILE_FLAG_OVERLAPPED` plus the per-transfer `OVERLAPPED`
            // below, both ends obey the same documented contract.
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    std::ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                return Self::from_raw(handle);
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
        // The clone shares the *file object* with `self` but gets its own
        // completion event, which is precisely what makes concurrent
        // notification-write / dispatch-read safe: two `OVERLAPPED`
        // structures, two events, one file object.
        Self::from_raw(new_handle)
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

impl SyncNamedPipeStream {
    /// Build a zeroed `OVERLAPPED` pointing at this stream's event.
    ///
    /// `Offset`/`OffsetHigh` stay zero: pipes have no file position, and
    /// the fields are ignored for them.
    fn overlapped(&self) -> OVERLAPPED {
        // SAFETY: `OVERLAPPED` is a plain-old-data struct; an all-zero
        // value is its documented "no offset" state.
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.event_handle();
        ov
    }

    /// Block until the overlapped transfer described by `ov` completes and
    /// return the number of bytes transferred.
    ///
    /// `started_ok` is the boolean result of the initiating
    /// `ReadFile`/`WriteFile`.  A `TRUE` result means the transfer already
    /// finished inline (the common case for a pipe with data ready) and
    /// `immediate` already holds the count; `FALSE` with
    /// `ERROR_IO_PENDING` means the request was queued and we must wait.
    /// Any other `FALSE` is a genuine failure.
    ///
    /// # Safety
    ///
    /// `ov` must describe an operation issued against `self.handle` whose
    /// user buffer is still live, and must not be moved between the
    /// initiating call and this one.
    unsafe fn finish_overlapped(
        &self,
        started_ok: i32,
        immediate: u32,
        ov: &OVERLAPPED,
    ) -> io::Result<usize> {
        if started_ok != 0 {
            return Ok(immediate as usize);
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        let mut transferred = 0u32;
        // `bWait = TRUE` blocks on `ov.hEvent` — this stream's private
        // event — so a completion belonging to a *different* transfer on
        // the same file object can never wake us.  That is the whole point
        // of not passing `NULL` for `lpOverlapped`.
        let ok = unsafe { GetOverlappedResult(self.raw_handle(), ov, &mut transferred, TRUE) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(transferred as usize)
    }
}

impl Read for SyncNamedPipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut ov = self.overlapped();
        let mut bytes_read = 0u32;
        // SAFETY: `buf` and `ov` are live for the whole call (including the
        // blocking wait inside `finish_overlapped`, which happens before
        // either can be dropped or moved).
        let ok = unsafe {
            ReadFile(
                self.raw_handle(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_read,
                &mut ov,
            )
        };
        unsafe { self.finish_overlapped(ok, bytes_read, &ov) }
    }
}

impl Write for SyncNamedPipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut ov = self.overlapped();
        let mut bytes_written = 0u32;
        // SAFETY: as in `read` — buffer and `OVERLAPPED` outlive the
        // transfer because `finish_overlapped` blocks until completion.
        let ok = unsafe {
            WriteFile(
                self.raw_handle(),
                buf.as_ptr(),
                buf.len() as u32,
                &mut bytes_written,
                &mut ov,
            )
        };
        unsafe { self.finish_overlapped(ok, bytes_written, &ov) }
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
            r"\\.\pipe\agentharborfs-{test_name}-{}-{nanos}",
            std::process::id()
        )
    }

    fn test_log(test_name: &str) -> (PathBuf, File) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "agentharborfs-{test_name}-{}-{nanos}.log",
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

    /// Frame payload size for the bidirectional concurrency test.  Chosen
    /// larger than a page and comparable to `PIPE_BUFFER_SIZE` so a good
    /// fraction of the transfers cannot complete inline and must go
    /// through the `ERROR_IO_PENDING` → `GetOverlappedResult` path — the
    /// path where a wrong `OVERLAPPED` shows up.
    const CONCURRENT_FRAME_BYTES: usize = 96 * 1024;

    /// Frames sent in each direction.
    const CONCURRENT_FRAMES: usize = 24;

    /// Deterministic payload for frame `seq`, so a mis-attributed
    /// completion (wrong byte count, stale buffer) is detected as a
    /// content mismatch and not just a length mismatch.
    fn frame_payload(seq: usize) -> Vec<u8> {
        (0..CONCURRENT_FRAME_BYTES)
            .map(|i| (seq.wrapping_mul(31).wrapping_add(i)) as u8)
            .collect()
    }

    fn write_frame(stream: &mut SyncNamedPipeStream, seq: usize) -> Result<(), String> {
        let payload = frame_payload(seq);
        let len = (payload.len() as u32).to_le_bytes();
        stream.write_all(&len).map_err(|e| format!("write frame {seq} length: {e}"))?;
        stream
            .write_all(&payload)
            .map_err(|e| format!("write frame {seq} payload: {e}"))?;
        stream.flush().map_err(|e| format!("flush frame {seq}: {e}"))
    }

    fn read_frame(stream: &mut SyncNamedPipeStream, seq: usize) -> Result<(), String> {
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).map_err(|e| {
            format!(
                "read frame {seq} length: {e} (kind={:?}) — a short read here means a \
                 transfer reported completion before the kernel filled in its byte count",
                e.kind()
            )
        })?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len != CONCURRENT_FRAME_BYTES {
            return Err(format!(
                "frame {seq} declared {len} bytes, expected {CONCURRENT_FRAME_BYTES}; the \
                 length prefix was corrupted, i.e. the stream desynchronised"
            ));
        }
        let mut payload = vec![0u8; len];
        stream
            .read_exact(&mut payload)
            .map_err(|e| format!("read frame {seq} payload: {e} (kind={:?})", e.kind()))?;
        if payload != frame_payload(seq) {
            let first_bad = payload
                .iter()
                .zip(frame_payload(seq).iter())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            return Err(format!(
                "frame {seq} payload mismatch at byte {first_bad}: got {:#04x}, expected {:#04x}",
                payload[first_bad],
                frame_payload(seq)[first_bad]
            ));
        }
        Ok(())
    }

    /// A pending read and a concurrent write on the SAME pipe file object
    /// must both complete correctly.
    ///
    /// This is the transport-level shape of the daemon's real topology:
    /// `handle_client_connection` blocks in `read_exact` on the accepted
    /// stream while `AgentHarborFsDaemon::send_to_process` writes unsolicited
    /// messages through the `try_clone()` stored by
    /// `register_connection`.  Both handles refer to one file object, so
    /// two transfers are genuinely in flight at once.
    ///
    /// Before the fix, `read`/`write` passed `lpOverlapped = NULL` on
    /// handles opened with `FILE_FLAG_OVERLAPPED`.  kernel32's
    /// `NULL`-overlapped path waits on the *file handle*, which any
    /// completing I/O signals, so with a second transfer in flight the
    /// wait could be satisfied by the wrong completion and the caller
    /// observed a zero/stale byte count from an `IO_STATUS_BLOCK` the
    /// kernel had not written yet.  Downstream that surfaces as a short
    /// read or a garbage length prefix — a *transport failure*, which the
    /// interpose shim reports as `ERROR_GEN_FAILURE` ("A device attached
    /// to the system is not functioning") from whichever hook happened to
    /// be running.  Documented at
    /// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-readfile>
    /// ("the function can incorrectly report that the read operation is
    /// complete").
    #[test]
    fn concurrent_read_and_write_on_one_file_object_round_trip_intact() {
        let (log_path, mut log) = test_log("named-pipe-concurrent-duplex");
        let pipe_name = unique_pipe_name("named-pipe-concurrent-duplex");
        writeln!(
            log,
            "pipe={pipe_name} frames={CONCURRENT_FRAMES} frame_bytes={CONCURRENT_FRAME_BYTES}"
        )
        .expect("write test log");

        let listener = SyncNamedPipeListener::bind(&pipe_name).unwrap_or_else(|err| {
            panic!(
                "failed to bind named pipe for duplex regression: {err}; log={}",
                log_path.display()
            )
        });

        // ── Server ──────────────────────────────────────────────────
        // Accepts one connection, then clones it exactly the way
        // `register_connection` does and pushes frames from a second
        // thread while the first thread is blocked reading.
        let server = thread::spawn(move || -> Result<(), String> {
            let mut stream = listener.accept_one().map_err(|err| format!("accept: {err}"))?;
            let mut notifier =
                stream.try_clone().map_err(|err| format!("try_clone accepted stream: {err}"))?;

            let push = thread::spawn(move || -> Result<(), String> {
                for seq in 0..CONCURRENT_FRAMES {
                    write_frame(&mut notifier, seq)?;
                }
                Ok(())
            });

            let mut read_err = None;
            for seq in 0..CONCURRENT_FRAMES {
                if let Err(err) = read_frame(&mut stream, seq) {
                    read_err = Some(format!("server {err}"));
                    break;
                }
            }
            let push_result = match push.join() {
                Ok(r) => r.map_err(|err| format!("server notifier {err}")),
                Err(_) => Err("server notifier thread panicked".to_string()),
            };
            match (read_err, push_result) {
                (Some(err), _) => Err(err),
                (None, Err(err)) => Err(err),
                (None, Ok(())) => Ok(()),
            }
        });

        // ── Client ──────────────────────────────────────────────────
        // Mirror image: one thread writes requests, the main thread
        // drains the server's pushes.  Both sides must keep draining or
        // the 96 KiB frames would fill the pipe buffer and stall.
        let client_pipe = pipe_name.clone();
        let client = thread::spawn(move || -> Result<(), String> {
            let mut stream = SyncNamedPipeStream::connect(&client_pipe)
                .map_err(|err| format!("client connect: {err}"))?;
            let mut sender =
                stream.try_clone().map_err(|err| format!("client try_clone: {err}"))?;

            let push = thread::spawn(move || -> Result<(), String> {
                for seq in 0..CONCURRENT_FRAMES {
                    write_frame(&mut sender, seq)?;
                }
                Ok(())
            });

            let mut read_err = None;
            for seq in 0..CONCURRENT_FRAMES {
                if let Err(err) = read_frame(&mut stream, seq) {
                    read_err = Some(format!("client {err}"));
                    break;
                }
            }
            let push_result = match push.join() {
                Ok(r) => r.map_err(|err| format!("client sender {err}")),
                Err(_) => Err("client sender thread panicked".to_string()),
            };
            match (read_err, push_result) {
                (Some(err), _) => Err(err),
                (None, Err(err)) => Err(err),
                (None, Ok(())) => Ok(()),
            }
        });

        let mut errors = Vec::new();
        match client.join() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => errors.push(err),
            Err(_) => errors.push("client thread panicked".to_string()),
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
                "a pending read and a concurrent write on one pipe file object must both \
                 complete intact — this is the topology `register_connection` + \
                 `send_to_process` create for every daemon client.  Every ReadFile/WriteFile \
                 on a FILE_FLAG_OVERLAPPED handle must pass its own OVERLAPPED; with NULL the \
                 kernel32 wait is satisfied by the wrong completion and the byte count is \
                 stale.  log={} size={} errors={errors:?}",
                log_path.display(),
                size
            );
        }
    }
}
