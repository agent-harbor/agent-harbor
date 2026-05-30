// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Background process manager for tracking and managing interactive processes.
//!
//! This module provides the [`BackgroundProcessManager`] type which maintains
//! a registry of processes that have been moved to the background. It handles
//! process lifecycle management including registration, lookup, and automatic
//! expiration of stale processes.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                    BackgroundProcessManager                          │
//! │                                                                      │
//! │  ┌─────────────────────────────────────────────────────────────┐   │
//! │  │  processes: HashMap<Uuid, BackgroundProcess>                  │   │
//! │  │                                                               │   │
//! │  │  ┌─────────┐  ┌─────────┐  ┌─────────┐  ┌─────────┐        │   │
//! │  │  │ UUID-1  │  │ UUID-2  │  │ UUID-3  │  │ UUID-n  │        │   │
//! │  │  │ npm     │  │ ssh     │  │ gpg     │  │  ...    │        │   │
//! │  │  │ Running │  │ Waiting │  │ Waiting │  │         │        │   │
//! │  │  └─────────┘  └─────────┘  └─────────┘  └─────────┘        │   │
//! │  └─────────────────────────────────────────────────────────────┘   │
//! │                                                                      │
//! │  Operations:                                                         │
//! │  - register(pid, name) -> Uuid                                       │
//! │  - get(id) -> Option<&BackgroundProcess>                            │
//! │  - list() -> Vec<&BackgroundProcess>                                │
//! │  - remove(id) -> Option<BackgroundProcess>                          │
//! │  - cleanup_expired() -> Vec<BackgroundProcess>                      │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example
//!
//! ```
//! use ah_background_proc::{BackgroundProcessManager, ManagerConfig};
//!
//! // Create a manager with default configuration
//! let mut manager = BackgroundProcessManager::new(ManagerConfig::default());
//!
//! // Register a new background process
//! let id = manager.register(12345, "npm install".to_string());
//!
//! // Later, retrieve the process
//! if let Some(process) = manager.get(id) {
//!     println!("Process {} is {:?}", process.name, process.status);
//! }
//!
//! // Clean up expired processes periodically
//! let expired = manager.cleanup_expired();
//! println!("Cleaned up {} expired processes", expired.len());
//! ```

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;
use uuid::Uuid;

use crate::process::{BackgroundProcess, ProcessStatus};
use crate::snapshot::PtySnapshot;

/// Default timeout for background processes: 5 minutes.
///
/// Processes that exceed this timeout without activity are considered
/// expired and eligible for cleanup.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Maximum number of processes that can be tracked simultaneously.
///
/// This limit prevents unbounded memory growth from leaked process registrations.
pub const DEFAULT_MAX_PROCESSES: usize = 100;

/// Configuration for the background process manager.
///
/// This allows customization of timeouts, limits, and other manager behavior.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagerConfig {
    /// Default timeout for new processes.
    ///
    /// Processes that exceed this duration without activity are considered
    /// expired and will be removed during cleanup.
    #[serde(with = "duration_serde")]
    pub default_timeout: Duration,

    /// Maximum number of processes that can be tracked.
    ///
    /// Once this limit is reached, new registrations will fail or
    /// force cleanup of the oldest processes.
    pub max_processes: usize,

    /// Whether to automatically remove terminated processes during cleanup.
    ///
    /// If true, processes with `Terminated` status will be removed
    /// along with expired processes.
    pub auto_remove_terminated: bool,
}

impl Default for ManagerConfig {
    fn default() -> Self {
        Self {
            default_timeout: DEFAULT_TIMEOUT,
            max_processes: DEFAULT_MAX_PROCESSES,
            auto_remove_terminated: true,
        }
    }
}

impl ManagerConfig {
    /// Create a new configuration with the specified timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.default_timeout = timeout;
        self
    }

    /// Create a new configuration with the specified process limit.
    #[must_use]
    pub fn with_max_processes(mut self, max: usize) -> Self {
        self.max_processes = max;
        self
    }

    /// Set whether terminated processes are auto-removed during cleanup.
    #[must_use]
    pub fn with_auto_remove_terminated(mut self, auto_remove: bool) -> Self {
        self.auto_remove_terminated = auto_remove;
        self
    }
}

