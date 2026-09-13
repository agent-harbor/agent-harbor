// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;

/// Tests `ah agent fs status --json` reports AgentHarborFS capabilities.
#[test]
fn status_reports_agentharborfs_capabilities_in_json() {
    let mut cmd = cargo_bin_cmd!("ah");
    let output = cmd
        .arg("agent")
        .arg("fs")
        .arg("status")
        .arg("--json")
        .env("AH_DISABLE_ANALYTICS", "1")
        .env("AH_SUPPRESS_TIPS", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json: Value = serde_json::from_slice(&output).expect("status output is valid JSON");
    assert!(
        json.get("selected").is_some(),
        "selected provider section missing"
    );

    let agentharborfs = json
        .get("agentharborfs")
        .and_then(|value| value.as_object())
        .expect("agentharborfs section missing in JSON output");
    assert_eq!(
        agentharborfs
            .get("name")
            .and_then(|v| v.as_str())
            .expect("agentharborfs provider name missing"),
        "AgentHarborFs"
    );

    let capabilities = agentharborfs
        .get("capabilities")
        .and_then(|v| v.as_object())
        .expect("agentharborfs capabilities missing in JSON output");
    let score = capabilities
        .get("score")
        .and_then(|v| v.as_u64())
        .expect("agentharborfs capability score missing");
    // Score is 5 when no FUSE mount is available (baseline), 80 with FUSE mount
    assert!(
        score >= 5,
        "expected agentharborfs experimental score >= 5 when opt-in is enabled, got {score}"
    );
    assert!(
        capabilities
            .get("supports_cow_overlay")
            .and_then(|v| v.as_bool())
            .expect("agentharborfs supports_cow_overlay missing"),
        "agentharborfs should report CoW overlay support"
    );

    let notes = agentharborfs
        .get("detection_notes")
        .and_then(|v| v.as_array())
        .expect("agentharborfs detection notes missing");
    assert!(
        !notes.is_empty(),
        "expected at least one detection note for agentharborfs provider"
    );
}
