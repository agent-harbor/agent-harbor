// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Versioned wire contracts for durable operations, workflow graphs and the
//! workflow registry — `specs/Graph-Workflows.md` §"Shared operation API" and
//! §"Graph definition and builder", milestone GW1 of
//! `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`.
//!
//! Three contracts live here, each carrying its own version so they can evolve
//! independently:
//!
//! | Contract           | Version constant                       | Served by                                  |
//! | ------------------ | -------------------------------------- | ------------------------------------------ |
//! | Operations         | [`OPERATIONS_CONTRACT_VERSION`]        | `/api/v1/tasks/{taskId}/operations`        |
//! | Workflow graph     | [`WORKFLOW_GRAPH_SCHEMA_VERSION`]      | definitions embedded in revisions/requests |
//! | Workflow registry  | [`WORKFLOW_REGISTRY_CONTRACT_VERSION`] | registry revisions                         |
//!
//! **Capability negotiation.** `GET /api/v1/sdk` reports, under `contracts`,
//! which versions of each contract the server speaks and which operation kinds
//! it can execute ([`SdkContracts`]). A client compares that with its own
//! version before it sends anything, and every operation request repeats the
//! version it was written against (`contractVersion`), so a server refuses a
//! request it would otherwise misread with
//! [`ContractErrorCode::UnsupportedContractVersion`] instead of silently
//! dropping fields it does not know. That second check is load-bearing for the
//! same reason `placement.requirements` is advertised: a server that ignores
//! an unknown field would run work its author believed was constrained.
//!
//! **Identity.** An operation's id is derived from the task, its scope and the
//! caller's stable key ([`operation_id`]); the input it was created with is
//! fingerprinted by [`content_digest`] over [`canonical_json`]. A retry with
//! the same key and the same input therefore names the same operation, and a
//! retry with different input under that key is a typed conflict rather than
//! a second piece of work.
//!
//! Everything here is pure data plus deterministic helpers, so the SDK
//! wrappers, the server and tests share one definition of each shape.

use std::collections::BTreeMap;

use ah_domain_types::executor_features::RequiredFeature;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

// ---------------------------------------------------------------------------
// Versions
// ---------------------------------------------------------------------------

/// The operations contract version this build writes.
pub const OPERATIONS_CONTRACT_VERSION: u32 = 1;
/// Every operations contract version this build can read. A request naming any
/// other version is refused before it is interpreted.
pub const SUPPORTED_OPERATIONS_CONTRACT_VERSIONS: &[u32] = &[1];

/// The `schemaVersion` a [`WorkflowDefinition`] written by this build carries.
pub const WORKFLOW_GRAPH_SCHEMA_VERSION: u32 = 1;
/// Every workflow-graph schema version this build can read.
pub const SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS: &[u32] = &[1];

/// The registry revision contract version this build writes.
pub const WORKFLOW_REGISTRY_CONTRACT_VERSION: u32 = 1;
/// Every registry revision contract version this build can read.
pub const SUPPORTED_WORKFLOW_REGISTRY_CONTRACT_VERSIONS: &[u32] = &[1];

/// Longest accepted operation key, run id or definition revision.
pub const MAX_IDENTIFIER_LEN: usize = 200;

// ---------------------------------------------------------------------------
// Capability negotiation
// ---------------------------------------------------------------------------

/// What `GET /api/v1/sdk` reports under `contracts`.
///
/// `operations.kinds` is the set the server can EXECUTE, which is narrower than
/// the vocabulary [`OperationKind`] defines: a kind the contract names but the
/// server does not advertise is refused before anything is recorded
/// ([`ContractErrorCode::UnsupportedOperationKind`]), never accepted and left
/// to fail later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SdkContracts {
    pub operations: OperationsContract,
    pub workflow_graph: WorkflowGraphContract,
    pub workflow_registry: WorkflowRegistryContract,
}

/// The operations contract as one server speaks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationsContract {
    /// Contract versions the server reads; it writes the highest.
    pub versions: Vec<u32>,
    /// Operation kinds the server can execute.
    pub kinds: Vec<OperationKind>,
    /// Explicit lifecycle actions (`cancel`, `resume`).
    pub lifecycle: Vec<String>,
}

/// The workflow-graph contract as one server speaks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowGraphContract {
    /// `schemaVersion` values the server reads.
    pub schema_versions: Vec<u32>,
    /// Node kinds the schema version defines (see [`WorkflowNode`]).
    pub node_kinds: Vec<String>,
    /// Expression operators the schema version defines (see [`Expression`]).
    pub expression_operators: Vec<String>,
}

/// The registry revision contract as one server speaks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRegistryContract {
    pub versions: Vec<u32>,
}

/// Choose the operations contract version for a request.
///
/// The request names the version it was written against; it is accepted only
/// when this build reads exactly that version. There is no "closest version"
/// fallback: a newer client's field this server does not know would otherwise
/// be dropped, which is the silent misreading negotiation exists to prevent.
pub fn negotiate_operations_version(requested: u32) -> Result<u32, ContractError> {
    if SUPPORTED_OPERATIONS_CONTRACT_VERSIONS.contains(&requested) {
        Ok(requested)
    } else {
        Err(ContractError::new(
            ContractErrorCode::UnsupportedContractVersion,
            format!(
                "operations contract version {requested} is not supported; this server reads \
                 {:?}",
                SUPPORTED_OPERATIONS_CONTRACT_VERSIONS
            ),
        )
        .with_field("contractVersion")
        .with_supported(
            SUPPORTED_OPERATIONS_CONTRACT_VERSIONS.iter().map(u32::to_string).collect(),
        ))
    }
}

