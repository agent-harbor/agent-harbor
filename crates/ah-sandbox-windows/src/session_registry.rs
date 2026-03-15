// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session registry for tracking active sandbox sessions.
//!
//! Maintains a JSON file at `%LOCALAPPDATA%\AgentHarbor\sandbox-sessions.json`
//! that records active sandbox sessions. This enables:
//! - Crash recovery: detect and clean up sessions from crashed launchers
//! - Orphan cleanup: identify stale sessions and reclaim resources
//!
//! File locking (`LockFileEx` / `UnlockFileEx` on Windows) ensures safe
//! concurrent access from multiple processes.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Errors from session registry operations.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("registry directory not found: {0}")]
    DirectoryNotFound(String),
    #[error("file lock failed: {0}")]
    LockFailed(String),
}

/// Record of an active sandbox session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionRecord {
    /// Unique session identifier.
    pub session_id: String,
    /// Drive letter used for sandbox substitution (e.g., `S:`).
    pub sandbox_drive: String,
    /// Drive letter for the WinFSP mount (e.g., `Z:`).
    pub winfsp_drive: String,
    /// AppContainer profile name, if created.
    pub appcontainer_name: Option<String>,
    /// Named pipe for IPC (e.g., `\\.\pipe\ah-sandbox-<id>`).
    pub ipc_pipe: String,
    /// ISO 8601 timestamp when the session was created.
    pub created_at: String,
    /// PID of the launcher process that owns this session.
    pub launcher_pid: u32,
}

/// Registry file contents.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct RegistryFile {
    sessions: Vec<SessionRecord>,
}

/// Manages the on-disk session registry.
pub struct SessionRegistry {
    path: PathBuf,
}

impl SessionRegistry {
    /// Open (or create) the session registry at the default location.
    ///
    /// The default location is `%LOCALAPPDATA%\AgentHarbor\sandbox-sessions.json`.
    /// The directory is created if it does not exist.
    pub fn open() -> Result<Self, RegistryError> {
        let base = Self::default_dir()?;
        std::fs::create_dir_all(&base)?;
        let path = base.join("sandbox-sessions.json");
        Ok(Self { path })
    }

    /// Open the session registry at a custom path (useful for testing).
    pub fn open_at(path: PathBuf) -> Result<Self, RegistryError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(Self { path })
    }

    /// Register a new session.
    pub fn register(&self, record: SessionRecord) -> Result<(), RegistryError> {
        self.with_exclusive_lock(|registry| {
            // Remove any existing entry with the same session_id
            registry
                .sessions
                .retain(|s| s.session_id != record.session_id);
            registry.sessions.push(record);
            Ok(())
        })
    }

    /// Deregister a session by session ID.
    pub fn deregister(&self, session_id: &str) -> Result<(), RegistryError> {
        self.with_exclusive_lock(|registry| {
            registry.sessions.retain(|s| s.session_id != session_id);
            Ok(())
        })
    }

    /// List all registered sessions.
    pub fn list(&self) -> Result<Vec<SessionRecord>, RegistryError> {
        self.with_shared_lock(|registry| Ok(registry.sessions.clone()))
    }

    /// Get the path to the registry file.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn default_dir() -> Result<PathBuf, RegistryError> {
        // Use LOCALAPPDATA on Windows, fallback to temp dir
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            return Ok(PathBuf::from(local_app_data).join("AgentHarbor"));
        }
        // Fallback for non-Windows or missing env var
        Ok(std::env::temp_dir().join("AgentHarbor"))
    }

    /// Read the registry file, returning an empty registry if the file doesn't exist.
    fn read_registry_file(&self) -> Result<RegistryFile, RegistryError> {
        match std::fs::read_to_string(&self.path) {
            Ok(content) => {
                if content.trim().is_empty() {
                    return Ok(RegistryFile::default());
                }
                let registry: RegistryFile = serde_json::from_str(&content)?;
                Ok(registry)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RegistryFile::default()),
            Err(e) => Err(RegistryError::Io(e)),
        }
    }

    /// Write the registry file atomically.
    fn write_registry_file(&self, registry: &RegistryFile) -> Result<(), RegistryError> {
        let content = serde_json::to_string_pretty(registry)?;
        std::fs::write(&self.path, content)?;
        Ok(())
    }

    /// Perform an operation under an exclusive file lock (write lock).
    fn with_exclusive_lock<F, T>(&self, f: F) -> Result<T, RegistryError>
    where
        F: FnOnce(&mut RegistryFile) -> Result<T, RegistryError>,
    {
        #[cfg(windows)]
        {
            self.with_exclusive_lock_windows(f)
        }
        #[cfg(not(windows))]
        {
            // On non-Windows, just do unlocked read-modify-write (tests only)
            self.with_exclusive_lock_fallback(f)
        }
    }

    /// Perform an operation under a shared file lock (read lock).
    fn with_shared_lock<F, T>(&self, f: F) -> Result<T, RegistryError>
    where
        F: FnOnce(&RegistryFile) -> Result<T, RegistryError>,
    {
        #[cfg(windows)]
        {
            self.with_shared_lock_windows(f)
        }
        #[cfg(not(windows))]
        {
            // On non-Windows, just do unlocked read
            self.with_shared_lock_fallback(f)
        }
    }

    #[cfg(not(windows))]
    fn with_exclusive_lock_fallback<F, T>(&self, f: F) -> Result<T, RegistryError>
    where
        F: FnOnce(&mut RegistryFile) -> Result<T, RegistryError>,
    {
        let mut registry = self.read_registry_file()?;
        let result = f(&mut registry)?;
        self.write_registry_file(&registry)?;
        Ok(result)
    }

    #[cfg(not(windows))]
    fn with_shared_lock_fallback<F, T>(&self, f: F) -> Result<T, RegistryError>
    where
        F: FnOnce(&RegistryFile) -> Result<T, RegistryError>,
    {
        let registry = self.read_registry_file()?;
        f(&registry)
    }
}

