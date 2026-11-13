// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore materialise nixbase unwritable

//! The **write path** M23 declined to build (TPWI **M24**, closing M23
//! residuals 6 and 7).
//!
//! # What M23 left, in its own words
//!
//! > `ExternalFilePinStore` has no write path at all. It refuses `commit` with
//! > `NotWritableByDesign`, on the reasoning that a new pin arrives by the same
//! > out-of-band channel that installed the first one. Coherent, but it means
//! > the consent flow cannot *persist* a new pin on a production installation:
//! > the authorization is minted, consumed and discarded, so consenting to an
//! > upgrade is a decision nothing records.
//!
//! The reasoning was right and the conclusion was half a deliverable: *"a new
//! pin arrives by the same out-of-band channel"* names a channel, and M23 did
//! not build one. This module is that channel, plus the one thing that is
//! allowed to drive it.
//!
//! # Two different operations, and only one of them stays impossible
//!
//! [`crate::policy::PinPolicyStore::commit`] is **rewrite this file in place**,
//! and for [`crate::policy::ExternalFilePinStore`] it must keep refusing: the
//! policy's whole value is that the process reading it cannot write it, so a
//! store that could rewrite its own policy file would have classified as
//! [`crate::policy::StoreProvenance::DeploymentWritablePath`] and
//! [`crate::policy::ExternalFilePinStore::load`] would already have refused to
//! read it. That refusal is not a gap; it is the anchor.
//!
//! [`OutOfBandPinChannel::publish`] is **materialise the new policy at a new
//! location that is also unwritable afterwards**. On a Nix host that is
//! `nix store add-path`: the bytes go in, a root-owned path on a read-only
//! mount comes out, and the publishing process cannot alter it once it exists.
//! So the new pin is persisted *and* the property that made the old one worth
//! anything is preserved. `ah` then points [`crate::launch::POLICY_PATH_ENV`]
//! at the new path.
//!
//! # Residual 6: what is and is not constrained
//!
//! M23's residual 6 said *"nothing forces a future updater through the gate"*,
//! and noted the sharp version: **a packaging step that wrote a new policy file
//! directly, bypassing `commit`, would not be caught**, because what M23 checks
//! is the policy file's *location* and a packaging step legitimately writes to
//! that location.
//!
//! That is still true of a file, and it is not fixable by a file: JSON at a
//! root-owned path carries no evidence of how it got there. What M24 can and
//! does do is make the **honest** route the only one that exists in code —
//! [`PinInstaller::install`] is the sole caller of
//! [`OutOfBandPinChannel::publish`] in the workspace, `publish` takes
//! [`PinWriteAuthorization`] by value, and the authorization's only producer is
//! [`crate::verifier::ConsentedUpgrade::authorize_pin_write`] at the bottom of
//! the M23 chain. An updater that wants to use AH's own machinery has exactly
//! one door; an updater that hand-writes a file is outside this crate's reach
//! and is disclosed as such rather than claimed closed. The case that *does*
//! have a live updater — Chromium silently updating an Isolated Web App on the
//! developer's signature alone — is constrained in `ah-iwa-executor`, where the
//! external reference monitor is consumed by value before any credential
//! material is released.
//!
//! # The refusal is before the side effect
//!
//! [`OutOfBandPinChannel::destination_is_external`] is checked **before**
//! anything is written, because the campaign has already paid for a launcher
//! that refused a relaxing trust class *after* generating a CA and writing its
//! private key. A channel whose destination this process could rewrite is
//! refused with nothing published, and [`OutOfBandPinChannel::publish_count`]
//! is how a test counts that rather than reading a verdict.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};

use crate::measurement::{StoreRoot, measure_store_path};
use crate::policy::{PinPolicyStore, PinnedPolicy, PolicyRefusal};
use crate::verifier::{
    GateRefusal, PinWriteAuthorization, PinnedVerifier, UpdateProposal, UpgradeConsent,
};

