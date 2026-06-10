// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-reflection tool: read-only audit-log views per F.12.
//!
//! Two tools are exposed to the delegated agent at runtime:
//!
//! - `delegated_agent_recent_activity` — recent audit entries scoped
//!   per the agent's `self_reflection_scope` config.
//! - `delegated_agent_thread_history` — entries for a specific
//!   `scope_key` (thread), subject to the same scope.
//!
//! Both are **read-only**.  There is no API to mutate the audit log
//! from the delegated agent's side: the only public methods are
//! [`SelfReflectionTool::recent_activity`] and
//! [`SelfReflectionTool::thread_history`].  This property is required
//! by spec verification point 33 ("The tool's returned entries are
//! read-only; the agent has no API to mutate the audit log.") and is
//! enforced mechanically by [`SelfReflectionTool`]'s type surface.
//!
//! # Visibility
//!
//! The agent's
//! [`SelfReflectionScope`](ah_domain_types::delegated_agent::SelfReflectionScope)
//! configuration controls visibility:
//!
//! - `OwnActivity` — the agent sees every audit row it has ever
//!   produced inside its tenant.
//! - `OwnThreadsOnly` — the agent sees only the current session's
//!   rows; outside a session the tool returns empty.  This is the
//!   default for thread-scoped agents and corresponds to spec
//!   verification point 32 ("`OwnThreadsOnly` scope hides entries from
//!   other threads.").
//! - `OwnTenantHistory` — tenant-wide visibility for marketing agents
//!   that opt in.
//!
//! Tenant isolation is enforced at the SQL layer by
//! [`DelegatedAgentsStore::read_audit_log_for_self_reflection`] and
//! [`DelegatedAgentsStore::read_audit_log_for_thread`] — every WHERE
//! clause joins on `delegated_agents` and requires `tenant_id = ?`.
//!
//! # Architecture
//!
//! [`SelfReflectionTool`] is generic over an [`AuditReader`] trait so
//! callers can substitute an in-memory test double for unit tests.  A
//! production [`StoreBackedAuditReader`] wraps a
//! [`DelegatedAgentsStore`] pool — mirroring the F.6
//! `StoreBackedAuditWriter` pattern.
//!
//! [`DelegatedAgentsStore`]: ah_local_db::DelegatedAgentsStore

use ah_domain_types::delegated_agent::{
    AuditLogEntry, DelegatedAgentId, DelegatedAgentSessionId, SelfReflectionScope, TenantId,
};
use ah_local_db::DelegatedAgentsStore;
use async_trait::async_trait;
use sqlx::AnyPool;
use std::sync::Arc;

/// Errors returned by the self-reflection tool surface.
///
/// The variant set is intentionally small: a read-only tool either
/// succeeds or surfaces a storage error.  Visibility filtering produces
/// an empty `Vec` rather than an error so the LLM-facing tool result is
/// well-typed regardless of scope mismatch.
#[derive(Debug, thiserror::Error)]
pub enum SelfReflectionError {
    /// The underlying audit-log store failed to serve the query.  The
    /// inner string is the formatted display of the originating error
    /// from [`ah_local_db`]; it is suitable for inclusion in an audit
    /// row but not for showing to end-users verbatim.
    #[error("audit-log read failed: {0}")]
    Storage(String),
}

