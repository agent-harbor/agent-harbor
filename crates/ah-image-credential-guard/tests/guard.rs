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
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_image_credential_guard::{
    CredentialArtifact, OciArchiveLimits, ScanOptions, scan_mounted_image, scan_mounted_image_with,
    scan_oci_layer_archive, scan_oci_layer_archive_with,
};
use assert_cmd::Command;
use assert_cmd::assert::Assert;
use flate2::Compression;
use flate2::write::GzEncoder;
use predicates::prelude::*;
use tar::EntryType;
use tempfile::TempDir;

struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        static NEXT_LOG_ID: AtomicU64 = AtomicU64::new(0);

        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-image-credential-guard");
        fs::create_dir_all(&directory).expect("create credential-guard test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test log timestamp after Unix epoch")
            .as_nanos();
        let id = NEXT_LOG_ID.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            "{test_name}-{}-{timestamp}-{id}.log",
            std::process::id()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique credential-guard test log");
        let mut log = Self { file, path };
        log.record(format!("test={test_name}"));
        log
    }

    fn record(&mut self, value: impl std::fmt::Display) {
        writeln!(self.file, "{value}").expect("write credential-guard test log");
    }

    fn record_output(&mut self, output: &Output) {
        self.record(format!("status={}", output.status));
        self.record(format!(
            "stdout={:?}",
            String::from_utf8_lossy(&output.stdout)
        ));
        self.record(format!(
            "stderr={:?}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let bytes = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                io::stderr().lock(),
                "test log: {} ({bytes} bytes)",
                self.path.display()
            );
        }
    }
}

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

fn logged_assert(command: &mut Command, log: &mut TestLog) -> Assert {
    let assert = command.assert();
    log.record_output(assert.get_output());
    assert
}

#[derive(Clone, Copy)]
struct ArchiveEntry<'a> {
    path: &'a [u8],
    entry_type: EntryType,
    link_target: Option<&'a [u8]>,
    contents: &'a [u8],
}

impl<'a> ArchiveEntry<'a> {
    fn file(path: &'a [u8], contents: &'a [u8]) -> Self {
        Self {
            path,
            entry_type: EntryType::Regular,
            link_target: None,
            contents,
        }
    }

    fn directory(path: &'a [u8]) -> Self {
        Self {
            path,
            entry_type: EntryType::Directory,
            link_target: None,
            contents: &[],
        }
    }

    fn symlink(path: &'a [u8], target: &'a [u8]) -> Self {
        Self {
            path,
            entry_type: EntryType::Symlink,
            link_target: Some(target),
            contents: &[],
        }
    }

    fn hardlink(path: &'a [u8], target: &'a [u8]) -> Self {
        Self {
            path,
            entry_type: EntryType::Link,
            link_target: Some(target),
            contents: &[],
        }
    }

    fn special(path: &'a [u8], entry_type: EntryType) -> Self {
        Self {
            path,
            entry_type,
            link_target: None,
            contents: &[],
        }
    }

    fn metadata(entry_type: EntryType, contents: &'a [u8]) -> Self {
        Self {
            path: b"PaxHeader",
            entry_type,
            link_target: None,
            contents,
        }
    }
}

fn append_archive_entries<W: Write>(builder: &mut tar::Builder<W>, entries: &[ArchiveEntry<'_>]) {
    for entry in entries {
        assert!(
            entry.path.len() <= 100,
            "test archive path must fit in the tar name field"
        );
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry.entry_type);
        header.set_size(entry.contents.len() as u64);
        header.set_mode(if entry.entry_type.is_dir() {
            0o755
        } else {
            0o600
        });
        if entry.entry_type.is_gnu_sparse() {
            header
                .as_gnu_mut()
                .expect("GNU sparse test entry uses GNU header")
                .set_real_size(entry.contents.len() as u64);
        }
        if let Some(target) = entry.link_target {
            header.set_link_name_literal(target).expect("set literal archive link target");
        }
        header.as_mut_bytes()[..100].fill(0);
        header.as_mut_bytes()[..entry.path.len()].copy_from_slice(entry.path);
        header.set_cksum();
        builder.append(&header, entry.contents).expect("append raw archive entry");
    }
}

