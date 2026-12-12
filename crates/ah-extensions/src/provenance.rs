// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Publisher-provenance sidecar recorded per installed Extension in the on-disk
//! store (D3 of the Extensions initiative).
//!
//! At install time [`crate::manage`] records, next to each Extension's source tree
//! (`$AH_HOME/extras/<name>/extra.toml`), a `.provenance.toml` sidecar that
//! captures **how the Extension entered the store** and **how the configured
//! publisher trust root classified the key that signed it**
//! ([`crate::trust_root`]): the built-in first-party key, a key an operator
//! pinned, or a key only the registry offered. The launch trust tier
//! ([`crate::store`] consumers in `ah-cli`) and the site-pack gate
//! ([`crate::site_pack`]) read this sidecar — a signal the introducing config
//! scope alone cannot carry (a user can add an unsigned Extension at the
//! trusted user scope).
//!
//! Only [`ExtensionProvenance::is_first_party`] keeps an Extension first-party,
//! and only [`ExtensionProvenance::is_trusted_publisher_under`] makes a site
//! pack count as signed. A sidecar written before the configured trust root
//! existed says `known-publisher`, which meant "verified against the
//! registry's own `publishers.toml`"; that vouched for nothing, so such a
//! record is neither (re-install from a pinned publisher to restore it).
//!
//! The sidecar is inert to everything else: it is not `extra.toml`, and
//! [`crate::load_extension`] folds only the manifest + declared payload files into
//! the content address, so a `.provenance.toml` never perturbs an Extension's
//! version identity, and the store's `extra_dir` / `installed_extensions` scans key
//! off `extra.toml` and ignore it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::trust_root::{BUILTIN_FIRST_PARTY, PublisherTrust, TrustRoot};

/// Basename of the per-installed-Extension provenance sidecar in the store, written
/// alongside `extra.toml` under `$AH_HOME/extras/<name>/`.
pub const PROVENANCE_SIDECAR: &str = ".provenance.toml";

/// How an installed Extension entered the local store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallSource {
    /// Fetched from a Marketplace registry and Ed25519-verified before it
    /// landed in the store ([`crate::market::Registry::fetch_verified`]); the
    /// [`TrustClass`] says whether a trusted key verified it.
    Marketplace,
    /// Fetched + verified from an org-internal `.ah/org/extensions` registry.
    /// Reserved: the current install path drives both outward-Marketplace and
    /// org-internal registries through the same `--marketplace` verified fetch
    /// and records [`InstallSource::Marketplace`]; this variant is the on-disk
    /// slot for a future install path that distinguishes the two.
    OrgInternal,
    /// Added from a local `--from` directory (an UNSIGNED source: no
    /// trust-anchored signature vouches for the bytes).
    LocalFile,
}

/// How the configured publisher trust root ([`crate::trust_root`]) classified
/// the key that signed an installed Extension's source. The launch trust tier
/// raises suspicion on anything that is not [`TrustClass::FirstParty`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrustClass {
    /// LEGACY (`known-publisher`): written before the configured trust root
    /// existed, when a signature verified against the registry's own
    /// `publishers.toml`. That file is whatever the registry's owner wrote, so
    /// this class vouches for nothing: it is neither first-party nor trusted.
    KnownPublisher,
    /// No signature: a local `--from` install (or a hand-placed tree). Its
    /// declared capabilities are not vouched for by a publisher key.
    Unsigned,
    /// Signed by the built-in first-party key ([`BUILTIN_FIRST_PARTY`]).
    FirstParty,
    /// Signed by a key an operator pinned in the configured trust root.
    PinnedPublisher,
    /// Signed by a key only the registry offered, installed without a person
    /// pinning it (an `unsigned = "warn" | "allow"` trust policy). Treated
    /// like an unsigned source: the launcher asks before it runs with
    /// first-party trust, and its site packs need a person's approval.
    UnpinnedPublisher,
}

