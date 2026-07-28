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

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use tar::EntryType;
use thiserror::Error;

const MAX_SYMLINK_HOPS: usize = 40;
const MAX_OCI_PATH_BYTES: usize = 4 * 1024;
const MAX_OCI_PATH_COMPONENTS: usize = 256;
const DEFAULT_MAX_OCI_EXPANDED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const DEFAULT_MAX_OCI_HEADERS: u64 = 500_000;
const DEFAULT_MAX_OCI_FILESYSTEM_OBJECTS: u64 = 250_000;
const DEFAULT_MAX_OCI_PAX_BYTES: u64 = 1024 * 1024;
const DEFAULT_MAX_CREDENTIAL_FILE_BYTES: u64 = 16 * 1024 * 1024;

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
    #[error("I/O error while scanning {path:?}: {source}")]
    Io {
        /// Path the failing I/O touched.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The supplied root path does not exist.
    #[error("scan root does not exist: {0:?}")]
    MissingRoot(PathBuf),
    /// The supplied OCI layer archive could not be opened or read.
    #[error("failed to open OCI layer archive {path:?}: {source}")]
    OciArchiveOpen {
        /// Path to the archive that could not be opened.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The OCI layer archive could not be extracted.
    #[error("failed to extract OCI layer archive {path:?}: {source}")]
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

/// Resource limits applied while decoding and extracting an OCI layer.
///
/// Limits are checked before an entry creates a filesystem object or writes
/// file data. The expanded-byte limit also wraps the decompressor, so padding,
/// concatenated gzip members, and malformed streams cannot bypass it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OciArchiveLimits {
    /// Maximum bytes read from the expanded tar stream, including headers,
    /// payloads, and padding.
    pub max_expanded_bytes: u64,
    /// Maximum number of tar headers, including PAX metadata headers.
    pub max_headers: u64,
    /// Maximum number of files, directories, hardlinks, virtual symlinks, and
    /// implicitly-created parent directories.
    pub max_filesystem_objects: u64,
    /// Maximum payload size of one PAX or GNU long-name/link metadata header.
    pub max_pax_bytes: u64,
}

impl Default for OciArchiveLimits {
    fn default() -> Self {
        Self {
            max_expanded_bytes: DEFAULT_MAX_OCI_EXPANDED_BYTES,
            max_headers: DEFAULT_MAX_OCI_HEADERS,
            max_filesystem_objects: DEFAULT_MAX_OCI_FILESYSTEM_OBJECTS,
            max_pax_bytes: DEFAULT_MAX_OCI_PAX_BYTES,
        }
    }
}

/// Per-scan tunables. Defaults match the credential policy and impose bounded
/// resource use for untrusted OCI layers and credential files.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// User accounts whose `~/.ssh/authorized_keys` we forbid. Defaults to
    /// `admin` and `root` (the two baked-in accounts §10 calls out).
    pub forbidden_authorized_keys_accounts: Vec<String>,
    /// User accounts whose `/etc/shadow` entry must be locked. Defaults to
    /// `admin`.
    pub locked_password_accounts: Vec<String>,
    /// Resource limits for OCI archive decoding and extraction.
    pub oci_archive_limits: OciArchiveLimits,
    /// Maximum bytes read from any one text credential file. Oversized files
    /// fail closed instead of being buffered without bound.
    pub max_credential_file_bytes: u64,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            forbidden_authorized_keys_accounts: vec!["admin".to_string(), "root".to_string()],
            locked_password_accounts: vec!["admin".to_string()],
            oci_archive_limits: OciArchiveLimits::default(),
            max_credential_file_bytes: DEFAULT_MAX_CREDENTIAL_FILE_BYTES,
        }
    }
}

/// Walks the directory tree rooted at `root` and returns every credential
/// artefact found. `root` is expected to be a mounted image's filesystem
/// root (e.g. the mountpoint of the produced AMI / qcow2 / VMDK / …).
/// Image symlinks are resolved with container semantics: absolute targets are
/// rooted below `root`, and any relative target that escapes `root` is rejected.
///
/// The mountpoint, its ancestors, and its contents must remain quiescent for
/// the duration of the call. Rust's cross-platform standard filesystem API
/// does not provide descriptor-relative traversal, so a concurrently-mutated
/// mounted tree could race validation and use. Production callers satisfy this
/// boundary by scanning finalized, offline images. Untrusted live mounts must
/// be frozen or snapshotted before scanning.
pub fn scan_mounted_image(root: &Path) -> ScanResult {
    scan_mounted_image_with(root, &ScanOptions::default())
}

/// Same as [`scan_mounted_image`] but lets the caller override the account
/// lists. Used by tests; production callers should use the default options.
pub fn scan_mounted_image_with(root: &Path, opts: &ScanOptions) -> ScanResult {
    let image = ImageRoot::new(root)?;
    scan_image_with(&image, opts)
}

fn scan_image_with(image: &ImageRoot<'_>, opts: &ScanOptions) -> ScanResult {
    let mut findings = Vec::new();

    for account in &opts.forbidden_authorized_keys_accounts {
        check_authorized_keys(
            image,
            account,
            opts.max_credential_file_bytes,
            &mut findings,
        )?;
    }
    check_shadow(
        image,
        &opts.locked_password_accounts,
        opts.max_credential_file_bytes,
        &mut findings,
    )?;
    check_ssh_host_keys(image, &mut findings)?;
    check_bootstrap_state(image, &mut findings)?;
    check_enrollments_toml(image, opts.max_credential_file_bytes, &mut findings)?;
    check_identity_materials(image, &mut findings)?;

    Ok(findings)
}

/// Extracts an OCI layer tarball (uncompressed `.tar` or gzip `.tar.gz`) to a
/// tempdir and scans it. Safe symbolic links and hardlinks retain their
/// in-container semantics; paths, link targets, and special entries that could
/// escape or access the host are rejected. Forward hardlinks are rejected:
/// their regular-file targets must already exist in the same layer. The
/// tempdir is deleted before this returns.
pub fn scan_oci_layer_archive(archive: &Path) -> ScanResult {
    scan_oci_layer_archive_with(archive, &ScanOptions::default())
}

/// Same as [`scan_oci_layer_archive`] with explicit [`ScanOptions`].
pub fn scan_oci_layer_archive_with(archive: &Path, opts: &ScanOptions) -> ScanResult {
    let extracted = extract_archive(archive, &opts.oci_archive_limits)?;
    let result = match ImageRoot::with_virtual_links(extracted.path(), &extracted.links) {
        Ok(image) => scan_image_with(&image, opts),
        Err(source) => Err(source),
    };
    let extraction_root = extracted.temp.path().to_path_buf();
    if let Err(source) = extracted.temp.close() {
        return Err(archive_extract_error(
            archive,
            io::Error::new(
                source.kind(),
                format!(
                    "failed to remove private extraction root {} after scanning: {source}",
                    quoted_path(&extraction_root)
                ),
            ),
        ));
    }
    result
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
    image: &ImageRoot<'_>,
    account: &str,
    max_file_bytes: u64,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    for image_path in candidate_authorized_keys_paths(account) {
        let Some(resolved) = image.resolve(&image_path)? else {
            continue;
        };
        ensure_regular_scan_file(image, &image_path, &resolved)?;
        if resolved.metadata.len() == 0 {
            continue;
        }

        // A whitespace-only file is also acceptable — guard against
        // accidental newlines from build tooling.
        let bytes = read_scan_file(image, &image_path, &resolved, max_file_bytes)?;
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        findings.push(CredentialArtifact::AuthorizedKeys {
            account: account.to_string(),
            path: image_report_path(&image_path),
        });
    }
    Ok(())
}

fn candidate_authorized_keys_paths(account: &str) -> Vec<PathBuf> {
    if account == "root" {
        vec![PathBuf::from("root/.ssh/authorized_keys")]
    } else {
        vec![PathBuf::from("home").join(account).join(".ssh").join("authorized_keys")]
    }
}

fn check_shadow(
    image: &ImageRoot<'_>,
    accounts: &[String],
    max_file_bytes: u64,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let image_path = Path::new(SHADOW_PATH);
    let Some(resolved) = image.resolve(image_path)? else {
        return Ok(());
    };
    ensure_regular_scan_file(image, image_path, &resolved)?;
    let content = read_scan_text_file(image, image_path, &resolved, max_file_bytes)?;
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
            path: image_report_path(image_path),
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
    image: &ImageRoot<'_>,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let image_dir = Path::new(SSH_HOST_KEY_DIR);
    let Some(dir) = image.resolve(image_dir)? else {
        return Ok(());
    };
    ensure_scan_directory(image, image_dir, &dir)?;
    for name in image.read_directory_names(image_dir, &dir)? {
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
        let image_path = image_dir.join(&name);
        let Some(resolved) = image.resolve(&image_path)? else {
            continue;
        };
        if !resolved.metadata.is_file() {
            continue;
        }
        findings.push(CredentialArtifact::BakedSshHostKey {
            path: image_report_path(&image_path),
        });
    }
    Ok(())
}

