// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The validator of workflow-graph definitions (`WorkflowDefinition`,
//! schema version 1) — `specs/Graph-Workflows.md` §"Graph definition and
//! builder" and §"Graph validation", milestone GW3 of
//! `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`.
//!
//! **One validator, server-authoritative.** A builder program (TypeScript
//! `@agent-harbor/workflow-sdk`, Python `agent_harbor.graph`) is an authoring
//! source; the JSON it serializes is the definition. This module decides
//! whether that JSON is a valid definition, and the server will run nothing
//! else. The SDKs carry ports of the same rules so an author sees the same
//! diagnostics before sending anything; the shared golden fixtures under
//! `tests/fixtures/workflow-graphs/` pin all three implementations to one
//! answer per document (`workflow_graph_fixtures.rs` here, and the SDK suites
//! run by `just test-sdk`). The one deliberate asymmetry is the JSON Schema
//! DIALECT: the SDKs check that a declared schema is a schema-shaped value
//! (an object or a boolean), and the server additionally compiles it with the
//! compiler its operation boundaries use ([`GraphValidationContext::schema_check`]),
//! because the server owns the dialect.
//!
//! The validator reads the RAW JSON document, not the typed
//! [`WorkflowDefinition`], so every diagnostic can name the exact field
//! (`body.steps[1].input.repository`) and the node it belongs to, which a
//! deserializer's single error string cannot. A document that passes is then
//! deserialized into the typed contract, and its canonical JSON and digest
//! are the definition's execution identity ([`compile_workflow_definition`]).
//!
//! Validation has three phases, and each runs only when the one before it
//! found nothing:
//!
//! 0. **Numbers** — the document is I-JSON (RFC 7493): an integer beyond
//!    ±(2^53 − 1) is refused at its field, because the SDKs' languages would
//!    read a different number. Every number is then taken as the double it
//!    denotes (`12.0` is the integer `12`), which is also how the canonical
//!    serialization writes it ([`canonical_graph_json`]).
//! 1. **Structure** — the schema version (a version this build cannot read is
//!    the ONLY diagnostic: the rest of the document might mean something
//!    else), node kinds and expression operators against the negotiated
//!    contract, required/unknown fields, field types, identifiers, unique node
//!    ids, JSON Schemas, assets (and, given the asset bundle, their bytes),
//!    and limits (node count, nesting depth, expression depth, the
//!    definition's own resource policy).
//! 2. **Semantics** — scopes and references: every `ref`/`exists` names
//!    `input`, carried `state`, a loop variable in scope, or a node whose
//!    result is GUARANTEED to exist at that point; typed ports (a path into a
//!    node's result must be declared by its output schema); expression types
//!    (a condition tests a boolean); waits on other nodes; free dependency
//!    cycles; constant tests; and the rule that an unknown observation never
//!    reads as `false`.
//!
//! Diagnostics are returned sorted by `(field, code)`, so two implementations
//! that find the same problems produce the same list.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::workflow::{
    ContractError, ContractErrorCode, ContractViolation, Expression, MAX_DESCRIPTION_CHARS,
    MAX_QUESTION_CHARS, MAX_REGISTERED_NAME_LEN, MAX_SCRIPT_ASSET_BYTES, MAX_WAIT_TIMEOUT_SECONDS,
    SUB_SESSION_ROLES, SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS, ScriptInterpreter,
    WorkflowDefinition, WorkflowGraphContract, WorkflowNode, bytes_digest, canonical_graph_json,
    graph_content_digest, is_identifier, is_registered_name, validate_asset_path,
};

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

/// The most nodes one definition may hold. `GET /sdk` advertises it as
/// `limits.graphNodes`, the same ceiling the session task graph uses.
pub const WORKFLOW_GRAPH_MAX_NODES: usize = 512;
/// The deepest nesting of nodes in one definition (`body` is depth 1).
/// `GET /sdk` advertises it as `limits.graphDepth`, the same ceiling the
/// session task graph uses for its longest dependency chain.
pub const WORKFLOW_GRAPH_MAX_DEPTH: usize = 32;
/// The deepest nesting of one expression (`{op: literal}` is depth 1).
pub const MAX_EXPRESSION_DEPTH: usize = 32;
/// The longest node id, loop variable or carried-value name.
pub const MAX_NODE_ID_LEN: usize = 64;
/// The largest value a 64-bit count in a definition may hold. JSON numbers
/// above 2^53 - 1 are not exact in every SDK language, so a definition that
/// relied on one would mean different things to different authors' tools.
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// The node kinds that are operations: they run something and have a result.
const OPERATION_KINDS: [&str; 5] = ["session", "script", "workflow", "action", "observe"];
/// The node kinds whose bodies a layout may collapse.
const CONTROL_KINDS: [&str; 5] = [
    "sequence",
    "condition",
    "parallel",
    "forEach",
    "repeatUntil",
];
/// Names a reference root may not take, because they are the roots.
const RESERVED_ROOTS: [&str; 2] = ["input", "state"];

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

/// What is wrong with a definition, as a machine-readable code.
///
/// The codes are graph-specific because the remedies are: an author told
/// `dependency_cycle` reorders steps, one told `reference_out_of_scope` adds a
/// join. [`GraphDiagnosticCode::contract_error_code`] maps each onto the
/// operation contract's [`ContractErrorCode`] for transport in a
/// [`ContractError`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GraphDiagnosticCode {
    /// `schemaVersion` names a version this validator cannot read, or the
    /// negotiated contract does not include.
    UnsupportedSchemaVersion,
    /// A node `kind` outside schema version 1, or not in the negotiated
    /// contract's `nodeKinds`.
    UnsupportedNodeKind,
    /// An expression `op` outside schema version 1, or not in the negotiated
    /// contract's `expressionOperators`.
    UnsupportedOperator,
    /// A required field is missing, a field is unknown, a value has the
    /// wrong type or range, or a number is not exactly representable as an
    /// IEEE-754 double (an integer beyond ±(2^53 − 1)).
    Malformed,
    /// A node id, loop variable, carried-value name or binding name is not in
    /// its alphabet, is reserved, or shadows another name.
    InvalidIdentifier,
    /// A node id is used by an earlier node.
    DuplicateId,
    /// A declared `inputSchema`/`outputSchema` is not a JSON Schema.
    SchemaInvalid,
    /// An asset reference is malformed (path, digest, interpreter) or listed
    /// twice.
    AssetInvalid,
    /// A script names an asset the definition does not list, or the asset
    /// bundle lacks it or holds different bytes.
    AssetUnavailable,
    /// A node count, nesting depth, expression depth, size or resource-policy
    /// ceiling is exceeded.
    LimitExceeded,
    /// A reference names nothing that exists.
    UnknownReference,
    /// A reference names something that exists but is not guaranteed to have
    /// a value at that point (a concurrent branch, a conditional branch, a
    /// for-each body, another loop's state).
    ReferenceOutOfScope,
    /// A reference or wait makes a node depend on something that can only
    /// happen after it — a free cycle the acyclic runtime cannot execute.
    DependencyCycle,
    /// A path into a result that the result's schema does not declare, or a
    /// reference to a node that has no result.
    UnknownPort,
    /// An expression has the wrong type for where it is used.
    TypeMismatch,
    /// A condition or repeat test is a constant, so a branch is unreachable or
    /// the loop can never converge; or a for-each iterates a literal empty
    /// list, so its body is unreachable.
    ConstantTest,
    /// An expression would read an unknown observation as a definite answer.
    UnknownCoerced,
    /// A builder was handed a value JSON cannot carry (a closure, a symbol, a
    /// non-finite number, a cyclic object). Reported by the SDK builders; a
    /// serialized document cannot contain one.
    Unserializable,
    /// A layout names a node the definition does not have, or collapses a node
    /// that has no body.
    LayoutInvalid,
}

impl GraphDiagnosticCode {
    /// Every code, in declaration order.
    pub const ALL: [GraphDiagnosticCode; 19] = [
        Self::UnsupportedSchemaVersion,
        Self::UnsupportedNodeKind,
        Self::UnsupportedOperator,
        Self::Malformed,
        Self::InvalidIdentifier,
        Self::DuplicateId,
        Self::SchemaInvalid,
        Self::AssetInvalid,
        Self::AssetUnavailable,
        Self::LimitExceeded,
        Self::UnknownReference,
        Self::ReferenceOutOfScope,
        Self::DependencyCycle,
        Self::UnknownPort,
        Self::TypeMismatch,
        Self::ConstantTest,
        Self::UnknownCoerced,
        Self::Unserializable,
        Self::LayoutInvalid,
    ];

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedSchemaVersion => "unsupported_schema_version",
            Self::UnsupportedNodeKind => "unsupported_node_kind",
            Self::UnsupportedOperator => "unsupported_operator",
            Self::Malformed => "malformed",
            Self::InvalidIdentifier => "invalid_identifier",
            Self::DuplicateId => "duplicate_id",
            Self::SchemaInvalid => "schema_invalid",
            Self::AssetInvalid => "asset_invalid",
            Self::AssetUnavailable => "asset_unavailable",
            Self::LimitExceeded => "limit_exceeded",
            Self::UnknownReference => "unknown_reference",
            Self::ReferenceOutOfScope => "reference_out_of_scope",
            Self::DependencyCycle => "dependency_cycle",
            Self::UnknownPort => "unknown_port",
            Self::TypeMismatch => "type_mismatch",
            Self::ConstantTest => "constant_test",
            Self::UnknownCoerced => "unknown_coerced",
            Self::Unserializable => "unserializable",
            Self::LayoutInvalid => "layout_invalid",
        }
    }

    /// The operation contract's code for a refusal carrying this diagnostic.
    pub fn contract_error_code(self) -> ContractErrorCode {
        match self {
            Self::UnsupportedSchemaVersion
            | Self::UnsupportedNodeKind
            | Self::UnsupportedOperator => ContractErrorCode::UnsupportedContractVersion,
            Self::SchemaInvalid => ContractErrorCode::SchemaInvalid,
            Self::AssetUnavailable => ContractErrorCode::AssetUnavailable,
            Self::LimitExceeded => ContractErrorCode::PolicyViolation,
            Self::Malformed
            | Self::InvalidIdentifier
            | Self::DuplicateId
            | Self::AssetInvalid
            | Self::UnknownReference
            | Self::ReferenceOutOfScope
            | Self::DependencyCycle
            | Self::UnknownPort
            | Self::TypeMismatch
            | Self::ConstantTest
            | Self::UnknownCoerced
            | Self::Unserializable
            | Self::LayoutInvalid => ContractErrorCode::InvalidOperation,
        }
    }
}

impl std::fmt::Display for GraphDiagnosticCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One problem with a definition: what, where, and in which node.
///
/// `field` is a path into the submitted document — dotted keys and `[i]`
/// array indices, `""` for the document itself — so an author (or an agent
/// repairing its own graph) can find it without re-reading the schema.
/// `node` is the id of the innermost node the field belongs to, absent for
/// definition-level fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GraphDiagnostic {
    pub code: GraphDiagnosticCode,
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    pub message: String,
}

/// The typed refusal of an invalid definition: the first diagnostic's code,
/// field and node, every diagnostic as a violation (`path` = field), and the
/// supported versions for a version refusal.
pub fn diagnostics_error(diagnostics: &[GraphDiagnostic]) -> ContractError {
    let Some(first) = diagnostics.first() else {
        return ContractError::new(
            ContractErrorCode::InvalidOperation,
            "the workflow definition was refused without a diagnostic",
        );
    };
    let mut error = ContractError::new(
        first.code.contract_error_code(),
        format!(
            "{} problem(s) in the workflow definition; first: {}: {}",
            diagnostics.len(),
            first.code,
            first.message
        ),
    )
    .with_field(first.field.clone())
    .with_violations(
        diagnostics
            .iter()
            .map(|diagnostic| ContractViolation {
                path: diagnostic.field.clone(),
                message: format!("{}: {}", diagnostic.code, diagnostic.message),
            })
            .collect(),
    );
    if let Some(node) = &first.node {
        error = error.with_node(node.clone());
    }
    if first.code == GraphDiagnosticCode::UnsupportedSchemaVersion {
        error = error.with_supported(
            SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS.iter().map(u32::to_string).collect(),
        );
    }
    error
}

// ---------------------------------------------------------------------------
// Context
// ---------------------------------------------------------------------------

/// The ceilings a definition is held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphLimits {
    /// Most nodes ([`WORKFLOW_GRAPH_MAX_NODES`]).
    pub nodes: usize,
    /// Deepest nesting ([`WORKFLOW_GRAPH_MAX_DEPTH`]).
    pub depth: usize,
}

impl Default for GraphLimits {
    fn default() -> Self {
        Self {
            nodes: WORKFLOW_GRAPH_MAX_NODES,
            depth: WORKFLOW_GRAPH_MAX_DEPTH,
        }
    }
}

/// A compiler for declared JSON Schemas: `Err` carries why one does not
/// compile.
pub type SchemaCheck<'a> = &'a (dyn Fn(&Value) -> Result<(), String> + Send + Sync);

/// What a definition is validated against.
pub struct GraphValidationContext<'a> {
    /// The negotiated workflow-graph contract: the schema versions, node kinds
    /// and operators the consumer of the definition reads. Defaults to this
    /// build's ([`crate::workflow::sdk_contracts`]).
    pub contract: WorkflowGraphContract,
    pub limits: GraphLimits,
    /// The definition's asset bundle (asset path → bytes). When present, every
    /// listed asset must be in it with matching bytes; when absent, assets are
    /// checked only for shape and for being listed.
    pub assets: Option<&'a BTreeMap<String, Vec<u8>>>,
    /// Compiles a declared JSON Schema in the consumer's dialect. The server
    /// supplies the compiler its operation boundaries use.
    pub schema_check: Option<SchemaCheck<'a>>,
}

