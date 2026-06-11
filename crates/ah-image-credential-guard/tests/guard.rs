// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! BI4 (Cloud-VM-Bootstrap-Wire) guard tests.
//!
//! Each test synthesizes a minimal fixture tree under a [`tempfile::TempDir`]
//! mirroring the layout of a mounted image root and runs both the library
//! API (`scan_mounted_image`) and the CLI binary against it. The CLI tests
//! assert the structured `baked_credential_detected` stderr the Packer
//! post-processor parses.

use std::fs;
use std::path::Path;

use ah_image_credential_guard::{CredentialArtifact, scan_mounted_image};
use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

/// Convenience: create a directory and return its path.
fn mkdir(parent: &Path, name: &str) -> std::path::PathBuf {
    let p = parent.join(name);
    fs::create_dir_all(&p).expect("create dir");
    p
}

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write fixture");
}

fn clean_image() -> TempDir {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    // Empty home/.ssh/authorized_keys for admin (the spec allows this).
    write(&root.join("home/admin/.ssh/authorized_keys"), "");
    // /etc/shadow with locked admin password (`!`).
    write(
        &root.join("etc/shadow"),
        "root:!:19000:0:99999:7:::\nadmin:!:19000:0:99999:7:::\n",
    );
    // /etc/ssh exists but no private keys.
    mkdir(root, "etc/ssh");
    write(
        &root.join("etc/ssh/ssh_host_ed25519_key.pub"),
        "ssh-ed25519 AAAA...",
    );
    // Empty bootstrap.json is acceptable (size 0).
    write(&root.join("var/lib/ah/bootstrap.json"), "");
    // Empty enrollments.toml (no entries).
    write(
        &root.join("var/lib/ah/enrollment-daemon/enrollments.toml"),
        "# no entries baked in\n",
    );
    temp
}

fn bin() -> Command {
    Command::cargo_bin("ah-image-credential-guard").expect("locate binary")
}

#[test]
fn guard_passes_clean_image() {
    let image = clean_image();
    let findings = scan_mounted_image(image.path()).expect("scan succeeds");
    assert!(
        findings.is_empty(),
        "clean image should yield no findings, got: {findings:?}"
    );

    bin().args(["scan"]).arg(image.path()).assert().success();
}

#[test]
fn guard_rejects_baked_authorized_keys() {
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("root/.ssh/authorized_keys"),
        "ssh-ed25519 AAAA leaked-key creator@host\n",
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    assert_eq!(findings.len(), 1, "expected one finding, got {findings:?}");
    match &findings[0] {
        CredentialArtifact::AuthorizedKeys { account, path } => {
            assert_eq!(account, "root");
            assert!(path.ends_with("root/.ssh/authorized_keys"), "path={path:?}");
        }
        other => panic!("unexpected finding: {other:?}"),
    }

    bin()
        .args(["scan"])
        .arg(root)
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_credential_detected"))
        .stderr(predicate::str::contains("authorized_keys"))
        .stderr(predicate::str::contains("root/.ssh/authorized_keys"));
}

#[test]
fn guard_detects_set_admin_password_in_shadow() {
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("etc/shadow"),
        // admin has a real bcrypt-shape hash; root stays locked.
        "root:!:19000:0:99999:7:::\nadmin:$6$saltsalt$0123456789abcdef:19000:0:99999:7:::\n",
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    assert_eq!(findings.len(), 1, "got {findings:?}");
    assert!(matches!(
        findings[0],
        CredentialArtifact::SetAdminPassword { ref account, .. } if account == "admin"
    ));

    bin()
        .args(["scan"])
        .arg(root)
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("set_admin_password"));
}

#[test]
fn guard_detects_baked_host_key() {
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("etc/ssh/ssh_host_ed25519_key"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nfake\n-----END OPENSSH PRIVATE KEY-----\n",
    );
    write(
        &root.join("etc/ssh/ssh_host_rsa_key"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nfake-rsa\n-----END OPENSSH PRIVATE KEY-----\n",
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    assert_eq!(findings.len(), 2, "got {findings:?}");
    for finding in &findings {
        assert!(matches!(
            finding,
            CredentialArtifact::BakedSshHostKey { .. }
        ));
    }

    bin()
        .args(["scan"])
        .arg(root)
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_ssh_host_key"));
}

#[test]
fn guard_detects_nonzero_bootstrap_json() {
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("var/lib/ah/bootstrap.json"),
        r#"{"schema_version":1,"creator_authorized_keys":"ssh-ed25519 AAAA"}"#,
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    assert_eq!(findings.len(), 1, "got {findings:?}");
    assert!(matches!(
        findings[0],
        CredentialArtifact::NonZeroBootstrapState { .. }
    ));

    bin()
        .args(["scan"])
        .arg(root)
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("non_zero_bootstrap_state"));
}

#[test]
fn guard_detects_enrollments_toml_entries() {
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("var/lib/ah/enrollment-daemon/enrollments.toml"),
        "[[entry]]\nname = \"prod\"\nserver = \"https://controller.example\"\n",
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    assert_eq!(findings.len(), 1, "got {findings:?}");
    assert!(matches!(
        findings[0],
        CredentialArtifact::EnrollmentsTomlEntry { .. }
    ));

    bin()
        .args(["scan"])
        .arg(root)
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("enrollments_toml_entry"));
}

#[test]
fn guard_detects_identity_materials_in_state_dir() {
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("var/lib/agent-harbor/enrollment-daemon/prod/identity.pem"),
        "-----BEGIN CERTIFICATE-----\nfake-svid\n-----END CERTIFICATE-----\n",
    );
    write(
        &root.join("var/lib/agent-harbor/enrollment-daemon/prod/identity.key"),
        "-----BEGIN PRIVATE KEY-----\nfake-key\n-----END PRIVATE KEY-----\n",
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    assert_eq!(findings.len(), 2, "got {findings:?}");
    for finding in &findings {
        assert!(matches!(
            finding,
            CredentialArtifact::BakedIdentityMaterial { .. }
        ));
    }

    bin()
        .args(["scan"])
        .arg(root)
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_identity_material"));
}

#[test]
fn guard_oci_layer_tar_is_scanned() {
    // Build a small tarball that contains a baked authorized_keys file.
    let temp = tempfile::tempdir().expect("tempdir");
    let archive_path = temp.path().join("layer.tar");
    {
        let file = fs::File::create(&archive_path).expect("create archive");
        let mut builder = tar::Builder::new(file);

        let mut header = tar::Header::new_gnu();
        let payload = b"ssh-ed25519 AAAA leaked-via-oci\n";
        header.set_size(payload.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        builder
            .append_data(&mut header, "root/.ssh/authorized_keys", &payload[..])
            .expect("append entry");
        builder.finish().expect("finalise tar");
    }

    bin()
        .args(["scan", "--oci-layer"])
        .arg(&archive_path)
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_credential_detected"))
        .stderr(predicate::str::contains("authorized_keys"));
}