/// The publisher-provenance record persisted per installed Extension (the
/// `.provenance.toml` sidecar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionProvenance {
    /// How the Extension entered the store.
    pub source: InstallSource,
    /// The trust classification of that source.
    pub trust: TrustClass,
    /// The publisher id whose key verified the signature. Present for a
    /// signature-verified install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_id: Option<String>,
    /// The Ed25519 public key (hex) that verified the signature, so a later
    /// install can tell a change of publisher key from an update, and the
    /// first-party test can compare it with the built-in key. Absent for an
    /// unsigned install and for a sidecar an earlier version wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_key: Option<String>,
    /// The verified `name@version+blake3:<hex>` version identity, recorded for
    /// audit/display. Present for a signature-verified install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_identity: Option<String>,
    /// The local directory a [`InstallSource::LocalFile`] install was added
    /// from, absolute and symlink-resolved: for an agent-written site pack,
    /// the workspace that wrote it. The site-pack health check
    /// (`ah browser real-sites`, SITE-AREQ5 in `specs/Extensions.md`) sends a
    /// broken pack's repair task there. Absent for a Marketplace install and
    /// for a sidecar an earlier version wrote; it only says where the bytes
    /// came from and grants nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<PathBuf>,
    /// The publication signature that verified at install (hex), so a reader
    /// can check the installed bytes against it instead of believing this
    /// record ([`Self::verified_trust`]). Absent for an unsigned install and
    /// for a sidecar an earlier version wrote: such a record vouches for
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// The scheme [`Self::signature`] was made in (`AH/extra/publish/v1` or
    /// `AH/extra/publish/v2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_scheme: Option<String>,
}

impl ExtensionProvenance {
    /// LEGACY constructor: a [`TrustClass::KnownPublisher`] record, as an
    /// install before the configured trust root wrote it. Such a record is
    /// neither first-party nor trusted; installs record
    /// [`Self::from_verified`] instead.
    pub fn known_publisher(
        source: InstallSource,
        publisher_id: impl Into<String>,
        version_identity: impl Into<String>,
    ) -> Self {
        Self {
            source,
            trust: TrustClass::KnownPublisher,
            publisher_id: Some(publisher_id.into()),
            publisher_key: None,
            version_identity: Some(version_identity.into()),
            source_dir: None,
            signature: None,
            signature_scheme: None,
        }
    }

    /// The provenance of a signature-verified install of `artifact`: the
    /// publisher account and key that verified, the exact version identity,
    /// and how the configured trust root classified the key.
    pub fn from_verified(
        source: InstallSource,
        artifact: &crate::market::VerifiedArtifact,
    ) -> Self {
        let trust = match artifact.publisher_trust() {
            PublisherTrust::FirstParty => TrustClass::FirstParty,
            PublisherTrust::Pinned(_) => TrustClass::PinnedPublisher,
            PublisherTrust::Unpinned(_) => TrustClass::UnpinnedPublisher,
        };
        Self {
            source,
            trust,
            publisher_id: Some(artifact.publisher_id().to_string()),
            publisher_key: Some(artifact.publisher_key().to_ascii_lowercase()),
            version_identity: Some(artifact.identity().to_string()),
            source_dir: None,
            signature: Some(artifact.signature_hex()),
            signature_scheme: Some(artifact.signature_scheme_label().to_string()),
        }
    }

    /// An unsigned local (`--from`) install: no trust-anchored signature vouches
    /// for the bytes.
    pub fn local_unsigned() -> Self {
        Self {
            source: InstallSource::LocalFile,
            trust: TrustClass::Unsigned,
            publisher_id: None,
            publisher_key: None,
            version_identity: None,
            source_dir: None,
            signature: None,
            signature_scheme: None,
        }
    }

    /// [`Self::local_unsigned`], recording the directory it was added from
    /// ([`Self::source_dir`]), made absolute and symlink-resolved when it
    /// exists.
    pub fn local_unsigned_from(dir: &Path) -> Self {
        let dir = dir
            .canonicalize()
            .or_else(|_| std::path::absolute(dir))
            .unwrap_or_else(|_| dir.to_path_buf());
        Self {
            source_dir: Some(dir),
            ..Self::local_unsigned()
        }
    }

    /// Whether the launch trust tier may treat this install as first-party:
    /// exactly [`Self::is_first_party`].
    ///
    /// The name predates the configured trust root, when any signature that
    /// verified against a registry's own `publishers.toml` counted; that
    /// vouched for nothing, so a key a registry offered, a key an operator
    /// pinned and a legacy `known-publisher` record all answer `false` here.
    pub fn is_known_publisher(&self) -> bool {
        self.is_first_party()
    }

    /// Whether the built-in first-party key ([`BUILTIN_FIRST_PARTY`]) signed
    /// this install: the only record that keeps a trusted-scope Extension
    /// first-party at launch.
    pub fn is_first_party(&self) -> bool {
        let builtin = BUILTIN_FIRST_PARTY.map(|builtin| builtin.designation());
        self.is_first_party_for(builtin.as_ref())
    }

    /// [`Self::is_first_party`] against `root`'s first-party key.
    pub fn is_first_party_under(&self, root: &TrustRoot) -> bool {
        self.is_first_party_for(root.first_party())
    }