impl Default for GraphValidationContext<'_> {
    fn default() -> Self {
        Self {
            contract: crate::workflow::sdk_contracts(&[]).workflow_graph,
            limits: GraphLimits::default(),
            assets: None,
            schema_check: None,
        }
    }
}

/// A definition that passed validation, with its execution identity.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledDefinition {
    pub definition: WorkflowDefinition,
    /// [`canonical_json`] of the typed definition.
    pub canonical_json: String,
    /// [`WorkflowDefinition::digest`]: `sha256:` of `canonical_json`.
    pub digest: String,
}

impl WorkflowDefinition {
    /// The canonical semantic serialization: the typed definition re-encoded
    /// with every serde default applied, object keys sorted and numbers in
    /// their ECMAScript form ([`canonical_graph_json`]). Two builder programs
    /// that build the same graph produce these same bytes, and layout is not
    /// part of them.
    pub fn canonical_json(&self) -> Result<String, serde_json::Error> {
        Ok(canonical_graph_json(&serde_json::to_value(self)?))
    }

    /// Every node of the definition, in preorder (a node before its children;
    /// children in field order: sequence steps, condition `whenTrue` then
    /// `whenFalse`, parallel branches, for-each and repeat bodies).
    pub fn nodes(&self) -> Vec<&WorkflowNode> {
        let mut out = Vec::new();
        let mut stack = vec![&self.body];
        while let Some(node) = stack.pop() {
            out.push(node);
            let children = node.children();
            stack.extend(children.into_iter().rev());
        }
        out
    }
}

impl WorkflowNode {
    /// This node's direct children, in field order.
    pub fn children(&self) -> Vec<&WorkflowNode> {
        match self {
            Self::Sequence { steps, .. } => steps.iter().collect(),
            Self::Condition {
                when_true,
                when_false,
                ..
            } => when_true.iter().chain(when_false.iter()).map(Box::as_ref).collect(),
            Self::Parallel { branches, .. } => branches.iter().collect(),
            Self::ForEach { body, .. } | Self::RepeatUntil { body, .. } => vec![body.as_ref()],
            Self::Session { .. }
            | Self::Script { .. }
            | Self::Workflow { .. }
            | Self::Action { .. }
            | Self::Observe { .. }
            | Self::Wait { .. }
            | Self::Extension { .. } => Vec::new(),
        }
    }

    /// The wire spelling of this node's kind.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Session { .. } => "session",
            Self::Script { .. } => "script",
            Self::Workflow { .. } => "workflow",
            Self::Action { .. } => "action",
            Self::Observe { .. } => "observe",
            Self::Sequence { .. } => "sequence",
            Self::Condition { .. } => "condition",
            Self::Parallel { .. } => "parallel",
            Self::ForEach { .. } => "forEach",
            Self::Wait { .. } => "wait",
            Self::RepeatUntil { .. } => "repeatUntil",
            Self::Extension { .. } => "extension",
        }
    }
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

/// Validate a raw definition document. An empty result means it is valid.
pub fn validate_workflow_definition(
    raw: &Value,
    ctx: &GraphValidationContext<'_>,
) -> Vec<GraphDiagnostic> {
    match normalize_numbers(raw) {
        Ok(normalized) => validate_normalized(&normalized, ctx),
        Err(mut diagnostics) => {
            sort_diagnostics(&mut diagnostics);
            diagnostics
        }
    }
}

/// Validate a document whose numbers passed [`normalize_numbers`].
fn validate_normalized(raw: &Value, ctx: &GraphValidationContext<'_>) -> Vec<GraphDiagnostic> {
    let mut checker = Checker::new(ctx);
    checker.check_definition(raw);
    if checker.diagnostics.is_empty() {
        semantics(raw, &checker.nodes, &mut checker.diagnostics);
    }
    let mut diagnostics = checker.diagnostics;
    sort_diagnostics(&mut diagnostics);
    diagnostics
}

/// Validate a raw definition and, when it is valid, return the typed
/// definition with its canonical JSON and digest.
pub fn compile_workflow_definition(
    raw: &Value,
    ctx: &GraphValidationContext<'_>,
) -> Result<CompiledDefinition, Vec<GraphDiagnostic>> {
    let normalized = normalize_numbers(raw).map_err(|mut diagnostics| {
        sort_diagnostics(&mut diagnostics);
        diagnostics
    })?;
    let diagnostics = validate_normalized(&normalized, ctx);
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }
    // Validation accepts only documents the typed contract reads; a failure
    // here would be a disagreement between the two, reported rather than
    // panicking a server. The typed contract reads the NORMALIZED document,
    // so an integral `5.0` is the count `5`.
    let definition: WorkflowDefinition =
        serde_json::from_value(normalized.into_owned()).map_err(|err| {
            vec![GraphDiagnostic {
                code: GraphDiagnosticCode::Malformed,
                field: String::new(),
                node: None,
                message: format!("the definition does not deserialize: {err}"),
            }]
        })?;
    let value = serde_json::to_value(&definition).map_err(|err| {
        vec![GraphDiagnostic {
            code: GraphDiagnosticCode::Malformed,
            field: String::new(),
            node: None,
            message: format!("the definition does not serialize: {err}"),
        }]
    })?;
    Ok(CompiledDefinition {
        canonical_json: canonical_graph_json(&value),
        digest: graph_content_digest(&value),
        definition,
    })
}

// ---------------------------------------------------------------------------
// Numbers (I-JSON)
// ---------------------------------------------------------------------------

/// Whether a JSON number is exactly representable in every implementation:
/// an IEEE-754 double, and — when its value is an integer — within
/// ±(2^53 − 1), the range in which every integer is a distinct double
/// (RFC 7493 §2.2, <https://www.rfc-editor.org/rfc/rfc7493#section-2.2>).
fn is_interoperable_number(number: &serde_json::Number) -> bool {
    if let Some(n) = number.as_u64() {
        return n <= MAX_SAFE_INTEGER;
    }
    if let Some(n) = number.as_i64() {
        return n.unsigned_abs() <= MAX_SAFE_INTEGER;
    }
    let value = number.as_f64().unwrap_or(f64::INFINITY);
    value.is_finite() && (value.fract() != 0.0 || value.abs() <= MAX_SAFE_INTEGER as f64)
}

/// Phase 0, and the number model every implementation shares.
///
/// A definition is an I-JSON document (RFC 7493): every number is an IEEE-754
/// double, and an integer beyond ±(2^53 − 1) is refused, because JavaScript
/// would read it as a different number than serde_json and Python do, and the
/// three would then validate and digest different documents. Each such number
/// is `malformed` at its field, and those are the ONLY diagnostics (like an
/// unreadable `schemaVersion`, it means the rest may not be what the author
/// wrote).
///
/// Otherwise the document is returned with every number reduced to the
/// double it denotes, the way JavaScript reads it: an integral value
/// (`12.0`, `1E2`, `-0`) becomes the integer it is, so `5.0` is a count and
/// [`canonical_graph_json`] writes `5`. Fractions are kept as parsed (with
/// `float_roundtrip`, the nearest double, as JavaScript and Python parse).
///
/// The walk is iterative, so a deep document cannot exhaust the stack, and it
/// attributes each number to the innermost node it belongs to exactly as the
/// structural pass does.
fn normalize_numbers(raw: &Value) -> Result<Cow<'_, Value>, Vec<GraphDiagnostic>> {
    let mut diagnostics = Vec::new();
    let mut integral_floats = false;
    // (value, field, owning node id, whether the value sits in a node slot)
    let mut stack: Vec<(&Value, String, Option<&str>, bool)> = Vec::new();
    if let Some(object) = raw.as_object() {
        for (key, value) in object {
            stack.push((value, key.clone(), None, key == "body"));
        }
    }
    while let Some((value, field, owner, node_slot)) = stack.pop() {
        match value {
            Value::Number(number) => {
                if !is_interoperable_number(number) {
                    diagnostics.push(GraphDiagnostic {
                        code: GraphDiagnosticCode::Malformed,
                        field,
                        node: owner.map(str::to_string),
                        message: format!(
                            "{number} is not exactly representable in every SDK: a definition's \
                             integers are at most 2^53 - 1 in magnitude (I-JSON, RFC 7493)"
                        ),
                    });
                } else if number.is_f64() && number.as_f64().is_some_and(|f| f.fract() == 0.0) {
                    integral_floats = true;
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    stack.push((item, index(&field, i), owner, false));
                }
            }
            Value::Object(object) if node_slot => {
                let id = object.get("id").and_then(Value::as_str);
                let kind = object.get("kind").and_then(Value::as_str).unwrap_or_default();
                let children: Vec<(String, &Value)> = raw_children_of(kind, object);
                let child_keys: BTreeSet<&str> = children
                    .iter()
                    .map(|(suffix, _)| suffix.split('[').next().unwrap_or(suffix))
                    .collect();
                for (suffix, child) in &children {
                    stack.push((child, join(&field, suffix), id, true));
                }
                for (key, value) in object {
                    if !child_keys.contains(key.as_str()) {
                        stack.push((value, join(&field, key), id, false));
                    }
                }
            }
            Value::Object(object) => {
                for (key, value) in object {
                    stack.push((value, join(&field, key), owner, false));
                }
            }
            _ => {}
        }
    }
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }
    if !integral_floats {
        return Ok(Cow::Borrowed(raw));
    }
    let mut normalized = raw.clone();
    let mut pending: Vec<&mut Value> = vec![&mut normalized];
    while let Some(value) = pending.pop() {
        match value {
            Value::Number(number) => {
                if let Some(f) = number.as_f64().filter(|f| number.is_f64() && f.fract() == 0.0) {
                    // |f| <= 2^53 - 1 here, so the conversion is exact.
                    *number = if f < 0.0 {
                        serde_json::Number::from(f as i64)
                    } else {
                        serde_json::Number::from(f as u64)
                    };
                }
            }
            Value::Array(items) => pending.extend(items.iter_mut()),
            Value::Object(object) => pending.extend(object.values_mut()),
            _ => {}
        }
    }
    Ok(Cow::Owned(normalized))
}

/// Validate a layout document against the (valid) definition it lays out.
///
/// A layout is `{nodes: {<id>: {x, y}}, collapsed: [<id>]}`; it may only name
/// nodes the definition has, and only collapse nodes with a body. Fields are
/// paths into the layout document.
pub fn validate_workflow_layout(definition: &Value, layout: &Value) -> Vec<GraphDiagnostic> {
    let mut kinds: HashMap<String, String> = HashMap::new();
    if let Some(body) = definition.get("body") {
        collect_kinds(body, &mut kinds, 0);
    }
    let mut diagnostics = Vec::new();
    let mut push = |code, field: String, message: String| {
        diagnostics.push(GraphDiagnostic {
            code,
            field,
            node: None,
            message,
        });
    };
    let Some(object) = layout.as_object() else {
        push(
            GraphDiagnosticCode::Malformed,
            String::new(),
            "a layout must be an object".into(),
        );
        return diagnostics;
    };
    for (key, value) in object {
        match key.as_str() {
            "nodes" => {
                let Some(nodes) = value.as_object() else {
                    push(
                        GraphDiagnosticCode::Malformed,
                        "nodes".into(),
                        "must be an object of node id to position".into(),
                    );
                    continue;
                };
                for (id, position) in nodes {
                    let field = join("nodes", id);
                    if !kinds.contains_key(id) {
                        push(
                            GraphDiagnosticCode::LayoutInvalid,
                            field.clone(),
                            format!("the definition has no node '{id}'"),
                        );
                    }
                    check_position(position, &field, &mut push);
                }
            }
            "collapsed" => {
                let Some(collapsed) = value.as_array() else {
                    push(
                        GraphDiagnosticCode::Malformed,
                        "collapsed".into(),
                        "must be an array of node ids".into(),
                    );
                    continue;
                };
                let mut seen = BTreeSet::new();
                for (i, id) in collapsed.iter().enumerate() {
                    let field = index("collapsed", i);
                    let Some(id) = id.as_str() else {
                        push(
                            GraphDiagnosticCode::Malformed,
                            field,
                            "must be a node id".into(),
                        );
                        continue;
                    };
                    if !seen.insert(id) {
                        push(
                            GraphDiagnosticCode::Malformed,
                            field,
                            format!("'{id}' is collapsed twice"),
                        );
                        continue;
                    }
                    match kinds.get(id) {
                        None => push(
                            GraphDiagnosticCode::LayoutInvalid,
                            field,
                            format!("the definition has no node '{id}'"),
                        ),
                        Some(kind) if !CONTROL_KINDS.contains(&kind.as_str()) => push(
                            GraphDiagnosticCode::LayoutInvalid,
                            field,
                            format!("'{id}' is a {kind} node, which has no body to collapse"),
                        ),
                        Some(_) => {}
                    }
                }
            }
            other => push(
                GraphDiagnosticCode::Malformed,
                other.to_string(),
                format!("unknown field '{other}'"),
            ),
        }
    }
    sort_diagnostics(&mut diagnostics);
    diagnostics
}