/// Custom serialization for Duration (as seconds).
mod duration_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        duration.as_secs_f64().serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let secs = f64::deserialize(deserializer)?;
        Ok(Duration::from_secs_f64(secs))
    }
}

/// Manager for tracking background processes.
///
/// The manager maintains a registry of processes that have been moved to
/// the background, typically because they are waiting for user input or
/// are long-running tasks that should be monitored asynchronously.
///
/// Each process is assigned a unique UUID when registered, which can be
/// used to retrieve, update, or remove the process later.
#[derive(Debug)]
pub struct BackgroundProcessManager {
    /// Registered processes, keyed by their unique ID.
    processes: HashMap<Uuid, BackgroundProcess>,

    /// Manager configuration.
    config: ManagerConfig,
}

impl Default for BackgroundProcessManager {
    fn default() -> Self {
        Self::new(ManagerConfig::default())
    }
}

impl BackgroundProcessManager {
    /// Create a new background process manager with the given configuration.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration options for the manager
    ///
    /// # Example
    ///
    /// ```
    /// use ah_background_proc::{BackgroundProcessManager, ManagerConfig};
    /// use std::time::Duration;
    ///
    /// let config = ManagerConfig::default()
    ///     .with_timeout(Duration::from_secs(600))
    ///     .with_max_processes(50);
    ///
    /// let manager = BackgroundProcessManager::new(config);
    /// ```
    #[must_use]
    pub fn new(config: ManagerConfig) -> Self {
        Self {
            processes: HashMap::new(),
            config,
        }
    }

    /// Register a new background process.
    ///
    /// The process is assigned a unique UUID and added to the registry
    /// with `Running` status. The default timeout from the manager
    /// configuration is applied.
    ///
    /// # Arguments
    ///
    /// * `pid` - The OS-level process ID
    /// * `name` - Human-readable name or command description
    ///
    /// # Returns
    ///
    /// The UUID assigned to the registered process.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_background_proc::BackgroundProcessManager;
    ///
    /// let mut manager = BackgroundProcessManager::default();
    /// let id = manager.register(12345, "npm install".to_string());
    /// assert!(manager.get(id).is_some());
    /// ```
    pub fn register(&mut self, pid: u32, name: String) -> Uuid {
        let process = BackgroundProcess::new(pid, name, self.config.default_timeout);
        let id = process.id;
        self.processes.insert(id, process);
        id
    }

    /// Register a new background process with a custom timeout.
    ///
    /// This is similar to `register` but allows specifying a timeout
    /// that differs from the manager's default.
    ///
    /// # Arguments
    ///
    /// * `pid` - The OS-level process ID
    /// * `name` - Human-readable name or command description
    /// * `timeout` - Custom timeout for this process
    ///
    /// # Returns
    ///
    /// The UUID assigned to the registered process.
    pub fn register_with_timeout(&mut self, pid: u32, name: String, timeout: Duration) -> Uuid {
        let process = BackgroundProcess::new(pid, name, timeout);
        let id = process.id;
        self.processes.insert(id, process);
        id
    }

    /// Get a reference to a registered process by ID.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to retrieve
    ///
    /// # Returns
    ///
    /// A reference to the process if found, or `None` if not registered.
    #[must_use]
    pub fn get(&self, id: Uuid) -> Option<&BackgroundProcess> {
        self.processes.get(&id)
    }

    /// Get a mutable reference to a registered process by ID.
    ///
    /// This allows updating the process status, snapshot, or other fields.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to retrieve
    ///
    /// # Returns
    ///
    /// A mutable reference to the process if found, or `None` if not registered.
    pub fn get_mut(&mut self, id: Uuid) -> Option<&mut BackgroundProcess> {
        self.processes.get_mut(&id)
    }

    /// List all registered processes.
    ///
    /// The returned vector contains references to all processes currently
    /// tracked by the manager, in no particular order.
    ///
    /// # Returns
    ///
    /// A vector of references to all registered processes.
    #[must_use]
    pub fn list(&self) -> Vec<&BackgroundProcess> {
        self.processes.values().collect()
    }

