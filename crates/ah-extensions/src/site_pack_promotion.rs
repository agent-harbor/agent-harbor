// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Promoting a workspace's site pack to the organization's set and publishing
//! it to the Marketplace (`specs/Extensions.md` § "Site packs", SITE-AREQ2;
//! milestone SP2 of `milestones/2026-11-17-Site-Packs.milestones.org`).
//!
//! This module owns the parts that need no database:
//!
//! - [`CapturedSitePacks`]: an Extension that declares site packs, captured
//!   **once** through the payload capture, with each pack's content hash
//!   ([`crate::site_pack::site_pack_hash`]). The bytes a person approved are
//!   these bytes: the org set and every [`SitePackPublisher`] are handed this
//!   capture, and the registry writer re-captures the source and refuses it
//!   when its content address differs (`Registry::publish`), so a file changed
//!   after the approval check is never promoted or published.
//! - [`OrgSitePackSet`]: the organization's set, the signed, versioned
//!   registry at `.ah/org/extensions/` (`<root>/<extension>/<version>/`, each
//!   version immutable) plus, per Extension, the append-only version history
//!   `<root>/<extension>/site-pack-history.jsonl`: one
//!   [`SitePackVersionRecord`] per promoted pack version, naming its hash, the
//!   approval request and the person who approved it. Earlier versions and
//!   their records are never rewritten.
//! - [`SitePackPublisher`]: the pluggable outward target. [`RegistryPublisher`]
//!   writes a signed filesystem registry (a Marketplace mirror); tests plug in
//!   a recording fake. No implementation here contacts a network.
//!
//! The gates themselves (a person's approval of the exact version, under
//! `org.change` for promotion and `publication.approve` for publication) are
//! in `ah_rest_server::handlers::site_pack_approvals`, which calls into this
//! module only once the approvals are in place.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::Extension;
use crate::market::{PublisherIdentity, Registry};
use crate::schema::{ExtensionError, VersionIdentity};
use crate::site_pack::{SitePack, site_pack_hash};

/// The basename of an Extension's site-pack version history in the
/// organization's set (`<org set>/<extension>/site-pack-history.jsonl`).
pub const SITE_PACK_HISTORY_FILE: &str = "site-pack-history.jsonl";

/// The organization's set, relative to the workspace root.
pub const ORG_SET_DIR: &str = ".ah/org/extensions";

/// The most bytes a history file may hold before it is refused as damaged.
const MAX_HISTORY_BYTES: u64 = 16 * 1024 * 1024;

/// `path` as an approval names it: absolute, with the symbolic links of its
/// existing ancestors resolved, so the same directory gets the same label
/// before and after it exists, whichever spelling of the path the caller used
/// and whatever its working directory. A relative spelling is never a label:
/// it would name a different directory from another working directory.
pub fn stable_path_label(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|cwd| cwd.join(path)).unwrap_or(path.to_path_buf())
    };
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(resolved) = std::fs::canonicalize(existing) {
            let mut resolved = resolved;
            for component in rest.iter().rev() {
                resolved.push(component);
            }
            return resolved.display().to_string();
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent;
            }
            _ => return absolute.display().to_string(),
        }
    }
}

/// One pack of a [`CapturedSitePacks`], with its content hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedPack {
    /// The pack's descriptor.
    pub pack: SitePack,
    /// The pack's content hash ([`site_pack_hash`]).
    pub hash: String,
}

/// An Extension that declares site packs, captured once (module docs).
#[derive(Clone, Debug)]
pub struct CapturedSitePacks {
    source_dir: PathBuf,
    extension: Extension,
    files: BTreeMap<String, Vec<u8>>,
    packs: Vec<CapturedPack>,
}

