// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared golden fixtures of workflow-graph validation
//! (`tests/fixtures/workflow-graphs/*.json`), run against the canonical
//! validator — `specs/Graph-Workflows.md` §"Graph validation", milestone GW3.
//!
//! The same files are run by the TypeScript SDK (`js-libs/sdk/tests/workflow-graph.test.ts`)
//! and the Python SDK (`python-libs/agent-harbor-sdk/tests/test_workflow_graph.py`),
//! so all three implementations must give each document the same diagnostics
//! (code, field, node), the same canonical JSON and the same digest. A fixture
//! is `{description, definition | definitionText, layout? | layoutText?,
//! context?, expect}`:
//!
//! - `definitionText` / `layoutText` carry the document as JSON TEXT, parsed
//!   by each implementation's own JSON reader, for documents whose number
//!   tokens matter (`12.0`, `-0`, `1E2`, `8.1499e-21`): re-serializing a
//!   parsed fixture would rewrite them, and the point is how each language
//!   reads them.
//! - `context` narrows the negotiated contract (`schemaVersions`, `nodeKinds`,
//!   `expressionOperators`), the `limits` (`nodes`, `depth`), or supplies the
//!   asset bundle (`assets`: path → UTF-8 text).
//! - `expect.diagnostics` / `expect.layoutDiagnostics` list `{code, field,
//!   node?}`; order is irrelevant (every implementation sorts by field, then
//!   code).
//! - A valid definition's `expect.canonical` and `expect.digest` are its
//!   canonical JSON and `sha256:` digest; a valid layout's
//!   `expect.layoutCanonical` is its canonical JSON
//!   (`WorkflowLayout::canonical_json`). Run this test with
//!   `AH_BLESS_WORKFLOW_GRAPH_FIXTURES=1` to (re)write them after a deliberate
//!   change to a valid fixture; review the diff, since the SDKs must then
//!   produce the same bytes.
//!
//! No test doubles: the validator is pure, and the fixtures are its real input.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_rest_api_contract::workflow::{WorkflowLayout, sdk_contracts};
use ah_rest_api_contract::workflow_graph::{
    GraphDiagnostic, GraphDiagnosticCode, GraphLimits, GraphValidationContext,
    compile_workflow_definition, validate_workflow_definition, validate_workflow_layout,
};
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflow-graphs")
}

/// One test log per run; its path is printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-gw3-{name}-{}.log", std::process::id()));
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

fn triples(diagnostics: &[GraphDiagnostic]) -> BTreeSet<(String, String, Option<String>)> {
    diagnostics
        .iter()
        .map(|d| (d.code.as_str().to_string(), d.field.clone(), d.node.clone()))
        .collect()
}

fn expected_triples(list: Option<&Value>) -> BTreeSet<(String, String, Option<String>)> {
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|d| {
            (
                d["code"].as_str().expect("code").to_string(),
                d["field"].as_str().expect("field").to_string(),
                d.get("node").and_then(Value::as_str).map(str::to_string),
            )
        })
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("an array of strings")
        .iter()
        .map(|v| v.as_str().expect("a string").to_string())
        .collect()
}

/// The fixture's `key` document: `key` itself, or `<key>Text` parsed by
/// serde_json (with `float_roundtrip`, as the server parses a request).
fn document(fixture: &Value, key: &str) -> Value {
    match fixture.get(format!("{key}Text")) {
        Some(text) => serde_json::from_str(text.as_str().expect("a JSON text"))
            .unwrap_or_else(|err| panic!("{key}Text is not JSON: {err}")),
        None => fixture[key].clone(),
    }
}

