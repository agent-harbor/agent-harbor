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

/// The longest human-response question a wait (operation or graph node) may
/// ask, in characters.
pub const MAX_QUESTION_CHARS: usize = 4000;
/// The longest timeout a wait (operation or graph node) may ask for: a year,
/// leap day included.
pub const MAX_WAIT_TIMEOUT_SECONDS: u64 = 366 * 24 * 60 * 60;
/// The longest description of a script operation or script node, in
/// characters.
pub const MAX_DESCRIPTION_CHARS: usize = 2000;
/// The longest registered command, action or observation name.
pub const MAX_REGISTERED_NAME_LEN: usize = 100;

/// The roles an SDK caller may give a sub-session — by `spawnSession`, a
/// task-graph node, a `session` operation or a workflow-graph `session` node.
/// Execution roles (`script`, `workflow`) are deliberately absent: no SDK
/// route can mint them.
pub const SUB_SESSION_ROLES: [&str; 7] = [
    "implementation",
    "coordinator",
    "reviewer",
    "supervisor",
    "research",
    "planning",
    "synthesizer",
];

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
    /// Durable workflow-graph runs (GW4,
    /// [`crate::workflow_run`]).
    pub workflow_runs: crate::workflow_run::WorkflowRunsContract,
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
    Script(ScriptOperationRequest),
    Workflow(WorkflowOperationRequest),
    Integration(IntegrationOperationRequest),
    Wait(WaitOperationRequest),
}

impl CreateOperationRequest {
    pub fn kind(&self) -> OperationKind {
        match self {
            Self::Session(_) => OperationKind::Session,
            Self::Script(_) => OperationKind::Script,
            Self::Workflow(_) => OperationKind::Workflow,
            Self::Integration(_) => OperationKind::Integration,
            Self::Wait(_) => OperationKind::Wait,
        }
    }

    pub fn key(&self) -> &str {
        match self {
            Self::Session(request) => &request.key,
            Self::Script(request) => &request.key,
            Self::Workflow(request) => &request.key,
            Self::Integration(request) => &request.key,
            Self::Wait(request) => &request.key,
        }
    }

    pub fn scope(&self) -> &OperationScope {
        match self {
            Self::Session(request) => &request.scope,
            Self::Script(request) => &request.scope,
            Self::Workflow(request) => &request.scope,
            Self::Integration(request) => &request.scope,
            Self::Wait(request) => &request.scope,
        }
    }

    pub fn contract_version(&self) -> u32 {
        match self {
            Self::Session(request) => request.contract_version,
            Self::Script(request) => request.contract_version,
            Self::Workflow(request) => request.contract_version,
            Self::Integration(request) => request.contract_version,
            Self::Wait(request) => request.contract_version,
        }
    }

    /// The typed input the operation was started with, if its kind takes one.
    pub fn input(&self) -> Option<&Value> {
        match self {
            Self::Session(request) => request.input.as_ref(),
            Self::Script(request) => request.input.as_ref(),
            Self::Workflow(request) => request.input.as_ref(),
            Self::Integration(request) => request.input.as_ref(),
            Self::Wait(_) => None,
        }
    }

    /// The schema the operation's input must satisfy, if one is declared.
    pub fn input_schema(&self) -> Option<&Value> {
        match self {
            Self::Session(request) => request.input_schema.as_ref(),
            Self::Script(request) => request.input_schema.as_ref(),
            Self::Workflow(request) => request.input_schema.as_ref(),
            Self::Integration(request) => request.input_schema.as_ref(),
            Self::Wait(_) => None,
        }
    }

    /// The schema the operation's result must satisfy at the operation
    /// boundary, if one is declared.
    pub fn output_schema(&self) -> Option<&Value> {
        match self {
            Self::Session(request) => request.output_schema.as_ref(),
            Self::Script(request) => request.output_schema.as_ref(),
            Self::Workflow(request) => request.output_schema.as_ref(),
            Self::Integration(request) => request.output_schema.as_ref(),
            Self::Wait(request) => request.output_schema.as_ref(),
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
/// Note what is absent, as on a graph node: no model, executor or sandbox,
/// and no agent a caller can name. Placement is expressed as
/// `requires`/`tier`, matched inside the task's envelope. The one exception
/// is [`Self::agent`], which only a workflow run writes (see there).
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
    /// The agent (a bare agent name, as `spawnSession` takes it) the session
    /// launches, when its node names no `tier`.
    ///
    /// Written ONLY by a workflow run for its own `session` nodes, from the
    /// run's `agent` ([`crate::workflow_run::StartWorkflowRunRequest::agent`]):
    /// a definition is agent-agnostic, and a run started on a task that names
    /// no agent of its own (an `ah exec` workflow task) has nothing for its
    /// sessions to inherit. A request from the wire that names `agent` is
    /// refused before parsing, like every other infrastructure knob an
    /// operation may not reach for, so a caller still cannot pick an agent
    /// through an operation. It is admitted exactly as a `spawnSession`'s
    /// named agent is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// The largest script asset an operation may carry, in bytes of its UTF-8
/// text. A script is pinned by carrying its bytes in the request (and so in
/// the operation's identity), so it must fit comfortably inside the request
/// limit the server enforces on the whole normalized request.
pub const MAX_SCRIPT_ASSET_BYTES: usize = 128 * 1024;

/// The longest asset path, command name or action name accepted.
pub const MAX_ASSET_PATH_LEN: usize = 512;

/// The interpreter a script asset is run with.
///
/// The vocabulary is closed on purpose: an operation names WHAT runs its
/// script, never a program path, so a request cannot point the executor at an
/// arbitrary binary. The executor resolves each name to the interpreter it
/// knows ([`ScriptInterpreter::program`]).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum ScriptInterpreter {
    /// Node.js (`.mjs`, `.js`, `.cjs`).
    Node,
    /// Python 3 (`.py`).
    Python,
    /// GNU Bash (`.sh`, `.bash`).
    Bash,
    /// A POSIX shell.
    Sh,
}

impl ScriptInterpreter {
    pub const ALL: [ScriptInterpreter; 4] = [Self::Node, Self::Python, Self::Bash, Self::Sh];

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Python => "python",
            Self::Bash => "bash",
            Self::Sh => "sh",
        }
    }

