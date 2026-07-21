// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! T0 — contract conformance. Golden Plugin Protocol packets validate against
//! the shared schema. Because the identical schema file is validated by the JS
//! Plugin Host too, a contract change fails on both producer and consumer sides.

mod common;

use ah_plugin_protocol::schema;

#[test]
fn test_protocol_golden_conforms_to_schema() {
    let names = common::all_golden_names();
    assert!(
        !names.is_empty(),
        "expected golden protocol packets in fixtures/goldens"
    );

    for name in &names {
        let packet = common::load_golden(name);
        match schema::validate(&packet) {
            Ok(()) => {}
            Err(errors) => panic!(
                "golden packet `{name}` does not conform to the shared schema:\n{}",
                errors.join("\n")
            ),
        }
    }

    // Negative control: a packet that violates a required field must be rejected,
    // proving the validator actually discriminates (a rubber-stamp validator
    // would pass everything).
    let bad = serde_json::json!({
        "method": "panel/web/frame",
        "params": { "contributionId": "x" } // missing required `html`
    });
    assert!(
        schema::validate(&bad).is_err(),
        "schema must reject a panel/web/frame missing its required html field"
    );
}
