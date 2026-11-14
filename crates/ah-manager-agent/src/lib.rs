// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-agent tool runtime.
//!
//! Tools the manager-agent's LLM can invoke at runtime.  Each [`Tool`] is
//! identified by a stable name (e.g. `"manager.scheduled_task.create"`)
//! and accepts a JSON input + returns a JSON output.  The runtime
//! dispatches by name; the registry is built at startup.
//!
//! Tools are stateless wrappers around the underlying Rust API
//! (e.g. `ah-scheduled-tasks-tools::ScheduledTaskTools`).  Per-call
//! context (org_id, current_user, etc.) flows in via the
//! [`ToolContext`] argument so the same [`ManagerAgentToolRegistry`]
//! instance can be reused across tenants.
//!
//! # Relationship to the delegated-agent tool gateway
//!
//! This crate is the *manager-agent* surface.  The complementary
//! delegated-agent surface lives in
//! [`ah-delegated-agent-session::tool_gateway`] and intentionally
//! carries a different shape (allowlist enforcement, namespacing per
//! AMPA install, audit-log writes per attempt).  The two surfaces sit
//! on different sides of the security model:
//!
//! * delegated-agent tools = constrained subset the LLM is allowed to
//!   call, gated by the per-agent allowlist + audit log;
//! * manager-agent tools = broader administrative surface the human
//!   operator's manager LLM uses (creating delegated agents, managing
//!   scheduled tasks, managing drafts, etc.).
//!
//! Both surfaces share the same conceptual `Tool` trait (a name + JSON
//! schema + `async execute(input, ctx) -> Result<output>`), but they
//! intentionally do not share the Rust type: the delegated-agent
//! gateway carries an extra allowlist-and-audit layer that does not
//! apply to the manager-agent surface, and conversely the manager
//! surface lets a tool emit a notification through the supplied
//! [`NotificationRouter`] -- something the delegated surface forbids.
//! Keeping the traits separate avoids a single trait carrying a union
//! of obligations that no individual tool honours all of.
//!
//! # Registration shim
//!
//! See [`ah_scheduled_tasks_tools::manager_shim::register_all`] for the
//! companion shim that registers every
//! `manager.scheduled_task.*` tool against a
//! [`ManagerAgentToolRegistry`].

#![deny(missing_docs)]

pub mod decision;
pub mod delivery;
pub mod mechanism;
pub mod openai_chat;
pub mod seed;
pub mod seed_source;
pub mod spawn;

use std::collections::HashMap;
use std::sync::Arc;

use ah_domain_types::scheduled_task::TenantId;
use ah_notification_routing::NotificationRouter;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::AnyPool;
use thiserror::Error;

// =====================================================================
// Tool trait + supporting types
// =====================================================================

/// One callable surface exposed to the manager-agent LLM.
///
/// Each implementation is a stateless wrapper around the underlying
/// Rust API: per-call context flows in via [`ToolContext`], not through
/// constructor state.  This keeps the registry value-type-friendly --
/// the same `Box<dyn Tool>` can be dispatched against any tenant
/// without rebuilding the registry on tenant boundaries.
///
/// Implementors are expected to be cheap to clone in spirit (no large
/// captured state); the registry stores them behind `Box<dyn Tool>`.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Stable, fully-qualified tool name (e.g.
    /// `"manager.scheduled_task.create"`).  This is the lookup key the
    /// LLM emits and the runtime dispatches on.
    fn name(&self) -> &str;

    /// One-line summary shown to the LLM so it can decide whether to
    /// invoke the tool.
    fn description(&self) -> &str;

    /// JSON Schema for the tool's input payload.  The runtime hands
    /// this to the LLM provider's tool-use surface so the model knows
    /// the expected shape; it also doubles as soft validation -- the
    /// runtime does NOT enforce schema conformance before
    /// [`Tool::execute`], so each tool's `execute` implementation must
    /// re-validate the deserialised payload as needed.
    fn input_schema(&self) -> serde_json::Value;

    /// Execute the tool.  `input` is the LLM's tool-use payload as
    /// JSON; `ctx` carries per-call state (tenant id, optional user,
    /// notification router, db pool).  The returned JSON value is
    /// echoed back to the LLM as the tool's result.
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, ToolError>;
}

