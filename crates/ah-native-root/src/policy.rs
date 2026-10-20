// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! Where the pin and the verifier policy live, and what makes that location
//! resistant to the deployment (TPWI **M23** deliverable 3).
//!
//! # The requirement, and the honest answer on Linux
//!
//! The deliverable asks for the pin and verifier policy to be *"stored where an
//! AH deployment cannot rewrite them (local secure storage, OS keystore,
//! TPM/secure-enclave policy, org MDM), so AH cannot replace both the binary
//! and its checker in one step."*
//!
//! "Cannot rewrite" is a claim about a filesystem, so it is **measured** here
//! rather than asserted. [`PathOwnership::classify`] answers two questions from
//! the operating system:
//!
//! 1. is the path owned by the uid this process runs as? A path you own you can
//!    `chmod`, so owning it makes every mode bit on it advisory;
//! 2. can this process write it *right now*? Answered by attempting the write,
//!    because the alternative — reasoning from mode bits — is wrong on a
//!    read-only mount, wrong under ACLs, and wrong about supplementary groups.
//!
//! Only [`PathOwnership::ForeignOwnedAndUnwritable`] is a location an AH
//! deployment cannot rewrite. The other two arms are named for what they are:
//! [`PathOwnership::OwnedByThisUser`] and
//! [`PathOwnership::ForeignOwnedButWritable`] are both deployment-rewritable,
//! and `/tmp` is the second arm on every Linux host — root-owned and mode
//! `1777`, which is exactly the configuration a mode-bit check gets wrong.
//!
//! On a NixOS host a path under `/nix/store` is the first arm: root-owned, and
//! the store is a read-only mount. That makes a store-resident policy file a
//! real external anchor, and it is the configuration this crate is written for.
//!
//! What is **not** claimed: see the qualifications in [`crate`]. In particular
//! the OS keystore on Linux is *not* this arm — a same-uid process can rewrite a
//! Secret Service item — and [`StoreProvenance::OsKeystore`] records that rather
//! than hiding it.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::log::LogCheckpoint;
use crate::verifier::PinWriteAuthorization;

/// Who may consent to a new pin.
///
/// Carried in the policy so consent is checked against the authority the
/// *policy* names, rather than against whoever happens to be presenting a
/// consent record. A deployment that could choose the authority could choose
/// itself.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ConsentAuthority {
    /// The human at the keyboard, identified by the local account the policy was
    /// installed for.
    User {
        /// The account name the policy was installed for.
        account: String,
    },
    /// An organisation, via an MDM policy the deployment does not control.
    Org {
        /// The MDM policy identifier the consent record must name.
        mdm_policy_id: String,
    },
}

impl ConsentAuthority {
    /// A short description for refusal text and the audit record.
    pub fn describe(&self) -> String {
        match self {
            Self::User { account } => format!("the user `{account}`"),
            Self::Org { mdm_policy_id } => format!("the org MDM policy `{mdm_policy_id}`"),
        }
    }
}

/// The pin and verifier policy: what this installation is allowed to run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedPolicy {
    /// The externally assigned hash of the **application** artifact this
    /// installation is pinned to.
    pub pinned_app_hash: String,
    /// The externally assigned hash of the **verifier** artifact. The verifier
    /// is a separately pinned artifact precisely so that replacing the
    /// application does not also replace its checker — see
    /// [`crate::verifier::PinnedVerifier`].
    pub pinned_verifier_hash: String,
    /// Where the verifier artifact lives.
    ///
    /// In the policy rather than in configuration the deployment supplies,
    /// because a deployment that could choose which binary is "the verifier"
    /// could choose one it had just installed. The policy is at a location the
    /// deployment cannot rewrite ([`StoreProvenance::ExternallyOwnedPath`]), so
    /// this field is as resistant as the hash beside it.
    pub verifier_path: PathBuf,
    /// The transparency-log checkpoint this installation has seen. Every new
    /// release must be in a log that extends this one.
    pub log_checkpoint: LogCheckpoint,
    /// Who may consent to a new pin.
    pub consent_authority: ConsentAuthority,
    /// The OS code-signing identity a release must carry, where the platform
    /// has one. `None` on Linux/Nix, where the measured store path is the
    /// identity — see [`crate`]'s qualifications.
    pub required_signing_identity: Option<String>,
}

