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
//! | `ca-key.pem` | `0600` | the CA signing key, only where no OS secret store holds it |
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
//! **Key custody** (RLP-AREQ3, `specs/Remote-LLM-Proxy-Trust.md` § CA trust
//! and key custody). With a key store ([`CaStateDir::with_key_store`]) a new
//! CA's key goes into the OS secret store (service
//! [`ah_proxy_ca_custody::CA_KEY_SERVICE`], the CA fingerprint as account)
//! before the certificate is written, and no `ca-key.pem` is created. Where
//! the store does not exist and the platform allows it (Linux without a
//! Secret Service) the key falls back to `ca-key.pem` with a warning. A key
//! still in `ca-key.pem` from an earlier version keeps working, with a
//! warning naming `ah health fix-proxy-trust`, which is the only thing that
//! moves it ([`CaStateDir::move_key_file_to_store`]) and, after the operator
//! confirms, deletes the file ([`CaStateDir::delete_key_file`]).
//!
//! The key is read into a [`ProxyCa`], whose `Debug` output redacts it, and
//! is never logged, served or serialised by this module.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_proxy_ca_custody::{CaKeyStore, CaKeyStoreError, FIX_PROXY_TRUST_COMMAND, KeyAccess};
use chrono::{DateTime, Utc};
use rcgen::KeyPair;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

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

    /// The CA signing key, PEM-encoded. Only a listener uses it, to issue
    /// its own leaves (the remote proxy, and `raw-tls-mitm-launch` with the
    /// device CA); it is never served, logged or written to a file.
    pub fn key_pem(&self) -> &str {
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
    /// The OS secret store holding the CA key failed.
    #[error("CA key of {dir}: {source}")]
    KeyStore {
        /// The state directory.
        dir: PathBuf,
        /// What the store said.
        #[source]
        source: CaKeyStoreError,
    },
    /// Neither `ca-key.pem` nor the OS secret store holds the key of the
    /// certificate.
    #[error(
        "the private key of the CA {sha256} in {dir} is neither in {CA_KEY_FILE} nor in the OS \
         secret store; create a new CA (`llm-api-proxy serve-remote rotate-ca`, or \
         `{FIX_PROXY_TRUST_COMMAND}` for the local proxy's device CA)"
    )]
    KeyMissing {
        /// The state directory.
        dir: PathBuf,
        /// The certificate's fingerprint.
        sha256: String,
    },
}

/// Where a CA's private key is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyLocation {
    /// In the OS secret store only.
    OsStore,
    /// In `ca-key.pem` only (an earlier installation, a host without a
    /// store, or a test harness's debug build).
    File,
    /// In both: a key file the repair command copied but did not delete.
    OsStoreAndFile,
    /// Nowhere this directory can see.
    Missing,
}

/// What [`CaStateDir::inspect_custody`] found. The key itself is not read.
#[derive(Debug, Clone)]
pub struct CaCustody {
    /// The certificate, PEM.
    pub cert_pem: String,
    /// The certificate, inspected.
    pub inspected: InspectedCa,
    /// `Ok` when the certificate is a CA carrying the name constraints a
    /// proxy CA must (a critical extension permitting only intercepted hosts
    /// and the proxy's own declared names); the reason otherwise.
    pub name_constrained: Result<(), String>,
    /// Where the key is.
    pub key: KeyLocation,
    /// Why the store could not be asked, when it could not; [`Self::key`]
    /// then reflects the key file alone.
    pub store_problem: Option<CaKeyStoreError>,
    /// Who may read the stored key without a prompt, when it is stored.
    pub access: Option<KeyAccess>,
}

/// The CA state directory of one remote proxy, or of the local proxy's
/// device CA ([`crate::device_ca`]).
#[derive(Debug, Clone)]
pub struct CaStateDir {
    dir: PathBuf,
    /// The OS secret store for the key; `None` keeps the key in
    /// `ca-key.pem` only (a test harness's debug build, or a caller that
    /// holds no OS store).
    key_store: Option<Arc<dyn CaKeyStore>>,
    /// Whether a new key may fall back to `ca-key.pem` when the store does
    /// not exist on this host.
    key_file_fallback: bool,
    /// The common name of a CA this directory generates.
    common_name: String,
}