impl CapturedSitePacks {
    /// Capture the Extension at `dir` and hash each of its site packs. An
    /// Extension that declares no site pack is refused: this path promotes
    /// and publishes site packs only.
    pub fn capture(dir: &Path) -> Result<Self, ExtensionError> {
        let (extension, files) = crate::load_extension_payload(dir)?;
        let manifest = &extension.manifest;
        if manifest.site_packs.is_empty() {
            return Err(ExtensionError::Validation(format!(
                "extension '{}' declares no site pack",
                manifest.name
            )));
        }
        let packs = manifest
            .site_packs
            .iter()
            .map(|pack| {
                Ok(CapturedPack {
                    hash: site_pack_hash(&manifest.name, &manifest.version, pack, &files)?,
                    pack: pack.clone(),
                })
            })
            .collect::<Result<Vec<_>, ExtensionError>>()?;
        Ok(Self {
            source_dir: dir.to_path_buf(),
            extension,
            files,
            packs,
        })
    }

    /// The directory the Extension was captured from.
    pub fn source_dir(&self) -> &Path {
        &self.source_dir
    }

    /// The captured Extension.
    pub fn extension(&self) -> &Extension {
        &self.extension
    }

    /// The Extension's name.
    pub fn name(&self) -> &str {
        &self.extension.manifest.name
    }

    /// The Extension's version.
    pub fn version(&self) -> &str {
        &self.extension.manifest.version
    }

    /// The Extension's version identity: its content address covers every
    /// captured byte, the scripts and everything else the Extension carries.
    pub fn identity(&self) -> VersionIdentity {
        self.extension.version_identity()
    }

    /// The captured payload bytes, keyed by Extension-relative path.
    pub fn files(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.files
    }

    /// The Extension's packs, each with its hash.
    pub fn packs(&self) -> &[CapturedPack] {
        &self.packs
    }

    /// `<extension>/<pack>`.
    pub fn qualified_name(&self, pack: &SitePack) -> String {
        format!("{}/{}", self.name(), pack.name)
    }
}

/// A person's approval of one pack version, as the gate found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackApproval {
    /// The pack's name.
    pub pack: String,
    /// The approved content hash.
    pub pack_hash: String,
    /// The approval request.
    pub request_id: String,
    /// The person who approved it.
    pub decided_by: String,
}

/// One promoted pack version in the organization's set: a line of
/// `<org set>/<extension>/site-pack-history.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SitePackVersionRecord {
    /// The Extension.
    pub extension: String,
    /// The Extension's version.
    pub version: String,
    /// The Extension's version identity (`name@version+blake3:<hash>`).
    pub extension_identity: String,
    /// The pack's name.
    pub pack: String,
    /// The pack's content hash.
    pub pack_hash: String,
    /// The approval request (`org.change`, step kind
    /// `site_pack_promotion`) a person approved.
    pub approval_request: String,
    /// The person who approved it.
    pub approved_by: String,
    /// Who asked for the promotion (an agent session, or a person).
    pub promoted_by: String,
    /// When it was promoted (RFC 3339).
    pub promoted_at: String,
}

/// Whether a captured Extension version is already in the organization's
/// set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrgSetPresence {
    /// The version is not in the set.
    Absent,
    /// The set holds this version with exactly these bytes.
    Present {
        /// `<root>/<extension>/<version>/`.
        artifact_dir: PathBuf,
    },
}

/// The outcome of [`OrgSitePackSet::promote`].
#[derive(Clone, Debug)]
pub struct SitePackPromotion {
    /// The promoted version identity.
    pub version_identity: VersionIdentity,
    /// `<root>/<extension>/<version>/`.
    pub artifact_dir: PathBuf,
    /// The version was already in the set with these bytes; nothing was
    /// written but missing history records.
    pub already_present: bool,
    /// The Extension's whole version history after the promotion, oldest
    /// first.
    pub history: Vec<SitePackVersionRecord>,
}

/// The organization's set of Extensions (module docs).
#[derive(Clone, Debug)]
pub struct OrgSitePackSet {
    root: PathBuf,
}

impl OrgSitePackSet {
    /// The set rooted at `root` (normally `<workspace>/.ah/org/extensions`).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The set of the workspace at `repo_root`: `<repo_root>/.ah/org/extensions`,
    /// the same directory `ah extensions install --marketplace` reads.
    pub fn for_workspace(repo_root: &Path) -> Self {
        Self::new(repo_root.join(ORG_SET_DIR))
    }