fn write_archive(path: &Path, entries: &[ArchiveEntry<'_>]) {
    let file = File::create(path).expect("create test archive");
    let mut builder = tar::Builder::new(file);
    append_archive_entries(&mut builder, entries);
    builder.finish().expect("finish test archive");
}

fn write_gzip_archive(path: &Path, entries: &[ArchiveEntry<'_>]) {
    let file = File::create(path).expect("create gzip test archive");
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = tar::Builder::new(encoder);
    append_archive_entries(&mut builder, entries);
    builder.finish().expect("finish inner tar stream");
    let encoder = builder.into_inner().expect("recover gzip encoder");
    encoder.finish().expect("finish gzip stream");
}

fn pax_record(key: &str, value: &[u8]) -> Vec<u8> {
    let mut digits = 1usize;
    loop {
        let length = digits + 1 + key.len() + 1 + value.len() + 1;
        let actual_digits = length.to_string().len();
        if actual_digits == digits {
            let mut record = format!("{length} {key}=").into_bytes();
            record.extend_from_slice(value);
            record.push(b'\n');
            assert_eq!(record.len(), length, "PAX test record length");
            return record;
        }
        digits = actual_digits;
    }
}

fn scan_archive_error(path: &Path, log: &mut TestLog) -> String {
    match scan_oci_layer_archive(path) {
        Ok(findings) => {
            log.record(format!("unexpected findings={findings:?}"));
            panic!("malicious archive unexpectedly scanned successfully: {findings:?}");
        }
        Err(error) => {
            let message = error.to_string();
            log.record(format!("error={message}"));
            message
        }
    }
}

fn scan_archive_error_with(path: &Path, options: &ScanOptions, log: &mut TestLog) -> String {
    match scan_oci_layer_archive_with(path, options) {
        Ok(findings) => {
            log.record(format!("unexpected findings={findings:?}"));
            panic!("malicious archive unexpectedly scanned successfully: {findings:?}");
        }
        Err(error) => {
            let message = error.to_string();
            log.record(format!("error={message}"));
            message
        }
    }
}

#[test]
fn guard_passes_clean_image() {
    let mut log = TestLog::new("guard_passes_clean_image");
    let image = clean_image();
    let findings = scan_mounted_image(image.path()).expect("scan succeeds");
    log.record(format!("findings={findings:?}"));
    assert!(
        findings.is_empty(),
        "clean image should yield no findings, got: {findings:?}"
    );

    let mut command = bin();
    command.args(["scan"]).arg(image.path());
    logged_assert(&mut command, &mut log).success();
}

#[test]
fn guard_rejects_baked_authorized_keys() {
    let mut log = TestLog::new("guard_rejects_baked_authorized_keys");
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("root/.ssh/authorized_keys"),
        "ssh-ed25519 AAAA leaked-key creator@host\n",
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    log.record(format!("findings={findings:?}"));
    assert_eq!(findings.len(), 1, "expected one finding, got {findings:?}");
    match &findings[0] {
        CredentialArtifact::AuthorizedKeys { account, path } => {
            assert_eq!(account, "root");
            assert!(path.ends_with("root/.ssh/authorized_keys"), "path={path:?}");
        }
        other => panic!("unexpected finding: {other:?}"),
    }

    let mut command = bin();
    command.args(["scan"]).arg(root);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_credential_detected"))
        .stderr(predicate::str::contains("authorized_keys"))
        .stderr(predicate::str::contains("root/.ssh/authorized_keys"));
}

#[test]
fn guard_detects_set_admin_password_in_shadow() {
    let mut log = TestLog::new("guard_detects_set_admin_password_in_shadow");
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("etc/shadow"),
        // admin has a real bcrypt-shape hash; root stays locked.
        "root:!:19000:0:99999:7:::\nadmin:$6$saltsalt$0123456789abcdef:19000:0:99999:7:::\n",
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    log.record(format!("findings={findings:?}"));
    assert_eq!(findings.len(), 1, "got {findings:?}");
    assert!(matches!(
        findings[0],
        CredentialArtifact::SetAdminPassword { ref account, .. } if account == "admin"
    ));

    let mut command = bin();
    command.args(["scan"]).arg(root);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("set_admin_password"));
}

#[test]
fn guard_detects_baked_host_key() {
    let mut log = TestLog::new("guard_detects_baked_host_key");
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
    log.record(format!("findings={findings:?}"));
    assert_eq!(findings.len(), 2, "got {findings:?}");
    for finding in &findings {
        assert!(matches!(
            finding,
            CredentialArtifact::BakedSshHostKey { .. }
        ));
    }

    let mut command = bin();
    command.args(["scan"]).arg(root);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_ssh_host_key"));
}

#[test]
fn guard_detects_nonzero_bootstrap_json() {
    let mut log = TestLog::new("guard_detects_nonzero_bootstrap_json");
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("var/lib/ah/bootstrap.json"),
        r#"{"schema_version":1,"creator_authorized_keys":"ssh-ed25519 AAAA"}"#,
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    log.record(format!("findings={findings:?}"));
    assert_eq!(findings.len(), 1, "got {findings:?}");
    assert!(matches!(
        findings[0],
        CredentialArtifact::NonZeroBootstrapState { .. }
    ));

    let mut command = bin();
    command.args(["scan"]).arg(root);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("non_zero_bootstrap_state"));
}

#[test]
fn guard_detects_enrollments_toml_entries() {
    let mut log = TestLog::new("guard_detects_enrollments_toml_entries");
    let image = clean_image();
    let root = image.path();
    write(
        &root.join("var/lib/ah/enrollment-daemon/enrollments.toml"),
        "[[entry]]\nname = \"prod\"\nserver = \"https://controller.example\"\n",
    );

    let findings = scan_mounted_image(root).expect("scan succeeds");
    log.record(format!("findings={findings:?}"));
    assert_eq!(findings.len(), 1, "got {findings:?}");
    assert!(matches!(
        findings[0],
        CredentialArtifact::EnrollmentsTomlEntry { .. }
    ));

    let mut command = bin();
    command.args(["scan"]).arg(root);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("enrollments_toml_entry"));
}

#[test]
fn guard_detects_identity_materials_in_state_dir() {
    let mut log = TestLog::new("guard_detects_identity_materials_in_state_dir");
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
    log.record(format!("findings={findings:?}"));
    assert_eq!(findings.len(), 2, "got {findings:?}");
    for finding in &findings {
        assert!(matches!(
            finding,
            CredentialArtifact::BakedIdentityMaterial { .. }
        ));
    }

    let mut command = bin();
    command.args(["scan"]).arg(root);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_identity_material"));
}

#[test]
fn guard_oci_layer_tar_is_scanned() {
    let mut log = TestLog::new("guard_oci_layer_tar_is_scanned");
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

    let mut command = bin();
    command.args(["scan", "--oci-layer"]).arg(&archive_path);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_credential_detected"))
        .stderr(predicate::str::contains("authorized_keys"));
}

/// Verifies OCI producers may include `.` and `./` root directory entries.
///
/// @tag image-credential-guard
/// @tag compatibility
/// @tag integration
#[test]
fn guard_accepts_root_directory_entries_as_noops() {
    let mut log = TestLog::new("guard_accepts_root_directory_entries_as_noops");
    let archive_dir = tempfile::tempdir().expect("root-entry archive directory");
    let archive_path = archive_dir.path().join("root-entries.tar");
    write_archive(
        &archive_path,
        &[
            ArchiveEntry::directory(b"."),
            ArchiveEntry::directory(b"./"),
            ArchiveEntry::file(b"unrelated", b"clean\n"),
        ],
    );

    let findings = scan_oci_layer_archive(&archive_path).expect("scan root directory entries");
    log.record(format!("findings={findings:?}"));
    assert!(findings.is_empty(), "root entries changed scan semantics");

    let mut command = bin();
    command.args(["scan", "--oci-layer"]).arg(&archive_path);
    logged_assert(&mut command, &mut log).success();

    let invalid_path = archive_dir.path().join("root-file.tar");
    write_archive(&invalid_path, &[ArchiveEntry::file(b"./", b"")]);
    let error = scan_archive_error(&invalid_path, &mut log);
    assert!(
        error.contains("root entry is accepted only as a zero-size directory"),
        "non-directory root entry error was not actionable: {error}"
    );
}

