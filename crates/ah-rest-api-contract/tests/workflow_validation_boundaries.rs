// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Boundaries of workflow-graph and operation validation that the shared
//! golden fixtures (`tests/fixtures/workflow-graphs/`, run by
//! `workflow_graph_fixtures.rs`) do not reach:
//!
//! - `specs/Graph-Workflows.md` §"Graph validation", phase 1 ("Structure"),
//!   identifiers: an operation node's input-binding name is
//!   `[A-Za-z_][A-Za-z0-9_-]*` (`GraphDiagnosticCode::InvalidIdentifier`; the
//!   SDK ports check the same alphabet, `BINDING_NAME` in
//!   `js-libs/sdk/src/workflow-graph.ts` and `_BINDING_NAME` in
//!   `agent_harbor/workflow_graph.py`).
//! - The same phase, assets: a listed asset's path is at most
//!   `MAX_ASSET_PATH_LEN` (512) bytes of UTF-8 (`asset_invalid`; both SDK
//!   ports count UTF-8 bytes too).
//! - §"Shared operation API": a `script` operation's pinned asset
//!   (`ScriptAsset::verify`) is refused at `asset.path` when its path is
//!   longer, whatever its bytes.
//!
//! No test doubles: the validators are pure, and each test hands them the
//! document a client would send.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use ah_rest_api_contract::workflow::{
    ContractErrorCode, MAX_ASSET_PATH_LEN, ScriptAsset, ScriptInterpreter, bytes_digest,
    validate_asset_path,
};
use ah_rest_api_contract::workflow_graph::{
    GraphDiagnostic, GraphValidationContext, validate_workflow_definition,
};
use serde_json::{Value, json};

/// One log per test; its path and size are printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-gw3-boundaries-{name}-{}.log",
            std::process::id()
        ));
        let file = fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// `(code, field, node)` of each diagnostic, in the validator's order (sorted
/// by field, then code), as `workflow_graph_fixtures.rs` compares them.
fn triples(diagnostics: &[GraphDiagnostic]) -> Vec<(&'static str, &str, Option<&str>)> {
    diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.field.as_str(), d.node.as_deref()))
        .collect()
}

/// A definition whose body is one `session` node binding `input`.
fn session_with_input(input: Value) -> Value {
    json!({
        "id": "w",
        "schemaVersion": 1,
        "body": {
            "kind": "session",
            "id": "s",
            "role": "reviewer",
            "prompt": "Review.",
            "input": input
        }
    })
}

/// Kills `workflow_graph.rs`: `replace == with != in is_binding_name`.
///
/// §"Graph validation", phase 1, identifiers: an input-binding name is
/// `[A-Za-z_][A-Za-z0-9_-]*`, so after its first character a hyphen is as
/// good as a letter, a digit or an underscore, while a leading hyphen, a dot
/// or a space is `invalid_identifier` at the binding's own field, attributed
/// to the node that binds it.
#[test]
fn binding_names_take_hyphens_after_the_first_character_and_no_other_punctuation() {
    let mut log = TestLog::new("binding-names");
    let ctx = GraphValidationContext::default();

    let accepted = session_with_input(json!({
        "pull-request": {"op": "literal", "value": 7},
        "_base-ref": {"op": "literal", "value": "main"}
    }));
    let diagnostics = validate_workflow_definition(&accepted, &ctx);
    log.record(format!("accepted: {diagnostics:#?}"));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let refused = session_with_input(json!({
        "-lead": {"op": "literal", "value": 1},
        "base ref": {"op": "literal", "value": "main"},
        "pull.request": {"op": "literal", "value": 7}
    }));
    let diagnostics = validate_workflow_definition(&refused, &ctx);
    log.record(format!("refused: {diagnostics:#?}"));
    let expected: Vec<(&str, &str, Option<&str>)> = vec![
        ("invalid_identifier", "body.input.-lead", Some("s")),
        ("invalid_identifier", "body.input.base ref", Some("s")),
        ("invalid_identifier", "body.input.pull.request", Some("s")),
    ];
    assert_eq!(triples(&diagnostics), expected, "{diagnostics:?}");
}

