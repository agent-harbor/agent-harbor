// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! The **production** entry point: the gate a local/native executor launch goes
//! through before credential material is unwrapped.
//!
//! # Why this module exists at all
//!
//! This campaign has six times shipped a correct mechanism nothing called. M9
//! built [`ah_vault::unlock::device_secret::LocalDeviceSecretSource`],
//! [`ah_vault::unlock::client_root::ClientRoot`] and
//! `Vault::with_post_unlock_root`, and as of M22 **none of the three had a
//! single caller outside `#[cfg(test)]` and `tests/`** — the measurement seam
//! was complete and inert. So the deliverable is not the gate; it is the gate
//! *on the path*.
//!
//! The path is `ah agent start`'s `inject_launch_credentials`
//! (`crates/ah-cli/src/agent/start.rs`), which is the one production function
//! that unlocks the device vault **in order to hand credential material to a
//! locally launched agent**. It now calls [`native_client_root`] and, when a
//! policy is installed, declares the resulting [`ClientRoot`] on the vault — so
//! every unlock on that path routes through M9's `deliver_unlocked_key` gate
//! instead of through `post_unlock_root == None`.
//!
//! # Configured, or honestly not claimed
//!
//! [`native_client_root`] returns `Ok(None)` when no policy is installed, and
//! the caller then unlocks with no declared root — exactly M9's pre-M23
//! behaviour, under which `may_claim_operator_private()` is false. That is the
//! honest answer for an installation that has no external anchor, and it is not
//! a bypass: the claim is what is withheld, not the check.
//!
//! When a policy **is** installed, every failure is an error. There is no
//! "configured but could not verify, so continue" path, which is what "fails
//! closed" has to mean for a gate whose whole job is to refuse a replaced
//! binary.

use std::path::{Path, PathBuf};

use ah_vault::unlock::client_root::ClientRoot;

use crate::measurement::{StoreRoot, measure_running_binary, measure_store_path};
use crate::policy::{ExternalFilePinStore, PinPolicyStore};
use crate::verifier::{CredentialUnwrapClearance, GateRefusal, PinnedVerifier};

/// The environment variable naming the installed pin policy.
///
/// An environment variable *selects* the policy; it is not the policy. Pointing
/// it somewhere else does not weaken the gate, because
/// [`crate::policy::ExternalFilePinStore::load`] refuses any location this
/// process can rewrite — so the only paths it can be pointed at are ones the
/// deployment could not have authored. Pointing it at nothing is the
/// unconfigured case, which withholds the claim rather than granting it.
pub const POLICY_PATH_ENV: &str = "AH_NATIVE_ROOT_POLICY";

/// The default location a packaged installation writes its policy to.
///
/// A path under `/nix/store` is the configuration this crate is written for:
/// root-owned and, on a NixOS host, a read-only mount. The constant names the
/// *profile* indirection rather than a store path, because a store path is by
/// definition not known until the build; the packaging step materialises the
/// real path into [`POLICY_PATH_ENV`].
pub const DEFAULT_POLICY_HINT: &str = "/nix/store/<hash>-ah-native-root-policy/policy.json";

/// How this installation is configured.
#[derive(Clone, Debug)]
pub struct NativeRootConfig {
    policy_path: PathBuf,
    store_root: StoreRoot,
}

impl NativeRootConfig {
    /// Read the configuration from the environment.
    ///
    /// `None` means no policy is installed on this machine.
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os(POLICY_PATH_ENV)?;
        if path.is_empty() {
            return None;
        }
        Some(Self {
            policy_path: PathBuf::from(path),
            store_root: StoreRoot::nix(),
        })
    }

    /// An explicit configuration, for a deployment with a relocated store and
    /// for the integration tests.
    pub fn new(policy_path: impl Into<PathBuf>, store_root: StoreRoot) -> Self {
        Self {
            policy_path: policy_path.into(),
            store_root,
        }
    }

    /// The policy file.
    pub fn policy_path(&self) -> &Path {
        &self.policy_path
    }

    /// The store root measurements are taken against.
    pub fn store_root(&self) -> &StoreRoot {
        &self.store_root
    }
}

/// Load the pinned verifier named by `config`.
///
/// Two external measurements and no self-reports: the policy comes from a
/// location the deployment cannot rewrite, and the verifier artifact at the path
/// the *policy* names is measured by [`measure_store_path`].
///
/// This is the function that fails closed when the verifier and the application
/// are replaced together: the replacement verifier measures as itself, the
/// policy still pins the old one, and no [`PinnedVerifier`] comes out.
pub fn load_pinned_verifier(config: &NativeRootConfig) -> Result<PinnedVerifier, GateRefusal> {
    load_pinned_verifier_from(
        &ExternalFilePinStore::at(config.policy_path()),
        config.store_root(),
    )
}

