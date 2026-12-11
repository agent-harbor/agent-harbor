// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone EWS10 (`milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`),
//! the contract half: the two optional wire members it adds,
//! `AccountLimitObservationsBatch::bindings` (`specs/Account-Limits-Dashboard.md`
//! § "Push: every collection point to the hub", "Bindings (EWS10 …)") and
//! `AccountLimits::latest_binding` (§ REST API, "`latest_binding` (EWS10 …)";
//! `specs/REST-Service/API.md` § Account Limits).
//!
//! The old shapes are the committed pre-change fixtures under
//! `tests/fixtures/ews10-pre-change/` (`batch.json`, `account_limits_list.json`,
//! `account_limits_single.json`), serialized from the types as they stood
//! before EWS10. They are not rebuilt from the new types, so a change to the
//! new types cannot silently change what "old" means. The new shapes are JSON
//! literals spelled out here, so the wire names are checked independently of
//! the Rust field names. No mocks: plain serde over the real contract types.

use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

use ah_rest_api_contract::{
    AccountBindingUpload, AccountLatestBinding, AccountLimitObservationsBatch, AccountLimits,
    AccountLimitsList,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

/// The pre-change Rust types, copied verbatim (see the module's header): the
/// old hub's batch type and the old client's answer types.
#[path = "fixtures/ews10-pre-change/old_types.rs"]
mod old_types;

/// The committed pre-change fixtures.
fn pre_change_fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ews10-pre-change")
        .join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

/// The test's own log file (agent-harbor `AGENTS.md` § Test writing
/// guidelines): every parsed body is written to it; its path is printed only
/// when the test fails.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("test-logs/ews10-bindings");
        std::fs::create_dir_all(&root).expect("create the log directory");
        let path = root.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create the log file");
        Self { file, path }
    }

    fn record(&mut self, what: &str, body: &Value) {
        let _ = writeln!(self.file, "== {what}\n{body:#}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "test output: {} ({} bytes)",
                self.path.display(),
                self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0)
            );
        }
    }
}

/// How many bodies of each shape and type were parsed (the vacuity guard: one
/// old-shape and one new-shape body per type).
#[derive(Default)]
struct Parsed {
    old: Vec<&'static str>,
    new: Vec<&'static str>,
}

/// Parses `body` as `T`, records it, and returns the value.
fn parse<T: DeserializeOwned>(log: &mut TestLog, what: &str, body: &Value) -> T {
    log.record(what, body);
    serde_json::from_value(body.clone())
        .unwrap_or_else(|error| panic!("{what} does not parse: {error}"))
}

/// Serializes `value` and parses it back; the two must be equal, and the
/// re-encoded body must equal `body` (no member lost, renamed or added).
fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
    what: &str,
    value: &T,
    body: &Value,
) {
    let encoded = serde_json::to_value(value).expect("serialize");
    assert_eq!(
        &encoded, body,
        "{what}: the re-encoded body differs from the one parsed"
    );
    let again: T = serde_json::from_value(encoded).expect("parse the re-encoded body");
    assert_eq!(&again, value, "{what}: the value does not round-trip");
}

fn binding(reason: &str, decided: bool, at_ms: i64) -> AccountLatestBinding {
    AccountLatestBinding {
        reason: reason.to_string(),
        reset_ordering_decided: decided,
        at_ms,
    }
}

