// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit Manager for collecting and persisting sandbox audit events.
//!
//! The `AuditManager` receives audit events from the sandbox supervisor and
//! persists them to the database for later analysis. It provides both real-time
//! streaming and persistent storage of security-relevant events.
//!
//! ## Architecture
//!
//! ```text
//! +------------------+     +------------------+     +------------------+
//! | SupervisorService|     |   AuditManager   |     |   Database       |
//! |                  |     |                  |     |                  |
//! |  audit_tx -------|---> |  run() loop      |---> | AuditEventStore  |
//! |                  |     |                  |     |                  |
//! +------------------+     +------------------+     +------------------+
//!                                |
//!                                v
//!                         +------------------+
//!                         | Real-time Stream |
//!                         |   (subscribers)  |
//!                         +------------------+
//! ```
//!
//! ## Usage
//!
//! ```rust,ignore
//! use ah_core::audit_manager::{AuditManager, AuditManagerConfig};
//! use ah_local_db::Database;
//! use tokio::sync::mpsc;
//!
//! // Create audit channel
//! let (audit_tx, audit_rx) = mpsc::unbounded_channel();
//!
//! // Create and run the audit manager
//! let db = Database::open_default().unwrap();
//! let config = AuditManagerConfig {
//!     session_id: Some("session-123".to_string()),
//!     batch_size: 100,
//!     flush_interval_ms: 1000,
//! };
//! let manager = AuditManager::new(db, config);
//! tokio::spawn(manager.run(audit_rx));
//!
//! // Use audit_tx with SupervisorService
//! ```

use ah_local_db::{
    AuditEventFilter, AuditEventRecord, AuditEventStats, AuditEventStore, AuditEventType,
    CreateAuditEventParams, Database, FsOperation, TenantContext,
};
use sandbox_proto::AuditEntry;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, error, info};

/// Configuration for the AuditManager.
#[derive(Debug, Clone)]
pub struct AuditManagerConfig {
    /// Session ID to associate with audit events (optional).
    /// When set, all events will be tagged with this session ID.
    pub session_id: Option<String>,

    /// Number of events to batch before flushing to database.
    /// Setting this higher improves throughput but may delay persistence.
    pub batch_size: usize,

    /// Maximum time to wait before flushing a partial batch (milliseconds).
    /// Even if batch_size isn't reached, events will be flushed after this interval.
    pub flush_interval_ms: u64,

    /// Whether to enable real-time streaming to subscribers.
    pub enable_streaming: bool,

    /// Channel capacity for the broadcast stream.
    pub stream_capacity: usize,
}

impl Default for AuditManagerConfig {
    fn default() -> Self {
        Self {
            session_id: None,
            batch_size: 100,
            flush_interval_ms: 1000,
            enable_streaming: true,
            stream_capacity: 1000,
        }
    }
}

impl AuditManagerConfig {
    /// Create a config for a specific session.
    pub fn for_session(session_id: impl Into<String>) -> Self {
        Self {
            session_id: Some(session_id.into()),
            ..Default::default()
        }
    }

    /// Set the batch size for database writes.
    pub fn with_batch_size(mut self, size: usize) -> Self {
        self.batch_size = size;
        self
    }

    /// Set the flush interval in milliseconds.
    pub fn with_flush_interval_ms(mut self, ms: u64) -> Self {
        self.flush_interval_ms = ms;
        self
    }

    /// Enable or disable real-time streaming.
    pub fn with_streaming(mut self, enabled: bool) -> Self {
        self.enable_streaming = enabled;
        self
    }
}

/// Result of converting a sandbox-proto AuditEntry to database params.
#[derive(Debug)]
pub struct ConvertedAuditEvent {
    /// The converted parameters for database insertion.
    pub params: CreateAuditEventParams,
    /// The original audit entry for streaming.
    pub original: AuditEntry,
}

/// The AuditManager receives audit events and persists them to the database.
///
/// It supports:
/// - Batched writes to the database for efficiency
/// - Real-time streaming via broadcast channels
/// - Automatic flushing on timeout
/// - Graceful shutdown
pub struct AuditManager {
    db: Database,
    config: AuditManagerConfig,
    /// Broadcast sender for real-time streaming (if enabled)
    stream_tx: Option<broadcast::Sender<Arc<AuditEventRecord>>>,
}

