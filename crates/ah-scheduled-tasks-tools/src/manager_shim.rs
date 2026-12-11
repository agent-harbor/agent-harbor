// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-agent registration shim for the Scheduled Tasks subsystem.
//!
//! Wave-E of the post-Phase-S follow-on closes the "manager-agent
//! tool-registry shim" entry that was deferred under S.7 because the
//! manager-agent tool runtime crate did not exist in-tree.  That crate
//! now exists as [`ah-manager-agent`] -- this module wraps every
//! method on [`ScheduledTaskTools`] as an
//! [`ah_manager_agent::Tool`] implementation and provides a
//! [`register_all`] helper that adds every `manager.scheduled_task.*`
//! tool to a supplied registry in one call.
//!
//! The bridging is intentionally thin: each tool implementation
//! deserialises the LLM-supplied JSON into the matching `*Input` /
//! id-string pair, constructs a [`ScheduledTaskTools`] from the
//! [`ToolContext`]'s pool + tenant, invokes the underlying method, and
//! serialises the result.  No business logic lives in this module --
//! it exists only to bridge the LLM-callable surface to the typed
//! Rust API.
//!
//! # Tool naming
//!
//! Each tool name matches the spec's "Manager-Agent tool surface"
//! catalogue verbatim:
//!
//! * `manager.scheduled_task.create`
//! * `manager.scheduled_task.list`
//! * `manager.scheduled_task.show`
//! * `manager.scheduled_task.update`
//! * `manager.scheduled_task.pause`
//! * `manager.scheduled_task.resume`
//! * `manager.scheduled_task.trigger`
//! * `manager.scheduled_task.delete`
//! * `manager.scheduled_task.show_runs`
//! * `manager.scheduled_task.cancel_run`
//! * `manager.scheduled_task.parse_natural`
//!
//! # Tool input shapes
//!
//! Tools that operate on a single task / run accept `{ "id": "<...>" }`
//! (and `{ "run_id": "<...>" }` where applicable) alongside the rest
//! of the operation-specific payload.  `id` carries the
//! ScheduledTaskId; `run_id` carries the ScheduledTaskRunId.  The
//! standalone `parse_natural` tool accepts `{ "phrase": "<text>" }`.
//!
//! # Error mapping
//!
//! The thin shim maps the wrapped crate's [`ToolError`] onto
//! [`ah_manager_agent::ToolError`] using the following rules:
//!
//! | `ScheduledTaskTools` `ToolError` variant | `ah-manager-agent` variant     |
//! | ---------------------------------------- | ------------------------------- |
//! | `NotFound`                               | `NotFound`                      |
//! | `InvalidInput(detail)`                   | `InvalidInput { detail }`       |
//! | `Schedule(_)` / `NaturalLanguage(_)`     | `InvalidInput { detail }`       |
//! | `Storage(_)`                             | `Internal { detail }`           |
//! | `Unsupported(_)`                         | `Internal { detail }`           |
//!
//! # Server hooks
//!
//! Under `Replace`, `manager.scheduled_task.trigger` asks the server's
//! [`ServerHooks`] whether a practice-owned task's owner is still effective
//! before it replaces anything, and has them cancel the downstream task of
//! every run it replaces. A server must register the tools with
//! [`register_all_with_server_hooks`]; tools registered with
//! [`register_all`] have no hooks and refuse such a trigger rather than
//! leave the replaced task running.

use crate::{
    CreateInput, ListInput, ParsedScheduleOutput, ScheduledTaskTools, ServerHooks, ShowOutput,
    ToolError, TriggerInput, TriggerOutput, UpdateInput,
};
use ah_domain_types::scheduled_task::{ScheduledTask, ScheduledTaskRun};
use ah_manager_agent::{ManagerAgentToolRegistry, Tool, ToolContext, ToolError as MaToolError};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

// ---------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------

/// Map this crate's [`ToolError`] onto the manager-agent runtime's
/// variant.  Pulled out so every shim tool reuses the same mapping.
fn map_err(err: ToolError) -> MaToolError {
    match err {
        ToolError::NotFound => MaToolError::NotFound {
            detail: "scheduled task or run does not exist within the configured tenant".into(),
        },
        ToolError::InvalidInput(detail) => MaToolError::InvalidInput { detail },
        ToolError::Schedule(e) => MaToolError::InvalidInput {
            detail: format!("schedule error: {e}"),
        },
        ToolError::NaturalLanguage(e) => MaToolError::InvalidInput {
            detail: format!("natural-language parse error: {e}"),
        },
        ToolError::Storage(detail) => MaToolError::Internal {
            detail: format!("storage error: {detail}"),
        },
        // Not the LLM's input but the server's wiring: the surface lacks a
        // capability the call needs.
        ToolError::Unsupported(detail) => MaToolError::Internal {
            detail: format!("unsupported: {detail}"),
        },
    }
}