fn check_bootstrap_state(
    image: &ImageRoot<'_>,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let image_path = Path::new(BOOTSTRAP_STATE_PATH);
    let Some(resolved) = image.resolve(image_path)? else {
        return Ok(());
    };
    ensure_regular_scan_file(image, image_path, &resolved)?;
    if resolved.metadata.len() == 0 {
        return Ok(());
    }
    findings.push(CredentialArtifact::NonZeroBootstrapState {
        path: image_report_path(image_path),
    });
    Ok(())
}

fn check_enrollments_toml(
    image: &ImageRoot<'_>,
    max_file_bytes: u64,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let image_path = Path::new(ENROLLMENTS_TOML_PATH);
    let Some(resolved) = image.resolve(image_path)? else {
        return Ok(());
    };
    ensure_regular_scan_file(image, image_path, &resolved)?;
    let content = read_scan_text_file(image, image_path, &resolved, max_file_bytes)?;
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
            path: image_report_path(image_path),
        });
    }
    Ok(())
}

fn check_identity_materials(
    image: &ImageRoot<'_>,
    findings: &mut Vec<CredentialArtifact>,
) -> Result<(), GuardError> {
    let image_state_root = PathBuf::from(DEFAULT_STATE_DIR_RELATIVE).join(ENROLLMENT_DAEMON_DIR);
    let Some(state_root) = image.resolve(&image_state_root)? else {
        return Ok(());
    };
    ensure_scan_directory(image, &image_state_root, &state_root)?;

    // Walk the tree to one level deep: $STATE/agent-harbor/enrollment-daemon/<name>/identity.*
    for account_name in image.read_directory_names(&image_state_root, &state_root)? {
        let image_account_dir = image_state_root.join(account_name);
        let Some(account_dir) = image.resolve(&image_account_dir)? else {
            continue;
        };
        if !account_dir.metadata.is_dir() {
            continue;
        }
        for child_name in image.read_directory_names(&image_account_dir, &account_dir)? {
            let child_name_str = child_name.to_string_lossy();
            if !child_name_str.starts_with("identity.") {
                continue;
            }
            let image_path = image_account_dir.join(&child_name);
            // Resolve even though this check does not open the file. This
            // validates any symlink chain and prevents a future expansion of
            // the check from accidentally inheriting a host-path traversal.
            let _ = image.resolve(&image_path)?;
            findings.push(CredentialArtifact::BakedIdentityMaterial {
                path: image_report_path(&image_path),
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ResolvedImagePath {
    host_path: PathBuf,
    relative_path: PathBuf,
    metadata: fs::Metadata,
}

type LinkMap = HashMap<PathBuf, LinkTarget>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkTarget {
    absolute: bool,
    components: Vec<LinkComponent>,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
enum LinkComponent {
    Normal(OsString),
    ParentDir,
}

/// Resolves paths using container filesystem semantics without ever asking the
/// host to follow an image-provided absolute symlink. Every component is
/// inspected with `symlink_metadata`; a `/foo` link target is restarted at
/// `root/foo`, while a relative target is evaluated from the link's in-image
/// parent.
struct ImageRoot<'a> {
    root: &'a Path,
    virtual_links: Option<&'a LinkMap>,
}

impl<'a> ImageRoot<'a> {
    fn new(root: &'a Path) -> Result<Self, GuardError> {
        Self::new_inner(root, None)
    }

    fn with_virtual_links(root: &'a Path, links: &'a LinkMap) -> Result<Self, GuardError> {
        Self::new_inner(root, Some(links))
    }

    fn new_inner(root: &'a Path, virtual_links: Option<&'a LinkMap>) -> Result<Self, GuardError> {
        let metadata = match fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                return Err(GuardError::MissingRoot(root.to_path_buf()));
            }
            Err(source) => {
                return Err(GuardError::Io {
                    path: root.to_path_buf(),
                    source,
                });
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(GuardError::Io {
                path: root.to_path_buf(),
                source: invalid_input(
                    "scan root must be an existing directory, not a symlink or special file",
                ),
            });
        }
        Ok(Self {
            root,
            virtual_links,
        })
    }

    fn resolve(&self, image_path: &Path) -> Result<Option<ResolvedImagePath>, GuardError> {
        let normalized = normalize_root_relative_path(image_path, "image scan path")
            .map_err(|source| self.error(image_path, source))?;
        let mut pending = normal_link_components(&normalized);
        let mut resolved = PathBuf::new();
        let mut visited_states = HashSet::new();
        let mut followed_links = 0usize;

        while let Some(component) = pending.pop_front() {
            let component = match component {
                LinkComponent::Normal(component) => component,
                LinkComponent::ParentDir => {
                    if !resolved.pop() {
                        return Err(self.error(
                            image_path,
                            invalid_data("image symlink target escapes the image root"),
                        ));
                    }
                    continue;
                }
            };
            resolved.push(component);

            if let Some(target) = self.virtual_links.and_then(|links| links.get(&resolved)) {
                followed_links += 1;
                self.validate_link_hop(
                    image_path,
                    &mut visited_states,
                    followed_links,
                    &resolved,
                    &pending,
                )?;
                apply_link_target(&mut resolved, &mut pending, target);
                continue;
            }

            let host_path = self.root.join(&resolved);
            let metadata = match fs::symlink_metadata(&host_path) {
                Ok(metadata) => metadata,
                Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(source) => {
                    return Err(GuardError::Io {
                        path: host_path,
                        source,
                    });
                }
            };

            if metadata.file_type().is_symlink() {
                followed_links += 1;
                self.validate_link_hop(
                    image_path,
                    &mut visited_states,
                    followed_links,
                    &resolved,
                    &pending,
                )?;

                let target = fs::read_link(&host_path).map_err(|source| GuardError::Io {
                    path: host_path,
                    source,
                })?;
                let target = parse_host_link_target(&target, "image symlink")
                    .map_err(|source| self.error(image_path, source))?;
                apply_link_target(&mut resolved, &mut pending, &target);
                continue;
            }

            if !pending.is_empty() && !metadata.is_dir() {
                return Err(self.error(
                    image_path,
                    invalid_data(format!(
                        "image path {} traverses non-directory component {}",
                        quoted_path(image_path),
                        quoted_path(&resolved)
                    )),
                ));
            }

            if pending.is_empty() {
                return Ok(Some(ResolvedImagePath {
                    host_path,
                    relative_path: resolved,
                    metadata,
                }));
            }
        }

        // A final `..`, `/`, or `.` in a symlink target can finish resolution
        // without consuming another normal component.
        let host_path = self.root.join(&resolved);
        let metadata = match fs::symlink_metadata(&host_path) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(GuardError::Io {
                    path: host_path,
                    source,
                });
            }
        };
        Ok(Some(ResolvedImagePath {
            host_path,
            relative_path: resolved,
            metadata,
        }))
    }

    fn validate_link_hop(
        &self,
        image_path: &Path,
        visited_states: &mut HashSet<(PathBuf, VecDeque<LinkComponent>)>,
        followed_links: usize,
        link_path: &Path,
        pending: &VecDeque<LinkComponent>,
    ) -> Result<(), GuardError> {
        if followed_links > MAX_SYMLINK_HOPS {
            return Err(self.error(
                image_path,
                invalid_data(format!(
                    "image symlink chain exceeds {MAX_SYMLINK_HOPS} links while resolving {}",
                    quoted_path(image_path)
                )),
            ));
        }
        if !visited_states.insert((link_path.to_path_buf(), pending.clone())) {
            return Err(self.error(
                image_path,
                invalid_data(format!(
                    "image symlink cycle encountered at {}",
                    quoted_path(link_path)
                )),
            ));
        }
        Ok(())
    }

    fn read_directory_names(
        &self,
        image_path: &Path,
        resolved: &ResolvedImagePath,
    ) -> Result<Vec<OsString>, GuardError> {
        ensure_scan_directory(self, image_path, resolved)?;
        let entries = fs::read_dir(&resolved.host_path).map_err(|source| GuardError::Io {
            path: resolved.host_path.clone(),
            source,
        })?;
        let mut names = BTreeSet::new();
        for entry in entries {
            let entry = entry.map_err(|source| GuardError::Io {
                path: resolved.host_path.clone(),
                source,
            })?;
            let name = entry.file_name();
            validate_report_component(&name, "image directory entry")
                .map_err(|source| self.error(&image_path.join(&name), source))?;
            names.insert(name);
        }

        if let Some(links) = self.virtual_links {
            for link_path in links.keys() {
                if link_path.parent().unwrap_or_else(|| Path::new(""))
                    == resolved.relative_path.as_path()
                {
                    if let Some(name) = link_path.file_name() {
                        validate_report_component(name, "image symbolic-link entry")
                            .map_err(|source| self.error(&image_path.join(name), source))?;
                        names.insert(name.to_os_string());
                    }
                }
            }
        }
        Ok(names.into_iter().collect())
    }

    fn error(&self, image_path: &Path, source: io::Error) -> GuardError {
        GuardError::Io {
            // Keep the diagnostic anchored at the trusted root. Joining an
            // unvalidated absolute `image_path` would discard that root.
            path: self.root.to_path_buf(),
            source: io::Error::new(
                source.kind(),
                format!(
                    "cannot safely resolve image path {}: {source}",
                    quoted_path(image_path)
                ),
            ),
        }
    }
}

fn ensure_regular_scan_file(
    image: &ImageRoot<'_>,
    image_path: &Path,
    resolved: &ResolvedImagePath,
) -> Result<(), GuardError> {
    if resolved.metadata.is_file() {
        return Ok(());
    }
    Err(image.error(
        image_path,
        invalid_data(format!(
            "expected credential scan path {} to resolve to a regular file",
            quoted_path(image_path)
        )),
    ))
}

fn ensure_scan_directory(
    image: &ImageRoot<'_>,
    image_path: &Path,
    resolved: &ResolvedImagePath,
) -> Result<(), GuardError> {
    if resolved.metadata.is_dir() {
        return Ok(());
    }
    Err(image.error(
        image_path,
        invalid_data(format!(
            "expected credential scan path {} to resolve to a directory",
            quoted_path(image_path)
        )),
    ))
}

fn read_scan_file(
    image: &ImageRoot<'_>,
    image_path: &Path,
    resolved: &ResolvedImagePath,
    max_bytes: u64,
) -> Result<Vec<u8>, GuardError> {
    ensure_regular_scan_file(image, image_path, resolved)?;
    if resolved.metadata.len() > max_bytes {
        return Err(image.error(
            image_path,
            invalid_data(format!(
                "credential scan file {} is {} bytes, exceeding the configured {max_bytes}-byte limit",
                quoted_path(image_path),
                resolved.metadata.len()
            )),
        ));
    }

    let file = fs::File::open(&resolved.host_path).map_err(|source| GuardError::Io {
        path: resolved.host_path.clone(),
        source,
    })?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| GuardError::Io {
            path: resolved.host_path.clone(),
            source,
        })?;
    if bytes.len() as u64 > max_bytes {
        return Err(image.error(
            image_path,
            invalid_data(format!(
                "credential scan file {} grew beyond the configured {max_bytes}-byte limit while it was read",
                quoted_path(image_path)
            )),
        ));
    }
    Ok(bytes)
}

fn read_scan_text_file(
    image: &ImageRoot<'_>,
    image_path: &Path,
    resolved: &ResolvedImagePath,
    max_bytes: u64,
) -> Result<String, GuardError> {
    let bytes = read_scan_file(image, image_path, resolved, max_bytes)?;
    String::from_utf8(bytes).map_err(|source| {
        image.error(
            image_path,
            invalid_data(format!(
                "credential scan file {} is not valid UTF-8: {source}",
                quoted_path(image_path)
            )),
        )
    })
}

fn image_report_path(path: &Path) -> PathBuf {
    // Reported paths describe a location *inside a Linux container image*
    // regardless of the host OS running the guard, so they must be reported
    // with POSIX separators. On Windows, `PathBuf` preserves whatever
    // separator each component was joined with (backslash for
    // `PathBuf::join`), which would leak host-specific `\` into the JSON
    // artifact and break every downstream consumer that expects a stable
    // image-path shape.
    if cfg!(windows) {
        let normalized: String = path.to_string_lossy().replace('\\', "/");
        PathBuf::from(normalized)
    } else {
        path.to_path_buf()
    }
}

struct ExpandedLimitReader<R> {
    inner: R,
    limit: u64,
    consumed: u64,
}

impl<R> ExpandedLimitReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            limit,
            consumed: 0,
        }
    }
}