/// Verifies OCI path parsing is POSIX-defined on every host and rejects names
/// that would be separators or prefixes only on Windows.
///
/// @tag image-credential-guard
/// @tag security
/// @tag integration
#[test]
fn guard_rejects_cross_host_ambiguous_and_non_utf8_oci_paths() {
    let mut log = TestLog::new("guard_rejects_cross_host_ambiguous_and_non_utf8_oci_paths");
    let cases: [(&str, &[u8], &str); 7] = [
        ("backslash", b"dir\\..\\host", "backslash"),
        ("drive", b"C:/host", "Windows drive-shaped"),
        ("alternate-stream", b"file:stream", "Windows-special"),
        ("device", b"NUL.txt", "Windows reserved"),
        ("trailing-dot", b"trailing.", "ending in a dot or space"),
        ("non-utf8", b"bad-\xff-name", "not valid UTF-8"),
        ("control", b"bad\nname", "control byte"),
    ];

    for (case, raw_path, expected) in cases {
        let archive_dir = tempfile::tempdir().expect("ambiguous-path archive directory");
        let archive_path = archive_dir.path().join(format!("{case}.tar"));
        write_archive(&archive_path, &[ArchiveEntry::file(raw_path, b"payload")]);
        let error = scan_archive_error(&archive_path, &mut log);
        assert!(
            error.contains(expected),
            "{case} error was not actionable: {error}"
        );
        assert!(
            !error.chars().any(char::is_control),
            "{case} error leaked a raw control character: {error:?}"
        );

        if case == "backslash" {
            let mut command = bin();
            command.args(["scan", "--oci-layer"]).arg(&archive_path);
            logged_assert(&mut command, &mut log)
                .failure()
                .code(2)
                .stderr(predicate::str::contains("backslash"));
        }
    }

    let link_dir = tempfile::tempdir().expect("ambiguous-link archive directory");
    let link_path = link_dir.path().join("backslash-link.tar");
    write_archive(
        &link_path,
        &[ArchiveEntry::symlink(b"alias", b"C:\\host\\secret")],
    );
    let error = scan_archive_error(&link_path, &mut log);
    assert!(
        error.contains("backslash"),
        "link-target grammar error was not actionable: {error}"
    );
}

/// Verifies POSIX paths that alias only on case-insensitive host filesystems
/// are rejected consistently before one entry can replace another's backing.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_rejects_case_folded_archive_aliases_on_every_host() {
    let mut log = TestLog::new("guard_rejects_case_folded_archive_aliases_on_every_host");
    let archive_dir = tempfile::tempdir().expect("case-collision archive directory");
    let archive_path = archive_dir.path().join("case-collision.tar");
    write_archive(
        &archive_path,
        &[
            ArchiveEntry::file(
                b"root/.ssh/authorized_keys",
                b"ssh-ed25519 must-not-be-hidden\n",
            ),
            ArchiveEntry::symlink(b"ROOT/.ssh/authorized_keys", b"/clean"),
        ],
    );

    let error = scan_archive_error(&archive_path, &mut log);
    assert!(
        error.contains("case-insensitive host path collision")
            && error.contains("root")
            && error.contains("ROOT"),
        "case-collision error was not actionable: {error}"
    );

    let mut command = bin();
    command.args(["scan", "--oci-layer"]).arg(&archive_path);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(2)
        .stderr(predicate::str::contains(
            "case-insensitive host path collision",
        ));
}

/// Verifies bounded POSIX PAX path metadata is honored while framing-changing
/// size overrides are rejected.
///
/// @tag image-credential-guard
/// @tag security
/// @tag compatibility
/// @tag integration
#[test]
fn guard_supports_bounded_pax_paths_and_rejects_size_overrides() {
    let mut log = TestLog::new("guard_supports_bounded_pax_paths_and_rejects_size_overrides");
    let archive_dir = tempfile::tempdir().expect("PAX archive directory");
    let archive_path = archive_dir.path().join("pax-path.tar");
    let global = pax_record("mtime", b"1.5");
    let mut local = pax_record("path", b"root/.ssh/authorized_keys");
    local.extend_from_slice(&pax_record("SCHILY.xattr.user.test", b"value"));
    write_archive(
        &archive_path,
        &[
            ArchiveEntry::metadata(EntryType::XGlobalHeader, &global),
            ArchiveEntry::metadata(EntryType::XHeader, &local),
            ArchiveEntry::file(b"placeholder", b"ssh-ed25519 pax-secret\n"),
        ],
    );

    let findings = scan_oci_layer_archive(&archive_path).expect("scan PAX path override");
    log.record(format!("findings={findings:?}"));
    assert!(
        findings
            .iter()
            .any(|finding| matches!(finding, CredentialArtifact::AuthorizedKeys { .. })),
        "PAX path override did not retain image semantics: {findings:?}"
    );

    let mut command = bin();
    command.args(["scan", "--oci-layer"]).arg(&archive_path);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("authorized_keys"));

    let size_archive = archive_dir.path().join("pax-size.tar");
    let size = pax_record("size", b"0");
    write_archive(
        &size_archive,
        &[
            ArchiveEntry::metadata(EntryType::XHeader, &size),
            ArchiveEntry::file(b"payload", b"data"),
        ],
    );
    let error = scan_archive_error(&size_archive, &mut log);
    assert!(
        error.contains("PAX size overrides"),
        "PAX framing error was not actionable: {error}"
    );

    let sparse_archive = archive_dir.path().join("pax-sparse.tar");
    let sparse = pax_record("SCHILY.filetype", b"sparse");
    write_archive(
        &sparse_archive,
        &[
            ArchiveEntry::metadata(EntryType::XHeader, &sparse),
            ArchiveEntry::file(b"payload", b"encoded sparse data"),
        ],
    );
    let error = scan_archive_error(&sparse_archive, &mut log);
    assert!(
        error.contains("sparse or special-file PAX extension"),
        "PAX sparse error was not actionable: {error}"
    );
}