    /// The program the executor runs the script with, looked up on `PATH`.
    pub fn program(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Python => "python3",
            Self::Bash => "bash",
            Self::Sh => "sh",
        }
    }

    /// The interpreter an asset path's extension implies, if any. SDKs use it
    /// to fill in `interpreter` when the caller names only a path.
    pub fn infer(path: &str) -> Option<Self> {
        let extension = path.rsplit_once('.').map(|(_, extension)| extension)?;
        match extension {
            "mjs" | "js" | "cjs" => Some(Self::Node),
            "py" => Some(Self::Python),
            "sh" | "bash" => Some(Self::Bash),
            _ => None,
        }
    }
}

impl std::fmt::Display for ScriptInterpreter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A script asset, PINNED: the request carries the exact bytes that will run
/// and their digest.
///
/// Carrying the bytes is what makes the pin real. The executor runs these
/// bytes — from the operation's durable record, never from the task
/// workspace, which the task's own agents can rewrite between the request and
/// the execution — and checks them against `digest` again before it does.
/// Because the content is part of the normalized request, it is part of the
/// operation's identity: the same key with different script bytes is a key
/// conflict, and a retry or a recovery runs exactly what was first recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptAsset {
    /// The asset's path relative to the definition's (or program's) asset
    /// root. Descriptive identity only: nothing is read from it.
    pub path: String,
    /// `sha256:<hex>` of `content`'s UTF-8 bytes ([`bytes_digest`]).
    pub digest: String,
    pub interpreter: ScriptInterpreter,
    /// The script's text.
    pub content: String,
}

impl ScriptAsset {
    /// Refuse an asset whose path is not a plain relative path, whose size
    /// exceeds [`MAX_SCRIPT_ASSET_BYTES`], or whose digest does not match its
    /// content (`asset_unavailable`: the bytes that would run are not the ones
    /// the caller pinned).
    pub fn verify(&self) -> Result<(), ContractError> {
        validate_asset_path("asset.path", &self.path)?;
        if self.content.len() > MAX_SCRIPT_ASSET_BYTES {
            return Err(ContractError::new(
                ContractErrorCode::InvalidOperation,
                format!(
                    "script asset '{}' is {} bytes; the limit is {MAX_SCRIPT_ASSET_BYTES}",
                    self.path,
                    self.content.len()
                ),
            )
            .with_field("asset.content"));
        }
        let actual = bytes_digest(self.content.as_bytes());
        if actual != self.digest {
            return Err(ContractError::new(
                ContractErrorCode::AssetUnavailable,
                format!(
                    "script asset '{}' declares digest {} but its content hashes to {actual}",
                    self.path, self.digest
                ),
            )
            .with_field("asset.digest"));
        }
        Ok(())
    }
}

/// Check an asset path: relative, `/`-separated, no empty, `.` or `..`
/// segment, no backslash or control character, at most
/// [`MAX_ASSET_PATH_LEN`] bytes.
pub fn validate_asset_path(field: &str, path: &str) -> Result<(), ContractError> {
    let segments_ok = path
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
    let characters_ok = path.chars().all(|c| !c.is_control() && c != '\\');
    if path.is_empty() || path.len() > MAX_ASSET_PATH_LEN || !segments_ok || !characters_ok {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!(
                "{field} must be a relative '/'-separated path of at most {MAX_ASSET_PATH_LEN} \
                 bytes with no empty, '.' or '..' segment"
            ),
        )
        .with_field(field));
    }
    Ok(())
}

/// Whether `name` is in the registry's alphabet: 1..=[`MAX_REGISTERED_NAME_LEN`]
/// characters of `[A-Za-z0-9._-]`, starting with a letter or digit. Workflow
/// commands, integration actions and observations are all named this way.
pub fn is_registered_name(name: &str) -> bool {
    let valid_start = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    let valid_rest =
        name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    name.len() <= MAX_REGISTERED_NAME_LEN && valid_start && valid_rest
}

/// Check a registered command or action name ([`is_registered_name`]).
pub fn validate_registered_name(field: &str, name: &str) -> Result<(), ContractError> {
    if !is_registered_name(name) {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!(
                "{field} must be a registered name: 1..={MAX_REGISTERED_NAME_LEN} characters of \
                 [A-Za-z0-9._-]"
            ),
        )
        .with_field(field));
    }
    Ok(())
}

/// Whether `value` passes [`validate_identifier`].
pub fn is_identifier(value: &str) -> bool {
    let valid_start = value.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    let valid_rest = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '@' | '-'));
    value.len() <= MAX_IDENTIFIER_LEN && valid_start && valid_rest && !value.contains("..")
}

