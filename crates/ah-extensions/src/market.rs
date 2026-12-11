// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extensions Marketplace registry: signed, versioned, content-addressed
//! publishing and the fetch→verify half of install
//! (`specs/Extensions.md` §"Extensions Marketplace").
//!
//! A *registry* is a filesystem root (an outward Marketplace mirror, or a
//! workspace's org-internal `.ah/org/extensions/` set) laid out as:
//!
//! ```text
//! <root>/
//! ├── publishers.toml                 # offered keys: publisher id → ed25519 key (not trusted)
//! └── <name>/<version>/
//!     ├── extension.toml              # the manifest, copied verbatim under the
//!     │                               # source's filename (legacy: extra.toml)
//!     ├── <payload…>                  # complete declared bytes (copied verbatim)
//!     ├── payload-metadata.toml       # v2 portable executable markers
//!     ├── publisher.toml              # scheme + publisher id + version identity
//!     └── extra.sig                   # hex ed25519 signature in the declared domain
//! ```
//!
//! **Signing.** New publications sign `(publisher_id, name, version,
//! content_hash)` under `AH/extra/publish/v2` (see [`ah_vault_crypto::sign`]).
//! Genuine legacy v1 signatures remain readable, but authenticate only the
//! version tuple, not the selected account label. Both use strict Ed25519
//! verification; no selector causes a try-both fallback. The content
//! hash is the blake3 address [`crate::load_extension`] already computes over the
//! manifest + payload, so the signature binds to the exact bytes an installer
//! will materialize.
//!
//! **Trust comes from outside the registry.** `publishers.toml` is the
//! registry's own record of the keys its publishers registered: it is written on
//! a publisher's first publish and refuses a later publish that presents a
//! different key for the same id, but whoever controls the directory controls
//! it, so it is never a trust anchor. Verification takes the key of an account
//! the configured [`crate::trust_root::TrustRoot`] trusts (the built-in
//! first-party key, or a key an operator pinned outside every registry) from
//! that root, and checks an account the root does not trust against the key the
//! registry *offers*, classifying the result
//! [`crate::trust_root::PublisherTrust::Unpinned`]: consistent, but not trusted
//! until a person decides (`specs/Extensions.md` § "Publisher trust root").
//!
//! **Install reduces to add-from-file.** [`Registry::fetch_verified`] fetches an
//! artifact into a caller-supplied directory *after* verifying its signature;
//! the caller then feeds that directory to the same add-from-file primitive
//! ([`crate::load_extension`]) EX4/EX5 integration-test. There is no separate
//! download-and-apply path.

use std::io::Write;
use std::path::{Path, PathBuf};

use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::Extension;
use crate::manage::ExtensionInfoData;
use crate::payload::{
    PayloadSnapshot, child_dir, manifest_filename, open_root, read_file,
    validate_registry_component, write_new,
};
use crate::revocation::RevocationList;
use crate::schema::VersionIdentity;
use crate::trust_root::{NeedsTrustDecision, PublisherTrust, TrustRoot};

/// Basename of the trust-anchor file at a registry root.
const PUBLISHERS_FILE: &str = "publishers.toml";
/// Basename of the per-artifact publisher metadata sidecar.
const PUBLISHER_SIDECAR: &str = "publisher.toml";
/// Basename of the per-artifact detached signature (hex).
const SIGNATURE_FILE: &str = "extra.sig";

/// A publisher's **signing identity**: a stable id bound to an Ed25519 keypair.
/// The private half never leaves the publisher; only [`PublisherDesignation`]
/// (the public half) is written to a registry.
pub struct PublisherIdentity {
    publisher_id: String,
    signer: ProvenanceSigner,
}

impl PublisherIdentity {
    /// A fresh publisher identity with a randomly generated keypair.
    pub fn generate(publisher_id: impl Into<String>) -> Self {
        Self {
            publisher_id: publisher_id.into(),
            signer: ProvenanceSigner::generate(),
        }
    }

    /// A publisher identity reconstructed from a persisted 32-byte Ed25519 seed
    /// (so a host can keep a stable publisher key across invocations).
    pub fn from_seed(publisher_id: impl Into<String>, seed: [u8; 32]) -> Self {
        Self {
            publisher_id: publisher_id.into(),
            signer: ProvenanceSigner::from_seed(seed),
        }
    }

    /// The publisher's stable id.
    pub fn publisher_id(&self) -> &str {
        &self.publisher_id
    }

    /// The raw 32-byte Ed25519 seed, so a host can persist a generated publisher
    /// keypair and reconstruct it later via [`PublisherIdentity::from_seed`].
    pub fn seed(&self) -> [u8; 32] {
        self.signer.to_seed()
    }

    /// Load a persisted publisher seed from `<dir>/publisher.seed`, or generate
    /// and persist a fresh one — so a host publishes under a stable key across
    /// invocations. Shared by the CLI and REST publish paths.
    ///
    /// The seed is the publisher's private signing key. A new seed is written
    /// readable and writable by its owner only (0600 on Unix), and an existing
    /// seed is read only when it is a regular file this user owns that its
    /// group and others cannot access: anyone who can read it can publish as
    /// this publisher, and anyone who can write it (or plant a link in its
    /// place) can swap the key the host signs with. A link is refused, not
    /// followed, whether it resolves or dangles.
    pub fn load_or_create(dir: &Path, publisher_id: impl Into<String>) -> Result<Self> {
        let publisher_id = publisher_id.into();
        let seed_path = dir.join("publisher.seed");
        // `symlink_metadata` does not follow a link, so a link (even a
        // dangling one) counts as an existing seed and is refused when read,
        // rather than replaced or written through.
        match std::fs::symlink_metadata(&seed_path) {
            Ok(_) => {
                let bytes = read_private_seed(&seed_path)?;
                let seed: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                    anyhow::anyhow!("publisher seed at {} is malformed", seed_path.display())
                })?;
                Ok(Self::from_seed(publisher_id, seed))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let identity = Self::generate(publisher_id);
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("failed to create {}", dir.display()))?;
                write_private_seed(&seed_path, &identity.seed())
                    .with_context(|| format!("failed to write {}", seed_path.display()))?;
                Ok(identity)
            }
            Err(error) => {
                Err(error).with_context(|| format!("failed to inspect {}", seed_path.display()))
            }
        }
    }

    /// The public **designation** (id + public key) to record in a registry's
    /// trust anchor.
    pub fn designation(&self) -> PublisherDesignation {
        PublisherDesignation {
            publisher_id: self.publisher_id.clone(),
            ed25519_public: hex::encode(self.signer.verifying_key().to_bytes()),
        }
    }

    /// Sign a legacy Extension version tuple, without authenticating the account.
    /// Retained for wire/API compatibility; new publications use
    /// [`Self::sign_for_account`].
    pub fn sign(&self, identity: &VersionIdentity) -> [u8; 64] {
        self.signer
            .sign_extra(&identity.name, &identity.version, &identity.content_hash)
    }

    /// Sign an Extension version identity together with this publisher's account.
    pub fn sign_for_account(&self, identity: &VersionIdentity) -> [u8; 64] {
        self.signer.sign_extra_for_account(
            &self.publisher_id,
            &identity.name,
            &identity.version,
            &identity.content_hash,
        )
    }
}

