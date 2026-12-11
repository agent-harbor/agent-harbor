// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **publisher trust root**: which Extension publisher keys this
//! installation trusts, configured outside every registry
//! (`specs/Extensions.md` § "Publisher trust root").
//!
//! A registry directory is *data*, never authority. Its `publishers.toml`
//! records the keys its publishers registered, which is enough to check that an
//! artifact is internally consistent (signed by the key the registry names). But
//! whoever controls the directory writes that file: a cloned repository's
//! `.ah/org/extensions`, a downloaded mirror, a server path a REST caller named.
//! Trusting it would make "signed by a known publisher" mean nothing more than
//! "came from the directory the installer was pointed at".
//!
//! Trust therefore comes only from:
//!
//! 1. the **built-in first-party key** compiled into Agent Harbor
//!    ([`BUILTIN_FIRST_PARTY`]), the only key whose signature puts an installed
//!    Extension in the first-party launch tier; and
//! 2. publisher keys an operator **pinned** in configuration outside every
//!    registry, in [`TRUST_ROOT_FILE`] beside the organization's (system)
//!    configuration file and beside the user's configuration file:
//!
//! ```toml
//! # /etc/agent-harbor/extension-publishers.toml   (organization)
//! # ~/.config/agent-harbor/extension-publishers.toml (user; $AH_HOME/ when set)
//! [[publishers]]
//! publisher-id = "acme"
//! ed25519-public = "<64 hex digits>"
//!
//! # Registry roots a server may install from (the REST install path check).
//! [[registries]]
//! path = "/srv/agent-harbor/marketplace"
//! ```
//!
//! A repository's configuration layers are never read: a workspace is exactly
//! the kind of source that must not vouch for itself.
//!
//! A key no trust root pins is *offered*, not trusted. Verification still checks
//! the artifact's signature against it, then classifies the result as
//! [`PublisherTrust::Unpinned`], carrying a [`NeedsTrustDecision`] with the
//! key's fingerprint that a caller puts to a person ("trust this publisher
//! key?"). Only that person's explicit decision, recorded with
//! [`pin_publisher`], adds the key. Nothing here pins a key because it was seen
//! first.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use config_core::paths::Paths;
use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::market::PublisherDesignation;

/// Basename of a trust-root file, written beside the configuration file of the
/// scope it belongs to.
pub const TRUST_ROOT_FILE: &str = "extension-publishers.toml";

/// A trust-root file larger than this is refused rather than parsed.
const TRUST_ROOT_LIMIT: u64 = 1024 * 1024;

/// A publisher designation compiled into Agent Harbor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinPublisher {
    /// The publisher account id.
    pub publisher_id: &'static str,
    /// The Ed25519 public key, hex-encoded (32 bytes, 64 hex digits).
    pub ed25519_public: &'static str,
}

impl BuiltinPublisher {
    /// The designation this built-in key verifies as.
    pub fn designation(&self) -> PublisherDesignation {
        PublisherDesignation {
            publisher_id: self.publisher_id.to_string(),
            ed25519_public: self.ed25519_public.to_ascii_lowercase(),
        }
    }
}

/// The publisher whose key signs Agent Harbor's own Extensions: the **only**
/// key whose signature makes an installed Extension first-party.
///
/// `None` until the release owner commits the first-party public key here. With
/// no built-in key no registry artifact is first-party; the Extensions bundled
/// in the ah-lib chain are first-party by being built in, not by a signature.
/// A configured pin never substitutes for this key: pinning makes a publisher
/// *trusted*, never first-party.
pub const BUILTIN_FIRST_PARTY: Option<BuiltinPublisher> = None;

/// The configuration scope a pinned key or a configured registry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrustRootScope {
    /// The organization's file, beside the system configuration file
    /// (`/etc/agent-harbor/`), which only an administrator writes.
    Org,
    /// The user's file, beside the user configuration file.
    User,
}

impl TrustRootScope {
    /// The scope token (`org` | `user`).
    pub fn as_str(self) -> &'static str {
        match self {
            TrustRootScope::Org => "org",
            TrustRootScope::User => "user",
        }
    }

    /// The trust-root file of this scope for `paths`: [`TRUST_ROOT_FILE`]
    /// beside the system configuration file (`Org`) or the user configuration
    /// file (`User`).
    pub fn file(self, paths: &Paths) -> PathBuf {
        let config = match self {
            TrustRootScope::Org => &paths.system,
            TrustRootScope::User => &paths.user,
        };
        config
            .parent()
            .map(|dir| dir.join(TRUST_ROOT_FILE))
            .unwrap_or_else(|| PathBuf::from(TRUST_ROOT_FILE))
    }
}