/// Refuse a workflow definition written for a schema version this build
/// cannot read.
pub fn check_workflow_graph_schema_version(
    definition: &WorkflowDefinition,
) -> Result<(), ContractError> {
    if SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS.contains(&definition.schema_version) {
        Ok(())
    } else {
        Err(ContractError::new(
            ContractErrorCode::UnsupportedContractVersion,
            format!(
                "workflow '{}' declares schemaVersion {}; this server reads {:?}",
                definition.id, definition.schema_version, SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS
            ),
        )
        .with_field("schemaVersion")
        .with_supported(
            SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS.iter().map(u32::to_string).collect(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

/// The operation vocabulary of contract version 1.
///
/// The vocabulary is the contract; which of these a server can execute is
/// advertised separately in [`OperationsContract::kinds`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum OperationKind {
    /// An agent session of a role, inside the task's envelope.
    Session,
    /// A packaged script asset run through an ordinary executor boundary.
    Script,
    /// An invocation of a pinned registry revision, program or command router.
    Workflow,
    /// A registered integration action with an external effect.
    Integration,
    /// A read-only observation returning data or `true`/`false`/`unknown`.
    Observation,
    /// A durable wait on a deadline, event, operation result or human answer.
    Wait,
}

impl OperationKind {
    /// Every kind the contract names, in a stable order.
    pub const ALL: [OperationKind; 6] = [
        Self::Session,
        Self::Script,
        Self::Workflow,
        Self::Integration,
        Self::Observation,
        Self::Wait,
    ];

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Script => "script",
            Self::Workflow => "workflow",
            Self::Integration => "integration",
            Self::Observation => "observation",
            Self::Wait => "wait",
        }
    }

    /// Parse the wire spelling; `None` for anything outside the vocabulary.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl std::fmt::Display for OperationKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where an operation key is resolved.
///
/// "Resolve `key` within the task/run and pinned definition revision": the
/// same key under a different run or revision is a different operation, so a
/// second run of a pinned definition does not collide with the first and a new
/// revision does not inherit an old revision's results.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_revision: Option<String>,
}

/// `POST /api/v1/tasks/{taskId}/operations`, discriminated on `kind`.
///
/// Kind-specific bodies are separate structs, each refusing unknown fields, so
/// a field a newer client sends is a typed refusal rather than silently
/// ignored. A server first reads `contractVersion` and `kind` from the raw
/// body (see [`peek_operation_header`]) so the version and kind refusals are
/// typed even when the rest of the body belongs to a contract it cannot parse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CreateOperationRequest {
    Session(SessionOperationRequest),
}

impl CreateOperationRequest {
    pub fn kind(&self) -> OperationKind {
        match self {
            Self::Session(_) => OperationKind::Session,
        }
    }

    pub fn key(&self) -> &str {
        match self {
            Self::Session(request) => &request.key,
        }
    }

    pub fn scope(&self) -> &OperationScope {
        match self {
            Self::Session(request) => &request.scope,
        }
    }

    pub fn contract_version(&self) -> u32 {
        match self {
            Self::Session(request) => request.contract_version,
        }
    }
}

/// A `session` operation: either LAUNCH a sub-session of `role` with `prompt`,
/// or ADOPT one that already exists (`adoptSessionId`).
///
/// Adoption is how the operation API wraps work started through
/// `spawnSession` or a task graph node instead of launching a duplicate:
/// the operation's execution IS that session, by its existing identity.
///
/// Note what is absent, as on a graph node: no agent, model, executor or
/// sandbox. Placement is expressed as `requires`/`tier`, matched inside the
/// task's envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionOperationRequest {
    pub contract_version: u32,
    pub key: String,
    #[serde(default)]
    pub scope: OperationScope,
    /// Typed input. Part of the operation's identity; validated against
    /// `inputSchema` when one is declared, and handed to the session as its
    /// metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    /// The shape the result must have. Enforced at the session's
    /// `submitResult` and checked again at the operation boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_repair_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub requires: Vec<RequiredFeature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<u64>,
    /// DAG edges into the launched session, as on `spawnSession`: the spawn
    /// helper's own edge plus any merge edges. Part of the operation's
    /// identity, since a different spawner is a different request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parent_session_ids: Vec<String>,
    /// Adopt this existing session of the task instead of launching one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopt_session_id: Option<String>,
}

/// The two fields a server reads before it knows which body it is parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationHeader {
    pub contract_version: u32,
    pub kind: OperationKind,
}

/// Read `contractVersion` and `kind` from a raw operation request, refusing
/// either with a typed error.
///
/// Order matters: the version is checked first, because a request written for
/// a contract this server cannot read may use a `kind` spelling that only
/// exists in that contract.
pub fn peek_operation_header(raw: &Value) -> Result<OperationHeader, ContractError> {
    let object = raw.as_object().ok_or_else(|| {
        ContractError::new(
            ContractErrorCode::InvalidOperation,
            "an operation request must be a JSON object",
        )
    })?;
    let version = object.get("contractVersion").ok_or_else(|| {
        ContractError::new(
            ContractErrorCode::InvalidOperation,
            "an operation request must name the contractVersion it was written against",
        )
        .with_field("contractVersion")
    })?;
    let version =
        version.as_u64().and_then(|value| u32::try_from(value).ok()).ok_or_else(|| {
            ContractError::new(
                ContractErrorCode::InvalidOperation,
                "contractVersion must be a positive integer",
            )
            .with_field("contractVersion")
        })?;
    let contract_version = negotiate_operations_version(version)?;
    let kind = object.get("kind").and_then(Value::as_str).ok_or_else(|| {
        ContractError::new(
            ContractErrorCode::InvalidOperation,
            "an operation request needs a `kind`",
        )
        .with_field("kind")
    })?;
    let kind = OperationKind::parse(kind).ok_or_else(|| {
        ContractError::new(
            ContractErrorCode::UnsupportedOperationKind,
            format!(
                "operation kind '{kind}' is not part of operations contract {contract_version}"
            ),
        )
        .with_field("kind")
        .with_supported(OperationKind::ALL.iter().map(|kind| kind.as_str().to_string()).collect())
    })?;
    Ok(OperationHeader {
        contract_version,
        kind,
    })
}

/// Where an operation has got to.
///
/// `succeeded`, `failed` and `cancelled` are terminal. `blocked` (placement
/// cannot be satisfied) and `deferred` (the spend ceiling would not cover it)
/// are SETTLED but not terminal: nothing will change without an explicit
/// `resume`, so a waiter returns on them, but the operation is not over.
/// Only `succeeded` carries a result; every other status supplies none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum OperationStatus {
    /// Intent recorded; not yet dispatched (or dispatch in doubt and being
    /// reconciled).
    Pending,
    /// Dispatched; its execution has not reached a terminal state.
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Blocked,
    Deferred,
}

impl OperationStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }

    /// Terminal, or waiting on an explicit lifecycle action.
    pub fn is_settled(self) -> bool {
        self.is_terminal() || matches!(self, Self::Blocked | Self::Deferred)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Blocked => "blocked",
            Self::Deferred => "deferred",
        }
    }
}

impl std::fmt::Display for OperationStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who created an operation, from the server-attached SDK identity — never a
/// client-supplied value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationCaller {
    pub role: String,
    pub subject: String,
}

