// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extras Marketplace registry: signed, versioned, content-addressed
//! publishing and the fetch→verify half of install
//! (`specs/Public/Extras.md` §"Extras Marketplace").
//!
//! A *registry* is a filesystem root (an outward Marketplace mirror, or a
//! workspace's org-internal `.ah/org/extras/` set) laid out as:
//!
//! ```text
//! <root>/
//! ├── publishers.toml                 # trust anchor: publisher id → ed25519 key
//! └── <name>/<version>/
//!     ├── extra.toml                  # the manifest (copied verbatim)
//!     ├── <payload…>                  # referenced skill files (copied verbatim)
//!     ├── publisher.toml              # { publisher_id, name, version, content_hash }
//!     └── extra.sig                   # hex ed25519 sig over (name, version, content_hash)
//! ```
//!
//! **Signing.** The publisher signs the Extra's [`VersionIdentity`] tuple
//! `(name, version, content_hash)` with their Ed25519 key under the
//! `AH/extra/publish/v1` domain (see [`ah_vault_crypto::sign`]). The content
//! hash is the blake3 address [`crate::load_extra`] already computes over the
//! manifest + payload, so the signature binds to the exact bytes an installer
//! will materialize.
//!
//! **Trust.** `publishers.toml` is the trust anchor, mirroring the vault's
//! `RefresherDesignation` model: verification trusts the *authorized* publisher
//! key recorded there, never a key an artifact merely claims. The registry
//! establishes a publisher's key on first publish (trust-on-first-use) and
//! rejects a later publish that presents a different key for the same id.
//!
//! **Install reduces to add-from-file.** [`Registry::fetch_verified`] fetches an
//! artifact into a caller-supplied directory *after* verifying its signature;
//! the caller then feeds that directory to the same add-from-file primitive
//! ([`crate::load_extra`]) EX4/EX5 integration-test. There is no separate
//! download-and-apply path.

use std::path::{Path, PathBuf};

use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::manage::ExtraInfoData;
use crate::revocation::RevocationList;
use crate::schema::VersionIdentity;
use crate::{Extra, load_extra};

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
    pub fn load_or_create(dir: &Path, publisher_id: impl Into<String>) -> Result<Self> {
        let publisher_id = publisher_id.into();
        let seed_path = dir.join("publisher.seed");
        if seed_path.is_file() {
            let bytes = std::fs::read(&seed_path)
                .with_context(|| format!("failed to read {}", seed_path.display()))?;
            let seed: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                anyhow::anyhow!("publisher seed at {} is malformed", seed_path.display())
            })?;
            Ok(Self::from_seed(publisher_id, seed))
        } else {
            let identity = Self::generate(publisher_id);
            std::fs::create_dir_all(dir)
                .with_context(|| format!("failed to create {}", dir.display()))?;
            std::fs::write(&seed_path, identity.seed())
                .with_context(|| format!("failed to write {}", seed_path.display()))?;
            Ok(identity)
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

    /// Sign an Extra version identity `(name, version, content_hash)`.
    pub fn sign(&self, identity: &VersionIdentity) -> [u8; 64] {
        self.signer
            .sign_extra(&identity.name, &identity.version, &identity.content_hash)
    }
}

/// A **publisher designation**: the id permitted to publish, bound to its
/// published Ed25519 public key. This is the trust anchor an installer verifies
/// against — a signature from any other key fails, even if an artifact claims
/// the right id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherDesignation {
    /// The publisher's stable id.
    pub publisher_id: String,
    /// The publisher's Ed25519 public key, hex-encoded (32 bytes → 64 hex chars).
    pub ed25519_public: String,
}

impl PublisherDesignation {
    /// The [`ProvenanceVerifier`] for this designation's public key.
    fn verifier(&self) -> Result<ProvenanceVerifier> {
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

    /// Verify a signature over `identity` against this designation's key.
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
}

/// The trust anchor at a registry root: the set of authorized publisher
/// designations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PublisherRegistry {
    #[serde(default)]
    publishers: Vec<PublisherDesignation>,
}

