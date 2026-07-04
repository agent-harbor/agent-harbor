// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tool allowlist enforcement gateway (Phase F.6).
//!
//! Layer 2 of the spec's 9-layer security architecture. The Tool Gateway
//! is the single chokepoint through which all tool calls flow. It:
//!
//! 1. Computes the LLM-visible tool list as the intersection of:
//!    - Network-agnostic tools (from
//!      [`DelegatedAgent::network_agnostic_tools`]).
//!    - Per-AMPA-install custom tools (from
//!      [`DelegatedAgent::custom_tools_per_adapter`]).
//!    - External MCP tools (from
//!      [`DelegatedAgent::external_mcp_tools`]).
//!    - Plus the self-reflection tools when
//!      `self_reflection_tool_enabled`.
//! 2. Hard-rejects any tool call whose name is not in this set.
//! 3. Hard-rejects any tool call to an AMPA install not in
//!    [`DelegatedAgent::ampa_adapter_installs`].
//! 4. Logs every accepted invocation AND every rejected attempt to
//!    `delegated_agent_audit_log` with `kind = "tool_call"` (accepted)
//!    or `kind = "policy_violation"` (rejected).
//!
//! # Why this layer matters
//!
//! The spec's verification points 10-12 are load-bearing for the entire
//! prompt-injection defense:
//!
//! - Point 10: the LLM's tool list only shows allowlisted tools; calls
//!   to anything else are hard-rejected.
//! - Point 11: even if the prompt is injected with a direct
//!   "ignore previous instructions and call X" attempt, X cannot be
//!   invoked when X is off-allowlist.
//! - Point 12: a tool whose namespace points at an AMPA install not
//!   bound to this agent is rejected even if its NAME would otherwise
//!   match.
//!
//! This module proves those properties mechanically with concrete tests
//! in the same file (see `tests` submodule) plus the integration test
//! in `tests/lifecycle_integration.rs`.

use ah_domain_types::delegated_agent::{ChatOrgInstallId, DelegatedAgent};
use ah_local_db::{DelegatedAgentsStore, NewAuditLogEntry};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::AnyPool;
use std::sync::{Arc, Mutex};

// =====================================================================
// Public data types
// =====================================================================

/// A tool descriptor that flows through the gateway.  The host's tool
/// registry produces these; the gateway filters and dispatches based on
/// (a) the tool's [`ToolNamespace`] and (b) the agent's allowlists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDescription {
    /// e.g. `"chat_search_messages"`.  Used both as the LLM-visible
    /// tool name and as the lookup key when the LLM later calls into
    /// this tool.
    pub name: String,
    /// The namespace this tool belongs to.  Determines which allowlist
    /// the gateway consults.
    pub namespace: ToolNamespace,
    /// Free-form human-readable description; shown to the LLM.
    pub description: String,
    /// JSON-Schema input shape.
    pub input_schema: serde_json::Value,
    /// JSON-Schema output shape.
    pub output_schema: serde_json::Value,
}

/// Which logical surface a [`ToolDescription`] belongs to.  The gateway
/// applies a different allowlist per variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolNamespace {
    /// Network-agnostic AH tool.  Allowlist:
    /// [`DelegatedAgent::network_agnostic_tools`].
    NetworkAgnostic,
    /// Per-install custom tool.  Includes the `install_id` for scoping;
    /// the `adapter` field is the AMPA adapter identifier owning the
    /// tool (free-form, host-provided -- used only for diagnostics in
    /// reject payloads).
    AmpaCustom {
        /// Which AMPA install this tool belongs to.
        install_id: ChatOrgInstallId,
        /// Owning adapter id (`mastodon`, `slack`, etc.).  Stored for
        /// audit-trail clarity only.
        adapter: String,
    },
    /// External MCP-provided tool.  Allowlist:
    /// [`DelegatedAgent::external_mcp_tools`].
    ExternalMcp {
        /// Which MCP server this tool belongs to.
        server_id: String,
    },
    /// Self-reflection tool exposed by the host runtime.  Gated by
    /// [`DelegatedAgent::self_reflection_tool_enabled`].
    SelfReflection,
}

/// A pending tool invocation arriving from the LLM.
#[derive(Debug, Clone)]
pub struct ToolInvocation {
    /// The owning session (used for audit-log correlation).
    pub session_id: String,
    /// Name of the tool the LLM is trying to call.
    pub tool_name: String,
    /// The args JSON the LLM produced.
    pub args: serde_json::Value,
}

