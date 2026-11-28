// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! BI2 verification tests for `ah server bootstrap-from-carrier`.
//!
//! See `milestones/Cloud-VM-Bootstrap-Wire.plan.org §BI2`.
//!
//! Tests:
//! - `bootstrap_reads_each_carrier` — drives the three carrier shapes
//!   (cloud-init NoCloud user-data, fw_cfg sysfs, virtio-fs share) and
//!   asserts the staged payload + enrollments.toml entry land on
//!   disk with the right permissions and that the carrier source is
//!   scrubbed.
//! - `bootstrap_idempotent_on_second_boot` — second invocation against
//!   a pre-existing service-owned redemption copy makes no changes and
//!   prints `"already provisioned"`.
//! - `bootstrap_recovers_after_staging_before_registry_seed_or_transient_scrub`
//!   — a crash after staging but before registry seeding/scrub must be repaired
//!   on the next oneshot run.
//! - `bootstrap_recovery_does_not_trust_service_owned_creator_key` — a later
//!   privileged run must not install a key controlled only by `ah-enroll`.
//! - `bootstrap_skips_stale_cloud_init_instances` — starting-point
//!   images may preserve old cloud-init instance directories that are
//!   not AH bootstrap carriers; bootstrap must ignore them and consume
//!   the current BI1 payload.
//! - `bootstrap_refuses_unknown_schema_version` — carrier holds
//!   `schema_version: 2`; bootstrap exits non-zero with
//!   `"unknown bootstrap schema version"` on stderr and writes nothing.
//! - `bootstrap_refuses_fresh_carrier_without_project` — mutable
//!   post-enrollment state may omit a project, but a fresh carrier may not.
//! - `bootstrap_detects_second_stage_descriptor_in_carrier` — BI5
//!   wiring: drops a `SecondStageDescriptor` into the carrier, sets
//!   `AH_BOOTSTRAP_SKIP_SECOND_STAGE_FETCH=1` to short-circuit the
//!   network fetch, and asserts the binary recognises the descriptor
//!   (rather than mis-parsing it as a `BootstrapPayload`). The actual
//!   HTTPS round-trip is exercised in
//!   `crates/ah-cloud-bootstrap/tests/second_stage.rs`.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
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
        .env_remove("AH_BOOTSTRAP_CLOUD_INIT_ROOT")
        .env_remove("AH_BOOTSTRAP_TRANSIENT_JSON_PATH");
    // Re-apply any env vars the caller passed explicitly.
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.reliable_output().expect("spawn `ah server bootstrap-from-carrier`")
}