impl PublisherRegistry {
    fn get(&self, publisher_id: &str) -> Option<&PublisherDesignation> {
        self.publishers.iter().find(|p| p.publisher_id == publisher_id)
    }
}

/// The per-artifact publisher metadata sidecar. `content_hash` is advisory (for
/// display/audit); verification always **recomputes** the hash from the fetched
/// bytes rather than trusting this field.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ArtifactSidecar {
    publisher_id: String,
    name: String,
    version: String,
    content_hash: String,
}

/// The result of a verified Marketplace fetch: the recomputed, signature-checked
/// [`VersionIdentity`] plus the **trust-anchored publisher id** whose Ed25519 key
/// verified the artifact. The install path records the publisher id in the
/// on-disk store's provenance sidecar (D3) so the launch trust tier can
/// distinguish a known-publisher install from an unsigned one.
#[derive(Debug, Clone)]
pub struct VerifiedFetch {
    /// The version identity recomputed from the fetched bytes and verified
    /// against the trust anchor.
    pub identity: VersionIdentity,
    /// The publisher id from the registry trust anchor whose key verified the
    /// signature over `identity`.
    pub publisher_id: String,
}

/// A published Extra enumerated from a registry root for the Marketplace
/// browse/catalog surface: its name, every available version, the publisher id
/// that signed the latest version, and the capability-audit summary (MCP hosts,
/// credential scopes, plugins) parsed from the latest version's manifest. This
/// is the audit surface a reviewer inspects **before** an install; the browse
/// endpoint ([`crate::market::Registry::list_published`]) maps it into the REST
/// contract without re-reading the registry.
#[derive(Debug, Clone)]
pub struct PublishedExtra {
    /// The Extra name (the registry `<root>/<name>` directory).
    pub name: String,
    /// Every published version, sorted ascending (lexical).
    pub versions: Vec<String>,
    /// The highest published version (the one summarized in `info`).
    pub latest_version: String,
    /// The publisher id recorded in the latest version's sidecar (advisory, for
    /// display/audit — verification always re-derives trust from the anchor).
    pub publisher_id: String,
    /// The capability-audit summary parsed from the latest version's manifest.
    pub info: ExtraInfoData,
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

/// A filesystem Extras registry rooted at `root` (an outward Marketplace mirror
/// or a workspace's `.ah/org/extras/`).
pub struct Registry {
    root: PathBuf,
}

impl Registry {
    /// A registry rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The org-internal registry for a workspace: `<repo_root>/.ah/org/extras`.
    pub fn org_internal(repo_root: &Path) -> Self {
        Self::new(repo_root.join(".ah/org/extras"))
    }

    /// The artifact directory `<root>/<name>/<version>`.
    fn artifact_dir(&self, name: &str, version: &str) -> PathBuf {
        self.root.join(name).join(version)
    }

    fn publishers_path(&self) -> PathBuf {
        self.root.join(PUBLISHERS_FILE)
    }

    fn load_publishers(&self) -> Result<PublisherRegistry> {
        let path = self.publishers_path();
        if !path.is_file() {
            return Ok(PublisherRegistry::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("failed to parse {}", path.display()))
    }

    fn save_publishers(&self, registry: &PublisherRegistry) -> Result<()> {
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("failed to create registry root {}", self.root.display()))?;
        let text =
            toml::to_string_pretty(registry).context("failed to serialize publishers.toml")?;
        std::fs::write(self.publishers_path(), text)
            .with_context(|| format!("failed to write {}", self.publishers_path().display()))
    }

    /// Establish (trust-on-first-use) or confirm the publisher's key in the
    /// trust anchor. Rejects a later publish that presents a *different* key for
    /// an already-recorded id.
    fn register_publisher(&self, designation: &PublisherDesignation) -> Result<()> {
        let mut registry = self.load_publishers()?;
        match registry.get(&designation.publisher_id) {
            Some(existing) if existing.ed25519_public != designation.ed25519_public => {
                bail!(
                    "publisher '{}' is already registered with a different key; refusing to \
                     re-key the trust anchor",
                    designation.publisher_id
                );
            }
            Some(_) => Ok(()),
            None => {
                registry.publishers.push(designation.clone());
                self.save_publishers(&registry)
            }
        }
    }