/// A **publisher designation**: the id permitted to publish, bound to its
/// published Ed25519 public key. An installer verifies an artifact against the
/// designation for its claimed id — a signature from any other key fails, even
/// if an artifact claims the right id — and trusts it only when the configured
/// [`TrustRoot`] holds that designation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherDesignation {
    /// The publisher's stable id.
    pub publisher_id: String,
    /// The publisher's Ed25519 public key, hex-encoded (32 bytes → 64 hex chars).
    pub ed25519_public: String,
}

impl PublisherDesignation {
    /// The [`ProvenanceVerifier`] for this designation's public key.
    pub(crate) fn verifier(&self) -> Result<ProvenanceVerifier> {
        let bytes = hex::decode(&self.ed25519_public)
            .with_context(|| format!("publisher '{}' has a non-hex key", self.publisher_id))?;
        let arr: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
            anyhow::anyhow!(
                "publisher '{}' key must be 32 bytes (64 hex chars)",
                self.publisher_id
            )
        })?;
        ProvenanceVerifier::from_bytes(arr)
            .map_err(|e| anyhow::anyhow!("publisher '{}' key invalid: {e}", self.publisher_id))
    }

    /// Strictly verify a legacy signature against this designation's key.
    /// The account label itself is NOT signed; use [`Self::verify_for_account`]
    /// when account-authenticated evidence is required.
    pub fn verify(&self, identity: &VersionIdentity, signature: &[u8; 64]) -> Result<()> {
        self.verifier()?
            .verify_extra(
                &identity.name,
                &identity.version,
                &identity.content_hash,
                signature,
            )
            .map_err(|_| {
                anyhow::anyhow!(
                    "signature verification failed for '{}' against publisher '{}' \
                     (tampered artifact or wrong key)",
                    identity,
                    self.publisher_id
                )
            })
    }

    /// Strictly verify a v2 signature covering this designation's account and
    /// the captured version tuple. A different account sharing the key fails.
    pub fn verify_for_account(
        &self,
        identity: &VersionIdentity,
        signature: &[u8; 64],
    ) -> Result<()> {
        self.verifier()?
            .verify_extra_for_account(
                &self.publisher_id,
                &identity.name,
                &identity.version,
                &identity.content_hash,
                signature,
            )
            .map_err(|_| {
                anyhow::anyhow!(
                    "signature verification failed for '{}' against publisher '{}' \
                     (tampered artifact, account or wrong key)",
                    identity,
                    self.publisher_id
                )
            })
    }
}

/// A registry root's own record of its publishers' keys (`publishers.toml`).
/// It is what the registry *offers* an installer, never a trust anchor: the
/// configured [`crate::trust_root::TrustRoot`] decides which keys are trusted.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PublisherRegistry {
    #[serde(default)]
    publishers: Vec<PublisherDesignation>,
    /// Which publisher owns each Extension name in this registry: the first
    /// account (and key) to publish it. A later publish of the name by any
    /// other account or key is refused, and [`Registry::verify`] refuses an
    /// artifact under an owned name that another publisher signed. A registry
    /// written before names were owned has no entries; the next publish of a
    /// name records its owner from the versions already published.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    names: Vec<NameOwner>,
}

/// The owner of one Extension name in a registry (`[[names]]` in
/// `publishers.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct NameOwner {
    name: String,
    publisher_id: String,
    ed25519_public: String,
}

impl NameOwner {
    /// Whether `publisher_id` signing with `ed25519_public` is this owner.
    fn is(&self, publisher_id: &str, ed25519_public: &str) -> bool {
        crate::update_policy::publisher_continues(
            &self.publisher_id,
            &self.ed25519_public,
            publisher_id,
            ed25519_public,
        )
    }
}

impl PublisherRegistry {
    fn get(&self, publisher_id: &str) -> Option<&PublisherDesignation> {
        self.publishers.iter().find(|p| p.publisher_id == publisher_id)
    }

    fn owner_of(&self, name: &str) -> Option<&NameOwner> {
        self.names.iter().find(|owner| owner.name == name)
    }

    fn validate_designation(&self, designation: &PublisherDesignation) -> Result<()> {
        if self
            .get(&designation.publisher_id)
            .is_some_and(|existing| existing.ed25519_public != designation.ed25519_public)
        {
            bail!(
                "publisher '{}' is already registered with a different key; refusing to re-key the trust anchor",
                designation.publisher_id
            );
        }
        Ok(())
    }
}

/// Read a publisher seed that is private to this user: opened without
/// following a link (`O_NOFOLLOW`; `O_NONBLOCK` so a FIFO planted in its place
/// cannot stall the open), then checked on the opened file itself, so nothing
/// can swap the path between the check and the read. The file must be a
/// regular file this process's effective user owns, and its group and others
/// must have no access (Unix mode bits `0o077`).
#[cfg(unix)]
fn read_private_seed(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| {
            format!(
                "failed to open publisher seed {} (a link in its place is refused, not followed)",
                path.display()
            )
        })?;
    let metadata = file
        .metadata()
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "publisher seed {} is not a regular file",
        path.display()
    );
    let mode = metadata.mode();
    ensure!(
        mode & 0o077 == 0,
        "publisher seed {} is accessible to its group or others (mode {:o}); a signing key \
         must be private to its owner: `chmod 600 {}`",
        path.display(),
        mode & 0o7777,
        path.display()
    );
    let euid = nix::unistd::geteuid().as_raw();
    ensure!(
        metadata.uid() == euid,
        "publisher seed {} is owned by uid {}, not by this user (uid {euid}); a signing key \
         another account controls is not this publisher's",
        path.display(),
        metadata.uid()
    );
    // A seed is 32 bytes; reading one more is enough to call a longer file
    // malformed without reading an arbitrarily large one.
    let mut bytes = Vec::with_capacity(33);
    file.take(33)
        .read_to_end(&mut bytes)
        .with_context(|| format!("failed to read {}", path.display()))?;
    Ok(bytes)
}

/// Windows has no mode bits or `O_NOFOLLOW` here (the file's ACL is the
/// host's); a link in the seed's place is still refused rather than followed.
#[cfg(not(unix))]
fn read_private_seed(path: &Path) -> Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "publisher seed {} is not a regular file (a link in its place is refused, not followed)",
        path.display()
    );
    std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))
}

/// Write a new publisher seed readable and writable by its owner only. The
/// file must not exist yet, so a planted file or symlink is never written
/// through.
#[cfg(unix)]
fn write_private_seed(path: &Path, seed: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(seed)?;
    file.sync_all()
}

