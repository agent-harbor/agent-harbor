// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! BI2 verification tests for `ah server bootstrap-from-carrier`.
//!
//! See `specs/Public/Cloud-VM-Bootstrap-Wire.plan.org §BI2`.
//!
//! Tests:
//! - `bootstrap_reads_each_carrier` — drives the three carrier shapes
//!   (cloud-init NoCloud user-data, fw_cfg sysfs, virtio-fs share) and
//!   asserts the canonical payload + enrollments.toml entry land on
//!   disk with the right permissions and that the carrier source is
//!   scrubbed.
//! - `bootstrap_idempotent_on_second_boot` — second invocation against
//!   a pre-existing `/var/lib/ah/bootstrap.json` makes no changes and
//!   prints `"already provisioned"`.
//! - `bootstrap_seeds_registry_from_existing_canonical_payload` —
//!   cloud-init `write_files` may create `/var/lib/ah/bootstrap.json`
//!   before the oneshot runs; bootstrap must still seed
//!   `enrollments.toml`.
//! - `bootstrap_skips_stale_cloud_init_instances` — starting-point
//!   images may preserve old cloud-init instance directories that are
//!   not AH bootstrap carriers; bootstrap must ignore them and consume
//!   the current BI1 payload.
//! - `bootstrap_refuses_unknown_schema_version` — carrier holds
//!   `schema_version: 2`; bootstrap exits non-zero with
//!   `"unknown bootstrap schema version"` on stderr and writes nothing.
//! - `bootstrap_detects_second_stage_descriptor_in_carrier` — BI5
//!   wiring: drops a `SecondStageDescriptor` into the carrier, sets
//!   `AH_BOOTSTRAP_SKIP_SECOND_STAGE_FETCH=1` to short-circuit the
//!   network fetch, and asserts the binary recognises the descriptor
//!   (rather than mis-parsing it as a `BootstrapPayload`). The actual
//!   HTTPS round-trip is exercised in
//!   `crates/ah-cloud-bootstrap/tests/second_stage.rs`.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
    SecondStageDescriptor, render_cloud_init_yaml,
};
use serde_json::json;
use tempfile::tempdir;

fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

fn sample_payload(server_url: &str) -> BootstrapPayload {
    let creator = CreatorCredential {
        ssh_authorized_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIH2example-bi2-test".to_string(),
        ssh_from_cidrs: vec!["203.0.113.0/24".to_string()],
        ssh_user: "operator".to_string(),
        purpose: "BI2 integration test".to_string(),
    };
    let enrollment = EnrollmentDetails {
        server_url: server_url.to_string(),
        fleet_url: None,
        server_spiffe_id: "spiffe://example.org/ah/serve".to_string(),
        server_tls_pin_sha256: "0a1b2c3d".to_string(),
        method: EnrollmentMethod::JwtToken,
        token: Some("eyJhbGciOi.test".to_string()),
        token_jti: Some("01HVZK74E8".to_string()),
        token_expires_at: Some("2026-06-10T13:15:00Z".to_string()),
        iid_attestor: None,
        feature_set_hint: vec!["browser.automation".to_string()],
    };
    BootstrapPayload::new("ah-vm-bi2-test", "acme", "prod", creator, enrollment)
}

fn run_bootstrap(
    bootstrap_json: &Path,
    enrollments_toml: &Path,
    home_dir: &Path,
    envs: &[(&str, &Path)],
) -> std::process::Output {
    run_bootstrap_with_extra_args(bootstrap_json, enrollments_toml, home_dir, envs, &[])
}