// ---------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

/// Convenience: deserialise the supplied JSON payload into `T` with a
/// consistent error message for the LLM.
fn parse_input<T: for<'de> Deserialize<'de>>(input: serde_json::Value) -> Result<T, MaToolError> {
    serde_json::from_value::<T>(input)
        .map_err(|e| MaToolError::invalid_input(format!("invalid tool input: {e}")))
}

/// Convenience: serialise a tool's typed output for the LLM.
fn to_value<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, MaToolError> {
    serde_json::to_value(value)
        .map_err(|e| MaToolError::internal(format!("tool output serialisation failed: {e}")))
}

/// Build a [`ScheduledTaskTools`] scoped to the [`ToolContext`]'s pool
/// + tenant.  Tools call this at the top of every `execute`.
fn build_tools<'a>(ctx: &'a ToolContext<'_>) -> ScheduledTaskTools<'a> {
    ScheduledTaskTools::new(ctx.pool, ctx.org_id.clone())
}

// =====================================================================
// Per-tool input envelopes
// =====================================================================

/// `{ "id": "<scheduled-task-id>" }` payload used by every tool that
/// operates on one task.
#[derive(Debug, Deserialize)]
struct TaskIdInput {
    id: String,
}

/// `{ "id": "<task>", "run_id": "<run>" }` payload used by
/// `cancel_run`.
#[derive(Debug, Deserialize)]
struct CancelRunInput {
    id: String,
    run_id: String,
}

/// `{ "id": "<task>", "limit": <n> }` payload used by `show_runs`.
#[derive(Debug, Deserialize)]
struct ShowRunsInput {
    id: String,
    #[serde(default = "default_show_runs_limit")]
    limit: u32,
}

fn default_show_runs_limit() -> u32 {
    10
}

/// `{ "id": "<task>", ...UpdateInput }` payload used by `update`.
#[derive(Debug, Deserialize)]
struct UpdateEnvelope {
    id: String,
    #[serde(flatten)]
    patch: UpdateInput,
}

/// `{ "id": "<task>", ...TriggerInput }` payload used by `trigger`.
#[derive(Debug, Deserialize)]
struct TriggerEnvelope {
    id: String,
    #[serde(default)]
    override_prompt: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
}

impl TriggerEnvelope {
    fn into_payload(self) -> (String, TriggerInput) {
        (
            self.id,
            TriggerInput {
                override_prompt: self.override_prompt,
                labels: self.labels,
            },
        )
    }
}

/// `{ "phrase": "every Monday at 9am Berlin" }` payload used by
/// `parse_natural`.
#[derive(Debug, Deserialize)]
struct ParseNaturalInput {
    phrase: String,
}

// =====================================================================
// Shim tools (one per ScheduledTaskTools method)
// =====================================================================

/// `manager.scheduled_task.create`
pub struct ScheduledTaskCreateTool;

#[async_trait]
impl Tool for ScheduledTaskCreateTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.create"
    }
    fn description(&self) -> &str {
        "Create a scheduled task from a structured payload (schedule + target + lifecycle policies). \
         Returns the freshly-allocated task row."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["name", "schedule", "target"],
            "properties": {
                "name": { "type": "string", "minLength": 1 },
                "description": { "type": ["string", "null"] },
                "schedule": {
                    "type": "object",
                    "required": ["trigger", "timezone"],
                    "description": "ScheduleSpec: trigger (cron/interval/rrule), timezone, optional jitter_secs and natural_language_hint."
                },
                "target": {
                    "type": "object",
                    "description": "ScheduledTaskSpec: task_payload_json or delegated_agent_inbound payload."
                },
                "concurrency_policy": { "type": "string", "enum": ["Allow", "Forbid", "Replace"] },
                "misfire_policy": {
                    "type": "object",
                    "description": "Internally-tagged MisfirePolicy: {\"kind\":\"run_once\"} or {\"kind\":\"run_all\",\"catch_up_window_secs\":<n>}.",
                    "properties": { "kind": { "type": "string", "enum": ["run_once", "run_all"] } }
                },
                "history_retention": { "type": "object" },
                "status": { "type": "string", "enum": ["Enabled", "Paused", "Disabled"] },
                "paused_until": { "type": ["string", "null"], "format": "date-time" }
            },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let payload: CreateInput = parse_input(input)?;
        let task: ScheduledTask = build_tools(ctx).create(payload).await.map_err(map_err)?;
        to_value(&task)
    }
}

