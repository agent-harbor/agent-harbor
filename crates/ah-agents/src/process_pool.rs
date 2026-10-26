// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generic process pool for managing shared agent processes.
//!
//! This module provides a `ProcessPool<K>` abstraction that can be used by both
//! the Access Point and ACP Pool implementations to manage shared agent processes.
//!
//! # Type Parameters
//!
//! * `K` - The key type used to identify processes (must implement `Hash + Eq + Clone + Send + Sync`)
//!
//! # Usage Example
//!
//! ```rust,ignore
//! use ah_agents::process_pool::ProcessPool;
//! use std::time::Duration;
//!
//! // Create a pool keyed by agent prefix strings
//! let pool: ProcessPool<String> = ProcessPool::new(Duration::from_secs(600));
//!
//! // Get or insert a process
//! if let Some(process) = pool.get(&"opencode".to_string()).await {
//!     // Reuse existing process
//! } else {
//!     // Spawn new process and insert
//!     let process = spawn_agent_process();
//!     pool.insert("opencode".to_string(), process).await;
//! }
//! ```

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::Duration;

/// Generic process pool that manages pooled items (typically processes or process wrappers).
///
/// The pool maintains a map of items keyed by type `K`, allowing
/// item reuse when the same key is requested multiple times.
///
/// # Type Parameters
///
/// * `K` - The key type used to identify items. Common choices:
///   - `String` for agent prefixes (e.g., "opencode", "goose")
///   - `String` for command keys (e.g., "opencode acp", "/path/to/agent --args")
/// * `V` - The value type stored in the pool. Must be wrapped in Arc by the caller.
///   Common choices:
///   - `SharedAgentProcess` for ACP Pool
///   - `AgentProcess` for Access Point (wraps SharedAgentProcess + AgentDescriptor)
///
/// # Thread Safety
///
/// The pool is internally synchronized with `Arc<RwLock<>>` and can be safely
/// shared across async tasks via `.clone()`.
pub struct ProcessPool<K: Hash + Eq + Clone + Send + Sync, V: Send + Sync> {
    /// Map of key to pooled item
    ///
    /// Wrapped in Arc<RwLock<>> to enable sharing across async tasks
    /// while maintaining thread-safe concurrent access.
    processes: Arc<RwLock<HashMap<K, Arc<V>>>>,

    /// Idle timeout for items with no active usage
    ///
    /// This timeout defines how long an item can remain idle (with no active
    /// references/sessions) before being eligible for cleanup. The actual cleanup
    /// logic is implemented by the pool consumer.
    idle_timeout: Duration,
}

impl<K: Hash + Eq + Clone + Send + Sync, V: Send + Sync> ProcessPool<K, V> {
    /// Create a new process pool with the given idle timeout.
    ///
    /// # Arguments
    ///
    /// * `idle_timeout` - Duration after which idle items are eligible for cleanup
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use std::time::Duration;
    /// use ah_agents::process_pool::ProcessPool;
    /// use ah_agents::shared_process::SharedAgentProcess;
    ///
    /// let pool: ProcessPool<String, SharedAgentProcess> = ProcessPool::new(Duration::from_secs(600));
    /// ```
    pub fn new(idle_timeout: Duration) -> Self {
        Self {
            processes: Arc::new(RwLock::new(HashMap::new())),
            idle_timeout,
        }
    }

    /// Get an existing item by key, if one exists.
    ///
    /// This method acquires a read lock on the internal map and clones the
    /// Arc to the item if found. The read lock is released before returning.
    ///
    /// # Arguments
    ///
    /// * `key` - The key to look up
    ///
    /// # Returns
    ///
    /// `Some(Arc<V>)` if an item exists for the key, `None` otherwise.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// if let Some(process) = pool.get(&"opencode".to_string()).await {
    ///     println!("Found existing item");
    /// }
    /// ```
    pub async fn get(&self, key: &K) -> Option<Arc<V>> {
        let processes = self.processes.read().await;
        processes.get(key).cloned()
    }

    /// Insert an item into the pool.
    ///
    /// This method acquires a write lock on the internal map, inserts the
    /// item, and releases the lock before returning.
    ///
    /// If an item already exists for the given key, it will be replaced.
    ///
    /// # Arguments
    ///
    /// * `key` - The key to associate with the item
    /// * `item` - The item to insert (must be wrapped in Arc)
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let process = Arc::new(SharedAgentProcess::new(...));
    /// pool.insert("opencode".to_string(), process).await;
    /// ```
    pub async fn insert(&self, key: K, item: Arc<V>) {
        let mut processes = self.processes.write().await;
        processes.insert(key, item);
    }