/// `sha256:<hex>` of raw bytes — the digest of a script asset or of a
/// registered command's program file.
pub fn bytes_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex_lower(&Sha256::digest(bytes)))
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A `script` operation: run a pinned script asset as an execution session of
/// the task, on an executor inside the task's envelope.
///
/// The script receives `input` as JSON (`AH_OPERATION_INPUT` names the file)
/// and returns its result by writing JSON to the file `AH_OPERATION_OUTPUT`
/// names. Its stdout and stderr are LOG DATA: nothing it prints is ever read
/// as an engine directive or as its result. Exiting 0 is not success on its
/// own: with an `outputSchema`, the script must also produce a result that
/// satisfies it.
///
/// As on a session operation, nothing here names an executor, sandbox, agent
/// or credential; the script runs with the task's authority and none beyond.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptOperationRequest {
    pub contract_version: u32,
    pub key: String,
    #[serde(default)]
    pub scope: OperationScope,
    pub asset: ScriptAsset,
    /// What the script does, for people reading the operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    /// Placement requirements, matched inside the task's envelope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub requires: Vec<RequiredFeature>,
    /// The longest the script may run before it is stopped and the operation
    /// fails (`execution_timed_out`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// The caller's declaration that running the script again is safe even if
    /// an earlier run performed some or all of its effects. Without it, a run
    /// interrupted by an executor crash is an AMBIGUOUS effect: the operation
    /// is `blocked` with `effect_ambiguous` until it is reconciled, never
    /// retried automatically.
    #[serde(default, skip_serializing_if = "is_false")]
    pub idempotent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parent_session_ids: Vec<String>,
}

/// A `workflow` operation: invoke a workflow command REGISTERED in the
/// server's configuration, by name, with typed input.
///
/// Registration is ordinary configuration authority — an operator lists the
/// command, its program and its contract in the server configuration — so a
/// request can only choose among what was registered, and a file in the task's
/// repository grants nothing. The server pins the registered program's digest
/// when the operation is created ([`OperationRecord::pinned`]); the executor
/// refuses to run a program whose bytes no longer match it. On a hosted
/// deployment the registry is the organization's own: its executors register
/// commands in their own configuration and advertise them with their digests,
/// and the operation pins the advertised one (`specs/Graph-Workflows.md`,
/// "Operation executions on an organization's executor").
///
/// The command runs exactly like a script operation: as an execution session
/// of the task, with `AH_OPERATION_INPUT`/`AH_OPERATION_OUTPUT`, its output
/// as log data, and the registration's `idempotent` declaration deciding what
/// an interrupted run means.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowOperationRequest {
    pub contract_version: u32,
    pub key: String,
    #[serde(default)]
    pub scope: OperationScope,
    /// The registered command's name.
    pub command: String,
    /// Arguments appended after the registration's own fixed arguments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub requires: Vec<RequiredFeature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parent_session_ids: Vec<String>,
}

/// An `integration` operation: perform a registered integration action — an
/// outward effect such as an HTTP call to an n8n or IFTTT webhook.
///
/// The action's target, method, credential and recovery declarations are all
/// fixed by its registration in the server configuration; the request
/// supplies only `input` (the payload). A payload can therefore never choose
/// where an effect goes or with which credential.
///
/// Outward actions are not retried automatically. An effect whose outcome is
/// unknown — the server stopped after sending, or the response never came —
/// is recovered only through what the registration declares: an idempotency
/// key the receiver honours (the effect is re-sent under the same key), or a
/// reconciliation lookup (the server asks whether the effect happened). With
/// neither, the operation is `blocked` with `effect_ambiguous` until it is
/// reconciled through the `reconcile` lifecycle action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IntegrationOperationRequest {
    pub contract_version: u32,
    pub key: String,
    #[serde(default)]
    pub scope: OperationScope,
    /// The registered action's name.
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// What a `wait` operation suspends on — durably, holding no agent process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "on", rename_all = "camelCase", deny_unknown_fields)]
pub enum WaitUntil {
    /// An instant (RFC 3339). The result is `{ "at", "reachedAt" }`.
    Deadline { at: String },
    /// A delivered wait event named `event`, optionally only one carrying
    /// `correlation`. Events delivered before the wait exists are buffered and
    /// consumed by it; each event is consumed by at most one wait. The result
    /// is the event's payload.
    Event {
        event: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        correlation: Option<String>,
    },
    /// Another operation of the same task settling. The result is that
    /// operation's result when it succeeded; when it fails or is cancelled the
    /// wait fails.
    Operation {
        #[serde(rename = "operationId")]
        operation_id: String,
    },
    /// A person's answer: the server raises a feedback request on the task's
    /// own channel and the result is the answer. With `options`, the answer is
    /// one of them.
    HumanResponse {
        question: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
    },
}

impl WaitUntil {
    /// The wire spelling of the condition (`on`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Deadline { .. } => "deadline",
            Self::Event { .. } => "event",
            Self::Operation { .. } => "operation",
            Self::HumanResponse { .. } => "humanResponse",
        }
    }
}

/// A `wait` operation. Registering the wait is creating the operation: the
/// intent is durable before any buffered event is examined, so an event
/// delivered at any moment is either buffered for the wait or consumed by it,
/// never lost between the two.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitOperationRequest {
    pub contract_version: u32,
    pub key: String,
    #[serde(default)]
    pub scope: OperationScope,
    pub until: WaitUntil,
    /// How long after the wait was registered it gives up (`wait_timed_out`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// The shape the wait's result must have (an event's payload, the awaited
    /// operation's result, a person's answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// `POST /api/v1/tasks/{taskId}/operations/{operationId}/reconcile` — the
/// lifecycle action that resolves an `effect_ambiguous` operation.
///
/// Whoever reconciles has established, outside Agent Harbor, whether the
/// effect happened: `performed` settles the operation `succeeded` with
/// `result` (validated against its `outputSchema`), `notPerformed` returns it
/// to `pending` so the effect is attempted once more. Either way the decision
/// is recorded as a receipt naming the role that made it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "camelCase", deny_unknown_fields)]
pub enum ReconcileOperationRequest {
    Performed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
    },
    NotPerformed,
}