fn check_position(
    position: &Value,
    field: &str,
    push: &mut impl FnMut(GraphDiagnosticCode, String, String),
) {
    let Some(object) = position.as_object() else {
        push(
            GraphDiagnosticCode::Malformed,
            field.to_string(),
            "a position must be an object {x, y}".into(),
        );
        return;
    };
    for axis in ["x", "y"] {
        match object.get(axis) {
            Some(Value::Number(_)) => {}
            Some(_) => push(
                GraphDiagnosticCode::Malformed,
                join(field, axis),
                "must be a number".into(),
            ),
            None => push(
                GraphDiagnosticCode::Malformed,
                join(field, axis),
                "is required".into(),
            ),
        }
    }
    for key in object.keys() {
        if key != "x" && key != "y" {
            push(
                GraphDiagnosticCode::Malformed,
                join(field, key),
                format!("unknown field '{key}'"),
            );
        }
    }
}

fn collect_kinds(node: &Value, kinds: &mut HashMap<String, String>, depth: usize) {
    if depth > WORKFLOW_GRAPH_MAX_DEPTH {
        return;
    }
    let (Some(id), Some(kind)) = (
        node.get("id").and_then(Value::as_str),
        node.get("kind").and_then(Value::as_str),
    ) else {
        return;
    };
    kinds.entry(id.to_string()).or_insert_with(|| kind.to_string());
    if let Some(object) = node.as_object() {
        for (_, child) in raw_children_of(kind, object) {
            collect_kinds(child, kinds, depth + 1);
        }
    }
}