/// What kind of location a policy came from, and whether the deployment can
/// rewrite it.
///
/// Every arm answers `deployment_rewritable()` honestly, including the keystore
/// arm. An arm that lied here would make every downstream guarantee a fiction,
/// so the arm that *is* resistant is the one that had to be measured.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoreProvenance {
    /// A filesystem path owned by another uid that this process cannot write.
    /// The only arm an AH deployment cannot rewrite.
    ExternallyOwnedPath {
        /// The policy file.
        path: PathBuf,
        /// The uid that owns it.
        owner_uid: u32,
    },
    /// A filesystem path this process can rewrite — because it owns it, or
    /// because the path is writable anyway.
    DeploymentWritablePath {
        /// The policy file.
        path: PathBuf,
        /// What the classification found.
        ownership: PathOwnership,
    },
    /// The OS keystore.
    ///
    /// On macOS and Windows the keystore can bind an item's ACL to a code
    /// signature, which would make this arm resistant. On Linux it cannot: a
    /// Secret Service item is released to the logged-in session, so any
    /// same-uid process — including a replaced AH binary — can rewrite it.
    /// `deployment_rewritable` therefore comes from the platform rather than
    /// from the arm.
    OsKeystore {
        /// The platform mechanism.
        mechanism: &'static str,
        /// Whether a same-uid process can rewrite the item on this platform.
        deployment_rewritable: bool,
    },
    /// An in-process fixture store.
    ///
    /// Not resistant to anything, and it does not pretend to be: every policy
    /// loaded through it is stamped [`LoadedPolicy::is_fixture`], and
    /// [`crate::verifier::PinnedVerifier::load`] refuses to combine a fixture
    /// policy with a real measurement or a real policy with a fixture
    /// measurement. So the fixture cannot be used to admit a real artifact.
    Fixture,
}

impl StoreProvenance {
    /// Whether an AH deployment can rewrite the policy at this location.
    ///
    /// An exhaustive `match`, so a fifth arm stops the crate compiling until
    /// somebody classifies it. "Resistant by omission" is the failure mode this
    /// shape removes.
    pub fn deployment_rewritable(&self) -> bool {
        match self {
            Self::ExternallyOwnedPath { .. } => false,
            Self::DeploymentWritablePath { .. } => true,
            Self::OsKeystore {
                deployment_rewritable,
                ..
            } => *deployment_rewritable,
            // A fixture is rewritable by definition. It is usable only because
            // the verifier pairs a fixture policy with a fixture measurement.
            Self::Fixture => true,
        }
    }

    /// A description for refusal text and the audit record.
    pub fn describe(&self) -> String {
        match self {
            Self::ExternallyOwnedPath { path, owner_uid } => {
                format!(
                    "`{}` (owned by uid {owner_uid}, unwritable)",
                    path.display()
                )
            }
            Self::DeploymentWritablePath { path, ownership } => {
                format!("`{}` ({})", path.display(), ownership.describe())
            }
            Self::OsKeystore { mechanism, .. } => format!("the OS keystore (`{mechanism}`)"),
            Self::Fixture => "an in-process fixture store".to_string(),
        }
    }
}

/// What the filesystem says about who can change a path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathOwnership {
    /// Owned by the uid this process runs as. Rewritable regardless of mode,
    /// because the owner can `chmod`.
    OwnedByThisUser,
    /// Owned by another uid, and this process cannot write it. The resistant
    /// case.
    ForeignOwnedAndUnwritable,
    /// Owned by another uid and writable anyway — `/tmp` on every Linux host.
    /// The case a mode-bit check gets wrong.
    ForeignOwnedButWritable,
}

impl PathOwnership {
    /// Classify `path` from the operating system.
    ///
    /// Returns `None` when the path cannot be stat'ed, which is a different
    /// answer from any of the three arms and must not be collapsed into one.
    pub fn classify(path: &Path) -> Option<Self> {
        let owner = owner_uid(path)?;
        if owner == crate::current_uid() {
            return Some(Self::OwnedByThisUser);
        }
        if crate::is_writable_by_this_process(path) {
            Some(Self::ForeignOwnedButWritable)
        } else {
            Some(Self::ForeignOwnedAndUnwritable)
        }
    }

