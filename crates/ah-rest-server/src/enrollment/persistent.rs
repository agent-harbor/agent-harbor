// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable OSS hub identity (Self-Hosted-Fleet.md §3.3).
//!
//! An OSS server that mints its executor SVID CA and its bootstrap-token key
//! per process invalidates every enrollment on restart: an executor's SVID
//! chains to a CA nobody holds any more, and its trust bundle no longer
//! anchors the server's fresh QUIC certificate. This module keeps both on
//! disk, at operator-configured paths:
//!
//! * **SVID CA** — a certificate + private-key PEM pair. Loaded when present;
//!   generated on first start when both files are absent. A key whose
//!   certificate went missing (a crash between the two writes, or an operator
//!   deleting it) is repaired by re-deriving the certificate from the key: the
//!   subject and public key are what a verifier matches a leaf's issuer
//!   against, so the repair keeps every issued SVID valid. A certificate whose
//!   key is missing is an error — a new CA would orphan every executor.
//! * **Token-signing key** — an opaque secret (at least
//!   [`MIN_TOKEN_KEY_BYTES`] bytes). Bootstrap tokens are signed with a key
//!   *derived* from it, and so is the session-JWT secret
//!   [`TokenSigningKey::session_jwt_secret`] hands to deployments that set no
//!   explicit JWT secret. The derivations are domain-separated, so a bootstrap
//!   token never validates as a session and vice versa.
//!
//! Generated files are written `0600` (their directory `0700` when this module
//! creates it) through a temporary file that is hard-linked into place, so a
//! concurrent starter either wins the link or loads the winner's complete
//! file — never a torn one, and never an overwrite.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rcgen::KeyPair;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::svid::SvidIssuer;
use super::tokens::BootstrapTokenIssuer;

/// Common name of a CA this module generates.
pub const GENERATED_CA_COMMON_NAME: &str = "Agent Harbor Executor CA";

/// Minimum length of a token-signing key file's (trimmed) content. 32 bytes
/// matches the HS256 key size recommended by RFC 7518 §3.2.
pub const MIN_TOKEN_KEY_BYTES: usize = 32;

/// Domain-separation tag for the bootstrap-token signing key.
const BOOTSTRAP_TOKEN_KEY_TAG: &[u8] = b"agent-harbor/oss-hub-bootstrap-token/v1\0";

/// Domain-separation tag for the session-JWT signing secret.
const SESSION_JWT_KEY_TAG: &[u8] = b"agent-harbor/oss-hub-session-jwt/v1\0";

/// Domain-separation tag for the fleet listener's QUIC stateless-reset key.
const QUIC_STATELESS_RESET_KEY_TAG: &[u8] = b"agent-harbor/oss-hub-quic-stateless-reset/v1\0";

/// Whether identity material may be created when it is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationPolicy {
    /// Generate absent material (the OSS hub's first start).
    GenerateIfAbsent,
    /// Fail when material is absent (roles that must share an
    /// operator-provisioned identity, e.g. a production executor gateway).
    RequireExisting,
}

/// How [`load_or_generate_svid_ca`] / [`TokenSigningKey::load_or_generate`]
/// obtained their material. Surfaced so callers can log a first start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterialOrigin {
    /// Read from existing files.
    Loaded,
    /// Created by this call (first start).
    Generated,
    /// The CA key existed and its certificate was re-derived from it.
    RepairedCertificate,
}