impl AuditManager {
    /// Create a new AuditManager.
    pub fn new(db: Database, config: AuditManagerConfig) -> Self {
        let stream_tx = if config.enable_streaming {
            let (tx, _) = broadcast::channel(config.stream_capacity);
            Some(tx)
        } else {
            None
        };

        Self {
            db,
            config,
            stream_tx,
        }
    }

    /// Create an AuditManager with default configuration.
    pub fn with_defaults(db: Database) -> Self {
        Self::new(db, AuditManagerConfig::default())
    }

    /// Subscribe to real-time audit event stream.
    ///
    /// Returns None if streaming is disabled.
    pub fn subscribe(&self) -> Option<broadcast::Receiver<Arc<AuditEventRecord>>> {
        self.stream_tx.as_ref().map(|tx| tx.subscribe())
    }

    /// Get the session ID this manager is tracking (if any).
    pub fn session_id(&self) -> Option<&str> {
        self.config.session_id.as_deref()
    }

    /// Convert a sandbox-proto AuditEntry to database parameters.
    ///
    /// This extracts fields from the JSON details and maps them to the
    /// structured database format.
    fn convert_audit_entry(&self, entry: &AuditEntry) -> CreateAuditEventParams {
        let details = &entry.details;

        // Extract path from details, defaulting to empty string
        let path = details.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();

        // Extract operation from details
        let operation_str = details.get("operation").and_then(|v| v.as_str()).unwrap_or("unknown");
        let operation =
            operation_str.parse().unwrap_or(FsOperation::Other(operation_str.to_string()));

        // Extract pid from details
        let pid = details
            .get("pid")
            .and_then(|v| v.as_i64())
            .or_else(|| details.get("pid").and_then(|v| v.as_u64()).map(|u| u as i64))
            .unwrap_or(0);

        // Extract allowed flag from details
        let allowed = details.get("allowed").and_then(|v| v.as_bool()).unwrap_or(false);

        // Extract reason from details
        let reason = details.get("reason").and_then(|v| v.as_str()).map(|s| s.to_string());

        // Determine event type
        let event_type = match entry.event.as_str() {
            "fs_access_decision" | "policy_decision" => AuditEventType::FsAccessDecision,
            "process_exec" => AuditEventType::ProcessExec,
            "network_access" => AuditEventType::NetworkAccess,
            other => AuditEventType::Other(other.to_string()),
        };

        CreateAuditEventParams {
            session_id: self.config.session_id.clone(),
            timestamp: entry.timestamp as i64,
            event_type,
            path,
            operation,
            pid,
            allowed,
            reason,
            details: Some(entry.details.clone()),
        }
    }

