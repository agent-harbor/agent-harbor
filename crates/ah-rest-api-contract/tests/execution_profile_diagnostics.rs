// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The field-level diagnostics of an execution-profile preview
//! (`specs/Execution-Profiles.md` § "API and WebUI",
//! `specs/REST-Service/API.md` § "Execution Profiles"). A diagnostic's `code`
//! is one of a set of stable kebab-case codes; `DiagnosticCode::as_str` is
//! that wire spelling, which the CLI prints after the message
//! (`<field>: <message> (<code>)`), so the printed code must be the one a
//! client receives in JSON. A warning never blocks a launch; an error does.
//!
//! No test doubles: diagnostics are plain data.

use ah_rest_api_contract::{DiagnosticCode, DiagnosticSeverity, FieldDiagnostic};

/// Every code's wire spelling.
const SPELLINGS: [&str; 32] = [
    "schema-violation",
    "unknown-capability",
    "invalid-value",
    "exclusive-fields",
    "ambiguous-field",
    "unknown-profile",
    "unknown-revision",
    "unknown-sandbox-profile",
    "unknown-workspace",
    "budget-unit-mismatch",
    "network-narrowed-to-none",
    "widens-parent",
    "exceeds-parent-budget",
    "exceeds-parent-runtime",
    "credential-not-interchangeable",
    "refused-for-tenant",
    "closure-unavailable",
    "closure-outside-grant",
    "untrusted-layer",
    "credential-not-released",
    "grant-revoked",
    "not-authorized",
    "disjoint-repository-llm-policy",
    "binding-budget-exhausted",
    "contraction-declined",
    "contraction-cuts-dependency",
    "unknown-starting-point",
    "session-accounts-undetermined",
    "reported-accounts-not-held",
    "named-starting-point-conflicts-with-starting-point",
    "session-history-undetermined",
    "named-starting-point-sub-sessions-unsupported",
];

#[test]
fn every_diagnostic_code_names_itself_by_its_wire_spelling() {
    for spelling in SPELLINGS {
        let code: DiagnosticCode =
            serde_json::from_value(serde_json::Value::String(spelling.to_string()))
                .unwrap_or_else(|error| panic!("{spelling} is a diagnostic code: {error}"));
        assert_eq!(code.as_str(), spelling);
        assert_eq!(
            serde_json::to_value(code).expect("a code serializes"),
            serde_json::Value::String(spelling.to_string())
        );
    }
}

#[test]
fn a_printed_diagnostic_ends_with_its_wire_code() {
    let diagnostic = FieldDiagnostic::error(
        "executor.required-hosts",
        DiagnosticCode::NetworkNarrowedToNone,
        "the profile's network layers leave no host",
        Vec::new(),
    );
    assert_eq!(
        diagnostic.to_string(),
        "executor.required-hosts: the profile's network layers leave no host \
         (network-narrowed-to-none)"
    );
}

#[test]
fn a_warning_does_not_block_a_launch_and_an_error_does() {
    let warning = FieldDiagnostic::warning(
        "repositories",
        DiagnosticCode::AmbiguousField,
        "two layers set it",
        Vec::new(),
    );
    assert_eq!(warning.severity, DiagnosticSeverity::Warning);
    assert!(!warning.is_error());
    assert_eq!(warning.code, DiagnosticCode::AmbiguousField);
    assert_eq!(warning.field, "repositories");

    let error = FieldDiagnostic::error(
        "repositories",
        DiagnosticCode::UnknownProfile,
        "no such profile",
        Vec::new(),
    );
    assert_eq!(error.severity, DiagnosticSeverity::Error);
    assert!(error.is_error());
}
