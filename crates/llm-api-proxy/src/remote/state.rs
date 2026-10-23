// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's CA state directory (`serve-remote --state-dir`).
//!
//! The remote proxy keeps one CA for its whole life, because every device
//! that uses it pins and caches that CA's certificate
//! (`specs/Remote-LLM-Proxy-Trust.md` § Certificate distribution). The directory
//! holds three files:
//!
//! | File | Mode | Contents |
//! | --- | --- | --- |
//! | `ca.pem` | `0644` | the CA certificate (public) |
//! | `ca-key.pem` | `0600` | the CA signing key; never leaves the proxy host |
//! | `ca.json` | `0644` | [`CaMetadata`]: `{sha256, not_after, rotated_at, name_constraints}` |
//!
//! [`CaStateDir::load_or_generate`] creates them on the first start and
//! reuses them afterwards; [`CaStateDir::rotate`] replaces all three with a
//! new key and certificate. Every file is written to a temporary name created
//! with its final mode already in place and then renamed over the old one,
//! the metadata last, so a reader never sees a file at a wider mode and a
//! running proxy that notices the new `ca.json` finds a matching pair.
//! [`CaStateDir::load`] checks that the three files agree (the key belongs to
//! the certificate, the metadata describes it) and refuses anything else, so
//! a half-written rotation is never served.
//!
//! The key is read into a [`ProxyCa`], whose `Debug` output redacts it, and
//! is never logged, served or serialised by this module.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rcgen::KeyPair;
use serde::{Deserialize, Serialize};

use super::ca::{self, CaError, InspectedCa, NameConstraintSet, PublicName};

/// The CA certificate file in the state directory.
pub const CA_CERT_FILE: &str = "ca.pem";
/// The CA signing key file in the state directory (mode `0600`).
pub const CA_KEY_FILE: &str = "ca-key.pem";
/// The CA metadata file in the state directory.
pub const CA_METADATA_FILE: &str = "ca.json";
/// Common name of the CA the remote proxy generates.
pub const CA_COMMON_NAME: &str = "Agent Harbor Remote LLM Proxy CA";

/// What the proxy reports about its CA: the body of
/// `GET /.well-known/agent-harbor/proxy-ca.json` and the contents of
/// `ca.json` (`specs/Remote-LLM-Proxy-Trust.md` § Certificate distribution).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaMetadata {
    /// [`ca::fingerprint`] of the certificate: lowercase hex SHA-256 of its
    /// DER encoding.
    pub sha256: String,
    /// End of the certificate's validity period.
    pub not_after: DateTime<Utc>,
    /// When this CA was generated, by the first start or by a rotation.
    /// Strictly increases across rotations, so a device can tell its cached
    /// copy is older than the current CA.
    pub rotated_at: DateTime<Utc>,
    /// The CA's name constraints, as read back from the certificate.
    pub name_constraints: NameConstraintSet,
}

/// A loaded, consistency-checked CA.
#[derive(Clone)]
pub struct ProxyCa {
    cert_pem: String,
    key_pem: String,
    metadata: CaMetadata,
}

impl ProxyCa {
    /// The CA certificate, PEM-encoded. This is what the proxy publishes.
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// The CA metadata.
    pub fn metadata(&self) -> &CaMetadata {
        &self.metadata
    }

    /// The CA signing key, PEM-encoded. Only the listener uses it, to issue
    /// its own leaves; it is never served or logged.
    pub(crate) fn key_pem(&self) -> &str {
        &self.key_pem
    }
}

/// The signing key must never reach a log, so `Debug` redacts it.
impl std::fmt::Debug for ProxyCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyCa")
            .field("cert_pem", &self.cert_pem)
            .field("key_pem", &"<redacted>")
            .field("metadata", &self.metadata)
            .finish()
    }
}