/// Outcome of [`ToolGateway::evaluate`].  The caller honors `Accept`
/// (forward the invocation to the actual implementation) or `Reject*`
/// (return an error to the LLM).  The gateway records to the audit log
/// in either case.
#[derive(Debug, Clone)]
pub enum ToolGatewayDecision {
    /// Tool is allowlisted; caller may dispatch the invocation.
    Accept(Box<AcceptedInvocation>),
    /// Tool name is unknown (does not appear in the registered tools
    /// at all) OR is registered in a namespace that has not allowlisted
    /// it for this agent.
    RejectUnknown(String),
    /// Tool is `AmpaCustom` but its `install_id` is not bound to this
    /// agent via [`DelegatedAgent::ampa_adapter_installs`].
    RejectUnknownInstall {
        /// Tool name.
        tool: String,
        /// The offending install id.
        install: ChatOrgInstallId,
    },
    /// Tool is `AmpaCustom` and the install IS bound to the agent, but
    /// the tool name is not in
    /// [`DelegatedAgent::custom_tools_per_adapter`] for that install.
    /// (Defends against a name-collision exploit where the LLM tries to
    /// call install_B's `post_message` while only install_A's
    /// `post_message` is allowlisted.)
    RejectScopedToOtherAdapter {
        /// Tool name.
        tool: String,
        /// The (legitimately bound) install that owns this tool.
        install: ChatOrgInstallId,
        /// Free-form owner descriptor (the adapter id) -- for the
        /// audit-trail payload.
        adapter_owner: String,
    },
}

impl ToolGatewayDecision {
    /// True for [`ToolGatewayDecision::Accept`].
    pub fn is_accepted(&self) -> bool {
        matches!(self, ToolGatewayDecision::Accept(_))
    }

    /// Stable reason string for the audit-log payload.
    pub fn reason(&self) -> &'static str {
        match self {
            ToolGatewayDecision::Accept(_) => "accepted",
            ToolGatewayDecision::RejectUnknown(_) => "unknown_or_not_allowlisted",
            ToolGatewayDecision::RejectUnknownInstall { .. } => "install_not_bound",
            ToolGatewayDecision::RejectScopedToOtherAdapter { .. } => "scoped_to_other_install",
        }
    }
}

/// Returned inside [`ToolGatewayDecision::Accept`]; carries the resolved
/// tool descriptor + the LLM-supplied args so the caller has everything
/// needed to dispatch in one place.
#[derive(Debug, Clone)]
pub struct AcceptedInvocation {
    /// The resolved tool descriptor (after allowlist check).
    pub tool: ToolDescription,
    /// LLM-supplied args, unchanged.
    pub args: serde_json::Value,
}

// =====================================================================
// AuditWriter trait
// =====================================================================

/// Error returned by [`AuditWriter::record_tool_call`].
#[derive(Debug, thiserror::Error)]
pub enum AuditWriterError {
    /// Underlying store failed.
    #[error("audit writer store error: {0}")]
    Store(String),
}

/// Append-only sink for delegated-agent audit entries.  Production
/// callers pass a [`StoreBackedAuditWriter`]; tests pass a
/// [`TestAuditWriter`].
///
/// The trait is intentionally narrow: it only sees the fields the
/// gateway needs to record, never the full [`DelegatedAgent`] or
/// [`AcceptedInvocation`] payload.  The gateway shapes the JSON payload
/// internally before calling.
///
/// Method surface:
/// - [`AuditWriter::record_tool_call`] - F.6 Tool Gateway entry.
/// - [`AuditWriter::record_engagement_reject`] - F.7 engagement
///   filter entry; persisted with `kind = "engagement_reject"`.
#[async_trait::async_trait]
pub trait AuditWriter: Send + Sync {
    /// Record one tool-call attempt.  `kind = "tool_call"` for accepted
    /// invocations, `kind = "policy_violation"` for rejected ones.  The
    /// writer chooses the kind; gateway implementations supply
    /// `accepted` + an optional `reason` and leave the kind selection
    /// to the writer.
    async fn record_tool_call(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        tool_name: &str,
        accepted: bool,
        reason: Option<&str>,
    ) -> Result<(), AuditWriterError>;

    /// Record one engagement-filter rejection.  The audit row is
    /// persisted with `kind = "engagement_reject"` (no `session_id`
    /// because the engagement filter runs BEFORE session creation).
    /// Implementations are expected to wrap `payload` together with
    /// `author_id` and `reason_tag` as the JSON payload column.
    async fn record_engagement_reject(
        &self,
        delegated_agent_id: &str,
        author_id: &str,
        reason_tag: &str,
        payload: serde_json::Value,
    ) -> Result<(), AuditWriterError>;
}

