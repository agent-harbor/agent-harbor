// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The conformance fixtures shared with the WebUI
//! (`webui/shared/src/lib/session-search-query.test.ts` runs the same file):
//! every query parses to exactly the terms the fixture lists, in the same
//! normalized shape, with positions in Unicode scalar values. No mocks: the
//! parser is a pure function and the fixture is the shared file itself.

use std::io::Write as _;
use std::path::PathBuf;

use ah_search_query::{ParsedQuery, Term, TermKind, char_offset, parse};
use serde_json::{Value, json};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/session_query_conformance.json")
}

/// A term in the fixtures' shape (the vitest suite's `normalizeTerm`).
fn normalize(input: &str, term: &Term) -> Value {
    let start = char_offset(input, term.span.start);
    let end = char_offset(input, term.span.end);
    match &term.kind {
        TermKind::Pending => json!({ "type": "pending", "start": start, "end": end }),
        TermKind::Text(text) => json!({
            "type": "text", "start": start, "end": end, "kind": text.kind, "text": text.text,
        }),
        TermKind::Exclusion(text) => json!({
            "type": "exclusion", "start": start, "end": end, "kind": text.kind, "text": text.text,
        }),
        TermKind::Scope {
            key,
            text,
            canonical,
        } => {
            let mut value = json!({
                "type": "scope", "start": start, "end": end, "key": key, "canonical": canonical,
            });
            if let (Some(text), Some(object)) = (text, value.as_object_mut()) {
                object.insert("kind".into(), json!(text.kind));
                object.insert("text".into(), json!(text.text));
            }
            value
        }
        TermKind::Filter {
            key,
            negated,
            values,
            canonical,
            ..
        } => json!({
            "type": "filter", "start": start, "end": end, "key": key, "negated": negated,
            "values": values, "canonical": canonical,
        }),
        TermKind::Invalid(error) => json!({
            "type": "invalid", "start": start, "end": end, "code": error.code,
            "operator": error.operator, "position": char_offset(input, error.position),
        }),
    }
}

fn normalized(input: &str, parsed: &ParsedQuery) -> Vec<Value> {
    parsed.terms.iter().map(|term| normalize(input, term)).collect()
}

#[test]
fn conformance_fixtures_parse_as_expected() {
    let text = std::fs::read_to_string(fixture_path()).expect("read the conformance fixtures");
    let fixture: Value = serde_json::from_str(&text).expect("fixtures are JSON");
    let cases = fixture["cases"].as_array().expect("a cases array");
    assert!(cases.len() > 50, "the fixtures hold {} cases", cases.len());
    let mut failures = Vec::new();
    let mut checked = 0_usize;
    for case in cases {
        checked += 1;
        let query = case["query"].as_str().expect("a query");
        let expected = case["terms"].as_array().expect("terms");
        let actual = normalized(query, &parse(query));
        if &actual != expected {
            failures.push(format!(
                "{query:?}\n  expected {}\n  actual   {}",
                Value::Array(expected.clone()),
                Value::Array(actual)
            ));
        }
    }
    // Every case was compared; the count is printed so a run's output shows
    // how many fixtures it checked (`--success-output final`).
    let _ = writeln!(std::io::stdout(), "checked {checked} conformance cases");
    assert!(
        failures.is_empty(),
        "{} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