/// Errors from reading, generating or rotating the CA state directory.
#[derive(Debug, thiserror::Error)]
pub enum CaStateError {
    /// A file system operation failed.
    #[error("{action} {path}: {source}")]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file or directory involved.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// Some but not all of the CA files exist. The proxy does not silently
    /// regenerate over a partial state, because that would change the CA
    /// every device has pinned; the operator rotates explicitly instead.
    #[error(
        "CA state directory {dir} is incomplete (present: {present:?}, missing: {missing:?}); \
         run `llm-api-proxy serve-remote rotate-ca` to create a new CA"
    )]
    Incomplete {
        /// The state directory.
        dir: PathBuf,
        /// The CA files that exist.
        present: Vec<&'static str>,
        /// The CA files that do not.
        missing: Vec<&'static str>,
    },
    /// The signing key file is accessible to, or owned by, another user.
    #[error(
        "CA key {path} has mode {mode:o} or another owner; it must belong to this user \
         and not be accessible to group or others (0600)"
    )]
    KeyPermissions {
        /// The key file.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
    },
    /// The state directory is writable by, or owned by, another user.
    #[error(
        "CA state directory {path} has mode {mode:o} or another owner; it must belong to \
         this user and not be writable by group or others"
    )]
    StateDirPermissions {
        /// The state directory.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
    },
    /// The certificate is not a usable remote proxy CA.
    #[error("CA certificate in {path}: {source}")]
    Ca {
        /// The certificate file.
        path: PathBuf,
        /// What is wrong with it.
        #[source]
        source: CaError,
    },
    /// The key cannot be parsed.
    #[error("CA key in {path} cannot be parsed: {reason}")]
    Key {
        /// The key file.
        path: PathBuf,
        /// The parser's diagnostic (it never contains key material).
        reason: String,
    },
    /// The three files do not describe the same CA.
    #[error("CA state directory {dir} is inconsistent: {reason}")]
    Inconsistent {
        /// The state directory.
        dir: PathBuf,
        /// Which check failed.
        reason: String,
    },
    /// A configured public name is not permitted by the stored CA, so the
    /// listener certificate for it would be rejected by every device.
    #[error(
        "public name {name} is not permitted by the CA in {dir}; \
         run `llm-api-proxy serve-remote rotate-ca` with the new public names"
    )]
    PublicNameNotPermitted {
        /// The state directory.
        dir: PathBuf,
        /// The public name.
        name: PublicName,
    },
    /// `ca.json` cannot be parsed or written.
    #[error("CA metadata {path}: {source}")]
    Metadata {
        /// The metadata file.
        path: PathBuf,
        /// The JSON error.
        #[source]
        source: serde_json::Error,
    },
    /// Generating a new CA failed.
    #[error("generate CA: {0}")]
    Generate(#[source] CaError),
}

/// The CA state directory of one remote proxy.
#[derive(Debug, Clone)]
pub struct CaStateDir {
    dir: PathBuf,
}

impl CaStateDir {
    /// Address the state directory at `dir`. Nothing is read or created yet.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The state directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of `ca.pem`.
    pub fn cert_path(&self) -> PathBuf {
        self.dir.join(CA_CERT_FILE)
    }

    /// Path of `ca-key.pem`.
    pub fn key_path(&self) -> PathBuf {
        self.dir.join(CA_KEY_FILE)
    }

    /// Path of `ca.json`.
    pub fn metadata_path(&self) -> PathBuf {
        self.dir.join(CA_METADATA_FILE)
    }

    /// Load the stored CA, generating it first when the directory holds none.
    ///
    /// Returns the CA and whether it was generated by this call. A directory
    /// holding only some of the files is refused ([`CaStateError::Incomplete`]).
    pub fn load_or_generate(
        &self,
        public_names: &[PublicName],
    ) -> Result<(ProxyCa, bool), CaStateError> {
        let files = [CA_CERT_FILE, CA_KEY_FILE, CA_METADATA_FILE];
        let mut present = Vec::new();
        let mut missing = Vec::new();
        for file in files {
            match fs::symlink_metadata(self.dir.join(file)) {
                Ok(_) => present.push(file),
                Err(error) if error.kind() == io::ErrorKind::NotFound => missing.push(file),
                Err(source) => {
                    return Err(CaStateError::Io {
                        action: "stat",
                        path: self.dir.join(file),
                        source,
                    });
                }
            }
        }
        if present.is_empty() {
            return Ok((self.write_new_ca(public_names, None)?, true));
        }
        if !missing.is_empty() {
            return Err(CaStateError::Incomplete {
                dir: self.dir.clone(),
                present,
                missing,
            });
        }
        Ok((self.load(public_names)?, false))
    }