    /// The set's root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The set's root as an approval names it: absolute, with the symbolic
    /// links of its existing ancestors resolved, so the same set gets the
    /// same label before and after its directory exists and whichever
    /// spelling of the path the caller used.
    pub fn label(&self) -> String {
        stable_path_label(&self.root)
    }

    /// The signed registry the set is.
    pub fn registry(&self) -> Registry {
        Registry::new(&self.root)
    }

    fn history_path(&self, extension: &str) -> Result<PathBuf> {
        crate::payload::validate_registry_component(extension)?;
        Ok(self.root.join(extension).join(SITE_PACK_HISTORY_FILE))
    }

    /// The Extension's site-pack version history, oldest first. A set that
    /// never held the Extension has an empty history.
    pub fn history(&self, extension: &str) -> Result<Vec<SitePackVersionRecord>> {
        let path = self.history_path(extension)?;
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        ensure!(
            metadata.file_type().is_file(),
            "{} is not a regular file",
            path.display()
        );
        ensure!(
            metadata.len() <= MAX_HISTORY_BYTES,
            "{} is larger than {MAX_HISTORY_BYTES} bytes",
            path.display()
        );
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        text.lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(index, line)| {
                serde_json::from_str(line)
                    .with_context(|| format!("{} line {}", path.display(), index + 1))
            })
            .collect()
    }

    /// Whether `captured`'s version is in the set. The same version with
    /// other bytes is an error: a version in the set is immutable, so a
    /// changed pack needs a new Extension version.
    pub fn presence(&self, captured: &CapturedSitePacks) -> Result<OrgSetPresence> {
        let identity = captured.identity();
        let registry = self.registry();
        if !registry.versions(&identity.name).contains(&identity.version) {
            return Ok(OrgSetPresence::Absent);
        }
        let verified = registry.verify(&identity.name, &identity.version).with_context(|| {
            format!(
                "the organization's set holds {}@{} but it does not verify",
                identity.name, identity.version
            )
        })?;
        if verified.identity() != &identity {
            bail!(
                "the organization's set already holds {}@{} with other content ({}); a version \
                 in the set never changes, so give the changed pack a new Extension version",
                identity.name,
                identity.version,
                verified.identity()
            );
        }
        Ok(OrgSetPresence::Present {
            artifact_dir: self.root.join(&identity.name).join(&identity.version),
        })
    }

    /// Write `captured` into the set and record each pack's version in the
    /// history. `approvals` must hold a person's approval of every pack's
    /// exact hash; the gate (`site_pack_approvals::promote_site_packs`)
    /// supplies them, and this refuses to write without them.
    pub fn promote(
        &self,
        captured: &CapturedSitePacks,
        approvals: &[PackApproval],
        promoted_by: &str,
        publisher: &PublisherIdentity,
    ) -> Result<SitePackPromotion> {
        for pack in captured.packs() {
            ensure!(
                approvals
                    .iter()
                    .any(|approval| approval.pack == pack.pack.name
                        && approval.pack_hash == pack.hash),
                "site pack {} (version {}) has no person's approval for the organization's set",
                captured.qualified_name(&pack.pack),
                pack.hash
            );
        }
        let identity = captured.identity();
        // One promotion of an Extension at a time, from the presence check to
        // the history line: the lock on its history file serializes the
        // check-then-write, so a second promotion of the same version finds
        // the first one's artifact (and adds nothing) instead of losing the
        // registry's version reservation half-way, and two history appends
        // never interleave.
        let mut history_file = self.lock_history(&identity.name)?;
        let (artifact_dir, already_present) = match self.presence(captured)? {
            OrgSetPresence::Present { artifact_dir } => (artifact_dir, true),
            OrgSetPresence::Absent => {
                let published = self
                    .registry()
                    .publish(captured.extension(), captured.source_dir(), publisher)
                    .with_context(|| format!("writing {identity} into the organization's set"))?;
                (published.artifact_dir, false)
            }
        };
        let promoted_at = chrono::Utc::now().to_rfc3339();
        let records: Vec<SitePackVersionRecord> = captured
            .packs()
            .iter()
            .filter_map(|pack| {
                let approval = approvals.iter().find(|approval| {
                    approval.pack == pack.pack.name && approval.pack_hash == pack.hash
                })?;
                Some(SitePackVersionRecord {
                    extension: identity.name.clone(),
                    version: identity.version.clone(),
                    extension_identity: identity.to_string(),
                    pack: pack.pack.name.clone(),
                    pack_hash: pack.hash.clone(),
                    approval_request: approval.request_id.clone(),
                    approved_by: approval.decided_by.clone(),
                    promoted_by: promoted_by.to_string(),
                    promoted_at: promoted_at.clone(),
                })
            })
            .collect();
        let history = self.append_history(&mut history_file, &identity.name, &records)?;
        Ok(SitePackPromotion {
            version_identity: identity,
            artifact_dir,
            already_present,
            history,
        })
    }

    /// Open the Extension's history file for appending (creating it and its
    /// directory) and take its exclusive lock, which the returned file holds
    /// until it is dropped.
    fn lock_history(&self, extension: &str) -> Result<std::fs::File> {
        use fs2::FileExt as _;
        let path = self.history_path(extension)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            ensure!(
                metadata.file_type().is_file(),
                "{} is not a regular file",
                path.display()
            );
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.lock_exclusive().with_context(|| format!("locking {}", path.display()))?;
        Ok(file)
    }

    /// Append to the locked history `file` the records it lacks (one per
    /// extension identity and pack), and answer the whole history.
    fn append_history(
        &self,
        file: &mut std::fs::File,
        extension: &str,
        records: &[SitePackVersionRecord],
    ) -> Result<Vec<SitePackVersionRecord>> {
        let path = self.history_path(extension)?;
        let mut history = self.history(extension)?;
        for record in records {
            let known = history.iter().any(|existing| {
                existing.extension_identity == record.extension_identity
                    && existing.pack == record.pack
                    && existing.pack_hash == record.pack_hash
            });
            if known {
                continue;
            }
            let line = serde_json::to_string(record)?;
            writeln!(file, "{line}").with_context(|| format!("appending to {}", path.display()))?;
            history.push(record.clone());
        }
        file.sync_all().with_context(|| format!("syncing {}", path.display()))?;
        Ok(history)
    }
}