/// Windows: the file inherits its directory's ACL.
#[cfg(not(unix))]
fn write_private_seed(path: &Path, seed: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(seed)?;
    file.sync_all()
}

/// An absent selector means only the historical v1 format, not autodetection.
/// Exact closed names prevent unsupported schemes from silently downgrading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
enum ArtifactSignatureScheme {
    #[default]
    #[serde(rename = "AH/extra/publish/v1")]
    LegacyV1,
    #[serde(rename = "AH/extra/publish/v2")]
    AccountV2,
}

impl ArtifactSignatureScheme {
    /// The scheme's name: the domain its signatures are made in, as the
    /// artifact sidecar and an install record spell it.
    fn label(self) -> &'static str {
        match self {
            Self::LegacyV1 => "AH/extra/publish/v1",
            Self::AccountV2 => "AH/extra/publish/v2",
        }
    }

    /// The scheme named exactly `label`; any other name is unsupported.
    fn from_label(label: &str) -> Option<Self> {
        [Self::LegacyV1, Self::AccountV2]
            .into_iter()
            .find(|scheme| scheme.label() == label)
    }
}

/// Verify a publication signature an install recorded: `signature_hex` under
/// the scheme named `scheme`, by `designation`'s key, over `identity`. A reader
/// of an installed tree calls this with the identity captured from the tree
/// and the key the trust root holds for the recorded account, so a record that
/// anyone able to write the store could have written is believed only when a
/// key it trusts signed exactly those bytes.
pub(crate) fn verify_recorded_signature(
    designation: &PublisherDesignation,
    scheme: &str,
    identity: &VersionIdentity,
    signature_hex: &str,
) -> Result<()> {
    let scheme = ArtifactSignatureScheme::from_label(scheme)
        .ok_or_else(|| anyhow::anyhow!("unsupported signature scheme '{scheme}'"))?;
    let bytes = hex::decode(signature_hex.trim()).context("the recorded signature is not hex")?;
    let signature: [u8; 64] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("the recorded signature must be 64 bytes"))?;
    match scheme {
        ArtifactSignatureScheme::LegacyV1 => designation.verify(identity, &signature),
        ArtifactSignatureScheme::AccountV2 => designation.verify_for_account(identity, &signature),
    }
}

/// Sidecar identity fields are advisory, never the captured-byte authority.
/// In v2 they must agree with that identity; v1 retains its historical lookup
/// behavior. TOML rejects duplicate fields; unknown fields fail closed too.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactSidecar {
    #[serde(default)]
    signature_scheme: ArtifactSignatureScheme,
    publisher_id: String,
    name: String,
    version: String,
    content_hash: String,
}

/// Immutable evidence of signature verification and revocation checking at a
/// particular point in time, bound to the exact captured manifest and payload.
/// It cannot be constructed or deserialized by callers. This is NOT capability
/// approval, nor evidence of *current* authorization after trust-anchor changes.
/// Installation/activation must revalidate current hard checks separately.
/// Only [`Self::authenticated_publisher_id`] distinguishes account-signed v2
/// evidence from a legacy registry-selected label. A shared key can legitimately
/// appear under distinct accounts; v1 must not become account-bound consent.
#[derive(Debug, Clone)]
pub struct VerifiedArtifact {
    snapshot: PayloadSnapshot,
    identity: VersionIdentity,
    publisher: PublisherDesignation,
    signature_scheme: ArtifactSignatureScheme,
    signature: [u8; 64],
    trust: PublisherTrust,
}

impl VerifiedArtifact {
    /// The recomputed identity covered by the verified signature.
    pub fn identity(&self) -> &VersionIdentity {
        &self.identity
    }

    /// The immutable typed manifest belonging to the captured signed bytes.
    pub fn manifest(&self) -> &crate::ExtensionManifest {
        &self.snapshot.extra().manifest
    }

    /// Account selected through the designation that verified.
    /// This accessor alone is NOT evidence that the account was signed. Use
    /// [`Self::authenticated_publisher_id`] for that stronger requirement.
    pub fn publisher_id(&self) -> &str {
        &self.publisher.publisher_id
    }

    /// How the configured trust root classifies the key that verified: the
    /// built-in first-party key, a pinned key, or a key only the registry
    /// offered ([`PublisherTrust::Unpinned`], carrying the decision a person
    /// must make). This is the only trust evidence a verification carries: a
    /// signature that verified against an offered key proves the artifact is
    /// consistent with the registry, nothing more.
    pub fn publisher_trust(&self) -> &PublisherTrust {
        &self.trust
    }

    /// The publication signature that verified, as hex. An install records it
    /// with [`Self::signature_scheme_label`] so a later reader can re-verify
    /// the installed bytes against the trust root instead of believing the
    /// install record ([`crate::provenance::ExtensionProvenance::verified_trust`]).
    pub fn signature_hex(&self) -> String {
        hex::encode(self.signature)
    }