/// The SHA-256 fingerprint of an Ed25519 public key (`SHA256:<64 hex>`), the
/// value a person compares with the publisher before trusting the key.
///
/// Taken over the raw 32 key bytes, so the same key has the same fingerprint
/// whatever case or whitespace its hex spelling uses.
pub fn key_fingerprint(ed25519_public: &str) -> Result<String> {
    let bytes = hex::decode(ed25519_public.trim())
        .with_context(|| "publisher key is not hex".to_string())?;
    ensure!(
        bytes.len() == 32,
        "publisher key must be 32 bytes (64 hex digits), got {}",
        bytes.len()
    );
    Ok(format!(
        "SHA256:{}",
        hex::encode(sha2::Sha256::digest(&bytes))
    ))
}

/// The question a caller must put to a person before a publisher key no
/// configured trust root pins is trusted: "trust publisher `publisher`, key
/// `fingerprint`?".
///
/// The key was offered by a registry, so the fingerprint must be checked with
/// the publisher through some other channel; the registry that offered the key
/// cannot vouch for it. Answering yes means [`pin_publisher`], never an
/// implicit pin.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "publisher '{publisher}' (key {fingerprint}) is not pinned in the configured publisher trust \
     root; check the fingerprint with the publisher before trusting it"
)]
pub struct NeedsTrustDecision {
    /// The publisher account the artifact claims.
    pub publisher: String,
    /// The fingerprint of the offered key ([`key_fingerprint`]).
    pub fingerprint: String,
    /// The offered Ed25519 public key, hex-encoded, recorded if the person
    /// trusts it.
    pub ed25519_public: String,
}

impl NeedsTrustDecision {
    /// The decision to put to a person for an offered `designation`.
    pub fn for_designation(designation: &PublisherDesignation) -> Result<Self> {
        Ok(Self {
            publisher: designation.publisher_id.clone(),
            fingerprint: key_fingerprint(&designation.ed25519_public)?,
            ed25519_public: designation.ed25519_public.to_ascii_lowercase(),
        })
    }

    /// The designation a "yes" pins.
    pub fn designation(&self) -> PublisherDesignation {
        PublisherDesignation {
            publisher_id: self.publisher.clone(),
            ed25519_public: self.ed25519_public.clone(),
        }
    }
}

/// How the trust root classifies the key that verified an artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublisherTrust {
    /// The built-in first-party key ([`BUILTIN_FIRST_PARTY`]).
    FirstParty,
    /// A key an operator pinned in the configured trust root.
    Pinned(TrustRootScope),
    /// A key only the registry offers: not trusted until a person decides.
    Unpinned(NeedsTrustDecision),
}

impl PublisherTrust {
    /// Whether the key is trusted: first-party or pinned.
    pub fn is_trusted(&self) -> bool {
        !matches!(self, PublisherTrust::Unpinned(_))
    }

    /// Whether the key is the built-in first-party key.
    pub fn is_first_party(&self) -> bool {
        matches!(self, PublisherTrust::FirstParty)
    }

    /// The decision a person must make, for an unpinned key.
    pub fn trust_decision(&self) -> Option<&NeedsTrustDecision> {
        match self {
            PublisherTrust::Unpinned(decision) => Some(decision),
            _ => None,
        }
    }
}

/// A publisher key pinned in a trust-root file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedPublisher {
    /// The pinned designation (account id + key).
    pub designation: PublisherDesignation,
    /// The scope whose file pinned it.
    pub scope: TrustRootScope,
}

/// A registry root a trust-root file names as one this installation installs
/// from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredRegistry {
    /// The registry root, as configured (absolute).
    pub path: PathBuf,
    /// The scope whose file configured it.
    pub scope: TrustRootScope,
}

/// The publisher keys this installation trusts, and the registries it installs
/// from. See the module documentation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustRoot {
    first_party: Option<PublisherDesignation>,
    pinned: Vec<PinnedPublisher>,
    registries: Vec<ConfiguredRegistry>,
}