/// The largest wait-event payload accepted, in bytes of canonical JSON.
pub const MAX_WAIT_EVENT_PAYLOAD_BYTES: usize = 64 * 1024;

/// `POST /api/v1/tasks/{taskId}/wait-events` — deliver an event that `wait`
/// operations correlate by name and correlation key.
///
/// `eventId` is the producer's stable identity for the event: delivering the
/// same id again is a duplicate (recognised, not buffered twice), which is
/// what makes a producer's redelivery safe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeliverWaitEventRequest {
    pub contract_version: u32,
    pub event: String,
    pub event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

/// One buffered (or consumed) wait event, as the server holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WaitEventRecord {
    pub event_id: String,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<String>,
    pub payload: Value,
    pub received_at: String,
    /// The wait operation that consumed the event, once one has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at: Option<String>,
}

/// The delivery response: whether this call buffered the event or it was a
/// duplicate of one already held, and the event as held.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeliverWaitEventResponse {
    pub disposition: OperationDisposition,
    pub event: WaitEventRecord,
}

/// `GET /api/v1/tasks/{taskId}/wait-events`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WaitEventList {
    pub events: Vec<WaitEventRecord>,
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
    /// An execution session (script or workflow command) reported how its
    /// run ended; the reference is the session id.
    ExecutionReported,
    /// An integration action's effect was performed and answered; the
    /// reference names the response (`HTTP 202`).
    EffectPerformed,
    /// An effect whose outcome was in doubt was resolved: by re-sending under
    /// its idempotency key, by the registered reconciliation lookup, or by a
    /// person through the `reconcile` lifecycle action. The reference says
    /// which (`idempotency-key`, `lookup`, `manual:<role>`).
    EffectReconciled,
    /// A wait consumed a delivered event; the reference is the event id.
    EventConsumed,
    /// A human-response wait raised its feedback request; the reference is
    /// the feedback request id.
    FeedbackRequested,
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
    /// What this operation runs, pinned when it was created: the script
    /// asset's or registered program's digest, or the registered integration
    /// action's configuration digest. Recovery and retries run exactly this;
    /// an execution whose bytes no longer match is refused
    /// (`asset_unavailable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<PinnedExecution>,
    pub created_by: OperationCaller,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
}

/// The pinned identity of what an operation executes
/// ([`OperationRecord::pinned`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PinnedExecution {
    /// The script asset's path, the registered command's name, or the
    /// registered action's name.
    pub name: String,
    /// `sha256:<hex>` of the script bytes, of the registered program file, or
    /// of the registered action's canonical configuration.
    pub digest: String,
    /// The interpreter the script or command runs with, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<String>,
    /// Whether repeating the execution is declared safe (by the caller for a
    /// script, by the registration for a command or action).
    #[serde(default)]
    pub idempotent: bool,
    /// The registration's own result contract, pinned with it: the result
    /// is checked against it when the request declares no `outputSchema`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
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
    /// An execution session reported how its run ended.
    ExecutionReported,
    /// An execution's executor stopped renewing its lease before the run
    /// reported an outcome (the executor crashed or was cut off).
    ExecutionInterrupted,
    /// An execution or effect is attempted again because repeating it is
    /// known to be safe (nothing ran, or it is declared idempotent).
    RetryScheduled,
    /// An integration action's effect was performed and answered.
    EffectPerformed,
    /// An effect's outcome is unknown and nothing declared lets the server
    /// resolve it; the operation is blocked pending reconciliation.
    EffectAmbiguous,
    /// An effect whose outcome was in doubt was resolved.
    EffectReconciled,
    /// The wait is registered and examining its condition.
    WaitRegistered,
    /// A wait consumed a delivered event.
    EventConsumed,
    /// A human-response wait raised its feedback request.
    FeedbackRequested,
    /// A human-response wait withdrew the feedback request it raised, because
    /// the wait timed out unanswered: the question is taken off its channel
    /// and an answer to it is refused from then on.
    FeedbackWithdrawn,
    /// A wait gave up at its timeout.
    WaitTimedOut,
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
    /// The key already names an operation created from different input (or a
    /// wait event's id already names an event delivered with different
    /// content; `field` says which).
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
    /// An outward effect's outcome is unknown and nothing the operation
    /// declares can resolve it; the operation is blocked until it is
    /// reconciled.
    EffectAmbiguous,
    /// A wait reached its timeout before its condition was met.
    WaitTimedOut,
    /// The task's wait-event buffer is full. Retryable: nothing was accepted,
    /// and a later delivery succeeds once waits consume buffered events.
    EventBufferFull,
    /// The workflow command or integration action is not registered in this
    /// server's configuration; `field` names which.
    NotRegistered,
    /// The task has no workflow run with this id.
    RunNotFound,
    /// A condition, repeat predicate, for-each collection or completion
    /// predicate evaluated to UNKNOWN (a missing value, an unknown
    /// observation, an incomparable pair). An unknown never selects the false
    /// branch: the run waits or blocks.
    ConditionUnknown,
    /// The run's body completed but its completion gate refused it (the
    /// review gate counted too few clean reviewers, or reviewers reported
    /// findings; a command gate answered `passed: false`; the output
    /// predicate is false).
    CompletionGateUnmet,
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
            Self::EffectAmbiguous => "effect_ambiguous",
            Self::WaitTimedOut => "wait_timed_out",
            Self::EventBufferFull => "event_buffer_full",
            Self::NotRegistered => "not_registered",
            Self::RunNotFound => "run_not_found",
            Self::ConditionUnknown => "condition_unknown",
            Self::CompletionGateUnmet => "completion_gate_unmet",
        }
    }

    /// Every code, in declaration order.
    pub const ALL: [ContractErrorCode; 28] = [
        Self::UnsupportedContractVersion,
        Self::UnsupportedOperationKind,
        Self::InvalidOperation,
        Self::SchemaInvalid,
        Self::InputSchemaViolation,
        Self::OutputSchemaViolation,
        Self::OutputMissing,
        Self::AssetUnavailable,
        Self::PolicyViolation,
        Self::RoleForbidden,
        Self::OperationKeyConflict,
        Self::OperationNotFound,
        Self::PreconditionFailed,
        Self::InvalidLifecycleTransition,
        Self::SessionNotAdoptable,
        Self::PlacementUnsatisfied,
        Self::BudgetExhausted,
        Self::DispatchFailed,
        Self::ExecutionFailed,
        Self::Cancelled,
        Self::OperationLimitExceeded,
        Self::EffectAmbiguous,
        Self::WaitTimedOut,
        Self::EventBufferFull,
        Self::NotRegistered,
        Self::RunNotFound,
        Self::ConditionUnknown,
        Self::CompletionGateUnmet,
    ];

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
            | Self::PolicyViolation
            | Self::NotRegistered => 400,
            Self::RoleForbidden => 403,
            Self::OperationNotFound | Self::RunNotFound => 404,
            Self::WaitTimedOut => 408,
            Self::OperationKeyConflict
            | Self::InvalidLifecycleTransition
            | Self::SessionNotAdoptable
            | Self::PlacementUnsatisfied
            | Self::OperationLimitExceeded
            | Self::EffectAmbiguous
            | Self::Cancelled
            | Self::ConditionUnknown
            | Self::CompletionGateUnmet => 409,
            Self::PreconditionFailed => 412,
            Self::InputSchemaViolation | Self::OutputSchemaViolation | Self::OutputMissing => 422,
            Self::AssetUnavailable => 424,
            Self::BudgetExhausted | Self::EventBufferFull => 429,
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
    if !is_identifier(value) {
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
    write_canonical(value, &mut out, NumberForm::Serde);
    out
}