/// What kind of durable evidence a receipt records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OperationReceiptKind {
    /// A session was created for this operation.
    SessionDispatched,
    /// An existing session was adopted as this operation's execution.
    SessionAdopted,
    /// A dispatch whose outcome was in doubt (the server stopped between
    /// creating the session and recording it) was reconciled by finding the
    /// session it created.
    SessionRecovered,
}

/// Durable evidence that an effect happened and what it is called.
///
/// Receipts are append-only; a receipt is what a retry consults before it
/// considers repeating an effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationReceipt {
    pub kind: OperationReceiptKind,
    /// The effect's own identity — for a session, its session id.
    pub reference: String,
    pub attempt: u32,
    pub recorded_at: String,
}

/// The durable operation resource.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationRecord {
    pub contract_version: u32,
    /// Derived from task, scope and key ([`operation_id`]).
    pub id: String,
    pub task_id: String,
    pub key: String,
    #[serde(default)]
    pub scope: OperationScope,
    pub kind: OperationKind,
    pub status: OperationStatus,
    /// [`content_digest`] of the normalized request. Same key + same digest is
    /// a replay; same key + different digest is a conflict.
    pub input_digest: String,
    /// The normalized request this operation was created from.
    pub request: Value,
    /// Incremented on every durable change; the ETag is derived from it.
    pub revision: u64,
    /// Executions started (sessions created or adopted).
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The execution contract (`ExecutionContractRecord.id`) the bound
    /// session was admitted and launched under. Set together with
    /// `session_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_contract: Option<String>,
    /// Present ONLY when `status` is `succeeded` and the execution produced a
    /// result. Absent — not `null` — otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Why the operation is failed, blocked, deferred or cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ContractError>,
    #[serde(default)]
    pub receipts: Vec<OperationReceipt>,
    pub created_by: OperationCaller,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
}

/// Whether a create call made a new operation or replayed an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum OperationDisposition {
    Created,
    Existing,
}

/// The create response: the durable record plus what this call did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateOperationResponse {
    pub disposition: OperationDisposition,
    pub operation: OperationRecord,
}

/// `GET /api/v1/tasks/{taskId}/operations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationList {
    pub operations: Vec<OperationRecord>,
}

/// What happened to an operation, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OperationEventKind {
    IntentRecorded,
    DispatchClaimed,
    Dispatched,
    Adopted,
    Recovered,
    AdmissionDeferred,
    PlacementBlocked,
    DispatchFailed,
    Succeeded,
    Failed,
    CancelRequested,
    Cancelled,
    Resumed,
}

/// One entry of an operation's durable event log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationEvent {
    pub seq: u64,
    pub at: String,
    pub kind: OperationEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `GET /api/v1/tasks/{taskId}/operations/{operationId}/events`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperationEventList {
    pub operation_id: String,
    pub events: Vec<OperationEvent>,
}

// ---------------------------------------------------------------------------
// Typed errors
// ---------------------------------------------------------------------------

/// Machine-readable error codes shared by operation responses, operation
/// records and workflow-graph/registry validation.
///
/// Callers discriminate on the code, never on the message: two refusals with
/// the same HTTP status (a role refusal and a scope refusal are both `403`)
/// call for different responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContractErrorCode {
    /// The request names a contract or schema version this server cannot read.
    UnsupportedContractVersion,
    /// The operation kind is outside the contract, or not executable here.
    UnsupportedOperationKind,
    /// The request is malformed; `field` names where.
    InvalidOperation,
    /// A declared `inputSchema`/`outputSchema` does not compile.
    SchemaInvalid,
    /// `input` does not satisfy `inputSchema`; `violations` lists the paths.
    InputSchemaViolation,
    /// The execution's result does not satisfy `outputSchema`.
    OutputSchemaViolation,
    /// The execution succeeded without producing the declared result.
    OutputMissing,
    /// A referenced asset is missing, unreadable or does not match its digest.
    AssetUnavailable,
    /// The request reaches for something the task's envelope or policy forbids
    /// (an agent, model, executor, sandbox or budget).
    PolicyViolation,
    /// The caller's role may not perform this capability.
    RoleForbidden,
    /// The key already names an operation created from different input.
    OperationKeyConflict,
    OperationNotFound,
    /// The `If-Match` ETag does not match the operation's current revision.
    PreconditionFailed,
    /// The lifecycle action is not valid from the operation's current status.
    InvalidLifecycleTransition,
    /// The session named for adoption is not adoptable (not in this task, not
    /// SDK-spawned work, or already bound to another operation).
    SessionNotAdoptable,
    /// No executor in the task's fleet satisfies the requirements; `unmet`
    /// names the features.
    PlacementUnsatisfied,
    /// The task's spend ceiling would not cover the work; `budget` carries the
    /// numbers.
    BudgetExhausted,
    /// The execution could not be started for a reason other than placement or
    /// budget.
    DispatchFailed,
    /// The execution ended without succeeding.
    ExecutionFailed,
    /// The operation was cancelled through its lifecycle action, or its
    /// execution was stopped.
    Cancelled,
    /// The task already holds the most operations it may.
    OperationLimitExceeded,
}

impl ContractErrorCode {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedContractVersion => "unsupported_contract_version",
            Self::UnsupportedOperationKind => "unsupported_operation_kind",
            Self::InvalidOperation => "invalid_operation",
            Self::SchemaInvalid => "schema_invalid",
            Self::InputSchemaViolation => "input_schema_violation",
            Self::OutputSchemaViolation => "output_schema_violation",
            Self::OutputMissing => "output_missing",
            Self::AssetUnavailable => "asset_unavailable",
            Self::PolicyViolation => "policy_violation",
            Self::RoleForbidden => "role_forbidden",
            Self::OperationKeyConflict => "operation_key_conflict",
            Self::OperationNotFound => "operation_not_found",
            Self::PreconditionFailed => "precondition_failed",
            Self::InvalidLifecycleTransition => "invalid_lifecycle_transition",
            Self::SessionNotAdoptable => "session_not_adoptable",
            Self::PlacementUnsatisfied => "placement_unsatisfied",
            Self::BudgetExhausted => "budget_exhausted",
            Self::DispatchFailed => "dispatch_failed",
            Self::ExecutionFailed => "execution_failed",
            Self::Cancelled => "cancelled",
            Self::OperationLimitExceeded => "operation_limit_exceeded",
        }
    }

    /// The HTTP status a request refused with this code answers with.
    ///
    /// Codes that only ever appear on a record (`placement_unsatisfied`,
    /// `execution_failed`, …) still map to a status so a caller rendering one
    /// as a response has a consistent answer.
    pub fn http_status(self) -> u16 {
        match self {
            Self::UnsupportedContractVersion
            | Self::UnsupportedOperationKind
            | Self::InvalidOperation
            | Self::SchemaInvalid
            | Self::PolicyViolation => 400,
            Self::RoleForbidden => 403,
            Self::OperationNotFound => 404,
            Self::OperationKeyConflict
            | Self::InvalidLifecycleTransition
            | Self::SessionNotAdoptable
            | Self::PlacementUnsatisfied
            | Self::OperationLimitExceeded
            | Self::Cancelled => 409,
            Self::PreconditionFailed => 412,
            Self::InputSchemaViolation | Self::OutputSchemaViolation | Self::OutputMissing => 422,
            Self::AssetUnavailable => 424,
            Self::BudgetExhausted => 429,
            Self::DispatchFailed | Self::ExecutionFailed => 500,
        }
    }
}