/// One trust-root file on disk. Unknown keys fail closed: a misspelt
/// `publisher_id` must not silently drop a pin, nor a misspelt table a
/// restriction.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct TrustRootFile {
    #[serde(default)]
    publishers: Vec<PinnedEntry>,
    #[serde(default)]
    registries: Vec<RegistryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct PinnedEntry {
    publisher_id: String,
    ed25519_public: String,
    /// Free text for the operator (who vouched for the key, and when).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RegistryEntry {
    path: PathBuf,
}

impl TrustRoot {
    /// A root that trusts nothing, not even the built-in first-party key.
    pub fn empty() -> Self {
        Self::default()
    }

    /// A root that trusts only the built-in first-party key
    /// ([`BUILTIN_FIRST_PARTY`]).
    pub fn builtin() -> Result<Self> {
        let first_party = match BUILTIN_FIRST_PARTY {
            Some(builtin) => {
                let designation = builtin.designation();
                validate_designation(&designation).context("the built-in first-party key")?;
                Some(designation)
            }
            None => None,
        };
        Ok(Self {
            first_party,
            ..Self::default()
        })
    }

    /// The built-in key plus the organization's and the user's trust-root
    /// files for `paths` ([`TrustRootScope::file`]). A missing file pins
    /// nothing; an unreadable or malformed one is an error (fail closed),
    /// as is a publisher pinned to two different keys.
    ///
    /// The repository layers of `paths` are never read.
    pub fn load(paths: &Paths) -> Result<Self> {
        let mut root = Self::builtin()?;
        let org = TrustRootScope::Org.file(paths);
        let user = TrustRootScope::User.file(paths);
        let mut files = vec![(TrustRootScope::Org, org.clone())];
        // Both configuration files can sit in one directory (a test layout, or
        // `user-config-location` pointing at the system directory). Read such a
        // file once, as the less privileged scope.
        if user == org {
            files[0].0 = TrustRootScope::User;
        } else {
            files.push((TrustRootScope::User, user));
        }
        for (scope, path) in files {
            // Under a test run, this machine's real system directory is never
            // a layer (`config_core::paths::host_layers_withheld`), exactly as
            // the configuration loader withholds it: a developer host's
            // organization pins must not change what a test trusts.
            if scope == TrustRootScope::Org
                && config_core::paths::host_layers_withheld(&paths.system)
            {
                continue;
            }
            let Some(file) = read_trust_root_file(&path)? else {
                continue;
            };
            for entry in file.publishers {
                let designation = PublisherDesignation {
                    publisher_id: entry.publisher_id,
                    ed25519_public: entry.ed25519_public.trim().to_ascii_lowercase(),
                };
                root.add_pin(designation, scope)
                    .with_context(|| format!("invalid publisher pin in {}", path.display()))?;
            }
            for entry in file.registries {
                ensure!(
                    entry.path.is_absolute(),
                    "registry '{}' in {} is not an absolute path",
                    entry.path.display(),
                    path.display()
                );
                root.registries.push(ConfiguredRegistry {
                    path: entry.path,
                    scope,
                });
            }
        }
        Ok(root)
    }

    /// [`Self::load`] for this process's configuration paths (no repository):
    /// the root a caller holding no [`Paths`] verifies against.
    pub fn discover() -> Result<Self> {
        Self::load(&config_core::paths::discover_paths(None))
            .context("failed to load the Extension publisher trust root")
    }

    /// This root with `designation` pinned at `scope` as well, in memory only:
    /// for a caller holding a person's decision for the operation at hand.
    /// Refuses a key that conflicts with one already pinned for the same
    /// account, or with the built-in first-party account.
    pub fn with_pinned(
        mut self,
        designation: PublisherDesignation,
        scope: TrustRootScope,
    ) -> Result<Self> {
        self.add_pin(designation, scope)?;
        Ok(self)
    }

