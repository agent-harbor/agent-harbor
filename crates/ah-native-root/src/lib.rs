// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! # `ah-native-root` — the non-replaceable native root of trust
//!
//! TPWI **M23** (`local_native_operator_private`). In v0 the local/native
//! executor is the **only** executor the operator-non-exfiltration claim applies
//! to, and only under this gate.
//!
//! ## The failure mode this crate exists to make impossible
//!
//! > Reproducibility and pinning are meaningless without a root of trust AH
//! > cannot silently replace: otherwise a targeted release, or a silent
//! > auto-update, ignores the previous pin, **self-reports an acceptable hash**,
//! > and still unlocks credentials, collapsing the claim into self-attestation.
//!
//! So the single thing that must not happen is **the measured thing reporting
//! its own measurement**. Everything below follows from refusing that:
//!
//! * [`measurement`] has two deliberately non-convertible types.
//!   [`measurement::ExternalMeasurement`] is produced only by reading a path the
//!   OS supplied; [`measurement::SelfReportedHash`] is what an artifact claims
//!   and has **no route** to the first — no `From`, no `TryFrom`, and no
//!   constructor on `ExternalMeasurement` that takes a string.
//! * [`log`] verifies RFC 6962 inclusion against a checkpoint held **locally**,
//!   reusing M13's implementation rather than adding a second one.
//! * [`policy`] measures whether the policy's location resists the deployment,
//!   with a probe rather than with mode-bit reasoning.
//! * [`verifier`] makes the upgrade ordering **ownership** rather than sequence:
//!   each stage consumes the previous stage's value, and every one of those
//!   values has private fields and exactly one producer.
//! * [`device_secret`] implements M9's `LocalDeviceSecretSource`, binding the
//!   secret to the measured artifact so a different binary derives a different
//!   secret.
//! * [`launch`] is the production entry point, called from `ah agent start`.
//!
//! ## Deliverables: what is met, and what is qualified
//!
//! The honest accounting, because a root of trust whose limits are unstated is
//! worse than one with known limits.
//!
//! ### Met on a Linux/Nix host
//!
//! * **Transparency-log inclusion for every release**, content-addressed
//!   publication, a user/org-pinned artifact hash, explicit upgrade consent —
//!   [`log`], [`policy::PinnedPolicy`], [`verifier::UpgradeConsent`].
//! * **External measurement, never self-report**, via the Nix store path. A
//!   store path's hash component is assigned by the build system, the artifact
//!   cannot change it, `/nix/store` is root-owned and a read-only mount on a
//!   NixOS host, and the path comes from `/proc/self/exe` rather than from the
//!   program. See [`measurement`].
//! * **The old, trusted verifier gates the upgrade** — [`verifier`], structurally.
//! * **Pin and verifier policy stored where an AH deployment cannot rewrite
//!   them**, for the store-resident / root-owned / MDM case, with the resistance
//!   *measured* by [`policy::PathOwnership::classify`] rather than assumed.
//! * **`local_device_secret`** — [`device_secret::MeasuredNativeRoot`], which is
//!   the implementation M9's seam names M23 as the owner of. Before this
//!   milestone the seam had **no implementation that releases a secret** and no
//!   production caller; the one non-`#[cfg(test)]` implementation that did
//!   exist, `WebOriginDeviceSecretSource`, refuses unconditionally. See
//!   [`device_secret`] for why that distinction is stated rather than rounded
//!   off.
//!
//! ### QUALIFIED
//!
//! * **macOS `codesign`/notarization plus launch constraints** and **Windows
//!   Authenticode plus WDAC**: not implemented. There is no
//!   `MeasurementKind::MacOsCodesign` or `WindowsAuthenticode` arm, because an
//!   arm no constructor can produce is a published constant claiming a case is
//!   handled. Those platforms get an arm and a measurer in the same change.
//!   What *is* modelled on their behalf is the policy's
//!   `required_signing_identity` and the signing identity's place in the
//!   device-secret derivation context, so adding a measurer does not change the
//!   key schedule.
//! * **The uid half of the resistance predicate is `/proc`-based**, so it is
//!   Linux-only like the measurement. [`current_uid`] reads
//!   `/proc/self/status` and answers `u32::MAX` where `/proc` is absent, which
//!   means [`policy::PathOwnership::classify`] cannot reach its
//!   `OwnedByThisUser` arm off Linux: a path the deployment owns is reported as
//!   `ForeignOwnedButWritable` instead. Both answers are
//!   `is_external() == false`, so no gate decision changes — the describe()
//!   text does. This is the deliberate fail-closed reading stated on
//!   [`current_uid`], recorded here rather than left to be rediscovered from a
//!   macOS test failure.
//! * **Linux dm-verity/IMA**: not implemented. The Nix store path is the Linux
//!   mechanism this crate uses, and it is an *input* hash plus an immutable
//!   location rather than a per-block content attestation.
//! * **TPM/secure-enclave policy for the pin store**: **no TPM is present on the
//!   development host** — `/dev/tpm0` and `/dev/tpmrm0` are both absent — so
//!   nothing about a TPM is claimed or tested here. `ah-vault` already has a
//!   TPM sealing backend behind its `tpm` feature; binding the pin policy to a
//!   TPM policy is a residual, not a deliverable this milestone met.
//! * **Keystore release bound to the measured hash**: the binding is
//!   **cryptographic, not OS-enforced**. On Linux without a TPM no mechanism
//!   refuses a keystore read to an unmeasured process, so a replaced binary that
//!   extracts the seed and derives with the pinned hash instead of its own
//!   measurement gets the right answer. See [`device_secret`] for the full
//!   statement.
//! * **Auto-updaters and package managers are constrained to this path**: there
//!   is **no `ah` self-updater to constrain** — `ah update`, `ah upgrade` and
//!   `ah self-update` do not exist, and updating the binary is a package-manager
//!   operation (`install/install.sh` installs the native packages, or the
//!   NixOS module on NixOS). The constraint is therefore
//!   expressed as the *only* route to a pin write
//!   ([`verifier::PinWriteAuthorization`], which
//!   [`policy::PinPolicyStore::commit`] and
//!   [`installer::OutOfBandPinChannel::publish`] both take by value), not as a
//!   modification to an updater that does not exist. M24 closes the half of
//!   this that was reachable: [`installer`] is the write path M23 declined to
//!   build, and it publishes to a location the publishing process cannot
//!   subsequently rewrite.
//! * **A Rust type is not a boundary against code in the same binary.** If the
//!   replacement *is* the AH binary it can decline to call any of this. The
//!   external measurement is what makes that useless rather than the types; see
//!   [`verifier`]'s closing section.
//! ### Closed by M24 (was QUALIFIED in M23)
//!
//! * **The fixture surface is no longer in a default build** (M23 residual 8).
//!   M23 compiled `test_support` unconditionally, so
//!   `NativeRootFixture::measure(&self, hash: &str) -> ExternalMeasurement` was
//!   a `pub` route from a caller-chosen hash string into the measurement type,
//!   contained only by the `is_fixture` stamp plus three deletable runtime
//!   cross-checks. M24 puts `test_support`, `StoreRoot::for_fixture` and
//!   `policy::FixturePinStore` behind a `test-support` feature with `tempfile`
//!   optional, so in the build that ships as `ah` **no value of
//!   `ExternalMeasurement` with `is_fixture() == true` can be constructed at
//!   all** and the containment is structural rather than enforced by three
//!   `if`s. Gating `test_support` alone would *not* have delivered that, because
//!   `StoreRoot::for_fixture` plus three lines of `mkdir` reaches the same
//!   place; that is why the constructor that stamps a measurement is gated too.
//!   Asserted from a build, by
//!   `t_the_native_root_fixture_is_not_in_a_default_build`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod device_secret;
pub mod installer;
pub mod launch;
pub mod log;
pub mod measurement;
pub mod policy;
pub mod verifier;