/// Verifies bounded GNU long-name/link metadata retains normal tar semantics,
/// while duplicate and dangling metadata cannot ambiguously describe entries.
///
/// @tag image-credential-guard
/// @tag security
/// @tag compatibility
/// @tag integration
#[test]
fn guard_supports_bounded_gnu_long_names_and_links() {
    let mut log = TestLog::new("guard_supports_bounded_gnu_long_names_and_links");
    let archive_dir = tempfile::tempdir().expect("GNU metadata archive directory");
    let archive_path = archive_dir.path().join("gnu-long-paths.tar");
    write_archive(
        &archive_path,
        &[
            ArchiveEntry::metadata(EntryType::GNULongName, b"root/.ssh/authorized_keys\0"),
            ArchiveEntry::file(b"placeholder-one", b"ssh-ed25519 gnu-name-secret\n"),
            ArchiveEntry::file(b"source-key", b"ssh-ed25519 gnu-link-secret\n"),
            ArchiveEntry::metadata(EntryType::GNULongName, b"home/admin/.ssh/authorized_keys\0"),
            ArchiveEntry::metadata(EntryType::GNULongLink, b"source-key\0"),
            ArchiveEntry::hardlink(b"placeholder-two", b"placeholder-target"),
        ],
    );

    let findings = scan_oci_layer_archive(&archive_path).expect("scan GNU path metadata");
    log.record(format!("findings={findings:?}"));
    let authorized_keys = findings
        .iter()
        .filter(|finding| matches!(finding, CredentialArtifact::AuthorizedKeys { .. }))
        .count();
    assert_eq!(
        authorized_keys, 2,
        "GNU name/link metadata did not retain image semantics: {findings:?}"
    );

    let duplicate_archive = archive_dir.path().join("gnu-duplicate.tar");
    write_archive(
        &duplicate_archive,
        &[
            ArchiveEntry::metadata(EntryType::GNULongName, b"first\0"),
            ArchiveEntry::metadata(EntryType::GNULongName, b"second\0"),
            ArchiveEntry::file(b"placeholder", b""),
        ],
    );
    let duplicate_error = scan_archive_error(&duplicate_archive, &mut log);
    assert!(
        duplicate_error.contains("another long-name header")
            && duplicate_error.contains("without an intervening filesystem entry"),
        "duplicate GNU metadata error was not actionable: {duplicate_error}"
    );

    let dangling_archive = archive_dir.path().join("gnu-dangling.tar");
    write_archive(
        &dangling_archive,
        &[ArchiveEntry::metadata(EntryType::GNULongLink, b"target\0")],
    );
    let dangling_error = scan_archive_error(&dangling_archive, &mut log);
    assert!(
        dangling_error.contains("has no filesystem entry"),
        "dangling GNU metadata error was not actionable: {dangling_error}"
    );
}

/// Verifies expanded bytes, header count, materialized object count, and path
/// metadata each have independently configurable production bounds.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_enforces_oci_resource_limits() {
    let mut log = TestLog::new("guard_enforces_oci_resource_limits");
    let archive_dir = tempfile::tempdir().expect("quota archive directory");

    let expanded_archive = archive_dir.path().join("expanded.tar");
    write_archive(
        &expanded_archive,
        &[ArchiveEntry::file(b"large", &[b'x'; 2048])],
    );
    let expanded_options = ScanOptions {
        oci_archive_limits: OciArchiveLimits {
            max_expanded_bytes: 1024,
            ..OciArchiveLimits::default()
        },
        ..ScanOptions::default()
    };
    let expanded_error = scan_archive_error_with(&expanded_archive, &expanded_options, &mut log);
    assert!(
        expanded_error.contains("expanded OCI layer") && expanded_error.contains("1024-byte limit"),
        "expanded-byte limit error was not actionable: {expanded_error}"
    );

    let header_archive = archive_dir.path().join("headers.tar");
    write_archive(
        &header_archive,
        &[
            ArchiveEntry::file(b"first", b""),
            ArchiveEntry::file(b"second", b""),
        ],
    );
    let header_options = ScanOptions {
        oci_archive_limits: OciArchiveLimits {
            max_headers: 1,
            ..OciArchiveLimits::default()
        },
        ..ScanOptions::default()
    };
    let header_error = scan_archive_error_with(&header_archive, &header_options, &mut log);
    assert!(
        header_error.contains("more than the configured 1 tar headers"),
        "header-count limit error was not actionable: {header_error}"
    );

    let object_archive = archive_dir.path().join("objects.tar");
    write_archive(
        &object_archive,
        &[ArchiveEntry::file(b"one/two/payload", b"data")],
    );
    let object_options = ScanOptions {
        oci_archive_limits: OciArchiveLimits {
            max_filesystem_objects: 2,
            ..OciArchiveLimits::default()
        },
        ..ScanOptions::default()
    };
    let object_error = scan_archive_error_with(&object_archive, &object_options, &mut log);
    assert!(
        object_error.contains("more than the configured 2 filesystem objects"),
        "object-count limit error was not actionable: {object_error}"
    );

    let pax_archive = archive_dir.path().join("pax-limit.tar");
    let pax = pax_record("path", b"longer-than-eight");
    write_archive(
        &pax_archive,
        &[
            ArchiveEntry::metadata(EntryType::XHeader, &pax),
            ArchiveEntry::file(b"payload", b""),
        ],
    );
    let pax_options = ScanOptions {
        oci_archive_limits: OciArchiveLimits {
            max_pax_bytes: 8,
            ..OciArchiveLimits::default()
        },
        ..ScanOptions::default()
    };
    let pax_error = scan_archive_error_with(&pax_archive, &pax_options, &mut log);
    assert!(
        pax_error.contains("PAX metadata payload") && pax_error.contains("8-byte limit"),
        "PAX limit error was not actionable: {pax_error}"
    );

    let gnu_archive = archive_dir.path().join("gnu-path-limit.tar");
    write_archive(
        &gnu_archive,
        &[
            ArchiveEntry::metadata(EntryType::GNULongName, b"longer-than-eight\0"),
            ArchiveEntry::file(b"payload", b""),
        ],
    );
    let gnu_error = scan_archive_error_with(&gnu_archive, &pax_options, &mut log);
    assert!(
        gnu_error.contains("GNU long-name metadata payload") && gnu_error.contains("8-byte limit"),
        "GNU metadata limit error was not actionable: {gnu_error}"
    );
}

