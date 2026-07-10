// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-VM base-image credential leak guard.
//!
//! This crate is the Packer-time / OCI-layer-time guard described by BI4 of
//! `specs/Public/Cloud-VM-Bootstrap-Wire.plan.org`. A scan walks a mounted
//! image (or an extracted OCI layer) and returns every credential artefact
//! that should never survive into a public base image.
//!
//! The forbidden artefacts come from `Cloud-VM-Bootstrap-Wire.md §10` and
//! the BI4 deliverable list:
//!
//! - A non-empty `~admin/.ssh/authorized_keys` (or `~root/.ssh/...`).
//! - A `set` password for the `admin` user in `/etc/shadow` (anything other
//!   than `!` or `*`).
//! - A baked SSH host key (any `/etc/ssh/ssh_host_*_key`).
//! - A non-zero `/var/lib/ah/bootstrap.json`.
//! - Any entry in `enrollments.toml`.
//! - Any file under `$STATE/agent-harbor/enrollment-daemon/<name>/identity.*`
//!   (default `$STATE = /var/lib`).
//!
//! The Packer post-processor mounts the produced image, calls
//! [`scan_mounted_image`] on the mountpoint, and refuses the build if the
//! returned `Vec` is non-empty. The OCI sibling extracts the layer
//! tarball with [`scan_oci_layer_archive`] (same scan, different entry).
//!
//! The crate intentionally avoids any platform-specific image-mounting code:
//! the caller is responsible for mounting (or extracting). All the guard
//! sees is a directory tree.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fs;
use std::io;
use std::io::Read;
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default `$STATE` directory the enrollment-daemon writes identity material
/// into when not overridden. Matches the systemd `StateDirectory=` shape.
pub const DEFAULT_STATE_DIR_RELATIVE: &str = "var/lib";

/// Default enrollment-daemon state directory under `$STATE`.
pub const ENROLLMENT_DAEMON_DIR: &str = "agent-harbor/enrollment-daemon";

/// Default bootstrap state file path relative to the image root.
pub const BOOTSTRAP_STATE_PATH: &str = "var/lib/ah/bootstrap.json";

/// Default enrollments registry path relative to the image root.
pub const ENROLLMENTS_TOML_PATH: &str = "var/lib/ah/enrollment-daemon/enrollments.toml";

/// Locations of the system `/etc/shadow` file relative to the image root.
pub const SHADOW_PATH: &str = "etc/shadow";

/// Glob for baked SSH host keys (we just check the parent dir).
pub const SSH_HOST_KEY_DIR: &str = "etc/ssh";

/// Naming the kinds of credential artefacts the guard looks for. The variants
/// match the §10 enumeration in `Cloud-VM-Bootstrap-Wire.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CredentialArtifact {
    /// Non-empty `authorized_keys` for a baked-in account (admin or root).
    AuthorizedKeys {
        /// Account whose `~/.ssh/authorized_keys` is non-empty.
        account: String,
        /// Path to the offending file (relative to the image root).
        path: PathBuf,
    },
    /// `/etc/shadow` carries a real password hash for `admin` (anything other
    /// than `!`, `!!`, `*`, or empty).
    SetAdminPassword {
        /// Account name whose password field is set.
        account: String,
        /// Path to `/etc/shadow` (relative to the image root).
        path: PathBuf,
    },
    /// A baked SSH host private key survived into the image.
    BakedSshHostKey {
        /// Path to the offending key file (relative to the image root).
        path: PathBuf,
    },
    /// `/var/lib/ah/bootstrap.json` is non-zero bytes.
    NonZeroBootstrapState {
        /// Path to the offending bootstrap-state file (relative to the image
        /// root).
        path: PathBuf,
    },
    /// `enrollments.toml` has at least one entry.
    EnrollmentsTomlEntry {
        /// Path to the offending registry file (relative to the image root).
        path: PathBuf,
    },
    /// An enrollment-daemon identity file (X.509 SVID, trust bundle, …)
    /// shipped inside the image.
    BakedIdentityMaterial {
        /// Path to the offending file (relative to the image root).
        path: PathBuf,
    },
}