    /// Run the audit manager, processing events from the channel.
    ///
    /// This method runs until the channel is closed or an unrecoverable error occurs.
    /// It batches events for efficient database writes and handles periodic flushes.
    pub async fn run(self, mut rx: mpsc::UnboundedReceiver<AuditEntry>) {
        let flush_interval = Duration::from_millis(self.config.flush_interval_ms);
        let batch_size = self.config.batch_size;

        let mut batch: Vec<CreateAuditEventParams> = Vec::with_capacity(batch_size);
        let mut flush_timer = tokio::time::interval(flush_interval);
        flush_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut total_events: u64 = 0;
        let mut total_errors: u64 = 0;

        info!(
            session_id = ?self.config.session_id,
            batch_size = batch_size,
            flush_interval_ms = self.config.flush_interval_ms,
            "AuditManager started"
        );

        loop {
            tokio::select! {
                // Process incoming events
                event = rx.recv() => {
                    match event {
                        Some(entry) => {
                            debug!(
                                event = %entry.event,
                                timestamp = entry.timestamp,
                                "Received audit event"
                            );

                            let params = self.convert_audit_entry(&entry);

                            // If streaming is enabled, try to convert and broadcast
                            if let Some(ref stream_tx) = self.stream_tx {
                                // Only broadcast if there are subscribers
                                if stream_tx.receiver_count() > 0 {
                                    // Create a record for streaming (without ID)
                                    let stream_record = AuditEventRecord {
                                        id: ah_local_db::AuditEventId(0), // Placeholder
                                        session_id: params.session_id.clone(),
                                        timestamp: params.timestamp,
                                        event_type: params.event_type.clone(),
                                        path: params.path.clone(),
                                        operation: params.operation.clone(),
                                        pid: params.pid,
                                        allowed: params.allowed,
                                        reason: params.reason.clone(),
                                        details: params.details.clone(),
                                        created_at: chrono::Utc::now()
                                            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                                            .to_string(),
                                    };

                                    // Ignore send errors (no subscribers is fine)
                                    let _ = stream_tx.send(Arc::new(stream_record));
                                }
                            }

                            batch.push(params);
                            total_events += 1;

                            // Flush if batch is full
                            if batch.len() >= batch_size {
                                if let Err(e) = self.flush_batch(&mut batch).await {
                                    error!(error = %e, "Failed to flush audit batch");
                                    total_errors += 1;
                                }
                            }
                        }
                        None => {
                            // Channel closed, flush remaining events and exit
                            info!("Audit channel closed, flushing remaining events");
                            if !batch.is_empty() {
                                if let Err(e) = self.flush_batch(&mut batch).await {
                                    error!(error = %e, "Failed to flush final audit batch");
                                    total_errors += 1;
                                }
                            }
                            break;
                        }
                    }
                }

                // Periodic flush timer
                _ = flush_timer.tick() => {
                    if !batch.is_empty() {
                        debug!(batch_size = batch.len(), "Periodic flush of audit events");
                        if let Err(e) = self.flush_batch(&mut batch).await {
                            error!(error = %e, "Failed to flush audit batch on timer");
                            total_errors += 1;
                        }
                    }
                }
            }
        }

        info!(
            total_events = total_events,
            total_errors = total_errors,
            "AuditManager stopped"
        );
    }

    /// Flush a batch of events to the database.
    async fn flush_batch(&self, batch: &mut Vec<CreateAuditEventParams>) -> crate::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }

        let events_to_flush: Vec<_> = std::mem::take(batch);

        // Use the async database API directly
        let tenant = TenantContext::default();
        let store = AuditEventStore::new(self.db.pool(), &tenant);
        let result = store
            .create_batch(&events_to_flush)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to insert audit events: {}", e)))?;

        debug!(count = result, "Flushed audit events to database");
        Ok(())
    }
}

/// Query interface for audit events.
///
/// This provides convenient methods for querying the audit log.
pub struct AuditQuery {
    db: Database,
}

impl AuditQuery {
    /// Create a new AuditQuery with the given database.
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// List audit events with optional filtering.
    pub async fn list(&self, filter: &AuditEventFilter) -> crate::Result<Vec<AuditEventRecord>> {
        let tenant = TenantContext::default();
        let store = AuditEventStore::new(self.db.pool(), &tenant);
        store
            .list(filter)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to list audit events: {}", e)))
    }

    /// List audit events for a specific session.
    pub async fn list_by_session(&self, session_id: &str) -> crate::Result<Vec<AuditEventRecord>> {
        let tenant = TenantContext::default();
        let store = AuditEventStore::new(self.db.pool(), &tenant);
        store.list_by_session(session_id).await.map_err(|e| {
            crate::Error::generic(format!("Failed to list session audit events: {}", e))
        })
    }

    /// Get statistics for a session's audit events.
    pub async fn stats_by_session(&self, session_id: &str) -> crate::Result<AuditEventStats> {
        let tenant = TenantContext::default();
        let store = AuditEventStore::new(self.db.pool(), &tenant);
        store
            .stats_by_session(session_id)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to get audit stats: {}", e)))
    }

    /// Get global audit statistics.
    pub async fn stats(&self) -> crate::Result<AuditEventStats> {
        let tenant = TenantContext::default();
        let store = AuditEventStore::new(self.db.pool(), &tenant);
        store
            .stats()
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to get global audit stats: {}", e)))
    }

    /// List denied events (useful for security analysis).
    pub async fn list_denied(&self, limit: Option<i64>) -> crate::Result<Vec<AuditEventRecord>> {
        self.list(&AuditEventFilter {
            denied_only: true,
            limit,
            ..Default::default()
        })
        .await
    }

    /// List events for a specific path prefix.
    pub async fn list_by_path_prefix(
        &self,
        path_prefix: &str,
        limit: Option<i64>,
    ) -> crate::Result<Vec<AuditEventRecord>> {
        self.list(&AuditEventFilter {
            path_prefix: Some(path_prefix.to_string()),
            limit,
            ..Default::default()
        })
        .await
    }