impl std::fmt::Display for ContractErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One failing path in a document a schema refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContractViolation {
    /// JSON Pointer into the submitted value; `/` for the root.
    pub path: String,
    pub message: String,
}

/// A placement requirement no executor satisfies — the FEATURE, never the
/// executor that was considered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnmetRequirement {
    pub name: String,
    pub reason: String,
}

/// The numbers behind a `budget_exhausted` refusal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BudgetShortfall {
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    pub reserved: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<f64>,
    pub required: f64,
}

/// A typed error: the body of every refused operation request, and the
/// `error` of a record that did not succeed.
///
/// The code and detail are inline; everything else rides in a boxed
/// [`ContractErrorContext`] flattened into the same JSON object. The box keeps
/// `Result<_, ContractError>` small on every validation path, which is what
/// most of these values travel through; the wire shape is unaffected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContractError {
    pub error: ContractErrorCode,
    pub detail: String,
    #[serde(flatten)]
    pub context: Box<ContractErrorContext>,
}

/// The data a [`ContractError`] carries beside its code.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContractErrorContext {
    /// The request field (dotted path) the error is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The workflow node the error is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// What the server does support, for version and kind refusals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<ContractViolation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmet: Vec<UnmetRequirement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetShortfall>,
    /// For a key conflict: the operation the key already names, and the two
    /// digests that differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_input_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_input_digest: Option<String>,
}

impl ContractError {
    pub fn new(error: ContractErrorCode, detail: impl Into<String>) -> Self {
        Self {
            error,
            detail: detail.into(),
            context: Box::default(),
        }
    }

    pub fn with_field(mut self, field: impl Into<String>) -> Self {
        self.context.field = Some(field.into());
        self
    }

    pub fn with_node(mut self, node: impl Into<String>) -> Self {
        self.context.node = Some(node.into());
        self
    }

    pub fn with_supported(mut self, supported: Vec<String>) -> Self {
        self.context.supported = supported;
        self
    }

    pub fn with_violations(mut self, violations: Vec<ContractViolation>) -> Self {
        self.context.violations = violations;
        self
    }

    pub fn with_unmet(mut self, unmet: Vec<UnmetRequirement>) -> Self {
        self.context.unmet = unmet;
        self
    }

    pub fn with_budget(mut self, budget: BudgetShortfall) -> Self {
        self.context.budget = Some(budget);
        self
    }

    pub fn with_operation(mut self, operation_id: impl Into<String>) -> Self {
        self.context.operation_id = Some(operation_id.into());
        self
    }
}

impl std::fmt::Display for ContractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.error, self.detail)
    }
}

impl std::error::Error for ContractError {}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

/// Check an operation key, run id or definition revision.
///
/// Identifiers become part of a derived id and of log lines, so the alphabet
/// is narrow: ASCII letters and digits, then `.` `_` `:` `/` `@` `-`. A
/// leading separator is refused so a key cannot look like a path.
pub fn validate_identifier(field: &str, value: &str) -> Result<(), ContractError> {
    let valid_start = value.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    let valid_rest = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '@' | '-'));
    if value.len() > MAX_IDENTIFIER_LEN || !valid_start || !valid_rest || value.contains("..") {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!(
                "{field} must be 1..={MAX_IDENTIFIER_LEN} characters of [A-Za-z0-9._:/@-], start \
                 with a letter or digit, and contain no '..'"
            ),
        )
        .with_field(field));
    }
    Ok(())
}

