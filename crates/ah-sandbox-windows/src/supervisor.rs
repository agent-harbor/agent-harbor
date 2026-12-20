// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Supervisor process for the Windows sandbox.
//!
//! The supervisor listens on a named pipe and processes [`AccessRequest`] messages
//! from the interpose shim. Each request is evaluated against the [`PolicyStore`]
//! and an [`AccessResponse`] is sent back.
//!
//! # Modes
//!
//! - **Non-interactive** (default): Unknown paths are denied immediately.
//! - **Interactive**: Unknown paths trigger a prompt for the human operator
//!   (not yet implemented -- falls back to deny).

#![allow(clippy::unnecessary_wraps)]

use crate::policy::PolicyStore;
use ah_sandbox_supervisor_proto::{
    AccessRequest, AccessResponse, Decision, PIPE_PREFIX, deserialize_message, serialize_message,
};
use std::sync::{Arc, Mutex};

/// Errors that can occur during supervisor operation.
#[derive(Debug)]
pub enum SupervisorError {
    /// I/O error on the named pipe.
    Io(std::io::Error),
    /// JSON serialization/deserialization error.
    Protocol(String),
    /// The named pipe could not be created.
    PipeCreation(String),
}

impl std::fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupervisorError::Io(e) => write!(f, "supervisor I/O error: {e}"),
            SupervisorError::Protocol(e) => write!(f, "supervisor protocol error: {e}"),
            SupervisorError::PipeCreation(e) => write!(f, "pipe creation error: {e}"),
        }
    }
}

impl std::error::Error for SupervisorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SupervisorError::Io(e) => Some(e),
            _ => None,
        }
    }
}

/// The supervisor process that mediates filesystem access for sandboxed processes.
pub struct Supervisor {
    /// Unique session identifier.
    session_id: String,
    /// The policy store, shared with potential updaters.
    policy_store: Arc<Mutex<PolicyStore>>,
    /// Whether to prompt the user for unknown paths (not yet implemented).
    interactive: bool,
}

impl Supervisor {
    /// Create a new supervisor for the given session.
    ///
    /// If `interactive` is true, unknown paths will trigger user prompts
    /// (not yet implemented -- falls back to deny).
    pub fn new(session_id: &str, interactive: bool) -> Self {
        Self {
            session_id: session_id.to_string(),
            policy_store: Arc::new(Mutex::new(PolicyStore::new())),
            interactive,
        }
    }

    /// Create a supervisor with a pre-configured policy store.
    pub fn with_policy_store(
        session_id: &str,
        policy_store: PolicyStore,
        interactive: bool,
    ) -> Self {
        Self {
            session_id: session_id.to_string(),
            policy_store: Arc::new(Mutex::new(policy_store)),
            interactive,
        }
    }

    /// Get the named pipe path for this supervisor session.
    pub fn pipe_path(&self) -> String {
        format!("{}{}", PIPE_PREFIX, self.session_id)
    }

    /// Get a reference to the shared policy store.
    pub fn policy_store(&self) -> &Arc<Mutex<PolicyStore>> {
        &self.policy_store
    }

    /// Process a single access request and return the response.
    ///
    /// This is the core decision logic, separated from I/O for testability.
    pub fn process_request(&self, request: &AccessRequest) -> AccessResponse {
        let decision = match self.policy_store.lock() {
            Ok(store) => store.evaluate(&request.path),
            Err(_) => {
                // Mutex poisoned -- fail closed
                Some(Decision::Deny)
            }
        };

        let decision = match decision {
            Some(d) => d,
            None => {
                // Unknown path
                if self.interactive {
                    // TODO: Prompt user for decision
                    // For now, deny by default
                    Decision::Deny
                } else {
                    Decision::Deny
                }
            }
        };

        AccessResponse {
            id: request.id,
            decision,
        }
    }