    /// The name of the scheme [`Self::signature_hex`] was made in.
    pub fn signature_scheme_label(&self) -> &'static str {
        self.signature_scheme.label()
    }

    /// Account authenticated by the v2 signature, or `None` for legacy v1.
    /// This point-in-time cryptographic fact is not an authenticated approver,
    /// a capability grant, or evidence that current activation is authorized.
    pub fn authenticated_publisher_id(&self) -> Option<&str> {
        match self.signature_scheme {
            ArtifactSignatureScheme::LegacyV1 => None,
            ArtifactSignatureScheme::AccountV2 => Some(&self.publisher.publisher_id),
        }
    }

    /// Each UI plugin's `ah-plugin.json` id, by its part id (its `path`),
    /// captured from the verified bytes.
    pub fn ui_plugin_ids(&self) -> &std::collections::BTreeMap<String, String> {
        self.snapshot.extra().ui_plugin_ids()
    }

    /// Exact Ed25519 public key (hex) used to verify, retained without rereading
    /// a mutable registry or trusting the artifact's advisory metadata.
    pub fn publisher_key(&self) -> &str {
        &self.publisher.ed25519_public
    }

    /// Derive requests from immutable captured fields and authenticated v2
    /// account/key evidence only. Legacy advisory accounts cannot seed grants.
    /// This is a signed request, NOT owner approval or a runtime launch plan.
    pub fn active_proxy_requests(&self) -> Result<Vec<crate::capability::CapabilityEnvelope>> {
        let account = self.authenticated_publisher_id().ok_or_else(|| {
            anyhow::anyhow!("account-authenticated v2 signature required for capability requests")
        })?;
        self.snapshot
            .extra()
            .active_proxy_inspection()
            .iter()
            .map(|part| {
                let subject = crate::capability::CapabilitySubject::new(
                    &self.identity.name,
                    crate::capability::PartType::ActiveProxy,
                    &part.id,
                    account,
                    self.publisher_key(),
                )?;
                Ok(crate::capability::CapabilityEnvelope::new(
                    subject,
                    part.requests.clone(),
                )?)
            })
            .collect()
    }

    /// The *revision* these signed bytes constitute: the verified content hash.
    ///
    /// Persisted grants bind to this value, so consent given for one revision
    /// can never be inherited by a later publication of the same Extension.
    pub fn revision(&self) -> &str {
        &self.identity.content_hash
    }

    /// Account-authenticated requested envelopes for EVERY capability-bearing
    /// part, not just Active Proxy plugins.
    ///
    /// Like [`Self::active_proxy_requests`] this refuses legacy v1 evidence: an
    /// advisory registry label must never become an account-bound grant subject
    /// (EX18c). The result is a signed *request*, never an approval, a runtime
    /// launch plan, or proof that the host can confine what is asked for.
    pub fn part_envelopes(&self) -> Result<Vec<crate::capability::CapabilityEnvelope>> {
        let account = self.authenticated_publisher_id().ok_or_else(|| {
            anyhow::anyhow!("account-authenticated v2 signature required for capability requests")
        })?;
        crate::part_requests::derive_part_requests(self.snapshot.extra())?
            .into_iter()
            .map(|part| {
                let subject = crate::capability::CapabilitySubject::new(
                    &self.identity.name,
                    part.part_type,
                    &part.part_id,
                    account,
                    self.publisher_key(),
                )?;
                Ok(crate::capability::CapabilityEnvelope::new(
                    subject,
                    part.requests,
                )?)
            })
            .collect()
    }

    /// The complete [`ExtensionRevision`] snapshot these signed bytes constitute.
    ///
    /// This is the *candidate* side of every EX18 update decision: one package
    /// subject, one subject per capability-bearing part, and a payload digest
    /// over everything no part owns. Like [`Self::part_envelopes`] it refuses
    /// legacy v1 evidence, because a snapshot names the publisher account the
    /// decision's continuity check is made against.
    ///
    /// A snapshot is a description, never an authorization: comparing two of
    /// them decides whether an update *may* be applied automatically, and the
    /// install transaction still revalidates everything before it commits.
    pub fn revision_snapshot(&self) -> Result<crate::update_policy::ExtensionRevision> {
        let account = self.authenticated_publisher_id().ok_or_else(|| {
            anyhow::anyhow!("account-authenticated v2 signature required for a revision snapshot")
        })?;
        crate::revision::derive(
            self.snapshot.extra(),
            &self.identity,
            account,
            self.publisher_key(),
            self.snapshot.files(),
            self.snapshot.executables(),
        )
    }

    /// Shared captured audit view; this does not imply an approved grant.
    pub fn info(&self) -> ExtensionInfoData {
        ExtensionInfoData::from_extra(self.snapshot.extra())
    }

    /// Materialize only captured bytes into a caller-owned empty staging
    /// directory. Source and registry changes cannot substitute new bytes.
    /// This does not install, run code, grant capabilities, or renew trust.
    pub fn materialize(&self, destination: &Path) -> Result<()> {
        std::fs::create_dir_all(destination)?;
        self.snapshot.materialize(&open_root(destination)?)
    }
}

/// Compatibility name for the immutable evidence returned by a verified fetch.
pub type VerifiedFetch = VerifiedArtifact;

/// A published Extension enumerated from a registry root for the Marketplace
/// browse/catalog surface: its name, every available version, the publisher id
/// that signed the latest version, and the capability-audit summary (MCP hosts,
/// credential scopes, plugins) parsed from the latest version's manifest. This
/// is the audit surface a reviewer inspects **before** an install; the browse
/// endpoint ([`crate::market::Registry::list_published`]) maps it into the REST
/// contract without re-reading the registry.
#[derive(Debug, Clone)]
pub struct PublishedExtension {
    /// The Extension name (the registry `<root>/<name>` directory).
    pub name: String,
    /// Every published version, sorted ascending (lexical).
    pub versions: Vec<String>,
    /// The highest published version (the one summarized in `info`).
    pub latest_version: String,
    /// The publisher id recorded in the latest version's sidecar (advisory, for
    /// display/audit — verification always re-derives trust from the anchor).
    pub publisher_id: String,
    /// The capability-audit summary parsed from the latest version's manifest.
    pub info: ExtensionInfoData,
}

/// A published artifact's on-disk location + its verified version identity.
#[derive(Debug, Clone)]
pub struct PublishedArtifact {
    /// The version identity `(name, version, content_hash)` that was signed.
    pub identity: VersionIdentity,
    /// The `<root>/<name>/<version>/` directory the artifact was written to.
    pub artifact_dir: PathBuf,
    /// The publisher id recorded for the artifact.
    pub publisher_id: String,
}

/// A filesystem Extensions registry rooted at `root` (an outward Marketplace mirror
/// or a workspace's `.ah/org/extensions/`).
pub struct Registry {
    root: PathBuf,
    /// The trust root verification classifies publisher keys against. `None`
    /// loads this process's configured root ([`TrustRoot::discover`]) at each
    /// verification, so a caller that names only a directory still never
    /// trusts the directory.
    trust_root: Option<TrustRoot>,
}