impl CredentialArtifact {
    /// Returns the snake_case discriminant of the artefact. Useful when
    /// emitting structured error output without serializing the whole
    /// variant.
    pub fn kind(&self) -> &'static str {
        match self {
            CredentialArtifact::AuthorizedKeys { .. } => "authorized_keys",
            CredentialArtifact::SetAdminPassword { .. } => "set_admin_password",
            CredentialArtifact::BakedSshHostKey { .. } => "baked_ssh_host_key",
            CredentialArtifact::NonZeroBootstrapState { .. } => "non_zero_bootstrap_state",
            CredentialArtifact::EnrollmentsTomlEntry { .. } => "enrollments_toml_entry",
            CredentialArtifact::BakedIdentityMaterial { .. } => "baked_identity_material",
        }
    }

    /// Returns the path of the offending artefact (relative to the image
    /// root).
    pub fn path(&self) -> &Path {
        match self {
            CredentialArtifact::AuthorizedKeys { path, .. }
            | CredentialArtifact::SetAdminPassword { path, .. }
            | CredentialArtifact::BakedSshHostKey { path }
            | CredentialArtifact::NonZeroBootstrapState { path }
            | CredentialArtifact::EnrollmentsTomlEntry { path }
            | CredentialArtifact::BakedIdentityMaterial { path } => path.as_path(),
        }
    }
}