/// What a [`SitePackPublisher`] reports about a publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SitePackPublication {
    /// The target ([`SitePackPublisher::target`]).
    pub target: String,
    /// The published version identity.
    pub version_identity: String,
    /// Where the target put it, when it says (a registry artifact directory,
    /// a Marketplace listing).
    pub location: Option<String>,
}

/// An outward publication target for site packs (module docs).
///
/// The gate calls [`SitePackPublisher::publish`] only after a person holding
/// `publication.approve` approved every pack's exact hash for this
/// [`SitePackPublisher::target`], and hands it the bytes those hashes cover.
/// An implementation must send exactly `captured` (the Extension's version
/// identity is the content address of those bytes) and nothing else.
pub trait SitePackPublisher: Send + Sync {
    /// A stable label naming where publications go. An approval names it, so
    /// a version approved for one target is not approved for another.
    fn target(&self) -> String;

    /// Publish `captured`.
    fn publish(&self, captured: &CapturedSitePacks) -> Result<SitePackPublication>;
}

/// A [`SitePackPublisher`] writing a signed filesystem registry: a
/// Marketplace mirror directory (the same layout and signing as
/// `ah extensions publish --marketplace`). It never contacts a network.
pub struct RegistryPublisher {
    root: PathBuf,
    publisher: PublisherIdentity,
}

impl RegistryPublisher {
    /// A publisher writing the registry at `root`, signing as `publisher`.
    pub fn new(root: impl Into<PathBuf>, publisher: PublisherIdentity) -> Self {
        Self {
            root: root.into(),
            publisher,
        }
    }

    /// The target label of a registry at `root`, without a publisher: the
    /// root's [`stable_path_label`], so an approval for a registry spelled
    /// relatively in one working directory never covers another directory.
    pub fn target_for(root: &Path) -> String {
        format!("registry:{}", stable_path_label(root))
    }
}