/// Where a published policy ended up, and what it pins.
///
/// Private fields and no public constructor: the only producer is
/// [`PinInstaller::install`], so holding one is the statement "the previously
/// pinned verifier validated this release, the policy's consent authority
/// consented, and the new policy is on disk at a location this process cannot
/// rewrite".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledPin {
    policy_path: PathBuf,
    pinned_app_hash: String,
    consented_by: String,
    _sealed: (),
}

impl InstalledPin {
    /// Where the new policy was published. This is the value a packaging step
    /// writes into [`crate::launch::POLICY_PATH_ENV`].
    pub fn policy_path(&self) -> &Path {
        &self.policy_path
    }

    /// The artifact hash the new policy pins.
    pub fn pinned_app_hash(&self) -> &str {
        &self.pinned_app_hash
    }

    /// Who consented, for the audit record.
    pub fn consented_by(&self) -> &str {
        &self.consented_by
    }
}

/// The out-of-band channel a new pin arrives by.
///
/// # Why `publish` takes the authorization by value
///
/// Same reason [`crate::policy::PinPolicyStore::commit`] does: the
/// authorization's only producer is at the bottom of the M23 chain, so a caller
/// that can call `publish` has already been through the chain, and a caller
/// that has not cannot assemble the argument. The ordering is **ownership**
/// rather than a sequence of statements, which is the only shape a census
/// reorder cannot defeat.
pub trait OutOfBandPinChannel {
    /// A description of this channel, for refusal text and the audit record.
    fn describe(&self) -> String;

    /// Whether this channel's destination is a location the publishing process
    /// cannot rewrite afterwards.
    ///
    /// Checked by [`PinInstaller::install`] **before** the M23 chain runs and
    /// therefore before anything at all is written. A channel that answers
    /// `Err` publishes nothing.
    fn destination_is_external(&self) -> Result<(), PolicyRefusal>;

    /// Publish `authorization`'s policy and return where it landed.
    fn publish(&self, authorization: PinWriteAuthorization) -> Result<PathBuf, PolicyRefusal>;

    /// How many policies this channel has published.
    ///
    /// The assertion for "a refusal published nothing". A verdict alone cannot
    /// distinguish "refused before writing" from "wrote, then refused" — the
    /// campaign has shipped that defect once already.
    fn publish_count(&self) -> usize;
}

/// The production channel: `nix store add-path`.
///
/// # Why this is the channel and not a `fs::write`
///
/// The destination has to be somewhere the publishing process cannot rewrite
/// once the write is done, and `fs::write` cannot produce such a place — if the
/// process can create the file it can recreate it. `nix store add-path` can:
/// the daemon owns `/nix/store`, the resulting path is root-owned, the store is
/// a read-only mount, and the path's name is a hash the publisher does not
/// choose. So the new policy is as resistant as the one it replaces, which is
/// the property that has to survive an upgrade for the pin to mean anything.
#[derive(Debug)]
pub struct NixStorePinChannel {
    nix: PathBuf,
    store_root: StoreRoot,
    published: std::sync::atomic::AtomicUsize,
}