fn sort_diagnostics(diagnostics: &mut [GraphDiagnostic]) {
    diagnostics.sort_by(|left, right| {
        left.field
            .cmp(&right.field)
            .then_with(|| left.code.as_str().cmp(right.code.as_str()))
    });
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

fn join(base: &str, key: &str) -> String {
    if base.is_empty() {
        key.to_string()
    } else {
        format!("{base}.{key}")
    }
}

fn index(base: &str, i: usize) -> String {
    format!("{base}[{i}]")
}

// ---------------------------------------------------------------------------
// Alphabets
// ---------------------------------------------------------------------------

/// A node id, loop variable or carried-value name: `[A-Za-z][A-Za-z0-9_-]*`,
/// at most [`MAX_NODE_ID_LEN`], and not a reference root. No `.`, because a
/// reference path is dotted.
fn is_node_id(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && value.len() <= MAX_NODE_ID_LEN
        && !RESERVED_ROOTS.contains(&value)
}

/// An input-binding name: `[A-Za-z_][A-Za-z0-9_-]*`, at most
/// [`MAX_NODE_ID_LEN`].
fn is_binding_name(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && value.len() <= MAX_NODE_ID_LEN
}

/// A dotted path: one or more segments of `[A-Za-z0-9_-]`.
fn is_dotted_path(value: &str) -> bool {
    !value.is_empty()
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// `sha256:` and 64 lowercase hex digits.
fn is_sha256_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// A feature name, `<group>.<name>` with segments of `[A-Za-z0-9_]`
/// (`ah_domain_types::executor_features::FeatureName`).
fn is_feature_name(value: &str) -> bool {
    let mut parts = value.split('.');
    let (Some(group), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let segment =
        |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    segment(group) && segment(name)
}

/// A version requirement in the canonical form `semver::VersionReq` prints:
/// `*`, or comparators `<op><major>[.<minor>[.<patch>]]` joined by `", "`,
/// with `<op>` one of `= > >= < <= ~ ^`. A graph carries its requirements in
/// this form so its canonical JSON (and digest) is what every SDK computes.
fn is_canonical_version_req(value: &str) -> bool {
    if value == "*" {
        return true;
    }
    value.split(", ").all(|comparator| {
        let rest = ["^", "~", ">=", "<=", ">", "<", "="]
            .iter()
            .find_map(|op| comparator.strip_prefix(op));
        let Some(version) = rest else {
            return false;
        };
        let parts: Vec<&str> = version.split('.').collect();
        (1..=3).contains(&parts.len())
            && parts.iter().all(|part| {
                !part.is_empty()
                    && part.chars().all(|c| c.is_ascii_digit())
                    && (part.len() == 1 || !part.starts_with('0'))
                    && part.len() <= 15
            })
    })
}

/// A string's length in Unicode scalar values — what every SDK counts.
fn char_count(value: &str) -> usize {
    value.chars().count()
}

/// A JSON integer `n` with `min <= n <= max`.
fn integer_in(value: &Value, min: u64, max: u64) -> bool {
    value.as_u64().is_some_and(|n| n >= min && n <= max)
}

// ---------------------------------------------------------------------------
// Phase 1: structure
// ---------------------------------------------------------------------------

/// A node the structural pass found, for the semantic pass.
struct NodeEntry<'v> {
    id: &'v str,
    kind: &'v str,
    field: String,
    raw: &'v Map<String, Value>,
    parent: Option<usize>,
    /// The position of this node among its parent's children.
    slot: usize,
    children: Vec<usize>,
}

struct Checker<'c, 'v> {
    ctx: &'c GraphValidationContext<'c>,
    diagnostics: Vec<GraphDiagnostic>,
    nodes: Vec<NodeEntry<'v>>,
    first_by_id: HashMap<&'v str, usize>,
    node_count: usize,
    /// The nesting ceiling: the context's, narrowed by `resources.maxDepth`.
    max_depth: usize,
    max_iterations: Option<u64>,
    max_concurrency: Option<u64>,
    /// Listed asset paths → whether the asset names a runnable interpreter.
    assets: HashMap<&'v str, bool>,
    /// The innermost node id the current field belongs to.
    current: Option<String>,
}

impl<'c, 'v> Checker<'c, 'v> {
    fn new(ctx: &'c GraphValidationContext<'c>) -> Self {
        Self {
            ctx,
            diagnostics: Vec::new(),
            nodes: Vec::new(),
            first_by_id: HashMap::new(),
            node_count: 0,
            max_depth: ctx.limits.depth,
            max_iterations: None,
            max_concurrency: None,
            assets: HashMap::new(),
            current: None,
        }
    }

    fn report(
        &mut self,
        code: GraphDiagnosticCode,
        field: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.diagnostics.push(GraphDiagnostic {
            code,
            field: field.into(),
            node: self.current.clone(),
            message: message.into(),
        });
    }

    fn malformed(&mut self, field: impl Into<String>, message: impl Into<String>) {
        self.report(GraphDiagnosticCode::Malformed, field, message);
    }

    /// Report every key of `object` outside `allowed`, and every key of
    /// `required` that is missing.
    fn check_keys(
        &mut self,
        object: &Map<String, Value>,
        base: &str,
        allowed: &[&str],
        required: &[&str],
    ) {
        for key in object.keys() {
            if !allowed.contains(&key.as_str()) {
                self.malformed(join(base, key), format!("unknown field '{key}'"));
            }
        }
        for key in required {
            if !object.contains_key(*key) {
                self.malformed(join(base, key), "is required");
            }
        }
    }

    fn check_definition(&mut self, raw: &'v Value) {
        let Some(object) = raw.as_object() else {
            self.malformed("", "a workflow definition must be a JSON object");
            return;
        };
        // The version decides how everything else reads, so a version this
        // validator cannot read is the only thing reported about it.
        match object.get("schemaVersion") {
            None => {
                self.malformed("schemaVersion", "is required");
                return;
            }
            Some(version) => match version.as_u64() {
                None => {
                    self.malformed("schemaVersion", "must be an integer");
                    return;
                }
                Some(version) => {
                    let readable = SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS
                        .iter()
                        .any(|v| u64::from(*v) == version)
                        && self
                            .ctx
                            .contract
                            .schema_versions
                            .iter()
                            .any(|v| u64::from(*v) == version);
                    if !readable {
                        let supported: Vec<String> = SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS
                            .iter()
                            .filter(|v| self.ctx.contract.schema_versions.contains(v))
                            .map(u32::to_string)
                            .collect();
                        self.report(
                            GraphDiagnosticCode::UnsupportedSchemaVersion,
                            "schemaVersion",
                            format!(
                                "schemaVersion {version} is not supported; supported: [{}]",
                                supported.join(", ")
                            ),
                        );
                        return;
                    }
                }
            },
        }
        self.check_keys(
            object,
            "",
            &[
                "id",
                "schemaVersion",
                "description",
                "inputSchema",
                "outputSchema",
                "body",
                "output",
                "assets",
                "policies",
            ],
            &["id", "body"],
        );
        if let Some(id) = object.get("id") {
            match id.as_str() {
                Some(id) if is_identifier(id) => {}
                Some(_) => self.report(
                    GraphDiagnosticCode::InvalidIdentifier,
                    "id",
                    "a definition id is 1..=200 characters of [A-Za-z0-9._:/@-], starting with a \
                     letter or digit, with no '..'",
                ),
                None => self.malformed("id", "must be a string"),
            }
        }
        if let Some(description) = object.get("description") {
            self.check_text("description", description, MAX_DESCRIPTION_CHARS, false);
        }
        for key in ["inputSchema", "outputSchema"] {
            if let Some(schema) = object.get(key) {
                self.check_schema(key, schema);
            }
        }
        // Policies first: their ceilings apply to the body.
        if let Some(policies) = object.get("policies") {
            self.check_policies(policies);
        }
        if let Some(assets) = object.get("assets") {
            self.check_assets(assets);
        }
        if let Some(output) = object.get("output") {
            self.check_expression("output", output, 1);
        }
        if let Some(body) = object.get("body") {
            self.check_node(body, "body", 1, None, 0);
        }
        if self.node_count > self.ctx.limits.nodes {
            self.current = None;
            self.report(
                GraphDiagnosticCode::LimitExceeded,
                "body",
                format!(
                    "the definition has {} nodes; the limit is {}",
                    self.node_count, self.ctx.limits.nodes
                ),
            );
        }
    }

    fn check_text(
        &mut self,
        field: &str,
        value: &Value,
        max_chars: usize,
        required_non_blank: bool,
    ) {
        match value.as_str() {
            Some(text) if char_count(text) > max_chars => {
                self.malformed(field, format!("must be at most {max_chars} characters"));
            }
            Some(text) if required_non_blank && text.trim().is_empty() => {
                self.malformed(field, "must not be blank");
            }
            Some(_) => {}
            None => self.malformed(field, "must be a string"),
        }
    }

    fn check_registered_name(&mut self, field: &str, value: &Value) {
        match value.as_str() {
            Some(name) if is_registered_name(name) => {}
            Some(_) => self.malformed(
                field,
                format!(
                    "must be a registered name: 1..={MAX_REGISTERED_NAME_LEN} characters of \
                     [A-Za-z0-9._-], starting with a letter or digit"
                ),
            ),
            None => self.malformed(field, "must be a string"),
        }
    }

    fn check_schema(&mut self, field: &str, schema: &Value) {
        if !schema.is_object() && !schema.is_boolean() {
            self.report(
                GraphDiagnosticCode::SchemaInvalid,
                field,
                "a JSON Schema must be an object (or a boolean)",
            );
            return;
        }
        if let Some(check) = self.ctx.schema_check {
            if let Err(message) = check(schema) {
                self.report(
                    GraphDiagnosticCode::SchemaInvalid,
                    field,
                    format!("the schema does not compile: {message}"),
                );
            }
        }
    }

    fn check_positive(&mut self, field: &str, value: &Value, max: u64) -> Option<u64> {
        if integer_in(value, 1, max) {
            value.as_u64()
        } else {
            self.malformed(field, format!("must be an integer in 1..={max}"));
            None
        }
    }

    fn check_policies(&mut self, policies: &'v Value) {
        let Some(object) = policies.as_object() else {
            self.malformed("policies", "must be an object");
            return;
        };
        self.check_keys(object, "policies", &["completion", "resources"], &[]);
        if let Some(resources) = object.get("resources") {
            match resources.as_object() {
                None => self.malformed("policies.resources", "must be an object"),
                Some(resources) => {
                    self.check_keys(
                        resources,
                        "policies.resources",
                        &[
                            "maxIterations",
                            "maxConcurrency",
                            "maxDurationSeconds",
                            "maxDepth",
                            "maxCostTokens",
                        ],
                        &[],
                    );
                    let u32_max = u64::from(u32::MAX);
                    if let Some(value) = resources.get("maxIterations") {
                        self.max_iterations =
                            self.check_positive("policies.resources.maxIterations", value, u32_max);
                    }
                    if let Some(value) = resources.get("maxConcurrency") {
                        self.max_concurrency = self.check_positive(
                            "policies.resources.maxConcurrency",
                            value,
                            u32_max,
                        );
                    }
                    if let Some(value) = resources.get("maxDepth") {
                        if let Some(depth) =
                            self.check_positive("policies.resources.maxDepth", value, u32_max)
                        {
                            self.max_depth =
                                self.max_depth.min(usize::try_from(depth).unwrap_or(usize::MAX));
                        }
                    }
                    for key in ["maxDurationSeconds", "maxCostTokens"] {
                        if let Some(value) = resources.get(key) {
                            self.check_positive(
                                &join("policies.resources", key),
                                value,
                                MAX_SAFE_INTEGER,
                            );
                        }
                    }
                }
            }
        }
        if let Some(completion) = object.get("completion") {
            let field = "policies.completion";
            let Some(completion) = completion.as_object() else {
                self.malformed(field, "must be an object");
                return;
            };
            match completion.get("kind").and_then(Value::as_str) {
                Some("outputPredicate") => {
                    self.check_keys(completion, field, &["kind", "predicate"], &["predicate"]);
                    if let Some(predicate) = completion.get("predicate") {
                        self.check_expression(&join(field, "predicate"), predicate, 1);
                    }
                }
                Some("commandGate") => {
                    self.check_keys(completion, field, &["kind", "gate"], &["gate"]);
                    if let Some(gate) = completion.get("gate") {
                        self.check_registered_name(&join(field, "gate"), gate);
                    }
                }
                _ => self.malformed(
                    join(field, "kind"),
                    "must be 'outputPredicate' or 'commandGate'",
                ),
            }
        }
    }

    fn check_assets(&mut self, assets: &'v Value) {
        let Some(list) = assets.as_array() else {
            self.malformed("assets", "must be an array");
            return;
        };
        for (i, asset) in list.iter().enumerate() {
            let base = index("assets", i);
            let Some(object) = asset.as_object() else {
                self.malformed(base, "an asset reference must be an object");
                continue;
            };
            self.check_keys(
                object,
                &base,
                &[
                    "path",
                    "digest",
                    "interpreter",
                    "adapterVersion",
                    "requiredCapabilities",
                ],
                &["path", "digest"],
            );
            let mut interpreter_ok = true;
            let explicit = object.get("interpreter");
            if let Some(interpreter) = explicit {
                let known = interpreter
                    .as_str()
                    .is_some_and(|name| ScriptInterpreter::ALL.iter().any(|i| i.as_str() == name));
                if !known {
                    interpreter_ok = false;
                    self.report(
                        GraphDiagnosticCode::AssetInvalid,
                        join(&base, "interpreter"),
                        "must be one of node, python, bash, sh",
                    );
                }
            }
            if let Some(version) = object.get("adapterVersion") {
                self.check_text(
                    &join(&base, "adapterVersion"),
                    version,
                    MAX_REGISTERED_NAME_LEN,
                    true,
                );
            }
            if let Some(capabilities) = object.get("requiredCapabilities") {
                let field = join(&base, "requiredCapabilities");
                match capabilities.as_array() {
                    None => self.malformed(field, "must be an array of feature names"),
                    Some(capabilities) => {
                        let mut seen = BTreeSet::new();
                        for (j, capability) in capabilities.iter().enumerate() {
                            let field = index(&field, j);
                            match capability.as_str() {
                                Some(name) if is_feature_name(name) && seen.insert(name) => {}
                                Some(name) if is_feature_name(name) => {
                                    self.malformed(field, format!("'{name}' is listed twice"));
                                }
                                _ => {
                                    self.malformed(field, "must be a feature name '<group>.<name>'")
                                }
                            }
                        }
                    }
                }
            }
            let digest = object.get("digest");
            if let Some(digest) = digest {
                if !digest.as_str().is_some_and(is_sha256_digest) {
                    self.report(
                        GraphDiagnosticCode::AssetInvalid,
                        join(&base, "digest"),
                        "must be 'sha256:' and 64 lowercase hex digits",
                    );
                }
            }
            let Some(path_value) = object.get("path") else {
                continue;
            };
            let path_field = join(&base, "path");
            let Some(path) = path_value.as_str() else {
                self.report(
                    GraphDiagnosticCode::AssetInvalid,
                    path_field,
                    "must be a string",
                );
                continue;
            };
            if validate_asset_path(&path_field, path).is_err() {
                self.report(
                    GraphDiagnosticCode::AssetInvalid,
                    path_field,
                    "must be a relative '/'-separated path of at most 512 bytes with no empty, '.' \
                     or '..' segment",
                );
                continue;
            }
            if self.assets.contains_key(path) {
                self.report(
                    GraphDiagnosticCode::AssetInvalid,
                    path_field,
                    format!("asset '{path}' is listed twice"),
                );
                continue;
            }
            let runnable =
                interpreter_ok && (explicit.is_some() || ScriptInterpreter::infer(path).is_some());
            self.assets.insert(path, runnable);
            if let Some(bundle) = self.ctx.assets {
                match bundle.get(path) {
                    None => self.report(
                        GraphDiagnosticCode::AssetUnavailable,
                        path_field,
                        format!("the asset bundle has no '{path}'"),
                    ),
                    Some(bytes) if bytes.len() > MAX_SCRIPT_ASSET_BYTES => self.report(
                        GraphDiagnosticCode::LimitExceeded,
                        path_field,
                        format!(
                            "asset '{path}' is {} bytes; the limit is {MAX_SCRIPT_ASSET_BYTES}",
                            bytes.len()
                        ),
                    ),
                    Some(bytes) if std::str::from_utf8(bytes).is_err() => self.report(
                        GraphDiagnosticCode::AssetInvalid,
                        path_field,
                        format!("asset '{path}' is not UTF-8 text"),
                    ),
                    Some(bytes) => {
                        let actual = bytes_digest(bytes);
                        if digest
                            .and_then(Value::as_str)
                            .is_some_and(|d| is_sha256_digest(d) && d != actual)
                        {
                            self.report(
                                GraphDiagnosticCode::AssetUnavailable,
                                join(&base, "digest"),
                                format!("asset '{path}' hashes to {actual}, not the pinned digest"),
                            );
                        }
                    }
                }
            }
        }
    }

    /// Check one node and its subtree. `depth` is 1 for `body`.
    fn check_node(
        &mut self,
        raw: &'v Value,
        field: &str,
        depth: usize,
        parent: Option<usize>,
        slot: usize,
    ) {
        self.node_count += 1;
        let outer = self.current.clone();
        let Some(object) = raw.as_object() else {
            self.malformed(field, "a node must be a JSON object");
            return;
        };
        let raw_id = object.get("id").and_then(Value::as_str);
        self.current = raw_id.map(str::to_string);
        self.check_node_body(object, field, depth, parent, slot, raw_id);
        self.current = outer;
    }

    fn check_node_body(
        &mut self,
        object: &'v Map<String, Value>,
        field: &str,
        depth: usize,
        parent: Option<usize>,
        slot: usize,
        raw_id: Option<&'v str>,
    ) {
        if depth > self.max_depth {
            self.report(
                GraphDiagnosticCode::LimitExceeded,
                field,
                format!(
                    "nodes nest {depth} deep here; the limit is {}",
                    self.max_depth
                ),
            );
            return;
        }
        let kind = match object.get("kind") {
            None => {
                self.malformed(join(field, "kind"), "is required");
                return;
            }
            Some(kind) => match kind.as_str() {
                None => {
                    self.malformed(join(field, "kind"), "must be a string");
                    return;
                }
                Some(kind) => kind,
            },
        };
        if !WorkflowNode::KINDS.contains(&kind)
            || !self.ctx.contract.node_kinds.iter().any(|k| k == kind)
        {
            self.report(
                GraphDiagnosticCode::UnsupportedNodeKind,
                join(field, "kind"),
                format!(
                    "node kind '{kind}' is not supported; supported: [{}]",
                    self.ctx.contract.node_kinds.join(", ")
                ),
            );
            return;
        }
        let (allowed, required) = node_fields(kind);
        self.check_keys(object, field, allowed, required);
        let mut entry_index = None;
        match object.get("id") {
            None => {}
            Some(Value::String(_)) => {
                let id = raw_id.unwrap_or_default();
                if !is_node_id(id) {
                    self.report(
                        GraphDiagnosticCode::InvalidIdentifier,
                        join(field, "id"),
                        format!(
                            "a node id is 1..={MAX_NODE_ID_LEN} characters of [A-Za-z0-9_-] \
                             starting with a letter, and not 'input' or 'state'"
                        ),
                    );
                } else if self.first_by_id.contains_key(id) {
                    self.report(
                        GraphDiagnosticCode::DuplicateId,
                        join(field, "id"),
                        format!("node id '{id}' is already used"),
                    );
                } else {
                    let index = self.nodes.len();
                    self.first_by_id.insert(id, index);
                    self.nodes.push(NodeEntry {
                        id,
                        kind,
                        field: field.to_string(),
                        raw: object,
                        parent,
                        slot,
                        children: Vec::new(),
                    });
                    if let Some(parent) = parent {
                        self.nodes[parent].children.push(index);
                    }
                    entry_index = Some(index);
                }
            }
            Some(_) => self.malformed(join(field, "id"), "must be a string"),
        }
        self.check_kind_fields(kind, object, field);
        // Children last, so preorder (a node before its children) decides
        // which of two equal ids is the duplicate.
        for (children_slot, (suffix, child)) in
            raw_children_of(kind, object).into_iter().enumerate()
        {
            self.check_node(
                child,
                &join(field, &suffix),
                depth + 1,
                entry_index,
                children_slot,
            );
        }
    }

    fn check_kind_fields(&mut self, kind: &str, object: &'v Map<String, Value>, field: &str) {
        let at = |key: &str| join(field, key);
        if let Some(input) = object.get("input") {
            self.check_bindings(&at("input"), input);
        }
        if let Some(schema) = object.get("outputSchema") {
            self.check_schema(&at("outputSchema"), schema);
        }
        match kind {
            "session" => {
                if let Some(role) = object.get("role") {
                    if !role.as_str().is_some_and(|role| SUB_SESSION_ROLES.contains(&role)) {
                        self.malformed(
                            at("role"),
                            format!("must be one of {}", SUB_SESSION_ROLES.join(", ")),
                        );
                    }
                }
                // A fixed prompt, or an expression computing one
                // (`SessionPrompt`); its type is checked in phase 2.
                match object.get("prompt") {
                    Some(prompt @ Value::Object(_)) => {
                        self.check_expression(&at("prompt"), prompt, 1);
                    }
                    Some(prompt) => self.check_text(&at("prompt"), prompt, usize::MAX, true),
                    None => {}
                }
                if let Some(tier) = object.get("tier") {
                    self.check_text(&at("tier"), tier, MAX_REGISTERED_NAME_LEN, true);
                }
                if let Some(requires) = object.get("requires") {
                    self.check_requires(&at("requires"), requires);
                }
            }
            "script" => {
                if let Some(description) = object.get("description") {
                    self.check_text(
                        &at("description"),
                        description,
                        MAX_DESCRIPTION_CHARS,
                        false,
                    );
                }
                if let Some(asset) = object.get("asset") {
                    match asset.as_str() {
                        None => self.malformed(at("asset"), "must be an asset path"),
                        Some(path) => match self.assets.get(path) {
                            None => self.report(
                                GraphDiagnosticCode::AssetUnavailable,
                                at("asset"),
                                format!("the definition lists no asset '{path}'"),
                            ),
                            Some(false) => self.report(
                                GraphDiagnosticCode::AssetInvalid,
                                at("asset"),
                                format!(
                                    "asset '{path}' names no interpreter and its extension implies none"
                                ),
                            ),
                            Some(true) => {}
                        },
                    }
                }
            }
            "workflow" => {
                if let Some(reference) = object.get("workflow") {
                    let base = at("workflow");
                    match reference.as_object() {
                        None => self.malformed(base, "must be an object {name, revision}"),
                        Some(reference) => {
                            self.check_keys(
                                reference,
                                &base,
                                &["name", "revision"],
                                &["name", "revision"],
                            );
                            if let Some(name) = reference.get("name") {
                                self.check_registered_name(&join(&base, "name"), name);
                            }
                            if let Some(revision) = reference.get("revision") {
                                if !revision.as_str().is_some_and(is_identifier) {
                                    self.malformed(
                                        join(&base, "revision"),
                                        "must be a revision identifier of [A-Za-z0-9._:/@-]",
                                    );
                                }
                            }
                        }
                    }
                }
            }
            "action" => {
                if let Some(name) = object.get("action") {
                    self.check_registered_name(&at("action"), name);
                }
            }
            "observe" => {
                if let Some(name) = object.get("observation") {
                    self.check_registered_name(&at("observation"), name);
                }
            }
            "sequence" => {
                if let Some(steps) = object.get("steps") {
                    match steps.as_array() {
                        Some(steps) if steps.is_empty() => {
                            self.malformed(at("steps"), "must hold at least one step");
                        }
                        Some(_) => {}
                        None => self.malformed(at("steps"), "must be an array of nodes"),
                    }
                }
            }
            "condition" => {
                if let Some(test) = object.get("test") {
                    self.check_expression(&at("test"), test, 1);
                }
                for key in ["whenTrue", "whenFalse"] {
                    if object.get(key).is_some_and(|branch| !branch.is_object()) {
                        self.malformed(at(key), "must be a node");
                    }
                }
                if !object.contains_key("whenTrue") && !object.contains_key("whenFalse") {
                    self.malformed(
                        at("whenTrue"),
                        "a condition needs a whenTrue or whenFalse branch",
                    );
                }
            }
            "parallel" => {
                let count = match object.get("branches") {
                    None => None,
                    Some(branches) => match branches.as_array() {
                        Some(branches) if branches.is_empty() => {
                            self.malformed(at("branches"), "must hold at least one branch");
                            None
                        }
                        Some(branches) => Some(branches.len()),
                        None => {
                            self.malformed(at("branches"), "must be an array of nodes");
                            None
                        }
                    },
                };
                if let (Some(count), Some(ceiling)) = (count, self.max_concurrency) {
                    if count as u64 > ceiling {
                        self.report(
                            GraphDiagnosticCode::LimitExceeded,
                            at("branches"),
                            format!("{count} branches exceed the definition's maxConcurrency of {ceiling}"),
                        );
                    }
                }
                if let Some(join_policy) = object.get("join") {
                    self.check_join(&at("join"), join_policy, count);
                }
            }
            "forEach" => {
                if let Some(items) = object.get("items") {
                    self.check_expression(&at("items"), items, 1);
                }
                if let Some(binding) = object.get("as") {
                    match binding.as_str() {
                        Some(name) if is_node_id(name) => {}
                        Some(_) => self.report(
                            GraphDiagnosticCode::InvalidIdentifier,
                            at("as"),
                            "a loop variable is a node-id-shaped name, not 'input' or 'state'",
                        ),
                        None => self.malformed(at("as"), "must be a string"),
                    }
                }
                if let Some(key) = object.get("itemKey") {
                    if !key.as_str().is_some_and(is_dotted_path) {
                        self.malformed(at("itemKey"), "must be a dotted path inside each item");
                    }
                }
                if let Some(limit) = object.get("maxConcurrency") {
                    if let Some(limit) =
                        self.check_positive(&at("maxConcurrency"), limit, u64::from(u32::MAX))
                    {
                        if let Some(ceiling) = self.max_concurrency {
                            if limit > ceiling {
                                self.report(
                                    GraphDiagnosticCode::LimitExceeded,
                                    at("maxConcurrency"),
                                    format!("exceeds the definition's maxConcurrency of {ceiling}"),
                                );
                            }
                        }
                    }
                }
                if object.get("body").is_some_and(|body| !body.is_object()) {
                    self.malformed(at("body"), "must be a node");
                }
            }
            "wait" => {
                if let Some(until) = object.get("until") {
                    self.check_wait_condition(&at("until"), until);
                }
                if let Some(timeout) = object.get("timeoutSeconds") {
                    self.check_positive(&at("timeoutSeconds"), timeout, MAX_WAIT_TIMEOUT_SECONDS);
                }
            }
            "repeatUntil" => {
                if let Some(until) = object.get("until") {
                    self.check_expression(&at("until"), until, 1);
                }
                if let Some(limit) = object.get("maxIterations") {
                    if let Some(limit) =
                        self.check_positive(&at("maxIterations"), limit, u64::from(u32::MAX))
                    {
                        if let Some(ceiling) = self.max_iterations {
                            if limit > ceiling {
                                self.report(
                                    GraphDiagnosticCode::LimitExceeded,
                                    at("maxIterations"),
                                    format!("exceeds the definition's maxIterations of {ceiling}"),
                                );
                            }
                        }
                    }
                }
                if let Some(carried) = object.get("carried") {
                    self.check_carried(&at("carried"), carried);
                }
                if object.get("body").is_some_and(|body| !body.is_object()) {
                    self.malformed(at("body"), "must be a node");
                }
            }
            "extension" => {
                if let Some(name) = object.get("extension") {
                    self.check_registered_name(&at("extension"), name);
                }
                if let Some(version) = object.get("version") {
                    self.check_text(&at("version"), version, MAX_REGISTERED_NAME_LEN, true);
                }
            }
            _ => {}
        }
    }

    fn check_bindings(&mut self, field: &str, bindings: &Value) {
        let Some(object) = bindings.as_object() else {
            self.malformed(field, "must be an object of binding name to expression");
            return;
        };
        for (name, expression) in object {
            let binding_field = join(field, name);
            if !is_binding_name(name) {
                self.report(
                    GraphDiagnosticCode::InvalidIdentifier,
                    binding_field.clone(),
                    "a binding name is 1..=64 characters of [A-Za-z0-9_-] starting with a letter or '_'",
                );
            }
            self.check_expression(&binding_field, expression, 1);
        }
    }

    fn check_join(&mut self, field: &str, policy: &Value, branches: Option<usize>) {
        let Some(object) = policy.as_object() else {
            self.malformed(field, "must be an object with a mode");
            return;
        };
        let check_on_failed = |checker: &mut Self| {
            if let Some(on_failed) = object.get("onFailed") {
                if !matches!(on_failed.as_str(), Some("fail" | "exclude")) {
                    checker.malformed(join(field, "onFailed"), "must be 'fail' or 'exclude'");
                }
            }
        };
        match object.get("mode").and_then(Value::as_str) {
            Some("all") => {
                self.check_keys(object, field, &["mode", "onFailed"], &[]);
                check_on_failed(self);
            }
            Some("any") => self.check_keys(object, field, &["mode"], &[]),
            Some("quorum") => {
                self.check_keys(object, field, &["mode", "count", "onFailed"], &["count"]);
                check_on_failed(self);
                if let Some(count) = object.get("count") {
                    let max = branches.map_or(u64::from(u32::MAX), |n| n as u64);
                    if !integer_in(count, 1, max) {
                        self.malformed(
                            join(field, "count"),
                            format!("must be an integer in 1..={max} (the number of branches)"),
                        );
                    }
                }
            }
            _ => self.malformed(join(field, "mode"), "must be 'all', 'any' or 'quorum'"),
        }
    }

    fn check_wait_condition(&mut self, field: &str, until: &Value) {
        let Some(object) = until.as_object() else {
            self.malformed(field, "must be an object with an 'on' discriminator");
            return;
        };
        match object.get("on").and_then(Value::as_str) {
            Some("deadline") => {
                self.check_keys(object, field, &["on", "at"], &["at"]);
                if let Some(at) = object.get("at") {
                    self.check_expression(&join(field, "at"), at, 1);
                }
            }
            Some("event") => {
                self.check_keys(object, field, &["on", "event", "correlation"], &["event"]);
                if let Some(event) = object.get("event") {
                    if !event.as_str().is_some_and(is_identifier) {
                        self.malformed(
                            join(field, "event"),
                            "must be an event name of [A-Za-z0-9._:/@-], starting with a letter or digit",
                        );
                    }
                }
                if let Some(correlation) = object.get("correlation") {
                    self.check_expression(&join(field, "correlation"), correlation, 1);
                }
            }
            Some("operation") => {
                self.check_keys(object, field, &["on", "node"], &["node"]);
                if let Some(node) = object.get("node") {
                    if !node.is_string() {
                        self.malformed(join(field, "node"), "must be a node id");
                    }
                }
            }
            Some("humanResponse") => {
                self.check_keys(object, field, &["on", "question"], &["question"]);
                if let Some(question) = object.get("question") {
                    self.check_text(&join(field, "question"), question, MAX_QUESTION_CHARS, true);
                }
            }
            _ => self.malformed(
                join(field, "on"),
                "must be 'deadline', 'event', 'operation' or 'humanResponse'",
            ),
        }
    }

    fn check_carried(&mut self, field: &str, carried: &Value) {
        let Some(list) = carried.as_array() else {
            self.malformed(field, "must be an array of carried values");
            return;
        };
        let mut names = BTreeSet::new();
        for (i, value) in list.iter().enumerate() {
            let base = index(field, i);
            let Some(object) = value.as_object() else {
                self.malformed(
                    base,
                    "a carried value must be an object {name, initial, next}",
                );
                continue;
            };
            self.check_keys(
                object,
                &base,
                &["name", "initial", "next"],
                &["name", "initial", "next"],
            );
            if let Some(name) = object.get("name") {
                match name.as_str() {
                    Some(name) if !is_node_id(name) => self.report(
                        GraphDiagnosticCode::InvalidIdentifier,
                        join(&base, "name"),
                        "a carried value's name is node-id-shaped, not 'input' or 'state'",
                    ),
                    Some(name) if !names.insert(name.to_string()) => self.report(
                        GraphDiagnosticCode::InvalidIdentifier,
                        join(&base, "name"),
                        format!("carried value '{name}' is declared twice"),
                    ),
                    Some(_) => {}
                    None => self.malformed(join(&base, "name"), "must be a string"),
                }
            }
            for key in ["initial", "next"] {
                if let Some(expression) = object.get(key) {
                    self.check_expression(&join(&base, key), expression, 1);
                }
            }
        }
    }

    fn check_requires(&mut self, field: &str, requires: &Value) {
        let Some(list) = requires.as_array() else {
            self.malformed(field, "must be an array of feature requirements");
            return;
        };
        for (i, requirement) in list.iter().enumerate() {
            let base = index(field, i);
            let Some(object) = requirement.as_object() else {
                self.malformed(base, "a requirement must be an object");
                continue;
            };
            self.check_keys(
                object,
                &base,
                &[
                    "name",
                    "feature",
                    "versionReq",
                    "version_req",
                    "attributes",
                    "attributeConstraints",
                    "attribute_constraints",
                    "scopeRequired",
                    "scope_required",
                ],
                &[],
            );
            for (left, right) in [
                ("name", "feature"),
                ("versionReq", "version_req"),
                ("attributeConstraints", "attribute_constraints"),
                ("scopeRequired", "scope_required"),
            ] {
                if object.contains_key(left) && object.contains_key(right) {
                    self.malformed(join(&base, right), format!("'{right}' repeats '{left}'"));
                }
            }
            match object.get("name").or_else(|| object.get("feature")) {
                None => self.malformed(join(&base, "name"), "is required"),
                Some(name) => {
                    if !name.as_str().is_some_and(is_feature_name) {
                        let key = if object.contains_key("name") {
                            "name"
                        } else {
                            "feature"
                        };
                        self.malformed(join(&base, key), "must be a feature name '<group>.<name>'");
                    }
                }
            }
            for key in ["versionReq", "version_req"] {
                if let Some(req) = object.get(key) {
                    if !req.as_str().is_some_and(is_canonical_version_req) {
                        self.malformed(
                            join(&base, key),
                            "must be '*' or canonical comparators like '^1.2' or '>=1.0, <2.0'",
                        );
                    }
                }
            }
            if let Some(attributes) = object.get("attributes") {
                if !attributes.is_object() {
                    self.malformed(join(&base, "attributes"), "must be an object");
                }
            }
            for key in ["attributeConstraints", "attribute_constraints"] {
                if let Some(constraints) = object.get(key) {
                    self.check_attribute_constraints(&join(&base, key), constraints);
                }
            }
            for key in ["scopeRequired", "scope_required"] {
                if let Some(scope) = object.get(key) {
                    let valid = match scope {
                        Value::Null => true,
                        Value::String(s) => s == "system_wide" || s == "singleton",
                        Value::Object(map) => {
                            map.len() == 1
                                && map
                                    .get("per_session_account")
                                    .and_then(Value::as_object)
                                    .is_some_and(|inner| {
                                        inner.len() == 1
                                            && inner.get("max_concurrent").is_some_and(|n| {
                                                integer_in(n, 0, u64::from(u16::MAX))
                                            })
                                    })
                        }
                        _ => false,
                    };
                    if !valid {
                        self.malformed(
                            join(&base, key),
                            "must be 'system_wide', 'singleton' or {per_session_account: {max_concurrent}}",
                        );
                    }
                }
            }
        }
    }

    fn check_attribute_constraints(&mut self, field: &str, constraints: &Value) {
        let Some(list) = constraints.as_array() else {
            self.malformed(field, "must be an array of attribute constraints");
            return;
        };
        for (i, constraint) in list.iter().enumerate() {
            let base = index(field, i);
            let valid = constraint.as_object().is_some_and(|map| {
                map.len() == 1
                    && map.iter().all(|(variant, body)| {
                        let Some(body) = body.as_object() else {
                            return false;
                        };
                        let key_ok = body.get("key").is_some_and(Value::is_string);
                        match variant.as_str() {
                            "equals" | "contains" => {
                                body.len() == 2 && key_ok && body.contains_key("value")
                            }
                            "one_of" => {
                                body.len() == 2
                                    && key_ok
                                    && body.get("values").is_some_and(Value::is_array)
                            }
                            _ => false,
                        }
                    })
            });
            if !valid {
                self.malformed(
                    base,
                    "must be {equals: {key, value}}, {one_of: {key, values}} or {contains: {key, value}}",
                );
            }
        }
    }

    fn check_expression(&mut self, field: &str, raw: &Value, depth: usize) {
        if depth > MAX_EXPRESSION_DEPTH {
            self.report(
                GraphDiagnosticCode::LimitExceeded,
                field,
                format!("expressions nest {depth} deep here; the limit is {MAX_EXPRESSION_DEPTH}"),
            );
            return;
        }
        let Some(object) = raw.as_object() else {
            self.malformed(field, "an expression must be an object with an 'op'");
            return;
        };
        let op = match object.get("op") {
            None => {
                self.malformed(join(field, "op"), "is required");
                return;
            }
            Some(op) => match op.as_str() {
                None => {
                    self.malformed(join(field, "op"), "must be a string");
                    return;
                }
                Some(op) => op,
            },
        };
        if !Expression::OPERATORS.contains(&op)
            || !self.ctx.contract.expression_operators.iter().any(|o| o == op)
        {
            self.report(
                GraphDiagnosticCode::UnsupportedOperator,
                join(field, "op"),
                format!(
                    "expression operator '{op}' is not supported; supported: [{}]",
                    self.ctx.contract.expression_operators.join(", ")
                ),
            );
            return;
        }
        match op {
            "ref" | "exists" => {
                self.check_keys(object, field, &["op", "path"], &["path"]);
                if let Some(path) = object.get("path") {
                    if !path.as_str().is_some_and(is_dotted_path) {
                        self.malformed(join(field, "path"), "must be a dotted reference path");
                    }
                }
            }
            "literal" => self.check_keys(object, field, &["op", "value"], &["value"]),
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => {
                self.check_keys(object, field, &["op", "left", "right"], &["left", "right"]);
                for key in ["left", "right"] {
                    if let Some(operand) = object.get(key) {
                        self.check_expression(&join(field, key), operand, depth + 1);
                    }
                }
            }
            "and" | "or" => {
                self.check_keys(object, field, &["op", "args"], &["args"]);
                if let Some(args) = object.get("args") {
                    match args.as_array() {
                        Some(args) if args.is_empty() => {
                            self.malformed(
                                join(field, "args"),
                                "must hold at least one expression",
                            );
                        }
                        Some(args) => {
                            for (i, arg) in args.iter().enumerate() {
                                self.check_expression(
                                    &index(&join(field, "args"), i),
                                    arg,
                                    depth + 1,
                                );
                            }
                        }
                        None => {
                            self.malformed(join(field, "args"), "must be an array of expressions")
                        }
                    }
                }
            }
            "not" | "length" => {
                self.check_keys(object, field, &["op", "arg"], &["arg"]);
                if let Some(arg) = object.get("arg") {
                    self.check_expression(&join(field, "arg"), arg, depth + 1);
                }
            }
            _ => {}
        }
    }
}

/// The fields each node kind allows, and those it requires.
fn node_fields(kind: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match kind {
        "session" => (
            &[
                "kind",
                "id",
                "role",
                "prompt",
                "input",
                "outputSchema",
                "requires",
                "tier",
            ],
            &["id", "role", "prompt"],
        ),
        "script" => (
            &[
                "kind",
                "id",
                "asset",
                "description",
                "input",
                "outputSchema",
            ],
            &["id", "asset"],
        ),
        "workflow" => (
            &["kind", "id", "workflow", "input", "outputSchema"],
            &["id", "workflow"],
        ),
        "action" => (
            &["kind", "id", "action", "input", "outputSchema"],
            &["id", "action"],
        ),
        "observe" => (
            &["kind", "id", "observation", "input", "outputSchema"],
            &["id", "observation"],
        ),
        "sequence" => (&["kind", "id", "steps"], &["id", "steps"]),
        "condition" => (
            &["kind", "id", "test", "whenTrue", "whenFalse"],
            &["id", "test"],
        ),
        "parallel" => (
            &["kind", "id", "branches", "join"],
            &["id", "branches", "join"],
        ),
        "forEach" => (
            &[
                "kind",
                "id",
                "items",
                "as",
                "itemKey",
                "body",
                "maxConcurrency",
            ],
            &["id", "items", "as", "itemKey", "body"],
        ),
        "wait" => (&["kind", "id", "until", "timeoutSeconds"], &["id", "until"]),
        "repeatUntil" => (
            &["kind", "id", "body", "until", "maxIterations", "carried"],
            &["id", "body", "until", "maxIterations"],
        ),
        "extension" => (
            &["kind", "id", "extension", "version", "payload"],
            &["id", "extension", "version"],
        ),
        _ => (&[], &[]),
    }
}

/// The child nodes of a raw node of `kind`, with their field suffixes, in
/// preorder field order. Only object-shaped children are nodes; anything else
/// is reported as malformed by the kind's field checks.
fn raw_children_of<'v>(kind: &str, object: &'v Map<String, Value>) -> Vec<(String, &'v Value)> {
    let mut out = Vec::new();
    let list = |key: &str, out: &mut Vec<(String, &'v Value)>| {
        if let Some(items) = object.get(key).and_then(Value::as_array) {
            for (i, item) in items.iter().enumerate() {
                out.push((index(key, i), item));
            }
        }
    };
    match kind {
        "sequence" => list("steps", &mut out),
        "parallel" => list("branches", &mut out),
        "condition" => {
            for key in ["whenTrue", "whenFalse"] {
                if let Some(branch) = object.get(key).filter(|b| b.is_object()) {
                    out.push((key.to_string(), branch));
                }
            }
        }
        "forEach" | "repeatUntil" => {
            if let Some(body) = object.get("body").filter(|b| b.is_object()) {
                out.push(("body".to_string(), body));
            }
        }
        _ => {}
    }
    out
}

// ---------------------------------------------------------------------------
// Phase 2: semantics
// ---------------------------------------------------------------------------

/// The value type of an expression, as far as the definition declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ty {
    Any,
    Boolean,
    Number,
    String,
    Array,
    Object,
    Null,
}

