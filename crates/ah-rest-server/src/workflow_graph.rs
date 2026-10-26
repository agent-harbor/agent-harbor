// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's validation of workflow-graph definitions —
//! `specs/Graph-Workflows.md` §"Graph validation", milestone GW3.
//!
//! The rules live in the contract crate
//! ([`ah_rest_api_contract::workflow_graph`]), shared with the SDK ports by
//! golden fixtures. What this module adds is what only the server can supply:
//!
//! - **the dialect** — every declared `inputSchema`/`outputSchema` is compiled
//!   by [`crate::output_schema::compile`], the compiler the operation
//!   boundaries validate inputs and results with, so a definition the server
//!   accepts never carries a schema its operations would later refuse
//!   (`schema_invalid`);
//! - **the contract** it advertises under `GET /sdk` → `contracts.workflowGraph`;
//! - **the limits** it advertises as `limits.graphNodes`/`limits.graphDepth`
//!   ([`crate::task_graph::MAX_GRAPH_NODES`], [`crate::task_graph::MAX_GRAPH_DEPTH`]).
//!
//! Graph lowering and execution (GW4) and the registry's validate/publish
//! routes (GW7) admit definitions only through [`compile_definition`].

use std::collections::BTreeMap;

use ah_rest_api_contract::workflow::{ContractError, sdk_contracts};
use ah_rest_api_contract::workflow_graph::{
    CompiledDefinition, GraphDiagnostic, GraphLimits, GraphValidationContext,
    compile_workflow_definition, diagnostics_error, validate_workflow_definition,
    validate_workflow_layout,
};
use serde_json::Value;

use crate::task_graph::{MAX_GRAPH_DEPTH, MAX_GRAPH_NODES};

/// Compile a declared schema with the server's dialect.
fn compile_schema(schema: &Value) -> Result<(), String> {
    crate::output_schema::compile(schema).map(|_| ())
}

/// The context this server validates definitions in: its advertised
/// workflow-graph contract and limits, its schema compiler, and the asset
/// bundle when the caller has one.
pub fn server_context(assets: Option<&BTreeMap<String, Vec<u8>>>) -> GraphValidationContext<'_> {
    GraphValidationContext {
        // The graph contract does not depend on which operation kinds this
        // deployment executes; that is checked when a graph is lowered.
        contract: sdk_contracts(&[]).workflow_graph,
        limits: GraphLimits {
            nodes: MAX_GRAPH_NODES,
            depth: MAX_GRAPH_DEPTH,
        },
        assets,
        schema_check: Some(&compile_schema),
    }
}

/// Every problem with a raw definition, as this server sees it; empty when it
/// is valid.
pub fn validate_definition(
    raw: &Value,
    assets: Option<&BTreeMap<String, Vec<u8>>>,
) -> Vec<GraphDiagnostic> {
    validate_workflow_definition(raw, &server_context(assets))
}

/// Validate a raw definition and return it typed, with its canonical JSON and
/// digest, or the typed refusal ([`diagnostics_error`]) carrying every
/// diagnostic.
pub fn compile_definition(
    raw: &Value,
    assets: Option<&BTreeMap<String, Vec<u8>>>,
) -> Result<CompiledDefinition, ContractError> {
    compile_workflow_definition(raw, &server_context(assets))
        .map_err(|diagnostics| diagnostics_error(&diagnostics))
}

/// Every problem with a layout of a (valid) definition.
pub fn validate_layout(definition: &Value, layout: &Value) -> Vec<GraphDiagnostic> {
    validate_workflow_layout(definition, layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::workflow::ContractErrorCode;
    use ah_rest_api_contract::workflow_graph::GraphDiagnosticCode;
    use serde_json::json;

    fn session_with_schema(schema: Value) -> Value {
        json!({"id": "w", "schemaVersion": 1, "body": {
            "kind": "session", "id": "s", "role": "reviewer", "prompt": "p", "outputSchema": schema
        }})
    }

    #[test]
    fn the_server_compiles_declared_schemas_in_its_own_dialect() {
        let diagnostics =
            validate_definition(&session_with_schema(json!({"type": "strnig"})), None);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].code, GraphDiagnosticCode::SchemaInvalid);
        assert_eq!(diagnostics[0].field, "body.outputSchema");
        assert_eq!(diagnostics[0].node.as_deref(), Some("s"));
        assert!(
            validate_definition(&session_with_schema(json!({"type": "string"})), None).is_empty()
        );
    }

    #[test]
    fn the_server_holds_definitions_to_its_advertised_limits() {
        let steps: Vec<Value> = (0..MAX_GRAPH_NODES)
            .map(|i| json!({"kind": "extension", "id": format!("x{i}"), "extension": "acme.x", "version": "1"}))
            .collect();
        let raw = json!({"id": "w", "schemaVersion": 1, "body": {"kind": "sequence", "id": "s", "steps": steps}});
        let error = compile_definition(&raw, None).unwrap_err();
        assert_eq!(error.error, ContractErrorCode::PolicyViolation);
        assert_eq!(error.context.field.as_deref(), Some("body"));
    }

    #[test]
    fn a_valid_definition_compiles_to_its_canonical_identity() {
        let raw = session_with_schema(json!({"type": "object"}));
        let compiled = compile_definition(&raw, None).unwrap();
        assert_eq!(compiled.digest, compiled.definition.digest().unwrap());
        assert!(compiled.canonical_json.contains("\"policies\":{\"resources\":{}}"));
        assert!(validate_layout(&raw, &json!({"nodes": {"s": {"x": 1, "y": 2}}})).is_empty());
    }
}