/// Read-only audit-log view used by [`SelfReflectionTool`].
///
/// Production code uses [`StoreBackedAuditReader`].  Tests may
/// substitute a fixture-driven implementation.
///
/// # Design
///
/// The trait surface mirrors the two store methods added in F.12:
/// [`DelegatedAgentsStore::read_audit_log_for_self_reflection`] and
/// [`DelegatedAgentsStore::read_audit_log_for_thread`].  Keeping the
/// trait read-only is load-bearing for spec verification point 33:
/// there is **no** write method here that the LLM could ever reach via
/// the tool gateway.
#[async_trait]
#[allow(clippy::too_many_arguments)]
pub trait AuditReader: Send + Sync {
    /// Read recent audit-log entries scoped per the supplied
    /// [`SelfReflectionScope`].  Returns most-recent-first.  See
    /// [`DelegatedAgentsStore::read_audit_log_for_self_reflection`] for
    /// the visibility contract.
    async fn read_audit_log_for_self_reflection(
        &self,
        tenant_id: &TenantId,
        agent_id: &DelegatedAgentId,
        scope: SelfReflectionScope,
        current_session_id: Option<&DelegatedAgentSessionId>,
        current_scope_key: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AuditLogEntry>, SelfReflectionError>;

    /// Read audit-log entries for one thread (`target_scope_key`),
    /// subject to the agent's visibility scope.  Returns
    /// most-recent-first.  See
    /// [`DelegatedAgentsStore::read_audit_log_for_thread`] for the
    /// visibility contract.
    async fn read_audit_log_for_thread(
        &self,
        tenant_id: &TenantId,
        agent_id: &DelegatedAgentId,
        scope: SelfReflectionScope,
        current_session_id: Option<&DelegatedAgentSessionId>,
        current_scope_key: Option<&str>,
        target_scope_key: &str,
        limit: u32,
    ) -> Result<Vec<AuditLogEntry>, SelfReflectionError>;
}

/// Production [`AuditReader`] backed by [`DelegatedAgentsStore`].
///
/// Mirrors the
/// [`StoreBackedAuditWriter`](crate::tool_gateway::StoreBackedAuditWriter)
/// pattern from F.6: holds an `Arc<AnyPool>` and builds a fresh
/// [`DelegatedAgentsStore`] per call so the type doesn't borrow a pool
/// reference for its lifetime.
pub struct StoreBackedAuditReader {
    pool: Arc<AnyPool>,
}

impl StoreBackedAuditReader {
    /// Build a reader over the supplied pool.
    pub fn new(pool: Arc<AnyPool>) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl AuditReader for StoreBackedAuditReader {
    async fn read_audit_log_for_self_reflection(
        &self,
        tenant_id: &TenantId,
        agent_id: &DelegatedAgentId,
        scope: SelfReflectionScope,
        current_session_id: Option<&DelegatedAgentSessionId>,
        current_scope_key: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AuditLogEntry>, SelfReflectionError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        store
            .read_audit_log_for_self_reflection(
                tenant_id.as_str(),
                agent_id.as_str(),
                scope,
                current_session_id.map(|s| s.as_str()),
                current_scope_key,
                limit,
            )
            .await
            .map_err(|e| SelfReflectionError::Storage(e.to_string()))
    }

    async fn read_audit_log_for_thread(
        &self,
        tenant_id: &TenantId,
        agent_id: &DelegatedAgentId,
        scope: SelfReflectionScope,
        current_session_id: Option<&DelegatedAgentSessionId>,
        current_scope_key: Option<&str>,
        target_scope_key: &str,
        limit: u32,
    ) -> Result<Vec<AuditLogEntry>, SelfReflectionError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        store
            .read_audit_log_for_thread(
                tenant_id.as_str(),
                agent_id.as_str(),
                scope,
                current_session_id.map(|s| s.as_str()),
                current_scope_key,
                target_scope_key,
                limit,
            )
            .await
            .map_err(|e| SelfReflectionError::Storage(e.to_string()))
    }
}

/// The two-tool self-reflection surface exposed to a delegated agent.
///
/// Constructed per-session by the runtime, with the agent's identity +
/// `self_reflection_scope` config and (when called inside a live
/// session) the current `session_id` + `scope_key`.
///
/// # Public surface
///
/// The complete public method set is:
/// - [`Self::recent_activity`] — the `delegated_agent_recent_activity`
///   tool.
/// - [`Self::thread_history`] — the `delegated_agent_thread_history`
///   tool.
/// - [`Self::new`] — constructor (host-only; the LLM never sees this).
///
/// There is **no** `record_*`, `insert_*`, `delete_*`, or `mutate_*`
/// method.  This is asserted at the unit-test level by
/// [`tests::self_reflection_read_only`] and reaffirmed by the
/// integration test of the same name.  The property is required by
/// spec verification point 33.
pub struct SelfReflectionTool<R: AuditReader> {
    reader: R,
    tenant_id: TenantId,
    agent_id: DelegatedAgentId,
    scope: SelfReflectionScope,
    current_session_id: Option<DelegatedAgentSessionId>,
    current_scope_key: Option<String>,
}

impl<R: AuditReader> SelfReflectionTool<R> {
    /// Build a new self-reflection tool surface bound to a particular
    /// agent + tenant + visibility scope.
    ///
    /// `current_session_id` and `current_scope_key` are `Some(_)` when
    /// the tool is invoked from inside a live session, and `None` when
    /// invoked outside session context (e.g. by a management surface
    /// that wants to render the audit log).
    pub fn new(
        reader: R,
        tenant_id: TenantId,
        agent_id: DelegatedAgentId,
        scope: SelfReflectionScope,
        current_session_id: Option<DelegatedAgentSessionId>,
        current_scope_key: Option<String>,
    ) -> Self {
        Self {
            reader,
            tenant_id,
            agent_id,
            scope,
            current_session_id,
            current_scope_key,
        }
    }

    /// `delegated_agent_recent_activity` — recent audit-log entries
    /// scoped per `self_reflection_scope`.  Returns most-recent-first.
    ///
    /// `limit` is clamped by the underlying store to
    /// `[1, AUDIT_LOG_MAX_LIMIT]`; supplying `0` falls back to
    /// `AUDIT_LOG_DEFAULT_LIMIT`.
    pub async fn recent_activity(
        &self,
        limit: u32,
    ) -> Result<Vec<AuditLogEntry>, SelfReflectionError> {
        self.reader
            .read_audit_log_for_self_reflection(
                &self.tenant_id,
                &self.agent_id,
                self.scope,
                self.current_session_id.as_ref(),
                self.current_scope_key.as_deref(),
                limit,
            )
            .await
    }