/// Serialize a workflow-graph document (a [`WorkflowDefinition`] or a
/// [`WorkflowLayout`]) canonically: [`canonical_json`]'s key order and string
/// escapes, with every number in the ECMAScript `Number::toString` form
/// ([`ecmascript_number`]) — the number serialization of RFC 8785 (JCS) §3.2.2.3,
/// <https://www.rfc-editor.org/rfc/rfc8785#section-3.2.2.3>.
///
/// A graph's canonical bytes are computed by three implementations (this
/// crate, and the TypeScript and Python SDKs) that read numbers differently:
/// serde_json keeps `12.0` a float and `12` an integer, JavaScript has one
/// number type. Writing every number as the IEEE-754 double it denotes, in
/// the one format every language can reproduce, makes the bytes depend only
/// on the values — and the validator refuses the numbers a double cannot hold
/// exactly (`workflow_graph`'s I-JSON rule), so no implementation rounds a
/// value the others keep.
pub fn canonical_graph_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out, NumberForm::EcmaScript);
    out
}

/// How [`write_canonical`] writes numbers.
#[derive(Clone, Copy)]
enum NumberForm {
    /// As `serde_json` writes them (operation digests; unchanged since GW1).
    Serde,
    /// As ECMAScript's `Number::toString` writes the double (graph documents).
    EcmaScript,
}

fn write_canonical(value: &Value, out: &mut String, numbers: NumberForm) {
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
                write_canonical(entry, out, numbers);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out, numbers);
            }
            out.push(']');
        }
        Value::Number(number) => match numbers {
            NumberForm::Serde => out.push_str(&number.to_string()),
            NumberForm::EcmaScript => match (number.as_u64(), number.as_i64()) {
                (Some(n), _) => out.push_str(&ecmascript_number(n as f64)),
                (None, Some(n)) => out.push_str(&ecmascript_number(n as f64)),
                // A serde_json number that is neither u64 nor i64 is a finite
                // f64 (serde_json has no NaN or infinite numbers).
                (None, None) => out.push_str(&ecmascript_number(number.as_f64().unwrap_or(0.0))),
            },
        },
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// A finite double as ECMAScript's `Number::toString(x)` writes it
/// (ECMA-262 §6.1.6.1.20, <https://tc39.es/ecma262/#sec-numeric-types-number-tostring>,
/// adopted by RFC 8785 §3.2.2.3): the shortest digits that round-trip, plain
/// for decimal exponents in `-7 < e < 21` (`12`, `0.5`, `0.000001`,
/// `100000000000000000000`), otherwise as `d[.ddd]e±x` (`1e-7`, `5e-324`,
/// `1e+21`); `-0` is `0`. A non-finite value (which JSON cannot carry) is
/// written as `null`, as `JSON.stringify` does.
pub fn ecmascript_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // Rust's `{:e}` writes the shortest round-trip digits — the same digit
    // string ECMAScript's algorithm selects — as `d[.ddd]e<exp>`.
    let (digits, n) = shortest_digits(value.abs());
    let k = digits.len() as i32;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        let (int, frac) = digits.split_at(n as usize);
        format!("{int}.{frac}")
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let exp_sign = if e < 0 { '-' } else { '+' };
        let (first, rest) = digits.split_at(1);
        let fraction = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        format!("{first}{fraction}e{exp_sign}{}", e.abs())
    };
    format!("{sign}{body}")
}