impl<R: Read> Read for ExpandedLimitReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let remaining = self.limit.saturating_sub(self.consumed);
        if remaining == 0 {
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe) {
                Ok(0) => Ok(0),
                Ok(_) => Err(invalid_data(format!(
                    "expanded OCI layer exceeds the configured {}-byte limit",
                    self.limit
                ))),
                Err(source) => Err(source),
            };
        }

        let allowed = usize::try_from(remaining).unwrap_or(usize::MAX).min(buffer.len());
        let read = self.inner.read(&mut buffer[..allowed])?;
        self.consumed += read as u64;
        Ok(read)
    }
}

struct ExtractionBudget {
    max_objects: u64,
    objects_created: u64,
}

impl ExtractionBudget {
    fn new(max_objects: u64) -> Self {
        Self {
            max_objects,
            objects_created: 0,
        }
    }

    fn consume_object(&mut self) -> io::Result<()> {
        if self.objects_created >= self.max_objects {
            return Err(invalid_data(format!(
                "archive would create more than the configured {} filesystem objects",
                self.max_objects
            )));
        }
        self.objects_created += 1;
        Ok(())
    }
}

#[derive(Default)]
struct PortablePathRegistry {
    by_case_folded_path: HashMap<String, PathBuf>,
}

impl PortablePathRegistry {
    fn register(&mut self, path: &Path) -> io::Result<()> {
        let mut prefix = PathBuf::new();
        let mut folded = String::new();
        for component in normal_components(path) {
            prefix.push(&component);
            if !folded.is_empty() {
                folded.push('/');
            }
            let component = component.to_str().ok_or_else(|| {
                invalid_data(format!(
                    "resolved archive path component {component:?} is not valid UTF-8"
                ))
            })?;
            folded.extend(component.chars().flat_map(char::to_lowercase));

            if let Some(existing) = self.by_case_folded_path.get(&folded) {
                if existing != &prefix {
                    return Err(invalid_data(format!(
                        "case-insensitive host path collision between {} and {}; OCI paths are case-sensitive",
                        quoted_path(existing),
                        quoted_path(&prefix)
                    )));
                }
            } else {
                self.by_case_folded_path.insert(folded.clone(), prefix.clone());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct PaxOverrides {
    path: Option<Vec<u8>>,
    link_path: Option<Vec<u8>>,
}

fn read_pax_overrides<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    max_bytes: u64,
) -> io::Result<PaxOverrides> {
    let expected = entry.size();
    if expected > max_bytes {
        return Err(invalid_data(format!(
            "PAX metadata payload is {expected} bytes, exceeding the configured {max_bytes}-byte limit"
        )));
    }
    let capacity = usize::try_from(expected)
        .map_err(|_| invalid_data("PAX metadata payload does not fit in host memory"))?;
    let mut payload = Vec::with_capacity(capacity);
    entry.read_to_end(&mut payload)?;
    if payload.len() as u64 != expected {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!(
                "PAX metadata declared {expected} bytes but yielded {} bytes",
                payload.len()
            ),
        ));
    }
    parse_pax_overrides(&payload)
}

fn read_gnu_long_value<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    max_bytes: u64,
    description: &str,
) -> io::Result<Vec<u8>> {
    let expected = entry.size();
    if expected > max_bytes {
        return Err(invalid_data(format!(
            "GNU {description} metadata payload is {expected} bytes, exceeding the configured {max_bytes}-byte limit"
        )));
    }
    let capacity = usize::try_from(expected).map_err(|_| {
        invalid_data(format!(
            "GNU {description} metadata does not fit in host memory"
        ))
    })?;
    let mut payload = Vec::with_capacity(capacity);
    entry.read_to_end(&mut payload)?;
    if payload.len() as u64 != expected {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!(
                "GNU {description} metadata declared {expected} bytes but yielded {} bytes",
                payload.len()
            ),
        ));
    }
    if payload.last() == Some(&0) {
        payload.pop();
    }
    if payload.is_empty() {
        return Err(invalid_data(format!(
            "GNU {description} metadata must not be empty"
        )));
    }
    Ok(payload)
}