/// Load the SVID CA at `cert_path` / `key_path`, generating it on first start.
///
/// See the module docs for the handling of each combination of present and
/// absent files.
pub fn load_or_generate_svid_ca(
    cert_path: &Path,
    key_path: &Path,
    policy: GenerationPolicy,
) -> Result<(SvidIssuer, MaterialOrigin)> {
    anyhow::ensure!(
        cert_path != key_path,
        "the executor CA certificate and key must be different files (both are {})",
        cert_path.display()
    );
    // Two passes at most: if a concurrent starter wins the race to create the
    // key, the second pass loads what it wrote.
    for _ in 0..2 {
        let cert_exists = path_exists(cert_path)?;
        let key_exists = path_exists(key_path)?;
        match (cert_exists, key_exists) {
            (true, true) => {
                warn_if_not_private(key_path);
                let cert_pem = fs::read_to_string(cert_path).with_context(|| {
                    format!("read executor CA certificate {}", cert_path.display())
                })?;
                let key_pem = Zeroizing::new(
                    fs::read_to_string(key_path)
                        .with_context(|| format!("read executor CA key {}", key_path.display()))?,
                );
                let issuer =
                    SvidIssuer::from_pem_materials(&cert_pem, &key_pem).with_context(|| {
                        format!(
                            "load executor CA from {} and {}",
                            cert_path.display(),
                            key_path.display()
                        )
                    })?;
                return Ok((issuer, MaterialOrigin::Loaded));
            }
            (true, false) => bail!(
                "executor CA certificate {} exists but its private key {} is missing; refusing \
                 to generate a new CA, which would invalidate every enrolled executor. Restore \
                 the key, or remove the certificate to start over with a new CA",
                cert_path.display(),
                key_path.display()
            ),
            (false, true) => {
                if policy == GenerationPolicy::RequireExisting {
                    bail!(
                        "executor CA certificate {} is missing (its key {} exists)",
                        cert_path.display(),
                        key_path.display()
                    );
                }
                warn_if_not_private(key_path);
                let key_pem = Zeroizing::new(
                    fs::read_to_string(key_path)
                        .with_context(|| format!("read executor CA key {}", key_path.display()))?,
                );
                let key = KeyPair::from_pem(&key_pem)
                    .with_context(|| format!("parse executor CA key {}", key_path.display()))?;
                let issuer = SvidIssuer::self_signed_ca_with_key(GENERATED_CA_COMMON_NAME, key)
                    .context("re-derive the executor CA certificate from its key")?;
                if create_private_file(cert_path, issuer.ca_cert_pem().as_bytes())?
                    == CreateOutcome::AlreadyExists
                {
                    // A concurrent starter repaired it first; load theirs.
                    continue;
                }
                return Ok((issuer, MaterialOrigin::RepairedCertificate));
            }
            (false, false) => {
                if policy == GenerationPolicy::RequireExisting {
                    bail!(
                        "executor CA files {} and {} do not exist",
                        cert_path.display(),
                        key_path.display()
                    );
                }
                let issuer = SvidIssuer::new_self_signed_ca(GENERATED_CA_COMMON_NAME);
                // Key first: a crash before the certificate is written leaves
                // a key-only pair, which the next start repairs.
                if create_private_file(key_path, issuer.ca_key_pem().as_bytes())?
                    == CreateOutcome::AlreadyExists
                {
                    continue;
                }
                if create_private_file(cert_path, issuer.ca_cert_pem().as_bytes())?
                    == CreateOutcome::AlreadyExists
                {
                    // Someone else wrote a certificate after we wrote the key;
                    // it cannot match our key, so fail rather than guess.
                    bail!(
                        "executor CA certificate {} appeared while generating a new CA; another \
                         process is initializing the same paths",
                        cert_path.display()
                    );
                }
                return Ok((issuer, MaterialOrigin::Generated));
            }
        }
    }
    bail!(
        "executor CA files {} / {} changed repeatedly while loading them",
        cert_path.display(),
        key_path.display()
    )
}

/// The OSS hub's persistent token-signing key.
///
/// The raw material never signs anything directly; every use derives a
/// purpose-specific key from it (see the module docs).
pub struct TokenSigningKey {
    material: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for TokenSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenSigningKey").field("material", &"[REDACTED]").finish()
    }
}

impl TokenSigningKey {
    /// Wrap existing key material (at least [`MIN_TOKEN_KEY_BYTES`] bytes).
    pub fn from_material(material: impl Into<Vec<u8>>) -> Result<Self> {
        let material = Zeroizing::new(material.into());
        anyhow::ensure!(
            material.len() >= MIN_TOKEN_KEY_BYTES,
            "token-signing key must be at least {MIN_TOKEN_KEY_BYTES} bytes (got {})",
            material.len()
        );
        Ok(Self { material })
    }