#[cfg(unix)]
fn mode_bits(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn write_output_log(label: &str, out: &std::process::Output) -> PathBuf {
    let log_dir = PathBuf::from("target/test-logs/ah-cli");
    std::fs::create_dir_all(&log_dir).expect("create test log directory");
    let log_path = log_dir.join(format!("{label}-{}.log", uuid::Uuid::new_v4().simple()));
    std::fs::write(
        &log_path,
        format!(
            "status={:?}\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
    .expect("write test output log");
    log_path
}

fn assert_one_enrollment_entry(enrollments_toml: &Path, expected_server_url: &str) -> PathBuf {
    use sha2::{Digest as _, Sha256};

    let toml_text = std::fs::read_to_string(enrollments_toml).expect("read enrollments.toml");
    let parsed: toml::Value = toml::from_str(&toml_text).expect("parse enrollments.toml");
    let entries = parsed
        .get("enrollment")
        .and_then(|v| v.as_array())
        .expect("enrollments.toml has [[enrollment]] array");
    assert_eq!(entries.len(), 1, "expected exactly one enrollment entry");
    let entry = &entries[0];
    let normalized_url = url::Url::parse(expected_server_url).expect("valid expected server URL");
    let expected_name = format!(
        "bootstrap-{}",
        hex::encode(Sha256::digest(normalized_url.as_str().as_bytes()))
    );
    assert_eq!(
        entry.get("name").and_then(|v| v.as_str()),
        Some(expected_name.as_str()),
        "enrollment name should hash the complete normalized server URL"
    );
    assert_eq!(
        entry.get("remote-server").and_then(|v| v.as_str()),
        Some(expected_server_url),
        "registry entry must retain the complete server URL"
    );
    PathBuf::from(
        entry
            .get("bootstrap-source")
            .and_then(|value| value.as_str())
            .expect("enrollment entry must carry a `bootstrap-source` pointer for the daemon"),
    )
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

        assert_one_enrollment_entry(&enrollments_toml, "https://ap-ci.example.com:4433");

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
        assert_one_enrollment_entry(&enrollments_toml, "https://ap-fwcfg.example.com:4433");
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
        assert_one_enrollment_entry(&enrollments_toml, "https://ap-tart.example.com:4433");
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
fn bootstrap_recovery_does_not_trust_service_owned_creator_key() {
    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let payload = sample_payload("https://untrusted-staged-state.example.com:4433");
    std::fs::write(
        &bootstrap_json,
        payload.to_json_bytes().expect("serialize staged payload"),
    )
    .expect("write service-owned staged payload");

    let out = run_bootstrap(&bootstrap_json, &enrollments_toml, &home, &[]);
    let log_path = write_output_log("bootstrap-does-not-trust-staged-creator", &out);
    assert!(
        out.status.success(),
        "staged-state registry recovery failed; full output: {}",
        log_path.display()
    );
    assert_one_enrollment_entry(
        &enrollments_toml,
        "https://untrusted-staged-state.example.com:4433",
    );
    assert!(
        !home.join(".ssh/authorized_keys").exists(),
        "service-owned mutable state must not authorize a later root key installation"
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
fn bootstrap_allow_missing_carrier_rejects_inaccessible_candidate() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let dangling_carrier = dir.path().join("inaccessible-carrier.json");
    symlink(dir.path().join("missing-target.json"), &dangling_carrier)
        .expect("create dangling carrier symlink");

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
        &[("AH_BOOTSTRAP_CARRIER_PATH", dangling_carrier.as_path())],
        &["--allow-missing-carrier"],
    );
    let log_path = write_output_log("bootstrap-rejects-inaccessible-carrier", &out);
    assert!(
        !out.status.success(),
        "the missing-carrier exception must reject an explicitly configured carrier that cannot be opened without following links; log={}",
        log_path.display()
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("open carrier without following links"),
        "the failure must identify carrier access rather than treating it as absence; stderr={}; log={}",
        String::from_utf8_lossy(&out.stderr),
        log_path.display()
    );
    assert!(!bootstrap_json.exists());
    assert!(!enrollments_toml.exists());
}

#[test]
fn bootstrap_recovers_after_staging_before_registry_seed_or_transient_scrub() {
    use std::os::unix::fs::PermissionsExt as _;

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
    std::fs::set_permissions(&bootstrap_json, std::fs::Permissions::from_mode(0o644))
        .expect("make interrupted stage overly broad");

    let transient_bootstrap = dir.path().join("transient-bootstrap.json");
    std::fs::write(
        &transient_bootstrap,
        payload.to_json_bytes().expect("serialize transient payload"),
    )
    .expect("write transient payload left by interrupted staging");

    let out = run_bootstrap(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[(
            "AH_BOOTSTRAP_TRANSIENT_JSON_PATH",
            transient_bootstrap.as_path(),
        )],
    );
    let log_path = write_output_log("bootstrap-recovers-partial-stage", &out);
    assert!(
        out.status.success(),
        "partial-stage recovery failed; full output: {}",
        log_path.display()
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
    assert_one_enrollment_entry(
        &enrollments_toml,
        "https://ap-direct-cloudinit.example.com:4433",
    );
    assert!(
        !transient_bootstrap.exists(),
        "partial-stage recovery must scrub the matching transient handoff"
    );
    assert_eq!(
        mode_bits(&bootstrap_json),
        0o600,
        "recovery must repair staged credential permissions before daemon startup"
    );
    let authorized_keys = std::fs::read_to_string(home.join(".ssh/authorized_keys"))
        .expect("partial-stage recovery installs creator key");
    assert_eq!(
        authorized_keys.lines().count(),
        1,
        "recovery must install the creator key exactly once"
    );
}

#[test]
fn bootstrap_scrubs_matching_handoff_after_authoritative_state_rewrite() {
    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let transient_bootstrap = dir.path().join("transient-bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let transient_payload = sample_payload("https://post-redemption.example.com:4433");
    let mut staged_value =
        serde_json::to_value(&transient_payload).expect("serialize staged payload");
    let staged_root = staged_value.as_object_mut().expect("payload object");
    staged_root.insert(
        "org_id".to_string(),
        serde_json::Value::String("authoritative-tenant".to_string()),
    );
    staged_root.insert(
        "project_id".to_string(),
        serde_json::Value::String(String::new()),
    );
    staged_root
        .get_mut("enrollment")
        .and_then(serde_json::Value::as_object_mut)
        .expect("enrollment object")
        .remove("token");
    std::fs::write(
        &staged_bootstrap,
        serde_json::to_vec(&staged_value).expect("encode legacy staged payload"),
    )
    .expect("write legacy staged payload");
    std::fs::write(
        &transient_bootstrap,
        transient_payload.to_json_bytes().expect("serialize transient payload"),
    )
    .expect("write transient payload");

    let out = run_bootstrap(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[(
            "AH_BOOTSTRAP_TRANSIENT_JSON_PATH",
            transient_bootstrap.as_path(),
        )],
    );
    let log_path = write_output_log("bootstrap-scrubs-after-authoritative-rewrite", &out);
    assert!(
        out.status.success(),
        "stale-image recovery failed; full output: {}",
        log_path.display()
    );
    assert!(
        !transient_bootstrap.exists(),
        "a handoff bound by VM id, endpoint, creator, and token JTI must be scrubbed after redemption"
    );
}

/// A different launch's payload on a retained volume (Runtime Selection § 5,
/// decision L, approved 2026-11-26 by operator, relayed by fm-mgr): the volume
/// keeps its staged state and registry, and the new launcher document's creator
/// key is still installed, so the operator is never locked out.
#[test]
fn bootstrap_keeps_staged_state_and_installs_the_new_launchs_creator_key() {
    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let transient_bootstrap = dir.path().join("transient-bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let staged_payload = sample_payload("https://staged.example.com:4433");
    let mut transient_payload = sample_payload("https://new-launch.example.com:4433");
    transient_payload.creator.ssh_authorized_key =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAInewlaunchkey".to_string();
    let staged_bytes = staged_payload.to_json_bytes().expect("serialize staged payload");
    std::fs::write(&staged_bootstrap, &staged_bytes).expect("write staged payload");
    std::fs::write(
        &transient_bootstrap,
        transient_payload.to_json_bytes().expect("serialize transient payload"),
    )
    .expect("write transient payload");

    let out = run_bootstrap(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[(
            "AH_BOOTSTRAP_TRANSIENT_JSON_PATH",
            transient_bootstrap.as_path(),
        )],
    );
    let log_path = write_output_log("bootstrap-different-payload-on-retained-volume", &out);
    assert!(
        out.status.success(),
        "a different payload on a retained volume must not fail the unit; full output: {}",
        log_path.display()
    );
    assert_eq!(
        std::fs::read(&staged_bootstrap).expect("staged payload remains"),
        staged_bytes,
        "the volume keeps its staged payload"
    );
    assert_one_enrollment_entry(&enrollments_toml, "https://staged.example.com:4433");
    let keys = std::fs::read_to_string(home.join(".ssh/authorized_keys"))
        .expect("the new launch's creator key is installed");
    assert!(
        keys.contains("AAAAC3NzaC1lZDI1NTE5AAAAInewlaunchkey"),
        "keys: {keys}"
    );
    assert!(
        !keys.contains("example-bi2-test"),
        "the staged payload's key is never installed from service-owned state: {keys}"
    );
    assert!(
        !transient_bootstrap.exists(),
        "the root-owned handoff is scrubbed so that it is not retried on every boot"
    );
}

/// `--creator-key-only` is the selection-independent step of the appliance
/// (decision G, approved 2026-11-26 by operator, relayed by fm-mgr): it installs
/// the creator key and does nothing else, so a boot whose selection was refused
/// still lets the operator log in.
#[test]
fn creator_key_only_installs_the_key_and_leaves_the_rest_to_the_enrolling_step() {
    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let transient_bootstrap = dir.path().join("transient-bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let payload = sample_payload("https://first-launch.example.com:4433");
    let bytes = payload.to_json_bytes().expect("serialize payload");
    std::fs::write(&transient_bootstrap, &bytes).expect("write transient payload");
    let envs = [(
        "AH_BOOTSTRAP_TRANSIENT_JSON_PATH",
        transient_bootstrap.as_path(),
    )];

    for round in 0..2 {
        let out = run_bootstrap_with_extra_args(
            &staged_bootstrap,
            &enrollments_toml,
            &home,
            &envs,
            &["--creator-key-only"],
        );
        let log_path = write_output_log(&format!("creator-key-only-{round}"), &out);
        assert!(
            out.status.success(),
            "round {round}; full output: {}",
            log_path.display()
        );
    }
    let keys = std::fs::read_to_string(home.join(".ssh/authorized_keys")).expect("key installed");
    assert_eq!(
        keys.lines().filter(|l| l.contains("example-bi2-test")).count(),
        1,
        "installing twice must not duplicate the key: {keys}"
    );
    assert_eq!(
        std::fs::read(&transient_bootstrap).expect("handoff remains for the enrolling step"),
        bytes,
        "the key step must not consume the credential the enrolling step needs"
    );
    assert!(!staged_bootstrap.exists(), "the key step stages nothing");
    assert!(!enrollments_toml.exists(), "the key step enrolls nothing");
}

#[test]
fn creator_key_only_without_a_carrier_is_a_no_op() {
    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    // Service-owned staged state alone never authorizes a key (see
    // `bootstrap_recovery_does_not_trust_service_owned_creator_key`).
    std::fs::write(
        &staged_bootstrap,
        sample_payload("https://staged.example.com:4433").to_json_bytes().unwrap(),
    )
    .unwrap();
    let empty_root = dir.path().join("no-instances");
    std::fs::create_dir_all(&empty_root).unwrap();

    let out = run_bootstrap_with_extra_args(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CLOUD_INIT_ROOT", empty_root.as_path())],
        &["--creator-key-only"],
    );
    let log_path = write_output_log("creator-key-only-no-carrier", &out);
    assert!(out.status.success(), "full output: {}", log_path.display());
    assert!(!home.join(".ssh/authorized_keys").exists());
}

#[test]
fn bootstrap_stages_transient_handoff_into_service_owned_state_directory() {
    let dir = tempdir().unwrap();
    let handoff_parent = dir.path().join("transient-var-lib-ah");
    let state = dir.path().join("var-lib-ah").join("enrollment-daemon");
    std::fs::create_dir_all(&handoff_parent).unwrap();
    std::fs::create_dir_all(&state).unwrap();

    let transient_bootstrap = handoff_parent.join("bootstrap.json");
    let staged_bootstrap = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let cloud_init_root = dir.path().join("cloud-instances");
    let cloud_init_instance = cloud_init_root.join("current-instance");
    let cloud_init_user_data = cloud_init_instance.join("user-data.txt");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&cloud_init_instance).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    let payload = sample_payload("https://ap-transient-handoff.example.com:4433");
    std::fs::write(
        &transient_bootstrap,
        payload.to_json_bytes().expect("serialize transient payload"),
    )
    .expect("write transient bootstrap payload");
    std::fs::write(
        &cloud_init_user_data,
        render_cloud_init_yaml(&payload).expect("render duplicate cloud-init carrier"),
    )
    .expect("write duplicate cloud-init carrier");

    let out = run_bootstrap(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[
            (
                "AH_BOOTSTRAP_TRANSIENT_JSON_PATH",
                transient_bootstrap.as_path(),
            ),
            ("AH_BOOTSTRAP_CLOUD_INIT_ROOT", cloud_init_root.as_path()),
        ],
    );
    let log_path = write_output_log("bootstrap-stages-transient-handoff", &out);

    assert!(
        out.status.success(),
        "transient handoff staging failed; full output: {}",
        log_path.display()
    );
    assert!(
        !transient_bootstrap.exists(),
        "transient bootstrap handoff must be scrubbed after staging"
    );
    assert!(
        cloud_init_user_data.exists(),
        "the canonical transient handoff must take precedence over retained cloud-init metadata"
    );
    assert!(
        staged_bootstrap.is_file(),
        "redemption copy must be persisted in the service-owned state directory"
    );
    assert_eq!(mode_bits(&staged_bootstrap), 0o600);
    assert_eq!(
        assert_one_enrollment_entry(
            &enrollments_toml,
            "https://ap-transient-handoff.example.com:4433",
        ),
        staged_bootstrap,
        "the daemon must never retain the read-only transient handoff as bootstrap_source"
    );
}

#[test]
fn bootstrap_does_not_follow_precreated_legacy_temp_symlink() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let legacy_tmp = state.join("bootstrap.json.tmp");
    let sentinel = dir.path().join("sentinel");
    let enrollments_toml = state.join("enrollments.toml");
    let carrier = dir.path().join("carrier.json");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    std::fs::write(&sentinel, b"must-not-change").expect("write sentinel");
    symlink(&sentinel, &legacy_tmp).expect("create legacy temp symlink");
    let payload = sample_payload("https://safe-temp.example.com:4433");
    std::fs::write(
        &carrier,
        payload.to_json_bytes().expect("serialize carrier"),
    )
    .expect("write carrier");

    let out = run_bootstrap(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_TART", carrier.as_path())],
    );
    let log_path = write_output_log("bootstrap-secure-temp", &out);
    assert!(
        out.status.success(),
        "secure staging failed; full output: {}",
        log_path.display()
    );
    assert_eq!(
        std::fs::read(&sentinel).expect("read sentinel"),
        b"must-not-change",
        "the privileged writer must not follow a precreated temp symlink"
    );
    assert!(staged_bootstrap.is_file());
    assert!(legacy_tmp.is_symlink());
    let unexpected_temps: Vec<_> = std::fs::read_dir(&state)
        .expect("read state directory")
        .map(|entry| entry.expect("read state entry").file_name())
        .filter(|name| {
            let name = name.to_string_lossy();
            name.starts_with(".bootstrap.json.") && name.ends_with(".tmp")
        })
        .collect();
    assert!(
        unexpected_temps.is_empty(),
        "successful staging must not leave random temp files: {unexpected_temps:?}"
    );
}

#[test]
fn bootstrap_does_not_follow_precreated_registry_temp_symlink() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let legacy_registry_tmp = state.join("enrollments.toml.tmp");
    let sentinel = dir.path().join("registry-temp-sentinel");
    let carrier = dir.path().join("carrier.json");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    std::fs::write(&sentinel, b"must-not-change").expect("write sentinel");
    symlink(&sentinel, &legacy_registry_tmp).expect("create legacy registry temp symlink");
    std::fs::write(
        &carrier,
        sample_payload("https://safe-registry-temp.example.com:4433")
            .to_json_bytes()
            .expect("serialize carrier"),
    )
    .expect("write carrier");

    let out = run_bootstrap(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_TART", carrier.as_path())],
    );
    let log_path = write_output_log("bootstrap-secure-registry-temp", &out);
    assert!(
        out.status.success(),
        "secure registry staging failed; full output: {}",
        log_path.display()
    );
    assert_eq!(
        std::fs::read(&sentinel).expect("read sentinel"),
        b"must-not-change",
        "the privileged registry writer must not follow the legacy fixed temp symlink"
    );
    assert!(legacy_registry_tmp.is_symlink());
    assert!(enrollments_toml.is_file());
    let unexpected_temps: Vec<_> = std::fs::read_dir(&state)
        .expect("read state directory")
        .map(|entry| entry.expect("read state entry").file_name())
        .filter(|name| {
            let name = name.to_string_lossy();
            name.starts_with(".enrollments.toml.") && name.ends_with(".tmp")
        })
        .collect();
    assert!(
        unexpected_temps.is_empty(),
        "successful registry staging must not leave random temp files: {unexpected_temps:?}"
    );
}

#[test]
fn bootstrap_rejects_symlinked_enrollment_registry() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let carrier = dir.path().join("carrier.json");
    std::fs::write(
        &carrier,
        sample_payload("https://registry-symlink.example.com:4433")
            .to_json_bytes()
            .expect("serialize carrier"),
    )
    .expect("write carrier");

    let first = run_bootstrap(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_TART", carrier.as_path())],
    );
    let first_log = write_output_log("bootstrap-create-registry-before-symlink", &first);
    assert!(
        first.status.success(),
        "initial registry creation failed; full output: {}",
        first_log.display()
    );
    let sentinel = dir.path().join("registry-sentinel.toml");
    std::fs::rename(&enrollments_toml, &sentinel).expect("move registry to sentinel");
    let sentinel_bytes = std::fs::read(&sentinel).expect("read registry sentinel");
    symlink(&sentinel, &enrollments_toml).expect("symlink enrollment registry");

    let second = run_bootstrap(&staged_bootstrap, &enrollments_toml, &home, &[]);
    let second_log = write_output_log("bootstrap-rejects-registry-symlink", &second);
    assert!(
        !second.status.success(),
        "recovery must reject a symlinked enrollment registry; full output: {}",
        second_log.display()
    );
    assert_eq!(
        std::fs::read(&sentinel).expect("read registry sentinel after rejection"),
        sentinel_bytes,
        "recovery must not modify a symlinked registry target"
    );
    assert!(enrollments_toml.is_symlink());
}

#[test]
fn bootstrap_rejects_symlinked_staged_payload() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let sentinel = dir.path().join("sentinel-bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let sentinel_bytes = sample_payload("https://symlink-target.example.com:4433")
        .to_json_bytes()
        .expect("serialize sentinel payload");
    std::fs::write(&sentinel, &sentinel_bytes).expect("write sentinel payload");
    symlink(&sentinel, &staged_bootstrap).expect("symlink staged payload");

    let out = run_bootstrap(&staged_bootstrap, &enrollments_toml, &home, &[]);
    let log_path = write_output_log("bootstrap-rejects-symlinked-stage", &out);
    assert!(
        !out.status.success(),
        "a privileged recovery must reject a symlinked staged payload; full output: {}",
        log_path.display()
    );
    assert_eq!(
        std::fs::read(&sentinel).expect("read sentinel"),
        sentinel_bytes,
        "recovery must not chmod, chown, or rewrite a symlink target"
    );
    assert!(!enrollments_toml.exists());
}

#[test]
fn bootstrap_rejects_hardlinked_staged_payload() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let sentinel = dir.path().join("sentinel-bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let sentinel_bytes = sample_payload("https://hardlink-target.example.com:4433")
        .to_json_bytes()
        .expect("serialize sentinel payload");
    std::fs::write(&sentinel, &sentinel_bytes).expect("write sentinel payload");
    std::fs::set_permissions(&sentinel, std::fs::Permissions::from_mode(0o644))
        .expect("set sentinel mode");
    std::fs::hard_link(&sentinel, &staged_bootstrap).expect("hard-link staged payload");

    let out = run_bootstrap(&staged_bootstrap, &enrollments_toml, &home, &[]);
    let log_path = write_output_log("bootstrap-rejects-hardlinked-stage", &out);
    assert!(
        !out.status.success(),
        "a privileged recovery must reject a hard-linked staged payload; full output: {}",
        log_path.display()
    );
    assert_eq!(
        std::fs::read(&sentinel).expect("read sentinel"),
        sentinel_bytes,
        "recovery must not rewrite a hard-link target"
    );
    assert_eq!(
        mode_bits(&sentinel),
        0o644,
        "recovery must reject the alias before changing inode permissions"
    );
    assert!(!enrollments_toml.exists());
}

#[test]
fn bootstrap_does_not_follow_authorized_keys_symlink() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    let home = dir.path().join("home");
    let ssh_dir = home.join(".ssh");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&ssh_dir).unwrap();
    let staged_bootstrap = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let carrier = dir.path().join("carrier.json");
    let sentinel = dir.path().join("sentinel");
    std::fs::write(&sentinel, b"must-not-change\n").expect("write sentinel");
    symlink(&sentinel, ssh_dir.join("authorized_keys")).expect("symlink authorized_keys");
    std::fs::write(
        &carrier,
        sample_payload("https://authorized-keys-symlink.example.com:4433")
            .to_json_bytes()
            .expect("serialize carrier"),
    )
    .expect("write carrier");

    let out = run_bootstrap(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_TART", carrier.as_path())],
    );
    let log_path = write_output_log("bootstrap-rejects-authorized-keys-symlink", &out);
    assert!(
        out.status.success(),
        "break-glass key failure is diagnostic, not enrollment-fatal; full output: {}",
        log_path.display()
    );
    assert_eq!(
        std::fs::read(&sentinel).expect("read sentinel"),
        b"must-not-change\n",
        "the privileged bootstrap writer must not follow an authorized_keys symlink"
    );
    assert!(enrollments_toml.is_file());
}

#[test]
fn bootstrap_does_not_follow_ssh_directory_symlink() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let state = dir.path().join("state");
    let home = dir.path().join("home");
    let redirected_ssh = dir.path().join("redirected-ssh");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&redirected_ssh).unwrap();
    let redirected_auth = redirected_ssh.join("authorized_keys");
    std::fs::write(&redirected_auth, b"must-not-change\n").expect("write redirected sentinel");
    symlink(&redirected_ssh, home.join(".ssh")).expect("symlink .ssh directory");

    let staged_bootstrap = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let carrier = dir.path().join("carrier.json");
    std::fs::write(
        &carrier,
        sample_payload("https://ssh-directory-symlink.example.com:4433")
            .to_json_bytes()
            .expect("serialize carrier"),
    )
    .expect("write carrier");

    let out = run_bootstrap(
        &staged_bootstrap,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_TART", carrier.as_path())],
    );
    let log_path = write_output_log("bootstrap-rejects-ssh-directory-symlink", &out);
    assert!(
        out.status.success(),
        "break-glass key failure is diagnostic, not enrollment-fatal; full output: {}",
        log_path.display()
    );
    assert_eq!(
        std::fs::read(&redirected_auth).expect("read redirected sentinel"),
        b"must-not-change\n",
        "the privileged bootstrap writer must pin the real .ssh directory"
    );
    assert!(enrollments_toml.is_file());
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
    assert_one_enrollment_entry(
        &enrollments_toml,
        "https://ap-current-cloudinit.example.com:4433",
    );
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
        "org_id": "acme",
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
        "#cloud-config\nwrite_files:\n- path: /var/lib/ah/bootstrap.json\n  permissions: '0600'\n  owner: root:root\n  content: |\n    {}\n",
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
fn bootstrap_refuses_fresh_carrier_without_project() {
    let dir = tempdir().unwrap();
    let carrier_path = dir.path().join("bootstrap.json");
    let mut carrier =
        serde_json::to_value(sample_payload("https://ap-missing-project.example.com"))
            .expect("serialize payload");
    carrier.as_object_mut().expect("payload object").remove("project_id");
    std::fs::write(
        &carrier_path,
        serde_json::to_vec(&carrier).expect("encode carrier"),
    )
    .expect("write carrier");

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
    let log_path = write_output_log("bootstrap-rejects-fresh-missing-project", &out);
    assert!(
        !out.status.success(),
        "fresh carrier without project_id must fail; full output: {}",
        log_path.display()
    );
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("fresh bootstrap carrier project_id must be non-empty"),
        "failure must identify the invalid fresh-carrier field; full output: {}",
        log_path.display()
    );
    assert!(
        carrier_path.exists(),
        "rejected carrier must not be scrubbed"
    );
    assert!(
        !bootstrap_json.exists(),
        "rejected carrier must not be staged"
    );
    assert!(
        !enrollments_toml.exists(),
        "rejected carrier must not seed enrollment state"
    );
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
    let out = cmd.reliable_output().expect("spawn `ah server bootstrap-from-carrier`");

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