#[test]
fn test_binding_fields_round_trip_and_an_old_payload_parses() {
    let mut log = TestLog::new("test_binding_fields_round_trip_and_an_old_payload_parses");
    let mut batches = Parsed::default();
    let mut lists = Parsed::default();
    let mut singles = Parsed::default();

    // --- The old shapes: written before the members existed, they parse,
    // carry neither member, and re-encode byte for byte as they were (the
    // members are left out when empty, so an old client sees no change).
    let old_batch_body = pre_change_fixture("batch.json");
    let old_batch: AccountLimitObservationsBatch = parse(&mut log, "old batch", &old_batch_body);
    assert!(
        !old_batch.observations.is_empty(),
        "the old batch fixture carries observations"
    );
    assert!(
        old_batch.bindings.is_empty(),
        "an old batch carries no bindings"
    );
    assert!(
        !old_batch.carried_members().contains(&"bindings"),
        "an old batch does not claim the bindings member"
    );
    round_trip("old batch", &old_batch, &old_batch_body);
    batches.old.push("batch.json");

    let old_list_body = pre_change_fixture("account_limits_list.json");
    let old_list: AccountLimitsList = parse(&mut log, "old list", &old_list_body);
    assert!(
        old_list.accounts.len() >= 2,
        "the old list fixture holds two accounts"
    );
    assert!(
        old_list.accounts.iter().all(|account| account.latest_binding.is_none()),
        "an old answer carries no latest_binding"
    );
    round_trip("old list", &old_list, &old_list_body);
    lists.old.push("account_limits_list.json");

    let old_single_body = pre_change_fixture("account_limits_single.json");
    let old_single: AccountLimits = parse(&mut log, "old single-account answer", &old_single_body);
    assert_eq!(
        old_single.latest_binding, None,
        "an old single answer carries no latest_binding"
    );
    assert!(
        old_single.five_hour_limit.is_some(),
        "the fixture is a full anthropic entry"
    );
    round_trip("old single-account answer", &old_single, &old_single_body);
    singles.old.push("account_limits_single.json");

    // --- The new shapes, spelled as the specs spell them: the batch member
    // `bindings: [{account_id, reason, reset_ordering_decided, at_ms}]` and the
    // entry member `latest_binding: {reason, reset_ordering_decided, at_ms}`.
    let mut new_batch_body = old_batch_body.clone();
    new_batch_body["bindings"] = json!([
        {"account_id": "claude:account-A", "reason": "policy",
         "reset_ordering_decided": true, "at_ms": 1_800_000_000_500_i64},
        {"account_id": "claude:account-B", "reason": "load_fallback",
         "reset_ordering_decided": false, "at_ms": 1_800_000_000_700_i64}
    ]);
    let new_batch: AccountLimitObservationsBatch = parse(&mut log, "new batch", &new_batch_body);
    assert_eq!(
        new_batch.bindings,
        vec![
            AccountBindingUpload {
                account_id: "claude:account-A".into(),
                reason: "policy".into(),
                reset_ordering_decided: true,
                at_ms: 1_800_000_000_500,
            },
            AccountBindingUpload {
                account_id: "claude:account-B".into(),
                reason: "load_fallback".into(),
                reset_ordering_decided: false,
                at_ms: 1_800_000_000_700,
            },
        ]
    );
    assert_eq!(
        new_batch.observations, old_batch.observations,
        "the rest of the batch is intact"
    );
    assert!(
        new_batch.carried_members().contains(&"bindings"),
        "a batch with bindings names the member, so the ack can acknowledge it"
    );
    assert_eq!(
        new_batch.bindings[0].binding(),
        binding("policy", true, 1_800_000_000_500)
    );
    round_trip("new batch", &new_batch, &new_batch_body);
    batches.new.push("new batch");

    let mut new_list_body = old_list_body.clone();
    new_list_body["accounts"][0]["latest_binding"] =
        json!({"reason": "policy", "reset_ordering_decided": true, "at_ms": 1_800_000_000_500_i64});
    let new_list: AccountLimitsList = parse(&mut log, "new list", &new_list_body);
    assert_eq!(
        new_list.accounts[0].latest_binding,
        Some(binding("policy", true, 1_800_000_000_500))
    );
    assert_eq!(
        new_list.accounts[1].latest_binding, None,
        "an account never bound through a proxy carries none"
    );
    round_trip("new list", &new_list, &new_list_body);
    let encoded = serde_json::to_value(&new_list).expect("serialize");
    assert!(
        encoded["accounts"][1].get("latest_binding").is_none(),
        "an absent binding is left out, never serialized as null"
    );
    lists.new.push("new list");

    let mut new_single_body = old_single_body.clone();
    new_single_body["latest_binding"] = json!({"reason": "load_fallback",
        "reset_ordering_decided": false, "at_ms": 1_800_000_000_700_i64});
    let new_single: AccountLimits = parse(&mut log, "new single-account answer", &new_single_body);
    assert_eq!(
        new_single.latest_binding,
        Some(binding("load_fallback", false, 1_800_000_000_700))
    );
    round_trip("new single-account answer", &new_single, &new_single_body);
    singles.new.push("new single-account answer");

    // Vacuity guard: one old-shape and one new-shape body of each type parsed.
    for (what, parsed) in [
        ("batch", &batches),
        ("list", &lists),
        ("single-account answer", &singles),
    ] {
        assert_eq!(
            (parsed.old.len(), parsed.new.len()),
            (1, 1),
            "{what}: expected one old-shape and one new-shape body, parsed old {:?} new {:?}",
            parsed.old,
            parsed.new
        );
    }
}

/// The verbatim pre-change types (`fixtures/ews10-pre-change/old_types.rs`)
/// still read and write the pre-change fixtures exactly, so the later
/// mixed-version test (`test_mixed_version_matrix_degrades_silently`) can use
/// them as the old hub's and the old client's types. Fails if either the
/// copy or the fixtures are edited.
#[test]
fn test_ews10_pre_change_types_read_the_pre_change_fixtures() {
    let mut log = TestLog::new("test_ews10_pre_change_types_read_the_pre_change_fixtures");
    let batch = pre_change_fixture("batch.json");
    let old: old_types::AccountLimitObservationsBatch = parse(&mut log, "batch", &batch);
    round_trip("old-type batch", &old, &batch);
    assert!(!old.observations.is_empty());
    let list = pre_change_fixture("account_limits_list.json");
    let old: old_types::AccountLimitsList = parse(&mut log, "list", &list);
    round_trip("old-type list", &old, &list);
    assert_eq!(old.accounts.len(), 2);
    let single = pre_change_fixture("account_limits_single.json");
    let old: old_types::AccountLimits = parse(&mut log, "single", &single);
    round_trip("old-type single-account answer", &old, &single);
    assert!(old.view.is_some());
}