    /// Load the key at `path`, generating 32 random bytes (hex-encoded) on
    /// first start. Surrounding whitespace in the file is ignored, so an
    /// operator may provision the file with any secret of sufficient length.
    pub fn load_or_generate(
        path: &Path,
        policy: GenerationPolicy,
    ) -> Result<(Self, MaterialOrigin)> {
        for _ in 0..2 {
            if path_exists(path)? {
                warn_if_not_private(path);
                let raw = Zeroizing::new(
                    fs::read(path)
                        .with_context(|| format!("read token-signing key {}", path.display()))?,
                );
                let trimmed = raw.trim_ascii();
                let key = Self::from_material(trimmed.to_vec())
                    .with_context(|| format!("load token-signing key {}", path.display()))?;
                return Ok((key, MaterialOrigin::Loaded));
            }
            if policy == GenerationPolicy::RequireExisting {
                bail!("token-signing key {} does not exist", path.display());
            }
            let mut random = Zeroizing::new([0u8; 32]);
            rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, random.as_mut());
            let mut encoded = Zeroizing::new(hex::encode(random.as_ref()));
            encoded.push('\n');
            match create_private_file(path, encoded.as_bytes())? {
                CreateOutcome::Created => {
                    let key = Self::from_material(encoded.trim_end().as_bytes().to_vec())?;
                    return Ok((key, MaterialOrigin::Generated));
                }
                // A concurrent starter created it; load theirs.
                CreateOutcome::AlreadyExists => continue,
            }
        }
        bail!(
            "token-signing key {} changed repeatedly while loading it",
            path.display()
        )
    }

    /// The bootstrap-token issuer keyed by this hub key.
    pub fn bootstrap_token_issuer(&self) -> BootstrapTokenIssuer {
        BootstrapTokenIssuer::with_secret(self.derive(BOOTSTRAP_TOKEN_KEY_TAG).to_vec())
    }

    /// HS256 session-JWT secret derived from this hub key (hex-encoded,
    /// because the REST server carries its JWT secret as a string).
    pub fn session_jwt_secret(&self) -> String {
        hex::encode(self.derive(SESSION_JWT_KEY_TAG))
    }

    /// HMAC key for the fleet QUIC listener's stateless resets (RFC 9000
    /// §10.3, <https://www.rfc-editor.org/rfc/rfc9000#section-10.3>).
    ///
    /// A restarted hub must be able to tell an executor that its old QUIC
    /// connection is gone. The client only accepts a stateless reset whose
    /// token the *original* server derived from its reset key, so a per-process
    /// random key (quinn's default) is ignored and the executor keeps waiting on
    /// a dead connection until its idle timeout. Deriving the key from the
    /// persistent hub key makes the restarted hub's resets valid, so executors
    /// reconnect within one keep-alive interval.
    pub fn quic_stateless_reset_key(&self) -> Zeroizing<[u8; 32]> {
        self.derive(QUIC_STATELESS_RESET_KEY_TAG)
    }

    fn derive(&self, tag: &[u8]) -> Zeroizing<[u8; 32]> {
        let mut hasher = Sha256::new();
        hasher.update(tag);
        hasher.update(self.material.as_slice());
        Zeroizing::new(hasher.finalize().into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreateOutcome {
    Created,
    AlreadyExists,
}

fn path_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("stat {}", path.display())),
    }
}