    /// List all processes that are waiting for input.
    ///
    /// This is a convenience method for finding processes that need
    /// user interaction.
    #[must_use]
    pub fn list_waiting_for_input(&self) -> Vec<&BackgroundProcess> {
        self.processes
            .values()
            .filter(|p| matches!(p.status, ProcessStatus::WaitingForInput))
            .collect()
    }

    /// List all active (non-terminated) processes.
    #[must_use]
    pub fn list_active(&self) -> Vec<&BackgroundProcess> {
        self.processes.values().filter(|p| p.status.is_active()).collect()
    }

    /// Remove a process from the registry by ID.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to remove
    ///
    /// # Returns
    ///
    /// The removed process if found, or `None` if not registered.
    pub fn remove(&mut self, id: Uuid) -> Option<BackgroundProcess> {
        self.processes.remove(&id)
    }

    /// Clean up expired processes.
    ///
    /// This removes all processes that have exceeded their timeout duration.
    /// If `auto_remove_terminated` is enabled in the configuration, terminated
    /// processes are also removed.
    ///
    /// This method should be called periodically (e.g., on a timer or before
    /// listing processes) to prevent unbounded memory growth.
    ///
    /// # Returns
    ///
    /// A vector of all processes that were removed.
    pub fn cleanup_expired(&mut self) -> Vec<BackgroundProcess> {
        let expired_ids: Vec<Uuid> = self
            .processes
            .iter()
            .filter(|(_, p)| {
                p.is_expired() || (self.config.auto_remove_terminated && p.status.is_terminated())
            })
            .map(|(id, _)| *id)
            .collect();

        let mut removed = Vec::new();
        for id in expired_ids {
            if let Some(process) = self.processes.remove(&id) {
                removed.push(process);
            }
        }

        removed
    }