impl Ty {
    fn name(self) -> &'static str {
        match self {
            Ty::Any => "any",
            Ty::Boolean => "boolean",
            Ty::Number => "number",
            Ty::String => "string",
            Ty::Array => "array",
            Ty::Object => "object",
            Ty::Null => "null",
        }
    }

    fn of_value(value: &Value) -> Ty {
        match value {
            Value::Null => Ty::Null,
            Value::Bool(_) => Ty::Boolean,
            Value::Number(_) => Ty::Number,
            Value::String(_) => Ty::String,
            Value::Array(_) => Ty::Array,
            Value::Object(_) => Ty::Object,
        }
    }

    fn of_schema(schema: Option<&Value>) -> Ty {
        match schema.and_then(|s| s.get("type")).and_then(Value::as_str) {
            Some("boolean") => Ty::Boolean,
            Some("number" | "integer") => Ty::Number,
            Some("string") => Ty::String,
            Some("array") => Ty::Array,
            Some("object") => Ty::Object,
            Some("null") => Ty::Null,
            _ => Ty::Any,
        }
    }

    /// Whether a value of this type may stand where one of `allowed` is
    /// expected. `Any` is undeclared, so it may stand anywhere.
    fn fits(self, allowed: &[Ty]) -> bool {
        self == Ty::Any || allowed.contains(&self)
    }
}

