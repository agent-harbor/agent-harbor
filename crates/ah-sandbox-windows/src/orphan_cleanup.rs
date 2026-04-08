// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Orphan cleanup for stale sandbox sessions.
//!
//! Discovers sessions in the registry whose launcher process has exited
//! (crashed or was killed) and cleans up their resources:
//! - Removes drive substitutions
//! - Deletes AppContainer profiles
//! - Deregisters from the session registry

#![deny(clippy::unwrap_used, clippy::expect_used)]

use crate::session_registry::{RegistryError, SessionRecord, SessionRegistry};

/// Errors from orphan cleanup operations.
#[derive(Debug, thiserror::Error)]
pub enum CleanupError {
    #[error("registry error: {0}")]
    Registry(#[from] RegistryError),
    #[error("cleanup error: {0}")]
    Cleanup(String),
}

/// Result of an orphan cleanup operation.
#[derive(Debug, Default)]
pub struct CleanupResult {
    /// Number of orphaned sessions that were cleaned up.
    pub sessions_cleaned: u32,
    /// Errors encountered during cleanup (non-fatal per-session errors).
    pub errors: Vec<String>,
}

/// Check if a process with the given PID is still running.
#[cfg(windows)]
fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    if pid == 0 {
        return false;
    }

    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        // Cannot open the process — it's gone or we lack permissions.
        // If we lack permissions, the process is alive but we can't manage
        // it anyway, so treat as not-orphaned (alive).
        let err = std::io::Error::last_os_error();
        // ERROR_ACCESS_DENIED = 5 — process exists but we can't open it
        if err.raw_os_error() == Some(5) {
            return true;
        }
        return false;
    }

    // Check if process has exited (wait with zero timeout)
    let result = unsafe { WaitForSingleObject(handle, 0) };
    unsafe {
        CloseHandle(handle);
    }

    // WAIT_TIMEOUT means the process is still running
    result == WAIT_TIMEOUT
}

#[cfg(not(windows))]
fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    // On Linux, check /proc/<pid>
    #[cfg(target_os = "linux")]
    {
        return std::path::Path::new(&format!("/proc/{pid}")).exists();
    }

    // On macOS (and other Unix without /proc), use `kill -0` to check if the
    // process exists. Signal 0 doesn't send anything — it just validates the PID.
    #[cfg(not(target_os = "linux"))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Clean up resources for a single orphaned session.
fn cleanup_session(record: &SessionRecord, errors: &mut Vec<String>) {
    // 1. Remove drive substitution
    if let Err(e) = crate::drive_subst::remove_drive_substitution(&record.sandbox_drive) {
        errors.push(format!(
            "session {}: drive subst removal failed: {e}",
            record.session_id
        ));
    }

    // 2. Delete AppContainer profile if present
    if let Some(ref name) = record.appcontainer_name {
        if let Err(e) = crate::appcontainer::delete_appcontainer_profile(name) {
            errors.push(format!(
                "session {}: AppContainer delete failed: {e}",
                record.session_id
            ));
        }
    }
}

/// Discover and clean up orphaned sandbox sessions.
///
/// An orphaned session is one whose launcher PID is no longer running.
/// For each orphaned session:
/// 1. Remove drive substitution
/// 2. Delete AppContainer profile (if any)
/// 3. Deregister from the session registry
///
/// Non-fatal errors (e.g., a drive letter already removed) are collected
/// in `CleanupResult::errors` rather than failing the whole operation.
pub fn cleanup_orphaned_sessions() -> Result<CleanupResult, CleanupError> {
    let registry = SessionRegistry::open()?;
    cleanup_orphaned_sessions_with_registry(&registry)
}

/// Clean up orphaned sessions using a specific registry instance.
///
/// This is the testable inner function.
pub fn cleanup_orphaned_sessions_with_registry(
    registry: &SessionRegistry,
) -> Result<CleanupResult, CleanupError> {
    let sessions = registry.list()?;
    let mut result = CleanupResult::default();

    for session in &sessions {
        if !is_process_alive(session.launcher_pid) {
            // Session is orphaned — clean it up
            cleanup_session(session, &mut result.errors);

            // Deregister from the registry
            if let Err(e) = registry.deregister(&session.session_id) {
                result.errors.push(format!(
                    "session {}: deregister failed: {e}",
                    session.session_id
                ));
            } else {
                result.sessions_cleaned += 1;
            }
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_registry::SessionRecord;

    fn make_record(session_id: &str, pid: u32) -> SessionRecord {
        SessionRecord {
            session_id: session_id.to_string(),
            sandbox_drive: "S:".to_string(),
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: None,
            ipc_pipe: format!(r"\\.\pipe\ah-sandbox-{session_id}"),
            created_at: "2025-01-15T10:00:00Z".to_string(),
            launcher_pid: pid,
        }
    }

    #[test]
    fn test_cleanup_detects_dead_pid() {
        let dir = tempfile::TempDir::new().unwrap_or_else(|_| {
            panic!("failed to create temp dir");
        });
        let path = dir.path().join("orphan-test.json");
        let registry = SessionRegistry::open_at(path).unwrap_or_else(|_| {
            panic!("failed to open registry");
        });

        // Register a session with a PID that definitely doesn't exist
        // (PID 4294967295 is u32::MAX, extremely unlikely to be running)
        let dead_record = make_record("dead-session", u32::MAX);
        registry.register(dead_record).unwrap_or_else(|_| panic!("register failed"));

        // Register a session with the current process PID (alive)
        let alive_record = make_record("alive-session", std::process::id());
        registry.register(alive_record).unwrap_or_else(|_| panic!("register failed"));

        let result = cleanup_orphaned_sessions_with_registry(&registry)
            .unwrap_or_else(|_| panic!("cleanup failed"));

        // The dead session should have been cleaned up
        assert_eq!(result.sessions_cleaned, 1);

        // Only the alive session should remain
        let remaining = registry.list().unwrap_or_else(|_| panic!("list failed"));
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].session_id, "alive-session");
    }

    #[test]
    fn test_cleanup_empty_registry() {
        let dir = tempfile::TempDir::new().unwrap_or_else(|_| {
            panic!("failed to create temp dir");
        });
        let path = dir.path().join("empty-test.json");
        let registry = SessionRegistry::open_at(path).unwrap_or_else(|_| {
            panic!("failed to open registry");
        });

        let result = cleanup_orphaned_sessions_with_registry(&registry)
            .unwrap_or_else(|_| panic!("cleanup failed"));

        assert_eq!(result.sessions_cleaned, 0);
        assert!(result.errors.is_empty());
    }
}