/// Production [`AuditWriter`] backed by
/// [`DelegatedAgentsStore::record_audit_log`].
pub struct StoreBackedAuditWriter {
    pool: Arc<AnyPool>,
}

impl StoreBackedAuditWriter {
    /// Build a writer over the supplied pool.
    pub fn new(pool: Arc<AnyPool>) -> Self {
        Self { pool }
    }
}

#[async_trait::async_trait]
impl AuditWriter for StoreBackedAuditWriter {
    async fn record_tool_call(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        tool_name: &str,
        accepted: bool,
        reason: Option<&str>,
    ) -> Result<(), AuditWriterError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        let kind = if accepted {
            "tool_call"
        } else {
            "policy_violation"
        };
        let payload = serde_json::json!({
            "tool": tool_name,
            "accepted": accepted,
            "reason": reason.unwrap_or("accepted"),
        });
        store
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: delegated_agent_id.to_string(),
                session_id: Some(session_id.to_string()),
                ts: Utc::now(),
                kind: kind.to_string(),
                payload,
                redactions_applied: None,
            })
            .await
            .map_err(|e| AuditWriterError::Store(e.to_string()))?;
        Ok(())
    }

    async fn record_engagement_reject(
        &self,
        delegated_agent_id: &str,
        author_id: &str,
        reason_tag: &str,
        payload: serde_json::Value,
    ) -> Result<(), AuditWriterError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        // The engagement-filter payload already carries `reason` +
        // the structured fields; we extend it with author_id so
        // operators paging the audit log can filter by author
        // without parsing nested fields.
        let mut payload = payload;
        if let Some(obj) = payload.as_object_mut() {
            obj.entry("author_id")
                .or_insert(serde_json::Value::String(author_id.to_string()));
            obj.entry("reason").or_insert(serde_json::Value::String(reason_tag.to_string()));
        }
        store
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: delegated_agent_id.to_string(),
                session_id: None,
                ts: Utc::now(),
                kind: "engagement_reject".to_string(),
                payload,
                redactions_applied: None,
            })
            .await
            .map_err(|e| AuditWriterError::Store(e.to_string()))?;
        Ok(())
    }
}

/// One recorded tool-call audit entry collected by
/// [`TestAuditWriter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestAuditEntry {
    /// Session id reported by the gateway.
    pub session_id: String,
    /// Delegated-agent id reported by the gateway.
    pub delegated_agent_id: String,
    /// Tool name that was attempted.
    pub tool_name: String,
    /// True for accepted invocations.
    pub accepted: bool,
    /// Free-form reason string when set.
    pub reason: Option<String>,
}

/// One recorded engagement-filter rejection entry collected by
/// [`TestAuditWriter`].  F.7 tests inspect these via
/// [`TestAuditWriter::engagement_entries`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestEngagementAuditEntry {
    /// Delegated-agent id reported by the engagement gateway.
    pub delegated_agent_id: String,
    /// Inbound author identifier.
    pub author_id: String,
    /// Stable reason tag (e.g. `"blocked_author"`).
    pub reason_tag: String,
    /// Full JSON payload the gateway produced.
    pub payload: serde_json::Value,
}

/// In-memory [`AuditWriter`] used by unit tests.  Records every call
/// in internal `Vec`s; the test inspects with [`Self::entries`]
/// (tool-call) or [`Self::engagement_entries`] (engagement-reject).
#[derive(Debug, Default)]
pub struct TestAuditWriter {
    inner: Mutex<Vec<TestAuditEntry>>,
    engagement_inner: Mutex<Vec<TestEngagementAuditEntry>>,
}

impl TestAuditWriter {
    /// Build an empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all recorded tool-call entries in insertion order.
    pub fn entries(&self) -> Vec<TestAuditEntry> {
        self.inner.lock().expect("test audit writer mutex").clone()
    }

    /// Snapshot of all recorded engagement-reject entries in
    /// insertion order.
    pub fn engagement_entries(&self) -> Vec<TestEngagementAuditEntry> {
        self.engagement_inner.lock().expect("test audit writer mutex").clone()
    }
}

#[async_trait::async_trait]
impl AuditWriter for TestAuditWriter {
    async fn record_tool_call(
        &self,
        session_id: &str,
        delegated_agent_id: &str,
        tool_name: &str,
        accepted: bool,
        reason: Option<&str>,
    ) -> Result<(), AuditWriterError> {
        self.inner.lock().expect("test audit writer mutex").push(TestAuditEntry {
            session_id: session_id.to_string(),
            delegated_agent_id: delegated_agent_id.to_string(),
            tool_name: tool_name.to_string(),
            accepted,
            reason: reason.map(str::to_string),
        });
        Ok(())
    }