    /// Replace the CA with a newly generated key and certificate.
    ///
    /// The previous files need not be valid (rotation is also how an
    /// operator recovers an incomplete directory). When the previous
    /// `ca.json` is readable, the new `rotated_at` is strictly later than its.
    pub fn rotate(&self, public_names: &[PublicName]) -> Result<ProxyCa, CaStateError> {
        let previous_rotated_at = self.read_metadata().ok().map(|metadata| metadata.rotated_at);
        self.write_new_ca(public_names, previous_rotated_at)
    }

    /// Read `ca.json` alone, without checking it against the other files.
    ///
    /// A running proxy calls this to notice a rotation cheaply; it then
    /// reloads through [`CaStateDir::load`], which checks everything.
    pub fn read_metadata(&self) -> Result<CaMetadata, CaStateError> {
        let path = self.metadata_path();
        let text = read_text(&path)?;
        serde_json::from_str(&text).map_err(|source| CaStateError::Metadata { path, source })
    }

    /// Load the stored CA and check it.
    ///
    /// Refuses the state unless: the directory is not writable by group or
    /// others and belongs to this user; the key file is a regular file (not a
    /// symlink) owned by this user and accessible to nobody else; `ca.pem`
    /// holds one certificate and nothing else; the certificate
    /// is a name-constrained CA whose permitted names stay within the
    /// intercepted hosts and `public_names`
    /// ([`ca::require_name_constrained`]) and that permits every one of
    /// `public_names`; the key is the certificate's key; and `ca.json`
    /// reports exactly the certificate's fingerprint, expiry and constraints.
    pub fn load(&self, public_names: &[PublicName]) -> Result<ProxyCa, CaStateError> {
        let cert_path = self.cert_path();
        let key_path = self.key_path();
        check_state_dir(&self.dir)?;
        let key_pem = read_key(&key_path)?;
        let cert_pem = read_text(&cert_path)?;
        // `ca.pem` is served verbatim, so it must hold the certificate and
        // nothing else: a key pasted into it would otherwise be published.
        if !is_single_certificate_pem(&cert_pem) {
            return Err(self.inconsistent(
                "ca.pem must hold exactly one CERTIFICATE PEM block and nothing else",
            ));
        }
        let metadata = self.read_metadata()?;

        let inspected = ca::inspect(&cert_pem).map_err(|source| CaStateError::Ca {
            path: cert_path.clone(),
            source,
        })?;
        ca::require_name_constrained(&inspected, public_names).map_err(|source| {
            CaStateError::Ca {
                path: cert_path.clone(),
                source,
            }
        })?;
        let constraints = inspected
            .name_constraints
            .as_ref()
            .map(|extension| extension.constraints.clone())
            .unwrap_or_default();
        for name in public_names {
            if !constraints_permit_public_name(&constraints, name) {
                return Err(CaStateError::PublicNameNotPermitted {
                    dir: self.dir.clone(),
                    name: name.clone(),
                });
            }
        }

        let key = KeyPair::from_pem(&key_pem).map_err(|error| CaStateError::Key {
            path: key_path.clone(),
            reason: error.to_string(),
        })?;
        if key.public_key_der() != subject_public_key_info(&inspected)? {
            return Err(self.inconsistent("ca-key.pem is not the key of ca.pem"));
        }

        let expected = metadata_for(&inspected, metadata.rotated_at);
        if metadata != expected {
            return Err(self.inconsistent(
                "ca.json does not match ca.pem (sha256, not_after or name_constraints differ)",
            ));
        }
        Ok(ProxyCa {
            cert_pem,
            key_pem,
            metadata,
        })
    }

    fn inconsistent(&self, reason: &str) -> CaStateError {
        CaStateError::Inconsistent {
            dir: self.dir.clone(),
            reason: reason.to_string(),
        }
    }