/// `manager.scheduled_task.list`
pub struct ScheduledTaskListTool;

#[async_trait]
impl Tool for ScheduledTaskListTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.list"
    }
    fn description(&self) -> &str {
        "List all scheduled tasks in the active tenant. Filter by paused status and / or by \
         include_disabled to surface soft-deleted rows."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "include_disabled": { "type": "boolean", "default": false },
                "paused": { "type": ["boolean", "null"] }
            },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        // List accepts an empty body; default it when nothing is supplied.
        let payload: ListInput =
            if input.is_null() || matches!(input.as_object(), Some(o) if o.is_empty()) {
                ListInput::default()
            } else {
                parse_input(input)?
            };
        let tasks = build_tools(ctx).list(payload).await.map_err(map_err)?;
        to_value(&tasks)
    }
}

/// `manager.scheduled_task.show`
pub struct ScheduledTaskShowTool;

#[async_trait]
impl Tool for ScheduledTaskShowTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.show"
    }
    fn description(&self) -> &str {
        "Show one scheduled task: the configuration row + the next 5 wall-clock fires + the last \
         10 run rows in a single response."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string", "minLength": 1 } },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let TaskIdInput { id } = parse_input(input)?;
        let out: ShowOutput = build_tools(ctx).show(&id).await.map_err(map_err)?;
        to_value(&out)
    }
}

/// `manager.scheduled_task.update`
pub struct ScheduledTaskUpdateTool;

#[async_trait]
impl Tool for ScheduledTaskUpdateTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.update"
    }
    fn description(&self) -> &str {
        "Patch a scheduled task: any subset of name / description / schedule / target / lifecycle \
         policies / paused_until. Absent fields preserve the stored row's value."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "minLength": 1 },
                "name": { "type": ["string", "null"] },
                "description": { "type": ["string", "null"] },
                "clear_description": { "type": "boolean", "default": false },
                "status": { "type": ["string", "null"], "enum": ["Enabled", "Paused", "Disabled", null] },
                "paused_until": { "type": ["string", "null"], "format": "date-time" },
                "clear_paused_until": { "type": "boolean", "default": false },
                "schedule": { "type": ["object", "null"] },
                "target": { "type": ["object", "null"] },
                "concurrency_policy": { "type": ["string", "null"] },
                "misfire_policy": { "type": ["string", "null"] },
                "history_retention": { "type": ["object", "null"] }
            },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let UpdateEnvelope { id, patch } = parse_input(input)?;
        let updated: ScheduledTask = build_tools(ctx).update(&id, patch).await.map_err(map_err)?;
        to_value(&updated)
    }
}

/// `manager.scheduled_task.pause`
pub struct ScheduledTaskPauseTool;

#[async_trait]
impl Tool for ScheduledTaskPauseTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.pause"
    }
    fn description(&self) -> &str {
        "Flip a scheduled task's status to Paused. Idempotent on an already-paused row."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string", "minLength": 1 } },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let TaskIdInput { id } = parse_input(input)?;
        let task: ScheduledTask = build_tools(ctx).pause(&id).await.map_err(map_err)?;
        to_value(&task)
    }
}

/// `manager.scheduled_task.resume`
pub struct ScheduledTaskResumeTool;

#[async_trait]
impl Tool for ScheduledTaskResumeTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.resume"
    }
    fn description(&self) -> &str {
        "Flip a paused scheduled task back to Enabled and recompute next_fire_at from now. \
         Idempotent on an already-enabled row."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string", "minLength": 1 } },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let TaskIdInput { id } = parse_input(input)?;
        let task: ScheduledTask = build_tools(ctx).resume(&id).await.map_err(map_err)?;
        to_value(&task)
    }
}

