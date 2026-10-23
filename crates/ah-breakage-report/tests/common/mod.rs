// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the `ah-breakage-report` integration tests.
//!
//! Every value here is invented: versions like `0.7.3`, the registry's own
//! ids, and synthetic tokens generated at run time from a fixed seed. No real
//! response, token, account, email, host name or address appears.

#![allow(dead_code)]

use std::io::Write;
use std::path::PathBuf;

use ah_breakage_report::{Rejection, ValidatedReport, parse_window_start, validate_report_at};
use serde_json::Value;

/// The spec's example report (`specs/Breakage-Ingestion-API.md` § Example),
/// as printed there.
pub const SPEC_EXAMPLE_PRETTY: &str = r#"{
  "schema_version": 1,
  "subsystem": "account-limits",
  "provider": "anthropic",
  "collection_path": "provider_api",
  "surface": "anthropic.oauth_usage",
  "variant": "unknown",
  "error_class": "type_mismatch",
  "changed_fields": [
    { "path": "five_hour.utilization", "expected": "number", "observed": "string" },
    { "path": "limits[].resets_at", "expected": "string", "observed": "missing" }
  ],
  "client": {
    "app_version": "0.7.3",
    "component": "daemon",
    "os_family": "linux"
  },
  "window_start": "2026-10-23T14:00:00Z",
  "occurrences": 10
}"#;

/// The same report in canonical form: compact, in the schema's member order.
pub const SPEC_EXAMPLE_COMPACT: &str = concat!(
    r#"{"schema_version":1,"subsystem":"account-limits","provider":"anthropic","#,
    r#""collection_path":"provider_api","surface":"anthropic.oauth_usage","variant":"unknown","#,
    r#""error_class":"type_mismatch","changed_fields":["#,
    r#"{"path":"five_hour.utilization","expected":"number","observed":"string"},"#,
    r#"{"path":"limits[].resets_at","expected":"string","observed":"missing"}],"#,
    r#""client":{"app_version":"0.7.3","component":"daemon","os_family":"linux"},"#,
    r#""window_start":"2026-10-23T14:00:00Z","occurrences":10}"#
);

/// A validating clock half an hour into the example's window.
pub fn example_now() -> i64 {
    parse_window_start("2026-10-23T14:00:00Z").expect("the example's window_start parses") + 1800
}

/// The example report as a mutable JSON value.
pub fn example_value() -> Value {
    serde_json::from_str(SPEC_EXAMPLE_PRETTY).expect("the spec example is JSON")
}

/// `value` serialized.
pub fn bytes_of(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("a JSON value serializes")
}

/// Validate `value` with the example clock.
pub fn validate_value(value: &Value) -> Result<ValidatedReport, Rejection> {
    validate_report_at(&bytes_of(value), example_now())
}

/// The example with its changed fields replaced by one field at `path`.
pub fn example_with_path(path: &str) -> Value {
    let mut value = example_value();
    value["changed_fields"] = serde_json::json!([
        { "path": path, "expected": "number", "observed": "string" }
    ]);
    value
}

/// A deterministic pseudo-random generator (SplitMix64,
/// <https://prng.di.unimi.it/splitmix64.c>), so fixtures are reproducible
/// without a dependency.
pub struct SplitMix64(u64);

impl SplitMix64 {
    /// A generator seeded with `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in `low..=high`.
    pub fn in_range(&mut self, low: usize, high: usize) -> usize {
        let span = (high - low + 1) as u64;
        low + (self.next_u64() % span) as usize
    }

    /// `len` characters drawn from `alphabet`.
    pub fn token(&mut self, alphabet: &[u8], len: usize) -> String {
        (0..len)
            .map(|_| char::from(alphabet[(self.next_u64() % alphabet.len() as u64) as usize]))
            .collect()
    }
}

/// `key` as a `&'static str`, for tests that stand a generated key in for a
/// parser's member name. `FieldPath::push_key` takes only `&'static str`, so
/// that production code cannot pass a key read out of a response; tests
/// leak their (small, bounded) generated keys instead of weakening that API.
pub fn leak_key(key: String) -> &'static str {
    Box::leak(key.into_boxed_str())
}

/// Alphabets of the random-token corpus.
pub const BASE16: &[u8] = b"0123456789abcdef";
/// RFC 4648 §6.
pub const BASE32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
/// Digits and both cases.
pub const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// RFC 4648 §5.
pub const BASE64URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// A per-test log file (agent-harbor AGENTS.md § Test writing guidelines):
/// unique per test and process, under the system temporary directory.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    /// Create the log of `test_name`.
    pub fn create(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-breakage-report-tests");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test_name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    /// Append one line.
    pub fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }

    /// Where the log is, with its size, for failure messages.
    pub fn location(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("{} ({size} bytes)", self.path.display())
    }
}

/// How many times `marker` occurs in `text`. Privacy assertions compare this
/// count with zero, so a failing assertion prints a count, never the marker.
pub fn occurrences_of(text: &str, marker: &str) -> usize {
    if marker.is_empty() {
        return 0;
    }
    text.matches(marker).count()
}