/// Errors that can occur while running a scan. These are real I/O failures
/// (or malformed-archive failures); a clean image returns `Ok(vec![])`.
#[derive(Debug, Error)]
pub enum GuardError {
    /// I/O error while walking or reading the image tree.
    #[error("I/O error while scanning {path}: {source}")]
    Io {
        /// Path the failing I/O touched.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The supplied root path does not exist.
    #[error("scan root does not exist: {0}")]
    MissingRoot(PathBuf),
    /// The supplied OCI layer archive could not be opened or read.
    #[error("failed to open OCI layer archive {path}: {source}")]
    OciArchiveOpen {
        /// Path to the archive that could not be opened.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The OCI layer archive could not be extracted.
    #[error("failed to extract OCI layer archive {path}: {source}")]
    OciArchiveExtract {
        /// Path to the archive that failed to extract.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// Result of a scan: the list of forbidden artefacts found. An empty `Vec`
/// means the image passes BI4's guard.
pub type ScanResult = Result<Vec<CredentialArtifact>, GuardError>;

/// Per-scan tunables. Defaults match the spec; tests use the `*_under` knobs
/// to point the scan at a tempdir root.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// User accounts whose `~/.ssh/authorized_keys` we forbid. Defaults to
    /// `admin` and `root` (the two baked-in accounts §10 calls out).
    pub forbidden_authorized_keys_accounts: Vec<String>,
    /// User accounts whose `/etc/shadow` entry must be locked. Defaults to
    /// `admin`.
    pub locked_password_accounts: Vec<String>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            forbidden_authorized_keys_accounts: vec!["admin".to_string(), "root".to_string()],
            locked_password_accounts: vec!["admin".to_string()],
        }
    }
}

/// Walks the directory tree rooted at `root` and returns every credential
/// artefact found. `root` is expected to be a mounted image's filesystem
/// root (e.g. the mountpoint of the produced AMI / qcow2 / VMDK / …).
pub fn scan_mounted_image(root: &Path) -> ScanResult {
    scan_mounted_image_with(root, &ScanOptions::default())
}

/// Same as [`scan_mounted_image`] but lets the caller override the account
/// lists. Used by tests; production callers should use the default options.
pub fn scan_mounted_image_with(root: &Path, opts: &ScanOptions) -> ScanResult {
    if !root.exists() {
        return Err(GuardError::MissingRoot(root.to_path_buf()));
    }

    let mut findings = Vec::new();

    for account in &opts.forbidden_authorized_keys_accounts {
        check_authorized_keys(root, account, &mut findings)?;
    }
    check_shadow(root, &opts.locked_password_accounts, &mut findings)?;
    check_ssh_host_keys(root, &mut findings)?;
    check_bootstrap_state(root, &mut findings)?;
    check_enrollments_toml(root, &mut findings)?;
    check_identity_materials(root, &mut findings)?;

    Ok(findings)
}

/// Extracts an OCI layer tarball (uncompressed `.tar` or gzip `.tar.gz`) to a
/// tempdir and scans it. The tempdir is deleted before this returns.
pub fn scan_oci_layer_archive(archive: &Path) -> ScanResult {
    scan_oci_layer_archive_with(archive, &ScanOptions::default())
}

/// Same as [`scan_oci_layer_archive`] with explicit [`ScanOptions`].
pub fn scan_oci_layer_archive_with(archive: &Path, opts: &ScanOptions) -> ScanResult {
    let extracted = extract_archive(archive)?;
    scan_mounted_image_with(extracted.path(), opts)
}

/// Convenience wrapper around [`scan_mounted_image`] that returns the list of
/// findings via `Err` when non-empty. Production callers (CI / Packer
/// post-processors) match on `Err` and emit the structured stderr.
pub fn assert_clean(root: &Path) -> Result<(), Vec<CredentialArtifact>> {
    match scan_mounted_image(root) {
        Ok(findings) if findings.is_empty() => Ok(()),
        Ok(findings) => Err(findings),
        // Surface I/O / missing-root failures as a single synthetic artefact
        // so callers don't need a second error channel. The path on the
        // synthetic artefact carries the real underlying error message.
        Err(err) => Err(vec![CredentialArtifact::NonZeroBootstrapState {
            path: PathBuf::from(format!("<scan error: {err}>")),
        }]),
    }
}

// ---------------------------------------------------------------------------
// Individual checks
// ---------------------------------------------------------------------------

fn check_authorized_keys(
    root: &Path,
    account: &str,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    for path in candidate_authorized_keys_paths(root, account) {
        if !path.exists() {
            continue;
        }
        let meta = fs::metadata(&path).map_err(|source| GuardError::Io {
            path: path.clone(),
            source,
        })?;
        if meta.len() == 0 {
            continue;
        }
        // A whitespace-only file is also acceptable — guard against
        // accidental newlines from build tooling.
        let bytes = fs::read(&path).map_err(|source| GuardError::Io {
            path: path.clone(),
            source,
        })?;
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        findings.push(CredentialArtifact::AuthorizedKeys {
            account: account.to_string(),
            path: rel_to_root(root, &path),
        });
    }
    Ok(())
}

fn candidate_authorized_keys_paths(root: &Path, account: &str) -> Vec<PathBuf> {
    if account == "root" {
        vec![root.join("root").join(".ssh").join("authorized_keys")]
    } else {
        vec![root.join("home").join(account).join(".ssh").join("authorized_keys")]
    }
}

fn check_shadow(
    root: &Path,
    accounts: &[String],
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let path = root.join(SHADOW_PATH);
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read_to_string(&path).map_err(|source| GuardError::Io {
        path: path.clone(),
        source,
    })?;
    for line in content.lines() {
        // Format: name:pass:lastchanged:min:max:warn:inactive:expire:reserved
        let mut fields = line.splitn(3, ':');
        let name = match fields.next() {
            Some(n) => n,
            None => continue,
        };
        let pass = match fields.next() {
            Some(p) => p,
            None => continue,
        };
        if !accounts.iter().any(|a| a == name) {
            continue;
        }
        if is_locked_password(pass) {
            continue;
        }
        findings.push(CredentialArtifact::SetAdminPassword {
            account: name.to_string(),
            path: rel_to_root(root, &path),
        });
    }
    Ok(())
}

/// `/etc/shadow` considers any of `!`, `!!`, `*`, `!*`, `*LK*`, or an empty
/// string as "no usable password". Anything else is a real hash and means a
/// password has been baked into the image.
fn is_locked_password(field: &str) -> bool {
    matches!(field, "" | "!" | "!!" | "*" | "!*" | "*LK*")
}

fn check_ssh_host_keys(
    root: &Path,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let dir = root.join(SSH_HOST_KEY_DIR);
    if !dir.exists() {
        return Ok(());
    }
    let entries = fs::read_dir(&dir).map_err(|source| GuardError::Io {
        path: dir.clone(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| GuardError::Io {
            path: dir.clone(),
            source,
        })?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        // Match ssh_host_*_key but NOT ssh_host_*_key.pub — only the
        // private key is the leak. A public key surviving is fine
        // (and frequently expected on cloud images).
        if !name_str.starts_with("ssh_host_")
            || !name_str.ends_with("_key")
            || name_str.ends_with(".pub")
        {
            continue;
        }
        let path = entry.path();
        let meta = fs::metadata(&path).map_err(|source| GuardError::Io {
            path: path.clone(),
            source,
        })?;
        if !meta.is_file() {
            continue;
        }
        findings.push(CredentialArtifact::BakedSshHostKey {
            path: rel_to_root(root, &path),
        });
    }
    Ok(())
}

fn check_bootstrap_state(
    root: &Path,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let path = root.join(BOOTSTRAP_STATE_PATH);
    if !path.exists() {
        return Ok(());
    }
    let meta = fs::metadata(&path).map_err(|source| GuardError::Io {
        path: path.clone(),
        source,
    })?;
    if meta.len() == 0 {
        return Ok(());
    }
    findings.push(CredentialArtifact::NonZeroBootstrapState {
        path: rel_to_root(root, &path),
    });
    Ok(())
}

fn check_enrollments_toml(
    root: &Path,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let path = root.join(ENROLLMENTS_TOML_PATH);
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read_to_string(&path).map_err(|source| GuardError::Io {
        path: path.clone(),
        source,
    })?;
    // The enrollments file is TOML, but we don't want a TOML dep just for
    // this check. A non-empty top-level `[[entry]]` (or any non-comment
    // non-blank line that isn't a `[section]` header) means seeded data.
    let has_entry = content.lines().any(|line| {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return false;
        }
        true
    });
    if has_entry {
        findings.push(CredentialArtifact::EnrollmentsTomlEntry {
            path: rel_to_root(root, &path),
        });
    }
    Ok(())
}

fn check_identity_materials(
    root: &Path,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let state_root = root.join(DEFAULT_STATE_DIR_RELATIVE).join(ENROLLMENT_DAEMON_DIR);
    if !state_root.exists() {
        return Ok(());
    }
    // Walk the tree to one level deep: $STATE/agent-harbor/enrollment-daemon/<name>/identity.*
    let entries = fs::read_dir(&state_root).map_err(|source| GuardError::Io {
        path: state_root.clone(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| GuardError::Io {
            path: state_root.clone(),
            source,
        })?;
        let path = entry.path();
        let meta = fs::metadata(&path).map_err(|source| GuardError::Io {
            path: path.clone(),
            source,
        })?;
        if !meta.is_dir() {
            continue;
        }
        let inner = fs::read_dir(&path).map_err(|source| GuardError::Io {
            path: path.clone(),
            source,
        })?;
        for child in inner {
            let child = child.map_err(|source| GuardError::Io {
                path: path.clone(),
                source,
            })?;
            let child_name = child.file_name();
            let child_name_str = child_name.to_string_lossy();
            if !child_name_str.starts_with("identity.") {
                continue;
            }
            findings.push(CredentialArtifact::BakedIdentityMaterial {
                path: rel_to_root(root, &child.path()),
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn rel_to_root(root: &Path, path: &Path) -> PathBuf {
    let rel = path
        .strip_prefix(root)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| path.to_path_buf());
    // Reported paths describe a location *inside a Linux container image*
    // regardless of the host OS running the guard, so they must be reported
    // with POSIX separators. On Windows, `PathBuf` preserves whatever
    // separator each component was joined with (backslash for
    // `PathBuf::join`), which would leak host-specific `\` into the JSON
    // artifact and break every downstream consumer that expects a stable
    // image-path shape.
    if cfg!(windows) {
        let normalized: String = rel.to_string_lossy().replace('\\', "/");
        PathBuf::from(normalized)
    } else {
        rel
    }
}

/// Extracts a `.tar` or `.tar.gz` (sniffed by file extension and magic) to a
/// fresh tempdir. The caller keeps the [`tempfile::TempDir`] alive for the
/// lifetime of any returned path views.
fn extract_archive(archive: &Path) -> Result<tempfile::TempDir, GuardError> {
    let file = fs::File::open(archive).map_err(|source| GuardError::OciArchiveOpen {
        path: archive.to_path_buf(),
        source,
    })?;
    let temp = tempfile::tempdir().map_err(|source| GuardError::OciArchiveExtract {
        path: archive.to_path_buf(),
        source,
    })?;

    if is_gzip_magic(&file) {
        let mut decoder = GzDecoder::new(file);
        let mut buf = Vec::new();
        decoder.read_to_end(&mut buf).map_err(|source| GuardError::OciArchiveExtract {
            path: archive.to_path_buf(),
            source,
        })?;
        let mut archive_reader = tar::Archive::new(&buf[..]);
        archive_reader
            .unpack(temp.path())
            .map_err(|source| GuardError::OciArchiveExtract {
                path: archive.to_path_buf(),
                source,
            })?;
    } else {
        let mut archive_reader = tar::Archive::new(file);
        archive_reader
            .unpack(temp.path())
            .map_err(|source| GuardError::OciArchiveExtract {
                path: archive.to_path_buf(),
                source,
            })?;
    }

    Ok(temp)
}

fn is_gzip_magic(mut file: &fs::File) -> bool {
    use std::io::Seek;
    let mut magic = [0u8; 2];
    let res = file.read_exact(&mut magic);
    let _ = file.seek(io::SeekFrom::Start(0));
    matches!(res, Ok(()) if magic == [0x1f, 0x8b])
}

/// Walks the image tree purely for discovery purposes. Currently unused
/// externally but exposed so the CI helper / future expansions (e.g. a
/// `--explain` flag) can re-use it.
pub fn iter_image(root: &Path) -> impl Iterator<Item = walkdir::DirEntry> {
    walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
}