    /// Whether this classification is one an AH deployment cannot rewrite.
    pub fn is_external(self) -> bool {
        matches!(self, Self::ForeignOwnedAndUnwritable)
    }

    /// A description for refusal text.
    pub fn describe(self) -> &'static str {
        match self {
            Self::OwnedByThisUser => {
                "owned by this process's uid, so the deployment can chmod and rewrite it"
            }
            Self::ForeignOwnedAndUnwritable => "owned by another uid and unwritable",
            Self::ForeignOwnedButWritable => "owned by another uid but writable by this process",
        }
    }
}

/// The owning uid of `path`, read from `/proc`-independent metadata.
fn owner_uid(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).ok().map(|m| m.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

impl std::fmt::Display for StoreProvenance {
    /// [`Self::describe`], so a refusal and an audit record cannot describe the
    /// same provenance two different ways.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

/// Why a policy could not be loaded or committed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PolicyRefusal {
    /// The store is somewhere an AH deployment can rewrite.
    #[error(
        "the pin policy at {provenance} is rewritable by this deployment: a pin whose checker can \
         be replaced in the same step as the binary is not a pin"
    )]
    StoreIsDeploymentRewritable {
        /// Where it was.
        provenance: StoreProvenance,
    },
    /// The policy file could not be read.
    #[error("the pin policy at `{path}` could not be read: {detail}")]
    Unreadable {
        /// The path.
        path: PathBuf,
        /// The OS error.
        detail: String,
    },
    /// The policy file is not a policy.
    #[error("the pin policy at `{path}` did not parse: {detail}")]
    Unparseable {
        /// The path.
        path: PathBuf,
        /// The parse error.
        detail: String,
    },
    /// A write was attempted against a store that has no write path.
    #[error(
        "the pin policy at {provenance} is read-only to this process by design: a new pin is \
         installed by the same out-of-band channel that installed the first one"
    )]
    NotWritableByDesign {
        /// Where it was.
        provenance: StoreProvenance,
    },
    /// The out-of-band channel would publish the new pin somewhere this process
    /// could rewrite afterwards.
    ///
    /// Raised by [`crate::installer::PinInstaller::install`] **before** the
    /// upgrade chain runs, so a refusal here has published nothing. A new pin
    /// at a deployment-writable location is not a pin, so publishing one and
    /// then complaining would be the "refusal after a side effect" defect.
    #[error(
        "the out-of-band pin channel ({channel}) would publish to a location this process can \
         rewrite, so the new pin would not be a pin: {detail}"
    )]
    ChannelDestinationIsDeploymentWritable {
        /// The channel.
        channel: String,
        /// Why its destination is not resistant.
        detail: String,
    },
    /// The out-of-band channel failed to publish.
    #[error("the out-of-band pin channel ({channel}) could not publish the new pin: {detail}")]
    ChannelFailed {
        /// The channel.
        channel: String,
        /// What went wrong.
        detail: String,
    },
}

/// A policy together with the provenance it was loaded from.
///
/// The two travel together because a policy is only worth what its location is
/// worth. Private fields and no public constructor: the only producers are the
/// store implementations in this module, so a caller cannot manufacture a
/// policy that claims an external provenance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoadedPolicy {
    policy: PinnedPolicy,
    provenance: StoreProvenance,
    /// Private, unit-valued: blocks struct-literal construction outside this
    /// module.
    _sealed: (),
}

impl LoadedPolicy {
    /// The policy.
    pub fn policy(&self) -> &PinnedPolicy {
        &self.policy
    }

    /// Where it came from.
    pub fn provenance(&self) -> &StoreProvenance {
        &self.provenance
    }

    /// Whether it came from a fixture store.
    pub fn is_fixture(&self) -> bool {
        matches!(self.provenance, StoreProvenance::Fixture)
    }
}

/// A store holding the pin and verifier policy.
pub trait PinPolicyStore {
    /// Where this store keeps the policy.
    fn provenance(&self) -> StoreProvenance;