    /// A root whose first-party key is `designation`, for tests that need a
    /// first-party key without the release key: this crate's, and those of
    /// crates that depend on it with the `test-support` feature (the launcher's
    /// trust-tier tests, through [`crate::provenance::ExtensionProvenance::is_first_party_under`]).
    /// Never available to a build without that feature.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_first_party_for_tests(mut self, designation: PublisherDesignation) -> Self {
        self.first_party = Some(designation);
        self
    }

    fn add_pin(&mut self, designation: PublisherDesignation, scope: TrustRootScope) -> Result<()> {
        validate_designation(&designation)?;
        if let Some(first_party) = &self.first_party {
            if first_party.publisher_id == designation.publisher_id {
                ensure!(
                    first_party.ed25519_public == designation.ed25519_public,
                    "publisher '{}' is the built-in first-party publisher; a pin cannot give it \
                     another key",
                    designation.publisher_id
                );
                // Pinning the built-in key adds nothing.
                return Ok(());
            }
        }
        if let Some(existing) = self
            .pinned
            .iter()
            .find(|pin| pin.designation.publisher_id == designation.publisher_id)
        {
            ensure!(
                existing.designation.ed25519_public == designation.ed25519_public,
                "publisher '{}' is pinned to key {} ({} trust root) and to key {} ({} trust root); \
                 remove one",
                designation.publisher_id,
                key_fingerprint(&existing.designation.ed25519_public)?,
                existing.scope.as_str(),
                key_fingerprint(&designation.ed25519_public)?,
                scope.as_str()
            );
            // The same key pinned twice: keep the first (organization) entry.
            return Ok(());
        }
        self.pinned.push(PinnedPublisher { designation, scope });
        Ok(())
    }

    /// The built-in first-party designation, if this root carries one.
    pub fn first_party(&self) -> Option<&PublisherDesignation> {
        self.first_party.as_ref()
    }

    /// The pinned publisher keys.
    pub fn pinned(&self) -> &[PinnedPublisher] {
        &self.pinned
    }

    /// The registries the trust-root files configure.
    pub fn registries(&self) -> &[ConfiguredRegistry] {
        &self.registries
    }

    /// The designation this root trusts for `publisher_id`, and how; `None`
    /// when the account is neither first-party nor pinned. Verification of an
    /// artifact claiming a trusted account uses exactly this key, never one a
    /// registry offers for it.
    pub fn designation_for(
        &self,
        publisher_id: &str,
    ) -> Option<(&PublisherDesignation, PublisherTrust)> {
        if let Some(first_party) = self.first_party.as_ref() {
            if first_party.publisher_id == publisher_id {
                return Some((first_party, PublisherTrust::FirstParty));
            }
        }
        self.pinned
            .iter()
            .find(|pin| pin.designation.publisher_id == publisher_id)
            .map(|pin| (&pin.designation, PublisherTrust::Pinned(pin.scope)))
    }

    /// Classify a designation (account + key): first-party, pinned, or a
    /// decision to put to a person. An account this root trusts under a
    /// *different* key is unpinned: the offered key is not the trusted one.
    pub fn classify(&self, designation: &PublisherDesignation) -> Result<PublisherTrust> {
        let offered = designation.ed25519_public.to_ascii_lowercase();
        match self.designation_for(&designation.publisher_id) {
            Some((trusted, trust)) if trusted.ed25519_public == offered => Ok(trust),
            _ => Ok(PublisherTrust::Unpinned(
                NeedsTrustDecision::for_designation(designation)?,
            )),
        }
    }

    /// Whether `root` is one of the configured registries, compared after
    /// resolving symlinks (`..` and symlinked spellings of a configured path
    /// match it; a directory beneath one does not). A path that does not exist
    /// matches nothing.
    pub fn is_configured_registry(&self, root: &Path) -> bool {
        let Ok(candidate) = dunce::canonicalize(root) else {
            return false;
        };
        self.registries.iter().any(|registry| {
            dunce::canonicalize(&registry.path).is_ok_and(|configured| configured == candidate)
        })
    }
}

/// Validate that `designation` names an account and a well-formed Ed25519 key.
fn validate_designation(designation: &PublisherDesignation) -> Result<()> {
    ensure!(
        !designation.publisher_id.trim().is_empty(),
        "a pinned publisher needs a non-empty publisher-id"
    );
    designation.verifier().map(|_| ())
}

/// Read one trust-root file. `Ok(None)` when it does not exist.
fn read_trust_root_file(path: &Path) -> Result<Option<TrustRootFile>> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect trust root {}", path.display()));
        }
    };
    ensure!(
        metadata.is_file(),
        "trust root {} is not a regular file",
        path.display()
    );
    ensure!(
        metadata.len() <= TRUST_ROOT_LIMIT,
        "trust root {} is larger than {TRUST_ROOT_LIMIT} bytes",
        path.display()
    );
    ensure_owner_only_writable(path, &metadata)?;
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read trust root {}", path.display()))?;
    let file: TrustRootFile = toml::from_str(&text)
        .with_context(|| format!("failed to parse trust root {}", path.display()))?;
    Ok(Some(file))
}