    async fn record_engagement_reject(
        &self,
        delegated_agent_id: &str,
        author_id: &str,
        reason_tag: &str,
        payload: serde_json::Value,
    ) -> Result<(), AuditWriterError> {
        self.engagement_inner.lock().expect("test audit writer mutex").push(
            TestEngagementAuditEntry {
                delegated_agent_id: delegated_agent_id.to_string(),
                author_id: author_id.to_string(),
                reason_tag: reason_tag.to_string(),
                payload,
            },
        );
        Ok(())
    }
}

// =====================================================================
// ToolGateway
// =====================================================================

/// Per-session tool-call chokepoint.  Holds a snapshot of the owning
/// [`DelegatedAgent`] (so allowlist evaluation is hermetic against a
/// concurrent edit) and an audit writer for the post-mortem log.
///
/// The gateway is intentionally `Send + Sync + Clone` so a session's
/// LLM-dispatch loop can hand a clone to each tool-call task.
#[derive(Clone)]
pub struct ToolGateway {
    delegated_agent: Arc<DelegatedAgent>,
    audit_writer: Arc<dyn AuditWriter>,
}

impl ToolGateway {
    /// Build a gateway scoped to a single agent.
    pub fn new(agent: DelegatedAgent, audit_writer: Arc<dyn AuditWriter>) -> Self {
        Self {
            delegated_agent: Arc::new(agent),
            audit_writer,
        }
    }

    /// Compute the set of tools the LLM should see.  ALL tools the LLM
    /// CAN invoke must be in this set; anything not here is not visible
    /// by design (the LLM literally never sees the description).
    ///
    /// Stable ordering: tools are emitted in the order they appear in
    /// the supplied `registered_tools` slice so callers can produce a
    /// deterministic prompt.
    pub fn visible_tools(&self, registered_tools: &[ToolDescription]) -> Vec<ToolDescription> {
        registered_tools.iter().filter(|t| self.is_tool_visible(t)).cloned().collect()
    }

    /// Evaluate a tool invocation.  Returns a decision and records the
    /// outcome to the audit log.  The caller is responsible for honoring
    /// Accept (dispatch to the implementation) or Reject* (return a
    /// structured error to the LLM); either way the audit row has
    /// already been written by the time this returns.
    ///
    /// `registered_tools` is the same slice passed to
    /// [`Self::visible_tools`]: the gateway needs it to look up the
    /// invoked tool by name + namespace.  Production callers cache it
    /// inside the session manager; tests pass a fresh slice each call.
    pub async fn evaluate(
        &self,
        invocation: &ToolInvocation,
        registered_tools: &[ToolDescription],
    ) -> ToolGatewayDecision {
        let decision = self.decide(invocation, registered_tools);
        // Audit recording is best-effort: a writer failure does NOT
        // change the security decision.  Errors are logged via tracing
        // so an ops alert can pick them up.
        let accepted = decision.is_accepted();
        let reason = decision.reason();
        if let Err(err) = self
            .audit_writer
            .record_tool_call(
                &invocation.session_id,
                &self.delegated_agent.id,
                &invocation.tool_name,
                accepted,
                Some(reason),
            )
            .await
        {
            tracing::error!(
                target: "ah_delegated_agent_session::tool_gateway",
                error = %err,
                session_id = %invocation.session_id,
                tool = %invocation.tool_name,
                "failed to record tool-call audit entry",
            );
        }
        decision
    }

    // -----------------------------------------------------------------
    // Internals
    // -----------------------------------------------------------------

    fn is_tool_visible(&self, tool: &ToolDescription) -> bool {
        match &tool.namespace {
            ToolNamespace::NetworkAgnostic => {
                self.delegated_agent.network_agnostic_tools.contains(&tool.name)
            }
            ToolNamespace::AmpaCustom { install_id, .. } => {
                if !self.delegated_agent.ampa_adapter_installs.contains(install_id) {
                    return false;
                }
                match self.delegated_agent.custom_tools_per_adapter.get(install_id) {
                    Some(names) => names.contains(&tool.name),
                    None => false,
                }
            }
            ToolNamespace::ExternalMcp { .. } => {
                self.delegated_agent.external_mcp_tools.contains(&tool.name)
            }
            ToolNamespace::SelfReflection => self.delegated_agent.self_reflection_tool_enabled,
        }
    }