    fn is_first_party_for(
        &self,
        first_party: Option<&crate::market::PublisherDesignation>,
    ) -> bool {
        // The class alone is not enough: the recorded account and key must be
        // the first-party designation's. This still reads only the record, and
        // whoever can write the store can write the first-party account and
        // its (public) key into it: a trust decision about installed bytes
        // takes [`Self::verified_trust`], which checks the recorded signature.
        self.trust == TrustClass::FirstParty
            && first_party.is_some_and(|first_party| {
                self.publisher_id.as_deref() == Some(first_party.publisher_id.as_str())
                    && self
                        .publisher_key
                        .as_deref()
                        .is_some_and(|key| key.eq_ignore_ascii_case(&first_party.ed25519_public))
            })
    }

    /// Whether this RECORD names a key `root` trusts *now*: the first-party
    /// key, or a pinned key `root` still pins for the recorded account.
    /// Re-checked against the current root, so un-pinning a publisher
    /// withdraws the trust its earlier installs carried. It believes the
    /// record as written, so it is a precondition, never the decision: decide
    /// with [`Self::verified_trust`].
    pub fn is_trusted_publisher_under(&self, root: &TrustRoot) -> bool {
        match self.trust {
            TrustClass::FirstParty => self.is_first_party_under(root),
            TrustClass::PinnedPublisher => match (&self.publisher_id, &self.publisher_key) {
                (Some(id), Some(key)) => {
                    root.designation_for(id).is_some_and(|(designation, trust)| {
                        trust.is_trusted() && designation.ed25519_public.eq_ignore_ascii_case(key)
                    })
                }
                _ => false,
            },
            TrustClass::KnownPublisher | TrustClass::Unsigned | TrustClass::UnpinnedPublisher => {
                false
            }
        }
    }

    /// How `root` classifies the publisher of the installed tree whose
    /// identity, captured from the tree's bytes, is `captured`: `Some` only
    /// when this record claims a trusted publisher, `captured` is the identity
    /// it recorded, `root` trusts the recorded account with the recorded key
    /// now, and the recorded publication signature verifies under that key
    /// over `captured`. The classification returned is the root's, never the
    /// record's.
    ///
    /// The record is a file in the store. Whoever can write the store can
    /// write any account, key, class and identity into it, and can change the
    /// tree beside it; neither can produce a signature by a key they do not
    /// hold over bytes the key's owner never published (#633-a).
    pub fn verified_trust(
        &self,
        captured: &crate::schema::VersionIdentity,
        root: &TrustRoot,
    ) -> Option<PublisherTrust> {
        if !matches!(
            self.trust,
            TrustClass::FirstParty | TrustClass::PinnedPublisher
        ) {
            return None;
        }
        if self.version_identity.as_deref() != Some(captured.to_string().as_str()) {
            return None;
        }
        let (designation, trust) = root.designation_for(self.publisher_id.as_deref()?)?;
        if !trust.is_trusted()
            || !designation.ed25519_public.eq_ignore_ascii_case(self.publisher_key.as_deref()?)
        {
            return None;
        }
        crate::market::verify_recorded_signature(
            designation,
            self.signature_scheme.as_deref()?,
            captured,
            self.signature.as_deref()?,
        )
        .ok()?;
        Some(trust)
    }

    /// [`Self::verified_trust`] for the tree at `store_dir`, captured now.
    pub fn verified_trust_in(&self, store_dir: &Path, root: &TrustRoot) -> Option<PublisherTrust> {
        let captured = crate::payload::PayloadSnapshot::capture(store_dir)
            .ok()?
            .extra()
            .version_identity();
        self.verified_trust(&captured, root)
    }

    /// The sidecar of `store_dir` as far as it can be believed: a record that
    /// claims a first-party or pinned publisher, but whose installed bytes no
    /// longer verify against `root` ([`Self::verified_trust_in`]), comes back
    /// as [`TrustClass::Unsigned`]. The launcher and every other trust
    /// decision read the record through this; [`Self::load_from_store_dir`]
    /// returns it as written.
    pub fn load_verified(store_dir: &Path, root: &TrustRoot) -> Option<Self> {
        let mut record = Self::load_from_store_dir(store_dir)?;
        if matches!(
            record.trust,
            TrustClass::FirstParty | TrustClass::PinnedPublisher
        ) && record.verified_trust_in(store_dir, root).is_none()
        {
            record.trust = TrustClass::Unsigned;
        }
        Some(record)
    }