/// Per-call context handed to [`Tool::execute`].
///
/// Borrowed against the caller's owned state so the registry can be
/// shared across tenants without forcing every tenant to clone the
/// notification router / pool.
pub struct ToolContext<'a> {
    /// The tenant the call is scoped to.  Every tool that touches the
    /// database is expected to filter by this id; cross-tenant calls
    /// are a security bug.
    pub org_id: &'a TenantId,
    /// Optional acting user id.  Useful for audit-log records; tools
    /// that need the user to be present should return
    /// [`ToolError::PermissionDenied`] when this is `None`.
    pub user_id: Option<&'a str>,
    /// The shared sqlx pool.  Tools build per-call store instances
    /// from this borrow so the registry never owns the pool exclusively.
    pub pool: &'a AnyPool,
    /// Optional notification router so tools that want to publish a
    /// notification can do so without orchestrating extra round-trips.
    pub notification_router: Option<&'a Arc<dyn NotificationRouter>>,
}

impl<'a> ToolContext<'a> {
    /// Constructor used by both production wiring + tests.  The
    /// shorter form avoids fiddly struct literals at call sites.
    pub fn new(org_id: &'a TenantId, pool: &'a AnyPool) -> Self {
        Self {
            org_id,
            user_id: None,
            pool,
            notification_router: None,
        }
    }

    /// Builder-style attach for the acting user id.
    pub fn with_user(mut self, user_id: &'a str) -> Self {
        self.user_id = Some(user_id);
        self
    }

    /// Builder-style attach for the notification router.
    pub fn with_notification_router(mut self, router: &'a Arc<dyn NotificationRouter>) -> Self {
        self.notification_router = Some(router);
        self
    }
}

/// Errors a [`Tool::execute`] call may produce.
///
/// The variants are intentionally coarse so the runtime can map them
/// onto provider-specific error envelopes without parsing free-form
/// detail strings.  Tools that need richer semantics should encode
/// them in the detail payload.
#[derive(Debug, Error, Serialize, Deserialize, PartialEq, Eq)]
pub enum ToolError {
    /// The LLM-supplied payload failed validation (e.g. missing
    /// required field, schema mismatch, business-rule violation that
    /// is *the LLM's fault*).
    #[error("invalid input: {detail}")]
    InvalidInput {
        /// Human-readable explanation.
        detail: String,
    },
    /// The referenced entity (task id, run id, etc.) does not exist
    /// within the configured tenant scope.
    #[error("not found: {detail}")]
    NotFound {
        /// Human-readable explanation.
        detail: String,
    },
    /// The caller does not have permission to invoke this tool in the
    /// supplied context (e.g. tool requires a user id but
    /// [`ToolContext::user_id`] is `None`).
    #[error("permission denied: {detail}")]
    PermissionDenied {
        /// Human-readable explanation.
        detail: String,
    },
    /// Any other failure (storage error, downstream RPC failure,
    /// etc.).  Production callers should map this onto a 500 / "tool
    /// failure" envelope; tests treat it as an opaque error string.
    #[error("internal error: {detail}")]
    Internal {
        /// Human-readable explanation.
        detail: String,
    },
}

impl ToolError {
    /// Convenience for the common "wrap a `Display` value" path.
    pub fn internal(err: impl std::fmt::Display) -> Self {
        ToolError::Internal {
            detail: err.to_string(),
        }
    }

    /// Convenience for the common "wrap a `Display` value" path.
    pub fn invalid_input(err: impl std::fmt::Display) -> Self {
        ToolError::InvalidInput {
            detail: err.to_string(),
        }
    }

    /// Convenience for the common "wrap a `Display` value" path.
    pub fn not_found(err: impl std::fmt::Display) -> Self {
        ToolError::NotFound {
            detail: err.to_string(),
        }
    }
}

// =====================================================================
// ToolDescriptor + ManagerAgentToolRegistry
// =====================================================================

/// What the runtime publishes to the LLM provider for a registered
/// tool.  Produced by [`ManagerAgentToolRegistry::descriptors`] in
/// stable iteration order (insertion order) so a deterministic prompt
/// is achievable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    /// Stable tool name (from [`Tool::name`]).
    pub name: String,
    /// Short LLM-visible description (from [`Tool::description`]).
    pub description: String,
    /// JSON Schema for the input payload (from [`Tool::input_schema`]).
    pub input_schema: serde_json::Value,
}

