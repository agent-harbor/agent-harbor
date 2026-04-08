// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Named pipe client for communicating with the sandbox supervisor.
//!
//! The client is lazily initialized on first use and maintains a local policy
//! cache to avoid repeated IPC for already-decided paths. It is designed to be
//! called from within hooked Win32 API functions, so it must:
//!
//! - Be thread-safe (multiple threads may hit hooks simultaneously)
//! - Be non-recursive (its own I/O must not trigger hooks)
//! - Have timeout handling (default-deny if supervisor is unresponsive)
//! - NEVER panic (all errors result in deny / fail-closed)

#[cfg_attr(not(windows), allow(unused_imports))]
use ah_sandbox_supervisor_proto::{
    AccessRequest, AccessResponse, Decision, FsOperation, deserialize_message, serialize_message,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Instant;

use crate::path_rewrite::RewriteBypass;

/// A cached access decision with a timestamp.
#[derive(Debug, Clone)]
pub struct CachedDecision {
    /// The decision (Allow or Deny).
    pub decision: Decision,
    /// When this decision was cached.
    pub timestamp: Instant,
}

/// Named pipe client that communicates with the sandbox supervisor.
///
/// The connection is lazily established on first use. The client maintains a
/// local policy cache to avoid repeated IPC for already-approved paths.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct SupervisorClient {
    /// Named pipe path (e.g., `\\.\pipe\ah-sandbox-<session>`).
    pipe_path: String,
    /// Session identifier.
    session_id: String,
    /// Timeout for supervisor responses in milliseconds.
    timeout_ms: u64,
    /// Local policy cache to avoid repeated IPC for already-decided paths.
    cache: RwLock<HashMap<String, CachedDecision>>,
    /// Pre-approved paths (from config / env vars).
    pre_approved: Vec<String>,
    /// Blacklisted paths (always denied, from config / env vars).
    blacklisted: Vec<String>,
    /// Monotonically increasing request ID counter.
    next_id: AtomicU64,
    /// The pipe handle, lazily connected. Protected by a mutex so only one
    /// thread connects / writes at a time.
    pipe_handle: Mutex<Option<PipeHandle>>,
}

/// Wrapper for the raw pipe handle to prevent accidental misuse.
#[cfg(windows)]
struct PipeHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(not(windows))]
struct PipeHandle(());

#[cfg(windows)]
unsafe impl Send for PipeHandle {}

impl SupervisorClient {
    /// Create a new supervisor client.
    pub fn new(
        pipe_path: &str,
        session_id: &str,
        timeout_ms: u64,
        pre_approved: Vec<String>,
        blacklisted: Vec<String>,
    ) -> Self {
        Self {
            pipe_path: pipe_path.to_string(),
            session_id: session_id.to_string(),
            timeout_ms,
            cache: RwLock::new(HashMap::new()),
            pre_approved,
            blacklisted,
            next_id: AtomicU64::new(1),
            pipe_handle: Mutex::new(None),
        }
    }

    /// Check if a path access should be allowed.
    ///
    /// 1. Check blacklist first (always denied)
    /// 2. Check pre-approved paths
    /// 3. Check local cache
    /// 4. If not cached, send request to supervisor and wait
    /// 5. Cache the response
    ///
    /// Returns `true` if allowed, `false` if denied.
    ///
    /// This function NEVER panics. All errors result in deny (fail-closed).
    pub fn check_access(&self, path: &str, operation: FsOperation) -> bool {
        let normalized = normalize_for_cache(path);

        // 1. Check blacklist
        if self.is_blacklisted(&normalized) {
            return false;
        }

        // 2. Check pre-approved paths
        if self.is_pre_approved(&normalized) {
            return true;
        }

        // 3. Check cache
        if let Some(cached) = self.lookup_cache(&normalized) {
            return cached.decision.is_allow();
        }

        // 4. Send request to supervisor
        match self.send_request(&normalized, operation) {
            Ok(response) => {
                let allowed = response.decision.is_allow();
                // 5. Cache the response
                self.update_cache_entry(&normalized, response.decision);
                allowed
            }
            Err(_) => {
                // Supervisor unreachable or error -- fail closed
                false
            }
        }
    }