    /// Run the supervisor loop on the named pipe, processing requests until
    /// the pipe is disconnected or an error occurs.
    ///
    /// This method blocks the calling thread.
    #[cfg(windows)]
    pub fn run(&self) -> Result<(), SupervisorError> {
        let pipe_path = self.pipe_path();
        loop {
            // Create a new named pipe instance for each client connection
            let pipe = create_named_pipe(&pipe_path)?;

            // Wait for a client to connect
            connect_named_pipe(pipe)?;

            // Process requests on this connection
            match self.process_connection(pipe) {
                Ok(()) => {}
                Err(SupervisorError::Io(ref e)) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                    // Client disconnected, wait for next connection
                }
                Err(e) => {
                    close_handle(pipe);
                    return Err(e);
                }
            }

            close_handle(pipe);
        }
    }

    /// Run the supervisor for a limited number of requests (useful for testing).
    ///
    /// Returns the list of request-response pairs that were processed.
    ///
    /// Uses overlapped I/O with timeouts so that `ConnectNamedPipe` and
    /// `ReadFile` do not block forever if the client never connects or sends
    /// data. This prevents test hangs when the helper process crashes or exits
    /// before communicating with the supervisor.
    #[cfg(windows)]
    pub fn run_for(
        &self,
        max_requests: usize,
    ) -> Result<Vec<(AccessRequest, AccessResponse)>, SupervisorError> {
        let pipe_path = self.pipe_path();
        let mut results = Vec::new();

        let pipe = create_named_pipe_overlapped(&pipe_path)?;

        // Wait for client connection with a 15-second timeout
        connect_named_pipe_overlapped(pipe, 15_000)?;

        let mut buffer = String::new();

        while results.len() < max_requests {
            // Read data from the pipe with a 10-second timeout
            let data = match read_pipe_data_overlapped(pipe, 10_000) {
                Ok(d) => d,
                Err(SupervisorError::Io(ref e)) if e.kind() == std::io::ErrorKind::TimedOut => {
                    break; // Timeout -- no more data coming
                }
                Err(e) => return Err(e),
            };
            if data.is_empty() {
                break; // Client disconnected
            }
            buffer.push_str(&data);

            // Process complete lines
            while let Some(newline_pos) = buffer.find('\n') {
                let line = buffer[..newline_pos].to_string();
                buffer = buffer[newline_pos + 1..].to_string();

                if line.trim().is_empty() {
                    continue;
                }

                let request: AccessRequest = deserialize_message(&line)
                    .map_err(|e| SupervisorError::Protocol(format!("invalid request: {e}")))?;

                let response = self.process_request(&request);

                let response_json = serialize_message(&response)
                    .map_err(|e| SupervisorError::Protocol(format!("serialize error: {e}")))?;

                write_pipe_data(pipe, response_json.as_bytes())?;

                results.push((request, response));

                if results.len() >= max_requests {
                    break;
                }
            }
        }

        close_handle(pipe);
        Ok(results)
    }

    /// Process requests on an already-connected pipe until the client disconnects.
    #[cfg(windows)]
    fn process_connection(
        &self,
        pipe: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<(), SupervisorError> {
        let mut buffer = String::new();

        loop {
            let data = read_pipe_data(pipe)?;
            if data.is_empty() {
                break; // Client disconnected
            }
            buffer.push_str(&data);

            // Process complete lines
            while let Some(newline_pos) = buffer.find('\n') {
                let line = buffer[..newline_pos].to_string();
                buffer = buffer[newline_pos + 1..].to_string();

                if line.trim().is_empty() {
                    continue;
                }

                let request: AccessRequest = deserialize_message(&line)
                    .map_err(|e| SupervisorError::Protocol(format!("invalid request: {e}")))?;

                let response = self.process_request(&request);

                // Persist decision if requested
                if let Ok(mut store) = self.policy_store.lock() {
                    match &response.decision {
                        Decision::AllowPersist { scope } | Decision::DenyPersist { scope } => {
                            store.add(&request.path, response.decision.clone(), *scope);
                        }
                        _ => {}
                    }
                }

                let response_json = serialize_message(&response)
                    .map_err(|e| SupervisorError::Protocol(format!("serialize error: {e}")))?;

                write_pipe_data(pipe, response_json.as_bytes())?;
            }
        }

        Ok(())
    }

    /// Stub for non-Windows platforms.
    #[cfg(not(windows))]
    pub fn run(&self) -> Result<(), SupervisorError> {
        Err(SupervisorError::PipeCreation(
            "named pipes not supported on this platform".to_string(),
        ))
    }

    /// Stub for non-Windows platforms.
    #[cfg(not(windows))]
    pub fn run_for(
        &self,
        _max_requests: usize,
    ) -> Result<Vec<(AccessRequest, AccessResponse)>, SupervisorError> {
        Err(SupervisorError::PipeCreation(
            "named pipes not supported on this platform".to_string(),
        ))
    }
}