fn parse_pax_overrides(payload: &[u8]) -> io::Result<PaxOverrides> {
    let mut overrides = PaxOverrides::default();
    let mut offset = 0usize;

    while offset < payload.len() {
        let length_end = payload[offset..]
            .iter()
            .position(|byte| *byte == b' ')
            .map(|relative| offset + relative)
            .ok_or_else(|| invalid_data("PAX record is missing its length separator"))?;
        if length_end == offset
            || payload[offset..length_end].iter().any(|byte| !byte.is_ascii_digit())
        {
            return Err(invalid_data("PAX record has an invalid decimal length"));
        }
        let length_text = std::str::from_utf8(&payload[offset..length_end])
            .map_err(|_| invalid_data("PAX record length is not ASCII"))?;
        let record_length = length_text
            .parse::<usize>()
            .map_err(|_| invalid_data("PAX record length overflows the host size type"))?;
        let record_end = offset
            .checked_add(record_length)
            .ok_or_else(|| invalid_data("PAX record length overflows"))?;
        if record_length <= length_end - offset + 2 || record_end > payload.len() {
            return Err(invalid_data(format!(
                "PAX record declares {record_length} bytes beyond the metadata payload"
            )));
        }
        if payload[record_end - 1] != b'\n' {
            return Err(invalid_data("PAX record is not newline terminated"));
        }

        let body = &payload[length_end + 1..record_end - 1];
        let equals = body
            .iter()
            .position(|byte| *byte == b'=')
            .ok_or_else(|| invalid_data("PAX record is missing '='"))?;
        let key = std::str::from_utf8(&body[..equals])
            .map_err(|_| invalid_data("PAX keyword is not valid UTF-8"))?;
        if key.is_empty() || key.bytes().any(|byte| byte.is_ascii_control() || byte == b' ') {
            return Err(invalid_data(
                "PAX keyword is empty or contains unsafe bytes",
            ));
        }
        let value = &body[equals + 1..];

        match key {
            "path" => set_pax_override(&mut overrides.path, value, "path")?,
            "linkpath" => set_pax_override(&mut overrides.link_path, value, "linkpath")?,
            "size" => {
                return Err(invalid_data(
                    "PAX size overrides are not accepted because they change tar stream framing",
                ));
            }
            "hdrcharset" if value != b"UTF-8" => {
                return Err(invalid_data(
                    "PAX hdrcharset must be UTF-8 for portable OCI paths",
                ));
            }
            "SCHILY.realsize" | "SCHILY.filetype" => {
                return Err(invalid_data(format!(
                    "unsupported sparse or special-file PAX extension keyword {key:?}"
                )));
            }
            _ if key.starts_with("GNU.") => {
                return Err(invalid_data(format!(
                    "unsupported GNU PAX extension keyword {key:?}"
                )));
            }
            _ if key.to_ascii_lowercase().contains("sparse") => {
                return Err(invalid_data(format!(
                    "unsupported sparse-file PAX extension keyword {key:?}"
                )));
            }
            _ => {}
        }
        offset = record_end;
    }

    Ok(overrides)
}

fn set_pax_override(slot: &mut Option<Vec<u8>>, value: &[u8], name: &str) -> io::Result<()> {
    if slot.is_some() {
        return Err(invalid_data(format!(
            "PAX metadata repeats the {name} keyword"
        )));
    }
    if value.is_empty() {
        return Err(invalid_data(format!(
            "PAX {name} override must not be empty"
        )));
    }
    *slot = Some(value.to_vec());
    Ok(())
}

fn normalize_oci_entry_path(raw: &[u8]) -> io::Result<Option<PathBuf>> {
    let parsed = parse_oci_path(raw, "archive entry path")?;
    if parsed.absolute {
        return Err(invalid_data(format!(
            "archive entry path {} is absolute",
            quoted_bytes(raw)
        )));
    }
    if parsed.components.contains(&"..") {
        return Err(invalid_data(format!(
            "archive entry path {} contains a parent-directory component",
            quoted_bytes(raw)
        )));
    }
    if parsed.components.is_empty() {
        return Ok(None);
    }

    let mut normalized = PathBuf::new();
    for component in parsed.components {
        normalized.push(component);
    }
    Ok(Some(normalized))
}

#[cfg(test)]
fn normalize_oci_link_target(base: &Path, raw: &[u8], description: &str) -> io::Result<PathBuf> {
    let target = parse_oci_link_target(raw, description)?;
    resolve_link_target(base, &target, &LinkMap::new())
}

fn parse_oci_link_target(raw: &[u8], description: &str) -> io::Result<LinkTarget> {
    let parsed = parse_oci_path(raw, description)?;
    let components = parsed
        .components
        .into_iter()
        .map(|component| {
            if component == ".." {
                LinkComponent::ParentDir
            } else {
                LinkComponent::Normal(OsString::from(component))
            }
        })
        .collect();
    Ok(LinkTarget {
        absolute: parsed.absolute,
        components,
    })
}

struct ParsedOciPath<'a> {
    absolute: bool,
    components: Vec<&'a str>,
}

fn parse_oci_path<'a>(raw: &'a [u8], description: &str) -> io::Result<ParsedOciPath<'a>> {
    if raw.is_empty() {
        return Err(invalid_data(format!("{description} is empty")));
    }
    if raw.len() > MAX_OCI_PATH_BYTES {
        return Err(invalid_data(format!(
            "{description} is {} bytes, exceeding the {MAX_OCI_PATH_BYTES}-byte limit",
            raw.len()
        )));
    }
    if raw.contains(&b'\\') {
        return Err(invalid_data(format!(
            "{description} {} contains a backslash; OCI paths use '/' on every host",
            quoted_bytes(raw)
        )));
    }
    if raw.iter().any(|byte| byte.is_ascii_control() || *byte == 0x7f) {
        return Err(invalid_data(format!(
            "{description} {} contains an ASCII control byte",
            quoted_bytes(raw)
        )));
    }
    let text = std::str::from_utf8(raw).map_err(|_| {
        invalid_data(format!(
            "{description} {} is not valid UTF-8",
            quoted_bytes(raw)
        ))
    })?;
    let absolute = text.starts_with('/');
    let mut components = Vec::new();
    for component in text.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        let bytes = component.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Err(invalid_data(format!(
                "{description} {} contains a Windows drive-shaped component",
                quoted_bytes(raw)
            )));
        }
        if bytes
            .iter()
            .any(|byte| matches!(byte, b'<' | b'>' | b':' | b'"' | b'|' | b'?' | b'*'))
        {
            return Err(invalid_data(format!(
                "{description} {} contains a Windows-special filename byte",
                quoted_bytes(raw)
            )));
        }
        if component != ".." && component.ends_with(['.', ' ']) {
            return Err(invalid_data(format!(
                "{description} {} contains a component ending in a dot or space, which is ambiguous on Windows",
                quoted_bytes(raw)
            )));
        }
        if is_windows_reserved_component(component) {
            return Err(invalid_data(format!(
                "{description} {} contains a Windows reserved device name",
                quoted_bytes(raw)
            )));
        }
        components.push(component);
        if components.len() > MAX_OCI_PATH_COMPONENTS {
            return Err(invalid_data(format!(
                "{description} has more than {MAX_OCI_PATH_COMPONENTS} components"
            )));
        }
    }
    Ok(ParsedOciPath {
        absolute,
        components,
    })
}

fn is_windows_reserved_component(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component);
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$"]
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return true;
    }

    let Some((prefix, suffix)) = stem.split_at_checked(3) else {
        return false;
    };
    (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
        && matches!(
            suffix,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
}

fn oci_whiteout_name(path: &Path) -> Option<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".wh."))
}

struct ExtractedArchive {
    temp: tempfile::TempDir,
    links: LinkMap,
}

impl ExtractedArchive {
    fn path(&self) -> &Path {
        self.temp.path()
    }
}

/// Extracts a `.tar` or `.tar.gz` (sniffed by magic) to a fresh tempdir.
/// Archive symlinks remain virtual and are resolved by [`ImageRoot`], so the
/// host kernel never follows or creates an untrusted link.
fn extract_archive(
    archive: &Path,
    limits: &OciArchiveLimits,
) -> Result<ExtractedArchive, GuardError> {
    let file = fs::File::open(archive).map_err(|source| GuardError::OciArchiveOpen {
        path: archive.to_path_buf(),
        source,
    })?;
    let temp = tempfile::tempdir().map_err(|source| GuardError::OciArchiveExtract {
        path: archive.to_path_buf(),
        source,
    })?;

    let links = if is_gzip_magic(&file) {
        let decoder = MultiGzDecoder::new(file);
        let limited = ExpandedLimitReader::new(decoder, limits.max_expanded_bytes);
        let mut archive_reader = tar::Archive::new(limited);
        unpack_archive_safely(&mut archive_reader, temp.path(), archive, limits)
    } else {
        let limited = ExpandedLimitReader::new(file, limits.max_expanded_bytes);
        let mut archive_reader = tar::Archive::new(limited);
        unpack_archive_safely(&mut archive_reader, temp.path(), archive, limits)
    };
    let links = match links {
        Ok(links) => links,
        Err(extract_error) => {
            let extraction_root = temp.path().to_path_buf();
            if let Err(cleanup_error) = temp.close() {
                return Err(archive_extract_error(
                    archive,
                    io::Error::new(
                        cleanup_error.kind(),
                        format!(
                            "{extract_error}; additionally failed to remove private extraction root {}: {cleanup_error}",
                            quoted_path(&extraction_root)
                        ),
                    ),
                ));
            }
            return Err(extract_error);
        }
    };

    Ok(ExtractedArchive { temp, links })
}