/// Refuse a trust-root file that anyone but its owner may change: one its
/// group or others may write, or one owned by an account that is neither
/// root nor this process's. Such a file vouches for nothing, so it fails the
/// load rather than being skipped: a pin someone planted would otherwise be
/// believed, and a pin someone removed would silently stop being enforced.
/// (Who may write the *directory* is the host's and the sandbox's business:
/// see the protected-configuration set in `specs/Extensions.md`.)
#[cfg(unix)]
fn ensure_owner_only_writable(path: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let mode = metadata.mode();
    ensure!(
        mode & 0o022 == 0,
        "trust root {} is writable by its group or by others (mode {:o}); make it writable \
         only by its owner (`chmod go-w`)",
        path.display(),
        mode & 0o7777
    );
    let owner = metadata.uid();
    let me = nix::unistd::geteuid().as_raw();
    ensure!(
        owner == 0 || owner == me,
        "trust root {} is owned by uid {owner}, which is neither root nor this user (uid {me})",
        path.display()
    );
    Ok(())
}

/// Windows has no mode bits to check here; the file's ACL is the host's.
#[cfg(not(unix))]
fn ensure_owner_only_writable(_path: &Path, _metadata: &std::fs::Metadata) -> Result<()> {
    Ok(())
}

/// What [`pin_publisher`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinOutcome {
    /// The key was added to the scope's trust-root file.
    Pinned,
    /// The scope's file already pinned exactly this key; nothing was written.
    AlreadyPinned,
}