impl CaStateDir {
    /// Address the state directory at `dir`. Nothing is read or created yet.
    /// The key is kept in `ca-key.pem` unless [`Self::with_key_store`] says
    /// otherwise.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            key_store: None,
            key_file_fallback: true,
            common_name: CA_COMMON_NAME.to_string(),
        }
    }

    /// Keep the key in `store`. With `key_file_fallback`, a new key goes to
    /// `ca-key.pem` (with a warning) when the store does not exist on this
    /// host
    /// ([`ah_proxy_ca_custody::CustodyPlatform::allows_key_file_fallback`]);
    /// without it, generating a CA then fails.
    #[must_use]
    pub fn with_key_store(mut self, store: Arc<dyn CaKeyStore>, key_file_fallback: bool) -> Self {
        self.key_store = Some(store);
        self.key_file_fallback = key_file_fallback;
        self
    }

    /// Generate CAs under another common name.
    #[must_use]
    pub fn with_common_name(mut self, common_name: impl Into<String>) -> Self {
        self.common_name = common_name.into();
        self
    }

    /// The key store, if any.
    pub fn key_store(&self) -> Option<&Arc<dyn CaKeyStore>> {
        self.key_store.as_ref()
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
        // With a key store the key is normally not a file at all.
        let key_optional = self.key_store.is_some();
        if missing.iter().any(|file| !(key_optional && *file == CA_KEY_FILE)) {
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
    ///
    /// The key comes from `ca-key.pem` when that file holds the
    /// certificate's key (an earlier installation, or a host without an OS
    /// store; a warning names `ah health fix-proxy-trust`), else from the
    /// key store ([`Self::with_key_store`]).
    pub fn load(&self, public_names: &[PublicName]) -> Result<ProxyCa, CaStateError> {
        let cert_path = self.cert_path();
        check_state_dir(&self.dir)?;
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

        let key_pem = self.load_key(&inspected)?;

        let expected = metadata_for(&inspected, metadata.rotated_at);
        if metadata != expected {
            return Err(self.inconsistent(
                "ca.json does not match ca.pem (sha256, not_after or name_constraints differ)",
            ));
        }
        Ok(ProxyCa {
            cert_pem,
            key_pem: key_pem.to_string(),
            metadata,
        })
    }

    /// The key of `inspected`: from `ca-key.pem` when it holds that key,
    /// else from the key store.
    ///
    /// A `ca-key.pem` of another CA is skipped when a store is configured (a
    /// rotation stores the new key before the old file is gone, so a reader
    /// may briefly see both), and refused otherwise.
    fn load_key(&self, inspected: &InspectedCa) -> Result<Zeroizing<String>, CaStateError> {
        let key_path = self.key_path();
        let spki = subject_public_key_info(inspected)?;
        let file_exists = match fs::symlink_metadata(&key_path) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(source) => {
                return Err(CaStateError::Io {
                    action: "stat",
                    path: key_path,
                    source,
                });
            }
        };
        let Some(store) = &self.key_store else {
            // No store: the file is the only place, as before RLP-AREQ3.
            let key = Zeroizing::new(read_key(&key_path)?);
            if !key_matches(&key, &spki, &key_path)? {
                return Err(self.inconsistent("ca-key.pem is not the key of ca.pem"));
            }
            return Ok(key);
        };
        if file_exists {
            let key = Zeroizing::new(read_key(&key_path)?);
            if key_matches(&key, &spki, &key_path)? {
                self.warn_key_file(store.as_ref(), &inspected.sha256);
                return Ok(key);
            }
        }
        match store.get(&inspected.sha256) {
            Ok(Some(key)) => {
                if key_matches(&key, &spki, &key_path)? {
                    Ok(key)
                } else {
                    Err(self
                        .inconsistent("the key in the OS secret store is not the key of ca.pem"))
                }
            }
            Ok(None) if file_exists => {
                Err(self.inconsistent("ca-key.pem is not the key of ca.pem"))
            }
            Ok(None) => Err(CaStateError::KeyMissing {
                dir: self.dir.clone(),
                sha256: inspected.sha256.clone(),
            }),
            Err(source) => Err(CaStateError::KeyStore {
                dir: self.dir.clone(),
                source,
            }),
        }
    }

    /// Say that the key is in a file, and what to do about it
    /// (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody: "A key
    /// still in a file").
    fn warn_key_file(&self, store: &dyn CaKeyStore, sha256: &str) {
        let path = self.key_path();
        match store.contains(sha256) {
            Ok(true) => tracing::warn!(
                path = %path.display(),
                store = store.store_name(),
                "the proxy CA key is in the OS secret store and still in a key file; run \
                 `{FIX_PROXY_TRUST_COMMAND} --proxy-state-dir {}` to delete the file copy",
                self.dir.display()
            ),
            Ok(false) => tracing::warn!(
                path = %path.display(),
                store = store.store_name(),
                "the proxy CA key is kept in a key file that any process of this user can read; \
                 run `{FIX_PROXY_TRUST_COMMAND} --proxy-state-dir {}` to move it into the OS \
                 secret store",
                self.dir.display()
            ),
            Err(error) if error.is_unavailable() => tracing::warn!(
                path = %path.display(),
                reason = %error,
                "the proxy CA key is kept in a key file that any process of this user can read, \
                 because the OS secret store is not available (no Secret Service on this \
                 host, or a build that does not link it)"
            ),
            Err(error) => tracing::warn!(
                path = %path.display(),
                error = %error,
                "the proxy CA key is kept in a key file; the OS secret store could not be asked \
                 whether it holds a copy"
            ),
        }
    }

    fn inconsistent(&self, reason: &str) -> CaStateError {
        CaStateError::Inconsistent {
            dir: self.dir.clone(),
            reason: reason.to_string(),
        }
    }

    /// Generate a CA and write it: key, certificate, then metadata.
    ///
    /// With a key store the key goes into the store first (read back there),
    /// so a certificate is never published whose key was not kept; then the
    /// replaced CA's key file and store item are removed. Without a store, or
    /// when the store does not exist and the fallback is allowed, the key is
    /// written to `ca-key.pem` as before.
    fn write_new_ca(
        &self,
        public_names: &[PublicName],
        previous_rotated_at: Option<DateTime<Utc>>,
    ) -> Result<ProxyCa, CaStateError> {
        create_state_dir(&self.dir)?;
        check_state_dir(&self.dir)?;
        let generated =
            ca::generate(&self.common_name, public_names).map_err(CaStateError::Generate)?;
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
        let previous_sha256 = self.read_metadata().ok().map(|previous| previous.sha256);

        let key_in_store = match &self.key_store {
            None => false,
            Some(store) => match store.put(&inspected.sha256, &generated.key_pem) {
                Ok(()) => true,
                Err(error) if error.is_unavailable() && self.key_file_fallback => {
                    tracing::warn!(
                        path = %self.key_path().display(),
                        reason = %error,
                        "the OS secret store is not available (no Secret Service on this host, or \
                         a build that does not link it), so the new proxy CA key is kept in a \
                         key file that any process of this user can read"
                    );
                    false
                }
                Err(source) => {
                    return Err(CaStateError::KeyStore {
                        dir: self.dir.clone(),
                        source,
                    });
                }
            },
        };
        if !key_in_store {
            write_atomic(&self.key_path(), generated.key_pem.as_bytes(), 0o600)?;
        }
        write_atomic(&self.cert_path(), generated.cert_pem.as_bytes(), 0o644)?;
        write_atomic(&metadata_path, &metadata_json, 0o644)?;

        if key_in_store {
            // A key file left here belongs to the CA just replaced; keeping a
            // retired signing key readable serves nobody.
            match fs::remove_file(self.key_path()) {
                Ok(()) => tracing::info!(
                    path = %self.key_path().display(),
                    "removed the key file of the replaced proxy CA"
                ),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => tracing::warn!(
                    path = %self.key_path().display(),
                    error = %error,
                    "could not remove the key file of the replaced proxy CA; remove it by hand"
                ),
            }
        }
        if let (Some(store), Some(previous)) = (&self.key_store, previous_sha256) {
            if previous != inspected.sha256 {
                if let Err(error) = store.remove(&previous) {
                    tracing::warn!(
                        sha256 = %previous,
                        error = %error,
                        "could not remove the replaced proxy CA's key from the OS secret store"
                    );
                }
            }
        }
        Ok(ProxyCa {
            cert_pem: generated.cert_pem.clone(),
            key_pem: generated.key_pem.clone(),
            metadata,
        })
    }

    /// Where this directory's CA key is and whether the certificate carries
    /// proper name constraints, without reading the key (`ah health`).
    ///
    /// `public_names` are the names the CA may permit beyond the intercepted
    /// hosts; `None` accepts the names the certificate itself declares (a
    /// `serve-remote` directory whose configuration this caller does not
    /// know). `Ok(None)` when there is no `ca.pem`.
    pub fn inspect_custody(
        &self,
        public_names: Option<&[PublicName]>,
    ) -> Result<Option<CaCustody>, CaStateError> {
        let cert_path = self.cert_path();
        let cert_pem = match fs::read_to_string(&cert_path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(CaStateError::Io {
                    action: "read",
                    path: cert_path,
                    source,
                });
            }
        };
        let inspected = ca::inspect(&cert_pem).map_err(|source| CaStateError::Ca {
            path: cert_path.clone(),
            source,
        })?;
        let declared = match public_names {
            Some(names) => names.to_vec(),
            None => inspected
                .name_constraints
                .as_ref()
                .map(|extension| ca::declared_public_names(&extension.constraints))
                .unwrap_or_default(),
        };
        let name_constrained =
            ca::require_name_constrained(&inspected, &declared).map_err(|error| error.to_string());
        let file = fs::symlink_metadata(self.key_path()).is_ok();
        let (stored, store_problem, access) = match &self.key_store {
            None => (false, None, None),
            Some(store) => match store.contains(&inspected.sha256) {
                Ok(true) => match store.access(&inspected.sha256) {
                    Ok(access) => (true, None, Some(access)),
                    Err(error) => (true, Some(error), None),
                },
                Ok(false) => (false, None, None),
                Err(error) => (false, Some(error), None),
            },
        };
        let key = match (stored, file) {
            (true, true) => KeyLocation::OsStoreAndFile,
            (true, false) => KeyLocation::OsStore,
            (false, true) => KeyLocation::File,
            (false, false) => KeyLocation::Missing,
        };
        Ok(Some(CaCustody {
            cert_pem,
            inspected,
            name_constrained,
            key,
            store_problem,
            access,
        }))
    }

    /// Copy the key in `ca-key.pem` into the key store (RLP-AREQ4, step 2 of
    /// the repair): the file must hold the key of `ca.pem`, and the store
    /// must read it back unchanged. The file is left in place; deleting it is
    /// a separate, confirmed step ([`Self::delete_key_file`]). Returns the
    /// CA's fingerprint.
    pub fn move_key_file_to_store(&self) -> Result<String, CaStateError> {
        let store = self.require_store()?;
        check_state_dir(&self.dir)?;
        let (inspected, key) = self.file_key_of_certificate()?;
        store.put(&inspected.sha256, &key).map_err(|source| CaStateError::KeyStore {
            dir: self.dir.clone(),
            source,
        })?;
        Ok(inspected.sha256)
    }

    /// Delete `ca-key.pem`, but only after checking (again) that the key
    /// store holds exactly the same key for `ca.pem`'s fingerprint.
    pub fn delete_key_file(&self) -> Result<(), CaStateError> {
        let store = self.require_store()?;
        let (inspected, key) = self.file_key_of_certificate()?;
        match store.get(&inspected.sha256) {
            Ok(Some(stored)) if stored.as_str() == key.as_str() => {}
            Ok(_) => {
                return Err(self.inconsistent(
                    "the OS secret store does not hold the key of ca-key.pem, so the file is \
                     not deleted",
                ));
            }
            Err(source) => {
                return Err(CaStateError::KeyStore {
                    dir: self.dir.clone(),
                    source,
                });
            }
        }
        let path = self.key_path();
        fs::remove_file(&path).map_err(|source| CaStateError::Io {
            action: "delete",
            path,
            source,
        })?;
        if let Ok(dir) = fs::File::open(&self.dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    fn require_store(&self) -> Result<&Arc<dyn CaKeyStore>, CaStateError> {
        self.key_store.as_ref().ok_or_else(|| CaStateError::KeyStore {
            dir: self.dir.clone(),
            source: CaKeyStoreError::Unavailable {
                store: "the OS secret store",
                reason: "no key store was configured for this state directory".to_string(),
            },
        })
    }

    /// `ca.pem` inspected, and `ca-key.pem` when it is that certificate's key.
    fn file_key_of_certificate(&self) -> Result<(InspectedCa, Zeroizing<String>), CaStateError> {
        let cert_path = self.cert_path();
        let cert_pem = read_text(&cert_path)?;
        let inspected = ca::inspect(&cert_pem).map_err(|source| CaStateError::Ca {
            path: cert_path,
            source,
        })?;
        let key_path = self.key_path();
        let key = Zeroizing::new(read_key(&key_path)?);
        if !key_matches(&key, &subject_public_key_info(&inspected)?, &key_path)? {
            return Err(self.inconsistent("ca-key.pem is not the key of ca.pem"));
        }
        Ok((inspected, key))
    }
}

/// Whether the PEM private key `key_pem` is the key of the certificate whose
/// DER SubjectPublicKeyInfo is `spki`.
fn key_matches(key_pem: &str, spki: &[u8], path: &Path) -> Result<bool, CaStateError> {
    let key = KeyPair::from_pem(key_pem).map_err(|error| CaStateError::Key {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    Ok(key.public_key_der() == spki)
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

    // ---- Key custody (RLP-AREQ3) -------------------------------------------

    use ah_proxy_ca_custody::{KeyringCaKeyStore, KeyringSource};

    fn memory_store() -> Arc<dyn CaKeyStore> {
        Arc::new(KeyringCaKeyStore::in_memory("the test store").expect("store"))
    }

    fn absent_store() -> Arc<dyn CaKeyStore> {
        Arc::new(KeyringCaKeyStore::new(
            KeyringSource::Absent,
            "the test store",
        ))
    }

    #[test]
    fn with_a_store_a_new_key_is_never_written_to_a_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = memory_store();
        let state = CaStateDir::new(temp.path().join("state")).with_key_store(store.clone(), true);
        let (ca, generated) = state.load_or_generate(&public_names()).expect("generate");
        assert!(generated);
        assert!(!state.key_path().exists(), "no ca-key.pem with a store");
        assert!(state.cert_path().exists() && state.metadata_path().exists());
        let stored = store.get(&ca.metadata().sha256).expect("get").expect("stored");
        assert_eq!(stored.as_str(), ca.key_pem());
        // Reloading finds the key in the store.
        let (reloaded, generated) = state.load_or_generate(&public_names()).expect("reload");
        assert!(!generated);
        assert_eq!(reloaded.key_pem(), ca.key_pem());
        let custody = state.inspect_custody(None).expect("inspect").expect("present");
        assert_eq!(custody.key, KeyLocation::OsStore);
        assert!(
            custody.name_constrained.is_ok(),
            "{:?}",
            custody.name_constrained
        );
        assert_eq!(custody.access, Some(KeyAccess::NotApplicable));
    }

    #[test]
    fn a_missing_store_falls_back_to_the_file_only_when_allowed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let fallback =
            CaStateDir::new(temp.path().join("linux")).with_key_store(absent_store(), true);
        fallback.load_or_generate(&public_names()).expect("generate with the fallback");
        assert!(
            fallback.key_path().exists(),
            "the fallback writes ca-key.pem"
        );
        let custody = fallback.inspect_custody(None).expect("inspect").expect("present");
        assert_eq!(custody.key, KeyLocation::File);
        assert!(custody.store_problem.as_ref().is_some_and(CaKeyStoreError::is_unavailable));

        let strict =
            CaStateDir::new(temp.path().join("macos")).with_key_store(absent_store(), false);
        let error = strict.load_or_generate(&public_names()).expect_err("no fallback");
        assert!(matches!(error, CaStateError::KeyStore { .. }), "{error}");
        assert!(!strict.key_path().exists() && !strict.cert_path().exists());
    }

    /// RLP-AREQ4 step 2: a key in a file (an earlier installation) keeps
    /// working, is copied into the store, and the file goes only when the
    /// store holds the identical key.
    #[test]
    fn a_file_key_is_moved_into_the_store_and_then_deleted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("state");
        let (legacy, _) = CaStateDir::new(&dir).load_or_generate(&public_names()).expect("legacy");
        let store = memory_store();
        let state = CaStateDir::new(&dir).with_key_store(store.clone(), true);

        // Still served from the file.
        assert_eq!(
            state.load(&public_names()).expect("load").key_pem(),
            legacy.key_pem()
        );
        assert_eq!(
            state.inspect_custody(None).expect("inspect").expect("ca").key,
            KeyLocation::File
        );

        // Deleting before the move is refused.
        let refused = state.delete_key_file().expect_err("not in the store yet");
        assert!(
            matches!(refused, CaStateError::Inconsistent { .. }),
            "{refused}"
        );
        assert!(state.key_path().exists());

        let sha256 = state.move_key_file_to_store().expect("move");
        assert_eq!(sha256, legacy.metadata().sha256);
        assert_eq!(
            state.inspect_custody(None).expect("inspect").expect("ca").key,
            KeyLocation::OsStoreAndFile
        );
        state.delete_key_file().expect("delete");
        assert!(!state.key_path().exists());
        assert_eq!(
            state.inspect_custody(None).expect("inspect").expect("ca").key,
            KeyLocation::OsStore
        );
        assert_eq!(
            state.load(&public_names()).expect("load").key_pem(),
            legacy.key_pem()
        );

        // The store lost the key: the CA reports it missing and does not load.
        store.remove(&sha256).expect("remove");
        assert_eq!(
            state.inspect_custody(None).expect("inspect").expect("ca").key,
            KeyLocation::Missing
        );
        let error = state.load(&public_names()).expect_err("missing key");
        assert!(matches!(error, CaStateError::KeyMissing { .. }), "{error}");
        assert!(!error.to_string().contains("PRIVATE KEY"), "{error}");
    }

    #[test]
    fn a_store_holding_another_key_is_never_trusted_for_the_certificate() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = memory_store();
        let state = CaStateDir::new(temp.path()).with_key_store(store.clone(), true);
        let (ca, _) = state.load_or_generate(&public_names()).expect("generate");
        let other = ca::generate(CA_COMMON_NAME, &public_names()).expect("other CA");
        store.put(&ca.metadata().sha256, &other.key_pem).expect("swap the stored key");
        let error = state.load(&public_names()).expect_err("foreign key");
        assert!(
            matches!(error, CaStateError::Inconsistent { .. }),
            "{error}"
        );
    }

    /// Rotation stores the new key first, then removes the replaced CA's
    /// store item and key file.
    #[test]
    fn rotation_with_a_store_retires_the_old_key_everywhere() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("state");
        let (legacy, _) = CaStateDir::new(&dir).load_or_generate(&public_names()).expect("legacy");
        let store = memory_store();
        let state = CaStateDir::new(&dir).with_key_store(store.clone(), true);
        state.move_key_file_to_store().expect("move");
        let rotated = state.rotate(&public_names()).expect("rotate");
        assert!(
            !state.key_path().exists(),
            "the replaced CA's key file is removed"
        );
        assert!(!store.contains(&legacy.metadata().sha256).expect("contains"));
        assert!(store.contains(&rotated.metadata().sha256).expect("contains"));
        assert_eq!(
            state.load(&public_names()).expect("load").key_pem(),
            rotated.key_pem()
        );
    }

    #[test]
    fn custody_inspection_reports_an_unconstrained_certificate() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state = CaStateDir::new(temp.path()).with_key_store(memory_store(), true);
        let unconstrained = crate::mitm::generate_ca("unconstrained test CA").expect("CA");
        write_atomic(&state.cert_path(), unconstrained.cert_pem.as_bytes(), 0o644).expect("write");
        let custody = state.inspect_custody(None).expect("inspect").expect("present");
        assert!(custody.name_constrained.is_err());
        assert_eq!(custody.key, KeyLocation::Missing);
        assert!(
            CaStateDir::new(temp.path().join("none"))
                .inspect_custody(None)
                .expect("inspect")
                .is_none()
        );
    }
}