/// Verifies OCI whiteout markers are hidden, affect only lower layers, and
/// must use the spec's empty regular-file representation.
///
/// @tag image-credential-guard
/// @tag compatibility
/// @tag security
#[test]
fn guard_applies_single_layer_whiteout_semantics() {
    let mut log = TestLog::new("guard_applies_single_layer_whiteout_semantics");
    let archive_dir = tempfile::tempdir().expect("whiteout archive directory");
    let archive_path = archive_dir.path().join("whiteouts.tar");
    write_archive(
        &archive_path,
        &[
            ArchiveEntry::file(
                b"root/.ssh/authorized_keys",
                b"ssh-ed25519 same-layer-secret\n",
            ),
            ArchiveEntry::file(b"root/.ssh/.wh.authorized_keys", b""),
            ArchiveEntry::file(b"root/.ssh/.wh..wh..opq", b""),
        ],
    );
    let findings = scan_oci_layer_archive(&archive_path).expect("scan valid OCI whiteouts");
    log.record(format!("findings={findings:?}"));
    assert_eq!(
        findings.len(),
        1,
        "same-layer file was incorrectly hidden by a whiteout: {findings:?}"
    );

    let malformed_path = archive_dir.path().join("malformed-whiteout.tar");
    write_archive(
        &malformed_path,
        &[ArchiveEntry::file(b"root/.ssh/.wh.authorized_keys", b"x")],
    );
    let error = scan_archive_error(&malformed_path, &mut log);
    assert!(
        error.contains("whiteout markers must be zero-size regular files"),
        "malformed whiteout error was not actionable: {error}"
    );
}

/// Verifies final symlink entries participate in virtual directory listings,
/// including a symlinked identity account directory.
///
/// @tag image-credential-guard
/// @tag security
/// @tag compatibility
#[test]
fn guard_scans_virtual_symlink_directory_entries_on_every_host() {
    let mut log = TestLog::new("guard_scans_virtual_symlink_directory_entries_on_every_host");
    let archive_dir = tempfile::tempdir().expect("virtual-link archive directory");
    let archive_path = archive_dir.path().join("virtual-links.tar");
    write_archive(
        &archive_path,
        &[
            ArchiveEntry::file(b"secrets/host-key", b"private\n"),
            ArchiveEntry::symlink(b"etc/ssh/ssh_host_ed25519_key", b"../../secrets/host-key"),
            ArchiveEntry::symlink(
                b"var/lib/agent-harbor/enrollment-daemon/prod",
                b"/identities/prod",
            ),
            ArchiveEntry::file(
                b"var/lib/agent-harbor/enrollment-daemon/prod/identity.pem",
                b"identity\n",
            ),
            ArchiveEntry::symlink(b"pivot", b"/deep/inner"),
            ArchiveEntry::symlink(b"var/lib/ah/bootstrap.json", b"/pivot/../bootstrap.json"),
            ArchiveEntry::directory(b"deep/inner"),
            ArchiveEntry::file(b"deep/bootstrap.json", b"state\n"),
        ],
    );

    let findings = scan_oci_layer_archive(&archive_path).expect("scan virtual link entries");
    log.record(format!("findings={findings:?}"));
    assert_eq!(
        findings.len(),
        3,
        "virtual links were omitted: {findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|finding| matches!(finding, CredentialArtifact::BakedSshHostKey { .. }))
    );
    assert!(
        findings
            .iter()
            .any(|finding| matches!(finding, CredentialArtifact::BakedIdentityMaterial { .. }))
    );
    assert!(
        findings
            .iter()
            .any(|finding| matches!(finding, CredentialArtifact::NonZeroBootstrapState { .. }))
    );
}

/// Verifies scanner text reads are bounded independently of archive limits.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_bounds_individual_credential_file_reads() {
    let mut log = TestLog::new("guard_bounds_individual_credential_file_reads");
    let image = clean_image();
    write(
        &image.path().join("home/admin/.ssh/authorized_keys"),
        "ssh-ed25519 oversized\n",
    );
    let options = ScanOptions {
        max_credential_file_bytes: 8,
        ..ScanOptions::default()
    };

    let error = scan_mounted_image_with(image.path(), &options)
        .expect_err("oversized credential file must fail closed");
    let message = error.to_string();
    log.record(format!("error={message}"));
    assert!(
        message.contains("exceeding the configured 8-byte limit"),
        "bounded-read error was not actionable: {message}"
    );
}