impl Registry {
    /// A registry rooted at `root`, verified against this process's configured
    /// publisher trust root ([`TrustRoot::discover`]).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            trust_root: None,
        }
    }

    /// A registry rooted at `root`, verified against `trust_root`.
    pub fn with_trust_root(root: impl Into<PathBuf>, trust_root: TrustRoot) -> Self {
        Self {
            root: root.into(),
            trust_root: Some(trust_root),
        }
    }

    /// The registry root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The trust root this registry's artifacts are classified against.
    fn trust_root(&self) -> Result<std::borrow::Cow<'_, TrustRoot>> {
        match &self.trust_root {
            Some(root) => Ok(std::borrow::Cow::Borrowed(root)),
            None => Ok(std::borrow::Cow::Owned(TrustRoot::discover()?)),
        }
    }

    /// The org-internal registry for a workspace: `<repo_root>/.ah/org/extensions`.
    pub fn org_internal(repo_root: &Path) -> Self {
        Self::new(repo_root.join(".ah/org/extensions"))
    }

    /// The artifact directory `<root>/<name>/<version>`.
    fn artifact_dir(&self, name: &str, version: &str) -> PathBuf {
        self.root.join(name).join(version)
    }

    fn publishers_path(&self) -> PathBuf {
        self.root.join(PUBLISHERS_FILE)
    }

    fn load_publishers(&self) -> Result<PublisherRegistry> {
        let bytes =
            open_root(&self.root).and_then(|root| read_file(&root, PUBLISHERS_FILE, 1024 * 1024));
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error)
                if error.chain().any(|cause| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                }) =>
            {
                return Ok(PublisherRegistry::default());
            }
            Err(error) => return Err(error).context("failed to read publisher trust anchor"),
        };
        let registry: PublisherRegistry = toml::from_str(std::str::from_utf8(&bytes)?)
            .with_context(|| format!("failed to parse {}", self.publishers_path().display()))?;
        // Never let duplicate account records turn trust into first-match
        // selection. Distinct accounts may legitimately share a legacy key.
        let mut ids = std::collections::BTreeSet::new();
        for publisher in &registry.publishers {
            ensure!(
                ids.insert(&publisher.publisher_id),
                "duplicate publisher id in trust anchor: {}",
                publisher.publisher_id
            );
        }
        // Nor let two owners of one name turn ownership into first-match.
        let mut names = std::collections::BTreeSet::new();
        for owner in &registry.names {
            ensure!(
                names.insert(&owner.name),
                "duplicate owner of Extension name '{}' in {}",
                owner.name,
                self.publishers_path().display()
            );
        }
        Ok(registry)
    }

    fn save_publishers(&self, registry: &PublisherRegistry) -> Result<()> {
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("failed to create registry root {}", self.root.display()))?;
        let text =
            toml::to_string_pretty(registry).context("failed to serialize publishers.toml")?;
        // Registration holds the registry lock. Atomic replacement ensures a
        // crash cannot expose a truncated trust anchor to concurrent readers.
        let mut staged = tempfile::NamedTempFile::new_in(&self.root).with_context(|| {
            format!(
                "create staged publisher trust anchor in {}",
                self.root.display()
            )
        })?;
        staged
            .write_all(text.as_bytes())
            .context("write staged publisher trust anchor")?;
        staged.as_file().sync_all().context("sync staged publisher trust anchor")?;
        staged
            .persist(self.publishers_path())
            .map_err(|error| error.error)
            .with_context(|| format!("failed to publish {}", self.publishers_path().display()))?;
        Ok(())
    }

    /// Record the publisher's key in the registry's own `publishers.toml` on its
    /// first publish, or confirm it, and bind `name` to that publisher on the
    /// name's first publish, or confirm the binding. Rejects a later publish
    /// that presents a *different* key for an already-recorded id, and a
    /// publish of a name another account or key owns. This runs under the
    /// registry's publisher lock, so of two publishers racing for a new name
    /// only one can own it. The record only lets the registry offer the key to
    /// installers; it confers no trust (an installer trusts the configured
    /// [`TrustRoot`], see the module documentation).
    fn register_publisher(&self, designation: &PublisherDesignation, name: &str) -> Result<()> {
        let _lock = crate::payload::publisher_lock(&open_root(&self.root)?)?;
        let mut registry = self.load_publishers()?;
        registry.validate_designation(designation)?;
        let mut changed = false;
        if registry.get(&designation.publisher_id).is_none() {
            registry.publishers.push(designation.clone());
            changed = true;
        }
        if !self.check_name_owner(&registry, designation, name)? {
            registry.names.push(NameOwner {
                name: name.to_string(),
                publisher_id: designation.publisher_id.clone(),
                ed25519_public: designation.ed25519_public.clone(),
            });
            changed = true;
        }
        if changed {
            self.save_publishers(&registry)?;
        }
        Ok(())
    }

    /// Refuse `designation` publishing `name` when another account or key owns
    /// the name. Returns whether `registry` already records the owner (`false`:
    /// the name is new, or the registry predates name owners and `designation`
    /// published every version it holds, so the caller may bind it). In a
    /// registry from before names were owned, the versions already published
    /// name their publisher, and only that publisher may claim the name.
    fn check_name_owner(
        &self,
        registry: &PublisherRegistry,
        designation: &PublisherDesignation,
        name: &str,
    ) -> Result<bool> {
        if let Some(owner) = registry.owner_of(name) {
            ensure!(
                owner.is(&designation.publisher_id, &designation.ed25519_public),
                "Extension name '{name}' in registry {} belongs to publisher '{}' (key {}); \
                 publisher '{}' (key {}) cannot publish it",
                self.root.display(),
                owner.publisher_id,
                crate::trust_root::key_fingerprint(&owner.ed25519_public)?,
                designation.publisher_id,
                crate::trust_root::key_fingerprint(&designation.ed25519_public)?
            );
            return Ok(true);
        }
        for (version, publisher_id) in self.published_publishers(name)? {
            ensure!(
                publisher_id == designation.publisher_id,
                "Extension name '{name}' in registry {} belongs to publisher '{publisher_id}', \
                 which published version {version}; publisher '{}' cannot publish it",
                self.root.display(),
                designation.publisher_id
            );
        }
        Ok(false)
    }

    /// The publisher each published version of `name` names in its sidecar.
    fn published_publishers(&self, name: &str) -> Result<Vec<(String, String)>> {
        let versions = self.versions(name);
        if versions.is_empty() {
            // Also the case of a registry that does not exist yet.
            return Ok(Vec::new());
        }
        let root = open_root(&self.root)?;
        let mut publishers = Vec::new();
        for version in versions {
            let artifact = child_dir(&child_dir(&root, name)?, &version)?;
            let publisher_id = read_sidecar_publisher(&artifact).ok_or_else(|| {
                anyhow::anyhow!("Extension '{name}@{version}' has no readable publisher sidecar")
            })?;
            publishers.push((version, publisher_id));
        }
        Ok(publishers)
    }

    /// Publish a validated Extension loaded from `src_dir`, signing it with
    /// `publisher` and writing the signed, versioned, content-addressed artifact.
    pub fn publish(
        &self,
        extra: &Extension,
        src_dir: &Path,
        publisher: &PublisherIdentity,
    ) -> Result<PublishedArtifact> {
        // A public Extension has mutable typed fields. Neither that object nor a
        // previously loaded path is authority to sign a different byte tree.
        let snapshot = PayloadSnapshot::capture(src_dir).map_err(|error| {
            // Keep typed payload/policy diagnostics intact while distinguishing
            // raw directory-enumeration errors from later publication I/O.
            if error.is::<std::io::Error>() {
                error.context(format!(
                    "capture Extension publish source {}",
                    src_dir.display()
                ))
            } else {
                error
            }
        })?;
        let captured = snapshot.extra();
        if captured.version_identity() != extra.version_identity()
            || captured.raw_manifest() != extra.raw_manifest()
            || captured.manifest != extra.manifest
        {
            bail!("stale or modified Extension does not match captured publish source");
        }
        let identity = captured.version_identity();
        validate_registry_component(&identity.name)?;
        validate_registry_component(&identity.version)?;
        let offered = self.load_publishers()?;
        offered.validate_designation(&publisher.designation())?;
        // A name another publisher owns is refused before a version is
        // reserved under it, so nobody can squat the owner's version numbers.
        // The binding itself is made (and re-checked) under the publisher
        // lock below.
        self.check_name_owner(&offered, &publisher.designation(), &identity.name)?;
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("create Extension registry root {}", self.root.display()))?;
        let root = open_root(&self.root)?;
        match root.create_dir(&identity.name) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("create Extension name directory {}", identity.name));
            }
        }
        let name_dir = child_dir(&root, &identity.name)?;
        // mkdir is the atomic no-clobber reservation, NOT an exists check.
        // Even identical re-publishes reject. A failed/crashed write leaves an
        // unavailable reserved generation; it cannot overwrite an older one.
        name_dir
            .create_dir(&identity.version)
            .context("immutable Extension version already exists or cannot be reserved")?;
        let destination = child_dir(&name_dir, &identity.version)?;
        self.register_publisher(&publisher.designation(), &identity.name)?;
        let artifact_dir = self.artifact_dir(&identity.name, &identity.version);
        snapshot.materialize(&destination)?;
        let sidecar = ArtifactSidecar {
            signature_scheme: ArtifactSignatureScheme::AccountV2,
            publisher_id: publisher.publisher_id().to_string(),
            name: identity.name.clone(),
            version: identity.version.clone(),
            content_hash: identity.content_hash.clone(),
        };
        write_new(
            &destination,
            PUBLISHER_SIDECAR,
            toml::to_string_pretty(&sidecar)?.as_bytes(),
        )?;
        // Signature is the commit marker: readers never discover a partial
        // reservation as an available version. They still verify it before use.
        write_new(
            &destination,
            SIGNATURE_FILE,
            hex::encode(publisher.sign_for_account(&identity)).as_bytes(),
        )?;

        Ok(PublishedArtifact {
            identity,
            artifact_dir,
            publisher_id: publisher.publisher_id().to_string(),
        })
    }

    /// The versions available for `name`, sorted ascending in release order
    /// (SemVer precedence, [`crate::version_order::sort_versions`]): `10.0.0`
    /// sorts after `9.0.0`, and the last is the highest release.
    pub fn versions(&self, name: &str) -> Vec<String> {
        let mut versions = Vec::new();
        if validate_registry_component(name).is_err() {
            return versions;
        }
        let Ok(directory) = open_root(&self.root).and_then(|root| child_dir(&root, name)) else {
            return versions;
        };
        if let Ok(entries) = directory.entries() {
            for entry in entries.flatten() {
                let Some(version) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if validate_registry_component(&version).is_err() {
                    continue;
                }
                let complete = child_dir(&directory, &version).and_then(|artifact| {
                    // Either manifest spelling (`extension.toml`, or the legacy
                    // `extra.toml` of an artifact published before the rename)
                    // marks a complete version; a version carrying both is not.
                    let manifest = manifest_filename(&artifact)?
                        .ok_or_else(|| anyhow::anyhow!("artifact has no manifest"))?;
                    read_file(&artifact, manifest, 1024 * 1024)?;
                    let signature = read_file(&artifact, SIGNATURE_FILE, 1024)?;
                    let hex = std::str::from_utf8(&signature)?;
                    Ok(hex::decode(hex.trim())?.len() == 64)
                });
                if matches!(complete, Ok(true)) {
                    versions.push(version);
                }
            }
        }
        crate::version_order::sort_versions(&mut versions);
        versions
    }

    /// Enumerate every published Extension in this registry root for the Marketplace
    /// browse/catalog surface. For each `<root>/<name>/` directory that holds at
    /// least one published version, returns the name, all versions, the
    /// publisher id from the latest version's sidecar, and the capability-audit
    /// summary parsed from the latest version's manifest (MCP hosts, credential
    /// scopes, plugins). Directories with no published version (no
    /// `<version>/extension.toml` or legacy `extra.toml`) — including the `publishers.toml` /
    /// `revocations.toml` trust files — are skipped. The result is sorted by
    /// name. A missing/empty registry root yields an empty catalog (not an
    /// error), so a browse of an unpopulated registry succeeds.
    pub fn list_published(&self) -> Result<Vec<PublishedExtension>> {
        let mut published = Vec::new();
        let root = match open_root(&self.root) {
            Ok(root) => root,
            Err(err)
                if err
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(published);
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to read registry root {}", self.root.display())
                });
            }
        };
        for entry in root.entries()?.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let versions = self.versions(&name);
            let Some(latest_version) = versions.last().cloned() else {
                continue;
            };
            let artifact = child_dir(&child_dir(&root, &name)?, &latest_version)?;
            let snapshot = PayloadSnapshot::capture_dir(&artifact).with_context(|| {
                format!("failed to load published Extension '{name}@{latest_version}'")
            })?;
            published.push(PublishedExtension {
                name,
                versions,
                latest_version,
                publisher_id: read_sidecar_publisher(&artifact).unwrap_or_default(),
                info: ExtensionInfoData::from_extra(snapshot.extra()),
            });
        }
        published.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(published)
    }

    /// Alias for `list_published` under the `Extension` terminology.
    pub fn list_published_extensions(&self) -> Result<Vec<PublishedExtension>> {
        self.list_published()
    }

    /// Resolve `version` (or the highest release available when `None`, by
    /// SemVer precedence) for `name`.
    pub fn resolve_version(&self, name: &str, version: Option<&str>) -> Result<String> {
        validate_registry_component(name)?;
        match version {
            Some(v) => {
                validate_registry_component(v)?;
                if self.versions(name).iter().any(|available| available == v) {
                    Ok(v.to_string())
                } else {
                    bail!(
                        "Extension '{name}@{v}' is not published in registry {}",
                        self.root.display()
                    )
                }
            }
            None => self.versions(name).pop().ok_or_else(|| {
                anyhow::anyhow!(
                    "Extension '{name}' is not published in registry {}",
                    self.root.display()
                )
            }),
        }
    }

    /// Fetch `name@version` into `dst_dir` **after** verifying its Ed25519
    /// signature ([`Self::verify`]: the trusted key of a first-party or pinned
    /// account, else the key the registry offers). Recomputes the content
    /// address from the artifact bytes (via [`crate::load_extension`]) and verifies the
    /// signature in its declared scheme, so a tampered payload
    /// or manifest, or a signature from another key, fails. On success
    /// the manifest + payload are copied to `dst_dir` (a ready add-from-file
    /// source); the sidecar/signature metadata are not copied.
    ///
    /// Returns the verified evidence: the [`VersionIdentity`], the publisher
    /// designation whose key verified the signature, and how the configured
    /// trust root classifies that key ([`VerifiedArtifact::publisher_trust`]),
    /// which is what the install path records as provenance.
    pub fn fetch_verified(
        &self,
        name: &str,
        version: &str,
        dst_dir: &Path,
    ) -> Result<VerifiedFetch> {
        let verified = self.verify(name, version)?;
        verified.materialize(dst_dir)?;
        Ok(verified)
    }

    /// Verify a complete captured artifact without materializing or executing
    /// it. Evidence retains the exact designation used at this instant; later
    /// activation must revalidate current trust and revocation policy.
    pub fn verify(&self, name: &str, version: &str) -> Result<VerifiedArtifact> {
        validate_registry_component(name)?;
        validate_registry_component(version)?;
        let root = open_root(&self.root)?;
        let artifact = child_dir(&child_dir(&root, name)?, version)?;

        // Load the sidecar to learn the claimed publisher id (the *key* is taken
        // from the trust anchor, never from the artifact).
        let sidecar_text = String::from_utf8(read_file(&artifact, PUBLISHER_SIDECAR, 64 * 1024)?)
            .with_context(|| {
            format!("artifact '{name}@{version}' is missing its publisher sidecar")
        })?;
        let sidecar: ArtifactSidecar = toml::from_str(&sidecar_text).with_context(|| {
            format!("artifact '{name}@{version}' has a malformed publisher sidecar")
        })?;

        let sig_hex = String::from_utf8(read_file(&artifact, SIGNATURE_FILE, 1024)?)
            .with_context(|| format!("artifact '{name}@{version}' is missing its signature"))?;
        let sig_bytes = hex::decode(sig_hex.trim())
            .with_context(|| format!("artifact '{name}@{version}' has a non-hex signature"))?;
        let signature: [u8; 64] = sig_bytes.as_slice().try_into().map_err(|_| {
            anyhow::anyhow!("artifact '{name}@{version}' signature must be 64 bytes")
        })?;

        // Recompute the identity from the artifact bytes we are about to trust.
        let snapshot = PayloadSnapshot::capture_dir(&artifact)
            .with_context(|| format!("failed to load published artifact '{name}@{version}'"))?;
        let identity = snapshot.extra().version_identity();
        if identity.name != name || identity.version != version {
            bail!(
                "artifact '{name}@{version}' manifest disagrees with its path ({}@{})",
                identity.name,
                identity.version
            );
        }

        // The key comes from the configured trust root when it trusts the
        // claimed account (first-party or pinned): a registry can neither re-key
        // a trusted publisher nor vouch for one. Otherwise the registry's own
        // record only OFFERS a key, which must still verify the signature, and
        // the result is unpinned: a decision for a person, not trust.
        let trust_root = self.trust_root()?;
        let (designation, trust) = match trust_root.designation_for(&sidecar.publisher_id) {
            Some((designation, trust)) => (designation.clone(), trust),
            None => {
                let publishers = self.load_publishers()?;
                let offered = publishers.get(&sidecar.publisher_id).ok_or_else(|| {
                    anyhow::anyhow!(
                        "artifact '{name}@{version}' claims publisher '{}', which no configured \
                         publisher trust root pins and the registry offers no key for ({}; not a \
                         trust anchor)",
                        sidecar.publisher_id,
                        self.publishers_path().display()
                    )
                })?;
                let decision = NeedsTrustDecision::for_designation(offered)?;
                (offered.clone(), PublisherTrust::Unpinned(decision))
            }
        };
        let designation = &designation;
        match sidecar.signature_scheme {
            ArtifactSignatureScheme::LegacyV1 => designation.verify(&identity, &signature)?,
            ArtifactSignatureScheme::AccountV2 => {
                designation.verify_for_account(&identity, &signature)?;
                ensure!(
                    sidecar.name == identity.name
                        && sidecar.version == identity.version
                        && sidecar.content_hash == identity.content_hash,
                    "account-signed artifact sidecar disagrees with captured identity"
                );
            }
        }

        // Name ownership: an artifact under a name this registry gives to
        // another account or key is refused even when its signature verifies.
        if let Some(owner) = self.load_publishers()?.owner_of(name) {
            ensure!(
                owner.is(&sidecar.publisher_id, &designation.ed25519_public),
                "artifact '{name}@{version}' is signed by publisher '{}' (key {}), but registry {} \
                 gives the name '{name}' to publisher '{}' (key {})",
                sidecar.publisher_id,
                crate::trust_root::key_fingerprint(&designation.ed25519_public)?,
                self.root.display(),
                owner.publisher_id,
                crate::trust_root::key_fingerprint(&owner.ed25519_public)?
            );
        }

        // Refuse a revoked artifact even when its signature verifies: a
        // compromised/withdrawn version must not install. Fail closed.
        if let Some(revocation) = self.revocations()?.revocation_for(&identity) {
            bail!(
                "artifact '{name}@{version}' is REVOKED{} and refuses to install",
                revocation.reason.as_ref().map(|r| format!(" ({r})")).unwrap_or_default()
            );
        }

        Ok(VerifiedArtifact {
            snapshot,
            identity,
            publisher: designation.clone(),
            signature_scheme: sidecar.signature_scheme,
            signature,
            trust,
        })
    }

    /// Load the registry's revocation list (`<root>/revocations.toml`).
    pub fn revocations(&self) -> Result<RevocationList> {
        RevocationList::load_from_root(&self.root)
    }

    /// Revoke `name@version` (optionally pinned to `content_hash`) by recording
    /// it in the registry's `revocations.toml`, so a subsequent
    /// [`Registry::fetch_verified`] refuses it. Returns the updated list.
    pub fn revoke(
        &self,
        name: &str,
        version: &str,
        content_hash: Option<String>,
        reason: Option<String>,
    ) -> Result<RevocationList> {
        RevocationList::revoke_and_save(&self.root, name, version, content_hash, reason)
    }
}

