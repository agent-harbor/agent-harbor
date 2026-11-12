// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[spend]` section is refused at configuration load when a key is misspelled,
//! and a valid section loads with its authored value
//! (`specs/Spend-Circuit-Breakers.md` §"Layered Precedence and Monotonic Tightening"
//! rule 1: unknown fields are rejected at parse time, never read as uncapped).
//!
//! A schema refusal reports the table as the fault's key and names the misspelled
//! key in its problem text, the convention `unloadable_layer_is_reported.rs` pins.
//!
//! Driven through the real `parse_layer` load path with real TOML and the real
//! root schema. No mocks.

use config_core::{LayerFault, Scope, loader::parse_layer};

/// The `(key, problem)` pairs of a layer refusal's key faults.
fn key_faults(faults: &[LayerFault]) -> Vec<(String, String)> {
    faults
        .iter()
        .filter_map(|fault| match fault {
            LayerFault::Key { key, problem } => Some((key.clone(), problem.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_misspelled_spend_key_fails_the_layer_load_and_names_the_key() {
    let faults = parse_layer("[spend]\nper_campain_usd = 50.0\n", Scope::User)
        .expect_err("a misspelled [spend] key must refuse the layer, not load it");
    let faults = key_faults(&faults);
    assert!(
        faults
            .iter()
            .any(|(key, problem)| key == "spend" && problem.contains("per_campain_usd")),
        "the fault is keyed to the spend table and names the misspelled key: {faults:?}"
    );
}

#[test]
fn a_misspelled_department_key_fails_the_layer_load() {
    let faults = parse_layer(
        "[spend.departments.security-research]\nper_campaign_usdd = 30.0\n",
        Scope::User,
    )
    .expect_err("a misspelled [spend.departments.*] key must refuse the layer");
    let faults = key_faults(&faults);
    assert!(
        faults.iter().any(|(key, problem)| {
            key == "spend.departments.security-research" && problem.contains("per_campaign_usdd")
        }),
        "the fault is keyed to the department table and names the misspelled key: {faults:?}"
    );
}

#[test]
fn a_valid_spend_section_loads_with_its_authored_value() {
    let layer = parse_layer("[spend]\nmonthly_usd = 1000.0\n", Scope::User)
        .expect("a valid [spend] section loads");
    assert_eq!(
        layer.json["spend"]["monthly_usd"],
        serde_json::json!(1000.0)
    );
}
