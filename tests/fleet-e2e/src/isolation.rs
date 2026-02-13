// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test isolation helpers for port allocation and temporary directories.
//!
//! This module provides utilities to ensure tests run in isolated environments
//! without resource conflicts.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use tokio::net::TcpListener;

/// Atomic counter for generating unique port offsets when multiple allocations
/// happen in quick succession.
static PORT_COUNTER: AtomicU16 = AtomicU16::new(0);

/// Allocate an available port by asking the OS.
///
/// This works by binding to port 0, which causes the OS to assign an
/// available port, then immediately releasing the socket and returning
/// the assigned port number.
///
/// # Returns
///
/// An available port number that can be used for a test server.
///
/// # Race Condition Caveat
///
/// There's a small race window between releasing the socket and the
/// test server binding to the port. In practice, this is rarely an issue
/// because:
/// 1. The OS typically doesn't immediately reuse recently-freed ports
/// 2. Tests start their servers immediately after allocation
///
/// # Example
///
/// ```no_run
/// use fleet_e2e::allocate_port;
///
/// # async fn example() -> anyhow::Result<()> {
/// let port = allocate_port().await?;
/// println!("Allocated port: {}", port);
/// # Ok(())
/// # }
/// ```
pub async fn allocate_port() -> Result<u16> {
    // Bind to port 0 to get an OS-assigned available port
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("Failed to bind to port 0 for port allocation")?;

    // Get the assigned port
    let addr = listener.local_addr().context("Failed to get local address")?;
    let port = addr.port();

    // Drop the listener to release the port
    drop(listener);

    // Increment counter to help with debugging if needed
    PORT_COUNTER.fetch_add(1, Ordering::Relaxed);

    Ok(port)
}

/// Allocate multiple unique ports.
///
/// This is useful when a test needs multiple ports (e.g., for REST API,
/// QUIC listener, and SSH ports).
///
/// # Arguments
///
/// * `count` - Number of ports to allocate
///
/// # Returns
///
/// A vector of available port numbers.
pub async fn allocate_ports(count: usize) -> Result<Vec<u16>> {
    let mut ports = Vec::with_capacity(count);
    for _ in 0..count {
        ports.push(allocate_port().await?);
    }
    Ok(ports)
}

/// Check if a port is available by attempting to bind to it.
///
/// # Arguments
///
/// * `port` - The port number to check
///
/// # Returns
///
/// `true` if the port is available, `false` otherwise.
#[allow(dead_code)] // Used in tests
pub async fn is_port_available(port: u16) -> bool {
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
    TcpListener::bind(addr).await.is_ok()
}

/// Handle for a temporary directory that optionally preserves on drop.
///
/// This wrapper around `tempfile::TempDir` adds the ability to preserve
/// the directory on drop (useful for debugging failed tests).
#[derive(Debug)]
pub struct TempDirHandle {
    /// The inner TempDir, wrapped in Option to allow taking ownership.
    inner: Option<tempfile::TempDir>,
    /// Cached path for when inner is taken.
    cached_path: PathBuf,
    preserve: bool,
    label: String,
}

impl TempDirHandle {
    /// Create a new temporary directory with a label.
    pub fn new(label: impl Into<String>) -> Result<Self> {
        let inner = tempfile::TempDir::new().context("Failed to create temp directory")?;
        let cached_path = inner.path().to_path_buf();
        Ok(Self {
            inner: Some(inner),
            cached_path,
            preserve: false,
            label: label.into(),
        })
    }

    /// Create a temp directory with a specific prefix.
    pub fn with_prefix(prefix: impl AsRef<str>, label: impl Into<String>) -> Result<Self> {
        let inner = tempfile::Builder::new()
            .prefix(prefix.as_ref())
            .tempdir()
            .context("Failed to create temp directory with prefix")?;
        let cached_path = inner.path().to_path_buf();
        Ok(Self {
            inner: Some(inner),
            cached_path,
            preserve: false,
            label: label.into(),
        })
    }

    /// Mark this directory to be preserved on drop.
    ///
    /// When preserved, the directory will not be deleted when the handle
    /// is dropped. The path will be logged for inspection.
    pub fn preserve(mut self) -> Self {
        self.preserve = true;
        self
    }

    /// Set whether to preserve based on a condition.
    pub fn preserve_if(mut self, condition: bool) -> Self {
        self.preserve = condition;
        self
    }