    /// Publish a validated Extra loaded from `src_dir`, signing it with
    /// `publisher` and writing the signed, versioned, content-addressed artifact.
    pub fn publish(
        &self,
        extra: &Extra,
        src_dir: &Path,
        publisher: &PublisherIdentity,
    ) -> Result<PublishedArtifact> {
        let identity = extra.version_identity();
        self.register_publisher(&publisher.designation())?;

        let artifact_dir = self.artifact_dir(&identity.name, &identity.version);
        if artifact_dir.exists() {
            std::fs::remove_dir_all(&artifact_dir).with_context(|| {
                format!(
                    "failed to clear existing artifact {}",
                    artifact_dir.display()
                )
            })?;
        }
        // Copy the manifest + payload verbatim (the sidecar/signature files are
        // ignored by load_extra, so they do not perturb the content address).
        copy_tree(src_dir, &artifact_dir)?;

        let signature = publisher.sign(&identity);
        std::fs::write(artifact_dir.join(SIGNATURE_FILE), hex::encode(signature))
            .with_context(|| format!("failed to write signature in {}", artifact_dir.display()))?;

        let sidecar = ArtifactSidecar {
            publisher_id: publisher.publisher_id().to_string(),
            name: identity.name.clone(),
            version: identity.version.clone(),
            content_hash: identity.content_hash.clone(),
        };
        std::fs::write(
            artifact_dir.join(PUBLISHER_SIDECAR),
            toml::to_string_pretty(&sidecar).context("failed to serialize publisher sidecar")?,
        )
        .with_context(|| {
            format!(
                "failed to write publisher sidecar in {}",
                artifact_dir.display()
            )
        })?;

        Ok(PublishedArtifact {
            identity,
            artifact_dir,
            publisher_id: publisher.publisher_id().to_string(),
        })
    }

    /// The versions available for `name`, sorted ascending (lexical).
    pub fn versions(&self, name: &str) -> Vec<String> {
        let mut versions = Vec::new();
        if let Ok(entries) = std::fs::read_dir(self.root.join(name)) {
            for entry in entries.flatten() {
                if entry.path().join("extra.toml").is_file() {
                    if let Some(v) = entry.file_name().to_str() {
                        versions.push(v.to_string());
                    }
                }
            }
        }
        versions.sort();
        versions
    }