/// `manager.scheduled_task.trigger`
///
/// Carries the server's [`ServerHooks`], when the tools were registered
/// with them ([`register_all_with_server_hooks`]), to the
/// [`ScheduledTaskTools`] each call builds: a `Replace` trigger checks a
/// practice-owned task's owner and cancels the downstream task of every run
/// it replaces through them. The hooks are server wiring, the same for
/// every tenant (each call names its tenant), so the registered tool still
/// serves any tenant, and per-call context still comes in through the
/// [`ToolContext`], as the [`Tool`] contract asks.
#[derive(Default)]
pub struct ScheduledTaskTriggerTool {
    server_hooks: Option<Arc<dyn ServerHooks>>,
}

impl ScheduledTaskTriggerTool {
    /// A trigger tool whose calls act on in-flight runs through `hooks`.
    pub fn with_server_hooks(hooks: Arc<dyn ServerHooks>) -> Self {
        Self {
            server_hooks: Some(hooks),
        }
    }
}

#[async_trait]
impl Tool for ScheduledTaskTriggerTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.trigger"
    }
    fn description(&self) -> &str {
        "Fire a scheduled task immediately by inserting a Pending run at fire_at=now. Honours the \
         configured ConcurrencyPolicy: Allow always inserts; Forbid records a Skipped row when an \
         in-flight run exists; Replace records a Skipped row for a practice-owned task whose owner \
         is not effective, and otherwise flips every in-flight run to Replaced and requests a \
         cancel of its downstream task before inserting (refused, with nothing changed, when \
         the server provides no way to cancel that task)."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "minLength": 1 },
                "override_prompt": { "type": ["string", "null"] },
                "labels": {
                    "type": "array",
                    "items": { "type": "string" },
                    "default": []
                }
            },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let env: TriggerEnvelope = parse_input(input)?;
        let (id, payload) = env.into_payload();
        let mut tools = build_tools(ctx);
        if let Some(hooks) = &self.server_hooks {
            tools = tools.with_server_hooks(Arc::clone(hooks));
        }
        let out: TriggerOutput = tools.trigger(&id, payload).await.map_err(map_err)?;
        to_value(&out)
    }
}

/// `manager.scheduled_task.delete`
pub struct ScheduledTaskDeleteTool;

#[async_trait]
impl Tool for ScheduledTaskDeleteTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.delete"
    }
    fn description(&self) -> &str {
        "Soft-delete a scheduled task by flipping its status to Disabled. The row is preserved \
         for audit; default list() hides it."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string", "minLength": 1 } },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let TaskIdInput { id } = parse_input(input)?;
        build_tools(ctx).delete(&id).await.map_err(map_err)?;
        Ok(json!({ "deleted": true, "id": id }))
    }
}

/// `manager.scheduled_task.show_runs`
pub struct ScheduledTaskShowRunsTool;

#[async_trait]
impl Tool for ScheduledTaskShowRunsTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.show_runs"
    }
    fn description(&self) -> &str {
        "List the most recent run rows for a scheduled task, newest first. Default limit=10."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "minLength": 1 },
                "limit": { "type": "integer", "minimum": 1, "default": 10 }
            },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let ShowRunsInput { id, limit } = parse_input(input)?;
        let runs: Vec<ScheduledTaskRun> =
            build_tools(ctx).show_runs(&id, limit).await.map_err(map_err)?;
        to_value(&runs)
    }
}

/// `manager.scheduled_task.cancel_run`
pub struct ScheduledTaskCancelRunTool;

#[async_trait]
impl Tool for ScheduledTaskCancelRunTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.cancel_run"
    }
    fn description(&self) -> &str {
        "Cancel an in-flight run by flipping its state to Cancelled with ended_at=now. \
         Idempotent on rows already in a terminal state (returns the row unchanged)."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["id", "run_id"],
            "properties": {
                "id": { "type": "string", "minLength": 1 },
                "run_id": { "type": "string", "minLength": 1 }
            },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let CancelRunInput { id, run_id } = parse_input(input)?;
        let run: ScheduledTaskRun =
            build_tools(ctx).cancel_run(&id, &run_id).await.map_err(map_err)?;
        to_value(&run)
    }
}

/// `manager.scheduled_task.parse_natural`
pub struct ScheduledTaskParseNaturalTool;

#[async_trait]
impl Tool for ScheduledTaskParseNaturalTool {
    fn name(&self) -> &str {
        "manager.scheduled_task.parse_natural"
    }
    fn description(&self) -> &str {
        "Translate a natural-language description (e.g. \"every weekday at 9am Berlin\") into a \
         ScheduleSpec plus a one-sentence human echo and the next 5 wall-clock fires. Pure -- no \
         DB writes, no LLM round-trip."
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["phrase"],
            "properties": { "phrase": { "type": "string", "minLength": 1 } },
            "additionalProperties": false
        })
    }
    async fn execute(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, MaToolError> {
        let ParseNaturalInput { phrase } = parse_input(input)?;
        let out: ParsedScheduleOutput = build_tools(ctx).parse_natural(&phrase).map_err(map_err)?;
        to_value(&out)
    }
}