    /// Get the path to the temporary directory.
    pub fn path(&self) -> &Path {
        &self.cached_path
    }

    /// Get the label for this temporary directory.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Convert to a PathBuf, consuming the handle.
    ///
    /// The directory will be preserved (not deleted) when using this method.
    pub fn into_path(mut self) -> PathBuf {
        // Take the inner TempDir and use keep() to prevent deletion
        if let Some(inner) = self.inner.take() {
            let _ = inner.keep();
        }
        self.cached_path.clone()
    }

    /// Create a subdirectory within this temp directory.
    pub fn create_subdir(&self, name: &str) -> Result<PathBuf> {
        let subdir = self.path().join(name);
        std::fs::create_dir_all(&subdir)
            .with_context(|| format!("Failed to create subdirectory: {}", subdir.display()))?;
        Ok(subdir)
    }
}

impl Drop for TempDirHandle {
    fn drop(&mut self) {
        if self.preserve {
            // Preserve the directory by keeping it
            if let Some(inner) = self.inner.take() {
                let path = inner.path().to_path_buf();
                let _ = inner.keep();
                tracing::info!(
                    "Preserving temp directory '{}': {}",
                    self.label,
                    path.display()
                );
            }
        }
        // If not preserved, the TempDir will clean up on its own drop
    }
}

impl AsRef<Path> for TempDirHandle {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

/// Create a temporary directory for test isolation.
///
/// This is a convenience function that creates a `TempDirHandle` with
/// a fleet-e2e prefix.
///
/// # Arguments
///
/// * `label` - A descriptive label for the directory (for logging)
///
/// # Returns
///
/// A `TempDirHandle` that will be cleaned up on drop (unless preserved).
pub fn create_temp_dir(label: impl Into<String>) -> Result<TempDirHandle> {
    TempDirHandle::with_prefix("fleet-e2e-", label)
}

/// Stub for Mutagen project isolation.
///
/// In future milestones, this will manage isolated Mutagen sync sessions
/// for each test. Currently a placeholder.
#[derive(Debug)]
pub struct MutagenProjectHandle {
    /// Unique project identifier.
    pub project_id: String,
    /// Project directory.
    pub project_dir: PathBuf,
}

impl MutagenProjectHandle {
    /// Create a stub Mutagen project handle.
    ///
    /// Note: This is a placeholder. Real Mutagen integration will be added
    /// in a future milestone.
    pub fn stub(project_id: impl Into<String>, project_dir: PathBuf) -> Self {
        Self {
            project_id: project_id.into(),
            project_dir,
        }
    }

    /// Check if the project is active (stub always returns false).
    pub fn is_active(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_allocate_port() {
        let port = allocate_port().await.expect("Should allocate port");
        // Port should be in valid range (OS typically assigns high ports)
        assert!(port > 0);
        assert!(port > 1024, "Port should be unprivileged");
    }

    #[tokio::test]
    async fn test_allocate_multiple_ports() {
        let ports = allocate_ports(5).await.expect("Should allocate 5 ports");
        assert_eq!(ports.len(), 5);

        // All ports should be unique
        let mut sorted = ports.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 5, "All ports should be unique");
    }

    #[tokio::test]
    async fn test_is_port_available() {
        // Allocate a port
        let port = allocate_port().await.expect("Should allocate port");

        // The port should be available (we released it)
        assert!(is_port_available(port).await);

        // Bind to it to make it unavailable
        let listener = TcpListener::bind(format!("127.0.0.1:{}", port))
            .await
            .expect("Should bind to allocated port");

        // Now it should not be available
        assert!(!is_port_available(port).await);

        // Release it
        drop(listener);

        // Should be available again
        assert!(is_port_available(port).await);
    }

    #[test]
    fn test_temp_dir_handle() {
        let handle = create_temp_dir("test").expect("Should create temp dir");
        assert!(handle.path().exists());
        let label = handle.label().to_string();
        assert_eq!(label, "test");
    }

    #[test]
    fn test_temp_dir_subdir() {
        let handle = create_temp_dir("test").expect("Should create temp dir");
        let subdir = handle.create_subdir("workspace").expect("Should create subdir");
        assert!(subdir.exists());
        assert!(subdir.ends_with("workspace"));
    }
}