/// Extracts only the filesystem entry types needed for OCI credential
/// scanning. File contents remain streaming, and no archive path is passed to
/// `tar`'s generic unpacking routines.
/// Ownership, timestamps, modes, and extended attributes are intentionally not
/// applied: this is a private, short-lived scan representation rather than a
/// runnable root filesystem, and materializing privileged metadata would add
/// host effects without changing any credential finding.
///
/// `links` models the current in-root symlink namespace. It lets an entry such
/// as `lib/tool` be written directly to `usr/lib/tool` after a preceding
/// `lib -> /usr/lib`, without letting the host kernel traverse `lib`. Replacing
/// an existing final component unlinks it before creation, which preserves tar
/// overwrite behavior and prevents truncating another inode through a hardlink.
fn unpack_archive_safely<R: Read>(
    archive_reader: &mut tar::Archive<R>,
    destination: &Path,
    archive_path: &Path,
    limits: &OciArchiveLimits,
) -> Result<LinkMap, GuardError> {
    // Continue through zero padding so concatenated gzip members or data after
    // an early zero block cannot hide later entries from the scanner.
    archive_reader.set_ignore_zeros(true);
    let entries = archive_reader
        .entries()
        .map_err(|source| archive_extract_error(archive_path, source))?
        .raw(true);
    let mut links = LinkMap::new();
    let mut pending_pax = None;
    let mut pending_gnu_path = None;
    let mut pending_gnu_link = None;
    let mut budget = ExtractionBudget::new(limits.max_filesystem_objects);
    let mut portable_paths = PortablePathRegistry::default();

    for (index, entry) in entries.enumerate() {
        let entry_number = index + 1;
        let mut entry = entry.map_err(|source| archive_extract_error(archive_path, source))?;
        let entry_type = entry.header().entry_type();

        if entry_number as u64 > limits.max_headers {
            return Err(archive_extract_error(
                archive_path,
                invalid_data(format!(
                    "archive contains more than the configured {} tar headers",
                    limits.max_headers
                )),
            ));
        }

        if entry_type.is_pax_global_extensions() || entry_type.is_pax_local_extensions() {
            let overrides =
                read_pax_overrides(&mut entry, limits.max_pax_bytes).map_err(|source| {
                    archive_extract_error(
                        archive_path,
                        io::Error::new(
                            source.kind(),
                            format!("archive PAX header #{entry_number} was rejected: {source}"),
                        ),
                    )
                })?;
            if entry_type.is_pax_global_extensions() {
                if overrides.path.is_some() || overrides.link_path.is_some() {
                    return Err(archive_extract_error(
                        archive_path,
                        invalid_data(format!(
                            "archive PAX global header #{entry_number} contains path or linkpath; path overrides must be local to one entry"
                        )),
                    ));
                }
            } else {
                if pending_pax.is_some() {
                    return Err(archive_extract_error(
                        archive_path,
                        invalid_data(format!(
                            "archive PAX header #{entry_number} follows another local PAX header without an intervening filesystem entry"
                        )),
                    ));
                }
                pending_pax = Some(overrides);
            }
            continue;
        }

        if entry_type.is_gnu_longname() || entry_type.is_gnu_longlink() {
            let (slot, description) = if entry_type.is_gnu_longname() {
                (&mut pending_gnu_path, "long-name")
            } else {
                (&mut pending_gnu_link, "long-link")
            };
            if slot.is_some() {
                return Err(archive_extract_error(
                    archive_path,
                    invalid_data(format!(
                        "archive GNU {description} header #{entry_number} follows another {description} header without an intervening filesystem entry"
                    )),
                ));
            }
            *slot = Some(
                read_gnu_long_value(&mut entry, limits.max_pax_bytes, description).map_err(
                    |source| {
                        archive_extract_error(
                            archive_path,
                            io::Error::new(
                                source.kind(),
                                format!(
                                    "archive GNU {description} header #{entry_number} was rejected: {source}"
                                ),
                            ),
                        )
                    },
                )?,
            );
            continue;
        }

        let pax = pending_pax.take().unwrap_or_default();
        let gnu_path = pending_gnu_path.take();
        let gnu_link = pending_gnu_link.take();
        let header_path = entry.path_bytes();
        // Match GNU tar/tar-rs precedence: a GNU long-name/link wins over a
        // POSIX PAX override when an archive contains both representations.
        let raw_path = gnu_path.as_deref().or(pax.path.as_deref()).unwrap_or(header_path.as_ref());
        let logical_path = normalize_oci_entry_path(raw_path).map_err(|source| {
            archive_extract_error(
                archive_path,
                contextualize_archive_bytes_error(entry_number, raw_path, source),
            )
        })?;

        let header_link = entry.link_name_bytes();
        let raw_link = gnu_link.as_deref().or(pax.link_path.as_deref()).or(header_link.as_deref());
        if pax.link_path.is_some() && !matches!(entry_type, EntryType::Symlink | EntryType::Link) {
            return Err(archive_extract_error(
                archive_path,
                contextualize_archive_bytes_error(
                    entry_number,
                    raw_path,
                    invalid_data("PAX linkpath is present on a non-link archive entry"),
                ),
            ));
        }

        if logical_path.is_none() {
            if entry_type != EntryType::Directory || entry.size() != 0 {
                return Err(archive_extract_error(
                    archive_path,
                    contextualize_archive_bytes_error(
                        entry_number,
                        raw_path,
                        invalid_data(
                            "the archive root entry is accepted only as a zero-size directory",
                        ),
                    ),
                ));
            }
            continue;
        }
        let logical_path = logical_path.expect("root path handled above");

        if !matches!(
            entry_type,
            EntryType::Regular | EntryType::Directory | EntryType::Symlink | EntryType::Link
        ) {
            return Err(archive_extract_error(
                archive_path,
                contextualize_archive_error(
                    entry_number,
                    &logical_path,
                    invalid_data(format!(
                        "unsupported archive entry type 0x{:02x}; only regular files, directories, POSIX PAX metadata, symbolic links, hardlinks, and OCI whiteouts are accepted",
                        entry_type.as_byte()
                    )),
                ),
            ));
        }

        if let Some(whiteout_name) = oci_whiteout_name(&logical_path) {
            if whiteout_name.is_empty() {
                return Err(archive_extract_error(
                    archive_path,
                    contextualize_archive_error(
                        entry_number,
                        &logical_path,
                        invalid_data("OCI whiteout marker has no target basename"),
                    ),
                ));
            }
            if entry_type != EntryType::Regular || entry.size() != 0 {
                return Err(archive_extract_error(
                    archive_path,
                    contextualize_archive_error(
                        entry_number,
                        &logical_path,
                        invalid_data("OCI whiteout markers must be zero-size regular files"),
                    ),
                ));
            }
            // This API scans one changeset with no parent root. OCI whiteouts
            // affect only lower layers and are hidden themselves; same-layer
            // entries remain visible regardless of marker ordering.
            continue;
        }

        if entry_type != EntryType::Regular && entry.size() != 0 {
            return Err(archive_extract_error(
                archive_path,
                contextualize_archive_error(
                    entry_number,
                    &logical_path,
                    invalid_data(format!(
                        "archive entry type 0x{:02x} must have a zero-size payload, but declares {} bytes",
                        entry_type.as_byte(),
                        entry.size()
                    )),
                ),
            ));
        }

        let destination_path =
            resolve_entry_destination(&logical_path, &links).map_err(|source| {
                archive_extract_error(
                    archive_path,
                    contextualize_archive_error(entry_number, &logical_path, source),
                )
            })?;
        portable_paths.register(&destination_path).map_err(|source| {
            archive_extract_error(
                archive_path,
                contextualize_archive_error(entry_number, &logical_path, source),
            )
        })?;
        let parent = destination_path.parent().unwrap_or_else(|| Path::new(""));
        ensure_real_directories(destination, parent, &mut budget).map_err(|source| {
            archive_extract_error(
                archive_path,
                contextualize_archive_error(entry_number, &logical_path, source),
            )
        })?;

        let result = match entry_type {
            EntryType::Regular => extract_regular_file(
                &mut entry,
                destination,
                &destination_path,
                &mut links,
                &mut budget,
            ),
            EntryType::Directory => {
                extract_directory(destination, &destination_path, &mut links, &mut budget)
            }
            EntryType::Symlink => {
                let raw_target = raw_link.ok_or_else(|| {
                    archive_extract_error(
                        archive_path,
                        invalid_data(format!(
                            "archive entry #{entry_number} {} has no symbolic-link target",
                            quoted_path(&logical_path)
                        )),
                    )
                })?;
                extract_symlink(
                    destination,
                    &destination_path,
                    raw_target,
                    &mut links,
                    &mut budget,
                )
            }
            EntryType::Link => {
                let raw_target = raw_link.ok_or_else(|| {
                    archive_extract_error(
                        archive_path,
                        invalid_data(format!(
                            "archive entry #{entry_number} {} has no hardlink target",
                            quoted_path(&logical_path)
                        )),
                    )
                })?;
                extract_hardlink(
                    destination,
                    &destination_path,
                    raw_target,
                    &mut links,
                    &mut budget,
                )
            }
            _ => unreachable!("unsupported archive entry types were rejected above"),
        };

        result.map_err(|source| {
            archive_extract_error(
                archive_path,
                contextualize_archive_error(entry_number, &logical_path, source),
            )
        })?;
    }

    if pending_pax.is_some() || pending_gnu_path.is_some() || pending_gnu_link.is_some() {
        return Err(archive_extract_error(
            archive_path,
            invalid_data("archive ends with PAX or GNU path metadata that has no filesystem entry"),
        ));
    }

    // A chain can be assembled entirely from forward references, so checking
    // only the newly-added edge does not enforce the hop limit on older links.
    // Validate every surviving link after the stream is consumed. Sorting
    // keeps the first reported invalid chain deterministic.
    let mut link_paths: Vec<_> = links.keys().cloned().collect();
    link_paths.sort();
    for link_path in link_paths {
        resolve_with_link_map(&link_path, &links, true).map_err(|source| {
            archive_extract_error(
                archive_path,
                io::Error::new(
                    source.kind(),
                    format!(
                        "archive symbolic link {} failed final validation: {source}",
                        quoted_path(&link_path)
                    ),
                ),
            )
        })?;
    }

    Ok(links)
}