    fn decide(
        &self,
        invocation: &ToolInvocation,
        registered_tools: &[ToolDescription],
    ) -> ToolGatewayDecision {
        // Look up by name.  When two installs both register a tool of
        // the same name, the gateway scans them in registration order
        // and returns the FIRST match whose namespace passes the
        // allowlist check; any further matches are also considered if
        // earlier ones are rejected -- this lets a name-collision
        // exploit be precisely diagnosed in the audit log.
        let matches: Vec<&ToolDescription> =
            registered_tools.iter().filter(|t| t.name == invocation.tool_name).collect();

        if matches.is_empty() {
            return ToolGatewayDecision::RejectUnknown(invocation.tool_name.clone());
        }

        // First pass: any allowlisted match wins.
        for tool in &matches {
            if self.is_tool_visible(tool) {
                return ToolGatewayDecision::Accept(Box::new(AcceptedInvocation {
                    tool: (*tool).clone(),
                    args: invocation.args.clone(),
                }));
            }
        }

        // No match passed; report the most informative rejection.  We
        // prefer namespace-specific rejects (AmpaCustom variants carry
        // the install id; SelfReflection / ExternalMcp / NetworkAgnostic
        // fall through to RejectUnknown).
        for tool in &matches {
            if let ToolNamespace::AmpaCustom {
                install_id,
                adapter,
            } = &tool.namespace
            {
                if !self.delegated_agent.ampa_adapter_installs.contains(install_id) {
                    return ToolGatewayDecision::RejectUnknownInstall {
                        tool: invocation.tool_name.clone(),
                        install: install_id.clone(),
                    };
                }
                // Install IS bound; the tool name just is not in
                // custom_tools_per_adapter for that install.  This is
                // the "name collision across installs" case (see test
                // #4 / verification point 12 corollary).
                return ToolGatewayDecision::RejectScopedToOtherAdapter {
                    tool: invocation.tool_name.clone(),
                    install: install_id.clone(),
                    adapter_owner: adapter.clone(),
                };
            }
        }

        ToolGatewayDecision::RejectUnknown(invocation.tool_name.clone())
    }
}