/// The digits and decimal-point position `n` of the shortest decimal that
/// rounds to the positive finite `value` (`value` ≈ 0.<digits> × 10^n), chosen
/// as ECMA-262 §6.1.6.1.20 step 5 chooses: among the shortest, the closest to
/// `value`, and of two equally close, the one whose last digit is even.
///
/// Rust's `{:e}` writes the shortest round-trip digits closest to the value,
/// but breaks an exact tie upward (`799540469811010.25` → `…010.3`, where
/// ECMAScript, like Python's `repr`, writes `…010.2`), so a tie is detected
/// from the value's exact decimal expansion and resolved to the even digit.
fn shortest_digits(value: f64) -> (String, i32) {
    let split = |scientific: &str| -> (String, i32) {
        let (mantissa, exponent) = scientific.split_once('e').unwrap_or((scientific, "0"));
        let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
        let digits = digits.trim_end_matches('0').to_string();
        let digits = if digits.is_empty() {
            "0".to_string()
        } else {
            digits
        };
        (digits, exponent.parse::<i32>().unwrap_or(0) + 1)
    };
    let (digits, n) = split(&format!("{value:e}"));
    let k = digits.len();
    let odd = digits.as_bytes().last().is_some_and(|d| (d - b'0') % 2 == 1);
    if !odd || k > 17 {
        return (digits, n);
    }
    // A tie exists only when the value is exactly halfway between two
    // k-digit decimals: its exact expansion has k + 1 digits ending in 5.
    // 800 significant digits hold the exact expansion of any double.
    let (exact, exact_n) = split(&format!("{value:.800e}"));
    if exact_n != n || exact.len() != k + 1 || !exact.ends_with('5') {
        return (digits, n);
    }
    let (Ok(floor), Ok(chosen)) = (exact[..k].parse::<u64>(), digits.parse::<u64>()) else {
        return (digits, n);
    };
    let other = if chosen == floor { floor + 1 } else { floor };
    // The other candidate is even; take it when it, too, rounds to `value`.
    let candidate = format!("{other}e{}", n - k as i32);
    if candidate.parse::<f64>().ok() != Some(value) {
        return (digits, n);
    }
    let text = other.to_string();
    let grown = text.len() as i32 - k as i32;
    let trimmed = text.trim_end_matches('0').to_string();
    (trimmed, n + grown)
}

/// `sha256:<hex>` of [`canonical_json`] — the fingerprint used for operation
/// input digests.
pub fn content_digest(value: &Value) -> String {
    let digest = Sha256::digest(canonical_json(value).as_bytes());
    format!("sha256:{}", hex_lower(&digest))
}

/// `sha256:<hex>` of [`canonical_graph_json`] — the fingerprint of a workflow
/// definition ([`WorkflowDefinition::digest`]).
pub fn graph_content_digest(value: &Value) -> String {
    let digest = Sha256::digest(canonical_graph_json(value).as_bytes());
    format!("sha256:{}", hex_lower(&digest))
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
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
    /// The execution identity of this definition: [`graph_content_digest`]
    /// of its canonical JSON. Layout is not an input.
    pub fn digest(&self) -> Result<String, serde_json::Error> {
        Ok(graph_content_digest(&serde_json::to_value(self)?))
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

/// What a `session` node prompts its agent with.
///
/// A fixed prompt is a string. A prompt that depends on what the run has
/// produced — a shipped loop's per-iteration report paths, a Manager's
/// steering carried into the next round — is an [`Expression`] of type
/// string, evaluated when the node is admitted, exactly as its `input`
/// bindings are: an unknown prompt blocks the node (`condition_unknown`) and
/// never launches a session with a guessed one, and a value that is not a
/// non-empty string fails it. Expressions build no strings, so a computed
/// prompt is read from a node's result (`ref`) — typically a script that
/// renders it — or from the input or carried state.
///
/// Serialized untagged: a string is a fixed prompt, an object an expression,
/// so every definition written before prompts could be computed reads and
/// digests exactly as it did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SessionPrompt {
    Text(String),
    Expression(Expression),
}

impl SessionPrompt {
    /// The fixed prompt, if this is one.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Expression(_) => None,
        }
    }
}

impl From<&str> for SessionPrompt {
    fn from(text: &str) -> Self {
        Self::Text(text.to_string())
    }
}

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
        prompt: SessionPrompt,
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