/// Verifies caller-controlled archive paths cannot inject terminal controls
/// into library or CLI diagnostics.
///
/// @tag image-credential-guard
/// @tag security
/// @tag integration
#[test]
fn guard_sanitizes_outer_archive_paths_in_errors() {
    let mut log = TestLog::new("guard_sanitizes_outer_archive_paths_in_errors");
    let directory = tempfile::tempdir().expect("diagnostic directory");
    let missing = directory.path().join("missing\narchive\u{1b}.tar");
    let error = scan_oci_layer_archive(&missing).expect_err("missing archive");
    let message = error.to_string();
    log.record(format!("library_error={message:?}"));
    assert!(!message.contains('\n'), "library error injected a newline");
    assert!(
        !message.contains('\u{1b}'),
        "library error injected an escape"
    );
    assert!(
        message.contains("\\n"),
        "library error did not quote newline"
    );

    let mut command = bin();
    command.args(["scan", "--oci-layer"]).arg(&missing);
    let assert = logged_assert(&mut command, &mut log).failure().code(2);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert_eq!(
        stderr.matches('\n').count(),
        1,
        "CLI error contained an injected line: {stderr:?}"
    );
    assert!(!stderr.contains('\u{1b}'), "CLI error injected an escape");
    assert!(stderr.contains("\\n"), "CLI error did not quote newline");
}

/// Verifies raw traversal and absolute archive entry names are rejected before
/// an outside canary can be modified.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_rejects_traversal_and_absolute_entry_paths_without_mutating_canary() {
    let mut log =
        TestLog::new("guard_rejects_traversal_and_absolute_entry_paths_without_mutating_canary");
    let canary_dir = tempfile::tempdir().expect("outside canary directory");
    let canary_path = canary_dir.path().join("victim");
    let original = b"\x00outside-canary\xff\n".to_vec();
    fs::write(&canary_path, &original).expect("seed outside canary");

    let sibling = canary_dir.path().file_name().expect("canary directory name");
    let traversal_path = format!("../{}/victim", sibling.to_string_lossy()).into_bytes();
    let absolute_path = b"/host/absolute/victim".to_vec();
    let cases = [
        ("traversal", traversal_path, "parent-directory"),
        ("absolute", absolute_path, "is absolute"),
    ];

    for (case, malicious_path, expected_error) in cases {
        let archive_dir = tempfile::tempdir().expect("archive directory");
        let archive_path = archive_dir.path().join(format!("{case}.tar"));
        write_archive(
            &archive_path,
            &[ArchiveEntry::file(
                &malicious_path,
                b"attacker replacement\n",
            )],
        );

        let error = scan_archive_error(&archive_path, &mut log);
        assert!(
            error.contains(expected_error),
            "{case} error was not actionable: {error}"
        );
        assert_eq!(
            fs::read(&canary_path).expect("read outside canary"),
            original,
            "{case} archive changed the outside canary"
        );
    }
}

/// Verifies relative symlink escapes and chained escapes are rejected, while
/// a container-absolute link that resembles a host path is safely rebased.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_contains_symlink_escapes_and_host_shaped_absolute_targets() {
    let mut log = TestLog::new("guard_contains_symlink_escapes_and_host_shaped_absolute_targets");
    let canary_dir = tempfile::tempdir().expect("outside canary directory");
    let canary_path = canary_dir.path().join("victim");
    let original = b"outside symlink canary\n".to_vec();
    fs::write(&canary_path, &original).expect("seed outside canary");
    let escaping_target = format!(
        "../{}",
        canary_dir
            .path()
            .file_name()
            .expect("outside canary directory name")
            .to_string_lossy()
    )
    .into_bytes();

    let direct_dir = tempfile::tempdir().expect("direct archive directory");
    let direct_archive = direct_dir.path().join("direct-symlink-escape.tar");
    write_archive(
        &direct_archive,
        &[
            ArchiveEntry::symlink(b"escape", &escaping_target),
            ArchiveEntry::file(b"escape/victim", b"direct overwrite\n"),
        ],
    );
    let direct_error = scan_archive_error(&direct_archive, &mut log);
    assert!(
        direct_error.contains("symbolic link") && direct_error.contains("escapes the image root"),
        "direct symlink escape error was not actionable: {direct_error}"
    );

    let chain_dir = tempfile::tempdir().expect("chain archive directory");
    let chain_archive = chain_dir.path().join("symlink-chain-escape.tar");
    write_archive(
        &chain_archive,
        &[
            ArchiveEntry::symlink(b"first", b"second"),
            ArchiveEntry::symlink(b"second", &escaping_target),
            ArchiveEntry::file(b"first/victim", b"chain overwrite\n"),
        ],
    );
    let chain_error = scan_archive_error(&chain_archive, &mut log);
    assert!(
        chain_error.contains("symbolic link") && chain_error.contains("escapes the image root"),
        "symlink-chain escape error was not actionable: {chain_error}"
    );

    let absolute_dir = tempfile::tempdir().expect("absolute-link archive directory");
    let absolute_archive = absolute_dir.path().join("host-shaped-absolute-link.tar");
    write_archive(
        &absolute_archive,
        &[
            ArchiveEntry::symlink(b"alias", b"/host/canary-dir"),
            ArchiveEntry::file(b"alias/victim", b"in-image replacement\n"),
        ],
    );
    let findings =
        scan_oci_layer_archive(&absolute_archive).expect("container-absolute link is accepted");
    log.record(format!("absolute_link_findings={findings:?}"));
    assert!(
        findings.is_empty(),
        "non-credential payload through safe absolute link should scan cleanly"
    );
    assert_eq!(
        fs::read(&canary_path).expect("read outside canary"),
        original,
        "symlink archive changed the outside canary"
    );
}