/// Holds the registered tools + dispatches by name.
///
/// Two access patterns:
/// * The runtime calls [`Self::descriptors`] once at startup to build
///   the LLM-visible tool list.
/// * Each LLM tool-use call invokes [`Self::dispatch`] with the
///   selected tool name + the LLM-supplied JSON payload.
///
/// Registry construction is single-threaded by design (build once at
/// startup, share read-only afterwards).  Concurrent registration is
/// not supported.
pub struct ManagerAgentToolRegistry {
    /// Stable insertion-order list so descriptors are deterministic.
    order: Vec<String>,
    tools: HashMap<String, Box<dyn Tool>>,
}

impl Default for ManagerAgentToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ManagerAgentToolRegistry {
    /// Empty registry; populate with [`Self::register`].
    pub fn new() -> Self {
        Self {
            order: Vec::new(),
            tools: HashMap::new(),
        }
    }

    /// Register one tool.  Duplicate names panic in debug builds and
    /// silently overwrite in release builds; production callers are
    /// expected to feed the registry from a single source-of-truth
    /// builder so duplicates indicate a wiring bug.
    pub fn register(&mut self, tool: Box<dyn Tool>) {
        let name = tool.name().to_string();
        if self.tools.contains_key(&name) {
            debug_assert!(
                !self.tools.contains_key(&name),
                "manager-agent tool {name:?} registered twice -- check the wiring"
            );
        } else {
            self.order.push(name.clone());
        }
        self.tools.insert(name, tool);
    }

    /// Dispatch by name.  Returns [`ToolError::NotFound`] when the
    /// tool name is not registered, propagates the underlying tool's
    /// error otherwise.
    pub async fn dispatch(
        &self,
        tool_name: &str,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, ToolError> {
        match self.tools.get(tool_name) {
            Some(tool) => tool.execute(input, ctx).await,
            None => Err(ToolError::NotFound {
                detail: format!("tool {tool_name:?} is not registered"),
            }),
        }
    }

    /// Snapshot of every registered tool, in registration order, for
    /// publishing to the LLM provider's tool-use surface.
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.order
            .iter()
            .filter_map(|name| {
                self.tools.get(name).map(|tool| ToolDescriptor {
                    name: tool.name().to_string(),
                    description: tool.description().to_string(),
                    input_schema: tool.input_schema(),
                })
            })
            .collect()
    }

    /// True when the registry has a tool with the supplied name.
    /// Cheap O(1) lookup; used by tests and by the runtime when it
    /// wants to short-circuit obvious typos before dispatch.
    pub fn has(&self, tool_name: &str) -> bool {
        self.tools.contains_key(tool_name)
    }

    /// Number of registered tools.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// True iff no tool is registered.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

// =====================================================================
// In-crate tests (registry-level invariants)
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal stub tool used by registry tests.
    struct StubTool {
        name: &'static str,
        description: &'static str,
    }

    #[async_trait]
    impl Tool for StubTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            self.description
        }

        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(
            &self,
            input: serde_json::Value,
            _ctx: &ToolContext<'_>,
        ) -> Result<serde_json::Value, ToolError> {
            Ok(serde_json::json!({"echo": input}))
        }
    }

    #[test]
    fn descriptors_preserve_registration_order() {
        let mut reg = ManagerAgentToolRegistry::new();
        reg.register(Box::new(StubTool {
            name: "a",
            description: "first",
        }));
        reg.register(Box::new(StubTool {
            name: "b",
            description: "second",
        }));
        let names: Vec<String> = reg.descriptors().into_iter().map(|d| d.name).collect();
        assert_eq!(names, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn has_and_len_track_registrations() {
        let mut reg = ManagerAgentToolRegistry::new();
        assert!(reg.is_empty());
        assert_eq!(reg.len(), 0);
        reg.register(Box::new(StubTool {
            name: "a",
            description: "first",
        }));
        assert!(!reg.is_empty());
        assert_eq!(reg.len(), 1);
        assert!(reg.has("a"));
        assert!(!reg.has("b"));
    }
}
