// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One definition of "comment": the `migrations-append-only` pre-commit hook
//! decides comment-only-ness with a Python port of [`normalize_sql`]
//! (`scripts/hooks/check-migrations-append-only.py`). The repository-level
//! corpus `tests/fixtures/sql-normalization/` holds inputs and expected outputs
//! both implementations must reproduce byte for byte; this test is the Rust
//! half of that agreement, the Python half lives in
//! `scripts/test_check_migrations_append_only.py`, and
//! `crates/ah-local-db/tests/migration_policy.rs` additionally runs the hook's
//! `--checksum` mode over the real migration files and compares.

#[path = "support/test_log.rs"]
mod test_log;

use ah_db_migrations::normalize_sql;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use test_log::TestLog;

/// Shared corpus root: `tests/fixtures/sql-normalization` at the repository root.
fn normalization_corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root")
        .join("tests/fixtures/sql-normalization")
}

/// Inputs the corpus must contain, so a deleted case cannot silently shrink
/// the agreement proof (mirrored in the Python test).
const REQUIRED_CORPUS_CASES: &[&str] = &[
    "line-comment-in-string",
    "block-comment-in-string",
    "dollar-quoted-body",
    "quoted-identifier",
    "escape-string",
    "crlf.crlf",
    "tabs-and-trailing-whitespace",
    "multiline-block-comment",
    "escaped-quote",
    "nested-block-comment",
];

#[test]
fn normalization_corpus_agrees_with_expected_outputs() {
    let mut log = TestLog::new("sql-normalization-corpus");
    let corpus = normalization_corpus_dir();
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&corpus)
        .unwrap_or_else(|error| panic!("read {}: {error}", corpus.display()))
        .map(|entry| entry.expect("corpus entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "sql"))
        .collect();
    cases.sort();
    assert!(cases.len() >= 15, "the corpus went missing: {cases:?}");

    let stems: BTreeSet<String> = cases
        .iter()
        .map(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".sql"))
                .expect("corpus file name")
                .to_string()
        })
        .collect();
    for required in REQUIRED_CORPUS_CASES {
        assert!(
            stems.contains(*required),
            "corpus case {required} is missing"
        );
    }

    let mut failures = Vec::new();
    for case in &cases {
        let name = case.file_name().and_then(|name| name.to_str()).expect("case name");
        let input = std::fs::read(case).expect("read corpus input");
        let input = String::from_utf8(input).unwrap_or_else(|error| panic!("{name}: {error}"));
        let expected_path = case.with_extension("expected");
        let expected = std::fs::read(&expected_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", expected_path.display()));
        let expected = String::from_utf8(expected).expect("expected output is UTF-8");
        let expected = expected.strip_suffix('\n').unwrap_or_else(|| {
            panic!(
                "{} must end in exactly one newline",
                expected_path.display()
            )
        });
        let actual = normalize_sql(&input);
        let fixed_point = normalize_sql(expected) == expected;
        log.record(format!(
            "{name}: {} input bytes -> {} normalized bytes; match={} fixed_point={fixed_point}",
            input.len(),
            actual.len(),
            actual == expected
        ));
        if actual != expected {
            log.record(format!("  expected: {expected:?}\n  actual:   {actual:?}"));
            failures.push(name.to_string());
        }
        assert!(fixed_point, "{name}: normalization must be idempotent");
    }
    assert!(
        failures.is_empty(),
        "normalization corpus mismatch in {failures:?} (log: {}). The Rust normalizer and the \
         Python port in scripts/hooks/check-migrations-append-only.py must agree; fix the \
         implementation, not the expected output, unless the rule itself changed in both",
        log.path().display()
    );
    log.record(format!("{} corpus cases agree", cases.len()));
}