/// Fixtures for driving the gate. **Not in a default build** — see
/// [`crate::measurement::ExternalMeasurement`] and M24's
/// `t_the_native_root_fixture_is_not_in_a_default_build`.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

/// Whether this process can change what is at `path`, answered by **attempting
/// it** rather than by reasoning about permissions.
///
/// One definition for the whole crate, because this predicate is the hinge of
/// two separate deliverables — whether a store path is a measurement and whether
/// a policy location resists the deployment — and two copies would be two
/// instruments nobody calibrated against each other.
///
/// Reasoning from mode bits instead is wrong in three independent ways on the
/// development host alone:
///
/// * `/nix/store` is mode `1775` with group `nixbld`, so a mode check answers
///   "writable" or "not writable" depending on the caller's supplementary
///   groups;
/// * `/nix/store` is a **read-only mount**, so the mode bits are irrelevant to
///   the real answer;
/// * the filesystem has `posixacl`, so `stat` is not the whole permission story.
///
/// For a directory the probe creates an entry; for a file it opens for **append**
/// (never truncating), so the probe cannot destroy the thing it is asking about.
/// A path that cannot be stat'ed answers `false`.
pub(crate) fn is_writable_by_this_process(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.is_dir() {
        let probe = path.join(".ah-native-root-writability-probe");
        return match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
            Ok(file) => {
                drop(file);
                // Best effort: if removal fails the probe file is harmless and
                // the answer — writable — is already established.
                let _ = std::fs::remove_file(&probe);
                true
            }
            // A probe leaked by a previous run still proves writability.
            // Everything else (`PermissionDenied`, `ReadOnlyFilesystem`,
            // `NotFound`) means it is not writable.
            Err(err) => err.kind() == std::io::ErrorKind::AlreadyExists,
        };
    }
    std::fs::OpenOptions::new().append(true).open(path).is_ok()
}

/// The calling process's effective uid.
///
/// One definition for the whole crate: the measurement module and the policy
/// module both need it, and two readings of `/proc/self/status` would be two
/// chances to disagree about which field is the real uid.
///
/// Reads the **real** uid (the first field of `Uid:`), and answers `u32::MAX` if
/// `/proc` is unavailable — a value that is visibly not a uid rather than a
/// plausible wrong one, so a downstream comparison cannot silently succeed.
pub(crate) fn current_uid() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:")?.split_whitespace().next()?.parse().ok())
        })
        .unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    /// The uid reader agrees with the one the kernel reports through another
    /// file, which is the only check available that is not the reader checking
    /// itself.
    ///
    /// `/proc/self/status`'s `Uid:` line and the owner of `/proc/self` are two
    /// independently maintained answers to "who is this process", so agreeing
    /// is evidence rather than a tautology.
    ///
    /// Linux only: both sources ARE `/proc`, which only Linux has.
    /// `MetadataExt::uid` is `std::os::unix`-only and Windows has neither
    /// `/proc` nor numeric uids, so the test has no subject there and previously
    /// stopped the crate's test target from compiling at all on Windows. On
    /// macOS `/proc` is absent, so `current_uid` answers `u32::MAX` by design
    /// (see its docs) and this test would assert against that deliberate
    /// fail-closed value.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_uid_reader_agrees_with_an_independent_source() {
        use std::os::unix::fs::MetadataExt;
        let from_status = super::current_uid();
        assert_ne!(from_status, u32::MAX, "/proc/self/status must be readable");
        let from_proc_owner = std::fs::metadata("/proc/self").expect("/proc/self").uid();
        assert_eq!(from_status, from_proc_owner);
    }
}