fn extract_regular_file<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    root: &Path,
    destination: &Path,
    links: &mut LinkMap,
    budget: &mut ExtractionBudget,
) -> io::Result<()> {
    budget.consume_object()?;
    replace_existing(root, destination, links)?;
    let host_path = root.join(destination);
    let mut file = OpenOptions::new().write(true).create_new(true).open(&host_path)?;
    let expected = entry.size();
    let written = io::copy(entry, &mut file)?;
    if written != expected {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("regular archive entry declared {expected} bytes but yielded {written} bytes"),
        ));
    }
    Ok(())
}

fn extract_directory(
    root: &Path,
    destination: &Path,
    links: &mut LinkMap,
    budget: &mut ExtractionBudget,
) -> io::Result<()> {
    let host_path = root.join(destination);
    if links.contains_key(destination) {
        budget.consume_object()?;
        replace_existing(root, destination, links)?;
        return fs::create_dir(&host_path);
    }
    match fs::symlink_metadata(&host_path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(()),
        Ok(_) => {
            budget.consume_object()?;
            replace_existing(root, destination, links)?;
            fs::create_dir(&host_path)
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            budget.consume_object()?;
            fs::create_dir(&host_path)
        }
        Err(source) => Err(source),
    }
}

fn extract_symlink(
    root: &Path,
    destination: &Path,
    raw_target: &[u8],
    links: &mut LinkMap,
    budget: &mut ExtractionBudget,
) -> io::Result<()> {
    let target = parse_oci_link_target(raw_target, "archive symbolic link")?;

    // Replacing `destination` also removes every symlink nested below an old
    // directory at that location. Update the model before checking the new
    // edge so cycles introduced by ordering are rejected deterministically.
    let stale_links = take_links_at_or_below(links, destination);
    links.insert(destination.to_path_buf(), target.clone());
    if let Err(source) = resolve_with_link_map(destination, links, true) {
        links.remove(destination);
        links.extend(stale_links);
        return Err(io::Error::new(
            source.kind(),
            format!(
                "symbolic link target {} is invalid: {source}",
                quoted_bytes(raw_target)
            ),
        ));
    }

    if let Err(source) = budget.consume_object() {
        links.remove(destination);
        links.extend(stale_links);
        return Err(source);
    }
    if let Err(source) = remove_existing_nofollow(&root.join(destination)) {
        links.remove(destination);
        links.extend(stale_links);
        return Err(source);
    }
    // Keep links virtual. This avoids Windows symlink privilege/type
    // requirements and ensures no archive-created link is ever traversed by
    // a host filesystem operation.
    Ok(())
}

fn extract_hardlink(
    root: &Path,
    destination: &Path,
    raw_target: &[u8],
    links: &mut LinkMap,
    budget: &mut ExtractionBudget,
) -> io::Result<()> {
    let target = parse_oci_link_target(raw_target, "archive hardlink")?;
    let target = resolve_link_target(Path::new(""), &target, links).map_err(|source| {
        io::Error::new(
            source.kind(),
            format!(
                "hardlink target {} is invalid: {source}",
                quoted_bytes(raw_target)
            ),
        )
    })?;
    validate_existing_real_parent(root, &target)?;
    let target_host = root.join(&target);
    let target_metadata = match fs::symlink_metadata(&target_host) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Err(invalid_data(format!(
                "hardlink target {} does not exist yet; forward hardlinks are not accepted",
                quoted_bytes(raw_target)
            )));
        }
        Err(source) => return Err(source),
    };
    if !target_metadata.is_file() || target_metadata.file_type().is_symlink() {
        return Err(invalid_data(format!(
            "hardlink target {} does not resolve to an existing regular file",
            quoted_bytes(raw_target)
        )));
    }

    budget.consume_object()?;
    replace_existing(root, destination, links)?;
    fs::hard_link(target_host, root.join(destination))
}

fn resolve_entry_destination(logical_path: &Path, links: &LinkMap) -> io::Result<PathBuf> {
    let name = logical_path.file_name().ok_or_else(|| {
        invalid_data(format!(
            "archive entry path {} has no filename",
            quoted_path(logical_path)
        ))
    })?;
    let parent = logical_path.parent().unwrap_or_else(|| Path::new(""));
    let mut destination = resolve_with_link_map(parent, links, true)?;
    destination.push(name);
    Ok(destination)
}

fn resolve_with_link_map(path: &Path, links: &LinkMap, follow_final: bool) -> io::Result<PathBuf> {
    resolve_link_components(
        PathBuf::new(),
        normal_link_components(path),
        links,
        follow_final,
    )
}

fn resolve_link_target(base: &Path, target: &LinkTarget, links: &LinkMap) -> io::Result<PathBuf> {
    let resolved = if target.absolute {
        PathBuf::new()
    } else {
        base.to_path_buf()
    };
    resolve_link_components(
        resolved,
        target.components.iter().cloned().collect(),
        links,
        true,
    )
}

fn resolve_link_components(
    mut resolved: PathBuf,
    mut pending: VecDeque<LinkComponent>,
    links: &LinkMap,
    follow_final: bool,
) -> io::Result<PathBuf> {
    let mut visited_states = HashSet::new();
    let mut followed_links = 0usize;

    while let Some(component) = pending.pop_front() {
        let component = match component {
            LinkComponent::Normal(component) => component,
            LinkComponent::ParentDir => {
                if !resolved.pop() {
                    return Err(invalid_data(
                        "archive symbolic-link target escapes the image root",
                    ));
                }
                continue;
            }
        };
        resolved.push(component);
        let should_follow = follow_final || !pending.is_empty();
        let Some(target) = links.get(&resolved).filter(|_| should_follow) else {
            continue;
        };

        followed_links += 1;
        if followed_links > MAX_SYMLINK_HOPS {
            return Err(invalid_data(format!(
                "archive symbolic-link chain exceeds {MAX_SYMLINK_HOPS} links at {}",
                quoted_path(&resolved)
            )));
        }
        if !visited_states.insert((resolved.clone(), pending.clone())) {
            return Err(invalid_data(format!(
                "archive symbolic-link cycle encountered at {}",
                quoted_path(&resolved)
            )));
        }
        apply_link_target(&mut resolved, &mut pending, target);
    }

    Ok(resolved)
}