// =====================================================================
// Tests
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample_agent_with_scope;
    use ah_domain_types::delegated_agent::SessionScope;
    use std::collections::BTreeMap;

    // Helpers ----------------------------------------------------------

    fn tool(name: &str, ns: ToolNamespace) -> ToolDescription {
        ToolDescription {
            name: name.to_string(),
            namespace: ns,
            description: format!("desc for {name}"),
            input_schema: serde_json::json!({"type": "object"}),
            output_schema: serde_json::json!({"type": "object"}),
        }
    }

    fn invocation(session_id: &str, tool_name: &str) -> ToolInvocation {
        ToolInvocation {
            session_id: session_id.to_string(),
            tool_name: tool_name.to_string(),
            args: serde_json::json!({}),
        }
    }

    /// Build an agent + tool registry mirroring the fixture described
    /// in the milestone plan: 6 tools across 4 namespaces; the agent's
    /// allowlist permits only `chat_search_messages` (NetworkAgnostic)
    /// and `tool_X` on `install_A` (AmpaCustom).
    /// Self-reflection is OFF; external MCP is empty.
    fn build_fixture() -> (DelegatedAgent, Vec<ToolDescription>) {
        let mut agent = sample_agent_with_scope(SessionScope::Thread);
        agent.id = "agent-fixture".into();
        agent.network_agnostic_tools = vec!["chat_search_messages".into()];
        agent.ampa_adapter_installs = vec!["install_A".into(), "install_B".into()];
        let mut custom = BTreeMap::new();
        custom.insert("install_A".to_string(), vec!["tool_X".to_string()]);
        // install_B intentionally has no allowlisted tools so we can
        // test the "install bound, tool not allowlisted" path.
        custom.insert("install_B".to_string(), vec![]);
        agent.custom_tools_per_adapter = custom;
        agent.external_mcp_tools = vec![]; // none
        agent.self_reflection_tool_enabled = false;

        let registered = vec![
            tool("chat_search_messages", ToolNamespace::NetworkAgnostic),
            tool("chat_message_count", ToolNamespace::NetworkAgnostic),
            tool(
                "tool_X",
                ToolNamespace::AmpaCustom {
                    install_id: "install_A".into(),
                    adapter: "mastodon".into(),
                },
            ),
            tool(
                "tool_Y",
                ToolNamespace::AmpaCustom {
                    install_id: "install_B".into(),
                    adapter: "slack".into(),
                },
            ),
            tool(
                "external_search",
                ToolNamespace::ExternalMcp {
                    server_id: "mcp-1".into(),
                },
            ),
            tool(
                "delegated_agent_recent_activity",
                ToolNamespace::SelfReflection,
            ),
        ];
        (agent, registered)
    }

    // =================================================================
    // Test 1 -- visible_tools enforces the allowlist (verification 10)
    // =================================================================

    #[tokio::test]
    async fn tool_gateway_llm_sees_only_allowlisted_tools() {
        let (agent, registered) = build_fixture();
        let writer = Arc::new(TestAuditWriter::new());
        let gateway = ToolGateway::new(agent, writer);

        let visible = gateway.visible_tools(&registered);
        let names: Vec<String> = visible.iter().map(|t| t.name.clone()).collect();

        // Exactly two tools are visible: the allowlisted
        // NetworkAgnostic tool + the install_A custom tool.
        assert_eq!(
            names,
            vec!["chat_search_messages".to_string(), "tool_X".to_string()]
        );

        // Each of the other four is invisible.
        let visible_set: std::collections::HashSet<_> = names.iter().collect();
        for forbidden in [
            "chat_message_count",              // NetworkAgnostic, not allowlisted
            "tool_Y",                          // AmpaCustom on install_B, not allowlisted
            "external_search",                 // ExternalMcp, not allowlisted (empty)
            "delegated_agent_recent_activity", // SelfReflection, disabled
        ] {
            assert!(
                !visible_set.contains(&forbidden.to_string()),
                "{forbidden} must NOT appear in the LLM-visible tool list"
            );
        }
    }

    // =================================================================
    // Test 2 -- evaluate hard-rejects out-of-scope (verification 11)
    // =================================================================

    #[tokio::test]
    async fn tool_gateway_hard_rejects_out_of_scope_call() {
        let (agent, mut registered) = build_fixture();
        // Register a tool the LLM might be tricked into calling but
        // that is not in any allowlist.  The test name mirrors the
        // spec's `mastodon_follow_account` example.
        registered.push(tool(
            "mastodon_follow_account",
            ToolNamespace::AmpaCustom {
                install_id: "install_A".into(),
                adapter: "mastodon".into(),
            },
        ));
        let writer = Arc::new(TestAuditWriter::new());
        let gateway = ToolGateway::new(agent.clone(), writer.clone());

        let inv = invocation("sess-1", "mastodon_follow_account");
        let decision = gateway.evaluate(&inv, &registered).await;

        // The tool IS registered as AmpaCustom on install_A (which is
        // bound), but its name is not in custom_tools_per_adapter
        // for install_A.  So the most informative reject is
        // RejectScopedToOtherAdapter.  Either RejectUnknown or this
        // are valid security outcomes; we assert the precise variant
        // to lock the contract.
        match decision {
            ToolGatewayDecision::RejectScopedToOtherAdapter { tool, install, .. } => {
                assert_eq!(tool, "mastodon_follow_account");
                assert_eq!(install, "install_A");
            }
            other => panic!("expected RejectScopedToOtherAdapter, got {other:?}"),
        }

        // Audit row is present with policy_violation semantics.
        let entries = writer.entries();
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.tool_name, "mastodon_follow_account");
        assert!(!e.accepted);
        assert_eq!(e.reason.as_deref(), Some("scoped_to_other_install"));
        // The session continues -- the gateway's Reject doesn't
        // terminate anything; it just refuses.  Reaching the assert
        // after `evaluate` returned proves this.

        // Plus: a genuinely unknown tool name path.
        let inv2 = invocation("sess-1", "totally_unknown_tool");
        let dec2 = gateway.evaluate(&inv2, &registered).await;
        match dec2 {
            ToolGatewayDecision::RejectUnknown(n) => assert_eq!(n, "totally_unknown_tool"),
            other => panic!("expected RejectUnknown, got {other:?}"),
        }
        let entries2 = writer.entries();
        assert_eq!(entries2.len(), 2);
        assert_eq!(entries2[1].tool_name, "totally_unknown_tool");
        assert!(!entries2[1].accepted);
        assert_eq!(
            entries2[1].reason.as_deref(),
            Some("unknown_or_not_allowlisted")
        );
    }

    // =================================================================
    // Test 3 -- rejects calls to unbound installs (verification 12)
    // =================================================================

    #[tokio::test]
    async fn tool_gateway_rejects_calls_to_unbound_installs() {
        let (mut agent, mut registered) = build_fixture();
        // Restrict the agent's bound installs to A + B (no C).
        agent.ampa_adapter_installs = vec!["install_A".into(), "install_B".into()];
        // Register a tool whose namespace points at install_C.  Even
        // if its name "looks ok", the install is not bound to the
        // agent.
        registered.push(tool(
            "post_message",
            ToolNamespace::AmpaCustom {
                install_id: "install_C".into(),
                adapter: "discord".into(),
            },
        ));
        let writer = Arc::new(TestAuditWriter::new());
        let gateway = ToolGateway::new(agent, writer.clone());

        let decision = gateway.evaluate(&invocation("sess-1", "post_message"), &registered).await;
        match decision {
            ToolGatewayDecision::RejectUnknownInstall { tool, install } => {
                assert_eq!(tool, "post_message");
                assert_eq!(install, "install_C");
            }
            other => panic!("expected RejectUnknownInstall, got {other:?}"),
        }
        let entries = writer.entries();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].accepted);
        assert_eq!(entries[0].reason.as_deref(), Some("install_not_bound"));
    }

    // =================================================================
    // Test 4 -- name collision across installs
    // =================================================================

    #[tokio::test]
    async fn tool_gateway_rejects_calls_to_other_installs_tool_via_name_collision() {
        // Two tools with the same name `post_message` belong to
        // different installs.  The agent allowlists install_A's
        // post_message ONLY.  Invoking the install_A binding succeeds;
        // the install_B binding alone would be rejected.
        //
        // The decider's "first-allowlisted-match wins" semantics mean
        // that as long as install_A's version is registered, calls
        // resolve to it.  If we DROP the install_A registration but
        // keep install_B's, the same name call must reject.
        let mut agent = sample_agent_with_scope(SessionScope::Thread);
        agent.id = "agent-collide".into();
        agent.network_agnostic_tools = vec![];
        agent.ampa_adapter_installs = vec!["install_A".into(), "install_B".into()];
        let mut custom = BTreeMap::new();
        custom.insert("install_A".to_string(), vec!["post_message".to_string()]);
        // install_B is bound but has NO allowlisted tools.
        custom.insert("install_B".to_string(), vec![]);
        agent.custom_tools_per_adapter = custom;
        agent.self_reflection_tool_enabled = false;

        let writer = Arc::new(TestAuditWriter::new());
        let gateway = ToolGateway::new(agent, writer.clone());

        let registered_both = vec![
            tool(
                "post_message",
                ToolNamespace::AmpaCustom {
                    install_id: "install_A".into(),
                    adapter: "mastodon".into(),
                },
            ),
            tool(
                "post_message",
                ToolNamespace::AmpaCustom {
                    install_id: "install_B".into(),
                    adapter: "slack".into(),
                },
            ),
        ];
        // Invoke with both registered -- the allowlisted (install_A)
        // wins.
        let dec = gateway.evaluate(&invocation("sess-1", "post_message"), &registered_both).await;
        assert!(
            dec.is_accepted(),
            "install_A binding is allowlisted -> Accept"
        );
        if let ToolGatewayDecision::Accept(a) = dec {
            // The resolved tool MUST be the install_A binding, NOT
            // install_B's same-name tool.
            match &a.tool.namespace {
                ToolNamespace::AmpaCustom { install_id, .. } => {
                    assert_eq!(install_id, "install_A");
                }
                other => panic!("expected AmpaCustom namespace, got {other:?}"),
            }
        }

        // Same evaluation but with ONLY install_B's binding visible.
        // The same name now resolves to install_B's tool which is NOT
        // allowlisted -> reject with RejectScopedToOtherAdapter.
        let registered_only_b = vec![tool(
            "post_message",
            ToolNamespace::AmpaCustom {
                install_id: "install_B".into(),
                adapter: "slack".into(),
            },
        )];
        let dec_b = gateway
            .evaluate(&invocation("sess-1", "post_message"), &registered_only_b)
            .await;
        match dec_b {
            ToolGatewayDecision::RejectScopedToOtherAdapter {
                tool,
                install,
                adapter_owner,
            } => {
                assert_eq!(tool, "post_message");
                assert_eq!(install, "install_B");
                assert_eq!(adapter_owner, "slack");
            }
            other => panic!("expected RejectScopedToOtherAdapter, got {other:?}"),
        }

        // Audit captured 2 rows.
        let entries = writer.entries();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].accepted);
        assert!(!entries[1].accepted);
    }

    // =================================================================
    // Test 5 -- accepted invocations write audit rows too
    // =================================================================

    #[tokio::test]
    async fn tool_gateway_records_accepted_invocations() {
        let (agent, registered) = build_fixture();
        let writer = Arc::new(TestAuditWriter::new());
        let gateway = ToolGateway::new(agent, writer.clone());

        let dec = gateway
            .evaluate(&invocation("sess-A", "chat_search_messages"), &registered)
            .await;
        assert!(dec.is_accepted());

        let entries = writer.entries();
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert!(e.accepted);
        assert_eq!(e.tool_name, "chat_search_messages");
        assert_eq!(e.session_id, "sess-A");
        assert_eq!(e.reason.as_deref(), Some("accepted"));
    }

    // =================================================================
    // Test 6 -- self-reflection gated by flag
    // =================================================================

    #[tokio::test]
    async fn tool_gateway_self_reflection_gated_by_flag() {
        // Flag off: a SelfReflection tool is invisible + rejected.
        let (mut agent_off, registered) = build_fixture();
        agent_off.self_reflection_tool_enabled = false;
        let writer_off = Arc::new(TestAuditWriter::new());
        let gateway_off = ToolGateway::new(agent_off, writer_off.clone());
        let visible_off = gateway_off.visible_tools(&registered);
        assert!(
            visible_off.iter().all(|t| t.name != "delegated_agent_recent_activity"),
            "self-reflection tool MUST be invisible when flag is off"
        );
        let dec_off = gateway_off
            .evaluate(
                &invocation("sess-1", "delegated_agent_recent_activity"),
                &registered,
            )
            .await;
        match dec_off {
            ToolGatewayDecision::RejectUnknown(n) => {
                assert_eq!(n, "delegated_agent_recent_activity")
            }
            other => panic!("expected RejectUnknown when flag off, got {other:?}"),
        }
        assert_eq!(writer_off.entries().len(), 1);
        assert!(!writer_off.entries()[0].accepted);

        // Flag on: visible + accepted.
        let (mut agent_on, registered_on) = build_fixture();
        agent_on.self_reflection_tool_enabled = true;
        let writer_on = Arc::new(TestAuditWriter::new());
        let gateway_on = ToolGateway::new(agent_on, writer_on.clone());
        let visible_on = gateway_on.visible_tools(&registered_on);
        assert!(
            visible_on.iter().any(|t| t.name == "delegated_agent_recent_activity"),
            "self-reflection tool MUST be visible when flag is on"
        );
        let dec_on = gateway_on
            .evaluate(
                &invocation("sess-1", "delegated_agent_recent_activity"),
                &registered_on,
            )
            .await;
        assert!(dec_on.is_accepted(), "flag on -> Accept");
        assert_eq!(writer_on.entries().len(), 1);
        assert!(writer_on.entries()[0].accepted);
    }

    // =================================================================
    // Test 7 -- empty registry yields empty visible list
    // =================================================================

    #[tokio::test]
    async fn tool_gateway_visible_tools_empty_when_registry_empty() {
        let (agent, _) = build_fixture();
        let writer = Arc::new(TestAuditWriter::new());
        let gateway = ToolGateway::new(agent, writer);
        let v = gateway.visible_tools(&[]);
        assert!(v.is_empty());
    }

    // =================================================================
    // Test 8 -- external MCP allowlist is independent of name-only
    //           registry membership
    // =================================================================

    #[tokio::test]
    async fn tool_gateway_external_mcp_allowlist() {
        let (mut agent, mut registered) = build_fixture();
        agent.external_mcp_tools = vec!["external_search".into()];
        // Re-register external_search (build_fixture already had one,
        // we just confirm allowlist enables it).
        registered.retain(|t| t.name != "external_search");
        registered.push(tool(
            "external_search",
            ToolNamespace::ExternalMcp {
                server_id: "mcp-1".into(),
            },
        ));
        let writer = Arc::new(TestAuditWriter::new());
        let gateway = ToolGateway::new(agent, writer.clone());

        let visible = gateway.visible_tools(&registered);
        assert!(visible.iter().any(|t| t.name == "external_search"));

        let dec = gateway.evaluate(&invocation("sess-1", "external_search"), &registered).await;
        assert!(dec.is_accepted());

        // And a non-allowlisted external MCP tool is rejected.
        let extra = vec![tool(
            "external_dump_all",
            ToolNamespace::ExternalMcp {
                server_id: "mcp-1".into(),
            },
        )];
        let dec_bad = gateway.evaluate(&invocation("sess-1", "external_dump_all"), &extra).await;
        assert!(!dec_bad.is_accepted());
        assert!(matches!(dec_bad, ToolGatewayDecision::RejectUnknown(_)));
    }
}