/// Verifies hardlink targets cannot name host files or escape the archive root,
/// and that forward hardlink references fail deterministically.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_rejects_hardlink_escapes_and_forward_references() {
    let mut log = TestLog::new("guard_rejects_hardlink_escapes_and_forward_references");
    let canary_dir = tempfile::tempdir().expect("outside canary directory");
    let canary_path = canary_dir.path().join("victim");
    let original = b"outside hardlink canary\n".to_vec();
    fs::write(&canary_path, &original).expect("seed outside canary");
    let escaping_target = format!(
        "../{}",
        canary_dir
            .path()
            .file_name()
            .expect("outside canary directory name")
            .to_string_lossy()
    )
    .into_bytes();

    let cases = [
        (
            "absolute-host-target",
            b"/host/victim".as_slice(),
            false,
            true,
        ),
        ("parent-target", escaping_target.as_slice(), false, false),
        ("forward-target", b"future-target".as_slice(), true, false),
    ];
    for (case, target, append_target, absolute_target) in cases {
        let archive_dir = tempfile::tempdir().expect("hardlink archive directory");
        let archive_path = archive_dir.path().join(format!("{case}.tar"));
        let mut entries = vec![ArchiveEntry::hardlink(b"root/.ssh/authorized_keys", target)];
        if append_target {
            entries.push(ArchiveEntry::file(b"future-target", b"later data\n"));
        }
        write_archive(&archive_path, &entries);

        let error = scan_archive_error(&archive_path, &mut log);
        assert!(
            error.contains("hardlink"),
            "{case} hardlink error was not actionable: {error}"
        );
        if append_target || absolute_target {
            assert!(
                error.contains("does not exist yet") || error.contains("forward hardlinks"),
                "{case} did not report deterministic target ordering: {error}"
            );
        } else {
            assert!(
                error.contains("escapes the image root"),
                "{case} did not report target escape: {error}"
            );
        }
        assert_eq!(
            fs::read(&canary_path).expect("read outside canary"),
            original,
            "{case} hardlink archive changed the outside canary"
        );
    }
}

/// Verifies device nodes, FIFOs, contiguous files, sparse files, and unknown
/// tar types are rejected rather than materialized.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_rejects_unsupported_and_special_archive_entries() {
    let mut log = TestLog::new("guard_rejects_unsupported_and_special_archive_entries");
    let cases = [
        ("fifo", EntryType::Fifo),
        ("block", EntryType::Block),
        ("character", EntryType::Char),
        ("continuous", EntryType::Continuous),
        ("sparse", EntryType::GNUSparse),
        ("unknown", EntryType::new(b'Z')),
    ];

    for (case, entry_type) in cases {
        let archive_dir = tempfile::tempdir().expect("special-entry archive directory");
        let archive_path = archive_dir.path().join(format!("{case}.tar"));
        write_archive(
            &archive_path,
            &[ArchiveEntry::special(b"special-node", entry_type)],
        );

        let error = scan_archive_error(&archive_path, &mut log);
        assert!(
            error.contains("unsupported archive entry type")
                && error.contains("regular files")
                && error.contains("directories"),
            "{case} special-entry error was not actionable: {error}"
        );
    }
}

/// Verifies checksum failures and truncated regular-file payloads are surfaced
/// as actionable archive errors instead of yielding a partial scan.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_rejects_malformed_headers_and_truncated_payloads() {
    let mut log = TestLog::new("guard_rejects_malformed_headers_and_truncated_payloads");
    let archive_dir = tempfile::tempdir().expect("malformed archive directory");

    let checksum_path = archive_dir.path().join("bad-checksum.tar");
    write_archive(
        &checksum_path,
        &[ArchiveEntry::file(b"payload", b"contents")],
    );
    let mut checksum_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&checksum_path)
        .expect("open checksum fixture");
    checksum_file.seek(SeekFrom::Start(0)).expect("seek checksum fixture");
    checksum_file
        .write_all(b"X")
        .expect("corrupt tar header without updating checksum");
    drop(checksum_file);

    let checksum_error = scan_archive_error(&checksum_path, &mut log);
    assert!(
        checksum_error.to_ascii_lowercase().contains("checksum"),
        "checksum error was not actionable: {checksum_error}"
    );

    let truncated_path = archive_dir.path().join("truncated-payload.tar");
    let mut truncated_file = File::create(&truncated_path).expect("create truncated archive");
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(EntryType::Regular);
    header.set_size(1024);
    header.set_mode(0o600);
    header.as_mut_bytes()[..100].fill(0);
    header.as_mut_bytes()[..7].copy_from_slice(b"payload");
    header.set_cksum();
    truncated_file
        .write_all(header.as_bytes())
        .expect("write truncated archive header");
    truncated_file.write_all(b"x").expect("write incomplete archive payload");
    drop(truncated_file);

    let truncated_error = scan_archive_error(&truncated_path, &mut log);
    assert!(
        truncated_error.contains("declared 1024 bytes")
            || truncated_error.to_ascii_lowercase().contains("unexpected eof")
            || truncated_error.contains("failed to read entire block"),
        "truncated payload error was not actionable: {truncated_error}"
    );
}

/// Verifies regular files and safe relative, container-absolute, chained,
/// forward, and hard links retain credential-scanning semantics.
///
/// This also covers entries below symlinked directories and the streaming gzip
/// decoder through both the library and CLI boundaries.
///
/// @tag image-credential-guard
/// @tag security
/// @tag integration
#[test]
fn guard_detects_secrets_through_safe_oci_links_and_linked_directories() {
    let mut log =
        TestLog::new("guard_detects_secrets_through_safe_oci_links_and_linked_directories");
    let archive_dir = tempfile::tempdir().expect("safe-link archive directory");
    let archive_path = archive_dir.path().join("safe-links.tar.gz");
    let shadow = b"root:!:19000:0:99999:7:::\nadmin:$6$leaked:19000:0:99999:7:::\n";

    write_gzip_archive(
        &archive_path,
        &[
            ArchiveEntry::symlink(b"etc", b"/image/etc"),
            ArchiveEntry::file(b"etc/shadow", shadow),
            ArchiveEntry::symlink(b"home/admin", b"../users/admin"),
            ArchiveEntry::file(
                b"home/admin/.ssh/authorized_keys",
                b"ssh-ed25519 admin-linked-secret\n",
            ),
            ArchiveEntry::symlink(b"root/.ssh/authorized_keys", b"/links/root-keys"),
            ArchiveEntry::symlink(b"links/root-keys", b"../secrets/root-authorized-keys"),
            ArchiveEntry::file(
                b"secrets/root-authorized-keys",
                b"ssh-ed25519 root-linked-secret\n",
            ),
            ArchiveEntry::file(b"secrets/host-key", b"private host key\n"),
            ArchiveEntry::hardlink(b"etc/ssh/ssh_host_ed25519_key", b"/secrets/host-key"),
            ArchiveEntry::file(b"var/lib/ah/bootstrap.json", b"{\"secret\":true}\n"),
        ],
    );

    let findings = scan_oci_layer_archive(&archive_path).expect("scan safe linked archive");
    log.record(format!("findings={findings:?}"));
    let kinds: Vec<_> = findings.iter().map(CredentialArtifact::kind).collect();
    assert_eq!(
        findings.len(),
        5,
        "unexpected linked-archive findings: {findings:?}"
    );
    for expected in [
        "authorized_keys",
        "set_admin_password",
        "baked_ssh_host_key",
        "non_zero_bootstrap_state",
    ] {
        assert!(
            kinds.contains(&expected),
            "missing {expected} from linked-archive findings: {findings:?}"
        );
    }
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "authorized_keys").count(),
        2,
        "both linked authorized_keys files must be detected"
    );

    let mut command = bin();
    command.args(["scan", "--oci-layer"]).arg(&archive_path);
    logged_assert(&mut command, &mut log)
        .failure()
        .code(1)
        .stderr(predicate::str::contains("baked_credential_detected"))
        .stderr(predicate::str::contains("authorized_keys"))
        .stderr(predicate::str::contains("set_admin_password"))
        .stderr(predicate::str::contains("baked_ssh_host_key"))
        .stderr(predicate::str::contains("non_zero_bootstrap_state"));
}

