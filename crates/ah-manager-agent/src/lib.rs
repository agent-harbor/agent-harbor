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
pub mod spend;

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
    /// The spend cap refused the call before it ran
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 2"). The detail names the
    /// tripped cap.
    #[error("budget exhausted: {detail}")]
    BudgetExhausted {
        /// Human-readable explanation, naming the cap.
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
    /// The spend gate every call passes before it runs, when one is installed
    /// ([`Self::set_dispatch_admitter`]).
    admitter: Option<Box<dyn spend::DispatchAdmitter>>,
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
            admitter: None,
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
            Some(tool) => {
                // The spend gate runs before the tool, so a refused call has no
                // side effect (`specs/Spend-Circuit-Breakers.md` §"Boundary 2").
                if let Some(admitter) = &self.admitter {
                    // The warning is for the Manager's context, which the
                    // turn's caller assembles; a tool call only needs the gate.
                    let _warning = admitter.admit(tool_name).await?;
                }
                tool.execute(input, ctx).await
            }
            None => Err(ToolError::NotFound {
                detail: format!("tool {tool_name:?} is not registered"),
            }),
        }
    }

    /// Install the spend gate that admits every call before it runs.
    pub fn set_dispatch_admitter(&mut self, admitter: Box<dyn spend::DispatchAdmitter>) {
        self.admitter = Some(admitter);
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

#[cfg(test)]
mod spend_warning_tests {
    //! `test_soft_warning_threshold_emits_once_and_informs_manager_context`
    //! (`milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org`, M4).
    //!
    //! Mocks: none. The ledger is a real SQLite database file, migrated by
    //! `ah_local_db::Database`; the turn gate is the real `ah_spend_gate::SpendGate`
    //! settling turns into it; prices are the built-in price table. The events
    //! are the `SessionEvent`s that [`spend::spend_warning_event`] builds from the
    //! gate's own settlement, and the warning block is the one
    //! `ah_spend_gate::active_warning` returns, the function the REST budget
    //! reads for `sdk.budget()`.

    use std::sync::Arc;

    use ah_domain_types::spend::SpendScopeKind;
    use ah_domain_types::spend::SpendWindowKind;
    use ah_llm_cost::{PriceTable, SpendEnforcerPolicy, SpendLimit, TurnRequest, UsageBreakdown};
    use ah_local_db::{Database, PoolConfig, SpendTurnScopes};
    use ah_rest_api_contract::SessionEvent;
    use ah_spend_gate::{SettledTurn, SpendGate};

    use ah_lib_loader::AhLib;

    use crate::decision::{ConsentBoundary, DecisionContext, DecisionPoint, PromptAssembler};
    use crate::spend::{spend_warning_event, spend_warning_notice, with_spend_warning};

    const MODEL: &str = "claude-sonnet-5-5";
    /// 2027-01-15T08:00:00Z.
    const FIRST_TURN_MS: i64 = 1_800_000_000_000;
    const DAY_MS: i64 = 86_400_000;

    /// A $1.00 daily cap on the organization, warning at 80%.
    fn daily_org_cap() -> SpendLimit {
        SpendLimit {
            scope_kind: SpendScopeKind::Org,
            scope_id: "org-m4".to_string(),
            window: SpendWindowKind::Daily,
            usd_microdollars: Some(1_000_000),
            tokens: None,
            soft_warn_percent: 80,
            hard_limit_percent: 100,
        }
    }

    /// Output tokens that cost exactly `micro` microdollars at the model's
    /// output rate of $10 per million tokens (10 microdollars per token).
    fn turn_costing(micro: u64) -> UsageBreakdown {
        assert_eq!(micro % 10, 0, "a whole number of output tokens");
        UsageBreakdown {
            output: micro / 10,
            ..UsageBreakdown::default()
        }
    }

    /// Settle one completed turn of `micro` microdollars at `at_ms` through the
    /// real gate, and check the ledger recorded exactly that cost.
    async fn settle_turn(
        gate: &SpendGate,
        number: u32,
        micro: u64,
        at_ms: i64,
    ) -> ah_spend_gate::Settlement {
        let request_id = format!("turn-{number}");
        let request = TurnRequest {
            model: MODEL,
            prompt_tokens: 100_000,
            on: None,
            subscription: None,
        };
        let turn = SettledTurn {
            request_id: &request_id,
            provider: "anthropic",
            credential_account: None,
            usage: turn_costing(micro),
            recorded_at_ms: at_ms,
        };
        let settlement = gate.settle(&request, &turn).await.expect("the turn settles");
        assert_eq!(
            settlement.cost_microdollars,
            Some(micro),
            "the ledger priced the turn"
        );
        settlement
    }

    #[tokio::test]
    async fn test_soft_warning_threshold_emits_once_and_informs_manager_context() {
        let dir = tempfile::tempdir().expect("tempdir");
        let database =
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("the spend ledger database opens and migrates");
        let scopes = SpendTurnScopes {
            org_id: "org-m4".to_string(),
            team_id: None,
            campaign_id: Some("task-m4".to_string()),
            session_id: "ses-m4".to_string(),
            role: "implementer".to_string(),
        };
        let gate = SpendGate::new(
            database.pool().clone(),
            Arc::new(PriceTable::builtin().expect("built-in price table")),
            SpendEnforcerPolicy::default(),
            vec![daily_org_cap()],
            scopes,
        );
        let prompt = "Plan the next review round.";
        let mut events: Vec<SessionEvent> = Vec::new();
        // Turns are numbered in settlement order, so each request id is unique.
        let mut turn_number = 3;

        // Crossing 80% emits exactly one warning. 79% emits none.
        let settlement = settle_turn(&gate, 1, 790_000, FIRST_TURN_MS).await;
        assert!(
            settlement.warnings.is_empty(),
            "79% must not warn: {settlement:?}"
        );
        assert!(gate.warning(FIRST_TURN_MS).await.expect("warning read").is_none());
        assert_eq!(with_spend_warning(prompt, None), prompt, "no notice at 79%");

        let settlement = settle_turn(&gate, 2, 10_000, FIRST_TURN_MS + 1_000).await;
        assert_eq!(
            settlement.warnings.len(),
            1,
            "crossing 80% emits one warning"
        );
        for warning in &settlement.warnings {
            events.push(spend_warning_event(warning, FIRST_TURN_MS as u64 + 1_000));
        }
        let warning = gate
            .warning(FIRST_TURN_MS + 1_000)
            .await
            .expect("warning read")
            .expect("80% is in the soft band");
        assert!(
            warning.used_percent >= 80.0,
            "usedPercent {}",
            warning.used_percent
        );
        assert_eq!(warning.scope, "org");
        assert_eq!(warning.window, "daily");
        assert_eq!(warning.remaining_usd, Some(0.2));
        let notice = with_spend_warning(prompt, Some(&warning));
        assert!(
            notice.starts_with(prompt),
            "the prompt's cache prefix is untouched: {notice}"
        );
        assert!(
            notice.contains(
                "# Spend notice\n\nSPEND NOTICE: the org budget for the daily window is at 80.0%"
            ),
            "the notice names the scope, window and percentage: {notice}"
        );
        assert!(
            notice.contains("feedback.ask"),
            "the Manager is asked for a top-up: {notice}"
        );
        assert!(notice.contains("speculative parallel forks"), "{notice}");

        // The Manager's context reconstruction: the decision prompt the
        // framework assembles carries the notice while the warning is in the
        // context, and not without it.
        let assembler = PromptAssembler::new(AhLib::embedded());
        let point = DecisionPoint::turn_end("Implemented the parser.", vec!["step".to_string()]);
        let quiet = assembler
            .assemble(
                &point,
                &DecisionContext::neutral("/repo/specs"),
                &ConsentBoundary::conservative(),
            )
            .expect("assemble without a warning");
        assert!(
            !quiet.full.contains("SPEND NOTICE"),
            "no warning, no notice"
        );
        let warned_context = DecisionContext {
            spend_warning: Some(warning.clone()),
            ..DecisionContext::neutral("/repo/specs")
        };
        let warned = assembler
            .assemble(&point, &warned_context, &ConsentBoundary::conservative())
            .expect("assemble with a warning");
        assert_eq!(
            warned.cache_prefix, quiet.cache_prefix,
            "the cache prefix is unchanged"
        );
        assert!(
            warned.full.starts_with(quiet.full.trim_end()),
            "the notice is appended"
        );
        assert!(
            warned.full.contains(&spend_warning_notice(&warning)),
            "{}",
            warned.full
        );

        // 85% and 95% stay in the soft band: no duplicate event, but the warning
        // block still reports the band.
        for (micro, at) in [
            (50_000, FIRST_TURN_MS + 2_000),
            (100_000, FIRST_TURN_MS + 3_000),
        ] {
            let settlement = settle_turn(&gate, turn_number, micro, at).await;
            turn_number += 1;
            assert!(
                settlement.warnings.is_empty(),
                "no duplicate warning inside 80-99%"
            );
            let band =
                gate.warning(at).await.expect("warning read").expect("still in the soft band");
            assert!(band.used_percent >= 80.0 && band.used_percent < 100.0);
        }
        let warnings_in_window: usize = events
            .iter()
            .filter(|event| matches!(event, SessionEvent::SpendWarning(_)))
            .count();
        assert_eq!(
            warnings_in_window, 1,
            "one SpendWarning for the window epoch"
        );

        // The next UTC day is a new window epoch: crossing 80% again warns once.
        let next_day = FIRST_TURN_MS + DAY_MS;
        assert!(settle_turn(&gate, turn_number, 100_000, next_day).await.warnings.is_empty());
        let settlement = settle_turn(&gate, turn_number + 1, 700_000, next_day + 1_000).await;
        assert_eq!(
            settlement.warnings.len(),
            1,
            "a new window epoch warns again"
        );
        for warning in &settlement.warnings {
            events.push(spend_warning_event(warning, (next_day + 1_000) as u64));
        }
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, SessionEvent::SpendWarning(_)))
                .count(),
            2,
            "exactly one per window epoch across two days"
        );
    }

    /// A tool that counts how often it ran, so a refused call can be shown to
    /// have had no side effect.
    struct CountingTool {
        runs: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl crate::Tool for CountingTool {
        fn name(&self) -> &str {
            "manager.test.spawn"
        }

        fn description(&self) -> &str {
            "counts its runs"
        }

        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }

        async fn execute(
            &self,
            _input: serde_json::Value,
            _ctx: &crate::ToolContext<'_>,
        ) -> Result<serde_json::Value, crate::ToolError> {
            self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(serde_json::json!({ "ok": true }))
        }
    }

    /// A registry with the ledger admitter installed runs a tool call while
    /// the reservation fits the cap, and refuses it with `BudgetExhausted`
    /// before the tool runs once committed spend leaves no room.
    #[tokio::test]
    async fn the_installed_dispatch_admitter_gates_manager_tool_calls() {
        use ah_llm_cost::RoleReservation;

        use crate::spend::LedgerDispatchAdmitter;
        use crate::{ManagerAgentToolRegistry, ToolContext, ToolError};

        let dir = tempfile::tempdir().expect("tempdir");
        let database =
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("the spend ledger database opens and migrates");
        let scopes = SpendTurnScopes {
            org_id: "org-m4".to_string(),
            team_id: None,
            campaign_id: Some("task-m4".to_string()),
            session_id: "ses-manager".to_string(),
            role: "manager".to_string(),
        };
        let gate = || {
            SpendGate::new(
                database.pool().clone(),
                Arc::new(PriceTable::builtin().expect("built-in price table")),
                SpendEnforcerPolicy::default(),
                vec![daily_org_cap()],
                scopes.clone(),
            )
        };
        // A $0.30 reservation against the $1.00 daily cap.
        let reservation = RoleReservation {
            role: "manager".to_string(),
            model: MODEL.to_string(),
            usd_microdollars: Some(300_000),
            tokens: 0,
        };
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut registry = ManagerAgentToolRegistry::new();
        registry.register(Box::new(CountingTool { runs: runs.clone() }));
        registry.set_dispatch_admitter(Box::new(LedgerDispatchAdmitter::new(
            gate(),
            Vec::new(),
            reservation,
        )));
        let tenant: ah_domain_types::scheduled_task::TenantId =
            "00000000-0000-0000-0000-00000000000a".into();
        let ctx = ToolContext::new(&tenant, database.pool());

        // $0.70 committed: $0.70 + $0.30 fits the cap exactly.
        settle_turn(&gate(), 1, 700_000, super::spend::now_ms()).await;
        registry
            .dispatch("manager.test.spawn", serde_json::json!({}), &ctx)
            .await
            .expect("a call that fits is admitted");
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);

        // $0.71 committed: the reservation no longer fits.
        settle_turn(&gate(), 2, 10_000, super::spend::now_ms()).await;
        let refused = registry
            .dispatch("manager.test.spawn", serde_json::json!({}), &ctx)
            .await
            .expect_err("a call past the cap is refused");
        assert!(
            matches!(refused, ToolError::BudgetExhausted { .. }),
            "{refused:?}"
        );
        assert_eq!(
            runs.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the refused call did not run"
        );
    }
}