    /// Update the policy cache for a specific path.
    pub fn update_cache(&self, path: &str, decision: Decision) {
        self.update_cache_entry(&normalize_for_cache(path), decision);
    }

    /// Check if a path is in the blacklist.
    fn is_blacklisted(&self, normalized_path: &str) -> bool {
        for pattern in &self.blacklisted {
            let norm_pattern = normalize_for_cache(pattern);
            if normalized_path == norm_pattern {
                return true;
            }
            let prefix = if norm_pattern.ends_with('\\') {
                norm_pattern.clone()
            } else {
                format!("{norm_pattern}\\")
            };
            if normalized_path.starts_with(&prefix) {
                return true;
            }
        }
        false
    }

    /// Check if a path is pre-approved.
    fn is_pre_approved(&self, normalized_path: &str) -> bool {
        for pattern in &self.pre_approved {
            let norm_pattern = normalize_for_cache(pattern);
            if normalized_path == norm_pattern {
                return true;
            }
            let prefix = if norm_pattern.ends_with('\\') {
                norm_pattern.clone()
            } else {
                format!("{norm_pattern}\\")
            };
            if normalized_path.starts_with(&prefix) {
                return true;
            }
        }
        false
    }

    /// Look up a path in the cache, also checking prefix matches.
    fn lookup_cache(&self, normalized_path: &str) -> Option<CachedDecision> {
        let cache = match self.cache.read() {
            Ok(c) => c,
            Err(_) => return None,
        };

        // Exact match
        if let Some(cached) = cache.get(normalized_path) {
            return Some(cached.clone());
        }

        // Prefix match: find the longest cached prefix that matches.
        let mut best: Option<(usize, &CachedDecision)> = None;
        for (pattern, cached) in cache.iter() {
            let prefix = if pattern.ends_with('\\') {
                pattern.to_string()
            } else {
                format!("{pattern}\\")
            };
            if normalized_path.starts_with(&prefix) && cached.decision.is_allow() {
                match best {
                    Some((prev_len, _)) if pattern.len() <= prev_len => {}
                    _ => {
                        best = Some((pattern.len(), cached));
                    }
                }
            }
        }

        best.map(|(_, cached)| cached.clone())
    }

    /// Insert or update a cache entry.
    fn update_cache_entry(&self, normalized_path: &str, decision: Decision) {
        if let Ok(mut cache) = self.cache.write() {
            cache.insert(
                normalized_path.to_string(),
                CachedDecision {
                    decision,
                    timestamp: Instant::now(),
                },
            );
        }
    }

    /// Send an access request to the supervisor over the named pipe.
    fn send_request(
        &self,
        normalized_path: &str,
        operation: FsOperation,
    ) -> Result<AccessResponse, String> {
        let request = AccessRequest {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            session_id: self.session_id.clone(),
            pid: std::process::id(),
            exe: std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            operation,
            path: normalized_path.to_string(),
            flags: 0,
        };

        let json = serialize_message(&request).map_err(|e| format!("serialize error: {e}"))?;

        // Send and receive under the pipe mutex. Use RewriteBypass to prevent
        // the hooks from intercepting our own named pipe I/O.
        let _bypass = RewriteBypass::enter();

        self.send_and_receive(&json, request.id)
    }

    /// Send a JSON message and receive a response from the named pipe.
    ///
    /// Uses overlapped I/O with `FILE_FLAG_OVERLAPPED` so that `ReadFile` can
    /// be given a real timeout via `WaitForSingleObject` on an event. Without
    /// overlapped mode, `WaitForSingleObject` on a synchronous pipe handle
    /// returns immediately, making the timeout ineffective.
    #[cfg(windows)]
    fn send_and_receive(&self, json: &str, expected_id: u64) -> Result<AccessResponse, String> {
        use windows_sys::Win32::Foundation::{
            CloseHandle, GENERIC_READ, GENERIC_WRITE, WAIT_OBJECT_0, WAIT_TIMEOUT,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, WriteFile,
        };
        use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let mut guard = self.pipe_handle.lock().map_err(|_| "pipe mutex poisoned")?;

        // Close any previously cached handle -- we always open with
        // FILE_FLAG_OVERLAPPED now, but old handles may have been synchronous.
        // Actually, each request reconnects fresh when needed, so we keep the
        // cached handle approach but ensure it was opened with overlapped.
        let handle = match guard.as_ref() {
            Some(ph) => ph.0,
            None => {
                // Connect to the named pipe with FILE_FLAG_OVERLAPPED
                let wide_path: Vec<u16> =
                    self.pipe_path.encode_utf16().chain(std::iter::once(0)).collect();

                let h = unsafe {
                    CreateFileW(
                        wide_path.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED,
                        std::ptr::null_mut(),
                    )
                };

                if h as isize == -1 {
                    return Err(format!(
                        "failed to connect to supervisor pipe: {}",
                        std::io::Error::last_os_error()
                    ));
                }

                *guard = Some(PipeHandle(h));
                h
            }
        };

        // Create an event for overlapped operations
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err("failed to create event for overlapped I/O".to_string());
        }