/// Verifies replacing a hardlink unlinks it before writing and replacing a
/// symlinked directory changes only the link, not its former target.
///
/// @tag image-credential-guard
/// @tag security
#[test]
fn guard_preserves_safe_link_overwrite_and_order_semantics() {
    let mut log = TestLog::new("guard_preserves_safe_link_overwrite_and_order_semantics");
    let archive_dir = tempfile::tempdir().expect("overwrite archive directory");
    let archive_path = archive_dir.path().join("link-overwrite.tar");
    let shadow = b"root:!:19000:0:99999:7:::\nadmin:$6$must-survive:19000:0:99999:7:::\n";

    write_archive(
        &archive_path,
        &[
            ArchiveEntry::file(b"etc/shadow", shadow),
            ArchiveEntry::hardlink(b"root/.ssh/authorized_keys", b"etc/shadow"),
            ArchiveEntry::file(b"root/.ssh/authorized_keys", b""),
            ArchiveEntry::symlink(b"home/admin", b"/users/admin"),
            ArchiveEntry::file(
                b"home/admin/.ssh/authorized_keys",
                b"ssh-ed25519 old-target-secret\n",
            ),
            ArchiveEntry::directory(b"home/admin"),
            ArchiveEntry::file(b"home/admin/.ssh/authorized_keys", b""),
        ],
    );

    let findings = scan_oci_layer_archive(&archive_path).expect("scan overwrite archive");
    log.record(format!("findings={findings:?}"));
    assert_eq!(
        findings.len(),
        1,
        "overwrites should leave only the independent shadow finding: {findings:?}"
    );
    assert!(matches!(
        findings[0],
        CredentialArtifact::SetAdminPassword { .. }
    ));
}

/// Verifies mounted-image scans apply the same container-rooted symlink rules
/// as archive scans, including for an expected directory such as `/etc`.
///
/// @tag image-credential-guard
/// @tag security
#[test]
#[cfg(unix)]
fn guard_roots_mounted_image_symlinks_in_the_image_namespace() {
    use std::os::unix::fs::symlink;

    let mut log = TestLog::new("guard_roots_mounted_image_symlinks_in_the_image_namespace");
    let shadow = b"root:!:19000:0:99999:7:::\nadmin:$6$inside:19000:0:99999:7:::\n";

    let safe_root = tempfile::tempdir().expect("safe mounted-image root");
    fs::create_dir_all(safe_root.path().join("inside/etc")).expect("create safe target");
    fs::write(safe_root.path().join("inside/etc/shadow"), shadow).expect("write safe shadow");
    symlink("/inside/etc", safe_root.path().join("etc")).expect("safe absolute etc symlink");
    let safe_findings = scan_mounted_image(safe_root.path()).expect("scan safe absolute link");
    log.record(format!("safe_findings={safe_findings:?}"));
    assert!(
        safe_findings
            .iter()
            .any(|finding| matches!(finding, CredentialArtifact::SetAdminPassword { .. })),
        "safe container-absolute /etc link must still expose credentials"
    );

    let external = tempfile::tempdir().expect("external host canary directory");
    let external_shadow = external.path().join("shadow");
    let original = b"root:!:0:0:0:0:::\nadmin:$6$host-secret:0:0:0:0:::\n".to_vec();
    fs::write(&external_shadow, &original).expect("seed external shadow canary");
    let host_root = tempfile::tempdir().expect("host-shaped mounted-image root");
    symlink(external.path(), host_root.path().join("etc")).expect("host-shaped absolute link");
    let host_findings =
        scan_mounted_image(host_root.path()).expect("host-shaped absolute link stays in image");
    log.record(format!("host_findings={host_findings:?}"));
    assert!(
        host_findings.is_empty(),
        "scanner followed a container-absolute link into the host namespace: {host_findings:?}"
    );
    assert_eq!(
        fs::read(&external_shadow).expect("read external shadow canary"),
        original
    );

    let escape_root = tempfile::tempdir().expect("escaping mounted-image root");
    symlink("escape-next", escape_root.path().join("etc")).expect("first escape-chain link");
    symlink("../host", escape_root.path().join("escape-next")).expect("escaping link");
    let escape_error =
        scan_mounted_image(escape_root.path()).expect_err("mounted-image escape rejected");
    log.record(format!("escape_error={escape_error}"));
    assert!(
        escape_error.to_string().contains("escapes the image root"),
        "mounted-image escape error was not actionable: {escape_error}"
    );
}