#[test]
fn workflow_graph_fixtures_agree_with_the_canonical_validator() {
    let mut log = TestLog::new("workflow-graph-fixtures");
    let bless = std::env::var_os("AH_BLESS_WORKFLOW_GRAPH_FIXTURES").is_some();
    let mut paths: Vec<PathBuf> = fs::read_dir(fixtures_dir())
        .expect("fixtures directory")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    assert!(
        paths.len() >= 20,
        "expected the fixture corpus, found {}",
        paths.len()
    );

    let mut seen_codes = BTreeSet::new();
    let mut failures = Vec::new();
    for path in &paths {
        let name = path.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(path).expect("read fixture");
        let mut fixture: Value = serde_json::from_str(&text).expect("fixture JSON");
        let context = fixture.get("context").cloned().unwrap_or(Value::Null);

        let mut contract = sdk_contracts(&[]).workflow_graph;
        if let Some(versions) = context.get("schemaVersions") {
            contract.schema_versions = versions
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u32)
                .collect();
        }
        if let Some(kinds) = context.get("nodeKinds") {
            contract.node_kinds = strings(kinds);
        }
        if let Some(ops) = context.get("expressionOperators") {
            contract.expression_operators = strings(ops);
        }
        let mut limits = GraphLimits::default();
        if let Some(l) = context.get("limits") {
            limits.nodes = l["nodes"].as_u64().unwrap() as usize;
            limits.depth = l["depth"].as_u64().unwrap() as usize;
        }
        let bundle: Option<BTreeMap<String, Vec<u8>>> = context.get("assets").map(|assets| {
            assets
                .as_object()
                .unwrap()
                .iter()
                .map(|(path, text)| (path.clone(), text.as_str().unwrap().as_bytes().to_vec()))
                .collect()
        });
        let ctx = GraphValidationContext {
            contract,
            limits,
            assets: bundle.as_ref(),
            schema_check: None,
        };

        let definition_owned = document(&fixture, "definition");
        let definition = &definition_owned;
        let diagnostics = validate_workflow_definition(definition, &ctx);
        log.record(format!("{name}: {diagnostics:#?}"));
        seen_codes.extend(diagnostics.iter().map(|d| d.code));
        let mut sorted = diagnostics.clone();
        sorted.sort_by(|a, b| a.field.cmp(&b.field).then(a.code.as_str().cmp(b.code.as_str())));
        if sorted != diagnostics {
            failures.push(format!(
                "{name}: diagnostics are not sorted by (field, code)"
            ));
        }
        let expected = expected_triples(fixture["expect"].get("diagnostics"));
        if triples(&diagnostics) != expected {
            failures.push(format!(
                "{name}: diagnostics differ\n  got:      {:?}\n  expected: {:?}",
                triples(&diagnostics),
                expected
            ));
        }

        if fixture.get("layout").is_some() || fixture.get("layoutText").is_some() {
            let layout = &document(&fixture, "layout");
            let layout_diagnostics = validate_workflow_layout(definition, layout);
            log.record(format!("{name} layout: {layout_diagnostics:#?}"));
            seen_codes.extend(layout_diagnostics.iter().map(|d| d.code));
            let expected = expected_triples(fixture["expect"].get("layoutDiagnostics"));
            if triples(&layout_diagnostics) != expected {
                failures.push(format!(
                    "{name}: layout diagnostics differ\n  got:      {:?}\n  expected: {:?}",
                    triples(&layout_diagnostics),
                    expected
                ));
            }
            let expected_canonical = fixture["expect"].get("layoutCanonical").cloned();
            if layout_diagnostics.is_empty() && diagnostics.is_empty() {
                let typed: WorkflowLayout =
                    serde_json::from_value(layout.clone()).expect("a valid layout deserializes");
                let canonical = typed.canonical_json().expect("a layout serializes");
                if bless {
                    fixture["expect"]["layoutCanonical"] = Value::String(canonical);
                } else if expected_canonical.as_ref().and_then(Value::as_str)
                    != Some(canonical.as_str())
                {
                    failures.push(format!(
                        "{name}: layout canonical form differs\n  got:      {canonical}\n  expected: {expected_canonical:?}"
                    ));
                }
            } else if expected_canonical.is_some() {
                failures.push(format!(
                    "{name}: an invalid layout must not carry a canonical form"
                ));
            }
        }

        if diagnostics.is_empty() {
            let compiled =
                compile_workflow_definition(definition, &ctx).expect("a valid fixture compiles");
            // The canonical JSON is a fixpoint: parsing it and compiling again
            // yields the same bytes, and the digest is of those bytes.
            let reparsed: Value = serde_json::from_str(&compiled.canonical_json).unwrap();
            let again =
                compile_workflow_definition(&reparsed, &ctx).expect("canonical JSON compiles");
            assert_eq!(again.canonical_json, compiled.canonical_json, "{name}");
            assert_eq!(again.digest, compiled.digest, "{name}");
            assert_eq!(
                compiled.definition.digest().unwrap(),
                compiled.digest,
                "{name}"
            );
            if bless {
                fixture["expect"]["canonical"] = Value::String(compiled.canonical_json.clone());
                fixture["expect"]["digest"] = Value::String(compiled.digest.clone());
                let mut out = serde_json::to_string_pretty(&fixture).unwrap();
                out.push('\n');
                fs::write(path, out).expect("bless fixture");
            } else {
                let canonical = fixture["expect"]["canonical"].as_str();
                let digest = fixture["expect"]["digest"].as_str();
                if canonical != Some(compiled.canonical_json.as_str())
                    || digest != Some(compiled.digest.as_str())
                {
                    failures.push(format!(
                        "{name}: canonical form differs\n  got:      {} {}\n  expected: {canonical:?} {digest:?}",
                        compiled.digest, compiled.canonical_json
                    ));
                }
            }
        } else if fixture["expect"].get("canonical").is_some() {
            failures.push(format!(
                "{name}: an invalid fixture must not carry a canonical form"
            ));
        }
    }

    // The corpus exercises every diagnostic a document can carry. Only
    // `unserializable` is out of reach of a serialized document: the SDK
    // builders report it, and their own suites cover it.
    for code in GraphDiagnosticCode::ALL {
        if code != GraphDiagnosticCode::Unserializable && !seen_codes.contains(&code) {
            failures.push(format!("no fixture produces {code}"));
        }
    }
    log.record(format!("failures: {failures:#?}"));
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