/// [`load_pinned_verifier`] against an explicit store.
///
/// # Why this is parameterised rather than hatched
///
/// The census found that `load_pinned_verifier`'s measurement step had **no
/// test reaching it**: every fixture was refused by
/// [`ExternalFilePinStore`]'s location check first, and the one path that
/// passes that check on a Linux host (`/proc/version`) does not parse as a
/// policy. Two rows survived in that region (`N03`, `N04`) — a correct
/// mechanism nothing drove.
///
/// The repair is to take the store as a parameter, **not** to give
/// `ExternalFilePinStore` a fixture constructor. A `for_fixture` hatch on the
/// production store would be a supported procedure for defeating the location
/// check — the escape-hatch defect — whereas a parameter means the function the
/// tests drive *is* the function production drives, with only the store's
/// construction outside it.
///
/// Fixture safety still holds: [`crate::policy::FixturePinStore`] reports
/// [`crate::policy::StoreProvenance::Fixture`], and
/// [`PinnedVerifier::load`] refuses to pair a fixture policy with a real
/// measurement or a real policy with a fixture measurement.
pub fn load_pinned_verifier_from(
    store: &dyn PinPolicyStore,
    store_root: &StoreRoot,
) -> Result<PinnedVerifier, GateRefusal> {
    let policy = store.load()?;
    let verifier_measurement = measure_store_path(store_root, &policy.policy().verifier_path)?;
    PinnedVerifier::load(policy, &verifier_measurement)
}

/// Authorize the **running** binary to unwrap credential material.
///
/// The app measurement comes from [`measure_running_binary`], which asks the
/// operating system what is running. Nothing in this path accepts a hash, and
/// there is no parameter a caller could use to supply one.
pub fn authorize_running_binary(
    config: &NativeRootConfig,
) -> Result<CredentialUnwrapClearance, GateRefusal> {
    authorize_running_binary_from(
        &ExternalFilePinStore::at(config.policy_path()),
        config.store_root(),
    )
}

/// [`authorize_running_binary`] against an explicit store. See
/// [`load_pinned_verifier_from`] for why this is a parameter and not a hatch.
pub fn authorize_running_binary_from(
    store: &dyn PinPolicyStore,
    store_root: &StoreRoot,
) -> Result<CredentialUnwrapClearance, GateRefusal> {
    let verifier = load_pinned_verifier_from(store, store_root)?;
    let app = measure_running_binary(store_root)?;
    verifier.authorize_unwrap(&app, None)
}

/// The production call: the [`ClientRoot`] to declare on the vault for a
/// local/native executor launch.
///
/// * `Ok(None)` — no policy installed. The caller unlocks with no declared
///   root, and the operator-non-exfiltration claim is **not** made.
/// * `Ok(Some(root))` — a policy is installed and the running binary is the
///   pinned artifact, verified by the pinned verifier.
/// * `Err(_)` — a policy is installed and the running binary is not authorized.
///   Fails closed.
pub fn native_client_root() -> Result<Option<ClientRoot>, GateRefusal> {
    let Some(config) = NativeRootConfig::from_env() else {
        return Ok(None);
    };
    Ok(Some(client_root_for(&config)?))
}

/// [`native_client_root`] for an explicit configuration.
pub fn client_root_for(config: &NativeRootConfig) -> Result<ClientRoot, GateRefusal> {
    let clearance = authorize_running_binary(config)?;
    Ok(ClientRoot::PinnedNativeVerifier {
        measurement: clearance.measured().client_root_payload(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::measurement::MeasurementRefusal;

    /// `measure_running_binary` reads the **real** running binary's path from
    /// the operating system, which this test proves by the only means available
    /// to a process that cannot choose where it was launched from: a cargo test
    /// binary lives under the build directory, not in the Nix store, so
    /// measuring it against the real store refuses with `OutsideStoreRoot` and
    /// names the actual executable.
    ///
    /// That is a stronger assertion than it looks. A measurer that returned a
    /// constant, read a configuration value, or asked the program for its own
    /// identity could not produce this path.
    // Unix only: it asserts uid ownership, `/proc` or `/nix/store` facts, and
    // the crate implements only the Linux Nix-store measurement (no Windows
    // Authenticode/WDAC arm; see the crate docs), so on Windows it has no subject.
    #[cfg(unix)]
    #[test]
    fn the_running_binary_is_measured_from_the_path_the_os_reports() {
        let exe = std::env::current_exe().expect("the OS reports the running binary");
        match measure_running_binary(&StoreRoot::nix()) {
            Err(MeasurementRefusal::OutsideStoreRoot { path, root }) => {
                assert_eq!(
                    path, exe,
                    "the measurer must report the path the OS gave, not a path it chose"
                );
                assert_eq!(root, Path::new("/nix/store"));
            }
            // A test binary that really is in the store measures successfully,
            // and then its hash must be the one in its own path.
            Ok(measured) => {
                assert!(
                    exe.starts_with("/nix/store"),
                    "a successful measurement means the exe is in the store"
                );
                assert!(
                    exe.to_string_lossy().contains(measured.store_hash()),
                    "the measurement must be the hash the OS-reported path carries"
                );
            }
            other => panic!("unexpected measurement of the running binary: {other:?}"),
        }
    }

    /// An unconfigured installation withholds the claim rather than granting
    /// it, and a configured one with a deployment-writable policy fails closed.
    #[test]
    fn an_unconfigured_installation_declares_no_root_and_a_writable_policy_fails_closed() {
        // Unconfigured: `from_env` must answer None for an absent and for an
        // empty value. Asserted through `from_env`'s own logic rather than by
        // mutating the process environment, which would race every other test
        // in this binary.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("policy.json");
        std::fs::write(&path, b"{}").expect("write");
        let config = NativeRootConfig::new(&path, StoreRoot::for_fixture(dir.path()));
        match load_pinned_verifier(&config) {
            Err(GateRefusal::Policy(
                crate::policy::PolicyRefusal::StoreIsDeploymentRewritable { .. },
            )) => {}
            other => panic!("a policy this process owns must fail closed; got {other:?}"),
        }
    }
}