/// Where an expression is evaluated: before `owner` runs (its inputs, a
/// condition's test, a for-each's items, a repeat's initial carried values),
/// or after `owner`'s body ran (a repeat's `until` and `next`; the
/// definition's output, with no owner).
#[derive(Clone, Copy)]
enum Point {
    Before(usize),
    After(Option<usize>),
}

/// What an expression can see.
#[derive(Clone, Default)]
struct Scope<'v> {
    /// Nodes whose result is guaranteed to exist here.
    visible: BTreeSet<usize>,
    /// Loop variables in scope, innermost last, with the schema of an item.
    loop_vars: Vec<(&'v str, Option<&'v Value>)>,
    /// Carried-value names in scope.
    states: Vec<&'v str>,
}

struct Semantics<'n, 'v> {
    nodes: &'n [NodeEntry<'v>],
    by_id: HashMap<&'v str, usize>,
    input_schema: Option<&'v Value>,
    /// Every loop variable and carried name declared anywhere, to tell an
    /// out-of-scope name from an unknown one.
    all_loop_vars: BTreeSet<&'v str>,
    all_states: BTreeSet<&'v str>,
    /// Waits on concurrently running nodes: (wait index, target index).
    concurrent_waits: Vec<(usize, usize)>,
    diagnostics: Vec<GraphDiagnostic>,
}