// ── Windows named pipe helpers ──────────────────────────────────────────────

#[cfg(windows)]
use windows_sys::Win32::Foundation::HANDLE;

#[cfg(windows)]
fn create_named_pipe(path: &str) -> Result<HANDLE, SupervisorError> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    let wide_path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    // An explicit descriptor (SYSTEM and the user), never this process's
    // default DACL, which the Windows state hiding narrows.
    let security = ah_ipc::UserAndSystemDescriptor::new()
        .map_err(|e| SupervisorError::PipeCreation(format!("pipe descriptor: {e}")))?;
    let security_attributes = security.attributes();
    let handle = unsafe {
        CreateNamedPipeW(
            wide_path.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            // Local clients only: the workload's shim connects on this host.
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1, // max instances
            8192,
            8192,
            0, // default timeout
            &security_attributes,
        )
    };

    if handle as isize == -1 {
        return Err(SupervisorError::PipeCreation(format!(
            "CreateNamedPipeW failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    Ok(handle)
}

#[cfg(windows)]
fn connect_named_pipe(handle: HANDLE) -> Result<(), SupervisorError> {
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;

    let result = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };

    if result == 0 {
        let err = std::io::Error::last_os_error();
        // ERROR_PIPE_CONNECTED (535) means client connected before ConnectNamedPipe
        // was called. This is not an error.
        if err.raw_os_error() != Some(535) {
            return Err(SupervisorError::Io(err));
        }
    }

    Ok(())
}

#[cfg(windows)]
fn read_pipe_data(handle: HANDLE) -> Result<String, SupervisorError> {
    use windows_sys::Win32::Storage::FileSystem::ReadFile;

    let mut buf = [0u8; 8192];
    let mut bytes_read = 0u32;

    let ok = unsafe {
        ReadFile(
            handle,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut bytes_read,
            std::ptr::null_mut(),
        )
    };

    if ok == 0 {
        let err = std::io::Error::last_os_error();
        // ERROR_BROKEN_PIPE (109) = client disconnected
        if err.raw_os_error() == Some(109) {
            return Ok(String::new());
        }
        return Err(SupervisorError::Io(err));
    }

    if bytes_read == 0 {
        return Ok(String::new());
    }

    String::from_utf8(buf[..bytes_read as usize].to_vec())
        .map_err(|e| SupervisorError::Protocol(format!("invalid UTF-8 from pipe: {e}")))
}

#[cfg(windows)]
fn write_pipe_data(handle: HANDLE, data: &[u8]) -> Result<(), SupervisorError> {
    use windows_sys::Win32::Storage::FileSystem::WriteFile;

    let mut bytes_written = 0u32;
    let mut offset = 0;

    while offset < data.len() {
        let ok = unsafe {
            WriteFile(
                handle,
                data[offset..].as_ptr(),
                (data.len() - offset) as u32,
                &mut bytes_written,
                std::ptr::null_mut(),
            )
        };

        if ok == 0 {
            return Err(SupervisorError::Io(std::io::Error::last_os_error()));
        }

        offset += bytes_written as usize;
    }

    // Flush the pipe to ensure data is sent immediately
    unsafe {
        windows_sys::Win32::Storage::FileSystem::FlushFileBuffers(handle);
    }

    Ok(())
}

#[cfg(windows)]
fn close_handle(handle: HANDLE) {
    unsafe {
        windows_sys::Win32::Foundation::CloseHandle(handle);
    }
}

// ── Overlapped I/O helpers for run_for() ────────────────────────────────────
//
// These variants use FILE_FLAG_OVERLAPPED so that ConnectNamedPipe and ReadFile
// can be given real timeouts. Without overlapped mode, those calls block forever
// when no client connects or sends data, causing test hangs.

/// Create a named pipe with `FILE_FLAG_OVERLAPPED` for use with overlapped I/O.
#[cfg(windows)]
fn create_named_pipe_overlapped(path: &str) -> Result<HANDLE, SupervisorError> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    let wide_path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    // An explicit descriptor (SYSTEM and the user), never this process's
    // default DACL, which the Windows state hiding narrows.
    let security = ah_ipc::UserAndSystemDescriptor::new()
        .map_err(|e| SupervisorError::PipeCreation(format!("pipe descriptor: {e}")))?;
    let security_attributes = security.attributes();
    let handle = unsafe {
        CreateNamedPipeW(
            wide_path.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            // Local clients only: the workload's shim connects on this host.
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1, // max instances
            8192,
            8192,
            0, // default timeout
            &security_attributes,
        )
    };

    if handle as isize == -1 {
        return Err(SupervisorError::PipeCreation(format!(
            "CreateNamedPipeW (overlapped) failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    Ok(handle)
}

/// Wait for a client to connect to an overlapped named pipe, with a timeout.
#[cfg(windows)]
fn connect_named_pipe_overlapped(handle: HANDLE, timeout_ms: u32) -> Result<(), SupervisorError> {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        return Err(SupervisorError::PipeCreation(
            "failed to create event for overlapped ConnectNamedPipe".to_string(),
        ));
    }

    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event;

    let result = unsafe { ConnectNamedPipe(handle, &mut overlapped) };

    if result == 0 {
        let err = std::io::Error::last_os_error();
        let raw = err.raw_os_error().unwrap_or(0);

        match raw {
            // ERROR_IO_PENDING (997): connection is pending, wait for it
            997 => {
                let wait = unsafe { WaitForSingleObject(event, timeout_ms) };
                unsafe {
                    CloseHandle(event);
                }
                if wait == WAIT_TIMEOUT {
                    unsafe {
                        CancelIoEx(handle, &overlapped);
                    }
                    return Err(SupervisorError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "ConnectNamedPipe timed out waiting for client",
                    )));
                }
                if wait != WAIT_OBJECT_0 {
                    return Err(SupervisorError::Io(std::io::Error::other(format!(
                        "WaitForSingleObject failed: wait_result={wait}"
                    ))));
                }
                // Verify the connect completed successfully
                let mut bytes = 0u32;
                let ok = unsafe { GetOverlappedResult(handle, &overlapped, &mut bytes, 0) };
                if ok == 0 {
                    let err = std::io::Error::last_os_error();
                    // ERROR_PIPE_CONNECTED (535) is not an error
                    if err.raw_os_error() != Some(535) {
                        return Err(SupervisorError::Io(err));
                    }
                }
            }
            // ERROR_PIPE_CONNECTED (535): client already connected
            535 => unsafe {
                CloseHandle(event);
            },
            _ => {
                unsafe {
                    CloseHandle(event);
                }
                return Err(SupervisorError::Io(err));
            }
        }
    } else {
        unsafe {
            CloseHandle(event);
        }
    }

    Ok(())
}

/// Read data from an overlapped pipe with a timeout.
///
/// Returns `Ok(String::new())` if the client disconnected (broken pipe).
/// Returns `Err(TimedOut)` if no data arrives within `timeout_ms`.
#[cfg(windows)]
fn read_pipe_data_overlapped(handle: HANDLE, timeout_ms: u32) -> Result<String, SupervisorError> {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        return Err(SupervisorError::Io(std::io::Error::other(
            "failed to create event for overlapped ReadFile",
        )));
    }

    let mut buf = [0u8; 8192];
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event;

    let mut bytes_read = 0u32;
    let ok = unsafe {
        ReadFile(
            handle,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut bytes_read,
            &mut overlapped,
        )
    };

    if ok == 0 {
        let err = std::io::Error::last_os_error();
        let raw = err.raw_os_error().unwrap_or(0);

        match raw {
            // ERROR_IO_PENDING (997): read is pending
            997 => {
                let wait = unsafe { WaitForSingleObject(event, timeout_ms) };
                if wait == WAIT_TIMEOUT {
                    unsafe {
                        CancelIoEx(handle, &overlapped);
                        CloseHandle(event);
                    }
                    return Err(SupervisorError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "read from pipe timed out",
                    )));
                }
                if wait != WAIT_OBJECT_0 {
                    unsafe {
                        CancelIoEx(handle, &overlapped);
                        CloseHandle(event);
                    }
                    return Err(SupervisorError::Io(std::io::Error::other(format!(
                        "WaitForSingleObject failed: wait_result={wait}"
                    ))));
                }

                // Get actual bytes read
                let ok = unsafe { GetOverlappedResult(handle, &overlapped, &mut bytes_read, 0) };
                unsafe {
                    CloseHandle(event);
                }
                if ok == 0 {
                    let err = std::io::Error::last_os_error();
                    // ERROR_BROKEN_PIPE (109) = client disconnected
                    if err.raw_os_error() == Some(109) {
                        return Ok(String::new());
                    }
                    return Err(SupervisorError::Io(err));
                }
            }
            // ERROR_BROKEN_PIPE (109): client disconnected
            109 => {
                unsafe {
                    CloseHandle(event);
                }
                return Ok(String::new());
            }
            _ => {
                unsafe {
                    CloseHandle(event);
                }
                return Err(SupervisorError::Io(err));
            }
        }
    } else {
        unsafe {
            CloseHandle(event);
        }
    }

    if bytes_read == 0 {
        return Ok(String::new());
    }

    String::from_utf8(buf[..bytes_read as usize].to_vec())
        .map_err(|e| SupervisorError::Protocol(format!("invalid UTF-8 from pipe: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_sandbox_supervisor_proto::{FsOperation, PolicyScope};

    #[test]
    fn test_process_request_with_policy() {
        let mut policy = PolicyStore::new();
        policy.add(r"C:\allowed", Decision::Allow, PolicyScope::Session);
        policy.add(r"C:\denied", Decision::Deny, PolicyScope::Session);

        let supervisor = Supervisor::with_policy_store("test", policy, false);

        // Allowed path
        let req = AccessRequest {
            id: 1,
            session_id: "test".to_string(),
            pid: 1000,
            exe: "test.exe".to_string(),
            operation: FsOperation::Open,
            path: r"C:\allowed\file.txt".to_string(),
            flags: 0,
        };
        let resp = supervisor.process_request(&req);
        assert_eq!(resp.id, 1);
        assert!(resp.decision.is_allow());

        // Denied path
        let req = AccessRequest {
            id: 2,
            session_id: "test".to_string(),
            pid: 1000,
            exe: "test.exe".to_string(),
            operation: FsOperation::Open,
            path: r"C:\denied\secret.txt".to_string(),
            flags: 0,
        };
        let resp = supervisor.process_request(&req);
        assert_eq!(resp.id, 2);
        assert!(resp.decision.is_deny());
    }

    #[test]
    fn test_process_request_unknown_path_denied_in_noninteractive() {
        let supervisor = Supervisor::new("test", false);

        let req = AccessRequest {
            id: 1,
            session_id: "test".to_string(),
            pid: 1000,
            exe: "test.exe".to_string(),
            operation: FsOperation::Open,
            path: r"C:\unknown\file.txt".to_string(),
            flags: 0,
        };
        let resp = supervisor.process_request(&req);
        assert!(resp.decision.is_deny());
    }

    #[test]
    fn test_pipe_path() {
        let supervisor = Supervisor::new("my-session-123", false);
        assert_eq!(
            supervisor.pipe_path(),
            r"\\.\pipe\ah-sandbox-my-session-123"
        );
    }

    #[test]
    fn test_policy_store_update_through_supervisor() {
        let supervisor = Supervisor::new("test", false);

        // Initially, all paths are unknown (denied)
        let req = AccessRequest {
            id: 1,
            session_id: "test".to_string(),
            pid: 1000,
            exe: "test.exe".to_string(),
            operation: FsOperation::Open,
            path: r"C:\newpath\file.txt".to_string(),
            flags: 0,
        };
        let resp = supervisor.process_request(&req);
        assert!(resp.decision.is_deny());

        // Update the policy store
        if let Ok(mut store) = supervisor.policy_store().lock() {
            store.add(r"C:\newpath", Decision::Allow, PolicyScope::Session);
        }

        // Now the same path should be allowed
        let resp = supervisor.process_request(&req);
        assert!(resp.decision.is_allow());
    }
}