    /// Load the policy, refusing if the store is deployment-rewritable.
    fn load(&self) -> Result<LoadedPolicy, PolicyRefusal>;

    /// Install a new policy.
    ///
    /// Takes [`PinWriteAuthorization`] **by value**. That type's only
    /// constructor is in [`crate::verifier`] and is reached only after the
    /// previously pinned verifier has validated the release and the policy's
    /// consent authority has consented — so "the old verifier gates the
    /// upgrade" is a property of what a caller is able to *hold*, not of the
    /// order in which it calls things.
    fn commit(&self, authorization: PinWriteAuthorization) -> Result<(), PolicyRefusal>;

    /// Number of successful commits. Used by fixtures to count the artefact a
    /// refusal must not have produced — a verdict alone cannot distinguish
    /// "refused before writing" from "wrote, then refused".
    fn commit_count(&self) -> usize {
        0
    }
}

/// A policy file on a path the deployment cannot rewrite.
///
/// The production store. On a NixOS host the path is under `/nix/store`; under
/// an MDM it is a root-owned file in the management agent's tree. Both classify
/// as [`PathOwnership::ForeignOwnedAndUnwritable`], and nothing else does.
///
/// There is **no write path**: a new pin is installed by the same out-of-band
/// channel that installed the first one (a Nix profile switch, an MDM push).
/// [`Self::commit`] therefore refuses, and the
/// [`PinWriteAuthorization`] it refuses to honour is still consumed — the
/// upgrade is gated whether or not this particular store can record it.
#[derive(Clone, Debug)]
pub struct ExternalFilePinStore {
    path: PathBuf,
}

impl ExternalFilePinStore {
    /// Point at a policy file. Nothing is read or checked until
    /// [`PinPolicyStore::load`].
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl PinPolicyStore for ExternalFilePinStore {
    /// Classify the policy file **and its parent directory**.
    ///
    /// Both matter: a file this process cannot write but whose directory it can
    /// is replaceable by `rename`, which is a rewrite with extra steps. The
    /// weaker of the two answers is the provenance.
    fn provenance(&self) -> StoreProvenance {
        let file = PathOwnership::classify(&self.path);
        let parent = self.path.parent().and_then(PathOwnership::classify);
        match (file, parent) {
            (Some(f), Some(p)) if f.is_external() && p.is_external() => {
                StoreProvenance::ExternallyOwnedPath {
                    path: self.path.clone(),
                    owner_uid: owner_uid(&self.path).unwrap_or(u32::MAX),
                }
            }
            // The weaker answer wins, and a path that cannot be classified at
            // all is treated as rewritable rather than as resistant.
            (Some(f), Some(p)) => StoreProvenance::DeploymentWritablePath {
                path: self.path.clone(),
                ownership: if f.is_external() { p } else { f },
            },
            (f, p) => StoreProvenance::DeploymentWritablePath {
                path: self.path.clone(),
                ownership: f.or(p).unwrap_or(PathOwnership::ForeignOwnedButWritable),
            },
        }
    }

    fn load(&self) -> Result<LoadedPolicy, PolicyRefusal> {
        let provenance = self.provenance();
        if provenance.deployment_rewritable() {
            return Err(PolicyRefusal::StoreIsDeploymentRewritable { provenance });
        }
        let bytes = fs::read(&self.path).map_err(|err| PolicyRefusal::Unreadable {
            path: self.path.clone(),
            detail: err.to_string(),
        })?;
        let policy: PinnedPolicy =
            serde_json::from_slice(&bytes).map_err(|err| PolicyRefusal::Unparseable {
                path: self.path.clone(),
                detail: err.to_string(),
            })?;
        Ok(LoadedPolicy {
            policy,
            provenance,
            _sealed: (),
        })
    }

    fn commit(&self, authorization: PinWriteAuthorization) -> Result<(), PolicyRefusal> {
        // The authorization is consumed either way: an upgrade that this store
        // cannot record is still an upgrade that was gated, and leaving the
        // token alive would let a caller retry it against another store.
        drop(authorization);
        Err(PolicyRefusal::NotWritableByDesign {
            provenance: self.provenance(),
        })
    }
}

/// An in-process pin policy store, for fixtures.
///
/// Lives here rather than in `test_support` so that [`LoadedPolicy`]'s only
/// producers remain the stores in this module — a fixture able to manufacture a
/// `LoadedPolicy` claiming an external provenance would be a hole in the type's
/// whole purpose. This one reports [`StoreProvenance::Fixture`], which
/// [`crate::verifier::PinnedVerifier::load`] refuses to pair with a real
/// measurement.
///
/// It is also the **counting** store: [`Self::commit_count`] is how a fixture
/// proves a refusal did not already install a new pin. A verdict alone cannot
/// distinguish "refused before writing" from "wrote, then refused".
///
/// # Not in a default build (M24, closing M23 residual 8)
///
/// The only producer of a [`LoadedPolicy`] whose provenance is
/// [`StoreProvenance::Fixture`], so gating it behind `test-support` means a
/// default build has no fixture-provenance policy either — the other half of
/// the pair [`crate::verifier::PinnedVerifier::load`] cross-checks.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct FixturePinStore {
    policy: std::sync::Mutex<PinnedPolicy>,
    commits: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "test-support"))]