impl SitePackPublisher for RegistryPublisher {
    fn target(&self) -> String {
        Self::target_for(&self.root)
    }

    fn publish(&self, captured: &CapturedSitePacks) -> Result<SitePackPublication> {
        let artifact = Registry::new(&self.root)
            .publish(captured.extension(), captured.source_dir(), &self.publisher)
            .with_context(|| format!("publishing {} to {}", captured.identity(), self.target()))?;
        Ok(SitePackPublication {
            target: self.target(),
            version_identity: artifact.identity.to_string(),
            location: Some(artifact.artifact_dir.display().to_string()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"name = "shop-tools"
version = "VERSION"
description = "Site tools for the example shop."

[[site_packs]]
name = "shop"
class = "dealer-shop"
domains = ["shop.example"]
login = "none"
terms_posture = "allows-reading"
fixtures = ["fixtures/shop"]
health_check = { script = "search", url = "https://shop.example/" }

[[site_packs.scripts]]
name = "search"
path = "scripts/search.js"
"#;

    fn write(dir: &Path, version: &str, script: &str) {
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::create_dir_all(dir.join("fixtures/shop")).unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            MANIFEST.replace("VERSION", version),
        )
        .unwrap();
        std::fs::write(dir.join("scripts/search.js"), script).unwrap();
        std::fs::write(dir.join("fixtures/shop/page.html"), "<p>fixture</p>").unwrap();
    }

    fn approval_of(captured: &CapturedSitePacks) -> Vec<PackApproval> {
        captured
            .packs()
            .iter()
            .map(|pack| PackApproval {
                pack: pack.pack.name.clone(),
                pack_hash: pack.hash.clone(),
                request_id: format!("req-{}", &pack.hash[..8]),
                decided_by: "person-1".into(),
            })
            .collect()
    }

    #[test]
    fn the_org_set_refuses_an_unapproved_pack_and_keeps_every_version() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("tools/shop-tools");
        let set = OrgSitePackSet::new(tmp.path().join("org"));
        let publisher = PublisherIdentity::generate("org");

        write(&src, "1.0.0", "return 1;\n");
        let first = CapturedSitePacks::capture(&src).unwrap();
        let refused = set.promote(&first, &[], "agent", &publisher).unwrap_err();
        assert!(
            refused.to_string().contains("no person's approval"),
            "{refused}"
        );
        assert!(set.registry().versions("shop-tools").is_empty());

        let promoted = set.promote(&first, &approval_of(&first), "agent", &publisher).unwrap();
        assert!(!promoted.already_present);
        assert_eq!(promoted.history.len(), 1);

        // Promoting the same bytes again writes nothing new.
        let again = set.promote(&first, &approval_of(&first), "agent", &publisher).unwrap();
        assert!(again.already_present);
        assert_eq!(again.history.len(), 1);

        // The same version with a changed script is refused: versions in the
        // set are immutable.
        write(&src, "1.0.0", "return 2;\n");
        let changed = CapturedSitePacks::capture(&src).unwrap();
        assert_ne!(changed.packs()[0].hash, first.packs()[0].hash);
        let conflict =
            set.promote(&changed, &approval_of(&changed), "agent", &publisher).unwrap_err();
        assert!(
            format!("{conflict:#}").contains("new Extension version"),
            "{conflict:#}"
        );

        write(&src, "1.1.0", "return 2;\n");
        let second = CapturedSitePacks::capture(&src).unwrap();
        let promoted = set.promote(&second, &approval_of(&second), "agent", &publisher).unwrap();
        let history = set.history("shop-tools").unwrap();
        assert_eq!(history, promoted.history);
        assert_eq!(
            history.iter().map(|r| r.version.as_str()).collect::<Vec<_>>(),
            vec!["1.0.0", "1.1.0"]
        );
        assert_eq!(history[0].pack_hash, first.packs()[0].hash);
        assert_eq!(
            set.registry().versions("shop-tools"),
            vec!["1.0.0".to_string(), "1.1.0".to_string()]
        );
    }

    /// Promotions of one version racing each other all succeed: one writes
    /// the artifact, the others find it, and the history holds one record.
    /// Without the lock across the whole promotion the losers of the
    /// registry's version reservation fail half-way.
    #[test]
    fn concurrent_promotions_of_one_version_write_it_once() {
        const ROUNDS: usize = 10;
        const PROMOTERS: usize = 6;
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("tools/shop-tools");
        write(&src, "1.0.0", "return 1;\n");
        let captured = CapturedSitePacks::capture(&src).unwrap();
        let approvals = approval_of(&captured);
        let publisher = PublisherIdentity::generate("org");
        for round in 0..ROUNDS {
            let set = OrgSitePackSet::new(tmp.path().join(format!("org-{round}")));
            let barrier = std::sync::Barrier::new(PROMOTERS);
            let outcomes: Vec<Result<SitePackPromotion>> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..PROMOTERS)
                    .map(|_| {
                        scope.spawn(|| {
                            barrier.wait();
                            set.promote(&captured, &approvals, "agent", &publisher)
                        })
                    })
                    .collect();
                handles.into_iter().map(|handle| handle.join().unwrap()).collect()
            });
            let mut written = 0;
            for outcome in outcomes {
                let promotion = outcome
                    .unwrap_or_else(|error| panic!("round {round}: a promotion failed: {error:#}"));
                if !promotion.already_present {
                    written += 1;
                }
            }
            assert_eq!(
                written, 1,
                "round {round}: exactly one promotion writes the version"
            );
            assert_eq!(set.history("shop-tools").unwrap().len(), 1, "round {round}");
            assert_eq!(
                set.registry().versions("shop-tools"),
                vec!["1.0.0".to_string()]
            );
        }
    }

    /// An approval names a directory, not a spelling: a relative path labels
    /// as the absolute directory it means, and a path through a symbolic link
    /// as the directory the link resolves to, before and after it exists.
    #[cfg(unix)]
    #[test]
    fn a_target_label_names_the_directory_not_its_spelling() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let canonical = std::fs::canonicalize(&real).unwrap();

        assert_eq!(
            RegistryPublisher::target_for(&link.join("market")),
            format!("registry:{}", canonical.join("market").display())
        );
        assert_eq!(
            OrgSitePackSet::new(link.join("org")).label(),
            canonical.join("org").display().to_string()
        );
        let relative = RegistryPublisher::target_for(Path::new("market"));
        let cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        assert_eq!(
            relative,
            format!("registry:{}", cwd.join("market").display())
        );
    }

    /// The bytes a person approved are the bytes written: a script changed on
    /// disk after the capture the approval covers is neither promoted nor
    /// published, and nothing reaches the set, its history or the target.
    #[test]
    fn a_source_changed_after_the_capture_is_never_written() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("tools/shop-tools");
        let set = OrgSitePackSet::new(tmp.path().join("org"));
        let publisher = PublisherIdentity::generate("org");
        write(&src, "1.0.0", "return 1;\n");
        let captured = CapturedSitePacks::capture(&src).unwrap();
        let approvals = approval_of(&captured);

        write(&src, "1.0.0", "return 'changed';\n");
        let refused = set.promote(&captured, &approvals, "agent", &publisher).unwrap_err();
        assert!(
            format!("{refused:#}").contains("does not match captured"),
            "{refused:#}"
        );
        assert!(set.registry().versions("shop-tools").is_empty());
        assert!(set.history("shop-tools").unwrap().is_empty());

        let market = tmp.path().join("market");
        let target = RegistryPublisher::new(&market, publisher);
        let refused = target.publish(&captured).unwrap_err();
        assert!(
            format!("{refused:#}").contains("does not match captured"),
            "{refused:#}"
        );
        assert!(Registry::new(&market).versions("shop-tools").is_empty());
    }

    #[test]
    fn an_extension_without_a_site_pack_is_not_captured() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("extension.toml"),
            "name = \"plain\"\nversion = \"1.0.0\"\ndescription = \"x\"\n",
        )
        .unwrap();
        let error = CapturedSitePacks::capture(tmp.path()).unwrap_err();
        assert!(error.to_string().contains("no site pack"), "{error}");
    }
}