    /// Delete audit events older than a given timestamp.
    ///
    /// This is useful for implementing retention policies.
    pub async fn delete_older_than(&self, timestamp: i64) -> crate::Result<usize> {
        let tenant = TenantContext::default();
        let store = AuditEventStore::new(self.db.pool(), &tenant);
        store
            .delete_older_than(timestamp)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to delete old audit events: {}", e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_proto::AuditEntry;
    use serde_json::json;

    async fn setup_test_db() -> Database {
        Database::open_in_memory().await.expect("Failed to create in-memory database")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_audit_manager_config_defaults() {
        let config = AuditManagerConfig::default();
        assert!(config.session_id.is_none());
        assert_eq!(config.batch_size, 100);
        assert_eq!(config.flush_interval_ms, 1000);
        assert!(config.enable_streaming);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_audit_manager_config_for_session() {
        let config = AuditManagerConfig::for_session("test-session");
        assert_eq!(config.session_id, Some("test-session".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_audit_manager_config_builder() {
        let config = AuditManagerConfig::for_session("session-1")
            .with_batch_size(50)
            .with_flush_interval_ms(500)
            .with_streaming(false);

        assert_eq!(config.session_id, Some("session-1".to_string()));
        assert_eq!(config.batch_size, 50);
        assert_eq!(config.flush_interval_ms, 500);
        assert!(!config.enable_streaming);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_convert_audit_entry_fs_access() {
        let db = setup_test_db().await;
        let config = AuditManagerConfig::for_session("session-1");
        let manager = AuditManager::new(db, config);

        let entry = AuditEntry {
            timestamp: 1234567890,
            event: "fs_access_decision".to_string(),
            details: json!({
                "path": "/etc/passwd",
                "operation": "read",
                "pid": 1234,
                "allowed": false,
                "reason": "Blacklisted path"
            }),
        };

        let params = manager.convert_audit_entry(&entry);

        assert_eq!(params.session_id, Some("session-1".to_string()));
        assert_eq!(params.timestamp, 1234567890);
        assert_eq!(params.event_type, AuditEventType::FsAccessDecision);
        assert_eq!(params.path, "/etc/passwd");
        assert_eq!(params.operation, FsOperation::Read);
        assert_eq!(params.pid, 1234);
        assert!(!params.allowed);
        assert_eq!(params.reason, Some("Blacklisted path".to_string()));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_convert_audit_entry_allowed() {
        let db = setup_test_db().await;
        let config = AuditManagerConfig::for_session("session-2");
        let manager = AuditManager::new(db, config);

        let entry = AuditEntry {
            timestamp: 1234567891,
            event: "policy_decision".to_string(),
            details: json!({
                "path": "/home/user/file.txt",
                "operation": "write",
                "pid": 5678,
                "allowed": true
            }),
        };

        let params = manager.convert_audit_entry(&entry);

        assert!(params.allowed);
        assert!(params.reason.is_none());
        assert_eq!(params.operation, FsOperation::Write);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_convert_audit_entry_unknown_event_type() {
        let db = setup_test_db().await;
        let config = AuditManagerConfig::default();
        let manager = AuditManager::new(db, config);

        let entry = AuditEntry {
            timestamp: 1234567892,
            event: "custom_event".to_string(),
            details: json!({
                "path": "/some/path",
                "operation": "custom_op",
                "pid": 999,
                "allowed": true
            }),
        };

        let params = manager.convert_audit_entry(&entry);

        assert_eq!(
            params.event_type,
            AuditEventType::Other("custom_event".to_string())
        );
        assert_eq!(
            params.operation,
            FsOperation::Other("custom_op".to_string())
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_convert_audit_entry_missing_fields() {
        let db = setup_test_db().await;
        let config = AuditManagerConfig::default();
        let manager = AuditManager::new(db, config);

        let entry = AuditEntry {
            timestamp: 1234567893,
            event: "fs_access_decision".to_string(),
            details: json!({}), // Empty details
        };

        let params = manager.convert_audit_entry(&entry);

        // Should use defaults for missing fields
        assert_eq!(params.path, "");
        assert_eq!(params.pid, 0);
        assert!(!params.allowed);
        assert!(params.reason.is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_manager_subscribe() {
        let db = setup_test_db().await;
        let config = AuditManagerConfig::default();
        let manager = AuditManager::new(db, config);

        // Should be able to subscribe when streaming is enabled
        let receiver = manager.subscribe();
        assert!(receiver.is_some());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_manager_subscribe_disabled() {
        let db = setup_test_db().await;
        let config = AuditManagerConfig::default().with_streaming(false);
        let manager = AuditManager::new(db, config);

        // Should return None when streaming is disabled
        let receiver = manager.subscribe();
        assert!(receiver.is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_manager_run_and_flush() {
        let db = setup_test_db().await;
        let config = AuditManagerConfig::for_session("test-session")
            .with_batch_size(2) // Small batch for testing
            .with_flush_interval_ms(100);
        let manager = AuditManager::new(db.clone(), config);

        let (tx, rx) = mpsc::unbounded_channel();

        // Spawn the manager
        let handle = tokio::spawn(manager.run(rx));

        // Send some events
        tx.send(AuditEntry {
            timestamp: 1000,
            event: "fs_access_decision".to_string(),
            details: json!({
                "path": "/file1",
                "operation": "read",
                "pid": 100,
                "allowed": true
            }),
        })
        .unwrap();

        tx.send(AuditEntry {
            timestamp: 2000,
            event: "fs_access_decision".to_string(),
            details: json!({
                "path": "/file2",
                "operation": "write",
                "pid": 100,
                "allowed": false,
                "reason": "Denied"
            }),
        })
        .unwrap();

        // Wait a bit for the batch to be processed
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Drop sender to close channel
        drop(tx);

        // Wait for manager to finish
        handle.await.unwrap();

        // Verify events were persisted
        let query = AuditQuery::new(db);
        let events = query.list_by_session("test-session").await.unwrap();
        assert_eq!(events.len(), 2);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_query_list_denied() {
        let db = setup_test_db().await;

        // Insert some test events directly
        {
            let tenant_ctx = TenantContext::default();
            let store = AuditEventStore::new(db.pool(), &tenant_ctx);

            store
                .create(&CreateAuditEventParams {
                    session_id: Some("session-1".to_string()),
                    timestamp: 1000,
                    event_type: AuditEventType::FsAccessDecision,
                    path: "/allowed/file".to_string(),
                    operation: FsOperation::Read,
                    pid: 100,
                    allowed: true,
                    reason: None,
                    details: None,
                })
                .await
                .unwrap();

            store
                .create(&CreateAuditEventParams {
                    session_id: Some("session-1".to_string()),
                    timestamp: 2000,
                    event_type: AuditEventType::FsAccessDecision,
                    path: "/denied/file".to_string(),
                    operation: FsOperation::Write,
                    pid: 100,
                    allowed: false,
                    reason: Some("Blacklisted".to_string()),
                    details: None,
                })
                .await
                .unwrap();
        }

        let query = AuditQuery::new(db);
        let denied = query.list_denied(None).await.unwrap();

        assert_eq!(denied.len(), 1);
        assert_eq!(denied[0].path, "/denied/file");
        assert!(!denied[0].allowed);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_query_stats() {
        let db = setup_test_db().await;

        // Insert test events
        {
            let tenant_ctx = TenantContext::default();
            let store = AuditEventStore::new(db.pool(), &tenant_ctx);

            for i in 0..5 {
                store
                    .create(&CreateAuditEventParams {
                        session_id: Some("session-1".to_string()),
                        timestamp: 1000 + i,
                        event_type: AuditEventType::FsAccessDecision,
                        path: format!("/file{}", i),
                        operation: FsOperation::Read,
                        pid: 100,
                        allowed: i % 2 == 0, // 0, 2, 4 allowed; 1, 3 denied
                        reason: if i % 2 != 0 {
                            Some("Denied".to_string())
                        } else {
                            None
                        },
                        details: None,
                    })
                    .await
                    .unwrap();
            }
        }

        let query = AuditQuery::new(db);
        let stats = query.stats_by_session("session-1").await.unwrap();

        assert_eq!(stats.total_events, 5);
        assert_eq!(stats.allowed_events, 3);
        assert_eq!(stats.denied_events, 2);
    }
}