/// The stable id of the operation `key` names inside `task_id` and `scope`.
///
/// Deterministic, so a client that lost every response can recompute it, and
/// so two servers resolving the same key agree without coordinating. The
/// fields are length-prefixed before hashing so no choice of key can collide
/// with a different (scope, key) split.
pub fn operation_id(task_id: &str, scope: &OperationScope, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ah.operation.v1\0");
    for part in [
        task_id,
        scope.run_id.as_deref().unwrap_or(""),
        scope.definition_revision.as_deref().unwrap_or(""),
        key,
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    format!("op_{}", hex_lower(&digest[..16]))
}

/// Whether `value` has the shape [`operation_id`] produces.
///
/// Checked before an id from a URL is used for anything — including as a
/// storage name — so a path segment can never escape the task's store.
pub fn is_operation_id(value: &str) -> bool {
    value.strip_prefix("op_").is_some_and(|hex| {
        hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Serialize `value` canonically: object keys sorted by code point, no
/// insignificant whitespace, numbers and strings as `serde_json` writes them.
///
/// The digest of a request must not depend on the order a client happened to
/// write its keys in, nor on whether `serde_json` was built with
/// `preserve_order` (it is, in this workspace, through `schemars`), so the
/// ordering is imposed here rather than inherited from the map type.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            out.push('{');
            for (index, (key, entry)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(entry, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// `sha256:<hex>` of [`canonical_json`] — the fingerprint used for operation
/// input digests and workflow definition digests.
pub fn content_digest(value: &Value) -> String {
    let digest = Sha256::digest(canonical_json(value).as_bytes());
    format!("sha256:{}", hex_lower(&digest))
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

// ---------------------------------------------------------------------------
// Workflow graph (schemaVersion 1)
// ---------------------------------------------------------------------------

/// A versioned, serializable workflow definition — the `WorkflowGraph` of
/// `Graph-Workflows.md`.
///
/// JSON is the canonical stored and wire form; a builder program is an
/// authoring source, not a second authority. Layout coordinates are NOT part
/// of a definition (they live in [`WorkflowLayout`] beside it), so moving a
/// node in an editor never changes [`WorkflowDefinition::digest`] and never
/// changes execution identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowDefinition {
    pub id: String,
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    pub body: WorkflowNode,
    /// What the workflow returns, evaluated after `body` completes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Expression>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<AssetRef>,
    #[serde(default)]
    pub policies: WorkflowPolicies,
}

impl WorkflowDefinition {
    /// The execution identity of this definition: [`content_digest`] of its
    /// canonical JSON. Layout is not an input.
    pub fn digest(&self) -> Result<String, serde_json::Error> {
        Ok(content_digest(&serde_json::to_value(self)?))
    }
}

/// Completion and resource policies of a definition.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowPolicies {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion: Option<CompletionPolicy>,
    #[serde(default)]
    pub resources: ResourceLimits,
}

/// What completing the workflow means.
///
/// General automations complete on their declared validated output predicate;
/// they do not inherit a software-review gate merely by using the scheduler.
/// A command that has its own gate (milestone integrity, review convergence)
/// names it, and that gate keeps applying.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum CompletionPolicy {
    OutputPredicate { predicate: Expression },
    CommandGate { gate: String },
}

/// Admission/execution limits. Exhaustion pauses or blocks unfinished
/// obligations and records why; it never counts as convergence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
    /// A ceiling WITHIN the task's own spend ceiling; it can only narrow it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_tokens: Option<u64>,
}

/// A packaged asset a definition depends on, pinned by digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetRef {
    /// Path relative to the definition's asset root.
    pub path: String,
    /// `sha256:<hex>` of the asset's bytes.
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
}

/// A pinned reference to a registry revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowRef {
    pub name: String,
    pub revision: String,
}

/// How a parallel node's branches are joined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "camelCase", deny_unknown_fields)]
pub enum JoinPolicy {
    All {
        #[serde(default, rename = "onFailed")]
        on_failed: FailedBranchPolicy,
    },
    Any,
    Quorum {
        count: u32,
        #[serde(default, rename = "onFailed")]
        on_failed: FailedBranchPolicy,
    },
}

/// What a failed or skipped branch means for a join.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum FailedBranchPolicy {
    /// The join fails. The default: a failed input is never read as success.
    #[default]
    Fail,
    /// The branch counts as neither success nor failure toward the join.
    Exclude,
}

/// What a wait node suspends on — durably, without holding an agent process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "on", rename_all = "camelCase", deny_unknown_fields)]
pub enum WaitCondition {
    Deadline {
        at: Expression,
    },
    Event {
        event: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        correlation: Option<Expression>,
    },
    Operation {
        node: String,
    },
    HumanResponse {
        question: String,
    },
}

/// Loop-carried state of a repeat node, checkpointed each iteration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CarriedValue {
    pub name: String,
    pub initial: Expression,
    pub next: Expression,
}

/// Typed input bindings of an operation node: parameter name → expression.
pub type InputBindings = BTreeMap<String, Expression>;

/// One node of a workflow body, discriminated on `kind`.
///
/// Every node has a stable `id`. Operation nodes (`session`, `script`,
/// `workflow`, `action`, `observe`) carry typed input bindings and an output
/// schema; control nodes carry named bodies. `extension` preserves a node kind
/// this schema version does not define, so an editor round-trips it untouched;
/// executing one requires an implementation the server advertises.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum WorkflowNode {
    Session {
        id: String,
        role: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        input: InputBindings,
        #[serde(
            rename = "outputSchema",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        output_schema: Option<Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[schemars(with = "Vec<Value>")]
        requires: Vec<RequiredFeature>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<String>,
    },
    Script {
        id: String,
        /// Path of an entry in the definition's `assets`.
        asset: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        input: InputBindings,
        #[serde(
            rename = "outputSchema",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        output_schema: Option<Value>,
    },
    Workflow {
        id: String,
        workflow: WorkflowRef,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        input: InputBindings,
        #[serde(
            rename = "outputSchema",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        output_schema: Option<Value>,
    },
    Action {
        id: String,
        /// A registered integration operation, e.g. `http.post`.
        action: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        input: InputBindings,
        #[serde(
            rename = "outputSchema",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        output_schema: Option<Value>,
    },
    Observe {
        id: String,
        /// A registered observation, e.g. `repository.branch-divergence`.
        observation: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        input: InputBindings,
        #[serde(
            rename = "outputSchema",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        output_schema: Option<Value>,
    },
    Sequence {
        id: String,
        steps: Vec<WorkflowNode>,
    },
    Condition {
        id: String,
        /// A pure expression, or a reference to an `observe` node's result.
        /// It must evaluate to `true`, `false` or unknown; unknown waits/blocks
        /// and never selects `whenFalse`.
        test: Expression,
        #[serde(rename = "whenTrue", default, skip_serializing_if = "Option::is_none")]
        when_true: Option<Box<WorkflowNode>>,
        #[serde(rename = "whenFalse", default, skip_serializing_if = "Option::is_none")]
        when_false: Option<Box<WorkflowNode>>,
    },
    Parallel {
        id: String,
        branches: Vec<WorkflowNode>,
        join: JoinPolicy,
    },
    ForEach {
        id: String,
        items: Expression,
        /// Loop variable name the body references.
        #[serde(rename = "as")]
        binding: String,
        /// Path inside each item giving its stable key.
        #[serde(rename = "itemKey")]
        item_key: String,
        body: Box<WorkflowNode>,
        #[serde(
            rename = "maxConcurrency",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        max_concurrency: Option<u32>,
    },
    Wait {
        id: String,
        until: WaitCondition,
        #[serde(
            rename = "timeoutSeconds",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        timeout_seconds: Option<u64>,
    },
    RepeatUntil {
        id: String,
        body: Box<WorkflowNode>,
        until: Expression,
        #[serde(rename = "maxIterations")]
        max_iterations: u32,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        carried: Vec<CarriedValue>,
    },
    Extension {
        id: String,
        extension: String,
        version: String,
        #[serde(default)]
        payload: Value,
    },
}

impl WorkflowNode {
    /// Every node kind schema version 1 defines, as spelled on the wire.
    pub const KINDS: [&'static str; 12] = [
        "session",
        "script",
        "workflow",
        "action",
        "observe",
        "sequence",
        "condition",
        "parallel",
        "forEach",
        "wait",
        "repeatUntil",
        "extension",
    ];

