// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The profiles one scope defines (`catalog.rs`).

use ah_execution_profiles::ExecutionProfileCatalog;
use ah_rest_api_contract::DiagnosticCode;
use config_core::Scope;
use serde_json::json;

use crate::support::{layer, loaded};

/// Every profile the scope's layers define is named once and sorted, however
/// many layers contribute to it, and an unknown name is refused with that
/// list ("an unknown name is an `unknown-profile` diagnostic listing the
/// profiles that resolve here").
///
/// Kills `catalog.rs` `ExecutionProfileCatalog::names` → `vec![]` and →
/// `vec!["xyzzy".into()]`.
#[test]
fn test_catalog_lists_each_defined_profile_once_sorted() {
    let catalog = ExecutionProfileCatalog::from_config(&loaded(&[
        layer(
            Scope::DbOrg,
            json!({
                "triage": { "capabilities": ["issues.read"] },
                "build": { "capabilities": ["issues.read"] },
            }),
        ),
        layer(
            Scope::DbTeam,
            json!({ "triage": { "capabilities": ["issues.read"] } }),
        ),
    ]));
    assert_eq!(
        catalog.names(),
        vec!["build".to_string(), "triage".to_string()]
    );
    let unknown = catalog.resolve("deploy").expect_err("deploy is not defined");
    assert_eq!(unknown.code, DiagnosticCode::UnknownProfile);
    assert!(
        unknown.message.ends_with("; defined: build, triage"),
        "{}",
        unknown.message
    );
    // Negative control: a scope that defines nothing names nothing.
    let empty = ExecutionProfileCatalog::default();
    assert!(empty.names().is_empty());
    let unknown = empty.resolve("deploy").expect_err("nothing is defined");
    assert!(!unknown.message.contains("defined:"), "{}", unknown.message);
}