fn semantics(raw: &Value, nodes: &[NodeEntry<'_>], diagnostics: &mut Vec<GraphDiagnostic>) {
    if nodes.is_empty() {
        return;
    }
    let mut sem = Semantics {
        nodes,
        by_id: nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect(),
        input_schema: raw.get("inputSchema"),
        all_loop_vars: BTreeSet::new(),
        all_states: BTreeSet::new(),
        concurrent_waits: Vec::new(),
        diagnostics: Vec::new(),
    };
    for node in nodes {
        if node.kind == "forEach" {
            if let Some(name) = node.raw.get("as").and_then(Value::as_str) {
                sem.all_loop_vars.insert(name);
            }
        }
        if node.kind == "repeatUntil" {
            for carried in node.raw.get("carried").and_then(Value::as_array).into_iter().flatten() {
                if let Some(name) = carried.get("name").and_then(Value::as_str) {
                    sem.all_states.insert(name);
                }
            }
        }
    }
    let exports = sem.walk(0, &Scope::default());
    let mut final_scope = Scope::default();
    final_scope.visible.extend(exports);
    if let Some(output) = raw.get("output") {
        sem.expression(output, "output", Point::After(None), &final_scope, None);
    }
    if let Some(predicate) = raw
        .get("policies")
        .and_then(|p| p.get("completion"))
        .and_then(|c| c.get("predicate"))
    {
        let ty = sem.expression(
            predicate,
            "policies.completion.predicate",
            Point::After(None),
            &final_scope,
            None,
        );
        sem.require(
            ty,
            &[Ty::Boolean],
            "policies.completion.predicate",
            None,
            "a completion predicate",
        );
    }
    sem.check_wait_cycles();
    diagnostics.append(&mut sem.diagnostics);
}

impl<'n, 'v> Semantics<'n, 'v> {
    fn report(
        &mut self,
        code: GraphDiagnosticCode,
        field: String,
        node: Option<usize>,
        message: String,
    ) {
        self.diagnostics.push(GraphDiagnostic {
            code,
            field,
            node: node.map(|i| self.nodes[i].id.to_string()),
            message,
        });
    }

    fn require(&mut self, ty: Ty, allowed: &[Ty], field: &str, node: Option<usize>, what: &str) {
        if !ty.fits(allowed) {
            let names: Vec<&str> = allowed.iter().map(|t| t.name()).collect();
            self.report(
                GraphDiagnosticCode::TypeMismatch,
                field.to_string(),
                node,
                format!("{what} must be {}, not {}", names.join(" or "), ty.name()),
            );
        }
    }

    fn field(&self, node: usize, key: &str) -> String {
        join(&self.nodes[node].field, key)
    }

    /// Walk node `i` in `scope`; return the nodes whose results are
    /// guaranteed to exist once `i` completes.
    fn walk(&mut self, i: usize, scope: &Scope<'v>) -> Vec<usize> {
        let nodes = self.nodes;
        let node = &nodes[i];
        let raw = node.raw;
        match node.kind {
            "session" | "script" | "workflow" | "action" | "observe" => {
                self.bindings(i, scope);
                vec![i]
            }
            "extension" => vec![i],
            "wait" => {
                self.wait(i, scope);
                vec![i]
            }
            "sequence" => {
                let mut inner = scope.clone();
                let mut exported = Vec::new();
                for &child in &node.children {
                    let out = self.walk(child, &inner);
                    inner.visible.extend(out.iter().copied());
                    exported.extend(out);
                }
                exported
            }
            "condition" => {
                let field = self.field(i, "test");
                if let Some(test) = raw.get("test") {
                    let ty = self.expression(test, &field, Point::Before(i), scope, Some(i));
                    self.require(ty, &[Ty::Boolean], &field, Some(i), "a condition's test");
                    if test.get("op").and_then(Value::as_str) == Some("literal") {
                        self.report(
                            GraphDiagnosticCode::ConstantTest,
                            field,
                            Some(i),
                            "a constant test makes one branch unreachable".into(),
                        );
                    }
                }
                for &child in &node.children {
                    self.walk(child, scope);
                }
                Vec::new()
            }
            "parallel" => {
                let mut exported = Vec::new();
                for &child in &node.children {
                    exported.extend(self.walk(child, scope));
                }
                let join = raw.get("join");
                let all_or_fail = join.and_then(|j| j.get("mode")).and_then(Value::as_str)
                    == Some("all")
                    && join
                        .and_then(|j| j.get("onFailed"))
                        .and_then(Value::as_str)
                        .unwrap_or("fail")
                        == "fail";
                if all_or_fail { exported } else { Vec::new() }
            }
            "forEach" => {
                let items_field = self.field(i, "items");
                let mut item_schema = None;
                if let Some(items) = raw.get("items") {
                    let ty = self.expression(items, &items_field, Point::Before(i), scope, Some(i));
                    self.require(
                        ty,
                        &[Ty::Array],
                        &items_field,
                        Some(i),
                        "a for-each's items",
                    );
                    item_schema = self.item_schema(items, scope);
                    // The definition is a tree, so every node is reachable
                    // from `body` unless a constant closes the way: a literal
                    // test (above), or a for-each over a literal empty list.
                    if items.get("op").and_then(Value::as_str) == Some("literal")
                        && items.get("value").and_then(Value::as_array).is_some_and(Vec::is_empty)
                    {
                        self.report(
                            GraphDiagnosticCode::ConstantTest,
                            items_field,
                            Some(i),
                            "a for-each over an empty literal list never runs its body".into(),
                        );
                    }
                }
                let mut inner = scope.clone();
                if let Some(name) = raw.get("as").and_then(Value::as_str) {
                    if self.by_id.contains_key(name)
                        || scope.loop_vars.iter().any(|(n, _)| *n == name)
                    {
                        self.report(
                            GraphDiagnosticCode::InvalidIdentifier,
                            self.field(i, "as"),
                            Some(i),
                            format!("loop variable '{name}' shadows a node id or an enclosing loop variable"),
                        );
                    }
                    inner.loop_vars.push((name, item_schema));
                }
                for &child in &node.children {
                    self.walk(child, &inner);
                }
                Vec::new()
            }
            "repeatUntil" => {
                let carried: Vec<&'v Value> = raw
                    .get("carried")
                    .and_then(Value::as_array)
                    .map(|c| c.iter().collect())
                    .unwrap_or_default();
                for (k, value) in carried.iter().enumerate() {
                    let base = index(&self.field(i, "carried"), k);
                    if let Some(name) = value.get("name").and_then(Value::as_str) {
                        if scope.states.contains(&name) {
                            self.report(
                                GraphDiagnosticCode::InvalidIdentifier,
                                join(&base, "name"),
                                Some(i),
                                format!("carried value '{name}' shadows an enclosing loop's carried value"),
                            );
                        }
                    }
                    if let Some(initial) = value.get("initial") {
                        self.expression(
                            initial,
                            &join(&base, "initial"),
                            Point::Before(i),
                            scope,
                            Some(i),
                        );
                    }
                }
                let mut inner = scope.clone();
                for value in &carried {
                    if let Some(name) = value.get("name").and_then(Value::as_str) {
                        inner.states.push(name);
                    }
                }
                let mut exported = Vec::new();
                for &child in &node.children {
                    exported.extend(self.walk(child, &inner));
                }
                let mut after = inner.clone();
                after.visible.extend(exported.iter().copied());
                for (k, value) in carried.iter().enumerate() {
                    if let Some(next) = value.get("next") {
                        let field = join(&index(&self.field(i, "carried"), k), "next");
                        self.expression(next, &field, Point::After(Some(i)), &after, Some(i));
                    }
                }
                let until_field = self.field(i, "until");
                if let Some(until) = raw.get("until") {
                    let ty = self.expression(
                        until,
                        &until_field,
                        Point::After(Some(i)),
                        &after,
                        Some(i),
                    );
                    self.require(
                        ty,
                        &[Ty::Boolean],
                        &until_field,
                        Some(i),
                        "a repeat's until",
                    );
                    if until.get("op").and_then(Value::as_str) == Some("literal") {
                        self.report(
                            GraphDiagnosticCode::ConstantTest,
                            until_field,
                            Some(i),
                            "a constant until either never repeats or can never converge".into(),
                        );
                    }
                }
                exported
            }
            _ => Vec::new(),
        }
    }

    fn bindings(&mut self, i: usize, scope: &Scope<'v>) {
        // A computed session prompt is read where the node's inputs are, and
        // must be a string (`SessionPrompt`).
        if self.nodes[i].kind == "session" {
            if let Some(prompt) = self.nodes[i].raw.get("prompt").filter(|p| p.is_object()) {
                let field = self.field(i, "prompt");
                let ty = self.expression(prompt, &field, Point::Before(i), scope, Some(i));
                self.require(ty, &[Ty::String], &field, Some(i), "a session's prompt");
            }
        }
        let Some(bindings) = self.nodes[i].raw.get("input").and_then(Value::as_object) else {
            return;
        };
        for (name, expression) in bindings {
            let field = join(&self.field(i, "input"), name);
            self.expression(expression, &field, Point::Before(i), scope, Some(i));
        }
    }

    fn wait(&mut self, i: usize, scope: &Scope<'v>) {
        let Some(until) = self.nodes[i].raw.get("until") else {
            return;
        };
        let base = self.field(i, "until");
        match until.get("on").and_then(Value::as_str) {
            Some("deadline") => {
                if let Some(at) = until.get("at") {
                    let field = join(&base, "at");
                    let ty = self.expression(at, &field, Point::Before(i), scope, Some(i));
                    self.require(ty, &[Ty::String], &field, Some(i), "a deadline");
                }
            }
            Some("event") => {
                if let Some(correlation) = until.get("correlation") {
                    let field = join(&base, "correlation");
                    let ty = self.expression(correlation, &field, Point::Before(i), scope, Some(i));
                    self.require(
                        ty,
                        &[Ty::String, Ty::Number],
                        &field,
                        Some(i),
                        "a correlation key",
                    );
                }
            }
            Some("operation") => {
                let field = join(&base, "node");
                let Some(target_id) = until.get("node").and_then(Value::as_str) else {
                    return;
                };
                let Some(&target) = self.by_id.get(target_id) else {
                    self.report(
                        GraphDiagnosticCode::UnknownReference,
                        field,
                        Some(i),
                        format!("there is no node '{target_id}' to wait on"),
                    );
                    return;
                };
                if target == i {
                    self.report(
                        GraphDiagnosticCode::DependencyCycle,
                        field,
                        Some(i),
                        "a wait cannot wait on itself".into(),
                    );
                    return;
                }
                let kind = self.nodes[target].kind;
                if !OPERATION_KINDS.contains(&kind) && kind != "wait" {
                    self.report(
                        GraphDiagnosticCode::UnknownPort,
                        field,
                        Some(i),
                        format!("'{target_id}' is a {kind} node, which has no result to wait on"),
                    );
                    return;
                }
                if scope.visible.contains(&target) {
                    return;
                }
                match self.classify(Point::Before(i), target) {
                    Placement::Concurrent if self.guaranteed_in_branch(target, i) => {
                        self.concurrent_waits.push((i, target));
                    }
                    Placement::After => self.report(
                        GraphDiagnosticCode::DependencyCycle,
                        field,
                        Some(i),
                        format!("'{target_id}' can only run after this wait completes"),
                    ),
                    Placement::Concurrent | Placement::Hidden => self.report(
                        GraphDiagnosticCode::ReferenceOutOfScope,
                        field,
                        Some(i),
                        format!(
                            "'{target_id}' is not guaranteed to run exactly once where this wait can see it"
                        ),
                    ),
                }
            }
            _ => {}
        }
    }

    /// The schema of one item of a for-each's `items`, when they are a
    /// reference whose declared schema is an array with `items`.
    fn item_schema(&self, items: &'v Value, scope: &Scope<'v>) -> Option<&'v Value> {
        if items.get("op").and_then(Value::as_str) != Some("ref") {
            return None;
        }
        let path = items.get("path").and_then(Value::as_str)?;
        let schema = self.root_schema(path, scope)?;
        let segments: Vec<&str> = path.split('.').skip(1).collect();
        let resolved = resolve_port(schema, &segments).ok()??;
        resolved.get("items").filter(|s| s.is_object() || s.is_boolean())
    }

    /// The declared schema a reference's root names, when it is visible and
    /// typed (`input`, a loop variable, or a visible node's result).
    fn root_schema(&self, path: &str, scope: &Scope<'v>) -> Option<&'v Value> {
        let root = path.split('.').next()?;
        if root == "input" {
            return self.input_schema;
        }
        if let Some((_, schema)) = scope.loop_vars.iter().rev().find(|(n, _)| *n == root) {
            return *schema;
        }
        let &target = self.by_id.get(root)?;
        if scope.visible.contains(&target) {
            self.port_schema(target)
        } else {
            None
        }
    }

    /// A node's result schema: an operation's `outputSchema`; a wait on an
    /// operation node, that node's; anything else is undeclared.
    fn port_schema(&self, i: usize) -> Option<&'v Value> {
        let node = &self.nodes[i];
        if OPERATION_KINDS.contains(&node.kind) {
            return node.raw.get("outputSchema");
        }
        if node.kind == "wait" {
            let until = node.raw.get("until")?;
            if until.get("on").and_then(Value::as_str) == Some("operation") {
                let &target = self.by_id.get(until.get("node")?.as_str()?)?;
                if OPERATION_KINDS.contains(&self.nodes[target].kind) {
                    return self.nodes[target].raw.get("outputSchema");
                }
            }
        }
        None
    }

    /// Check `expression` at `field`, evaluated at `point` in `scope`, and
    /// return its type. `node` attributes diagnostics.
    fn expression(
        &mut self,
        raw: &'v Value,
        field: &str,
        point: Point,
        scope: &Scope<'v>,
        node: Option<usize>,
    ) -> Ty {
        let Some(op) = raw.get("op").and_then(Value::as_str) else {
            return Ty::Any;
        };
        let sub = |key: &str| join(field, key);
        match op {
            "literal" => raw.get("value").map_or(Ty::Any, Ty::of_value),
            "ref" | "exists" => {
                let path_field = sub("path");
                let path = raw.get("path").and_then(Value::as_str).unwrap_or_default();
                let ty = self.reference(path, &path_field, point, scope, node, op == "exists");
                if op == "exists" { Ty::Boolean } else { ty }
            }
            "eq" | "ne" => {
                for key in ["left", "right"] {
                    if let Some(operand) = raw.get(key) {
                        self.expression(operand, &sub(key), point, scope, node);
                    }
                }
                Ty::Boolean
            }
            "lt" | "le" | "gt" | "ge" => {
                let mut types = Vec::new();
                for key in ["left", "right"] {
                    if let Some(operand) = raw.get(key) {
                        let ty = self.expression(operand, &sub(key), point, scope, node);
                        self.require(
                            ty,
                            &[Ty::Number, Ty::String],
                            &sub(key),
                            node,
                            "an ordered comparison's operand",
                        );
                        types.push(ty);
                    }
                }
                if let [left, right] = types[..] {
                    if left != Ty::Any
                        && right != Ty::Any
                        && left != right
                        && left.fits(&[Ty::Number, Ty::String])
                        && right.fits(&[Ty::Number, Ty::String])
                    {
                        self.report(
                            GraphDiagnosticCode::TypeMismatch,
                            sub("right"),
                            node,
                            format!("compares a {} with a {}", left.name(), right.name()),
                        );
                    }
                }
                Ty::Boolean
            }
            "and" | "or" => {
                for (k, arg) in
                    raw.get("args").and_then(Value::as_array).into_iter().flatten().enumerate()
                {
                    let arg_field = index(&sub("args"), k);
                    let ty = self.expression(arg, &arg_field, point, scope, node);
                    self.require(ty, &[Ty::Boolean], &arg_field, node, "a logical operand");
                }
                Ty::Boolean
            }
            "not" => {
                if let Some(arg) = raw.get("arg") {
                    let ty = self.expression(arg, &sub("arg"), point, scope, node);
                    self.require(ty, &[Ty::Boolean], &sub("arg"), node, "a logical operand");
                }
                Ty::Boolean
            }
            "length" => {
                if let Some(arg) = raw.get("arg") {
                    let ty = self.expression(arg, &sub("arg"), point, scope, node);
                    self.require(
                        ty,
                        &[Ty::Array, Ty::String, Ty::Object],
                        &sub("arg"),
                        node,
                        "length's operand",
                    );
                }
                Ty::Number
            }
            _ => Ty::Any,
        }
    }

    /// Resolve a reference path and return the type it names.
    fn reference(
        &mut self,
        path: &str,
        field: &str,
        point: Point,
        scope: &Scope<'v>,
        node: Option<usize>,
        exists: bool,
    ) -> Ty {
        let segments: Vec<&str> = path.split('.').collect();
        let root = segments[0];
        let rest = &segments[1..];
        let report_port = |sem: &mut Self, schema: Option<&'v Value>, what: &str| -> Ty {
            let Some(schema) = schema else {
                return Ty::Any;
            };
            match resolve_port(schema, rest) {
                Ok(resolved) => Ty::of_schema(resolved),
                Err(problem) => {
                    sem.report(
                        GraphDiagnosticCode::UnknownPort,
                        field.to_string(),
                        node,
                        format!("{what}: {problem}"),
                    );
                    Ty::Any
                }
            }
        };
        if root == "input" {
            let schema = self.input_schema;
            return report_port(self, schema, "the workflow input");
        }
        if root == "state" {
            let Some(name) = rest.first() else {
                self.report(
                    GraphDiagnosticCode::UnknownReference,
                    field.to_string(),
                    node,
                    "'state' needs a carried value's name".into(),
                );
                return Ty::Any;
            };
            if !scope.states.contains(name) {
                let code = if self.all_states.contains(name) {
                    GraphDiagnosticCode::ReferenceOutOfScope
                } else {
                    GraphDiagnosticCode::UnknownReference
                };
                self.report(
                    code,
                    field.to_string(),
                    node,
                    format!("no enclosing repeat carries '{name}'"),
                );
            }
            return Ty::Any;
        }
        if let Some((_, schema)) = scope.loop_vars.iter().rev().find(|(n, _)| *n == root) {
            let schema = *schema;
            return report_port(self, schema, &format!("loop variable '{root}'"));
        }
        let Some(&target) = self.by_id.get(root) else {
            let code = if self.all_loop_vars.contains(root) {
                GraphDiagnosticCode::ReferenceOutOfScope
            } else {
                GraphDiagnosticCode::UnknownReference
            };
            self.report(
                code,
                field.to_string(),
                node,
                format!("'{root}' names no input, state, loop variable or node in scope"),
            );
            return Ty::Any;
        };
        let kind = self.nodes[target].kind;
        if !OPERATION_KINDS.contains(&kind) && kind != "wait" && kind != "extension" {
            self.report(
                GraphDiagnosticCode::UnknownPort,
                field.to_string(),
                node,
                format!(
                    "'{root}' is a {kind} node, which has no result; reference a node inside it"
                ),
            );
            return Ty::Any;
        }
        if exists && kind == "observe" {
            self.report(
                GraphDiagnosticCode::UnknownCoerced,
                field.to_string(),
                node,
                format!(
                    "exists() over observation '{root}' would read an unknown observation as false; \
                     test the observation's declared result instead"
                ),
            );
        }
        if !scope.visible.contains(&target) {
            let (code, message) = match self.classify(point, target) {
                Placement::After => (
                    GraphDiagnosticCode::DependencyCycle,
                    format!("'{root}' can only run after the point that reads it"),
                ),
                Placement::Concurrent => (
                    GraphDiagnosticCode::ReferenceOutOfScope,
                    format!("'{root}' runs concurrently with the point that reads it; join first"),
                ),
                Placement::Hidden => (
                    GraphDiagnosticCode::ReferenceOutOfScope,
                    format!("'{root}' is not guaranteed to have a result where it is read"),
                ),
            };
            self.report(code, field.to_string(), node, message);
            return Ty::Any;
        }
        let schema = self.port_schema(target);
        report_port(self, schema, &format!("node '{root}'"))
    }

    fn ancestors(&self, i: usize) -> Vec<usize> {
        let mut chain = vec![i];
        let mut cursor = self.nodes[i].parent;
        while let Some(parent) = cursor {
            chain.push(parent);
            cursor = self.nodes[parent].parent;
        }
        chain.reverse();
        chain
    }

    /// Where `target` sits relative to `point`, given that it is not visible
    /// there.
    fn classify(&self, point: Point, target: usize) -> Placement {
        let target_chain = self.ancestors(target);
        let (owner, before) = match point {
            Point::Before(owner) => (owner, true),
            Point::After(Some(owner)) => (owner, false),
            Point::After(None) => return Placement::Hidden,
        };
        if target_chain.contains(&owner) {
            // Inside the owner: a value its own evaluation must produce first
            // when read before it runs; merely not guaranteed when read after
            // its body ran.
            return if before {
                Placement::After
            } else {
                Placement::Hidden
            };
        }
        let owner_chain = self.ancestors(owner);
        let common =
            owner_chain.iter().zip(target_chain.iter()).take_while(|(a, b)| a == b).count();
        // `common >= 1` (both descend from the body) and neither chain is a
        // prefix of the other here: the owner is not inside the target
        // (control targets are refused earlier, leaves have no children), and
        // the target is not inside the owner (handled above).
        if common == 0 || common >= owner_chain.len() || common >= target_chain.len() {
            return Placement::Hidden;
        }
        let lca = owner_chain[common - 1];
        let owner_slot = self.nodes[owner_chain[common]].slot;
        let target_slot = self.nodes[target_chain[common]].slot;
        match self.nodes[lca].kind {
            "sequence" if target_slot > owner_slot => Placement::After,
            "parallel" => Placement::Concurrent,
            _ => Placement::Hidden,
        }
    }

    /// Whether `target` runs exactly once inside its parallel branch: every
    /// container between the branch and it is a sequence, or a parallel that
    /// joins all branches and fails on a failed one.
    fn guaranteed_in_branch(&self, target: usize, wait: usize) -> bool {
        let wait_chain = self.ancestors(wait);
        let mut cursor = self.nodes[target].parent;
        while let Some(container) = cursor {
            if wait_chain.contains(&container) {
                return true;
            }
            let node = &self.nodes[container];
            let ok = match node.kind {
                "sequence" => true,
                "parallel" => {
                    let join = node.raw.get("join");
                    join.and_then(|j| j.get("mode")).and_then(Value::as_str) == Some("all")
                        && join
                            .and_then(|j| j.get("onFailed"))
                            .and_then(Value::as_str)
                            .unwrap_or("fail")
                            == "fail"
                }
                _ => false,
            };
            if !ok {
                return false;
            }
            cursor = node.parent;
        }
        true
    }

    /// Waits on concurrently running nodes add "completes after" edges
    /// between branches; a set of them that closes a loop with the branches'
    /// own order deadlocks. Each wait whose edge lies on such a loop is a
    /// dependency cycle.
    fn check_wait_cycles(&mut self) {
        if self.concurrent_waits.is_empty() {
            return;
        }
        let count = self.nodes.len();
        // Event graph: 2i = node i starts, 2i+1 = node i completes.
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); count * 2];
        for (i, node) in self.nodes.iter().enumerate() {
            if node.children.is_empty() {
                edges[2 * i].push(2 * i + 1);
            }
            for &child in &node.children {
                edges[2 * i].push(2 * child);
                edges[2 * child + 1].push(2 * i + 1);
            }
            if node.kind == "sequence" {
                for pair in node.children.windows(2) {
                    edges[2 * pair[0] + 1].push(2 * pair[1]);
                }
            }
        }
        for &(wait, target) in &self.concurrent_waits {
            edges[2 * target + 1].push(2 * wait + 1);
        }
        let waits = self.concurrent_waits.clone();
        for (wait, target) in waits {
            // The edge target-completes → wait-completes closes a loop when
            // the wait's completion already reaches the target's.
            if reaches(&edges, 2 * wait + 1, 2 * target + 1) {
                let field = join(&self.field(wait, "until"), "node");
                let target_id = self.nodes[target].id;
                self.report(
                    GraphDiagnosticCode::DependencyCycle,
                    field,
                    Some(wait),
                    format!("waiting on '{target_id}' closes a cycle of waits across branches"),
                );
            }
        }
    }
}

