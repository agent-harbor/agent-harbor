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

/// An explicit `--fs-snapshots` selection must be honoured, not silently
/// replaced by whatever provider scored highest.
///
/// `disable` is used because it is the one selection that is unusable on every
/// platform, so the test is deterministic everywhere. Before the fix
/// `ah agent fs status` dropped the global selector entirely and called
/// `provider_for()`, so this invocation exited 0 and reported the Git provider
/// — telling an operator who asked about one provider about a different one.
/// `specs/CLI-FS-Snapshot-Provider-Selection.md` ("Error semantics") and
/// `specs/CLI/server.md` both require an `error` field and a non-zero exit.
#[test]
fn status_honors_an_explicit_provider_selection() {
    let mut cmd = cargo_bin_cmd!("ah");
    let output = cmd
        .arg("--fs-snapshots")
        .arg("disable")
        .arg("agent")
        .arg("fs")
        .arg("status")
        .arg("--json")
        .env("AH_DISABLE_ANALYTICS", "1")
        .env("AH_SUPPRESS_TIPS", "1")
        .assert()
        .failure()
        .get_output()
        .stdout
        .clone();

    let json: Value = serde_json::from_slice(&output).expect("status output is valid JSON");
    let error = json
        .get("error")
        .and_then(|v| v.as_str())
        .expect("failed selection must emit an `error` field");
    assert!(
        !error.is_empty(),
        "the `error` field must carry an actionable message"
    );
    assert_eq!(
        json.get("requested").and_then(|v| v.as_str()),
        Some("disable"),
        "the failure must record which provider was requested"
    );
    assert!(
        json.get("selected").is_none(),
        "a failed selection must not report a selected provider, got {:?}",
        json.get("selected")
    );
}

/// A satisfiable explicit selection succeeds and is recorded in the output.
#[test]
fn status_records_a_satisfied_explicit_provider_selection() {
    let mut cmd = cargo_bin_cmd!("ah");
    let output = cmd
        .arg("--fs-snapshots")
        .arg("git")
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
    assert_eq!(
        json.get("requested").and_then(|v| v.as_str()),
        Some("git"),
        "an explicit selection must be reported back"
    );
    assert_eq!(
        json.pointer("/selected/name").and_then(|v| v.as_str()),
        Some("Git"),
        "the requested provider must be the selected one"
    );
}

/// Auto-detection must keep working when no selector is given, and must report
/// every probed provider — including the ones that scored 0.
///
/// The losing providers' notes are the only place the CLI can explain a
/// surprising selection. A ZFS dataset the snapshots daemon refuses to manage
/// scores 0 and loses to Git; before this change the output named Git and gave
/// no hint that ZFS had been found at all.
#[test]
fn status_reports_every_probed_provider_with_notes() {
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
    let providers = json
        .get("providers")
        .and_then(|v| v.as_array())
        .expect("providers array missing");

    let names: Vec<&str> = providers
        .iter()
        .filter_map(|p| p.get("name").and_then(|v| v.as_str()))
        .collect();
    // These two are compiled in unconditionally; ZFS and Btrfs are feature-gated.
    assert!(
        names.contains(&"Git"),
        "Git provider missing from probed providers: {names:?}"
    );
    assert!(
        names.contains(&"AgentHarborFs"),
        "AgentHarborFS provider missing from probed providers: {names:?}"
    );

    for provider in providers {
        let name = provider.get("name").and_then(|v| v.as_str()).unwrap_or("?");
        let notes = provider
            .get("detection_notes")
            .and_then(|v| v.as_array())
            .unwrap_or_else(|| panic!("provider {name} has no detection_notes array"));
        assert!(
            !notes.is_empty(),
            "provider {name} reported no detection notes, so a passed-over \
             provider could not explain itself"
        );
    }

    // The selected provider must be one of the probed ones.
    let selected = json
        .pointer("/selected/name")
        .and_then(|v| v.as_str())
        .expect("selected provider name missing");
    assert!(
        names.contains(&selected),
        "selected provider {selected} is absent from {names:?}"
    );
}

/// The filesystem type and mount point must be real values.
///
/// Both were hardcoded placeholders (`"unknown"` and `null`) despite
/// `MVP.status.md` listing "surface real filesystem type and mount point" as
/// the remaining work, and despite `ah health` already having a working
/// implementation in the same crate.
#[cfg(target_os = "linux")]
#[test]
fn status_reports_a_real_filesystem_type_and_mount_point() {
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

    let fs_type = json
        .get("filesystem_type")
        .and_then(|v| v.as_str())
        .expect("filesystem_type missing");
    assert_ne!(
        fs_type, "unknown",
        "filesystem_type is still the hardcoded placeholder"
    );
    assert!(!fs_type.is_empty(), "filesystem_type must not be empty");

    let mount_point = json
        .get("mount_point")
        .and_then(|v| v.as_str())
        .expect("mount_point missing or null");
    let path = json.get("path").and_then(|v| v.as_str()).expect("path missing");
    assert!(
        std::path::Path::new(path)
            .canonicalize()
            .expect("reported path canonicalizes")
            .starts_with(mount_point),
        "mount point {mount_point:?} is not an ancestor of {path:?}"
    );
}