    /// Remove an item from the pool.
    ///
    /// This method acquires a write lock on the internal map, removes the
    /// item if it exists, and releases the lock before returning.
    ///
    /// # Arguments
    ///
    /// * `key` - The key of the item to remove
    ///
    /// # Returns
    ///
    /// `Some(Arc<V>)` if an item was removed, `None` if no item existed for the key.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// if let Some(process) = pool.remove(&"opencode".to_string()).await {
    ///     println!("Removed item");
    /// }
    /// ```
    pub async fn remove(&self, key: &K) -> Option<Arc<V>> {
        let mut processes = self.processes.write().await;
        processes.remove(key)
    }

    /// Get the number of items in the pool.
    ///
    /// This method acquires a read lock to count the items.
    ///
    /// # Returns
    ///
    /// The number of items currently in the pool.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let count = pool.len().await;
    /// println!("Pool has {} items", count);
    /// ```
    pub async fn len(&self) -> usize {
        self.processes.read().await.len()
    }

    /// Check if the pool is empty.
    ///
    /// This method acquires a read lock to check if the pool is empty.
    ///
    /// # Returns
    ///
    /// `true` if the pool contains no items, `false` otherwise.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// if pool.is_empty().await {
    ///     println!("Pool is empty");
    /// }
    /// ```
    pub async fn is_empty(&self) -> bool {
        self.processes.read().await.is_empty()
    }

    /// Get the idle timeout duration.
    ///
    /// # Returns
    ///
    /// The idle timeout configured for this pool.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let timeout = pool.idle_timeout();
    /// println!("Idle timeout: {:?}", timeout);
    /// ```
    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }
}