impl FixturePinStore {
    /// A store holding `policy`.
    pub fn new(policy: PinnedPolicy) -> Self {
        Self {
            policy: std::sync::Mutex::new(policy),
            commits: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The policy currently held, so a fixture can assert that a refused
    /// upgrade left the old pin in place rather than merely that it refused.
    pub fn current(&self) -> PinnedPolicy {
        self.policy.lock().expect("fixture store mutex").clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl PinPolicyStore for FixturePinStore {
    fn provenance(&self) -> StoreProvenance {
        StoreProvenance::Fixture
    }

    fn load(&self) -> Result<LoadedPolicy, PolicyRefusal> {
        Ok(LoadedPolicy {
            policy: self.current(),
            provenance: StoreProvenance::Fixture,
            _sealed: (),
        })
    }

    fn commit(&self, authorization: PinWriteAuthorization) -> Result<(), PolicyRefusal> {
        *self.policy.lock().expect("fixture store mutex") = authorization.new_policy().clone();
        self.commits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    fn commit_count(&self) -> usize {
        self.commits.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The resistance predicate, over three paths that exist on every Linux
    /// host and cover all three arms.
    ///
    /// This is the test that stops the deliverable from being a claim. None of
    /// the three inputs is constructed by the test's own logic: a temporary
    /// directory is owned by this process, `/` is root-owned and unwritable,
    /// and `/tmp` is root-owned and mode `1777` — the configuration a mode-bit
    /// check classifies as resistant and which is not.
    // Linux only, and not merely "unix": the `OwnedByThisUser` arm turns on
    // `current_uid`, which reads `/proc/self/status` and deliberately answers
    // `u32::MAX` where `/proc` is absent so the comparison fails closed rather
    // than plausibly. macOS has no `/proc`, so `classify` cannot reach that arm
    // there and the test has no subject -- that is the crate's documented Linux
    // scope, not a defect to assert around. Windows has neither `/proc` nor
    // numeric uids.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_resistance_predicate_classifies_all_three_real_cases() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            PathOwnership::classify(dir.path()),
            Some(PathOwnership::OwnedByThisUser),
            "a path this process owns is rewritable whatever its mode"
        );
        assert!(!PathOwnership::OwnedByThisUser.is_external());

        // Owning it is enough: removing our own write bit does not make it
        // external, because we can put the bit back.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).expect("chmod 0500");
            assert!(
                !crate::is_writable_by_this_process(dir.path()),
                "0500 removes the owner's write permission for a non-root process"
            );
            assert_eq!(
                PathOwnership::classify(dir.path()),
                Some(PathOwnership::OwnedByThisUser),
                "ownership outranks the mode: the owner can chmod it back"
            );
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod back");
        }

        assert_eq!(
            PathOwnership::classify(Path::new("/")),
            Some(PathOwnership::ForeignOwnedAndUnwritable),
            "the root directory is root-owned and unwritable by a non-root process"
        );
        assert!(PathOwnership::ForeignOwnedAndUnwritable.is_external());

        assert_eq!(
            PathOwnership::classify(Path::new("/tmp")),
            Some(PathOwnership::ForeignOwnedButWritable),
            "/tmp is root-owned and mode 1777 — foreign-owned and writable, which is the \
             case a mode-bit or an ownership-only check gets wrong"
        );
        assert!(!PathOwnership::ForeignOwnedButWritable.is_external());

        // The same arm reached through the probe's **file** branch rather than
        // its directory branch. Census row `L02` showed the file branch's
        // `true` answer had no fixture at all: `classify` short-circuits to
        // `OwnedByThisUser` for anything this process owns, so the probe is
        // reached only for foreign-owned files, and every such file the suite
        // fed was unwritable. `/dev/null` is root-owned mode `0666` on every
        // Linux host, which is a foreign-owned WRITABLE file.
        assert_eq!(
            PathOwnership::classify(Path::new("/dev/null")),
            Some(PathOwnership::ForeignOwnedButWritable),
            "/dev/null is root-owned and mode 0666: the file probe must answer `writable`"
        );
        assert!(
            crate::is_writable_by_this_process(Path::new("/dev/null")),
            "the file branch of the probe must be able to answer `true`"
        );

        // An unclassifiable path is its own answer, not one of the three.
        assert_eq!(PathOwnership::classify(&dir.path().join("absent")), None);
    }

    /// Every provenance arm's `deployment_rewritable`, including the keystore
    /// arm on both platform answers — so the classification is asserted rather
    /// than inferred from one call.
    #[test]
    fn every_provenance_arm_is_classified() {
        assert!(
            !StoreProvenance::ExternallyOwnedPath {
                path: PathBuf::from("/nix/store/x-policy.json"),
                owner_uid: 0,
            }
            .deployment_rewritable()
        );
        assert!(
            StoreProvenance::DeploymentWritablePath {
                path: PathBuf::from("/home/u/policy.json"),
                ownership: PathOwnership::OwnedByThisUser,
            }
            .deployment_rewritable()
        );
        assert!(
            StoreProvenance::OsKeystore {
                mechanism: "linux-secret-service",
                deployment_rewritable: true,
            }
            .deployment_rewritable(),
            "a Secret Service item is released to the session, so a same-uid process can \
             rewrite it; the arm must say so"
        );
        assert!(
            !StoreProvenance::OsKeystore {
                mechanism: "macos-keychain-acl-bound-to-code-signature",
                deployment_rewritable: false,
            }
            .deployment_rewritable(),
            "where the OS binds the item ACL to a code signature the arm is resistant"
        );
        assert!(StoreProvenance::Fixture.deployment_rewritable());
    }

    /// A policy file in a directory this process owns is refused **before** it
    /// is read — so a deployment cannot simply drop a policy next to the binary.
    #[test]
    fn a_deployment_writable_policy_file_is_refused_before_it_is_parsed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("policy.json");
        // Deliberately valid content: the refusal must be about the location,
        // which a fixture with invalid content could not distinguish.
        fs::write(&path, br#"{"this is":"not a policy"}"#).expect("write");
        let store = ExternalFilePinStore::at(&path);
        match store.load() {
            Err(PolicyRefusal::StoreIsDeploymentRewritable { provenance }) => {
                assert!(provenance.deployment_rewritable());
                assert!(provenance.describe().contains("policy.json"));
            }
            other => panic!("a self-owned policy file must be refused; got {other:?}"),
        }
    }

    /// A real external anchor, driven rather than assumed — the half that a
    /// temporary directory structurally cannot test.
    ///
    /// `/proc/version` is root-owned mode `0444` inside root-owned mode `0555`
    /// `/proc` on every Linux host, so the store's location check **passes** and
    /// execution reaches the parse. The content is of course not a policy, so
    /// the refusal is `Unparseable` — and *that is the assertion*: the location
    /// was accepted and only the content was not. Without this case, "the
    /// location check refuses" is equally consistent with a check that refuses
    /// everything.
    // Linux only: the external anchor this drives IS `/proc/version`. macOS has
    // no `/proc`, and no path there is root-owned, unwritable and readable in
    // the same way to stand in for it; the crate implements only the Linux
    // Nix-store measurement anyway (no macOS codesign or Windows
    // Authenticode/WDAC arm; see the crate docs).
    #[cfg(target_os = "linux")]
    #[test]
    fn an_externally_owned_policy_path_passes_the_location_check() {
        let external = Path::new("/proc/version");
        assert_eq!(
            PathOwnership::classify(external),
            Some(PathOwnership::ForeignOwnedAndUnwritable),
            "/proc/version is root-owned mode 0444"
        );
        let store = ExternalFilePinStore::at(external);
        let provenance = store.provenance();
        assert!(
            matches!(provenance, StoreProvenance::ExternallyOwnedPath { .. }),
            "got {provenance:?}"
        );
        assert!(!provenance.deployment_rewritable());
        match store.load() {
            Err(PolicyRefusal::Unparseable { path, .. }) => assert_eq!(path, external),
            other => {
                panic!("the location check must pass and the parse must answer; got {other:?}")
            }
        }
    }

    /// A policy file whose **parent** resists the deployment while the file
    /// itself does not is still rewritable — census row `P05`.
    ///
    /// `provenance()` requires BOTH the file and its directory to be external,
    /// because a file this process cannot write inside a directory it can is
    /// replaceable by `rename`. Row `P05` degraded that `&&` to `||` and
    /// survived, because no fixture had exactly one of the two external.
    ///
    /// `/dev/null` is that fixture, and it needs no privilege to arrange: it is
    /// root-owned mode `0666` (foreign-owned but writable) inside `/dev`, which
    /// is root-owned mode `0755` (foreign-owned and unwritable). So the parent
    /// is external and the file is not, and the weaker answer must win.
    // Unix only: it asserts uid ownership, `/proc` or `/nix/store` facts, and
    // the crate implements only the Linux Nix-store measurement (no Windows
    // Authenticode/WDAC arm; see the crate docs), so on Windows it has no subject.
    #[cfg(unix)]
    #[test]
    fn a_policy_file_is_only_external_when_its_directory_is_too() {
        let store = ExternalFilePinStore::at("/dev/null");
        // The premise, asserted rather than assumed -- without it the test
        // could pass for the wrong reason on a host where /dev/null differs.
        assert_eq!(
            PathOwnership::classify(Path::new("/dev")),
            Some(PathOwnership::ForeignOwnedAndUnwritable),
            "the PARENT must be external, or this fixture is not the P05 case"
        );
        assert_eq!(
            PathOwnership::classify(Path::new("/dev/null")),
            Some(PathOwnership::ForeignOwnedButWritable),
            "the FILE must not be external, or this fixture is not the P05 case"
        );
        match store.provenance() {
            StoreProvenance::DeploymentWritablePath { path, ownership } => {
                assert_eq!(path, PathBuf::from("/dev/null"));
                assert_eq!(
                    ownership,
                    PathOwnership::ForeignOwnedButWritable,
                    "the weaker of the two answers must be the one reported"
                );
            }
            other => panic!(
                "an external directory does not make a writable file external; got {other:?}"
            ),
        }
        assert!(store.provenance().deployment_rewritable());
    }

    /// `/nix/store` is the configuration a mode-bit check gets wrong, recorded
    /// here because it is the deployment this crate is written for.
    ///
    /// Mode `1775` with group `nixbld` *looks* group-writable, and the store is
    /// a read-only mount, so a `stat`-based predicate and the kernel disagree.
    /// The probe-based predicate asks the kernel. Guarded on the store
    /// existing, because a non-Nix host legitimately has no answer here — and
    /// the preceding test covers the resistant arm on every Linux host, so this
    /// one adds the Nix-specific evidence rather than carrying the claim.
    #[test]
    fn the_nix_store_classifies_as_external_despite_its_mode_bits() {
        let nix = Path::new("/nix/store");
        if !nix.is_dir() {
            assert_eq!(PathOwnership::classify(nix), None, "no /nix/store");
            return;
        }
        assert_eq!(
            PathOwnership::classify(nix),
            Some(PathOwnership::ForeignOwnedAndUnwritable),
            "/nix/store is root-owned and, on a NixOS host, a read-only mount — whatever its \
             mode bits say"
        );
    }
}