fn normalize_root_relative_path(path: &Path, description: &str) -> io::Result<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(component) => {
                validate_report_component(component, description)?;
                normalized.push(component);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(invalid_data(format!(
                    "{description} {} contains a parent-directory component",
                    quoted_path(path)
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid_data(format!(
                    "{description} {} is absolute",
                    quoted_path(path)
                )));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(invalid_data(format!(
            "{description} {} is empty",
            quoted_path(path)
        )));
    }
    Ok(normalized)
}

fn validate_report_component(component: &OsStr, description: &str) -> io::Result<()> {
    let text = component.to_str().ok_or_else(|| {
        invalid_data(format!(
            "{description} component {component:?} is not valid UTF-8 and cannot be safely reported"
        ))
    })?;
    if text.chars().any(char::is_control) {
        return Err(invalid_data(format!(
            "{description} component {component:?} contains a control character and cannot be safely reported"
        )));
    }
    Ok(())
}

#[cfg(test)]
fn normalize_symlink_target(base: &Path, target: &Path, description: &str) -> io::Result<PathBuf> {
    let target = parse_host_link_target(target, description)?;
    resolve_link_target(base, &target, &LinkMap::new())
}

fn normal_components(path: &Path) -> VecDeque<OsString> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(component) => Some(component.to_os_string()),
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => None,
        })
        .collect()
}

fn normal_link_components(path: &Path) -> VecDeque<LinkComponent> {
    normal_components(path).into_iter().map(LinkComponent::Normal).collect()
}

fn apply_link_target(
    resolved: &mut PathBuf,
    pending: &mut VecDeque<LinkComponent>,
    target: &LinkTarget,
) {
    let _ = resolved.pop();
    if target.absolute {
        resolved.clear();
    }
    for component in target.components.iter().rev() {
        pending.push_front(component.clone());
    }
}

fn parse_host_link_target(target: &Path, description: &str) -> io::Result<LinkTarget> {
    if target.as_os_str().is_empty() {
        return Err(invalid_data(format!("{description} target is empty")));
    }

    let mut absolute = false;
    let mut components = Vec::new();
    for component in target.components() {
        match component {
            Component::Normal(component) => {
                components.push(LinkComponent::Normal(component.to_os_string()));
            }
            Component::CurDir => {}
            Component::ParentDir => components.push(LinkComponent::ParentDir),
            Component::RootDir => absolute = true,
            Component::Prefix(_) => {
                return Err(invalid_data(format!(
                    "{description} target {} has a host-specific path prefix",
                    quoted_path(target)
                )));
            }
        }
    }
    Ok(LinkTarget {
        absolute,
        components,
    })
}

fn ensure_real_directories(
    root: &Path,
    relative: &Path,
    budget: &mut ExtractionBudget,
) -> io::Result<()> {
    let mut current = root.to_path_buf();
    for component in normal_components(relative) {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(invalid_data(format!(
                    "resolved archive parent {} is not a real directory",
                    quoted_path(&current)
                )));
            }
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                budget.consume_object()?;
                fs::create_dir(&current)?;
            }
            Err(source) => return Err(source),
        }
    }
    Ok(())
}

fn validate_existing_real_parent(root: &Path, relative: &Path) -> io::Result<()> {
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    let mut current = root.to_path_buf();
    for component in normal_components(parent) {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(invalid_data(format!(
                    "hardlink target parent {} is not a real directory",
                    quoted_path(&current)
                )));
            }
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                return Err(invalid_data(format!(
                    "hardlink target parent {} does not exist yet; forward hardlinks are not accepted",
                    quoted_path(relative)
                )));
            }
            Err(source) => return Err(source),
        }
    }
    Ok(())
}

fn replace_existing(root: &Path, destination: &Path, links: &mut LinkMap) -> io::Result<()> {
    prune_links_at_or_below(links, destination);
    remove_existing_nofollow(&root.join(destination))
}

fn remove_existing_nofollow(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(source),
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        remove_directory_tree_nofollow(path)
    } else {
        fs::remove_file(path)
    }
}

fn remove_directory_tree_nofollow(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        let metadata = fs::symlink_metadata(&child)?;
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            remove_directory_tree_nofollow(&child)?;
        } else {
            fs::remove_file(&child)?;
        }
    }
    fs::remove_dir(path)
}

fn take_links_at_or_below(links: &mut LinkMap, destination: &Path) -> Vec<(PathBuf, LinkTarget)> {
    let stale: Vec<_> =
        links.keys().filter(|path| path.starts_with(destination)).cloned().collect();
    stale
        .into_iter()
        .filter_map(|path| links.remove(&path).map(|target| (path, target)))
        .collect()
}

fn prune_links_at_or_below(links: &mut LinkMap, destination: &Path) {
    let _ = take_links_at_or_below(links, destination);
}

fn archive_extract_error(path: &Path, source: io::Error) -> GuardError {
    GuardError::OciArchiveExtract {
        path: path.to_path_buf(),
        source: io::Error::new(source.kind(), sanitize_error_message(&source.to_string())),
    }
}

fn contextualize_archive_error(index: usize, path: &Path, source: io::Error) -> io::Error {
    io::Error::new(
        source.kind(),
        format!(
            "archive entry #{index} {} was rejected: {source}",
            quoted_path(path)
        ),
    )
}

fn contextualize_archive_bytes_error(index: usize, path: &[u8], source: io::Error) -> io::Error {
    io::Error::new(
        source.kind(),
        format!(
            "archive entry #{index} {} was rejected: {source}",
            quoted_bytes(path)
        ),
    )
}

fn quoted_path(path: &Path) -> String {
    format!("{:?}", path.as_os_str())
}

fn quoted_bytes(bytes: &[u8]) -> String {
    let escaped: String = bytes
        .iter()
        .flat_map(|byte| std::ascii::escape_default(*byte))
        .map(char::from)
        .collect();
    format!("b\"{escaped}\"")
}