    /// Whether the install came from a publisher key no configured trust root
    /// pinned — an unpinned key, or a legacy `known-publisher` record whose key
    /// was never checked against one — so the launcher must ask a person
    /// before it runs.
    pub fn requires_publisher_approval(&self) -> bool {
        matches!(
            self.trust,
            TrustClass::UnpinnedPublisher | TrustClass::KnownPublisher
        )
    }

    /// The sidecar path within a store Extension directory.
    pub fn sidecar_path(store_dir: &Path) -> PathBuf {
        store_dir.join(PROVENANCE_SIDECAR)
    }

    /// Write this provenance to `<store_dir>/.provenance.toml`, creating the
    /// directory if needed. Called at install time after the Extension tree is
    /// materialized into the store.
    pub fn write_to_store_dir(&self, store_dir: &Path) -> Result<()> {
        let path = Self::sidecar_path(store_dir);
        std::fs::create_dir_all(store_dir)
            .with_context(|| format!("failed to create store dir {}", store_dir.display()))?;
        let text =
            toml::to_string_pretty(self).context("failed to serialize the provenance sidecar")?;
        std::fs::write(&path, text)
            .with_context(|| format!("failed to write provenance sidecar {}", path.display()))
    }

    /// Load the provenance sidecar from a store Extension directory, or `None` when
    /// it is absent (a pre-existing / hand-placed Extension) or unreadable. Consumers
    /// treat `None` as **unknown** provenance and must not silently promote it to
    /// a known-publisher classification. The record comes back AS WRITTEN: a
    /// trust decision reads it through [`Self::load_verified`].
    pub fn load_from_store_dir(store_dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(Self::sidecar_path(store_dir)).ok()?;
        toml::from_str(&text).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_known_publisher_through_the_sidecar() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("figma");
        let prov = ExtensionProvenance::known_publisher(
            InstallSource::Marketplace,
            "acme",
            "figma@1.0.0+blake3:deadbeef",
        );
        prov.write_to_store_dir(&dir).unwrap();

        // The sidecar is `.provenance.toml`, not `extra.toml` (inert to the store
        // scan + content address).
        assert!(dir.join(PROVENANCE_SIDECAR).is_file());
        assert!(!dir.join("extra.toml").exists());

        let loaded = ExtensionProvenance::load_from_store_dir(&dir).expect("sidecar loads back");
        assert_eq!(loaded, prov);
        // A legacy `known-publisher` record (verified only against a registry's
        // own publishers.toml) is neither first-party nor trusted.
        assert!(!loaded.is_known_publisher());
        assert!(!loaded.is_first_party());
        assert!(!loaded.is_trusted_publisher_under(&TrustRoot::empty()));
        assert!(loaded.requires_publisher_approval());
        assert_eq!(loaded.publisher_id.as_deref(), Some("acme"));

        // Kebab-case tokens on disk.
        let text = std::fs::read_to_string(dir.join(PROVENANCE_SIDECAR)).unwrap();
        assert!(text.contains("source = \"marketplace\""), "{text}");
        assert!(text.contains("trust = \"known-publisher\""), "{text}");
    }

    #[test]
    fn local_unsigned_is_not_known_publisher() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("local");
        let prov = ExtensionProvenance::local_unsigned();
        prov.write_to_store_dir(&dir).unwrap();

        let loaded = ExtensionProvenance::load_from_store_dir(&dir).unwrap();
        assert_eq!(loaded.source, InstallSource::LocalFile);
        assert_eq!(loaded.trust, TrustClass::Unsigned);
        assert!(!loaded.is_known_publisher());
        assert!(loaded.publisher_id.is_none());
    }

    #[test]
    fn a_local_install_records_its_source_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("workspace/tools/shop-tools");
        std::fs::create_dir_all(&src).unwrap();
        let dir = tmp.path().join("store/shop-tools");
        ExtensionProvenance::local_unsigned_from(&src).write_to_store_dir(&dir).unwrap();

        let loaded = ExtensionProvenance::load_from_store_dir(&dir).unwrap();
        assert_eq!(loaded.source, InstallSource::LocalFile);
        assert!(!loaded.is_known_publisher());
        assert_eq!(loaded.source_dir, Some(src.canonicalize().unwrap()));

        // A sidecar an earlier version wrote, without the field, still loads.
        std::fs::write(
            dir.join(PROVENANCE_SIDECAR),
            "source = \"local-file\"\ntrust = \"unsigned\"\n",
        )
        .unwrap();
        let old = ExtensionProvenance::load_from_store_dir(&dir).unwrap();
        assert_eq!(old.source_dir, None);
    }

    #[test]
    fn missing_sidecar_loads_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(ExtensionProvenance::load_from_store_dir(tmp.path()).is_none());
    }
}