/// Read the advisory publisher id from an artifact's `publisher.toml` sidecar,
/// for display in the browse catalog. Returns `None` when the sidecar is
/// missing or malformed — the catalog surfaces an empty publisher rather than
/// failing the whole enumeration (trust is never derived from this value).
fn read_sidecar_publisher(artifact: &cap_std::fs::Dir) -> Option<String> {
    let text = String::from_utf8(read_file(artifact, PUBLISHER_SIDECAR, 64 * 1024).ok()?).ok()?;
    let sidecar: ArtifactSidecar = toml::from_str(&text).ok()?;
    Some(sidecar.publisher_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_extension;

    fn write_fixture(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir.join("skills")).unwrap();
        std::fs::write(
            dir.join("extra.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\n\
                 [[skills]]\npath = \"skills/s.md\"\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("skills/s.md"), "# skill\n").unwrap();
    }

    #[test]
    fn publish_then_fetch_verified_roundtrips() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        write_fixture(&src, "demo");
        let extra = load_extension(&src).unwrap();

        let market = tmp.path().join("market");
        let registry = Registry::new(&market);
        let publisher = PublisherIdentity::generate("acme");
        let artifact = registry.publish(&extra, &src, &publisher).unwrap();
        assert_eq!(artifact.identity.version, "1.0.0");

        // Fetch verifies and stages the payload.
        let dst = tmp.path().join("dst");
        let fetched = registry.fetch_verified("demo", "1.0.0", &dst).unwrap();
        assert_eq!(fetched.identity(), &artifact.identity);
        assert_eq!(fetched.publisher_id(), "acme");
        assert!(dst.join("extra.toml").is_file());
        assert!(dst.join("skills/s.md").is_file());
        // Metadata is not staged into the add-from-file source.
        assert!(!dst.join(SIGNATURE_FILE).exists());
    }

    #[test]
    fn fetch_rejects_tampered_artifact() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        write_fixture(&src, "demo");
        let extra = load_extension(&src).unwrap();
        let registry = Registry::new(tmp.path().join("market"));
        let publisher = PublisherIdentity::generate("acme");
        let artifact = registry.publish(&extra, &src, &publisher).unwrap();

        // Tamper the published payload after signing.
        std::fs::write(artifact.artifact_dir.join("skills/s.md"), "# EVIL\n").unwrap();

        let dst = tmp.path().join("dst");
        let err = registry.fetch_verified("demo", "1.0.0", &dst).unwrap_err();
        assert!(
            err.to_string().contains("signature verification failed"),
            "expected signature failure, got: {err}"
        );
    }

    #[test]
    fn fetch_rejects_wrong_key() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        write_fixture(&src, "demo");
        let extra = load_extension(&src).unwrap();
        let registry = Registry::new(tmp.path().join("market"));
        let publisher = PublisherIdentity::generate("acme");
        registry.publish(&extra, &src, &publisher).unwrap();

        // An attacker re-signs the same identity under their own key and swaps
        // the on-disk signature, but the trust anchor still maps "acme" → the
        // authorized key, so verification fails.
        let attacker = PublisherIdentity::generate("acme");
        let forged = attacker.sign_for_account(&extra.version_identity());
        std::fs::write(
            registry.artifact_dir("demo", "1.0.0").join(SIGNATURE_FILE),
            hex::encode(forged),
        )
        .unwrap();

        let dst = tmp.path().join("dst");
        let err = registry.fetch_verified("demo", "1.0.0", &dst).unwrap_err();
        assert!(
            err.to_string().contains("signature verification failed"),
            "expected wrong-key failure, got: {err}"
        );
    }

    #[test]
    fn fetch_rejects_revoked_artifact() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        write_fixture(&src, "demo");
        let extra = load_extension(&src).unwrap();
        let registry = Registry::new(tmp.path().join("market"));
        let publisher = PublisherIdentity::generate("acme");
        let artifact = registry.publish(&extra, &src, &publisher).unwrap();

        // Before revocation the signed artifact verifies.
        let dst_ok = tmp.path().join("ok");
        registry
            .fetch_verified("demo", "1.0.0", &dst_ok)
            .expect("verifies before revocation");

        // Revoke the exact build and confirm install now fails closed.
        registry
            .revoke(
                "demo",
                "1.0.0",
                Some(artifact.identity.content_hash.clone()),
                Some("compromised".into()),
            )
            .unwrap();
        let dst = tmp.path().join("dst");
        let err = registry.fetch_verified("demo", "1.0.0", &dst).unwrap_err();
        assert!(
            err.to_string().contains("REVOKED") && err.to_string().contains("compromised"),
            "expected a revocation refusal, got: {err}"
        );
    }

    /// Write a fixture Extension whose manifest declares an MCP host + a credential
    /// with capability scopes + a plugin, so the browse catalog's audit summary
    /// has something to surface.
    fn write_privileged_fixture(dir: &Path, name: &str, version: &str) {
        std::fs::create_dir_all(dir.join("skills")).unwrap();
        std::fs::write(
            dir.join("extra.toml"),
            format!(
                "name = \"{name}\"\nversion = \"{version}\"\ndescription = \"design bridge\"\n\n\
                 [[skills]]\npath = \"skills/s.md\"\n\n\
                 [[mcp_servers]]\nname = \"figma\"\ntype = \"http\"\nurl = \"https://mcp.figma.com\"\n\n\
                 [[credentials]]\nname = \"figma-key\"\nkind = \"api_key\"\nscopes = [\"figma:read\"]\ninject_as = {{ env = \"FIGMA_API_KEY\" }}\n\n\
                 [[plugins]]\nname = \"figma-plugin\"\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("skills/s.md"), "# skill\n").unwrap();
    }

    #[test]
    fn list_published_enumerates_names_versions_publisher_and_capabilities() {
        let tmp = tempfile::tempdir().unwrap();
        let market = tmp.path().join("market");
        let registry = Registry::new(&market);
        let publisher = PublisherIdentity::generate("metacraft");

        // Publish two versions of a privileged Extension + a second plain Extension.
        for version in ["1.0.0", "1.2.0"] {
            let src = tmp.path().join(format!("figma-{version}"));
            write_privileged_fixture(&src, "figma-wireframing", version);
            registry.publish(&load_extension(&src).unwrap(), &src, &publisher).unwrap();
        }
        let plain = tmp.path().join("plain-src");
        write_fixture(&plain, "spec-review");
        registry.publish(&load_extension(&plain).unwrap(), &plain, &publisher).unwrap();

        let catalog = registry.list_published().unwrap();
        // Sorted by name; only the two published Extensions (not publishers.toml).
        assert_eq!(catalog.len(), 2, "catalog: {catalog:?}");
        assert_eq!(catalog[0].name, "figma-wireframing");
        assert_eq!(catalog[1].name, "spec-review");

        let figma = &catalog[0];
        assert_eq!(
            figma.versions,
            vec!["1.0.0".to_string(), "1.2.0".to_string()]
        );
        assert_eq!(figma.latest_version, "1.2.0");
        assert_eq!(figma.publisher_id, "metacraft");
        // The audit summary comes from the LATEST manifest.
        assert_eq!(figma.info.version, "1.2.0");
        assert!(
            figma.info.privileged,
            "figma declares MCP + credential + plugin"
        );
        assert_eq!(figma.info.mcp_servers.len(), 1);
        assert_eq!(
            figma.info.mcp_servers[0].url.as_deref(),
            Some("https://mcp.figma.com")
        );
        assert_eq!(figma.info.credentials.len(), 1);
        assert_eq!(
            figma.info.credentials[0].scopes,
            vec!["figma:read".to_string()]
        );
        assert_eq!(figma.info.plugins, vec!["figma-plugin".to_string()]);

        // The plain Extension surfaces no privileged capabilities.
        assert!(!catalog[1].info.privileged);
        assert!(catalog[1].info.mcp_servers.is_empty());
    }

    #[test]
    fn list_published_on_empty_registry_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let registry = Registry::new(tmp.path().join("nonexistent-market"));
        assert!(registry.list_published().unwrap().is_empty());
    }

    #[test]
    fn republish_with_different_key_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        write_fixture(&src, "demo");
        let extra = load_extension(&src).unwrap();
        let registry = Registry::new(tmp.path().join("market"));
        registry.publish(&extra, &src, &PublisherIdentity::generate("acme")).unwrap();
        // A second identity with the same id but a different key is rejected.
        let err = registry
            .publish(&extra, &src, &PublisherIdentity::generate("acme"))
            .unwrap_err();
        assert!(err.to_string().contains("different key"), "got: {err}");
    }
}
