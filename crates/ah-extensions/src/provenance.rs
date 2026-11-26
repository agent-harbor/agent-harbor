// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Publisher-provenance sidecar recorded per installed Extra in the on-disk
//! store (D3 of the Extras initiative).
//!
//! At install time [`crate::manage`] records, next to each Extra's source tree
//! (`$AH_HOME/extras/<name>/extra.toml`), a `.provenance.toml` sidecar that
//! captures **how the Extra entered the store** and **whether its source was
//! vouched for by a signature-verified Marketplace publisher**. The launch trust
//! tier ([`crate::store`] consumers in `ah-cli`) reads this sidecar so it can
//! distinguish a known-publisher install from an unsigned/hand-placed one — a
//! signal the introducing config scope alone cannot carry (a user can add an
//! unsigned Extra at the trusted user scope).
//!
//! The sidecar is inert to everything else: it is not `extra.toml`, and
//! [`crate::load_extra`] folds only the manifest + declared payload files into
//! the content address, so a `.provenance.toml` never perturbs an Extra's
//! version identity, and the store's `extra_dir` / `installed_extras` scans key
//! off `extra.toml` and ignore it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Basename of the per-installed-Extra provenance sidecar in the store, written
/// alongside `extra.toml` under `$AH_HOME/extras/<name>/`.
pub const PROVENANCE_SIDECAR: &str = ".provenance.toml";

/// How an installed Extra entered the local store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallSource {
    /// Fetched from a Marketplace registry and Ed25519-verified against the
    /// registry trust anchor before it landed in the store
    /// ([`crate::market::Registry::fetch_verified`]).
    Marketplace,
    /// Fetched + verified from an org-internal `.ah/org/extras` registry.
    /// Reserved: the current install path drives both outward-Marketplace and
    /// org-internal registries through the same `--marketplace` verified fetch
    /// and records [`InstallSource::Marketplace`]; this variant is the on-disk
    /// slot for a future install path that distinguishes the two.
    OrgInternal,
    /// Added from a local `--from` directory (an UNSIGNED source: no
    /// trust-anchored signature vouches for the bytes).
    LocalFile,
}

/// Whether an installed Extra's source was vouched for by a signature-verified
/// publisher. The launch trust tier raises suspicion on anything that is not
/// [`TrustClass::KnownPublisher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrustClass {
    /// The source's Ed25519 signature verified against a registry trust anchor,
    /// binding the exact installed bytes to an authorized publisher key.
    KnownPublisher,
    /// No trust-anchored signature: a local `--from` install (or a hand-placed
    /// tree). Its declared capabilities are not vouched for by a publisher key.
    Unsigned,
}

/// The publisher-provenance record persisted per installed Extra (the
/// `.provenance.toml` sidecar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraProvenance {
    /// How the Extra entered the store.
    pub source: InstallSource,
    /// The trust classification of that source.
    pub trust: TrustClass,
    /// The trust-anchored publisher id whose key verified the signature. Present
    /// only for a [`TrustClass::KnownPublisher`] install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_id: Option<String>,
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
}

/// Type alias for `ExtraProvenance` under the `Extension` terminology.
pub type ExtensionProvenance = ExtraProvenance;

impl ExtraProvenance {
    /// A signature-verified Marketplace install: the source's signature verified
    /// against the registry trust anchor for `publisher_id`, binding the exact
    /// installed bytes (`version_identity`).
    pub fn known_publisher(
        source: InstallSource,
        publisher_id: impl Into<String>,
        version_identity: impl Into<String>,
    ) -> Self {
        Self {
            source,
            trust: TrustClass::KnownPublisher,
            publisher_id: Some(publisher_id.into()),
            version_identity: Some(version_identity.into()),
            source_dir: None,
        }
    }

    /// An unsigned local (`--from`) install: no trust-anchored signature vouches
    /// for the bytes.
    pub fn local_unsigned() -> Self {
        Self {
            source: InstallSource::LocalFile,
            trust: TrustClass::Unsigned,
            publisher_id: None,
            version_identity: None,
            source_dir: None,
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

    /// Whether this provenance is a signature-verified known-publisher install
    /// (the only classification that keeps a trusted-scope Extra first-party).
    pub fn is_known_publisher(&self) -> bool {
        matches!(self.trust, TrustClass::KnownPublisher)
    }

    /// The sidecar path within a store Extra directory.
    pub fn sidecar_path(store_dir: &Path) -> PathBuf {
        store_dir.join(PROVENANCE_SIDECAR)
    }

    /// Write this provenance to `<store_dir>/.provenance.toml`, creating the
    /// directory if needed. Called at install time after the Extra tree is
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

    /// Load the provenance sidecar from a store Extra directory, or `None` when
    /// it is absent (a pre-existing / hand-placed Extra) or unreadable. Consumers
    /// treat `None` as **unknown** provenance and must not silently promote it to
    /// a known-publisher classification.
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
        let prov = ExtraProvenance::known_publisher(
            InstallSource::Marketplace,
            "acme",
            "figma@1.0.0+blake3:deadbeef",
        );
        prov.write_to_store_dir(&dir).unwrap();

        // The sidecar is `.provenance.toml`, not `extra.toml` (inert to the store
        // scan + content address).
        assert!(dir.join(PROVENANCE_SIDECAR).is_file());
        assert!(!dir.join("extra.toml").exists());

        let loaded = ExtraProvenance::load_from_store_dir(&dir).expect("sidecar loads back");
        assert_eq!(loaded, prov);
        assert!(loaded.is_known_publisher());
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
        let prov = ExtraProvenance::local_unsigned();
        prov.write_to_store_dir(&dir).unwrap();

        let loaded = ExtraProvenance::load_from_store_dir(&dir).unwrap();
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
        ExtraProvenance::local_unsigned_from(&src).write_to_store_dir(&dir).unwrap();

        let loaded = ExtraProvenance::load_from_store_dir(&dir).unwrap();
        assert_eq!(loaded.source, InstallSource::LocalFile);
        assert!(!loaded.is_known_publisher());
        assert_eq!(loaded.source_dir, Some(src.canonicalize().unwrap()));

        // A sidecar an earlier version wrote, without the field, still loads.
        std::fs::write(
            dir.join(PROVENANCE_SIDECAR),
            "source = \"local-file\"\ntrust = \"unsigned\"\n",
        )
        .unwrap();
        let old = ExtraProvenance::load_from_store_dir(&dir).unwrap();
        assert_eq!(old.source_dir, None);
    }

    #[test]
    fn missing_sidecar_loads_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(ExtraProvenance::load_from_store_dir(tmp.path()).is_none());
    }
}