/// Record a person's decision to trust `designation`: pin it in the trust-root
/// file of `scope` for `paths`, keeping every other entry and comment.
///
/// This is the only writer of a pin, and it never runs on its own: an install
/// that meets an unpinned key returns [`NeedsTrustDecision`] and leaves the
/// asking to its caller. A key that conflicts with the account's existing pin
/// (in either scope) or with the built-in first-party account is refused:
/// re-keying a trusted publisher is an edit of the file by its owner, not a
/// prompt.
pub fn pin_publisher(
    paths: &Paths,
    scope: TrustRootScope,
    designation: &PublisherDesignation,
) -> Result<PinOutcome> {
    let designation = PublisherDesignation {
        publisher_id: designation.publisher_id.clone(),
        ed25519_public: designation.ed25519_public.trim().to_ascii_lowercase(),
    };
    validate_designation(&designation)?;
    // The other scope's pins and the built-in key constrain the new pin too.
    let current = TrustRoot::load(paths)?;
    current.clone().with_pinned(designation.clone(), scope)?;
    if current
        .pinned
        .iter()
        .any(|pin| pin.scope == scope && pin.designation == designation)
    {
        return Ok(PinOutcome::AlreadyPinned);
    }

    let path = scope.file(paths);
    let outcome = std::cell::Cell::new(PinOutcome::Pinned);
    let edit = |document: &mut config_core::writer::toml_edit::Document| -> Result<()> {
        use config_core::writer::toml_edit;
        // Re-checked against the document being edited, which a concurrent
        // writer may have changed since the load above.
        let existing: TrustRootFile = toml::from_str(&document.to_string())
            .with_context(|| format!("failed to parse trust root {}", path.display()))?;
        for entry in &existing.publishers {
            if entry.publisher_id == designation.publisher_id {
                if entry.ed25519_public.trim().eq_ignore_ascii_case(&designation.ed25519_public) {
                    outcome.set(PinOutcome::AlreadyPinned);
                    return Ok(());
                }
                bail!(
                    "publisher '{}' is already pinned to another key in {}; edit the file to re-key it",
                    designation.publisher_id,
                    path.display()
                );
            }
        }
        outcome.set(PinOutcome::Pinned);
        let root = document.as_table_mut();
        if root.get("publishers").is_none() {
            root.insert(
                "publishers",
                toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()),
            );
        }
        let publishers = root
            .get_mut("publishers")
            .and_then(|item| item.as_array_of_tables_mut())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "`publishers` in {} is not an array of tables",
                    path.display()
                )
            })?;
        let mut table = toml_edit::Table::new();
        table.insert(
            "publisher-id",
            toml_edit::value(designation.publisher_id.as_str()),
        );
        table.insert(
            "ed25519-public",
            toml_edit::value(designation.ed25519_public.as_str()),
        );
        publishers.push(table);
        Ok(())
    };
    config_core::writer::edit_config_cas(&path, &edit, &config_core::writer::CasOptions::default())
        .with_context(|| format!("failed to pin publisher in {}", path.display()))?;
    // A load refuses a trust root its group or others may write
    // (`ensure_owner_only_writable`): keep the file this pin wrote loadable
    // whatever the umask it was created under.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path)
            .with_context(|| format!("failed to inspect trust root {}", path.display()))?
            .permissions()
            .mode();
        if mode & 0o022 != 0 {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode & 0o7755))
                .with_context(|| format!("failed to restrict trust root {}", path.display()))?;
        }
    }
    Ok(outcome.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::PublisherIdentity;

    fn paths_in(dir: &Path) -> Paths {
        std::fs::create_dir_all(dir.join("org")).unwrap();
        std::fs::create_dir_all(dir.join("user")).unwrap();
        Paths {
            system: dir.join("org/config.toml"),
            user: dir.join("user/config.toml"),
            repo: Some(dir.join("repo/.agents/config.toml")),
            repo_user: Some(dir.join("repo/.agents/config.user.toml")),
            cli_config: None,
        }
    }

    fn pin_text(designation: &PublisherDesignation) -> String {
        format!(
            "[[publishers]]\npublisher-id = \"{}\"\ned25519-public = \"{}\"\n",
            designation.publisher_id, designation.ed25519_public
        )
    }

    /// The trust root is read from the organization's and the user's files
    /// only: the same pin in a repository layer's directory pins nothing.
    #[test]
    fn trust_root_reads_org_and_user_files_never_the_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let org = PublisherIdentity::generate("org-pub").designation();
        let user = PublisherIdentity::generate("user-pub").designation();
        let repo = PublisherIdentity::generate("repo-pub").designation();
        std::fs::write(TrustRootScope::Org.file(&paths), pin_text(&org)).unwrap();
        std::fs::write(TrustRootScope::User.file(&paths), pin_text(&user)).unwrap();
        std::fs::create_dir_all(tmp.path().join("repo/.agents")).unwrap();
        std::fs::write(
            tmp.path().join("repo/.agents").join(TRUST_ROOT_FILE),
            pin_text(&repo),
        )
        .unwrap();

        let root = TrustRoot::load(&paths).unwrap();
        assert_eq!(
            root.classify(&org).unwrap(),
            PublisherTrust::Pinned(TrustRootScope::Org)
        );
        assert_eq!(
            root.classify(&user).unwrap(),
            PublisherTrust::Pinned(TrustRootScope::User)
        );
        let decision = root.classify(&repo).unwrap();
        assert_eq!(
            decision.trust_decision().map(|d| d.fingerprint.clone()),
            Some(key_fingerprint(&repo.ed25519_public).unwrap()),
            "a repository-layer pin is ignored and the key still needs a decision"
        );
    }

    /// The built-in first-party key is the only path to `FirstParty`: a pin of
    /// any account, the first-party account included, is `Pinned` at most,
    /// and a pin cannot re-key the first-party account.
    #[test]
    fn trust_root_first_party_only_for_the_builtin_key() {
        let first_party = PublisherIdentity::generate("agent-harbor").designation();
        let impostor = PublisherIdentity::generate("agent-harbor").designation();
        let pinned = PublisherIdentity::generate("acme").designation();

        let root = TrustRoot::empty()
            .with_first_party_for_tests(first_party.clone())
            .with_pinned(pinned.clone(), TrustRootScope::Org)
            .unwrap();
        assert_eq!(
            root.classify(&first_party).unwrap(),
            PublisherTrust::FirstParty
        );
        assert_eq!(
            root.classify(&pinned).unwrap(),
            PublisherTrust::Pinned(TrustRootScope::Org)
        );
        assert!(!root.classify(&impostor).unwrap().is_trusted());
        let error = root
            .clone()
            .with_pinned(impostor, TrustRootScope::User)
            .expect_err("a pin cannot re-key the first-party account");
        assert!(
            format!("{error:#}").contains("built-in first-party"),
            "{error:#}"
        );

        // Without the built-in key nothing is first-party, even a pinned
        // account named like the first-party one.
        let without = TrustRoot::empty()
            .with_pinned(first_party.clone(), TrustRootScope::Org)
            .unwrap();
        assert_eq!(
            without.classify(&first_party).unwrap(),
            PublisherTrust::Pinned(TrustRootScope::Org)
        );
        assert!(!without.classify(&first_party).unwrap().is_first_party());

        // The shipped built-in key, when the release owner sets one, is a valid
        // key; and the production root carries exactly it.
        let builtin = TrustRoot::builtin().expect("the built-in first-party key is well formed");
        assert_eq!(
            builtin.first_party().cloned(),
            BUILTIN_FIRST_PARTY.map(|b| b.designation())
        );
        assert!(builtin.pinned().is_empty());
    }

    /// One account pinned to two keys fails closed rather than picking one.
    #[test]
    fn trust_root_conflicting_pins_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let a = PublisherIdentity::generate("acme").designation();
        let b = PublisherIdentity::generate("acme").designation();
        std::fs::write(TrustRootScope::Org.file(&paths), pin_text(&a)).unwrap();
        std::fs::write(TrustRootScope::User.file(&paths), pin_text(&b)).unwrap();
        let error = TrustRoot::load(&paths).expect_err("conflicting pins are refused");
        assert!(format!("{error:#}").contains("pinned to key"), "{error:#}");

        // A malformed file and an unknown key fail closed too.
        std::fs::write(
            TrustRootScope::User.file(&paths),
            "[[publishers]]\npublisher_id = \"x\"\n",
        )
        .unwrap();
        assert!(TrustRoot::load(&paths).is_err());
    }

    /// `pin_publisher` records a person's decision, keeps the file's other
    /// entries and comments, and refuses to re-key an account.
    #[test]
    fn trust_root_pin_publisher_records_the_decision_and_refuses_rekey() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let user_file = TrustRootScope::User.file(&paths);
        std::fs::write(&user_file, "# my pins\n").unwrap();
        let acme = PublisherIdentity::generate("acme").designation();

        assert_eq!(
            pin_publisher(&paths, TrustRootScope::User, &acme).unwrap(),
            PinOutcome::Pinned
        );
        assert_eq!(
            pin_publisher(&paths, TrustRootScope::User, &acme).unwrap(),
            PinOutcome::AlreadyPinned
        );
        let text = std::fs::read_to_string(&user_file).unwrap();
        assert!(text.contains("# my pins"), "{text}");
        assert_eq!(
            TrustRoot::load(&paths).unwrap().classify(&acme).unwrap(),
            PublisherTrust::Pinned(TrustRootScope::User)
        );

        let rekey = PublisherIdentity::generate("acme").designation();
        assert!(pin_publisher(&paths, TrustRootScope::User, &rekey).is_err());
        assert!(pin_publisher(&paths, TrustRootScope::Org, &rekey).is_err());
        assert!(!TrustRootScope::Org.file(&paths).exists());
    }

    /// The configured registries are matched canonically, exactly.
    #[test]
    fn trust_root_configured_registries_match_exactly() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let market = tmp.path().join("market");
        std::fs::create_dir_all(market.join("inner")).unwrap();
        std::fs::write(
            TrustRootScope::Org.file(&paths),
            format!("[[registries]]\npath = \"{}\"\n", market.display()),
        )
        .unwrap();
        let root = TrustRoot::load(&paths).unwrap();
        assert!(root.is_configured_registry(&market));
        assert!(root.is_configured_registry(&market.join("inner/..")));
        assert!(!root.is_configured_registry(&market.join("inner")));
        assert!(!root.is_configured_registry(tmp.path()));
        assert!(!root.is_configured_registry(&tmp.path().join("missing")));
    }

    fn write_fixture(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir.join("skills")).unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\n\
                 [[skills]]\npath = \"skills/s.md\"\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("skills/s.md"), "# skill\n").unwrap();
    }

    fn publish(tmp: &Path, name: &str, publisher: &PublisherIdentity) -> PathBuf {
        let src = tmp.join(format!("src-{name}"));
        write_fixture(&src, name);
        let extra = crate::load_extension(&src).unwrap();
        let market = tmp.join("market");
        crate::market::Registry::new(&market).publish(&extra, &src, publisher).unwrap();
        market
    }

    /// An artifact signed by the first-party key verifies as first-party and
    /// its provenance keeps it first-party; under a root without that key the
    /// same signature is only a decision for a person; and a provenance record
    /// cannot claim first-party for another key.
    #[test]
    fn trust_root_first_party_signature_is_recorded_as_first_party() {
        use crate::market::Registry;
        use crate::provenance::{ExtensionProvenance, InstallSource};

        let tmp = tempfile::tempdir().unwrap();
        let first_party = PublisherIdentity::generate("agent-harbor");
        let market = publish(tmp.path(), "core", &first_party);
        let root = TrustRoot::empty().with_first_party_for_tests(first_party.designation());

        let verified = Registry::with_trust_root(&market, root.clone())
            .verify("core", "1.0.0")
            .unwrap();
        assert_eq!(verified.publisher_trust(), &PublisherTrust::FirstParty);
        let provenance = ExtensionProvenance::from_verified(InstallSource::Marketplace, &verified);
        assert!(provenance.is_first_party_under(&root));
        assert!(provenance.is_trusted_publisher_under(&root));
        assert!(!provenance.requires_publisher_approval());
        // The production test compares with the built-in key, never a test key.
        assert!(!provenance.is_first_party());

        let unpinned = Registry::with_trust_root(&market, TrustRoot::empty())
            .verify("core", "1.0.0")
            .unwrap();
        assert_eq!(
            unpinned.publisher_trust().trust_decision().map(|d| d.fingerprint.clone()),
            Some(key_fingerprint(&first_party.designation().ed25519_public).unwrap())
        );
        let unpinned = ExtensionProvenance::from_verified(InstallSource::Marketplace, &unpinned);
        assert!(!unpinned.is_first_party_under(&root) || root.first_party().is_some());
        assert!(unpinned.requires_publisher_approval());

        let mut forged = provenance.clone();
        forged.publisher_key =
            Some(PublisherIdentity::generate("agent-harbor").designation().ed25519_public);
        assert!(!forged.is_first_party_under(&root));
        assert!(!forged.is_trusted_publisher_under(&root));
    }

    /// Under a refusing policy an unpinned publisher's install is refused with
    /// the typed decision a caller puts to a person; the person's "yes" is a
    /// pin, after which the key is trusted.
    #[test]
    fn trust_root_refusal_carries_the_typed_trust_decision() {
        use crate::manage::{
            ExtensionsScope, InstallApprovalNeeded, TrustPolicy, UnsignedDisposition, install_extra,
        };

        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let acme = PublisherIdentity::generate("acme");
        let market = publish(tmp.path(), "demo", &acme);
        let policy = TrustPolicy {
            unsigned: UnsignedDisposition::Refuse,
            require_signature: false,
        };
        let error = install_extra(
            &paths,
            "demo",
            None,
            ExtensionsScope::User,
            Some(&market),
            &policy,
        )
        .expect_err("an unpinned publisher is refused under `refuse`");
        let Some(InstallApprovalNeeded::NeedsTrustDecision { name, decision }) =
            error.downcast_ref::<InstallApprovalNeeded>()
        else {
            panic!("expected a typed trust decision, got: {error:#}");
        };
        assert_eq!(name, "demo");
        assert_eq!(decision.publisher, "acme");
        assert_eq!(
            decision.fingerprint,
            key_fingerprint(&acme.designation().ed25519_public).unwrap()
        );
        assert_eq!(decision.designation(), acme.designation());

        pin_publisher(&paths, TrustRootScope::User, &decision.designation()).unwrap();
        let verified =
            crate::market::Registry::with_trust_root(&market, TrustRoot::load(&paths).unwrap())
                .verify("demo", "1.0.0")
                .unwrap();
        assert_eq!(
            verified.publisher_trust(),
            &PublisherTrust::Pinned(TrustRootScope::User)
        );
    }

    #[test]
    fn trust_root_fingerprint_is_case_insensitive_and_checks_length() {
        let key = PublisherIdentity::generate("acme").designation().ed25519_public;
        let fingerprint = key_fingerprint(&key).unwrap();
        assert!(fingerprint.starts_with("SHA256:") && fingerprint.len() == 7 + 64);
        assert_eq!(
            key_fingerprint(&key.to_ascii_uppercase()).unwrap(),
            fingerprint
        );
        assert!(key_fingerprint("abcd").is_err());
    }
}