        // Helper closure: clean up event and optionally reset pipe handle
        let cleanup = |guard: &mut Option<PipeHandle>, close_pipe: bool| {
            unsafe {
                CloseHandle(event);
            }
            if close_pipe {
                if let Some(ph) = guard.take() {
                    unsafe {
                        CloseHandle(ph.0);
                    }
                }
            }
        };

        // ── Write the request (overlapped) ──────────────────────────────
        let data = json.as_bytes();
        let mut write_overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        write_overlapped.hEvent = event;

        let mut bytes_written = 0u32;
        let ok = unsafe {
            WriteFile(
                handle,
                data.as_ptr(),
                data.len() as u32,
                &mut bytes_written,
                &mut write_overlapped,
            )
        };

        if ok == 0 {
            let err = std::io::Error::last_os_error();
            // ERROR_IO_PENDING (997) means the write is in progress
            if err.raw_os_error() != Some(997) {
                cleanup(&mut guard, true);
                return Err(format!("write to supervisor pipe failed: {err}"));
            }

            // Wait for the write to complete (generous 10s timeout for writes)
            let wait = unsafe { WaitForSingleObject(event, 10_000) };
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    CancelIoEx(handle, &write_overlapped);
                }
                cleanup(&mut guard, true);
                return Err("write to supervisor pipe timed out".to_string());
            }

            // Get actual bytes written
            let ok =
                unsafe { GetOverlappedResult(handle, &write_overlapped, &mut bytes_written, 0) };
            if ok == 0 {
                cleanup(&mut guard, true);
                return Err(format!(
                    "write overlapped result failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }

        // Flush
        unsafe {
            windows_sys::Win32::Storage::FileSystem::FlushFileBuffers(handle);
        }

        // ── Read the response (overlapped with real timeout) ────────────
        // Reset the event for the read operation
        unsafe {
            windows_sys::Win32::System::Threading::ResetEvent(event);
        }

        let mut buf = [0u8; 8192];
        let mut read_overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        read_overlapped.hEvent = event;

        let mut bytes_read = 0u32;
        let ok = unsafe {
            ReadFile(
                handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_read,
                &mut read_overlapped,
            )
        };

        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(997) {
                // Not ERROR_IO_PENDING -- real error
                cleanup(&mut guard, true);
                return Err(format!("read from supervisor pipe failed: {err}"));
            }

            // Wait for the read with the actual configured timeout
            let wait = unsafe { WaitForSingleObject(event, self.timeout_ms as u32) };
            if wait == WAIT_TIMEOUT {
                // Real timeout -- cancel the pending read and close the pipe
                unsafe {
                    CancelIoEx(handle, &read_overlapped);
                }
                cleanup(&mut guard, true);
                return Err("supervisor response timed out".to_string());
            }
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    CancelIoEx(handle, &read_overlapped);
                }
                cleanup(&mut guard, true);
                return Err(format!("wait for read failed: wait_result={wait}"));
            }

            // Get actual bytes read
            let ok = unsafe { GetOverlappedResult(handle, &read_overlapped, &mut bytes_read, 0) };
            if ok == 0 || bytes_read == 0 {
                cleanup(&mut guard, true);
                return Err(format!(
                    "read overlapped result failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }

        // Clean up the event (but keep the pipe handle for reuse)
        unsafe {
            CloseHandle(event);
        }

        if bytes_read == 0 {
            if let Some(ph) = guard.take() {
                unsafe {
                    CloseHandle(ph.0);
                }
            }
            return Err("read from supervisor pipe returned 0 bytes".to_string());
        }

        let response_str = String::from_utf8(buf[..bytes_read as usize].to_vec())
            .map_err(|e| format!("invalid UTF-8 from supervisor: {e}"))?;

        let response: AccessResponse =
            deserialize_message(&response_str).map_err(|e| format!("invalid response: {e}"))?;

        if response.id != expected_id {
            return Err(format!(
                "response ID mismatch: expected {expected_id}, got {}",
                response.id
            ));
        }

        Ok(response)
    }

    #[cfg(not(windows))]
    fn send_and_receive(&self, _json: &str, _expected_id: u64) -> Result<AccessResponse, String> {
        Err("named pipes not supported on this platform".to_string())
    }
}

impl Drop for SupervisorClient {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Ok(mut guard) = self.pipe_handle.lock() {
            if let Some(ph) = guard.take() {
                unsafe {
                    windows_sys::Win32::Foundation::CloseHandle(ph.0);
                }
            }
        }
    }
}

/// Normalize a path for cache lookups (case-insensitive, backslash-normalized).
fn normalize_for_cache(path: &str) -> String {
    let mut normalized = path.to_ascii_uppercase().replace('/', "\\");

    // Remove trailing backslash unless it's a root path like "C:\"
    if normalized.len() > 3 && normalized.ends_with('\\') {
        normalized.pop();
    }

    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_client() -> SupervisorClient {
        SupervisorClient::new(
            r"\\.\pipe\ah-sandbox-test",
            "test",
            5000,
            vec![r"C:\allowed".to_string()],
            vec![r"C:\blocked".to_string()],
        )
    }

    #[test]
    fn test_pre_approved_check() {
        let client = make_client();
        assert!(client.check_access(r"C:\allowed\file.txt", FsOperation::Open));
        assert!(client.check_access(r"C:\allowed\sub\dir\file.txt", FsOperation::Open));
    }

    #[test]
    fn test_blacklisted_check() {
        let client = make_client();
        assert!(!client.check_access(r"C:\blocked\secret.txt", FsOperation::Open));
        assert!(!client.check_access(r"C:\blocked\sub\secret.txt", FsOperation::Open));
    }

    #[test]
    fn test_cache_hit() {
        let client = make_client();
        client.update_cache(r"C:\cached\dir", Decision::Allow);

        // Exact match
        let cached = client.lookup_cache(&normalize_for_cache(r"C:\cached\dir"));
        assert!(cached.is_some());
        assert!(cached.is_some_and(|c| c.decision.is_allow()));

        // Prefix match
        let cached = client.lookup_cache(&normalize_for_cache(r"C:\cached\dir\file.txt"));
        assert!(cached.is_some());
        assert!(cached.is_some_and(|c| c.decision.is_allow()));
    }

    #[test]
    fn test_cache_miss() {
        let client = make_client();
        let cached = client.lookup_cache(&normalize_for_cache(r"C:\unknown\path.txt"));
        assert!(cached.is_none());
    }

    #[test]
    fn test_normalize_for_cache() {
        assert_eq!(
            normalize_for_cache(r"C:\Users\Test\File.txt"),
            r"C:\USERS\TEST\FILE.TXT"
        );
        assert_eq!(
            normalize_for_cache("C:/Users/Test/File.txt"),
            r"C:\USERS\TEST\FILE.TXT"
        );
        // Trailing backslash preserved for root
        assert_eq!(normalize_for_cache(r"C:\"), r"C:\");
        // Trailing backslash removed for non-root
        assert_eq!(normalize_for_cache(r"C:\Users\"), r"C:\USERS");
    }

    #[test]
    fn test_blacklist_exact_match() {
        let client = SupervisorClient::new(
            r"\\.\pipe\test",
            "test",
            5000,
            vec![],
            vec![r"C:\secret\file.txt".to_string()],
        );
        assert!(client.is_blacklisted(&normalize_for_cache(r"C:\secret\file.txt")));
        assert!(!client.is_blacklisted(&normalize_for_cache(r"C:\secret\other.txt")));
    }
}