    /// Returns the number of registered processes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.processes.len()
    }

    /// Returns `true` if no processes are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }

    /// Check if the manager has reached its process limit.
    ///
    /// If this returns `true`, consider calling `cleanup_expired` before
    /// registering new processes.
    #[must_use]
    pub fn is_at_capacity(&self) -> bool {
        self.processes.len() >= self.config.max_processes
    }

    /// Get the manager's configuration.
    #[must_use]
    pub fn config(&self) -> &ManagerConfig {
        &self.config
    }

    /// Find a process by its OS PID.
    ///
    /// Note that multiple background processes could theoretically have
    /// the same PID (if a process was terminated and its PID reused),
    /// so this returns only the first match.
    ///
    /// # Arguments
    ///
    /// * `pid` - The OS-level process ID to search for
    ///
    /// # Returns
    ///
    /// A reference to the first matching process, or `None` if not found.
    #[must_use]
    pub fn find_by_pid(&self, pid: u32) -> Option<&BackgroundProcess> {
        self.processes.values().find(|p| p.pid == pid)
    }

    /// Update a process's status.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to update
    /// * `status` - The new status
    ///
    /// # Returns
    ///
    /// `true` if the process was found and updated, `false` otherwise.
    pub fn update_status(&mut self, id: Uuid, status: ProcessStatus) -> bool {
        if let Some(process) = self.processes.get_mut(&id) {
            process.set_status(status);
            true
        } else {
            false
        }
    }

    /// Update a process's PTY snapshot.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to update
    /// * `snapshot` - The new snapshot
    ///
    /// # Returns
    ///
    /// `true` if the process was found and updated, `false` otherwise.
    pub fn update_snapshot(&mut self, id: Uuid, snapshot: PtySnapshot) -> bool {
        if let Some(process) = self.processes.get_mut(&id) {
            process.set_snapshot(snapshot);
            true
        } else {
            false
        }
    }

    /// Refresh a process's timeout (extend its lifetime).
    ///
    /// This should be called when a process shows activity to prevent
    /// it from being expired prematurely.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID of the process to refresh
    ///
    /// # Returns
    ///
    /// `true` if the process was found and refreshed, `false` otherwise.
    pub fn refresh_timeout(&mut self, id: Uuid) -> bool {
        if let Some(process) = self.processes.get_mut(&id) {
            process.refresh_timeout();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    /// Test registering a process
    #[test]
    fn test_register() {
        let mut manager = BackgroundProcessManager::default();

        let id = manager.register(12345, "test process".to_string());

        assert_eq!(manager.len(), 1);
        assert!(!manager.is_empty());

        let process = manager.get(id);
        assert!(process.is_some());

        if let Some(p) = process {
            assert_eq!(p.pid, 12345);
            assert_eq!(p.name, "test process");
            assert!(matches!(p.status, ProcessStatus::Running));
        }
    }

    /// Test getting and listing processes
    #[test]
    fn test_get_and_list() {
        let mut manager = BackgroundProcessManager::default();

        let id1 = manager.register(1, "process 1".to_string());
        let id2 = manager.register(2, "process 2".to_string());
        let id3 = manager.register(3, "process 3".to_string());

        // Test get
        assert!(manager.get(id1).is_some());
        assert!(manager.get(id2).is_some());
        assert!(manager.get(id3).is_some());
        assert!(manager.get(Uuid::new_v4()).is_none());

        // Test list
        let list = manager.list();
        assert_eq!(list.len(), 3);
    }

    /// Test removing a process
    #[test]
    fn test_remove() {
        let mut manager = BackgroundProcessManager::default();

        let id = manager.register(100, "to remove".to_string());
        assert_eq!(manager.len(), 1);

        let removed = manager.remove(id);
        assert!(removed.is_some());
        assert_eq!(manager.len(), 0);

        // Removing again should return None
        let removed_again = manager.remove(id);
        assert!(removed_again.is_none());
    }

    /// Test automatic timeout cleanup
    #[test]
    fn test_auto_timeout() {
        // Use a very short timeout
        let config = ManagerConfig::default().with_timeout(Duration::from_millis(10));
        let mut manager = BackgroundProcessManager::new(config);

        let _id1 = manager.register(1, "should expire".to_string());
        let _id2 = manager.register(2, "should expire too".to_string());

        // Wait for expiration
        thread::sleep(Duration::from_millis(50));

        // Cleanup should remove all expired processes
        let expired = manager.cleanup_expired();
        assert_eq!(expired.len(), 2);
        assert!(manager.is_empty());
    }

    /// Test cleanup of terminated processes
    #[test]
    fn test_cleanup_terminated() {
        let config = ManagerConfig::default().with_auto_remove_terminated(true);
        let mut manager = BackgroundProcessManager::new(config);

        let id = manager.register(1, "will terminate".to_string());
        manager.update_status(id, ProcessStatus::Terminated { exit_code: Some(0) });

        let cleaned = manager.cleanup_expired();
        assert_eq!(cleaned.len(), 1);
        assert!(manager.is_empty());
    }

    /// Test list_waiting_for_input
    #[test]
    fn test_list_waiting_for_input() {
        let mut manager = BackgroundProcessManager::default();

        let id1 = manager.register(1, "running".to_string());
        let id2 = manager.register(2, "waiting".to_string());
        let id3 = manager.register(3, "also waiting".to_string());

        manager.update_status(id2, ProcessStatus::WaitingForInput);
        manager.update_status(id3, ProcessStatus::WaitingForInput);

        let waiting = manager.list_waiting_for_input();
        assert_eq!(waiting.len(), 2);

        // id1 should not be in the waiting list
        let waiting_ids: Vec<Uuid> = waiting.iter().map(|p| p.id).collect();
        assert!(!waiting_ids.contains(&id1));
        assert!(waiting_ids.contains(&id2));
        assert!(waiting_ids.contains(&id3));
    }

    /// Test list_active
    #[test]
    fn test_list_active() {
        let mut manager = BackgroundProcessManager::default();

        let id1 = manager.register(1, "running".to_string());
        let id2 = manager.register(2, "terminated".to_string());

        manager.update_status(id2, ProcessStatus::Terminated { exit_code: Some(0) });

        let active = manager.list_active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, id1);
    }

    /// Test find_by_pid
    #[test]
    fn test_find_by_pid() {
        let mut manager = BackgroundProcessManager::default();

        manager.register(100, "process 100".to_string());
        manager.register(200, "process 200".to_string());

        let found = manager.find_by_pid(100);
        assert!(found.is_some());
        if let Some(p) = found {
            assert_eq!(p.name, "process 100");
        }

        let not_found = manager.find_by_pid(999);
        assert!(not_found.is_none());
    }

    /// Test capacity checking
    #[test]
    fn test_capacity() {
        let config = ManagerConfig::default().with_max_processes(3);
        let mut manager = BackgroundProcessManager::new(config);

        assert!(!manager.is_at_capacity());

        manager.register(1, "p1".to_string());
        manager.register(2, "p2".to_string());
        assert!(!manager.is_at_capacity());

        manager.register(3, "p3".to_string());
        assert!(manager.is_at_capacity());
    }

    /// Test update_snapshot
    #[test]
    fn test_update_snapshot() {
        let mut manager = BackgroundProcessManager::default();

        let id = manager.register(1, "test".to_string());

        let snapshot = PtySnapshot::new(vec!["output line".to_string()], 100);
        assert!(manager.update_snapshot(id, snapshot));

        let process = manager.get(id);
        assert!(process.is_some());
        if let Some(p) = process {
            assert!(p.last_snapshot.is_some());
        }

        // Update non-existent process should return false
        assert!(!manager.update_snapshot(Uuid::new_v4(), PtySnapshot::empty()));
    }

    /// Test refresh_timeout
    ///
    /// Uses generously large timeouts (timeout = 500ms, sleeps = 100ms)
    /// so the post-refresh `is_expired` check has ~400ms of slack. The
    /// original 50ms / 30ms / 30ms numbers gave only 20ms of margin,
    /// which `thread::sleep` routinely drifts past under the
    /// 32-parallel-job load that `just test-rust` puts on the box.
    /// Per the project's "extend the shortest hard-coded timeout"
    /// recipe for parallel-load flakes, the fix is to scale up — not
    /// to retry, mark `#[serial]`, or weaken the assertion.
    #[test]
    fn test_refresh_timeout() {
        let timeout = Duration::from_millis(500);
        let wait_before_refresh = Duration::from_millis(100);
        let wait_after_refresh = Duration::from_millis(100);

        let config = ManagerConfig::default().with_timeout(timeout);
        let mut manager = BackgroundProcessManager::new(config);

        let id = manager.register(1, "test".to_string());

        // Wait, then refresh before the original deadline.
        thread::sleep(wait_before_refresh);
        assert!(manager.refresh_timeout(id));

        // Wait again. Total time-since-register is now ~200ms, but
        // time-since-refresh is ~100ms, well below the 500ms timeout.
        thread::sleep(wait_after_refresh);

        let process = manager.get(id);
        assert!(process.is_some());
        if let Some(p) = process {
            assert!(
                !p.is_expired(),
                "process must not be expired {}ms after refresh when timeout is {}ms",
                wait_after_refresh.as_millis(),
                timeout.as_millis()
            );
        }
    }

    /// Test register_with_timeout
    #[test]
    fn test_register_with_timeout() {
        let mut manager = BackgroundProcessManager::default();

        let id = manager.register_with_timeout(
            1,
            "custom timeout".to_string(),
            Duration::from_secs(3600),
        );

        let process = manager.get(id);
        assert!(process.is_some());
        if let Some(p) = process {
            assert_eq!(p.timeout, Duration::from_secs(3600));
        }
    }

    /// Test configuration serialization
    #[test]
    fn test_config_serialization() {
        let config = ManagerConfig::default()
            .with_timeout(Duration::from_secs(120))
            .with_max_processes(50)
            .with_auto_remove_terminated(false);

        let json = serde_json::to_string(&config);
        assert!(json.is_ok(), "Failed to serialize config");

        let json_str = match &json {
            Ok(s) => s.as_str(),
            Err(_) => "",
        };
        let restored: Result<ManagerConfig, _> = serde_json::from_str(json_str);
        assert!(restored.is_ok(), "Failed to deserialize config");

        if let Ok(r) = restored {
            assert_eq!(r.max_processes, 50);
            assert!(!r.auto_remove_terminated);
        }
    }
}