// =====================================================================
// register_all
// =====================================================================

/// Register every `manager.scheduled_task.*` tool against the supplied
/// registry, without [`ServerHooks`]: the registered
/// `manager.scheduled_task.trigger` refuses a `Replace` that would have to
/// stop a replaced run's downstream task, and checks only a retired owner.
/// A server that registers the tools must use
/// [`register_all_with_server_hooks`] instead; nothing registers them yet.
///
/// Registration order matches the spec's "Manager-Agent tool surface"
/// table so deterministic prompts are achievable.
pub fn register_all(registry: &mut ManagerAgentToolRegistry) {
    register_tools(registry, None);
}

/// [`register_all`], with the server's [`ServerHooks`], through which
/// `manager.scheduled_task.trigger` checks a practice-owned task's owner
/// and cancels the downstream task of every run it replaces under
/// `Replace`. This is the registration a server must use.
pub fn register_all_with_server_hooks(
    registry: &mut ManagerAgentToolRegistry,
    hooks: Arc<dyn ServerHooks>,
) {
    register_tools(registry, Some(hooks));
}

/// Register every tool, in [`ALL_TOOL_NAMES`] order, handing `hooks` to the
/// tools that act on in-flight runs.
fn register_tools(registry: &mut ManagerAgentToolRegistry, hooks: Option<Arc<dyn ServerHooks>>) {
    let trigger = match hooks {
        Some(hooks) => ScheduledTaskTriggerTool::with_server_hooks(hooks),
        None => ScheduledTaskTriggerTool::default(),
    };
    registry.register(Box::new(ScheduledTaskCreateTool));
    registry.register(Box::new(ScheduledTaskListTool));
    registry.register(Box::new(ScheduledTaskShowTool));
    registry.register(Box::new(ScheduledTaskUpdateTool));
    registry.register(Box::new(ScheduledTaskPauseTool));
    registry.register(Box::new(ScheduledTaskResumeTool));
    registry.register(Box::new(trigger));
    registry.register(Box::new(ScheduledTaskDeleteTool));
    registry.register(Box::new(ScheduledTaskShowRunsTool));
    registry.register(Box::new(ScheduledTaskCancelRunTool));
    registry.register(Box::new(ScheduledTaskParseNaturalTool));
}

/// The stable, ordered tool-name catalogue.  Tests can assert against
/// this; production callers can use it to pre-validate that a
/// registry has every shim tool wired up.
pub const ALL_TOOL_NAMES: [&str; 11] = [
    "manager.scheduled_task.create",
    "manager.scheduled_task.list",
    "manager.scheduled_task.show",
    "manager.scheduled_task.update",
    "manager.scheduled_task.pause",
    "manager.scheduled_task.resume",
    "manager.scheduled_task.trigger",
    "manager.scheduled_task.delete",
    "manager.scheduled_task.show_runs",
    "manager.scheduled_task.cancel_run",
    "manager.scheduled_task.parse_natural",
];

// =====================================================================
// In-crate tests (no DB coupling)
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_tool_names_matches_register_all_iteration_order() {
        let mut reg = ManagerAgentToolRegistry::new();
        register_all(&mut reg);
        let names: Vec<String> = reg.descriptors().into_iter().map(|d| d.name).collect();
        assert_eq!(
            names,
            ALL_TOOL_NAMES.iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn every_shim_tool_advertises_a_unique_name() {
        let mut reg = ManagerAgentToolRegistry::new();
        register_all(&mut reg);
        assert_eq!(reg.len(), ALL_TOOL_NAMES.len());
        for name in ALL_TOOL_NAMES {
            assert!(reg.has(name), "tool {name} must be registered");
        }
    }

    #[test]
    fn every_shim_tool_has_object_input_schema() {
        let mut reg = ManagerAgentToolRegistry::new();
        register_all(&mut reg);
        for desc in reg.descriptors() {
            assert_eq!(
                desc.input_schema["type"],
                "object",
                "{name} input schema must be an object",
                name = desc.name,
            );
        }
    }
}
