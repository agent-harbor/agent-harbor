// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `test_reproos_protocol_conformance_vectors`: Agent Harbor's provider
//! implementation reproduces every vector of the protocol's v1 conformance
//! corpus byte for byte.
//!
//! The corpus (`tests/fixtures/agent-v1.vectors`) is vendored verbatim
//! from the reference implementation in reprobuild, which generates it.
//! Each vector names an operation, its input (hex bytes or text) and the
//! exact expected output: an identity, a canonical spelling, a grant list
//! or a refusal code (`refuse:<reason>`). Nothing is mocked: every vector
//! runs through the same decode, identity and grant code the client uses.

mod support;

use ah_reproos_protocol::{
    Grant, Refusal, RefusalReason, audit_record_digest, decode_audit_record, decode_intent,
    decode_operation, decode_plan, frame, hex, intent_id, is_canonical_rel_path,
    model::decode_record, plan_id, required_grants,
};
use support::TestLog;

const CORPUS: &str = include_str!("fixtures/agent-v1.vectors");

#[derive(Debug, Default)]
struct Vector {
    name: String,
    op: String,
    input: String,
    expect: String,
}

/// The corpus format: `key: value` lines, vectors separated by blank lines,
/// `#` comments. A value may be empty (`input: ` or `input:`).
fn parse(text: &str) -> Vec<Vector> {
    let mut out = Vec::new();
    let mut cur = Vector::default();
    let mut open = false;
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        if line.is_empty() {
            if open {
                out.push(std::mem::take(&mut cur));
                open = false;
            }
            continue;
        }
        let (k, v) = match line.find(": ") {
            Some(i) => (&line[..i], &line[i + 2..]),
            None => (line.trim_end_matches(':'), ""),
        };
        open = true;
        match k {
            "name" => cur.name = v.to_string(),
            "op" => cur.op = v.to_string(),
            "input" => cur.input = v.to_string(),
            "expect" => cur.expect = v.to_string(),
            other => panic!("unknown vector field {other:?}"),
        }
    }
    if open {
        out.push(cur);
    }
    out
}

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap_or_else(|| panic!("vector input is not hex: {s}"))
}

/// The output of `v.op` on `v.input`, in the corpus's `expect` syntax.
fn run(v: &Vector) -> String {
    let result: Result<String, Refusal> = (|| match v.op.as_str() {
        "plan-id" => Ok(hex::encode(&plan_id(&decode_plan(&unhex(&v.input))?))),
        "intent-id" => Ok(hex::encode(&intent_id(&decode_intent(&unhex(&v.input))?))),
        "grant" => Ok(Grant::parse(&v.input)?.to_string()),
        "rel-path" => Ok(if is_canonical_rel_path(v.input.as_bytes()) {
            "ok".to_string()
        } else {
            format!("refuse:{}", RefusalReason::PathEscape)
        }),
        "required-grants" => {
            let bar = v.input.find('|').expect("required-grants input has a '|'");
            let op = decode_operation(&decode_record(&unhex(&v.input[..bar]))?)?;
            let grants = required_grants(&op, &v.input[bar + 1..])?;
            Ok(grants.iter().map(|g| g.to_string()).collect::<Vec<_>>().join(","))
        }
        "audit-digest" => Ok(hex::encode(&audit_record_digest(&decode_audit_record(
            &unhex(&v.input),
        )?))),
        "frame" => Ok(hex::encode(&frame(&unhex(&v.input))?)),
        other => Ok(format!("unknown-op {other}")),
    })();
    result.unwrap_or_else(|e| format!("refuse:{}", e.reason))
}

#[test]
fn test_reproos_protocol_conformance_vectors() {
    let mut log = TestLog::new("test_reproos_protocol_conformance_vectors");
    let vectors = parse(CORPUS);
    log.line(format!("{} vectors", vectors.len()));
    assert!(vectors.len() >= 87, "corpus truncated; {}", log.hint());
    let mut mismatches = Vec::new();
    for v in &vectors {
        let got = run(v);
        log.line(format!(
            "{} [{}] expect={} got={}",
            v.name, v.op, v.expect, got
        ));
        if got != v.expect {
            mismatches.push(format!("{}: expected {} got {}", v.name, v.expect, got));
        }
    }
    for m in &mismatches {
        log.line(format!("MISMATCH {m}"));
    }
    assert!(
        mismatches.is_empty(),
        "{} of {} vectors mismatch; {}",
        mismatches.len(),
        vectors.len(),
        log.hint()
    );
}

#[test]
fn test_reproos_protocol_corpus_covers_every_operation_and_refusal() {
    let mut log = TestLog::new("test_reproos_protocol_corpus_covers_every_operation_and_refusal");
    let vectors = parse(CORPUS);
    for op in [
        "plan-id",
        "intent-id",
        "grant",
        "rel-path",
        "required-grants",
        "audit-digest",
        "frame",
    ] {
        let n = vectors.iter().filter(|v| v.op == op).count();
        log.line(format!("{op}: {n}"));
        assert!(n > 0, "no vector for {op}; {}", log.hint());
    }
    for reason in [
        "malformed",
        "unsupported-family",
        "unknown-capability",
        "bad-scope",
        "bounds-exceeded",
        "path-escape",
    ] {
        let expect = format!("refuse:{reason}");
        assert!(
            vectors.iter().any(|v| v.expect == expect),
            "no vector expects {expect}; {}",
            log.hint()
        );
    }
}