/// Kills `workflow.rs`: `replace || with && in validate_asset_path` (which
/// drops the length limit for any non-empty path).
///
/// §"Graph validation", phase 1, assets: a listed asset's path is at most 512
/// BYTES of UTF-8. A path of exactly 512 bytes is accepted; one byte more is
/// `asset_invalid` at that asset's `path`, as is a path of 257 two-byte
/// characters (514 bytes), which is short in characters.
#[test]
fn a_listed_asset_path_is_at_most_512_bytes_of_utf8() {
    let mut log = TestLog::new("graph-asset-path-bytes");
    let digest = format!("sha256:{}", "0".repeat(64));
    let at_limit = "a".repeat(MAX_ASSET_PATH_LEN);
    let one_over = "a".repeat(MAX_ASSET_PATH_LEN + 1);
    // U+00E9 is two bytes of UTF-8: 257 characters, 514 bytes.
    let wide = "\u{e9}".repeat(MAX_ASSET_PATH_LEN / 2 + 1);
    assert_eq!(wide.len(), MAX_ASSET_PATH_LEN + 2);
    let raw = json!({
        "id": "w",
        "schemaVersion": 1,
        "assets": [
            {"path": at_limit, "digest": digest},
            {"path": one_over, "digest": digest},
            {"path": wide, "digest": digest}
        ],
        "body": {"kind": "extension", "id": "x", "extension": "acme.x", "version": "1"}
    });

    let diagnostics = validate_workflow_definition(&raw, &GraphValidationContext::default());
    log.record(format!("{diagnostics:#?}"));
    let expected: Vec<(&str, &str, Option<&str>)> = vec![
        ("asset_invalid", "assets[1].path", None),
        ("asset_invalid", "assets[2].path", None),
    ];
    assert_eq!(triples(&diagnostics), expected, "{diagnostics:?}");
}

/// Kills `workflow.rs`: `replace || with && in validate_asset_path`, through
/// the operations contract.
///
/// §"Shared operation API": a `script` operation pins its asset by carrying
/// its bytes, and `ScriptAsset::verify` refuses an asset whose path is not a
/// plain relative path of at most `MAX_ASSET_PATH_LEN` bytes — as
/// `invalid_operation` at `asset.path`, even though the bytes match their
/// digest. `validate_asset_path` reports the field its caller names.
#[test]
fn a_script_operation_refuses_an_asset_path_over_512_bytes() {
    let mut log = TestLog::new("script-asset-path-bytes");
    let content = "console.log('ok');\n";
    let pinned = |path: &str| ScriptAsset {
        path: path.to_string(),
        digest: bytes_digest(content.as_bytes()),
        interpreter: ScriptInterpreter::Node,
        content: content.to_string(),
    };
    // `scripts/<name>.mjs`, padded to exactly the limit and to one byte more.
    let frame = "scripts/.mjs".len();
    let at_limit = format!("scripts/{}.mjs", "a".repeat(MAX_ASSET_PATH_LEN - frame));
    let one_over = format!("scripts/{}.mjs", "a".repeat(MAX_ASSET_PATH_LEN + 1 - frame));
    assert_eq!(
        (at_limit.len(), one_over.len()),
        (MAX_ASSET_PATH_LEN, MAX_ASSET_PATH_LEN + 1)
    );

    let accepted = pinned(at_limit.as_str()).verify();
    log.record(format!("{} bytes: {accepted:?}", at_limit.len()));
    assert!(accepted.is_ok(), "{accepted:?}");

    let refused = pinned(one_over.as_str()).verify();
    log.record(format!("{} bytes: {refused:?}", one_over.len()));
    let error = refused.expect_err("an asset path one byte over the limit is refused");
    assert_eq!(error.error, ContractErrorCode::InvalidOperation, "{error}");
    assert_eq!(
        error.context.field.as_deref(),
        Some("asset.path"),
        "{error}"
    );

    let error = validate_asset_path("assets[3].path", &one_over)
        .expect_err("the bare path check refuses it too");
    log.record(format!("validate_asset_path: {error:?}"));
    assert_eq!(error.error, ContractErrorCode::InvalidOperation, "{error}");
    assert_eq!(
        error.context.field.as_deref(),
        Some("assets[3].path"),
        "{error}"
    );
}