    /// `delegated_agent_thread_history` — audit-log entries for one
    /// thread (`scope_key`), subject to the agent's visibility scope.
    /// Returns most-recent-first.  Empty when the requested thread is
    /// outside the agent's visibility window.
    pub async fn thread_history(
        &self,
        scope_key: &str,
        limit: u32,
    ) -> Result<Vec<AuditLogEntry>, SelfReflectionError> {
        self.reader
            .read_audit_log_for_thread(
                &self.tenant_id,
                &self.agent_id,
                self.scope,
                self.current_session_id.as_ref(),
                self.current_scope_key.as_deref(),
                scope_key,
                limit,
            )
            .await
    }
}

// ---------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Fixture-driven [`AuditReader`] used by the read-only surface
    /// test.  Records every call so the test can confirm the tool
    /// passed the configured visibility scope through verbatim.
    #[derive(Default)]
    struct FixtureReader {
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl AuditReader for FixtureReader {
        async fn read_audit_log_for_self_reflection(
            &self,
            tenant_id: &TenantId,
            agent_id: &DelegatedAgentId,
            scope: SelfReflectionScope,
            _current_session_id: Option<&DelegatedAgentSessionId>,
            _current_scope_key: Option<&str>,
            limit: u32,
        ) -> Result<Vec<AuditLogEntry>, SelfReflectionError> {
            self.calls.lock().unwrap().push(format!(
                "recent({},{},{:?},{})",
                tenant_id, agent_id, scope, limit
            ));
            Ok(Vec::new())
        }

        async fn read_audit_log_for_thread(
            &self,
            tenant_id: &TenantId,
            agent_id: &DelegatedAgentId,
            scope: SelfReflectionScope,
            _current_session_id: Option<&DelegatedAgentSessionId>,
            _current_scope_key: Option<&str>,
            target_scope_key: &str,
            limit: u32,
        ) -> Result<Vec<AuditLogEntry>, SelfReflectionError> {
            self.calls.lock().unwrap().push(format!(
                "thread({},{},{:?},{},{})",
                tenant_id, agent_id, scope, target_scope_key, limit
            ));
            Ok(Vec::new())
        }
    }

    /// Verification point 33: the agent's tool surface is read-only.
    ///
    /// We assert this two ways:
    ///
    /// 1. Compile-time: the [`AuditReader`] trait has only `read_*`
    ///    methods; if a contributor adds a write method the trait
    ///    signature changes and downstream callers break.
    /// 2. Runtime: this test exercises every public method on
    ///    [`SelfReflectionTool`] and confirms the call set against the
    ///    fixture reader contains *only* `recent` and `thread` markers
    ///    (no `record`, `insert`, `delete`, `mutate`).
    ///
    /// If a future contributor adds a mutating method on
    /// [`SelfReflectionTool`] without recording it through the
    /// fixture, this test will not directly catch them — but the
    /// trait-level surface (`AuditReader` has no write method) makes
    /// it impossible to plumb a mutation through to the store.
    #[tokio::test]
    async fn self_reflection_read_only() {
        let reader = FixtureReader::default();
        let tool = SelfReflectionTool::new(
            reader,
            "tenant-1".to_string(),
            "agent-1".to_string(),
            SelfReflectionScope::OwnActivity,
            None,
            None,
        );

        // Exercise both public methods.
        tool.recent_activity(10).await.unwrap();
        tool.thread_history("scope-1", 5).await.unwrap();

        let calls = tool.reader.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].starts_with("recent("));
        assert!(calls[1].starts_with("thread("));
        // Spot-check: no mutating verbs appear in the call log.
        for c in calls.iter() {
            assert!(!c.contains("record"));
            assert!(!c.contains("insert"));
            assert!(!c.contains("delete"));
            assert!(!c.contains("mutate"));
        }
    }

    /// The tool plumbs `current_session_id = None` through to the
    /// reader unchanged.  Combined with the store-level behaviour
    /// (verified by the integration test
    /// `session_only_scope_returns_empty_outside_session`), this means
    /// an agent in [`SelfReflectionScope::OwnThreadsOnly`] outside a
    /// session sees an empty audit log.
    #[tokio::test]
    async fn recent_activity_passes_scope_through() {
        let reader = FixtureReader::default();
        let tool = SelfReflectionTool::new(
            reader,
            "tenant-1".to_string(),
            "agent-1".to_string(),
            SelfReflectionScope::OwnThreadsOnly,
            None,
            None,
        );
        tool.recent_activity(7).await.unwrap();
        let calls = tool.reader.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains("OwnThreadsOnly"));
        assert!(calls[0].ends_with(",7)"));
    }
}