    pub fn id(&self) -> &str {
        match self {
            Self::Session { id, .. }
            | Self::Script { id, .. }
            | Self::Workflow { id, .. }
            | Self::Action { id, .. }
            | Self::Observe { id, .. }
            | Self::Sequence { id, .. }
            | Self::Condition { id, .. }
            | Self::Parallel { id, .. }
            | Self::ForEach { id, .. }
            | Self::Wait { id, .. }
            | Self::RepeatUntil { id, .. }
            | Self::Extension { id, .. } => id,
        }
    }
}

/// A pure expression in the versioned operator vocabulary of schema
/// version 1. Arbitrary closures are not expressions and cannot be serialized
/// into a graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Expression {
    /// `input.<path>`, `state.<path>`, `<nodeId>.<path>` or a loop variable.
    Ref {
        path: String,
    },
    Literal {
        value: Value,
    },
    Eq {
        left: Box<Expression>,
        right: Box<Expression>,
    },
    Ne {
        left: Box<Expression>,
        right: Box<Expression>,
    },
    Lt {
        left: Box<Expression>,
        right: Box<Expression>,
    },
    Le {
        left: Box<Expression>,
        right: Box<Expression>,
    },
    Gt {
        left: Box<Expression>,
        right: Box<Expression>,
    },
    Ge {
        left: Box<Expression>,
        right: Box<Expression>,
    },
    And {
        args: Vec<Expression>,
    },
    Or {
        args: Vec<Expression>,
    },
    Not {
        arg: Box<Expression>,
    },
    Exists {
        path: String,
    },
    Length {
        arg: Box<Expression>,
    },
}

impl Expression {
    /// Every operator schema version 1 defines, as spelled on the wire.
    pub const OPERATORS: [&'static str; 13] = [
        "ref", "literal", "eq", "ne", "lt", "le", "gt", "ge", "and", "or", "not", "exists",
        "length",
    ];
}

/// Editor layout, kept beside a definition and never inside it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowLayout {
    #[serde(default)]
    pub nodes: BTreeMap<String, LayoutPosition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collapsed: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LayoutPosition {
    pub x: f64,
    pub y: f64,
}

// ---------------------------------------------------------------------------
// Registry revisions
// ---------------------------------------------------------------------------

/// Where a revision came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevisionProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authoring_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub campaign_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

/// One immutable revision of a registered workflow.
///
/// Publishing creates a revision; it never edits one. A running execution
/// keeps the revision it pinned, and an invocation pins `{name, revision}`
/// ([`WorkflowRef`]) before dispatch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowRevision {
    pub contract_version: u32,
    pub name: String,
    pub revision: String,
    /// [`WorkflowDefinition::digest`] of `definition`.
    pub definition_digest: String,
    pub definition: WorkflowDefinition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<WorkflowLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_revision: Option<String>,
    pub published_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_by: Option<String>,
    #[serde(default)]
    pub provenance: RevisionProvenance,
}

impl WorkflowRevision {
    /// Refuse a revision whose recorded digest does not match its definition,
    /// or whose contract/schema version this build cannot read.
    pub fn verify(&self) -> Result<(), ContractError> {
        if !SUPPORTED_WORKFLOW_REGISTRY_CONTRACT_VERSIONS.contains(&self.contract_version) {
            return Err(ContractError::new(
                ContractErrorCode::UnsupportedContractVersion,
                format!(
                    "registry revision contract version {} is not supported; this server reads \
                     {:?}",
                    self.contract_version, SUPPORTED_WORKFLOW_REGISTRY_CONTRACT_VERSIONS
                ),
            )
            .with_field("contractVersion")
            .with_supported(
                SUPPORTED_WORKFLOW_REGISTRY_CONTRACT_VERSIONS
                    .iter()
                    .map(u32::to_string)
                    .collect(),
            ));
        }
        check_workflow_graph_schema_version(&self.definition)?;
        let actual = self.definition.digest().map_err(|err| {
            ContractError::new(
                ContractErrorCode::InvalidOperation,
                format!("definition cannot be serialized: {err}"),
            )
        })?;
        if actual != self.definition_digest {
            return Err(ContractError::new(
                ContractErrorCode::AssetUnavailable,
                format!(
                    "revision '{}' of '{}' records definition digest {} but its definition hashes \
                     to {actual}",
                    self.revision, self.name, self.definition_digest
                ),
            )
            .with_field("definitionDigest"));
        }
        Ok(())
    }
}