fn run_bootstrap_with_extra_args(
    bootstrap_json: &Path,
    enrollments_toml: &Path,
    home_dir: &Path,
    envs: &[(&str, &Path)],
    extra_args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(ah_bin());
    cmd.args([
        "server",
        "bootstrap-from-carrier",
        "--test-mode",
        "--bootstrap-json",
    ])
    .arg(bootstrap_json)
    .arg("--enrollments-toml")
    .arg(enrollments_toml)
    .arg("--home-dir")
    .arg(home_dir);
    cmd.args(extra_args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.env("AH_BOOTSTRAP_TEST_MODE", "1")
        .env("RUST_LOG", "info")
        .env_remove("AH_BOOTSTRAP_CARRIER_PATH")
        .env_remove("AH_BOOTSTRAP_CARRIER_CLOUD_INIT")
        .env_remove("AH_BOOTSTRAP_CARRIER_FW_CFG")
        .env_remove("AH_BOOTSTRAP_CARRIER_TART")
        .env_remove("AH_BOOTSTRAP_CARRIER_NOCLOUD_ISO")
        .env_remove("AH_BOOTSTRAP_CARRIER_WINDOWS")
        .env_remove("AH_BOOTSTRAP_CLOUD_INIT_ROOT");
    // Re-apply any env vars the caller passed explicitly.
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn `ah server bootstrap-from-carrier`")
}

#[cfg(unix)]
fn mode_bits(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn assert_one_enrollment_entry(enrollments_toml: &Path, expected_host: &str) {
    let toml_text = std::fs::read_to_string(enrollments_toml).expect("read enrollments.toml");
    let parsed: toml::Value = toml::from_str(&toml_text).expect("parse enrollments.toml");
    let entries = parsed
        .get("enrollment")
        .and_then(|v| v.as_array())
        .expect("enrollments.toml has [[enrollment]] array");
    assert_eq!(entries.len(), 1, "expected exactly one enrollment entry");
    let entry = &entries[0];
    assert_eq!(
        entry.get("name").and_then(|v| v.as_str()),
        Some(expected_host),
        "enrollment name should default to the server URL's host"
    );
    assert!(
        entry.get("bootstrap-source").is_some(),
        "enrollment entry must carry a `bootstrap-source` pointer for the daemon"
    );
}

#[test]
fn bootstrap_reads_each_carrier() {
    // Carrier #1: cloud-init NoCloud user-data text file.
    {
        let dir = tempdir().unwrap();
        let carrier_path = dir.path().join("user-data.txt");
        let payload = sample_payload("https://ap-ci.example.com:4433");
        let yaml = render_cloud_init_yaml(&payload).expect("render cloud-init yaml");
        std::fs::write(&carrier_path, yaml.as_bytes()).expect("write carrier");

        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let bootstrap_json = state.join("bootstrap.json");
        let enrollments_toml = state.join("enrollments.toml");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        let out = run_bootstrap(
            &bootstrap_json,
            &enrollments_toml,
            &home,
            &[("AH_BOOTSTRAP_CARRIER_CLOUD_INIT", carrier_path.as_path())],
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "cloud-init carrier run failed: status={:?} stderr={}",
            out.status,
            stderr
        );

        assert!(bootstrap_json.exists(), "bootstrap.json not written");
        #[cfg(unix)]
        assert_eq!(mode_bits(&bootstrap_json), 0o600, "mode 0600 required");
        let written: BootstrapPayload =
            serde_json::from_slice(&std::fs::read(&bootstrap_json).unwrap()).unwrap();
        assert_eq!(written.vm_id, "ah-vm-bi2-test");

        assert_one_enrollment_entry(&enrollments_toml, "ap-ci.example.com");

        // Carrier source must be scrubbed (BI2 in-image step; BI3 owns
        // the full IMDS-leak guard).
        assert!(
            !carrier_path.exists(),
            "cloud-init carrier should be removed after pickup"
        );

        // Break-glass key landed in $HOME/.ssh/authorized_keys.
        let auth = home.join(".ssh").join("authorized_keys");
        assert!(auth.exists(), "authorized_keys not written");
    }

    // Carrier #2: fw_cfg raw JSON.
    {
        let dir = tempdir().unwrap();
        let carrier_path = dir.path().join("fwcfg-raw");
        let payload = sample_payload("https://ap-fwcfg.example.com:4433");
        std::fs::write(
            &carrier_path,
            payload.to_json_bytes().expect("serialize payload"),
        )
        .expect("write fwcfg carrier");

        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let bootstrap_json = state.join("bootstrap.json");
        let enrollments_toml = state.join("enrollments.toml");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        let out = run_bootstrap(
            &bootstrap_json,
            &enrollments_toml,
            &home,
            &[("AH_BOOTSTRAP_CARRIER_FW_CFG", carrier_path.as_path())],
        );
        assert!(
            out.status.success(),
            "fw_cfg carrier run failed: status={:?} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(bootstrap_json.exists());
        #[cfg(unix)]
        assert_eq!(mode_bits(&bootstrap_json), 0o600);
        assert_one_enrollment_entry(&enrollments_toml, "ap-fwcfg.example.com");
        // sysfs-backed pseudo-files are not deleted in BI2; the test
        // file (which is a regular file standing in for the sysfs
        // node) therefore stays put — verify this matches the
        // documented BI2 behavior for the fw_cfg carrier.
        assert!(
            carrier_path.exists(),
            "fw_cfg pseudo-file is not scrubbed (the kernel re-publishes it next boot)"
        );
    }

    // Carrier #3: macOS virtio-fs share (plain JSON file).
    {
        let dir = tempdir().unwrap();
        let share = dir.path().join("ah-bootstrap");
        std::fs::create_dir_all(&share).unwrap();
        let carrier_path = share.join("bootstrap.json");
        let payload = sample_payload("https://ap-tart.example.com:4433");
        std::fs::write(
            &carrier_path,
            payload.to_json_bytes().expect("serialize payload"),
        )
        .expect("write tart carrier");

        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let bootstrap_json = state.join("bootstrap.json");
        let enrollments_toml = state.join("enrollments.toml");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        let out = run_bootstrap(
            &bootstrap_json,
            &enrollments_toml,
            &home,
            &[("AH_BOOTSTRAP_CARRIER_TART", carrier_path.as_path())],
        );
        assert!(
            out.status.success(),
            "tart carrier run failed: status={:?} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(bootstrap_json.exists());
        #[cfg(unix)]
        assert_eq!(mode_bits(&bootstrap_json), 0o600);
        assert_one_enrollment_entry(&enrollments_toml, "ap-tart.example.com");
        assert!(
            !carrier_path.exists(),
            "tart virtio-fs file should be removed after pickup"
        );
    }
}

#[test]
fn bootstrap_idempotent_on_second_boot() {
    let dir = tempdir().unwrap();
    let carrier_path = dir.path().join("user-data.txt");
    let payload = sample_payload("https://ap-idempotent.example.com:4433");
    let yaml = render_cloud_init_yaml(&payload).expect("render cloud-init yaml");
    std::fs::write(&carrier_path, yaml.as_bytes()).expect("write carrier");

    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // First boot — must succeed.
    let out = run_bootstrap(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_CLOUD_INIT", carrier_path.as_path())],
    );
    assert!(out.status.success());
    let first_toml_mtime = std::fs::metadata(&enrollments_toml).unwrap().modified().unwrap();
    let auth = home.join(".ssh").join("authorized_keys");
    let first_auth_mtime = std::fs::metadata(&auth).unwrap().modified().unwrap();
    let first_auth_bytes = std::fs::read(&auth).unwrap();

    // Recreate the carrier so we can prove the second run skipped
    // reading it.
    std::fs::write(&carrier_path, yaml.as_bytes()).expect("rewrite carrier");

    // Sleep at least 1 s so filesystem-mtime granularity (HFS+/APFS
    // can be 1 s on some volumes) doesn't false-positive a "no
    // change" assertion below.
    std::thread::sleep(std::time::Duration::from_millis(1100));

    // Second boot — must exit 0, emit "already provisioned", and NOT
    // re-read the carrier.
    let out = run_bootstrap(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_CLOUD_INIT", carrier_path.as_path())],
    );
    assert!(
        out.status.success(),
        "second run failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("already provisioned"),
        "second run must log 'already provisioned'; got: {combined}"
    );

    // No filesystem changes: enrollments.toml mtime + authorized_keys
    // bytes unchanged.
    let second_toml_mtime = std::fs::metadata(&enrollments_toml).unwrap().modified().unwrap();
    assert_eq!(
        first_toml_mtime, second_toml_mtime,
        "enrollments.toml should not be re-written"
    );
    let second_auth_mtime = std::fs::metadata(&auth).unwrap().modified().unwrap();
    assert_eq!(
        first_auth_mtime, second_auth_mtime,
        "authorized_keys should not be re-written"
    );
    assert_eq!(std::fs::read(&auth).unwrap(), first_auth_bytes);

    // The recreated carrier should still be there (the script skipped
    // it without scrubbing).
    assert!(
        carrier_path.exists(),
        "second-boot must not touch the carrier"
    );
}

#[test]
fn bootstrap_missing_carrier_is_strict_by_default() {
    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let out = run_bootstrap(&bootstrap_json, &enrollments_toml, &home, &[]);
    assert!(
        !out.status.success(),
        "missing carrier should fail without the optional bootstrap flag"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no bootstrap carrier found"),
        "missing-carrier failure should explain the cause; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !bootstrap_json.exists(),
        "strict missing-carrier failure must not create bootstrap.json"
    );
    assert!(
        !enrollments_toml.exists(),
        "strict missing-carrier failure must not seed enrollments.toml"
    );
}

#[test]
fn bootstrap_allow_missing_carrier_is_noop() {
    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let out = run_bootstrap_with_extra_args(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[],
        &["--allow-missing-carrier"],
    );
    assert!(
        out.status.success(),
        "optional missing-carrier run failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("optional bootstrap skipped"),
        "optional missing-carrier run should log an explicit no-op; got {combined}"
    );
    assert!(
        !bootstrap_json.exists(),
        "optional missing-carrier run must not create bootstrap.json"
    );
    assert!(
        !enrollments_toml.exists(),
        "optional missing-carrier run must not seed enrollments.toml"
    );
}

#[test]
fn bootstrap_allow_missing_carrier_still_rejects_invalid_carrier() {
    let dir = tempdir().unwrap();
    let carrier_path = dir.path().join("bad-user-data.txt");
    std::fs::write(&carrier_path, "#cloud-config\nwrite_files: [not-json]\n")
        .expect("write invalid carrier");

    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let out = run_bootstrap_with_extra_args(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_CLOUD_INIT", carrier_path.as_path())],
        &["--allow-missing-carrier"],
    );
    assert!(
        !out.status.success(),
        "optional mode must not hide malformed carriers"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("parse bootstrap"),
        "invalid carrier failure should identify parsing; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !bootstrap_json.exists(),
        "invalid carrier must not create bootstrap.json"
    );
}

#[test]
fn bootstrap_seeds_registry_from_existing_canonical_payload() {
    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let payload = sample_payload("https://ap-direct-cloudinit.example.com:4433");
    std::fs::write(
        &bootstrap_json,
        payload.to_json_bytes().expect("serialize payload"),
    )
    .expect("write canonical payload");

    let out = run_bootstrap(&bootstrap_json, &enrollments_toml, &home, &[]);
    assert!(
        out.status.success(),
        "direct canonical run failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("already provisioned"),
        "direct canonical run should keep the idempotency marker; got {combined}"
    );
    assert_one_enrollment_entry(&enrollments_toml, "ap-direct-cloudinit.example.com");
}

#[test]
fn bootstrap_skips_stale_cloud_init_instances() {
    let dir = tempdir().unwrap();
    let instances = dir.path().join("instances");
    let stale = instances.join("ah-linux-nixos-base-build").join("user-data.txt");
    let current = instances.join("ah-session-current").join("user-data.txt");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::create_dir_all(current.parent().unwrap()).unwrap();

    std::fs::write(
        &stale,
        "#cloud-config\nusers:\n- name: agent\n  groups: [sudo]\n",
    )
    .expect("write stale cloud-init user-data");
    std::thread::sleep(std::time::Duration::from_millis(20));

    let payload = sample_payload("https://ap-current-cloudinit.example.com:4433");
    let yaml = render_cloud_init_yaml(&payload).expect("render cloud-init yaml");
    std::fs::write(&current, yaml.as_bytes()).expect("write current cloud-init user-data");

    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let out = run_bootstrap(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CLOUD_INIT_ROOT", instances.as_path())],
    );
    assert!(
        out.status.success(),
        "cloud-init scan with stale instance failed: status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(bootstrap_json.exists(), "bootstrap.json not written");
    assert_one_enrollment_entry(&enrollments_toml, "ap-current-cloudinit.example.com");
    assert!(
        stale.exists(),
        "stale non-bootstrap user-data should not be scrubbed"
    );
    assert!(
        !current.exists(),
        "current bootstrap carrier should be scrubbed after pickup"
    );
}

#[test]
fn bootstrap_refuses_unknown_schema_version() {
    let dir = tempdir().unwrap();
    let carrier_path = dir.path().join("user-data.txt");

    // Build a YAML doc whose embedded JSON declares schema_version=2.
    let bad_payload = json!({
        "schema_version": 2,
        "vm_id": "ah-vm-unknown",
        "tenant_id": "acme",
        "project_id": "prod",
        "creator": {
            "ssh_authorized_key": "ssh-ed25519 AAAA",
            "ssh_user": "operator",
            "purpose": "test"
        },
        "enrollment": {
            "server_url": "https://ap-bad.example.com",
            "server_spiffe_id": "spiffe://example.org/ah/serve",
            "server_tls_pin_sha256": "deadbeef",
            "method": "jwt_token"
        }
    });
    // Wrap in the same cloud-config shape BI1's renderer produces.
    let yaml = format!(
        "#cloud-config\nwrite_files:\n- path: /var/lib/ah/bootstrap.json\n  permissions: '0600'\n  owner: ah-enroll:ah-enroll\n  content: |\n    {}\n",
        bad_payload
    );
    std::fs::write(&carrier_path, yaml).expect("write carrier");

    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let out = run_bootstrap(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_CLOUD_INIT", carrier_path.as_path())],
    );
    assert!(
        !out.status.success(),
        "schema-version mismatch must fail; got status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unknown bootstrap schema version"),
        "expected 'unknown bootstrap schema version' on stderr; got: {stderr}"
    );
    // No filesystem writes.
    assert!(
        !bootstrap_json.exists(),
        "bootstrap.json must not be written"
    );
    assert!(
        !enrollments_toml.exists(),
        "enrollments.toml must not be written"
    );
    let auth = home.join(".ssh").join("authorized_keys");
    assert!(!auth.exists(), "authorized_keys must not be written");
}

#[test]
fn bootstrap_detects_second_stage_descriptor_in_carrier() {
    // BI5 binary-level wiring: when the carrier holds a
    // SecondStageDescriptor (the first-stage shape AWS emits when the
    // full payload exceeds 16 KiB), `ah server bootstrap-from-carrier`
    // MUST recognise it as such and dispatch to the pickup branch
    // rather than mis-parse the descriptor as a BootstrapPayload.
    //
    // We set AH_BOOTSTRAP_SKIP_SECOND_STAGE_FETCH=1 to short-circuit
    // the HTTPS fetch (the round-trip itself is covered by the
    // ah-cloud-bootstrap integration tests in `tests/second_stage.rs`,
    // which spin up a self-signed mock server with a real TLS pin).
    // The binary should then fail with a marker error confirming it
    // took the descriptor branch.
    let dir = tempdir().unwrap();
    let carrier_path = dir.path().join("fwcfg-raw");

    // Build the first-stage descriptor and write it as the fw_cfg
    // carrier (the simplest shape — raw JSON, no YAML wrapper).
    let descriptor = SecondStageDescriptor::new(
        "https://ap-bi5-test.example.com:4433/api/v1/executors/bootstrap-pickup/ah-vm-bi5",
        "eyJhbGciOi.bi5.pickup.token",
        "2099-06-10T13:05:00Z",
        "0a1b2c3d4e5f6789".repeat(4),
    );
    std::fs::write(&carrier_path, descriptor.to_json_bytes().unwrap()).unwrap();

    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let mut cmd = Command::new(ah_bin());
    cmd.args([
        "server",
        "bootstrap-from-carrier",
        "--test-mode",
        "--bootstrap-json",
    ])
    .arg(&bootstrap_json)
    .arg("--enrollments-toml")
    .arg(&enrollments_toml)
    .arg("--home-dir")
    .arg(&home);
    cmd.env("AH_BOOTSTRAP_TEST_MODE", "1")
        .env("RUST_LOG", "info")
        .env("AH_BOOTSTRAP_CARRIER_FW_CFG", &carrier_path)
        .env("AH_BOOTSTRAP_SKIP_SECOND_STAGE_FETCH", "1")
        .env_remove("AH_BOOTSTRAP_CARRIER_PATH")
        .env_remove("AH_BOOTSTRAP_CARRIER_CLOUD_INIT")
        .env_remove("AH_BOOTSTRAP_CARRIER_TART")
        .env_remove("AH_BOOTSTRAP_CARRIER_NOCLOUD_ISO")
        .env_remove("AH_BOOTSTRAP_CARRIER_WINDOWS");
    let out = cmd.output().expect("spawn `ah server bootstrap-from-carrier`");

    assert!(
        !out.status.success(),
        "binary should refuse second-stage with skip-flag set; status={:?}",
        out.status
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("second-stage") || stderr.contains("SKIP_SECOND_STAGE_FETCH"),
        "expected stderr to mention second-stage detection; got: {stderr}"
    );
    // No filesystem side effects.
    assert!(
        !bootstrap_json.exists(),
        "bootstrap.json must not be written when fetch is skipped"
    );
}
