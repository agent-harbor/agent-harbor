// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build/sign proof (macOS): the observer binary ad-hoc-signs with the
//! EndpointSecurity client entitlement actually embedded.
//!
//! This runs the crate's `scripts/sign-es-observer.sh` over the compiled
//! `ah-es-observer` binary and asserts `codesign -d --entitlements :-` reports
//! `com.apple.developer.endpoint-security.client`. It proves M3's "COMPILES and
//! ad-hoc-signs on the dev host" deliverable WITHOUT needing SIP off — codesign
//! embedding is orthogonal to SIP (SIP only gates whether es_new_client accepts
//! the self-vouched entitlement at runtime).
//!
//! On non-macOS the test is a no-op (nothing to sign).

#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::process::Command;

/// Locate the just-built `ah-es-observer` binary next to this test's own
/// artifacts (target/<profile>/ah-es-observer).
fn observer_binary() -> Option<PathBuf> {
    // The integration test executable lives at target/<profile>/deps/<name>.
    let test_exe = std::env::current_exe().ok()?;
    let deps = test_exe.parent()?; // .../deps
    let profile_dir = deps.parent()?; // .../<profile>
    let bin = profile_dir.join("ah-es-observer");
    bin.exists().then_some(bin)
}

#[test]
fn observer_binary_signs_with_es_entitlement() {
    let Some(bin) = observer_binary() else {
        // Building the lib+test does not force the bin. Build it explicitly so
        // the assertion is real rather than skipped.
        let status = Command::new(env!("CARGO"))
            .args(["build", "-p", "ah-es-observer", "--bin", "ah-es-observer"])
            .status()
            .expect("cargo build of ah-es-observer bin");
        assert!(status.success(), "failed to build ah-es-observer binary");
        let bin = observer_binary().expect("ah-es-observer binary present after build");
        assert_entitlement_embedded(&bin);
        return;
    };
    assert_entitlement_embedded(&bin);
}

fn assert_entitlement_embedded(bin: &PathBuf) {
    use ah_process_output::ReliableOutput;
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("scripts/sign-es-observer.sh");
    let ents = manifest_dir.join("entitlements/ah-es-observer.entitlements");

    // Work on a copy so we never mutate the shared target/ binary other tests use.
    let tmp = std::env::temp_dir().join(format!(
        "ah-es-observer-signtest-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::copy(bin, &tmp).expect("copy binary for signing");

    let sign = Command::new("bash")
        .arg(&script)
        .arg(&tmp)
        .arg(&ents)
        .reliable_output()
        .expect("run sign-es-observer.sh");
    assert!(
        sign.status.success(),
        "sign script failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&sign.stdout),
        String::from_utf8_lossy(&sign.stderr),
    );

    let dump = Command::new("codesign")
        .args(["-d", "--entitlements", ":-"])
        .arg(&tmp)
        .reliable_output()
        .expect("codesign -d --entitlements");
    let entitlements = format!(
        "{}{}",
        String::from_utf8_lossy(&dump.stdout),
        String::from_utf8_lossy(&dump.stderr),
    );

    let _ = std::fs::remove_file(&tmp);

    assert!(
        entitlements.contains("com.apple.developer.endpoint-security.client"),
        "EndpointSecurity client entitlement not embedded in the ad-hoc signature.\n\
         codesign -d --entitlements output:\n{entitlements}",
    );
}