fn sanitize_error_message(message: &str) -> String {
    message.chars().flat_map(char::escape_default).collect()
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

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

    /// Verifies container-absolute and relative link targets are normalized
    /// lexically, with attempts to cross the image root rejected.
    ///
    /// @tag image-credential-guard
    /// @tag security
    #[test]
    fn link_target_normalization_is_container_rooted() {
        let mut log = TestLog::new("link_target_normalization_is_container_rooted");

        let absolute =
            normalize_symlink_target(Path::new("usr/bin"), Path::new("/bin/tool"), "test link")
                .expect("container-absolute target");
        let relative =
            normalize_symlink_target(Path::new("usr/lib"), Path::new("../share/key"), "test link")
                .expect("safe relative target");
        let escape =
            normalize_symlink_target(Path::new("etc"), Path::new("../../host"), "test link")
                .expect_err("escaping relative target");
        let sanitized = sanitize_error_message("bad\nheader\u{1b}");
        log.record(format!(
            "absolute={absolute:?} relative={relative:?} escape={escape} sanitized={sanitized}"
        ));

        assert_eq!(absolute, Path::new("bin/tool"));
        assert_eq!(relative, Path::new("usr/share/key"));
        assert!(escape.to_string().contains("escapes the image root"));
        assert!(sanitized.contains("\\n"));
        assert!(!sanitized.chars().any(char::is_control));
    }

    /// Verifies OCI archive paths use the same POSIX grammar on Linux, macOS,
    /// and Windows without delegating separator or prefix rules to the host.
    ///
    /// @tag image-credential-guard
    /// @tag security
    #[test]
    fn oci_path_parser_is_host_independent() {
        let mut log = TestLog::new("oci_path_parser_is_host_independent");
        let relative = normalize_oci_entry_path(b"./etc//ssh/./key")
            .expect("portable relative path")
            .expect("non-root path");
        let root = normalize_oci_entry_path(b"./").expect("portable root entry");
        let absolute =
            normalize_oci_link_target(Path::new("usr/lib"), b"/etc/shadow", "test symlink")
                .expect("container-absolute link");
        let relative_link =
            normalize_oci_link_target(Path::new("usr/lib"), b"../share/key", "test symlink")
                .expect("relative link");
        let backslash =
            normalize_oci_entry_path(b"etc\\..\\host").expect_err("ambiguous backslashes");
        let drive = normalize_oci_entry_path(b"C:/host").expect_err("drive-shaped path");
        let alternate_stream =
            normalize_oci_entry_path(b"file:stream").expect_err("alternate data stream");
        let device = normalize_oci_entry_path(b"NUL.txt").expect_err("reserved device name");
        let trailing =
            normalize_oci_entry_path(b"trailing.").expect_err("Windows-normalized trailing dot");
        let non_utf8 = normalize_oci_entry_path(b"bad-\xff").expect_err("non-UTF-8 path");
        let unsafe_report = normalize_root_relative_path(
            Path::new("etc/ssh/ssh_host_bad\n_key"),
            "image scan path",
        )
        .expect_err("control character in report path");
        log.record(format!(
            "relative={relative:?} root={root:?} absolute={absolute:?} relative_link={relative_link:?} backslash={backslash} drive={drive} alternate_stream={alternate_stream} device={device} trailing={trailing} non_utf8={non_utf8} unsafe_report={unsafe_report}"
        ));

        assert_eq!(relative, Path::new("etc/ssh/key"));
        assert!(root.is_none());
        assert_eq!(absolute, Path::new("etc/shadow"));
        assert_eq!(relative_link, Path::new("usr/share/key"));
        assert!(backslash.to_string().contains("backslash"));
        assert!(drive.to_string().contains("Windows drive-shaped"));
        assert!(alternate_stream.to_string().contains("Windows-special"));
        assert!(device.to_string().contains("Windows reserved"));
        assert!(trailing.to_string().contains("ending in a dot or space"));
        assert!(non_utf8.to_string().contains("not valid UTF-8"));
        assert!(unsafe_report.to_string().contains("cannot be safely reported"));
        assert!(
            !format!("{non_utf8}").chars().any(char::is_control),
            "raw byte escaped the diagnostic"
        );
    }

    /// Verifies the bounded PAX parser accepts path metadata and rejects size
    /// or GNU framing extensions before they can alter entry boundaries.
    ///
    /// @tag image-credential-guard
    /// @tag security
    #[test]
    fn pax_parser_rejects_framing_extensions() {
        let mut log = TestLog::new("pax_parser_rejects_framing_extensions");
        let parsed = parse_pax_overrides(b"14 path=etc/x\n").expect("valid PAX path");
        let size = parse_pax_overrides(b"10 size=0\n").expect_err("PAX size override");
        let gnu =
            parse_pax_overrides(b"20 GNU.sparse.map=0\n").expect_err("GNU sparse PAX extension");
        let schily = parse_pax_overrides(b"26 SCHILY.filetype=sparse\n")
            .expect_err("SCHILY sparse PAX extension");
        log.record(format!(
            "parsed={parsed:?} size={size} gnu={gnu} schily={schily}"
        ));

        assert_eq!(parsed.path.as_deref(), Some(b"etc/x".as_slice()));
        assert!(size.to_string().contains("size overrides"));
        assert!(gnu.to_string().contains("GNU PAX extension"));
        assert!(schily.to_string().contains("sparse or special-file"));
    }

    /// Verifies archive destinations below accepted symlinked directories are
    /// resolved in the virtual image namespace and cycles are deterministic.
    ///
    /// @tag image-credential-guard
    /// @tag security
    #[test]
    fn archive_link_map_resolves_parent_links_and_rejects_cycles() {
        let mut log = TestLog::new("archive_link_map_resolves_parent_links_and_rejects_cycles");
        let mut links = HashMap::new();
        links.insert(
            PathBuf::from("lib"),
            parse_oci_link_target(b"/usr/lib", "test link").expect("parse link target"),
        );
        links.insert(
            PathBuf::from("usr/lib/current"),
            parse_oci_link_target(b"/opt/current", "test link").expect("parse link target"),
        );

        let below_link =
            resolve_entry_destination(Path::new("lib/tool"), &links).expect("resolve parent link");
        let below_chain = resolve_entry_destination(Path::new("lib/current/secret"), &links)
            .expect("resolve parent link chain");

        links.insert(
            PathBuf::from("cycle-a"),
            parse_oci_link_target(b"/cycle-b", "test link").expect("parse link target"),
        );
        links.insert(
            PathBuf::from("cycle-b"),
            parse_oci_link_target(b"/cycle-a", "test link").expect("parse link target"),
        );
        let cycle =
            resolve_with_link_map(Path::new("cycle-a/file"), &links, true).expect_err("link cycle");

        links.insert(
            PathBuf::from("pivot"),
            parse_oci_link_target(b"/deep/inner", "test link").expect("parse link target"),
        );
        links.insert(
            PathBuf::from("dynamic"),
            parse_oci_link_target(b"pivot/../target", "test link").expect("parse link target"),
        );
        let dynamic_parent = resolve_with_link_map(Path::new("dynamic/file"), &links, true)
            .expect("resolve parent after nested link");
        links.insert(
            PathBuf::from("repeat"),
            parse_oci_link_target(b"/dir", "test link").expect("parse link target"),
        );
        links.insert(
            PathBuf::from("repeat-path"),
            parse_oci_link_target(b"repeat/../repeat/leaf", "test link")
                .expect("parse link target"),
        );
        let repeated_link = resolve_with_link_map(Path::new("repeat-path"), &links, true)
            .expect("revisiting a link with a new suffix is not a cycle");

        let mut long_chain = HashMap::new();
        for index in 0..=MAX_SYMLINK_HOPS {
            long_chain.insert(
                PathBuf::from(format!("long-{index}")),
                parse_oci_link_target(format!("/long-{}", index + 1).as_bytes(), "test link")
                    .expect("parse link target"),
            );
        }
        let too_long = resolve_with_link_map(Path::new("long-0"), &long_chain, true)
            .expect_err("overlong link chain");
        log.record(format!(
            "below_link={below_link:?} below_chain={below_chain:?} dynamic_parent={dynamic_parent:?} repeated_link={repeated_link:?} cycle={cycle} too_long={too_long}"
        ));

        assert_eq!(below_link, Path::new("usr/lib/tool"));
        assert_eq!(below_chain, Path::new("opt/current/secret"));
        assert_eq!(dynamic_parent, Path::new("deep/target/file"));
        assert_eq!(repeated_link, Path::new("dir/leaf"));
        assert!(cycle.to_string().contains("cycle"));
        assert!(too_long.to_string().contains("exceeds"));
    }

    /// Verifies mounted-image path resolution never follows image links in the
    /// host namespace and still supports safe container-absolute links.
    ///
    /// @tag image-credential-guard
    /// @tag security
    #[test]
    #[cfg(unix)]
    fn image_root_resolver_rebases_links_and_rejects_escape_chains() {
        use std::os::unix::fs::symlink;

        let mut log = TestLog::new("image_root_resolver_rebases_links_and_rejects_escape_chains");
        let root = tempfile::tempdir().expect("image root");
        let external = tempfile::tempdir().expect("external host directory");
        fs::create_dir_all(root.path().join("inside/etc")).expect("create in-image target");
        fs::write(root.path().join("inside/etc/shadow"), b"inside\n")
            .expect("write in-image target");
        fs::write(external.path().join("shadow"), b"outside\n").expect("write external canary");

        symlink("/inside/etc", root.path().join("etc")).expect("absolute in-image symlink");
        symlink(external.path(), root.path().join("host-absolute"))
            .expect("host-shaped absolute symlink");
        symlink("escape-next", root.path().join("escape-first")).expect("first escape link");
        symlink("../outside", root.path().join("escape-next")).expect("escaping second link");
        symlink("cycle-b", root.path().join("cycle-a")).expect("first cycle link");
        symlink("cycle-a", root.path().join("cycle-b")).expect("second cycle link");

        let image = ImageRoot::new(root.path()).expect("construct rooted resolver");
        let safe = image
            .resolve(Path::new("etc/shadow"))
            .expect("resolve safe absolute link")
            .expect("safe target exists");
        let host_absolute = image
            .resolve(Path::new("host-absolute/shadow"))
            .expect("host absolute link is interpreted in-image");
        let escape = image
            .resolve(Path::new("escape-first/file"))
            .expect_err("escaping chain rejected");
        let cycle = image.resolve(Path::new("cycle-a/file")).expect_err("cycle rejected");
        log.record(format!(
            "safe={} host_absolute={host_absolute:?} escape={escape} cycle={cycle}",
            safe.host_path.display()
        ));

        assert_eq!(safe.host_path, root.path().join("inside/etc/shadow"));
        assert!(
            host_absolute.is_none(),
            "host-shaped absolute target must be looked up below the image root"
        );
        assert!(escape.to_string().contains("escapes the image root"));
        assert!(cycle.to_string().contains("cycle"));
        assert_eq!(
            fs::read(external.path().join("shadow")).expect("read external canary"),
            b"outside\n"
        );
    }
}