/// Where a non-visible node sits relative to the point that reads it.
enum Placement {
    /// It can only run after that point: reading it is a cycle.
    After,
    /// It runs in a concurrent branch.
    Concurrent,
    /// It exists but has no guaranteed single result there (a conditional
    /// branch, a for-each or repeat body, a partially joined branch).
    Hidden,
}

fn reaches(edges: &[Vec<usize>], from: usize, to: usize) -> bool {
    let mut seen = vec![false; edges.len()];
    let mut stack = vec![from];
    while let Some(at) = stack.pop() {
        if at == to {
            return true;
        }
        if std::mem::replace(&mut seen[at], true) {
            continue;
        }
        stack.extend(edges[at].iter().copied());
    }
    false
}

/// Follow `segments` into `schema`. `Ok(None)` is an undeclared (untyped)
/// value; `Err` says which segment the schema does not declare.
///
/// The declared properties of an object ARE its port: a segment outside
/// `properties` is an error unless the schema explicitly admits other
/// properties (`additionalProperties` true or a schema).
fn resolve_port<'v>(schema: &'v Value, segments: &[&str]) -> Result<Option<&'v Value>, String> {
    let mut current = Some(schema);
    for (k, segment) in segments.iter().enumerate() {
        let Some(node) = current else {
            return Ok(None);
        };
        let Some(object) = node.as_object() else {
            if node == &Value::Bool(false) {
                return Err("the schema admits no value".into());
            }
            return Ok(None);
        };
        let declared_type = object.get("type").and_then(Value::as_str);
        if let Some(scalar @ ("string" | "number" | "integer" | "boolean" | "null")) = declared_type
        {
            return Err(format!(
                "'{}' is a {scalar}; it has no field '{segment}'",
                display_prefix(segments, k)
            ));
        }
        if declared_type == Some("array") {
            if segment.chars().all(|c| c.is_ascii_digit()) {
                current = object.get("items");
                continue;
            }
            return Err(format!(
                "'{}' is an array; index it with a number, not '{segment}'",
                display_prefix(segments, k)
            ));
        }
        match object.get("properties").and_then(Value::as_object) {
            Some(properties) => {
                if let Some(property) = properties.get(*segment) {
                    current = Some(property);
                    continue;
                }
                match object.get("additionalProperties") {
                    None | Some(Value::Bool(false)) => {
                        return Err(format!(
                            "field '{segment}' is not declared by the schema of '{}'",
                            display_prefix(segments, k)
                        ));
                    }
                    Some(Value::Bool(true)) => current = None,
                    Some(additional) => current = Some(additional),
                }
            }
            None => match object.get("additionalProperties") {
                Some(additional @ Value::Object(_)) => current = Some(additional),
                _ => current = None,
            },
        }
    }
    Ok(current)
}

fn display_prefix(segments: &[&str], k: usize) -> String {
    if k == 0 {
        "the result".to_string()
    } else {
        segments[..k].join(".")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn codes(diagnostics: &[GraphDiagnostic]) -> Vec<(&str, &str, Option<&str>)> {
        diagnostics
            .iter()
            .map(|d| (d.code.as_str(), d.field.as_str(), d.node.as_deref()))
            .collect()
    }

    fn minimal(body: Value) -> Value {
        json!({"id": "w", "schemaVersion": 1, "body": body})
    }

    #[test]
    fn every_code_has_a_distinct_spelling_and_a_contract_mapping() {
        let spellings: BTreeSet<&str> =
            GraphDiagnosticCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(spellings.len(), GraphDiagnosticCode::ALL.len());
        for code in GraphDiagnosticCode::ALL {
            let wire = serde_json::to_value(code).unwrap();
            assert_eq!(wire, json!(code.as_str()));
            let _ = code.contract_error_code();
        }
    }

    #[test]
    fn the_server_schema_compiler_refuses_what_the_shape_check_admits() {
        // The SDKs (and the default context) check only that a schema is
        // schema-shaped; a consumer that owns a dialect compiles it too.
        let raw = minimal(json!({
            "kind": "session", "id": "s", "role": "reviewer", "prompt": "p",
            "outputSchema": {"type": "strnig"}
        }));
        assert!(validate_workflow_definition(&raw, &GraphValidationContext::default()).is_empty());
        let compile = |schema: &Value| -> Result<(), String> {
            match schema.get("type").and_then(Value::as_str) {
                Some("strnig") => Err("unknown type".into()),
                _ => Ok(()),
            }
        };
        let ctx = GraphValidationContext {
            schema_check: Some(&compile),
            ..GraphValidationContext::default()
        };
        assert_eq!(
            codes(&validate_workflow_definition(&raw, &ctx)),
            vec![("schema_invalid", "body.outputSchema", Some("s"))]
        );
    }

    #[test]
    fn canonical_version_requirements_are_what_semver_prints() {
        for req in [
            "*",
            "^1",
            "^1.2",
            "^1.2.3",
            ">=1.0, <2.0",
            "~1.2.3",
            "=1.0.0",
            ">0",
            "<=10.20.30",
        ] {
            assert!(is_canonical_version_req(req), "{req}");
            assert_eq!(semver::VersionReq::parse(req).unwrap().to_string(), req);
        }
        for req in [
            "1.2.3",
            ">= 1.0",
            "^01.2",
            "1.x",
            "",
            "^1.2.3-pre",
            ">=1.0,<2.0",
        ] {
            assert!(!is_canonical_version_req(req), "{req}");
        }
    }

    #[test]
    fn a_deep_definition_is_refused_at_the_first_node_past_the_limit_without_recursing() {
        let mut body =
            json!({"kind": "wait", "id": "leaf", "until": {"on": "event", "event": "e"}});
        for depth in 0..40 {
            body = json!({"kind": "sequence", "id": format!("s{depth}"), "steps": [body]});
        }
        let diagnostics =
            validate_workflow_definition(&minimal(body), &GraphValidationContext::default());
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].code, GraphDiagnosticCode::LimitExceeded);
        assert_eq!(diagnostics[0].node.as_deref(), Some("s7"));
    }

    #[test]
    fn integral_floats_are_integers_and_unsafe_integers_are_refused() {
        // Parsed from text, as the server receives a definition: `5.0` and
        // `1.0` are the integers they denote (JavaScript reads them so), and
        // the typed contract reads them as counts.
        let raw: Value = serde_json::from_str(
            r#"{"id": "w", "schemaVersion": 1.0, "body": {"kind": "repeatUntil", "id": "r",
                "maxIterations": 5.0, "until": {"op": "ref", "path": "o.ok"},
                "body": {"kind": "observe", "id": "o", "observation": "ci.status",
                         "outputSchema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}}}}"#,
        )
        .unwrap();
        let compiled =
            compile_workflow_definition(&raw, &GraphValidationContext::default()).unwrap();
        assert!(
            compiled.canonical_json.contains(r#""maxIterations":5,"#),
            "{}",
            compiled.canonical_json
        );
        assert!(compiled.canonical_json.ends_with(r#""schemaVersion":1}"#));
        // One past 2^53 - 1, as u64 and as a negative i64: refused, and the
        // only diagnostics (the unknown field is not reported).
        let raw: Value = serde_json::from_str(
            r#"{"id": "w", "schemaVersion": 1, "zz": 1, "body": {"kind": "extension", "id": "x",
                "extension": "acme.x", "version": "1",
                "payload": [9007199254740992, -9007199254740992, 9007199254740991, -9007199254740991]}}"#,
        )
        .unwrap();
        assert_eq!(
            codes(&validate_workflow_definition(
                &raw,
                &GraphValidationContext::default()
            )),
            vec![
                ("malformed", "body.payload[0]", Some("x")),
                ("malformed", "body.payload[1]", Some("x")),
            ]
        );
    }

    #[test]
    fn a_number_beyond_a_double_never_reaches_the_validator() {
        // serde_json refuses to parse a literal that overflows a double, so a
        // request carrying one is refused before validation; the SDKs' readers
        // turn it into an infinity, which their validators refuse as
        // `malformed` (the shared fixtures cannot carry it: no Rust reader
        // parses the file).
        assert!(serde_json::from_str::<Value>(r#"{"x": 1e400}"#).is_err());
        assert!(serde_json::from_str::<Value>(r#"{"x": NaN}"#).is_err());
    }

    #[test]
    fn the_number_walk_is_iterative() {
        // Far deeper than the node limit and serde_json's own parse limit:
        // the walk must not recurse (the structural pass stops at the limit).
        // Built by hand: `json!` would re-serialize (recursively) each level.
        let mut payload = json!(1.5);
        for _ in 0..10_000 {
            payload = Value::Array(vec![payload]);
        }
        let mut raw = minimal(
            json!({"kind": "extension", "id": "x", "extension": "acme.x",
                                     "version": "1"}),
        );
        raw["body"]["payload"] = payload;
        assert!(validate_workflow_definition(&raw, &GraphValidationContext::default()).is_empty());
        // `Value`'s own drop is recursive; take the deep tree apart level by level.
        let mut current = raw["body"]["payload"].take();
        while let Value::Array(mut items) = current {
            current = items.pop().unwrap_or(Value::Null);
        }
    }

    #[test]
    fn diagnostics_become_one_typed_contract_error() {
        let raw = json!({"id": "w", "schemaVersion": 2, "body": {}});
        let diagnostics = validate_workflow_definition(&raw, &GraphValidationContext::default());
        let error = diagnostics_error(&diagnostics);
        assert_eq!(error.error, ContractErrorCode::UnsupportedContractVersion);
        assert_eq!(error.context.field.as_deref(), Some("schemaVersion"));
        assert_eq!(error.context.supported, vec!["1".to_string()]);
        assert_eq!(error.context.violations.len(), 1);
    }

    #[test]
    fn preorder_nodes_and_children_follow_field_order() {
        let definition: WorkflowDefinition = serde_json::from_value(minimal(json!({
            "kind": "sequence", "id": "a", "steps": [
                {"kind": "condition", "id": "b", "test": {"op": "literal", "value": true},
                 "whenTrue": {"kind": "extension", "id": "c", "extension": "x", "version": "1"},
                 "whenFalse": {"kind": "extension", "id": "d", "extension": "x", "version": "1"}},
                {"kind": "extension", "id": "e", "extension": "x", "version": "1"}
            ]
        })))
        .unwrap();
        let ids: Vec<&str> = definition.nodes().iter().map(|n| n.id()).collect();
        assert_eq!(ids, ["a", "b", "c", "d", "e"]);
        assert_eq!(definition.body.kind(), "sequence");
    }
}