/// Create `path` with `contents`, readable only by its owner, without ever
/// replacing an existing file. Returns [`CreateOutcome::AlreadyExists`] when
/// `path` already exists (including when a concurrent writer wins the race).
fn create_private_file(path: &Path, contents: &[u8]) -> Result<CreateOutcome> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    create_private_dir_all(&parent)?;
    let file_name = path
        .file_name()
        .with_context(|| format!("{} has no file name", path.display()))?
        .to_string_lossy()
        .into_owned();
    let tmp = parent.join(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));

    let write_tmp = || -> io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()
    };
    if let Err(error) = write_tmp() {
        let _ = fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("write {}", tmp.display()));
    }

    // `link` fails with `AlreadyExists` instead of replacing the target, which
    // is what makes concurrent first starts safe.
    let linked = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => {
            sync_dir(&parent);
            tracing::info!(path = %path.display(), "created identity file (mode 0600)");
            Ok(CreateOutcome::Created)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Ok(CreateOutcome::AlreadyExists)
        }
        Err(error) => Err(error).with_context(|| format!("create {}", path.display())),
    }
}

fn create_private_dir_all(dir: &Path) -> Result<()> {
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
    builder
        .create(dir)
        .with_context(|| format!("create directory {}", dir.display()))
}

/// Make a created directory entry durable. Best-effort: a failure here only
/// weakens crash durability, never correctness.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Warn when a secret file is readable by anyone but its owner. Not fatal:
/// secret managers commonly provision group-readable files for a service
/// group, and refusing them would break those deployments.
fn warn_if_not_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(metadata) = fs::metadata(path) {
            let mode = metadata.permissions().mode() & 0o777;
            if mode & 0o007 != 0 {
                tracing::warn!(
                    path = %path.display(),
                    mode = format!("{mode:o}"),
                    "identity secret file is readable by other users; restrict it to 0600"
                );
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrollment::tokens::BootstrapTokenScope;
    use x509_parser::prelude::*;

    fn scope() -> BootstrapTokenScope {
        BootstrapTokenScope {
            vm_id: "executor-1".to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            owner_user_id: None,
            project_id: None,
            feature_set_hint: Vec::new(),
            expires_at: None,
            session: None,
            managed: None,
        }
    }

    fn first_cert_der(pem: &str) -> Vec<u8> {
        rustls_pemfile::certs(&mut pem.as_bytes())
            .next()
            .expect("PEM holds a certificate")
            .expect("decode PEM")
            .as_ref()
            .to_vec()
    }

    /// Raw subject DN and SPKI of a CA PEM.
    fn ca_identity(pem: &str) -> (Vec<u8>, Vec<u8>) {
        let der = first_cert_der(pem);
        let (_, cert) = X509Certificate::from_der(&der).expect("parse CA");
        (
            cert.subject().as_raw().to_vec(),
            cert.public_key().raw.to_vec(),
        )
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).expect("stat").permissions().mode() & 0o777
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ca_is_generated_private_then_reloaded_with_the_same_identity() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cert = dir.path().join("identity/ca.crt");
        let key = dir.path().join("identity/ca.key");

        let (first, origin) =
            load_or_generate_svid_ca(&cert, &key, GenerationPolicy::GenerateIfAbsent)
                .expect("first start generates");
        assert_eq!(origin, MaterialOrigin::Generated);
        #[cfg(unix)]
        {
            assert_eq!(mode(&cert), 0o600, "CA certificate must be written 0600");
            assert_eq!(mode(&key), 0o600, "CA key must be written 0600");
            assert_eq!(mode(&dir.path().join("identity")), 0o700);
        }
        let key_before = fs::read(&key).expect("read key");
        let leaf_before =
            first.issue_leaf("spiffe://ah.local/ah/executor/a", &[], 60).expect("leaf");

        let (second, origin) =
            load_or_generate_svid_ca(&cert, &key, GenerationPolicy::GenerateIfAbsent)
                .expect("restart loads");
        assert_eq!(origin, MaterialOrigin::Loaded);
        assert_eq!(
            fs::read(&key).expect("read key"),
            key_before,
            "a restart must not rewrite the key"
        );
        assert_eq!(
            ca_identity(first.ca_cert_pem()),
            ca_identity(second.ca_cert_pem())
        );

        // A leaf issued before the restart names the reloaded CA as its issuer,
        // and one issued after names the original: the chain holds both ways.
        let (_, old_leaf) = X509Certificate::from_der(&leaf_before.cert_der).expect("parse leaf");
        assert_eq!(
            old_leaf.issuer().as_raw(),
            ca_identity(second.ca_cert_pem()).0.as_slice()
        );
        let leaf_after =
            second.issue_leaf("spiffe://ah.local/ah/executor/b", &[], 60).expect("leaf");
        let (_, new_leaf) = X509Certificate::from_der(&leaf_after.cert_der).expect("parse leaf");
        assert_eq!(
            new_leaf.issuer().as_raw(),
            ca_identity(first.ca_cert_pem()).0.as_slice()
        );
        let original_ca_der = first_cert_der(first.ca_cert_pem());
        let (_, original_ca) = X509Certificate::from_der(&original_ca_der).expect("parse CA");
        new_leaf
            .verify_signature(Some(original_ca.public_key()))
            .expect("a leaf issued after the restart verifies against the original CA key");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn pre_existing_operator_ca_is_used_unchanged() {
        // The pre-M3 durable path: an operator-provisioned CA pair passed with
        // --server-ca-cert/--server-ca-key. Upgrading must reuse it as is.
        let dir = tempfile::tempdir().expect("tempdir");
        let cert = dir.path().join("ca.pem");
        let key = dir.path().join("ca.key");
        let donor = SvidIssuer::new_self_signed_ca("Operator CA");
        fs::write(&cert, donor.ca_cert_pem()).expect("write cert");
        fs::write(&key, donor.ca_key_pem().as_bytes()).expect("write key");
        let (cert_before, key_before) = (fs::read(&cert).unwrap(), fs::read(&key).unwrap());

        let (issuer, origin) =
            load_or_generate_svid_ca(&cert, &key, GenerationPolicy::GenerateIfAbsent)
                .expect("load operator CA");
        assert_eq!(origin, MaterialOrigin::Loaded);
        assert_eq!(
            ca_identity(issuer.ca_cert_pem()),
            ca_identity(donor.ca_cert_pem())
        );
        assert_eq!(fs::read(&cert).unwrap(), cert_before);
        assert_eq!(fs::read(&key).unwrap(), key_before);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_certificate_is_rederived_from_the_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cert = dir.path().join("ca.crt");
        let key = dir.path().join("ca.key");
        let (first, _) = load_or_generate_svid_ca(&cert, &key, GenerationPolicy::GenerateIfAbsent)
            .expect("generate");
        let leaf = first.issue_leaf("spiffe://ah.local/ah/executor/a", &[], 60).expect("leaf");
        fs::remove_file(&cert).expect("lose the certificate");

        let (repaired, origin) =
            load_or_generate_svid_ca(&cert, &key, GenerationPolicy::GenerateIfAbsent)
                .expect("repair");
        assert_eq!(origin, MaterialOrigin::RepairedCertificate);
        assert!(cert.exists());
        assert_eq!(
            ca_identity(repaired.ca_cert_pem()),
            ca_identity(first.ca_cert_pem())
        );
        let (_, old_leaf) = X509Certificate::from_der(&leaf.cert_der).expect("parse leaf");
        let repaired_ca_der = first_cert_der(repaired.ca_cert_pem());
        let (_, repaired_ca) = X509Certificate::from_der(&repaired_ca_der).expect("parse CA");
        old_leaf
            .verify_signature(Some(repaired_ca.public_key()))
            .expect("an SVID issued before the repair still verifies");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn certificate_without_key_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cert = dir.path().join("ca.crt");
        let key = dir.path().join("ca.key");
        load_or_generate_svid_ca(&cert, &key, GenerationPolicy::GenerateIfAbsent)
            .expect("generate");
        let cert_before = fs::read(&cert).unwrap();
        fs::remove_file(&key).expect("lose the key");

        let error = load_or_generate_svid_ca(&cert, &key, GenerationPolicy::GenerateIfAbsent)
            .err()
            .expect("must refuse to replace the CA");
        assert!(format!("{error:#}").contains("refusing"), "{error:#}");
        assert!(!key.exists(), "no key may be invented");
        assert_eq!(
            fs::read(&cert).unwrap(),
            cert_before,
            "the certificate is left untouched"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn require_existing_never_generates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cert = dir.path().join("ca.crt");
        let key = dir.path().join("ca.key");
        assert!(load_or_generate_svid_ca(&cert, &key, GenerationPolicy::RequireExisting).is_err());
        assert!(!cert.exists() && !key.exists());
        let token = dir.path().join("token.key");
        assert!(
            TokenSigningKey::load_or_generate(&token, GenerationPolicy::RequireExisting).is_err()
        );
        assert!(!token.exists());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn same_path_for_cert_and_key_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ca.pem");
        assert!(
            load_or_generate_svid_ca(&path, &path, GenerationPolicy::GenerateIfAbsent).is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn token_key_is_generated_private_and_survives_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state/token.key");

        let (first, origin) =
            TokenSigningKey::load_or_generate(&path, GenerationPolicy::GenerateIfAbsent)
                .expect("generate");
        assert_eq!(origin, MaterialOrigin::Generated);
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600, "token key must be written 0600");
        let minted = first.bootstrap_token_issuer().mint(scope()).expect("mint");

        let (second, origin) =
            TokenSigningKey::load_or_generate(&path, GenerationPolicy::GenerateIfAbsent)
                .expect("reload");
        assert_eq!(origin, MaterialOrigin::Loaded);
        let claims = second
            .bootstrap_token_issuer()
            .validate(&minted.token)
            .expect("a token minted before the restart validates after it");
        assert_eq!(claims.vm_id, "executor-1");
        assert_eq!(first.session_jwt_secret(), second.session_jwt_secret());
        assert_eq!(
            *first.quic_stateless_reset_key(),
            *second.quic_stateless_reset_key(),
            "a restarted hub must derive the same QUIC stateless-reset key"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn token_key_derivations_are_domain_separated() {
        let key = TokenSigningKey::from_material(vec![7u8; 32]).expect("key");
        let session = key.session_jwt_secret();
        // A bootstrap token is not signed with the session secret …
        let token = key.bootstrap_token_issuer().mint(scope()).expect("mint");
        assert!(
            BootstrapTokenIssuer::with_secret(session.clone().into_bytes())
                .validate(&token.token)
                .is_err()
        );
        // … nor with the raw material.
        assert!(BootstrapTokenIssuer::with_secret(vec![7u8; 32]).validate(&token.token).is_err());
        assert_ne!(session, hex::encode([7u8; 32]));
        assert_ne!(hex::encode(*key.quic_stateless_reset_key()), session);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn short_or_empty_token_key_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("token.key");
        fs::write(&path, "  too-short \n").expect("write");
        let error = TokenSigningKey::load_or_generate(&path, GenerationPolicy::GenerateIfAbsent)
            .expect_err("short key rejected");
        assert!(format!("{error:#}").contains("at least"), "{error:#}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "  too-short \n",
            "never overwritten"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn operator_provisioned_token_key_is_trimmed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("token.key");
        let secret = "s".repeat(40);
        fs::write(&path, format!("\n{secret}\n")).expect("write");
        let (key, origin) =
            TokenSigningKey::load_or_generate(&path, GenerationPolicy::GenerateIfAbsent)
                .expect("load");
        assert_eq!(origin, MaterialOrigin::Loaded);
        let same = TokenSigningKey::from_material(secret.into_bytes()).expect("key");
        assert_eq!(key.session_jwt_secret(), same.session_jwt_secret());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn debug_output_redacts_the_token_key() {
        let key = TokenSigningKey::from_material(b"a-very-secret-token-key-material-0001".to_vec())
            .expect("key");
        let rendered = format!("{key:?}");
        assert!(!rendered.contains("a-very-secret"), "{rendered}");
        assert!(rendered.contains("REDACTED"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn create_private_file_never_replaces_an_existing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secret");
        assert_eq!(
            create_private_file(&path, b"first").unwrap(),
            CreateOutcome::Created
        );
        assert_eq!(
            create_private_file(&path, b"second").unwrap(),
            CreateOutcome::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), b"first");
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files must be cleaned up");
    }
}