    /// Enumerate every published Extra in this registry root for the Marketplace
    /// browse/catalog surface. For each `<root>/<name>/` directory that holds at
    /// least one published version, returns the name, all versions, the
    /// publisher id from the latest version's sidecar, and the capability-audit
    /// summary parsed from the latest version's manifest (MCP hosts, credential
    /// scopes, plugins). Directories with no published version (no
    /// `<version>/extra.toml`) — including the `publishers.toml` /
    /// `revocations.toml` trust files — are skipped. The result is sorted by
    /// name. A missing/empty registry root yields an empty catalog (not an
    /// error), so a browse of an unpopulated registry succeeds.
    pub fn list_published(&self) -> Result<Vec<PublishedExtra>> {
        let mut published = Vec::new();
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(published),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to read registry root {}", self.root.display())
                });
            }
        };
        for entry in entries.flatten() {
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
            let artifact_dir = self.artifact_dir(&name, &latest_version);
            let extra = load_extra(&artifact_dir).with_context(|| {
                format!("failed to load published Extra '{name}@{latest_version}'")
            })?;
            published.push(PublishedExtra {
                name,
                versions,
                latest_version,
                publisher_id: read_sidecar_publisher(&artifact_dir).unwrap_or_default(),
                info: ExtraInfoData::from_extra(&extra),
            });
        }
        published.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(published)
    }

    /// Resolve `version` (or the highest available when `None`) for `name`.
    pub fn resolve_version(&self, name: &str, version: Option<&str>) -> Result<String> {
        match version {
            Some(v) => {
                if self.artifact_dir(name, v).join("extra.toml").is_file() {
                    Ok(v.to_string())
                } else {
                    bail!(
                        "Extra '{name}@{v}' is not published in registry {}",
                        self.root.display()
                    )
                }
            }
            None => self.versions(name).pop().ok_or_else(|| {
                anyhow::anyhow!(
                    "Extra '{name}' is not published in registry {}",
                    self.root.display()
                )
            }),
        }
    }

    /// Fetch `name@version` into `dst_dir` **after** verifying its Ed25519
    /// signature against the registry's trust anchor. Recomputes the content
    /// address from the artifact bytes (via [`load_extra`]) and verifies the
    /// signature over `(name, version, recomputed_hash)`, so a tampered payload
    /// or manifest, or a signature from a non-authorized key, fails. On success
    /// the manifest + payload are copied to `dst_dir` (a ready add-from-file
    /// source); the sidecar/signature metadata are not copied.
    ///
    /// Returns the verified [`VersionIdentity`] together with the trust-anchored
    /// publisher id (the id whose authorized key verified the signature), so the
    /// install path can record known-publisher provenance in the local store.
    pub fn fetch_verified(
        &self,
        name: &str,
        version: &str,
        dst_dir: &Path,
    ) -> Result<VerifiedFetch> {
        let artifact_dir = self.artifact_dir(name, version);
        if !artifact_dir.join("extra.toml").is_file() {
            bail!(
                "Extra '{name}@{version}' is not published in registry {}",
                self.root.display()
            );
        }

        // Load the sidecar to learn the claimed publisher id (the *key* is taken
        // from the trust anchor, never from the artifact).
        let sidecar_text = std::fs::read_to_string(artifact_dir.join(PUBLISHER_SIDECAR))
            .with_context(|| {
                format!("artifact '{name}@{version}' is missing its publisher sidecar")
            })?;
        let sidecar: ArtifactSidecar = toml::from_str(&sidecar_text).with_context(|| {
            format!("artifact '{name}@{version}' has a malformed publisher sidecar")
        })?;

        let sig_hex = std::fs::read_to_string(artifact_dir.join(SIGNATURE_FILE))
            .with_context(|| format!("artifact '{name}@{version}' is missing its signature"))?;
        let sig_bytes = hex::decode(sig_hex.trim())
            .with_context(|| format!("artifact '{name}@{version}' has a non-hex signature"))?;
        let signature: [u8; 64] = sig_bytes.as_slice().try_into().map_err(|_| {
            anyhow::anyhow!("artifact '{name}@{version}' signature must be 64 bytes")
        })?;

        // Recompute the identity from the artifact bytes we are about to trust.
        let extra = load_extra(&artifact_dir)
            .with_context(|| format!("failed to load published artifact '{name}@{version}'"))?;
        let identity = extra.version_identity();
        if identity.name != name || identity.version != version {
            bail!(
                "artifact '{name}@{version}' manifest disagrees with its path ({}@{})",
                identity.name,
                identity.version
            );
        }

        // Verify against the AUTHORIZED publisher key from the trust anchor.
        let publishers = self.load_publishers()?;
        let designation = publishers.get(&sidecar.publisher_id).ok_or_else(|| {
            anyhow::anyhow!(
                "artifact '{name}@{version}' claims publisher '{}', which is not in the registry \
                 trust anchor ({})",
                sidecar.publisher_id,
                self.publishers_path().display()
            )
        })?;
        designation.verify(&identity, &signature)?;

        // Refuse a revoked artifact even when its signature verifies: a
        // compromised/withdrawn version must not install. Fail closed.
        if let Some(revocation) = self.revocations()?.revocation_for(&identity) {
            bail!(
                "artifact '{name}@{version}' is REVOKED{} and refuses to install",
                revocation.reason.as_ref().map(|r| format!(" ({r})")).unwrap_or_default()
            );
        }

        // Verified: stage the manifest + payload (only) into dst_dir.
        copy_extra_payload(&extra, &artifact_dir, dst_dir)?;
        Ok(VerifiedFetch {
            identity,
            publisher_id: sidecar.publisher_id,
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
fn read_sidecar_publisher(artifact_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(artifact_dir.join(PUBLISHER_SIDECAR)).ok()?;
    let sidecar: ArtifactSidecar = toml::from_str(&text).ok()?;
    Some(sidecar.publisher_id)
}

/// Recursively copy a directory tree.
fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("failed to create {}", dst.display()))?;
    for entry in
        std::fs::read_dir(src).with_context(|| format!("failed to read {}", src.display()))?
    {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).with_context(|| {
                format!("failed to copy {} -> {}", from.display(), to.display())
            })?;
        }
    }
    Ok(())
}