impl WorkflowLayout {
    /// The canonical serialization of a layout: [`canonical_graph_json`] of
    /// the typed layout, so coordinates are written as the doubles they are
    /// (`12`, `0.5`), byte for byte what the SDKs write beside a definition.
    /// It is never an input to [`WorkflowDefinition::digest`].
    pub fn canonical_json(&self) -> Result<String, serde_json::Error> {
        Ok(canonical_graph_json(&serde_json::to_value(self)?))
    }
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

/// The explicit lifecycle actions of the operations contract, as advertised
/// under `contracts.operations.lifecycle`.
pub const OPERATION_LIFECYCLE_ACTIONS: [&str; 3] = ["cancel", "resume", "reconcile"];

/// The contracts this build speaks, for `GET /api/v1/sdk`.
///
/// `executable_kinds` is supplied by the server because it is a property of
/// the deployment, not of the contract.
pub fn sdk_contracts(executable_kinds: &[OperationKind]) -> SdkContracts {
    SdkContracts {
        operations: OperationsContract {
            versions: SUPPORTED_OPERATIONS_CONTRACT_VERSIONS.to_vec(),
            kinds: executable_kinds.to_vec(),
            lifecycle: OPERATION_LIFECYCLE_ACTIONS
                .iter()
                .map(|action| action.to_string())
                .collect(),
        },
        workflow_graph: WorkflowGraphContract {
            schema_versions: SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS.to_vec(),
            node_kinds: WorkflowNode::KINDS.iter().map(|kind| kind.to_string()).collect(),
            expression_operators: Expression::OPERATORS.iter().map(|op| op.to_string()).collect(),
        },
        workflow_registry: WorkflowRegistryContract {
            versions: SUPPORTED_WORKFLOW_REGISTRY_CONTRACT_VERSIONS.to_vec(),
        },
        workflow_runs: crate::workflow_run::workflow_runs_contract(),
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
    fn ecmascript_numbers_are_what_number_to_string_writes() {
        // Expected strings are `String(x)` in Node.js (V8) for each double.
        for (value, expected) in [
            (12.0_f64, "12"),
            (12.5, "12.5"),
            (0.0, "0"),
            (-0.0, "0"),
            (0.1, "0.1"),
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (1e-7, "1e-7"),
            (1e-6, "0.000001"),
            (1.234e-6, "0.000001234"),
            (5e-324, "5e-324"),
            (1.797_693_134_862_315_7e308, "1.7976931348623157e+308"),
            (-1.5e-10, "-1.5e-10"),
            (1.234_567_890_123_456_8e20, "123456789012345680000"),
            (8.1499e-21, "8.1499e-21"),
            (9.007_199_254_740_991e15, "9007199254740991"),
            (-9.007_199_254_740_991e15, "-9007199254740991"),
            (0.300_000_000_000_000_04, "0.30000000000000004"),
            (1e300, "1e+300"),
            (2.5e-8, "2.5e-8"),
            (1e2, "100"),
            (1e6, "1000000"),
            (1.5e21, "1.5e+21"),
            (4.35, "4.35"),
            (-1.23456e-28, "-1.23456e-28"),
            // Exact ties between two shortest candidates go to the even digit
            // (each sum is exact: the doubles near 2^49 are 1/8 apart).
            (799_540_469_811_010.0 + 0.25, "799540469811010.2"),
            (890_806_725_418_555.0 + 0.25, "890806725418555.2"),
            (890_806_725_418_555.0 + 0.75, "890806725418555.8"),
            (0.5, "0.5"),
            (2.5, "2.5"),
        ] {
            assert_eq!(ecmascript_number(value), expected, "{value:e}");
        }
        assert_eq!(ecmascript_number(f64::NAN), "null");
    }

    #[test]
    fn graph_canonical_json_writes_numbers_as_doubles() {
        let value: Value = serde_json::from_str(r#"{"b":[12.0,-0.0,1E2,0.5],"a":7}"#).unwrap();
        assert_eq!(
            canonical_graph_json(&value),
            r#"{"a":7,"b":[12,0,100,0.5]}"#
        );
        // Operation digests keep serde_json's number format.
        assert_eq!(
            canonical_json(&value),
            r#"{"a":7,"b":[12.0,-0.0,100.0,0.5]}"#
        );
        let layout = WorkflowLayout {
            nodes: BTreeMap::from([("n".to_string(), LayoutPosition { x: 12.0, y: -0.25 })]),
            collapsed: Vec::new(),
        };
        assert_eq!(
            layout.canonical_json().unwrap(),
            r#"{"nodes":{"n":{"x":12,"y":-0.25}}}"#
        );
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
        let CreateOperationRequest::Session(session) = &parsed else {
            panic!("expected a session request, got {parsed:?}");
        };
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
        use std::collections::HashSet;
        let mut spellings = HashSet::new();
        for code in ContractErrorCode::ALL {
            assert_eq!(serde_json::to_value(code).unwrap(), json!(code.as_str()));
            assert!((400..600).contains(&code.http_status()));
            assert!(spellings.insert(code.as_str()), "{code} is spelled twice");
        }
        // `ALL` really is every code: a code missing from it would have no
        // TypeScript or Python mirror either.
        let schema = serde_json::to_value(schemars::schema_for!(ContractErrorCode)).unwrap();
        // Documented variants are published as `oneOf` single-value enums.
        let declared: HashSet<&str> = schema["oneOf"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(schema["enum"].as_array().into_iter().flatten())
            .flat_map(|entry| {
                entry["enum"]
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                    .unwrap_or_else(|| entry.as_str().into_iter().collect())
            })
            .collect();
        assert_eq!(declared, spellings, "{schema}");
        assert_eq!(ContractErrorCode::EventBufferFull.http_status(), 429);
        assert_eq!(ContractErrorCode::EffectAmbiguous.http_status(), 409);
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

    fn script_asset(content: &str) -> ScriptAsset {
        ScriptAsset {
            path: "scripts/verify.mjs".into(),
            digest: bytes_digest(content.as_bytes()),
            interpreter: ScriptInterpreter::Node,
            content: content.into(),
        }
    }

    #[test]
    fn script_assets_are_pinned_by_the_digest_of_their_bytes() {
        let asset = script_asset("console.log('hi')\n");
        asset.verify().unwrap();
        assert!(asset.digest.starts_with("sha256:"));

        // The bytes that would run are not the bytes the caller pinned.
        let mut tampered = asset.clone();
        tampered.content.push_str("process.exit(1)\n");
        let err = tampered.verify().unwrap_err();
        assert_eq!(err.error, ContractErrorCode::AssetUnavailable);
        assert_eq!(err.context.field.as_deref(), Some("asset.digest"));

        let oversized = script_asset(&"x".repeat(MAX_SCRIPT_ASSET_BYTES + 1));
        let err = oversized.verify().unwrap_err();
        assert_eq!(err.error, ContractErrorCode::InvalidOperation);
        assert_eq!(err.context.field.as_deref(), Some("asset.content"));

        for bad in ["", "/etc/passwd", "a/../b", "./a", "a//b", "a\\b", "a\nb"] {
            let mut path = asset.clone();
            path.path = bad.into();
            let err = path.verify().unwrap_err();
            assert_eq!(err.context.field.as_deref(), Some("asset.path"), "{bad:?}");
        }
    }

    #[test]
    fn interpreters_are_a_closed_vocabulary_inferred_from_extensions() {
        assert_eq!(
            ScriptInterpreter::infer("scripts/a.mjs"),
            Some(ScriptInterpreter::Node)
        );
        assert_eq!(
            ScriptInterpreter::infer("a.py"),
            Some(ScriptInterpreter::Python)
        );
        assert_eq!(
            ScriptInterpreter::infer("a.sh"),
            Some(ScriptInterpreter::Bash)
        );
        assert_eq!(ScriptInterpreter::infer("Makefile"), None);
        assert_eq!(ScriptInterpreter::Python.program(), "python3");
        for interpreter in ScriptInterpreter::ALL {
            assert_eq!(
                serde_json::to_value(interpreter).unwrap(),
                json!(interpreter.as_str())
            );
        }
        // A program path is not an interpreter.
        assert!(serde_json::from_value::<ScriptInterpreter>(json!("/bin/evil")).is_err());
    }

    #[test]
    fn every_executable_kind_round_trips_and_refuses_unknown_fields() {
        let asset = script_asset("print(1)");
        let requests = [
            json!({
                "kind": "script", "contractVersion": 1, "key": "verify/1",
                "asset": serde_json::to_value(&asset).unwrap(),
                "input": {"revision": "abc"}, "idempotent": true, "timeoutSeconds": 30
            }),
            json!({
                "kind": "workflow", "contractVersion": 1, "key": "lint/1",
                "command": "lint-report", "args": ["--strict"], "input": {"paths": ["a"]}
            }),
            json!({
                "kind": "integration", "contractVersion": 1, "key": "notify/1",
                "action": "n8n-notify", "input": {"text": "done"}
            }),
            json!({
                "kind": "wait", "contractVersion": 1, "key": "wait/approval",
                "until": {"on": "event", "event": "approval", "correlation": "pr-7"},
                "timeoutSeconds": 3600
            }),
            json!({
                "kind": "wait", "contractVersion": 1, "key": "wait/deadline",
                "until": {"on": "deadline", "at": "2026-10-10T00:00:00Z"}
            }),
            json!({
                "kind": "wait", "contractVersion": 1, "key": "wait/op",
                "until": {"on": "operation", "operationId": "op_0123456789abcdef0123456789abcdef"}
            }),
            json!({
                "kind": "wait", "contractVersion": 1, "key": "wait/human",
                "until": {"on": "humanResponse", "question": "Ship it?", "options": ["yes", "no"]}
            }),
        ];
        for raw in requests {
            let parsed: CreateOperationRequest =
                serde_json::from_value(raw.clone()).unwrap_or_else(|err| panic!("{raw}: {err}"));
            assert_eq!(parsed.kind().as_str(), raw["kind"], "{raw}");
            assert_eq!(parsed.key(), raw["key"], "{raw}");
            let back = serde_json::to_value(&parsed).unwrap();
            let reparsed: CreateOperationRequest = serde_json::from_value(back).unwrap();
            assert_eq!(reparsed, parsed);

            let mut unknown = raw.clone();
            unknown["executor"] = json!("windows-box");
            assert!(
                serde_json::from_value::<CreateOperationRequest>(unknown).is_err(),
                "{raw}: an unknown field must be refused, never ignored"
            );
        }
        let wait: CreateOperationRequest = serde_json::from_value(json!({
            "kind": "wait", "contractVersion": 1, "key": "w",
            "until": {"on": "operation", "operationId": "op_0123456789abcdef0123456789abcdef"}
        }))
        .unwrap();
        assert!(wait.input().is_none() && wait.input_schema().is_none());
    }

    #[test]
    fn reconcile_and_event_delivery_bodies_round_trip() {
        let performed: ReconcileOperationRequest =
            serde_json::from_value(json!({"outcome": "performed", "result": {"ok": true}}))
                .unwrap();
        assert_eq!(
            performed,
            ReconcileOperationRequest::Performed {
                result: Some(json!({"ok": true}))
            }
        );
        let not: ReconcileOperationRequest =
            serde_json::from_value(json!({"outcome": "notPerformed"})).unwrap();
        assert_eq!(not, ReconcileOperationRequest::NotPerformed);
        assert!(
            serde_json::from_value::<ReconcileOperationRequest>(json!({"outcome": "maybe"}))
                .is_err()
        );

        let delivery: DeliverWaitEventRequest = serde_json::from_value(json!({
            "contractVersion": 1, "event": "approval", "eventId": "evt-1",
            "correlation": "pr-7", "payload": {"approved": true}
        }))
        .unwrap();
        assert_eq!(delivery.event_id, "evt-1");
        assert!(
            serde_json::from_value::<DeliverWaitEventRequest>(json!({
                "contractVersion": 1, "event": "a", "eventId": "e", "route": "elsewhere"
            }))
            .is_err()
        );
    }

    #[test]
    fn records_carry_their_pin_and_new_receipts_and_events_spell_snake_case() {
        let pinned = PinnedExecution {
            name: "scripts/verify.mjs".into(),
            digest: "sha256:ab".into(),
            interpreter: Some("node".into()),
            idempotent: false,
            output_schema: None,
        };
        let value = serde_json::to_value(&pinned).unwrap();
        assert_eq!(value["digest"], "sha256:ab");
        assert_eq!(
            serde_json::to_value(OperationReceiptKind::EffectReconciled).unwrap(),
            json!("effect_reconciled")
        );
        assert_eq!(
            serde_json::to_value(OperationEventKind::ExecutionInterrupted).unwrap(),
            json!("execution_interrupted")
        );
        assert_eq!(
            sdk_contracts(&[OperationKind::Session]).operations.lifecycle,
            vec!["cancel", "resume", "reconcile"]
        );
    }
}