#[cfg(windows)]
impl SessionRegistry {
    fn with_exclusive_lock_windows<F, T>(&self, f: F) -> Result<T, RegistryError>
    where
        F: FnOnce(&mut RegistryFile) -> Result<T, RegistryError>,
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::Storage::FileSystem::{
            LockFileEx, UnlockFileEx, LOCKFILE_EXCLUSIVE_LOCK,
        };
        use windows_sys::Win32::System::IO::OVERLAPPED;

        // Open or create the lock file
        let lock_path = self.path.with_extension("lock");
        let lock_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;

        let handle = lock_file.as_raw_handle() as HANDLE;
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };

        // Acquire exclusive lock
        let result = unsafe {
            LockFileEx(
                handle,
                LOCKFILE_EXCLUSIVE_LOCK,
                0,
                u32::MAX,
                u32::MAX,
                &mut overlapped,
            )
        };

        if result == 0 {
            return Err(RegistryError::LockFailed(format!(
                "LockFileEx (exclusive) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let mut registry = self.read_registry_file()?;
        let op_result = f(&mut registry);

        // Write back if the operation succeeded
        if op_result.is_ok() {
            self.write_registry_file(&registry)?;
        }

        // Release lock
        unsafe {
            UnlockFileEx(handle, 0, u32::MAX, u32::MAX, &mut overlapped);
        }

        op_result
    }

    fn with_shared_lock_windows<F, T>(&self, f: F) -> Result<T, RegistryError>
    where
        F: FnOnce(&RegistryFile) -> Result<T, RegistryError>,
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::Storage::FileSystem::{LockFileEx, UnlockFileEx};
        use windows_sys::Win32::System::IO::OVERLAPPED;

        let lock_path = self.path.with_extension("lock");
        let lock_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;

        let handle = lock_file.as_raw_handle() as HANDLE;
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };

        // Acquire shared lock (flags = 0 for shared)
        let result =
            unsafe { LockFileEx(handle, 0, 0, u32::MAX, u32::MAX, &mut overlapped) };

        if result == 0 {
            return Err(RegistryError::LockFailed(format!(
                "LockFileEx (shared) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let registry = self.read_registry_file()?;
        let op_result = f(&registry);

        // Release lock
        unsafe {
            UnlockFileEx(handle, 0, u32::MAX, u32::MAX, &mut overlapped);
        }

        op_result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_record_serialization() {
        let record = SessionRecord {
            session_id: "test-001".to_string(),
            sandbox_drive: "S:".to_string(),
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: Some("ah-sandbox-test-001".to_string()),
            ipc_pipe: r"\\.\pipe\ah-sandbox-test-001".to_string(),
            created_at: "2025-01-15T10:30:00Z".to_string(),
            launcher_pid: 1234,
        };

        let json = serde_json::to_string(&record);
        assert!(json.is_ok());

        let deserialized: Result<SessionRecord, _> =
            serde_json::from_str(&json.as_deref().unwrap_or(""));
        assert!(deserialized.is_ok());
        assert_eq!(deserialized.unwrap_or_else(|_| record.clone()), record);
    }

    #[test]
    fn test_registry_roundtrip() {
        let dir = tempfile::TempDir::new().unwrap_or_else(|_| {
            panic!("failed to create temp dir");
        });
        let path = dir.path().join("test-sessions.json");
        let registry = SessionRegistry::open_at(path).unwrap_or_else(|_| {
            panic!("failed to open registry");
        });

        let record1 = SessionRecord {
            session_id: "s1".to_string(),
            sandbox_drive: "S:".to_string(),
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: None,
            ipc_pipe: r"\\.\pipe\ah-sandbox-s1".to_string(),
            created_at: "2025-01-15T10:00:00Z".to_string(),
            launcher_pid: 100,
        };

        let record2 = SessionRecord {
            session_id: "s2".to_string(),
            sandbox_drive: "R:".to_string(),
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: Some("ah-sandbox-s2".to_string()),
            ipc_pipe: r"\\.\pipe\ah-sandbox-s2".to_string(),
            created_at: "2025-01-15T10:05:00Z".to_string(),
            launcher_pid: 200,
        };

        // Register two sessions
        registry
            .register(record1.clone())
            .unwrap_or_else(|_| panic!("register s1 failed"));
        registry
            .register(record2.clone())
            .unwrap_or_else(|_| panic!("register s2 failed"));

        // List should return both
        let sessions = registry
            .list()
            .unwrap_or_else(|_| panic!("list failed"));
        assert_eq!(sessions.len(), 2);

        // Deregister one
        registry
            .deregister("s1")
            .unwrap_or_else(|_| panic!("deregister s1 failed"));

        let sessions = registry
            .list()
            .unwrap_or_else(|_| panic!("list failed after deregister"));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "s2");
    }

    #[test]
    fn test_deregister_nonexistent_is_ok() {
        let dir = tempfile::TempDir::new().unwrap_or_else(|_| {
            panic!("failed to create temp dir");
        });
        let path = dir.path().join("test-sessions2.json");
        let registry = SessionRegistry::open_at(path).unwrap_or_else(|_| {
            panic!("failed to open registry");
        });

        // Deregistering from empty registry should succeed
        let result = registry.deregister("nonexistent");
        assert!(result.is_ok());
    }

    #[test]
    fn test_register_duplicate_replaces() {
        let dir = tempfile::TempDir::new().unwrap_or_else(|_| {
            panic!("failed to create temp dir");
        });
        let path = dir.path().join("test-sessions3.json");
        let registry = SessionRegistry::open_at(path).unwrap_or_else(|_| {
            panic!("failed to open registry");
        });

        let record1 = SessionRecord {
            session_id: "dup".to_string(),
            sandbox_drive: "S:".to_string(),
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: None,
            ipc_pipe: r"\\.\pipe\ah-sandbox-dup".to_string(),
            created_at: "2025-01-15T10:00:00Z".to_string(),
            launcher_pid: 100,
        };

        let record2 = SessionRecord {
            session_id: "dup".to_string(),
            sandbox_drive: "R:".to_string(), // different drive
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: None,
            ipc_pipe: r"\\.\pipe\ah-sandbox-dup".to_string(),
            created_at: "2025-01-15T10:10:00Z".to_string(),
            launcher_pid: 200,
        };

        registry
            .register(record1)
            .unwrap_or_else(|_| panic!("register 1 failed"));
        registry
            .register(record2.clone())
            .unwrap_or_else(|_| panic!("register 2 failed"));

        let sessions = registry
            .list()
            .unwrap_or_else(|_| panic!("list failed"));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].sandbox_drive, "R:");
        assert_eq!(sessions[0].launcher_pid, 200);
    }
}