    /// Generate a CA and write it: key, certificate, then metadata.
    fn write_new_ca(
        &self,
        public_names: &[PublicName],
        previous_rotated_at: Option<DateTime<Utc>>,
    ) -> Result<ProxyCa, CaStateError> {
        create_state_dir(&self.dir)?;
        check_state_dir(&self.dir)?;
        let generated =
            ca::generate(CA_COMMON_NAME, public_names).map_err(CaStateError::Generate)?;
        let inspected = ca::inspect_der(&generated.cert_der).map_err(CaStateError::Generate)?;

        // `rotated_at` must move forward even when two rotations land within
        // the clock's resolution, or a device could not tell them apart.
        let now = Utc::now();
        let rotated_at = match previous_rotated_at {
            Some(previous) if previous >= now => previous + chrono::Duration::microseconds(1),
            _ => now,
        };
        let metadata = metadata_for(&inspected, rotated_at);
        let metadata_path = self.metadata_path();
        let metadata_json =
            serde_json::to_vec_pretty(&metadata).map_err(|source| CaStateError::Metadata {
                path: metadata_path.clone(),
                source,
            })?;

        write_atomic(&self.key_path(), generated.key_pem.as_bytes(), 0o600)?;
        write_atomic(&self.cert_path(), generated.cert_pem.as_bytes(), 0o644)?;
        write_atomic(&metadata_path, &metadata_json, 0o644)?;
        Ok(ProxyCa {
            cert_pem: generated.cert_pem.clone(),
            key_pem: generated.key_pem.clone(),
            metadata,
        })
    }
}

/// The metadata describing `inspected`, generated at `rotated_at`.
fn metadata_for(inspected: &InspectedCa, rotated_at: DateTime<Utc>) -> CaMetadata {
    CaMetadata {
        sha256: inspected.sha256.clone(),
        not_after: inspected.not_after,
        rotated_at,
        name_constraints: inspected
            .name_constraints
            .as_ref()
            .map(|extension| extension.constraints.clone())
            .unwrap_or_default(),
    }
}

/// Whether `constraints` permit a leaf for `name`.
fn constraints_permit_public_name(constraints: &NameConstraintSet, name: &PublicName) -> bool {
    match name {
        PublicName::Dns(host) => dns_name_permitted(constraints, host),
        PublicName::Ip(ip) => constraints.permitted_ip.contains(&ca::IpSubnet::host(*ip)),
    }
}