/// Copy an Extra's manifest + declared payload files (only) from `src_dir` into
/// `dst_dir`, preserving payload subdirectories. Registry metadata files
/// (`publisher.toml`, `extra.sig`) are intentionally not copied.
fn copy_extra_payload(extra: &Extra, src_dir: &Path, dst_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dst_dir)
        .with_context(|| format!("failed to create {}", dst_dir.display()))?;
    std::fs::copy(src_dir.join("extra.toml"), dst_dir.join("extra.toml"))
        .with_context(|| format!("failed to copy extra.toml into {}", dst_dir.display()))?;
    for skill in &extra.manifest.skills {
        let from = src_dir.join(&skill.path);
        let to = dst_dir.join(&skill.path);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        std::fs::copy(&from, &to)
            .with_context(|| format!("failed to copy payload {}", skill.path))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let extra = load_extra(&src).unwrap();

        let market = tmp.path().join("market");
        let registry = Registry::new(&market);
        let publisher = PublisherIdentity::generate("acme");
        let artifact = registry.publish(&extra, &src, &publisher).unwrap();
        assert_eq!(artifact.identity.version, "1.0.0");

        // Fetch verifies and stages the payload.
        let dst = tmp.path().join("dst");
        let fetched = registry.fetch_verified("demo", "1.0.0", &dst).unwrap();
        assert_eq!(fetched.identity, artifact.identity);
        assert_eq!(fetched.publisher_id, "acme");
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
        let extra = load_extra(&src).unwrap();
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
        let extra = load_extra(&src).unwrap();
        let registry = Registry::new(tmp.path().join("market"));
        let publisher = PublisherIdentity::generate("acme");
        registry.publish(&extra, &src, &publisher).unwrap();

        // An attacker re-signs the same identity under their own key and swaps
        // the on-disk signature, but the trust anchor still maps "acme" → the
        // authorized key, so verification fails.
        let attacker = PublisherIdentity::generate("acme");
        let forged = attacker.sign(&extra.version_identity());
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
        let extra = load_extra(&src).unwrap();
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

    /// Write a fixture Extra whose manifest declares an MCP host + a credential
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

        // Publish two versions of a privileged Extra + a second plain Extra.
        for version in ["1.0.0", "1.2.0"] {
            let src = tmp.path().join(format!("figma-{version}"));
            write_privileged_fixture(&src, "figma-wireframing", version);
            registry.publish(&load_extra(&src).unwrap(), &src, &publisher).unwrap();
        }
        let plain = tmp.path().join("plain-src");
        write_fixture(&plain, "spec-review");
        registry.publish(&load_extra(&plain).unwrap(), &plain, &publisher).unwrap();

        let catalog = registry.list_published().unwrap();
        // Sorted by name; only the two published Extras (not publishers.toml).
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

        // The plain Extra surfaces no privileged capabilities.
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
        let extra = load_extra(&src).unwrap();
        let registry = Registry::new(tmp.path().join("market"));
        registry.publish(&extra, &src, &PublisherIdentity::generate("acme")).unwrap();
        // A second identity with the same id but a different key is rejected.
        let err = registry
            .publish(&extra, &src, &PublisherIdentity::generate("acme"))
            .unwrap_err();
        assert!(err.to_string().contains("different key"), "got: {err}");
    }
}