impl<K: Hash + Eq + Clone + Send + Sync, V: Send + Sync> Clone for ProcessPool<K, V> {
    /// Clone the process pool.
    ///
    /// This creates a new handle to the same underlying pool (the Arc is cloned,
    /// not the HashMap). All clones share the same item map.
    fn clone(&self) -> Self {
        Self {
            processes: self.processes.clone(),
            idle_timeout: self.idle_timeout,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_process::SharedAgentProcess;
    use tokio_util::codec::LinesCodec;

    /// Helper to create a mock SharedAgentProcess for testing
    ///
    /// `kill_on_drop(true)` is essential here: without it, the spawned
    /// `sleep 1000` (or its Windows equivalent `cmd /C ping -n 1000 ...`)
    /// outlives the test, nextest flags it as a LEAK, and on Windows the
    /// grandchild may persist for the full 1000-second timeout.
    fn create_mock_process() -> Arc<SharedAgentProcess> {
        use tokio::process::Command;
        use tokio_util::codec::FramedWrite;

        // Spawn a long-sleep process for testing. We use a process that
        // accepts stdin so we can wire up the stdin_writer the wrapper needs.
        #[cfg(unix)]
        let mut child = Command::new("sleep")
            .arg("1000")
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("Failed to spawn test process");

        // On Windows we use `ping` directly (not via `cmd /C`) so we have a
        // single process whose direct termination cleans everything up.
        // `cmd /C ping` would leave `ping.exe` as a grandchild that
        // `kill_on_drop` (which only calls TerminateProcess on the direct
        // child cmd.exe) would NOT reap.
        #[cfg(windows)]
        let mut child = Command::new("ping")
            .args(["-n", "1000", "127.0.0.1"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("Failed to spawn test process");

        let stdin = child.stdin.take().expect("Failed to get stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());

        Arc::new(SharedAgentProcess::new(
            child,
            stdin_writer,
            "test-process".to_string(),
        ))
    }

    /// Verifies new pool is empty with correct idle timeout.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_pool_creation() {
        let pool: ProcessPool<String, SharedAgentProcess> =
            ProcessPool::new(Duration::from_secs(300));
        assert!(pool.is_empty().await);
        assert_eq!(pool.len().await, 0);
        assert_eq!(pool.idle_timeout(), Duration::from_secs(300));
    }

    /// Verifies process insertion and retrieval by key.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_insert_and_get() {
        let pool: ProcessPool<String, SharedAgentProcess> =
            ProcessPool::new(Duration::from_secs(300));
        let process = create_mock_process();

        // Initially empty
        assert!(pool.get(&"test".to_string()).await.is_none());

        // Insert process
        pool.insert("test".to_string(), process.clone()).await;
        assert_eq!(pool.len().await, 1);
        assert!(!pool.is_empty().await);

        // Get process
        let retrieved = pool.get(&"test".to_string()).await;
        assert!(retrieved.is_some());

        // Verify it's the same process (Arc pointer equality)
        assert!(Arc::ptr_eq(&process, &retrieved.unwrap()));
    }

    /// Verifies process removal returns process and updates count.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_remove() {
        let pool: ProcessPool<String, SharedAgentProcess> =
            ProcessPool::new(Duration::from_secs(300));
        let process = create_mock_process();

        // Insert and then remove
        pool.insert("test".to_string(), process.clone()).await;
        assert_eq!(pool.len().await, 1);

        let removed = pool.remove(&"test".to_string()).await;
        assert!(removed.is_some());
        assert!(Arc::ptr_eq(&process, &removed.unwrap()));
        assert_eq!(pool.len().await, 0);
        assert!(pool.is_empty().await);

        // Remove non-existent key
        assert!(pool.remove(&"nonexistent".to_string()).await.is_none());
    }

    /// Verifies pool can manage multiple processes with different keys.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_multiple_processes() {
        let pool: ProcessPool<String, SharedAgentProcess> =
            ProcessPool::new(Duration::from_secs(300));
        let process1 = create_mock_process();
        let process2 = create_mock_process();

        pool.insert("proc1".to_string(), process1.clone()).await;
        pool.insert("proc2".to_string(), process2.clone()).await;

        assert_eq!(pool.len().await, 2);
        assert!(!pool.is_empty().await);

        assert!(pool.get(&"proc1".to_string()).await.is_some());
        assert!(pool.get(&"proc2".to_string()).await.is_some());
        assert!(pool.get(&"proc3".to_string()).await.is_none());
    }

    /// Verifies inserting with same key replaces the process.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_replace_process() {
        let pool: ProcessPool<String, SharedAgentProcess> =
            ProcessPool::new(Duration::from_secs(300));
        let process1 = create_mock_process();
        let process2 = create_mock_process();

        // Insert first process
        pool.insert("test".to_string(), process1.clone()).await;
        let retrieved1 = pool.get(&"test".to_string()).await.unwrap();
        assert!(Arc::ptr_eq(&process1, &retrieved1));

        // Replace with second process
        pool.insert("test".to_string(), process2.clone()).await;
        let retrieved2 = pool.get(&"test".to_string()).await.unwrap();
        assert!(Arc::ptr_eq(&process2, &retrieved2));
        assert!(!Arc::ptr_eq(&process1, &retrieved2));

        // Still only one process in pool
        assert_eq!(pool.len().await, 1);
    }

    /// Verifies cloned pool shares state with original.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_clone_shares_state() {
        let pool1: ProcessPool<String, SharedAgentProcess> =
            ProcessPool::new(Duration::from_secs(300));
        let pool2 = pool1.clone();
        let process = create_mock_process();

        // Insert via pool1
        pool1.insert("test".to_string(), process.clone()).await;

        // Should be visible via pool2
        assert_eq!(pool2.len().await, 1);
        let retrieved = pool2.get(&"test".to_string()).await;
        assert!(retrieved.is_some());
        assert!(Arc::ptr_eq(&process, &retrieved.unwrap()));

        // Remove via pool2
        pool2.remove(&"test".to_string()).await;

        // Should be gone from pool1
        assert_eq!(pool1.len().await, 0);
        assert!(pool1.is_empty().await);
    }

    /// Verifies pool works with various key types (int, tuple).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_different_key_types() {
        // Test with integer keys
        let int_pool: ProcessPool<i32, SharedAgentProcess> =
            ProcessPool::new(Duration::from_secs(300));
        let process = create_mock_process();
        int_pool.insert(42, process.clone()).await;
        assert!(int_pool.get(&42).await.is_some());
        assert!(int_pool.get(&43).await.is_none());

        // Test with tuple keys
        let tuple_pool: ProcessPool<(String, u32), SharedAgentProcess> =
            ProcessPool::new(Duration::from_secs(300));
        let process2 = create_mock_process();
        tuple_pool.insert(("agent".to_string(), 1), process2.clone()).await;
        assert!(tuple_pool.get(&("agent".to_string(), 1)).await.is_some());
        assert!(tuple_pool.get(&("agent".to_string(), 2)).await.is_none());
    }
}
