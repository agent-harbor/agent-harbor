// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The closed agent inventory of Agent Session Supervision
//! (`specs/Agent-Session-Supervision.md` § "Baseline agent families": "The
//! registry must classify every `AgentSoftware` launchable by AH, including
//! aliases"), exercised through the public validator
//! `validate_agent_inventory`:
//!
//! - an inventory that classifies every `AgentSoftware` variant exactly once,
//!   with explicit evidence, is accepted, and the parser aliases of every
//!   variant are checked against it;
//! - an inventory that classifies a variant twice, leaves one out, or claims
//!   support without naming its capability and its evidence is refused.
//!
//! These tests judge the validator, not the production inventory: the
//! production `AGENT_RECOVERY_INVENTORY` is checked by
//! `tests/m0_baseline.rs::test_session_supervision_surface_and_agent_inventory_exhaustive`.
//! The inventories here are built from `AgentSoftware::all()`, so they stay
//! complete when a variant is added.
//!
//! Each test names the cargo-mutants mutants of `ah-session-supervision` it
//! was written to kill, which the earlier tests of the crate let survive.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;

use ah_domain_types::AgentSoftware;
use ah_session_supervision::{
    AgentRecoveryInventoryEntry, CapabilityEvidence, validate_agent_inventory,
};

/// The unique log of one test run, under
/// `target/test-logs/ah-session-supervision/inventory-contracts/`; every
/// failure names it.
struct TestLog(PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/inventory-contracts");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self(path)
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = OpenOptions::new().append(true).open(&self.0).expect("open test log");
        writeln!(file, "{}", message.as_ref()).expect("append test log");
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.0.display())
    }
}

/// An inventory that classifies every `AgentSoftware` variant once, each as
/// unproven: the explicit classification M0 starts every agent with.
fn complete_unproven_inventory() -> Vec<AgentRecoveryInventoryEntry> {
    AgentSoftware::all()
        .iter()
        .map(|software| AgentRecoveryInventoryEntry {
            software: *software,
            evidence: CapabilityEvidence::Unproven,
        })
        .collect()
}

/// A complete inventory with explicit evidence is accepted, whether a variant
/// is unproven or supported with a named capability and evidence test; the
/// parser aliases of every variant are checked on the way (each canonical
/// alias parses back to its variant, and no alias is listed twice).
///
/// Kills `inventory.rs:527:12: delete ! in validate_agent_inventory`: with
/// the mutant the first canonical alias reads as a duplicate, so every
/// complete inventory is refused. The only earlier test that reaches the
/// alias checks is the production-inventory test, which stops before them
/// while that inventory misses variants.
#[test]
fn test_session_supervision_complete_agent_inventory_is_accepted() {
    let log = TestLog::new("test_session_supervision_complete_agent_inventory_is_accepted");
    let unproven = complete_unproven_inventory();
    log.record(format!("variants: {}", unproven.len()));
    let verdict = validate_agent_inventory(&unproven);
    log.record(format!("all unproven: {verdict:?}"));
    assert_eq!(
        verdict,
        Ok(()),
        "an inventory classifying every variant once is accepted; {}",
        log.hint()
    );

    let mut with_support = complete_unproven_inventory();
    with_support[0].evidence = CapabilityEvidence::Supported {
        capability_key: "fixture/native_cli@1.0.0..=1.0.0",
        evidence_test: "test_fixture_interruption_evidence",
    };
    let verdict = validate_agent_inventory(&with_support);
    log.record(format!("first variant supported: {verdict:?}"));
    assert_eq!(
        verdict,
        Ok(()),
        "support with a named capability and evidence test is accepted; {}",
        log.hint()
    );
}

/// The inventory is closed and its support is explicit: a variant classified
/// twice, a variant left out, and support that names no capability or no
/// evidence test are each refused, with the reason named.
///
/// Kills no sampled survivor by itself; it pins the refusals the accepted
/// case above leaves open, so that a validator accepting everything fails
/// here (the accepted case alone cannot tell it apart).
#[test]
fn test_session_supervision_agent_inventory_refuses_duplicates_gaps_and_implicit_support() {
    let log = TestLog::new(
        "test_session_supervision_agent_inventory_refuses_duplicates_gaps_and_implicit_support",
    );
    let complete = complete_unproven_inventory();
    assert!(
        complete.len() >= 2,
        "the inventory has at least two variants; {}",
        log.hint()
    );

    let mut duplicated = complete.clone();
    duplicated.push(complete[0]);
    let mut missing = complete.clone();
    let left_out = missing.pop().expect("a variant to leave out");
    let mut no_capability = complete.clone();
    no_capability[0].evidence = CapabilityEvidence::Supported {
        capability_key: "  ",
        evidence_test: "test_fixture_interruption_evidence",
    };
    let mut no_evidence = complete.clone();
    no_evidence[0].evidence = CapabilityEvidence::Supported {
        capability_key: "fixture/native_cli@1.0.0..=1.0.0",
        evidence_test: "",
    };

    let cases: [(&str, Vec<AgentRecoveryInventoryEntry>, &str); 4] = [
        (
            "a variant classified twice",
            duplicated,
            "duplicate AgentSoftware classification",
        ),
        (
            "a variant left out",
            missing,
            "AgentSoftware inventory mismatch",
        ),
        (
            "support without a capability",
            no_capability,
            "implicit support classification",
        ),
        (
            "support without an evidence test",
            no_evidence,
            "implicit support classification",
        ),
    ];
    log.record(format!("left out: {left_out:?}"));
    for (case, inventory, reason) in cases {
        let verdict = validate_agent_inventory(&inventory);
        log.record(format!("{case}: {verdict:?}"));
        match verdict {
            Err(message) if message.contains(reason) => {}
            other => panic!(
                "{case} is refused with \"{reason}\", got {other:?}; {}",
                log.hint()
            ),
        }
    }
}