/// Whether a permitted DNS subtree of `constraints` covers `host` (the host
/// itself or a subdomain of it, RFC 5280 §4.2.1.10).
pub(crate) fn dns_name_permitted(constraints: &NameConstraintSet, host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    constraints.permitted_dns.iter().any(|subtree| {
        let subtree = subtree.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
        host == subtree || host.strip_suffix(&subtree).is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// The DER SubjectPublicKeyInfo of an inspected certificate.
fn subject_public_key_info(inspected: &InspectedCa) -> Result<Vec<u8>, CaStateError> {
    let (_, cert) = x509_parser::parse_x509_certificate(&inspected.cert_der).map_err(|error| {
        CaStateError::Ca {
            path: PathBuf::from(CA_CERT_FILE),
            source: CaError::Parse(error.to_string()),
        }
    })?;
    Ok(cert.public_key().raw.to_vec())
}

fn read_text(path: &Path) -> Result<String, CaStateError> {
    fs::read_to_string(path).map_err(|source| CaStateError::Io {
        action: "read",
        path: path.to_path_buf(),
        source,
    })
}

/// Whether `pem` is exactly one `CERTIFICATE` PEM block, with nothing but
/// whitespace around it. `rustls_pemfile::certs` alone would skip a private
/// key block sitting next to the certificate.
fn is_single_certificate_pem(pem: &str) -> bool {
    let mut reader = pem.as_bytes();
    let mut items = Vec::new();
    for item in rustls_pemfile::read_all(&mut reader) {
        match item {
            Ok(item) => items.push(item),
            Err(_) => return false,
        }
    }
    let blocks = pem.matches("-----BEGIN ").count();
    matches!(items.as_slice(), [rustls_pemfile::Item::X509Certificate(_)]) && blocks == 1
}

/// The effective user id of this process.
#[cfg(unix)]
fn effective_uid() -> u32 {
    // SAFETY: geteuid(2) takes no arguments, cannot fail and touches no
    // memory of ours (https://pubs.opengroup.org/onlinepubs/9699919799/functions/geteuid.html).
    unsafe { libc::geteuid() }
}

/// Refuse a state directory that another user could write to: whoever can
/// replace `ca-key.pem` and `ca.pem` there can make the proxy sign with a
/// key they know.
#[cfg(unix)]
fn check_state_dir(dir: &Path) -> Result<(), CaStateError> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = fs::metadata(dir).map_err(|source| CaStateError::Io {
        action: "stat",
        path: dir.to_path_buf(),
        source,
    })?;
    let mode = metadata.mode() & 0o7777;
    if mode & 0o022 != 0 || metadata.uid() != effective_uid() {
        return Err(CaStateError::StateDirPermissions {
            path: dir.to_path_buf(),
            mode,
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_state_dir(_dir: &Path) -> Result<(), CaStateError> {
    // Windows ACLs are not mode bits; the state directory's ACL is the
    // operator's responsibility there.
    Ok(())
}

/// Why [`read_owner_only`] refused or failed.
#[derive(Debug)]
pub(crate) enum OwnerOnlyReadError {
    /// An I/O step failed (`action` names it).
    Io {
        /// `open`, `stat` or `read`.
        action: &'static str,
        /// The underlying error.
        source: io::Error,
    },
    /// The file is owned by another user or has a group or other bit set.
    /// Only the Unix `read_owner_only` constructs it.
    #[cfg_attr(not(unix), allow(dead_code))]
    Permissions {
        /// Its permission bits.
        mode: u32,
    },
}

/// Read a secret file, refusing a symlink, a non-regular file, a file owned
/// by another user and one with any group or other permission bit.
///
/// The file is opened with `O_NOFOLLOW` and checked through the open
/// descriptor, so it cannot be swapped between the check and the read
/// (<https://pubs.opengroup.org/onlinepubs/9699919799/functions/open.html>).
/// Used for the CA key and for the proxy's server service token.
#[cfg(unix)]
pub(crate) fn read_owner_only(path: &Path) -> Result<String, OwnerOnlyReadError> {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let io_error = |action: &'static str| move |source| OwnerOnlyReadError::Io { action, source };
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(io_error("open"))?;
    let metadata = file.metadata().map_err(io_error("stat"))?;
    if !metadata.file_type().is_file() {
        return Err(OwnerOnlyReadError::Io {
            action: "open",
            source: io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"),
        });
    }
    let mode = metadata.mode() & 0o777;
    if mode & 0o077 != 0 || metadata.uid() != effective_uid() {
        return Err(OwnerOnlyReadError::Permissions { mode });
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(io_error("read"))?;
    Ok(text)
}

#[cfg(not(unix))]
pub(crate) fn read_owner_only(path: &Path) -> Result<String, OwnerOnlyReadError> {
    // Windows ACLs are not mode bits; the file's ACL is the operator's
    // responsibility there.
    fs::read_to_string(path).map_err(|source| OwnerOnlyReadError::Io {
        action: "read",
        source,
    })
}

/// Read `ca-key.pem` through [`read_owner_only`].
fn read_key(path: &Path) -> Result<String, CaStateError> {
    read_owner_only(path).map_err(|error| match error {
        OwnerOnlyReadError::Io { action, source } => CaStateError::Io {
            action,
            path: path.to_path_buf(),
            source,
        },
        OwnerOnlyReadError::Permissions { mode } => CaStateError::KeyPermissions {
            path: path.to_path_buf(),
            mode,
        },
    })
}

/// Create the state directory (owner-only when this call creates it). An
/// existing directory keeps its mode: `ca-key.pem`'s own `0600` is what
/// protects the key.
fn create_state_dir(dir: &Path) -> Result<(), CaStateError> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|source| CaStateError::Io {
        action: "create state directory",
        path: dir.to_path_buf(),
        source,
    })
}

/// Replace `path` with `bytes` atomically, the new file having exactly `mode`
/// from its creation.
///
/// The bytes go to a fresh temporary file in the same directory, created with
/// `O_CREAT | O_EXCL` and `mode` (so it never exists at the umask's mode and
/// never follows a planted symlink), are synced, and the file is renamed over
/// `path` (`rename(2)` replaces the target atomically). See
/// <https://pubs.opengroup.org/onlinepubs/9699919799/functions/rename.html>.
fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<(), CaStateError> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("ca");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let temp = dir.join(format!(".{name}.{nonce}.tmp"));
    let io_error = |action: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |source| CaStateError::Io {
            action,
            path,
            source,
        }
    };

    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        let mut file = options.open(&temp).map_err(io_error("create", &temp))?;
        file.write_all(bytes).map_err(io_error("write", &temp))?;
        file.sync_all().map_err(io_error("sync", &temp))?;
        fs::rename(&temp, path).map_err(io_error("rename into place", path))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        return result;
    }
    // Persist the rename itself; best effort where directories cannot be
    // opened for syncing.
    #[cfg(unix)]
    if let Ok(dir_handle) = fs::File::open(dir) {
        let _ = dir_handle.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn public_names() -> Vec<PublicName> {
        vec!["localhost".parse().expect("public name")]
    }

    #[test]
    fn load_refuses_key_of_another_ca_and_mismatched_metadata() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state = CaStateDir::new(temp.path().join("state"));
        let (first, generated) = state.load_or_generate(&public_names()).expect("generate");
        assert!(generated);
        let (reloaded, generated) = state.load_or_generate(&public_names()).expect("reload");
        assert!(!generated);
        assert_eq!(reloaded.metadata(), first.metadata());

        // A key from another CA, at the right mode, is refused.
        let other = ca::generate(CA_COMMON_NAME, &public_names()).expect("other CA");
        write_atomic(&state.key_path(), other.key_pem.as_bytes(), 0o600).expect("swap key");
        let error = state.load(&public_names()).expect_err("foreign key must be refused");
        assert!(
            matches!(error, CaStateError::Inconsistent { .. }),
            "{error}"
        );
        write_atomic(&state.key_path(), first.key_pem().as_bytes(), 0o600).expect("restore key");
        state.load(&public_names()).expect("restored state loads");

        // Metadata naming another fingerprint is refused.
        let mut wrong = first.metadata().clone();
        wrong.sha256 = "0".repeat(64);
        write_atomic(
            &state.metadata_path(),
            &serde_json::to_vec(&wrong).expect("json"),
            0o644,
        )
        .expect("write wrong metadata");
        let error = state.load(&public_names()).expect_err("wrong sha256 must be refused");
        assert!(
            matches!(error, CaStateError::Inconsistent { .. }),
            "{error}"
        );
    }

    #[test]
    fn load_refuses_unpermitted_public_name_and_partial_state() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state = CaStateDir::new(temp.path());
        state.load_or_generate(&public_names()).expect("generate");

        let other: Vec<PublicName> = vec!["proxy.example.com".parse().expect("public name")];
        let error = state.load(&other).expect_err("unpermitted public name");
        // The stored CA permits `localhost`, which is outside the intercepted
        // hosts plus `proxy.example.com`, so the scope check fires first.
        assert!(matches!(error, CaStateError::Ca { .. }), "{error}");
        let both: Vec<PublicName> = vec![
            "localhost".parse().expect("public name"),
            "proxy.example.com".parse().expect("public name"),
        ];
        let error = state.load(&both).expect_err("missing public name");
        assert!(
            matches!(error, CaStateError::PublicNameNotPermitted { .. }),
            "{error}"
        );

        fs::remove_file(state.metadata_path()).expect("remove ca.json");
        let error = state.load_or_generate(&public_names()).expect_err("partial state");
        assert!(matches!(error, CaStateError::Incomplete { .. }), "{error}");
        // Rotation recovers it.
        state.rotate(&public_names()).expect("rotate");
        state.load(&public_names()).expect("rotated state loads");
    }

    #[cfg(unix)]
    #[test]
    fn load_refuses_group_readable_key() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().expect("tempdir");
        let state = CaStateDir::new(temp.path());
        state.load_or_generate(&public_names()).expect("generate");
        fs::set_permissions(state.key_path(), fs::Permissions::from_mode(0o640))
            .expect("widen key mode");
        let error = state.load(&public_names()).expect_err("group-readable key");
        assert!(
            matches!(error, CaStateError::KeyPermissions { mode: 0o640, .. }),
            "{error}"
        );
    }

    /// `ca.pem` is served verbatim, so a key pasted next to the certificate
    /// (which certificate parsing alone would skip) must stop the load.
    #[test]
    fn load_refuses_ca_pem_carrying_anything_but_the_certificate() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state = CaStateDir::new(temp.path());
        let (ca, _) = state.load_or_generate(&public_names()).expect("generate");
        let original = ca.cert_pem().to_string();

        for extra in [ca.key_pem().to_string(), original.clone()] {
            write_atomic(
                &state.cert_path(),
                format!("{original}{extra}").as_bytes(),
                0o644,
            )
            .expect("write extended ca.pem");
            let error = state.load(&public_names()).expect_err("extended ca.pem");
            assert!(
                matches!(error, CaStateError::Inconsistent { .. }),
                "{error}"
            );
        }
        // An unknown PEM block, which PEM item parsing skips, is refused too.
        write_atomic(
            &state.cert_path(),
            format!("{original}-----BEGIN UNKNOWN-----\nAAAA\n-----END UNKNOWN-----\n").as_bytes(),
            0o644,
        )
        .expect("write ca.pem with an unknown block");
        assert!(state.load(&public_names()).is_err());

        // Negative control: the certificate alone loads.
        write_atomic(&state.cert_path(), original.as_bytes(), 0o644).expect("restore ca.pem");
        state.load(&public_names()).expect("the plain certificate loads");
    }

    #[cfg(unix)]
    #[test]
    fn load_refuses_symlinked_key_and_group_writable_state_dir() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().expect("tempdir");
        let state = CaStateDir::new(temp.path().join("state"));
        let (ca, _) = state.load_or_generate(&public_names()).expect("generate");
        assert_eq!(
            fs::metadata(state.dir()).expect("stat").permissions().mode() & 0o777,
            0o700,
            "a state directory the proxy creates is owner-only"
        );

        // A symlink to a correct 0600 key elsewhere is refused.
        let elsewhere = temp.path().join("elsewhere-key.pem");
        write_atomic(&elsewhere, ca.key_pem().as_bytes(), 0o600).expect("write key elsewhere");
        fs::remove_file(state.key_path()).expect("remove key");
        std::os::unix::fs::symlink(&elsewhere, state.key_path()).expect("symlink key");
        let error = state.load(&public_names()).expect_err("symlinked key");
        assert!(matches!(error, CaStateError::Io { .. }), "{error}");
        fs::remove_file(state.key_path()).expect("remove symlink");
        write_atomic(&state.key_path(), ca.key_pem().as_bytes(), 0o600).expect("restore key");
        state.load(&public_names()).expect("restored key loads");

        // A state directory others can write to is refused, for load and
        // for rotation alike.
        fs::set_permissions(state.dir(), fs::Permissions::from_mode(0o777))
            .expect("widen state dir");
        let error = state.load(&public_names()).expect_err("world-writable state dir");
        assert!(
            matches!(error, CaStateError::StateDirPermissions { mode: 0o777, .. }),
            "{error}"
        );
        assert!(state.rotate(&public_names()).is_err());
        fs::set_permissions(state.dir(), fs::Permissions::from_mode(0o755))
            .expect("narrow state dir");
        state.load(&public_names()).expect("a 0755 state directory loads");
    }

    #[test]
    fn rotation_strictly_advances_rotated_at() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state = CaStateDir::new(temp.path());
        let (first, _) = state.load_or_generate(&public_names()).expect("generate");
        // A metadata file from the future still yields a later rotated_at.
        let mut future = first.metadata().clone();
        future.rotated_at = Utc::now() + chrono::Duration::days(1);
        write_atomic(
            &state.metadata_path(),
            &serde_json::to_vec(&future).expect("json"),
            0o644,
        )
        .expect("write future metadata");
        let rotated = state.rotate(&public_names()).expect("rotate");
        assert!(rotated.metadata().rotated_at > future.rotated_at);
        assert_ne!(rotated.metadata().sha256, first.metadata().sha256);
    }
}