/// The contracts this build speaks, for `GET /api/v1/sdk`.
///
/// `executable_kinds` is supplied by the server because it is a property of
/// the deployment, not of the contract.
pub fn sdk_contracts(executable_kinds: &[OperationKind]) -> SdkContracts {
    SdkContracts {
        operations: OperationsContract {
            versions: SUPPORTED_OPERATIONS_CONTRACT_VERSIONS.to_vec(),
            kinds: executable_kinds.to_vec(),
            lifecycle: vec!["cancel".to_string(), "resume".to_string()],
        },
        workflow_graph: WorkflowGraphContract {
            schema_versions: SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS.to_vec(),
            node_kinds: WorkflowNode::KINDS.iter().map(|kind| kind.to_string()).collect(),
            expression_operators: Expression::OPERATORS.iter().map(|op| op.to_string()).collect(),
        },
        workflow_registry: WorkflowRegistryContract {
            versions: SUPPORTED_WORKFLOW_REGISTRY_CONTRACT_VERSIONS.to_vec(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_json_ignores_key_order_and_whitespace() {
        let left: Value =
            serde_json::from_str(r#"{"b": 1, "a": {"y": [1, 2], "x": "s"}}"#).unwrap();
        let right: Value = serde_json::from_str(r#"{"a":{"x":"s","y":[1,2]},"b":1}"#).unwrap();
        assert_eq!(canonical_json(&left), canonical_json(&right));
        assert_eq!(canonical_json(&left), r#"{"a":{"x":"s","y":[1,2]},"b":1}"#);
        assert_eq!(content_digest(&left), content_digest(&right));
        assert!(content_digest(&left).starts_with("sha256:"));
        assert_ne!(content_digest(&left), content_digest(&json!({"b": 2})));
    }

    #[test]
    fn canonical_json_escapes_keys_and_strings() {
        let value = json!({"q\"uote": "line\nbreak"});
        assert_eq!(canonical_json(&value), r#"{"q\"uote":"line\nbreak"}"#);
    }

    #[test]
    fn operation_ids_are_stable_scoped_and_unambiguous() {
        let scope = OperationScope::default();
        let id = operation_id("task-1", &scope, "verify/round-2");
        assert!(is_operation_id(&id), "{id}");
        assert_eq!(id, operation_id("task-1", &scope, "verify/round-2"));
        assert_ne!(id, operation_id("task-2", &scope, "verify/round-2"));
        assert_ne!(id, operation_id("task-1", &scope, "verify/round-3"));
        let run = OperationScope {
            run_id: Some("run-1".into()),
            definition_revision: None,
        };
        assert_ne!(id, operation_id("task-1", &run, "verify/round-2"));
        let revision = OperationScope {
            run_id: None,
            definition_revision: Some("run-1".into()),
        };
        // The same text as a run id and as a revision names different scopes.
        assert_ne!(
            operation_id("task-1", &run, "k"),
            operation_id("task-1", &revision, "k")
        );
        // Length prefixes keep a split boundary from colliding.
        let ab = OperationScope {
            run_id: Some("ab".into()),
            definition_revision: None,
        };
        let a = OperationScope {
            run_id: Some("a".into()),
            definition_revision: None,
        };
        assert_ne!(operation_id("t", &ab, "c"), operation_id("t", &a, "bc"));
    }

    #[test]
    fn operation_id_shape_rejects_paths() {
        assert!(!is_operation_id("op_../../etc/passwd"));
        assert!(!is_operation_id("op_ABCDEF00000000000000000000000000"));
        assert!(!is_operation_id("op_0123"));
        assert!(!is_operation_id("0123456789abcdef0123456789abcdef"));
        assert!(is_operation_id("op_0123456789abcdef0123456789abcdef"));
    }

    #[test]
    fn identifiers_are_narrow() {
        assert!(validate_identifier("key", "verify/round-2").is_ok());
        assert!(validate_identifier("key", "a@b:c.d_e").is_ok());
        for bad in ["", "/abs", "-x", "a b", "a/../b", "ü", &"x".repeat(201)] {
            let err = validate_identifier("key", bad).unwrap_err();
            assert_eq!(err.error, ContractErrorCode::InvalidOperation, "{bad}");
            assert_eq!(err.context.field.as_deref(), Some("key"));
        }
    }

    #[test]
    fn header_negotiation_refuses_unknown_versions_and_kinds_with_typed_errors() {
        let ok = peek_operation_header(&json!({"contractVersion": 1, "kind": "session"})).unwrap();
        assert_eq!(ok.kind, OperationKind::Session);
        assert_eq!(ok.contract_version, 1);

        let err =
            peek_operation_header(&json!({"contractVersion": 2, "kind": "session"})).unwrap_err();
        assert_eq!(err.error, ContractErrorCode::UnsupportedContractVersion);
        assert_eq!(err.context.supported, vec!["1".to_string()]);

        // A version this server cannot read is refused before its kind is
        // judged: a newer contract may spell kinds this one does not know.
        let err =
            peek_operation_header(&json!({"contractVersion": 9, "kind": "teleport"})).unwrap_err();
        assert_eq!(err.error, ContractErrorCode::UnsupportedContractVersion);

        let err = peek_operation_header(&json!({"kind": "session"})).unwrap_err();
        assert_eq!(err.error, ContractErrorCode::InvalidOperation);
        assert_eq!(err.context.field.as_deref(), Some("contractVersion"));

        let err =
            peek_operation_header(&json!({"contractVersion": 1, "kind": "teleport"})).unwrap_err();
        assert_eq!(err.error, ContractErrorCode::UnsupportedOperationKind);
        assert!(err.context.supported.contains(&"script".to_string()));

        let err = peek_operation_header(&json!([1])).unwrap_err();
        assert_eq!(err.error, ContractErrorCode::InvalidOperation);
    }

    #[test]
    fn session_request_round_trips_and_refuses_unknown_fields() {
        let raw = json!({
            "kind": "session",
            "contractVersion": 1,
            "key": "impl/M2",
            "role": "implementation",
            "prompt": "Do it",
            "requires": [{"feature": "os.windows"}],
            "outputSchema": {"type": "object"}
        });
        let parsed: CreateOperationRequest = serde_json::from_value(raw).unwrap();
        assert_eq!(parsed.kind(), OperationKind::Session);
        assert_eq!(parsed.key(), "impl/M2");
        let CreateOperationRequest::Session(session) = &parsed;
        assert_eq!(session.requires.len(), 1);
        let back = serde_json::to_value(&parsed).unwrap();
        assert_eq!(back["kind"], "session");
        let reparsed: CreateOperationRequest = serde_json::from_value(back).unwrap();
        assert_eq!(reparsed, parsed);

        let unknown = json!({
            "kind": "session", "contractVersion": 1, "key": "k",
            "role": "reviewer", "prompt": "p", "agent": "codex"
        });
        let err = serde_json::from_value::<CreateOperationRequest>(unknown).unwrap_err();
        assert!(err.to_string().contains("agent"), "{err}");
    }

    #[test]
    fn statuses_partition_into_terminal_and_settled() {
        use OperationStatus::*;
        for status in [Succeeded, Failed, Cancelled] {
            assert!(status.is_terminal() && status.is_settled());
        }
        for status in [Blocked, Deferred] {
            assert!(!status.is_terminal() && status.is_settled());
        }
        for status in [Pending, Running] {
            assert!(!status.is_settled());
        }
    }

    #[test]
    fn contract_errors_serialize_flat() {
        let mut error = ContractError::new(ContractErrorCode::OperationKeyConflict, "taken")
            .with_field("key")
            .with_operation("op_0123456789abcdef0123456789abcdef");
        error.context.existing_input_digest = Some("sha256:a".into());
        let value = serde_json::to_value(&error).unwrap();
        assert_eq!(
            value,
            json!({
                "error": "operation_key_conflict",
                "detail": "taken",
                "field": "key",
                "operationId": "op_0123456789abcdef0123456789abcdef",
                "existingInputDigest": "sha256:a"
            })
        );
        let back: ContractError = serde_json::from_value(value).unwrap();
        assert_eq!(back, error);
        assert!(std::mem::size_of::<ContractError>() <= 64);
    }

    #[test]
    fn error_codes_serialize_as_their_wire_spelling() {
        let codes = [
            ContractErrorCode::UnsupportedContractVersion,
            ContractErrorCode::UnsupportedOperationKind,
            ContractErrorCode::InvalidOperation,
            ContractErrorCode::SchemaInvalid,
            ContractErrorCode::InputSchemaViolation,
            ContractErrorCode::OutputSchemaViolation,
            ContractErrorCode::OutputMissing,
            ContractErrorCode::AssetUnavailable,
            ContractErrorCode::PolicyViolation,
            ContractErrorCode::RoleForbidden,
            ContractErrorCode::OperationKeyConflict,
            ContractErrorCode::OperationNotFound,
            ContractErrorCode::PreconditionFailed,
            ContractErrorCode::InvalidLifecycleTransition,
            ContractErrorCode::SessionNotAdoptable,
            ContractErrorCode::PlacementUnsatisfied,
            ContractErrorCode::BudgetExhausted,
            ContractErrorCode::DispatchFailed,
            ContractErrorCode::ExecutionFailed,
            ContractErrorCode::Cancelled,
            ContractErrorCode::OperationLimitExceeded,
        ];
        for code in codes {
            assert_eq!(serde_json::to_value(code).unwrap(), json!(code.as_str()));
            assert!((400..600).contains(&code.http_status()));
        }
    }

    fn example_definition() -> WorkflowDefinition {
        serde_json::from_value(json!({
            "id": "agents-promotion",
            "schemaVersion": 1,
            "inputSchema": {"type": "object"},
            "body": {
                "kind": "repeatUntil",
                "id": "promote",
                "maxIterations": 5,
                "body": {
                    "kind": "sequence",
                    "id": "round",
                    "steps": [
                        {
                            "kind": "workflow",
                            "id": "campaign",
                            "workflow": {"name": "agents-to-dev", "revision": "rev-1"},
                            "input": {"repository": {"op": "ref", "path": "input.repository"}}
                        },
                        {"kind": "observe", "id": "divergence", "observation": "repository.branch-divergence"}
                    ]
                },
                "until": {
                    "op": "eq",
                    "left": {"op": "ref", "path": "divergence.commitsAhead"},
                    "right": {"op": "literal", "value": 0}
                }
            },
            "assets": [{"path": "scripts/verify.mjs", "digest": "sha256:00"}]
        }))
        .unwrap()
    }

    #[test]
    fn workflow_definitions_round_trip_and_digest_ignores_layout() {
        let definition = example_definition();
        assert!(check_workflow_graph_schema_version(&definition).is_ok());
        assert_eq!(definition.body.id(), "promote");
        let value = serde_json::to_value(&definition).unwrap();
        let back: WorkflowDefinition = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(back, definition);
        let digest = definition.digest().unwrap();

        let mut revision = WorkflowRevision {
            contract_version: WORKFLOW_REGISTRY_CONTRACT_VERSION,
            name: "agents-promotion".into(),
            revision: "rev-1".into(),
            definition_digest: digest.clone(),
            definition: definition.clone(),
            layout: None,
            parent_revision: None,
            published_at: "2026-10-09T00:00:00Z".into(),
            published_by: None,
            provenance: RevisionProvenance::default(),
        };
        revision.verify().unwrap();
        // Moving a node is a layout change, not an execution-identity change.
        revision.layout = Some(WorkflowLayout {
            nodes: BTreeMap::from([("promote".to_string(), LayoutPosition { x: 10.0, y: 20.0 })]),
            collapsed: vec!["round".into()],
        });
        revision.verify().unwrap();
        assert_eq!(revision.definition.digest().unwrap(), digest);

        // A semantic change does change it, and a stale recorded digest is refused.
        revision.definition.policies.resources.max_iterations = Some(3);
        let err = revision.verify().unwrap_err();
        assert_eq!(err.context.field.as_deref(), Some("definitionDigest"));
    }

    #[test]
    fn unsupported_graph_schema_versions_are_typed_refusals() {
        let mut definition = example_definition();
        definition.schema_version = 7;
        let err = check_workflow_graph_schema_version(&definition).unwrap_err();
        assert_eq!(err.error, ContractErrorCode::UnsupportedContractVersion);
        assert_eq!(err.context.field.as_deref(), Some("schemaVersion"));
        assert_eq!(err.context.supported, vec!["1".to_string()]);
    }

    #[test]
    fn unknown_node_kinds_and_closure_shaped_expressions_do_not_parse() {
        let err = serde_json::from_value::<WorkflowNode>(json!({"kind": "lambda", "id": "x"}));
        assert!(err.is_err());
        let err = serde_json::from_value::<Expression>(json!({"op": "call", "fn": "() => true"}));
        assert!(err.is_err());
        let extension: WorkflowNode = serde_json::from_value(json!({
            "kind": "extension", "id": "x", "extension": "acme.notify", "version": "2",
            "payload": {"anything": [1]}
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&extension).unwrap()["payload"]["anything"],
            json!([1])
        );
    }

    #[test]
    fn advertised_contracts_name_every_node_kind_and_operator() {
        let contracts = sdk_contracts(&[OperationKind::Session]);
        assert_eq!(contracts.operations.versions, vec![1]);
        assert_eq!(contracts.operations.kinds, vec![OperationKind::Session]);
        assert_eq!(contracts.workflow_graph.node_kinds.len(), 12);
        assert!(contracts.workflow_graph.node_kinds.contains(&"repeatUntil".to_string()));
        assert_eq!(contracts.workflow_graph.expression_operators.len(), 13);
        let value = serde_json::to_value(&contracts).unwrap();
        assert_eq!(value["operations"]["kinds"], json!(["session"]));
        assert_eq!(value["workflowGraph"]["schemaVersions"], json!([1]));
    }

    #[test]
    fn contract_types_publish_json_schemas() {
        for schema in [
            serde_json::to_value(schemars::schema_for!(CreateOperationRequest)).unwrap(),
            serde_json::to_value(schemars::schema_for!(OperationRecord)).unwrap(),
            serde_json::to_value(schemars::schema_for!(WorkflowDefinition)).unwrap(),
            serde_json::to_value(schemars::schema_for!(WorkflowRevision)).unwrap(),
            serde_json::to_value(schemars::schema_for!(ContractError)).unwrap(),
        ] {
            assert!(schema.get("$schema").is_some(), "{schema}");
        }
        // The published schema spells struct-variant fields the way serde
        // does on the wire; a schema saying `max_iterations` would describe a
        // document the parser refuses.
        let node = serde_json::to_string(&schemars::schema_for!(WorkflowNode)).unwrap();
        for spelled in [
            "maxIterations",
            "outputSchema",
            "itemKey",
            "whenTrue",
            "onFailed",
        ] {
            assert!(node.contains(spelled), "{spelled}: {node}");
        }
        for snake in [
            "max_iterations",
            "output_schema",
            "item_key",
            "when_true",
            "on_failed",
        ] {
            assert!(!node.contains(snake), "{snake}: {node}");
        }
    }
}