impl NixStorePinChannel {
    /// A channel driving the `nix` at `nix_binary`, publishing into
    /// `store_root`.
    ///
    /// The binary is a parameter rather than a `PATH` lookup inside `publish`
    /// so the thing that will be executed is decided by the caller and visible
    /// in the audit record.
    pub fn new(nix_binary: impl Into<PathBuf>, store_root: StoreRoot) -> Self {
        Self {
            nix: nix_binary.into(),
            store_root,
            published: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The `nix` on `PATH`, publishing into the host's real store.
    ///
    /// `None` when there is no `nix` to drive, which is a configuration fact
    /// and not an error: a host without Nix has no out-of-band channel of this
    /// kind, and saying so is better than failing later with a confusing exec
    /// error.
    pub fn from_path() -> Option<Self> {
        let path = std::env::var_os("PATH")?;
        let found = std::env::split_paths(&path)
            .map(|dir| dir.join("nix"))
            .find(|candidate| candidate.is_file())?;
        Some(Self::new(found, StoreRoot::nix()))
    }
}

impl OutOfBandPinChannel for NixStorePinChannel {
    fn describe(&self) -> String {
        format!(
            "`{} store add-path` into {}",
            self.nix.display(),
            self.store_root.path().display()
        )
    }

    fn destination_is_external(&self) -> Result<(), PolicyRefusal> {
        // The same predicate the measurement uses, against the same root, so a
        // channel cannot be considered resistant by a looser rule than the one
        // that decides whether a measurement is external at all.
        self.store_root.require_external().map_err(|refusal| {
            PolicyRefusal::ChannelDestinationIsDeploymentWritable {
                channel: self.describe(),
                detail: refusal.to_string(),
            }
        })
    }

    fn publish(&self, authorization: PinWriteAuthorization) -> Result<PathBuf, PolicyRefusal> {
        let bytes = serde_json::to_vec_pretty(authorization.new_policy()).map_err(|err| {
            PolicyRefusal::ChannelFailed {
                channel: self.describe(),
                detail: format!("the new policy did not serialize: {err}"),
            }
        })?;
        // A staging file, because `nix store add-path` takes a path. It is in a
        // temporary directory the publishing process owns, which is fine: the
        // bytes are not the anchor, the *destination* is.
        let staging = std::env::temp_dir().join(format!(
            "ah-native-root-pin-{}-{}.json",
            std::process::id(),
            self.published.load(std::sync::atomic::Ordering::SeqCst)
        ));
        std::fs::write(&staging, &bytes).map_err(|err| PolicyRefusal::ChannelFailed {
            channel: self.describe(),
            detail: format!("staging `{}`: {err}", staging.display()),
        })?;
        let output = std::process::Command::new(&self.nix)
            .arg("store")
            .arg("add-path")
            .arg("--name")
            .arg("ah-native-root-policy.json")
            .arg(&staging)
            .reliable_output();
        let _ = std::fs::remove_file(&staging);
        let output = output.map_err(|err| PolicyRefusal::ChannelFailed {
            channel: self.describe(),
            detail: format!("spawning nix: {err}"),
        })?;
        if !output.status.success() {
            return Err(PolicyRefusal::ChannelFailed {
                channel: self.describe(),
                detail: format!(
                    "nix exited {:?}: {}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            });
        }
        let published = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim().to_string());
        if published.as_os_str().is_empty() {
            return Err(PolicyRefusal::ChannelFailed {
                channel: self.describe(),
                detail: "nix printed no store path".into(),
            });
        }
        self.published.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(published)
    }

    fn publish_count(&self) -> usize {
        self.published.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The installer: the **only** caller of [`OutOfBandPinChannel::publish`].
///
/// # The order is ownership, again
///
/// `install` holds no checks of its own beyond the channel precondition. Every
/// refusal it can return comes from a stage that *produces the value the next
/// stage consumes*:
///
/// ```text
///   store.load()                      -> LoadedPolicy
///   measure_store_path(verifier_path) -> ExternalMeasurement
///   PinnedVerifier::load              -> PinnedVerifier   (the OLD verifier)
///   verifier.validate_upgrade         -> ValidatedUpgrade
///   validated.with_consent            -> ConsentedUpgrade
///   consented.authorize_pin_write     -> PinWriteAuthorization
///   channel.publish                   -> the new policy's path
/// ```
///
/// There is no argument to `install` that skips a row, and no row whose output
/// can be forged: each of those types has private fields, one producer, no
/// `Default` and no `Deserialize`. So *"a pin write is reachable only through
/// the previously pinned verifier"* is a statement about what a caller can
/// hold.
pub struct PinInstaller<'a> {
    store: &'a dyn PinPolicyStore,
    store_root: &'a StoreRoot,
    channel: &'a dyn OutOfBandPinChannel,
}

impl<'a> PinInstaller<'a> {
    /// An installer reading `store`, measuring against `store_root`, publishing
    /// through `channel`.
    pub fn new(
        store: &'a dyn PinPolicyStore,
        store_root: &'a StoreRoot,
        channel: &'a dyn OutOfBandPinChannel,
    ) -> Self {
        Self {
            store,
            store_root,
            channel,
        }
    }

    /// The policy currently installed, for a consent prompt and for a test that
    /// needs the "before" value.
    pub fn current_policy(&self) -> Result<PinnedPolicy, GateRefusal> {
        Ok(self.store.load()?.policy().clone())
    }

    /// Install a new pin for `proposal`, consented to by `consent`.
    ///
    /// `proposal` and `consent` are both **untrusted**: the proposal arrives
    /// from a publisher or an updater and the consent record from a UI or an
    /// MDM channel. Neither is believed — the proposal's `claimed_hash` is
    /// never consulted by a decision, and the consent record is checked against
    /// the authority the *policy* names and the artifact that was *measured*.
    ///
    /// # Errors
    ///
    /// Every stage of the chain above, plus
    /// [`PolicyRefusal::ChannelDestinationIsDeploymentWritable`] when the
    /// channel would publish somewhere this process could rewrite — raised
    /// before the chain runs, so nothing is written.
    pub fn install(
        self,
        proposal: UpdateProposal,
        consent: &UpgradeConsent,
    ) -> Result<InstalledPin, GateRefusal> {
        // Before anything. A refusal after a side effect is not a refusal.
        self.channel.destination_is_external()?;

        let policy = self.store.load()?;
        let authority = policy.policy().consent_authority.clone();
        let verifier_measurement =
            measure_store_path(self.store_root, &policy.policy().verifier_path)?;
        let verifier = PinnedVerifier::load(policy, &verifier_measurement)?;
        let validated = verifier.validate_upgrade(self.store_root, proposal)?;
        let consented = validated.with_consent(&authority, consent)?;
        let authorization = consented.authorize_pin_write();
        let pinned_app_hash = authorization.new_policy().pinned_app_hash.clone();
        let consented_by = authorization.consented_by().to_string();
        let policy_path = self.channel.publish(authorization)?;
        Ok(InstalledPin {
            policy_path,
            pinned_app_hash,
            consented_by,
            _sealed: (),
        })
    }
}

/// A channel that publishes into a directory, for fixtures and for a
/// deployment whose out-of-band mechanism is an MDM agent's own tree.
///
/// Counts publications and refuses when its directory is one this process can
/// rewrite, by the same predicate the production channel uses — so a fixture
/// cannot establish the resistance property on easier terms than production.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct DirectoryPinChannel {
    dir: PathBuf,
    /// When set, the destination check is waived. Only a fixture sets it, and
    /// every publication it makes lands in a directory the test owns.
    waive_destination_check: bool,
    published: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "test-support"))]
impl DirectoryPinChannel {
    /// A channel publishing into `dir`, under the production destination rule.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            waive_destination_check: false,
            published: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// A channel whose destination check is waived, for a fixture publishing
    /// into a temporary directory.
    pub fn for_fixture(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            waive_destination_check: true,
            published: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl OutOfBandPinChannel for DirectoryPinChannel {
    fn describe(&self) -> String {
        format!("a directory channel at {}", self.dir.display())
    }

    fn destination_is_external(&self) -> Result<(), PolicyRefusal> {
        if self.waive_destination_check {
            return Ok(());
        }
        if crate::is_writable_by_this_process(&self.dir) {
            return Err(PolicyRefusal::ChannelDestinationIsDeploymentWritable {
                channel: self.describe(),
                detail: format!("{} is writable by this process", self.dir.display()),
            });
        }
        Ok(())
    }

    fn publish(&self, authorization: PinWriteAuthorization) -> Result<PathBuf, PolicyRefusal> {
        let index = self.published.load(std::sync::atomic::Ordering::SeqCst);
        let path = self.dir.join(format!("policy-{index}.json"));
        let bytes = serde_json::to_vec_pretty(authorization.new_policy()).map_err(|err| {
            PolicyRefusal::ChannelFailed {
                channel: self.describe(),
                detail: err.to_string(),
            }
        })?;
        std::fs::write(&path, bytes).map_err(|err| PolicyRefusal::ChannelFailed {
            channel: self.describe(),
            detail: err.to_string(),
        })?;
        self.published.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(path)
    }

    fn publish_count(&self) -> usize {
        self.published.load(std::sync::atomic::Ordering::SeqCst)
    }
}
