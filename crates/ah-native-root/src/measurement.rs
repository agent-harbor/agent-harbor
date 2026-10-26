// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! **External** measurement of a native artifact — never a self-report (TPWI
//! **M23** deliverable 2).
//!
//! # The one thing that must not happen
//!
//! The milestone exists because of a single failure mode, stated in the ledger:
//! a targeted release or a silent auto-update *"ignores the previous pin,
//! self-reports an acceptable hash, and still unlocks credentials, collapsing
//! the claim into self-attestation."*
//!
//! So the measured thing must not be the thing that reports the measurement.
//! This module makes that a property of the type system rather than of a
//! reviewer's attention, with two types that are deliberately not convertible:
//!
//! * [`ExternalMeasurement`] — produced **only** by reading a path the operating
//!   system handed us. Private fields, no public constructor, no `Default`, no
//!   `Deserialize`. Nothing a candidate binary says can produce one.
//! * [`SelfReportedHash`] — what a release manifest, an auto-updater or a
//!   candidate binary *claims*. It is `Deserialize`, because it arrives over the
//!   wire, and it has **no path at all** to an [`ExternalMeasurement`]: there is
//!   no `From`, no `TryFrom`, no `into_external`, and no constructor on
//!   `ExternalMeasurement` that takes a hash string.
//!
//! The authorization decision in [`crate::verifier`] takes an
//! `&ExternalMeasurement`. A self-report is therefore not *rejected by a check*
//! — it is unable to be presented. A check can be deleted; this cannot.
//!
//! # Why a Nix store path is a real measurement on Linux
//!
//! The platform options the spec lists are macOS `codesign`/notarization plus
//! launch constraints, Windows Authenticode plus WDAC, and on Linux
//! dm-verity/IMA **or a Nix store path**. The last one is the one this crate
//! implements, and it is a better fit than it first looks:
//!
//! * A store path's 32-character hash component is assigned by Nix **at build
//!   time, from the derivation's inputs**. The artifact does not choose it and
//!   cannot change it: renaming the directory changes the measurement, which is
//!   exactly the behaviour wanted.
//! * `/nix/store` is root-owned and, on a NixOS host, a **read-only mount**. A
//!   process running as the deployment's user cannot rewrite the bytes at a
//!   store path, so the path's name continues to describe its contents.
//! * The path comes from the OS, not from the program: [`measure_running_binary`]
//!   resolves `std::env::current_exe()` (`/proc/self/exe` on Linux), which the
//!   kernel answers.
//!
//! What this does **not** give, stated plainly because the distinction is the
//! milestone's whole subject: the store-path hash is an *input* hash, not a
//! digest of the output bytes. It binds the artifact to the derivation that
//! built it and to an immutable location, not to a re-hashable content address.
//! A host that mounts `/nix/store` writable, or a user in the `nixbld` group,
//! weakens it to the strength of the filesystem's permissions — which is why
//! [`StoreRoot::require_external`] checks the mount and the ownership rather
//! than trusting the path's shape.
//!
//! macOS `codesign`/notarization and Windows Authenticode/WDAC are **not**
//! implemented here. See [`MeasurementKind`] for the enumeration and
//! `crate::lib` for the qualification.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Length of a Nix store path's hash component, in characters.
///
/// Nix truncates the derivation hash to 160 bits and encodes it in its own
/// base-32 alphabet, which is 32 characters. This is a property of the Nix store
/// format, not a parameter of ours.
pub const STORE_HASH_LEN: usize = 32;

/// The Nix base-32 alphabet, in order.
///
/// `e`, `o`, `u` and `t` are **absent** by design — Nix omits them so a hash
/// cannot spell a word. Transcribed from the alphabet Nix uses rather than
/// derived from our own encoder, so a mis-transcription is a visible difference
/// against the upstream definition rather than a self-consistent error.
/// <https://github.com/NixOS/nix/blob/master/src/libutil/hash.cc>
pub const NIX_BASE32_ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

/// Which platform mechanism produced a measurement.
///
/// Every arm names a mechanism that is **implemented**. There is deliberately no
/// `MacOsCodesign` or `WindowsAuthenticode` arm: an arm whose constructor is
/// unreachable is a published constant claiming a case is handled, which is the
/// dead-label defect. When those platforms are implemented they get an arm and a
/// measurer in the same change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MeasurementKind {
    /// A Nix store path: the hash component of an immutable, root-owned store
    /// entry, assigned by the build system.
    NixStorePath,
}

impl MeasurementKind {
    /// A short, stable identifier for the audit record and for
    /// [`ah_vault::unlock::client_root::ClientRoot::PinnedNativeVerifier`]'s
    /// `measurement` payload.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NixStorePath => "nix-store-path",
        }
    }
}

/// Why a measurement could not be taken.
///
/// Every arm is a refusal to *produce* an [`ExternalMeasurement`]. None of them
/// is "the measurement did not match": matching is [`crate::verifier`]'s
/// business, and keeping the two separate is what makes
/// `t_native_self_reported_hash_rejected` able to attribute its refusals.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum MeasurementRefusal {
    /// The path is not inside the configured store root.
    #[error(
        "`{path}` is not inside the store root `{root}`: a measurement is the name the store \
         assigned, so a path outside the store has no externally assigned name to read"
    )]
    OutsideStoreRoot {
        /// The path offered.
        path: PathBuf,
        /// The store root it had to be under.
        root: PathBuf,
    },
    /// The path's first component under the store root is not a store entry
    /// name (`<32 nixbase32 chars>-<name>`).
    #[error(
        "`{component}` is not a store entry name: a measurement needs a {STORE_HASH_LEN}-character \
         nixbase32 hash component followed by `-<name>`"
    )]
    NotAStoreEntryName {
        /// The component that failed to parse.
        component: String,
    },
    /// The hash component contains a character outside the Nix base-32 alphabet.
    #[error(
        "the hash component `{hash}` contains `{bad}`, which is not in the nixbase32 alphabet \
         (`e`, `o`, `u` and `t` are deliberately absent from it)"
    )]
    NotNixBase32 {
        /// The hash component offered.
        hash: String,
        /// The first offending character.
        bad: char,
    },
    /// The path does not exist, or could not be stat'ed.
    #[error("`{path}` could not be measured: {detail}")]
    Unreadable {
        /// The path offered.
        path: PathBuf,
        /// The OS error.
        detail: String,
    },
    /// The store root is writable by the process asking for the measurement, so
    /// the name no longer describes the contents.
    ///
    /// This is the refusal that makes a store path a *measurement* rather than a
    /// naming convention. A deployment that can rewrite the bytes at
    /// `/nix/store/<hash>-ah` can make any binary measure as the pinned one.
    #[error(
        "the store root `{root}` is writable by this process (uid {uid}): a store path only \
         measures an artifact while the deployment cannot rewrite the bytes it names"
    )]
    StoreRootIsDeploymentWritable {
        /// The store root.
        root: PathBuf,
        /// The uid that can write it.
        uid: u32,
    },
    /// `std::env::current_exe()` failed, so the OS did not tell us what is
    /// running.
    #[error(
        "the operating system did not report the running binary's path ({detail}): without it \
         the only available answer would be the binary's own claim about itself, which is the \
         self-attestation this milestone exists to refuse"
    )]
    RunningBinaryUnknown {
        /// The OS error.
        detail: String,
    },
}

/// A hash a binary, a release manifest or an auto-updater **claims**.
///
/// # This type is the attacker's half of the milestone
///
/// It is `Deserialize` because it arrives over the wire inside an update
/// proposal, and it is `pub` because refusing to model it would just mean the
/// claim arrives as a bare `String`. What it does **not** have is any route to
/// an [`ExternalMeasurement`]:
///
/// * no `From`/`TryFrom`/`Into` impl in either direction;
/// * no `ExternalMeasurement` constructor that takes a hash, a string, or a
///   `SelfReportedHash`;
/// * no `ExternalMeasurement::new`, no `Default`, no `Deserialize`.
///
/// So the authorization path — which takes an `&ExternalMeasurement` — cannot be
/// handed one of these, and a test for "a self-reported hash does not unlock"
/// is testing a property of the program's shape rather than the presence of an
/// `if`.
///
/// The claim is still *carried*, into the audit record and into
/// [`ExternalMeasurement::contradicts`], because an updater whose manifest lies
/// about its own artifact is worth reporting even though the lie is inert.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SelfReportedHash {
    /// The hash the artifact says it has.
    claimed: String,
}

impl SelfReportedHash {
    /// Record a claim. Infallible and non-validating on purpose: this is the
    /// point at which the value is least trusted, and a constructor that
    /// *checked* the claim would be the first step toward believing it.
    pub fn new(claimed: impl Into<String>) -> Self {
        Self {
            claimed: claimed.into(),
        }
    }

    /// The claimed hash, for the audit record. Named so a reader of a call site
    /// can see that what is being used is a claim.
    pub fn claimed(&self) -> &str {
        &self.claimed
    }
}

impl fmt::Display for SelfReportedHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (self-reported, carries no authority)", self.claimed)
    }
}

/// A store root, together with the check that makes paths under it measurable.
///
/// Carrying the root as a value rather than hard-coding `/nix/store` is what
/// lets the tests drive the **failing** case: a store root in a temporary
/// directory is writable by the test process, so
/// [`MeasurementRefusal::StoreRootIsDeploymentWritable`] is reachable without
/// needing root on the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoreRoot {
    root: PathBuf,
    /// When `true`, `require_external` skips the writability check.
    ///
    /// Only [`StoreRoot::for_fixture`] sets it, it is `pub(crate)`-invisible from
    /// outside, and every measurement it produces is stamped
    /// [`ExternalMeasurement::is_fixture`] so a fixture measurement cannot be
    /// mistaken for a real one in a refusal message or an audit record.
    fixture: bool,
}

impl StoreRoot {
    /// The host's real Nix store.
    pub fn nix() -> Self {
        Self {
            root: PathBuf::from("/nix/store"),
            fixture: false,
        }
    }

    /// A store root at an arbitrary path, measured under the **same** rules as
    /// the real one — including the writability check, which a temporary
    /// directory fails.
    ///
    /// This is the constructor a deployment with a relocated store uses, and the
    /// one the census drives the refusal through.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            fixture: false,
        }
    }

    /// A store root whose writability check is **waived**, for fixtures that
    /// need to exercise the rest of the pipeline from a temporary directory.
    ///
    /// Measurements taken through it answer `true` to
    /// [`ExternalMeasurement::is_fixture`], and
    /// [`crate::verifier::PinnedVerifier`] refuses a fixture measurement unless
    /// it was itself loaded from a fixture policy — so waiving the check cannot
    /// be used to admit a real artifact.
    ///
    /// # Not in a default build (M24, closing M23 residual 8)
    ///
    /// This is the **only** producer of a `StoreRoot` with `fixture == true`,
    /// and therefore the only route to an [`ExternalMeasurement`] whose
    /// [`ExternalMeasurement::is_fixture`] is `true`. Behind the `test-support`
    /// feature it is absent from the build that ships as `ah`, which is what
    /// turns "a fixture measurement is refused by three runtime cross-checks"
    /// into "a fixture measurement cannot be constructed".
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_fixture(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            fixture: true,
        }
    }

    /// The root path.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Whether this root waives the writability check.
    pub fn is_fixture(&self) -> bool {
        self.fixture
    }

    /// Refuse unless the store root is one this process cannot rewrite.
    ///
    /// On Linux the two things that matter are both filesystem facts, so both
    /// are read from the filesystem:
    ///
    /// 1. the root must not be writable by the calling process, which is what
    ///    `access(W_OK)` answers — it accounts for the read-only mount, the
    ///    ownership, the mode bits and the supplementary groups in one call,
    ///    rather than re-deriving that logic from `stat` and getting it wrong;
    /// 2. the root must exist.
    ///
    /// A `fixture` root skips step 1 and only step 1.
    pub fn require_external(&self) -> Result<(), MeasurementRefusal> {
        let meta = fs::metadata(&self.root).map_err(|err| MeasurementRefusal::Unreadable {
            path: self.root.clone(),
            detail: err.to_string(),
        })?;
        if !meta.is_dir() {
            return Err(MeasurementRefusal::Unreadable {
                path: self.root.clone(),
                detail: "a store root must be a directory".into(),
            });
        }
        if self.fixture {
            return Ok(());
        }
        if crate::is_writable_by_this_process(&self.root) {
            return Err(MeasurementRefusal::StoreRootIsDeploymentWritable {
                root: self.root.clone(),
                uid: crate::current_uid(),
            });
        }
        Ok(())
    }
}

/// A measurement of a native artifact, taken from **outside** it.
///
/// # No public constructor, and that is the deliverable
///
/// Every field is private, there is no `Default`, no `Deserialize`, no `new`,
/// and no `From<SelfReportedHash>`. The only producers in the whole workspace
/// are [`measure_store_path`] and [`measure_running_binary`], both of which
/// read a path from the filesystem and derive the hash from the path's own
/// name. A binary therefore cannot produce a measurement of itself by asserting
/// one; it can only *be* measured.
///
/// `Clone` is derived because the verifier stamps the measurement into a
/// clearance and into the audit record, and copying a fact the OS supplied does
/// not weaken it.
///
/// # The exact scope of "no public constructor", because the loose form is false
///
/// Two different claims live here and only the first is a type-level property:
///
/// * **[`SelfReportedHash`] → `ExternalMeasurement` is unrepresentable.** No
///   `From`, no `TryFrom`, no `into_*`, no constructor taking a hash or a
///   string, no `Default`, no `Deserialize`, and one struct-literal site. This
///   is the deliverable, and nothing in the workspace weakens it.
/// * **An arbitrary string → `ExternalMeasurement` is *contained*, not
///   unrepresentable.** [`crate::test_support`] is `pub` and compiled
///   unconditionally — not behind `#[cfg(test)]` and not behind a feature,
///   because the integration tests in `tests/` need the same fixture store the
///   unit tests use. So
///   `test_support::NativeRootFixture::measure(&self, hash: &str) -> ExternalMeasurement`
///   is a `pub` route from a **caller-chosen** hash to one of these. It is not
///   a fabricating constructor — it creates a real store entry named
///   `<hash>-ah` and measures it through [`measure_store_path`], so the value
///   still comes from a path the OS reports — but the *name* is the caller's.
///
/// What confines the second is the [`Self::is_fixture`] stamp, which a
/// measurement cannot choose (it comes from the [`StoreRoot`]), plus **three
/// runtime cross-checks, which are deletable**:
/// [`crate::verifier::PinnedVerifier::load`],
/// [`crate::verifier::PinnedVerifier::authorize_unwrap`] and
/// [`crate::device_secret::MeasuredNativeRoot::new`] each refuse a
/// fixture/real mismatch. Reaching a *real* clearance additionally needs a
/// non-fixture [`crate::policy::LoadedPolicy`], which needs a policy file that
/// is foreign-owned and unwritable inside a foreign-owned unwritable directory
/// — so the exposure is nil in practice. But "unrepresentable" and "refused by
/// three deletable `if`s" are different claims, and only the first one is a
/// type. M23 residual 8 is to put `test_support` behind a feature.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExternalMeasurement {
    /// The externally assigned hash component.
    store_hash: String,
    /// The store entry the artifact lives in.
    store_path: PathBuf,
    /// The mechanism that produced it.
    kind: MeasurementKind,
    /// Whether the store root waived its writability check — see
    /// [`StoreRoot::for_fixture`].
    fixture: bool,
    /// Private, unit-valued: blocks struct-literal construction from any other
    /// module in this crate as well as from outside it.
    _sealed: (),
}

impl ExternalMeasurement {
    /// The externally assigned hash.
    pub fn store_hash(&self) -> &str {
        &self.store_hash
    }

    /// The store entry measured.
    pub fn store_path(&self) -> &Path {
        &self.store_path
    }

    /// Which mechanism took the measurement.
    pub fn kind(&self) -> MeasurementKind {
        self.kind
    }

    /// Whether this measurement came from a fixture store root.
    pub fn is_fixture(&self) -> bool {
        self.fixture
    }

    /// Whether a claim disagrees with what was measured.
    ///
    /// Not part of any authorization decision — the pin is compared against
    /// `self`, never against the claim — but a manifest that lies about its own
    /// artifact belongs in the audit record, and `None` here is what lets the
    /// record say "the claim agreed" rather than omitting the question.
    pub fn contradicts(&self, claim: &SelfReportedHash) -> bool {
        claim.claimed() != self.store_hash
    }

    /// The payload for
    /// [`ah_vault::unlock::client_root::ClientRoot::PinnedNativeVerifier`].
    ///
    /// M9 requires the arm to carry *what makes it non-replaceable*. The string
    /// names the mechanism and the externally assigned identity, so a reader of
    /// an audit record can tell a real Nix store measurement from a fixture.
    pub fn client_root_payload(&self) -> String {
        format!(
            "{}{}:{}",
            self.kind.as_str(),
            if self.fixture { "-fixture" } else { "" },
            self.store_path.display()
        )
    }
}

impl fmt::Display for ExternalMeasurement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.client_root_payload())
    }
}

/// Split a store entry name into `(hash, name)`, or say why it is not one.
fn parse_store_entry_name(component: &str) -> Result<(&str, &str), MeasurementRefusal> {
    let bytes = component.as_bytes();
    if bytes.len() < STORE_HASH_LEN + 2 || bytes[STORE_HASH_LEN] != b'-' {
        return Err(MeasurementRefusal::NotAStoreEntryName {
            component: component.to_string(),
        });
    }
    let (hash, rest) = component.split_at(STORE_HASH_LEN);
    if let Some(bad) = hash
        .chars()
        .find(|c| !NIX_BASE32_ALPHABET.contains(&(*c as u8)) || !c.is_ascii())
    {
        return Err(MeasurementRefusal::NotNixBase32 {
            hash: hash.to_string(),
            bad,
        });
    }
    Ok((hash, &rest[1..]))
}

/// Measure the artifact at `path` against `root`.
///
/// `path` may be the store entry itself or anything inside it (`…/bin/ah`): the
/// measurement is a property of the store *entry*, so the first component under
/// the root is what is read.
///
/// # What makes this external
///
/// Nothing in the artifact is consulted. The function reads the store root's
/// writability from the filesystem, the path's existence from the filesystem,
/// and the hash from the path's own name — which the build system assigned. The
/// artifact's bytes are never opened and its opinion is never asked.
pub fn measure_store_path(
    root: &StoreRoot,
    path: impl AsRef<Path>,
) -> Result<ExternalMeasurement, MeasurementRefusal> {
    root.require_external()?;
    let path = path.as_ref();
    let relative =
        path.strip_prefix(root.path())
            .map_err(|_| MeasurementRefusal::OutsideStoreRoot {
                path: path.to_path_buf(),
                root: root.path().to_path_buf(),
            })?;
    let first =
        relative
            .components()
            .next()
            .ok_or_else(|| MeasurementRefusal::OutsideStoreRoot {
                path: path.to_path_buf(),
                root: root.path().to_path_buf(),
            })?;
    let component = first.as_os_str().to_string_lossy().to_string();
    let (hash, _name) = parse_store_entry_name(&component)?;
    let store_path = root.path().join(&component);
    // The entry must exist. A pin naming a store path that was garbage-collected
    // is a refusal, not a measurement.
    fs::metadata(&store_path).map_err(|err| MeasurementRefusal::Unreadable {
        path: store_path.clone(),
        detail: err.to_string(),
    })?;
    Ok(ExternalMeasurement {
        store_hash: hash.to_string(),
        store_path,
        kind: MeasurementKind::NixStorePath,
        fixture: root.is_fixture(),
        _sealed: (),
    })
}

/// Measure the **running** binary, by asking the operating system what it is.
///
/// `std::env::current_exe()` resolves `/proc/self/exe` on Linux, which the
/// kernel answers from the mapping it made — so the path is a fact about the
/// process, not a claim by the program. This is the production measurer: the
/// launch gate calls it, and the value it returns is what the pin is compared
/// against.
pub fn measure_running_binary(root: &StoreRoot) -> Result<ExternalMeasurement, MeasurementRefusal> {
    let exe = std::env::current_exe().map_err(|err| MeasurementRefusal::RunningBinaryUnknown {
        detail: err.to_string(),
    })?;
    measure_store_path(root, exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The alphabet is Nix's, not ours: 32 characters, sorted, and missing
    /// exactly `e`, `o`, `u`, `t`.
    ///
    /// Four independent facts that pin the same transcription, in a shape a
    /// one-character slip cannot satisfy. The omission set is the externally
    /// known value: Nix documents those four as excluded, so this test is
    /// checked against the upstream definition rather than against our own
    /// encoder.
    #[test]
    fn the_nixbase32_alphabet_is_the_one_nix_uses() {
        assert_eq!(NIX_BASE32_ALPHABET.len(), STORE_HASH_LEN);
        let mut sorted = NIX_BASE32_ALPHABET.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), STORE_HASH_LEN, "the alphabet has a duplicate");
        let missing: Vec<char> = (b'a'..=b'z')
            .chain(b'0'..=b'9')
            .filter(|c| !NIX_BASE32_ALPHABET.contains(c))
            .map(|c| c as char)
            .collect();
        assert_eq!(missing, vec!['e', 'o', 't', 'u']);
    }

    fn fixture_store() -> (tempfile::TempDir, StoreRoot) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StoreRoot::for_fixture(dir.path());
        (dir, root)
    }

    /// `<32 nixbase32>-<name>` parses; everything one character away does not.
    #[test]
    fn store_entry_names_parse_exactly_at_their_shape() {
        let hash = "a".repeat(STORE_HASH_LEN);
        let well_formed = format!("{hash}-ah");
        let (parsed, name) =
            parse_store_entry_name(&well_formed).expect("a well-formed entry name");
        assert_eq!(parsed, hash);
        assert_eq!(name, "ah");

        // One character short in the hash.
        let short = "a".repeat(STORE_HASH_LEN - 1);
        assert!(matches!(
            parse_store_entry_name(&format!("{short}-ah")),
            Err(MeasurementRefusal::NotAStoreEntryName { .. })
        ));
        // Right length, no separator.
        assert!(matches!(
            parse_store_entry_name(&format!("{hash}ah")),
            Err(MeasurementRefusal::NotAStoreEntryName { .. })
        ));
        // Right length and separator, but an empty name.
        assert!(matches!(
            parse_store_entry_name(&format!("{hash}-")),
            Err(MeasurementRefusal::NotAStoreEntryName { .. })
        ));
        // Each excluded character, individually, at the end of the hash.
        for bad in ['e', 'o', 'u', 't'] {
            let mut h = "a".repeat(STORE_HASH_LEN - 1);
            h.push(bad);
            match parse_store_entry_name(&format!("{h}-ah")) {
                Err(MeasurementRefusal::NotNixBase32 { bad: got, .. }) => assert_eq!(got, bad),
                other => panic!("`{bad}` must be refused; got {other:?}"),
            }
        }
    }

    /// A measurement is the hash the *path* carries, for a path anywhere inside
    /// the entry — and the artifact's own bytes are never consulted.
    #[test]
    fn a_measurement_is_taken_from_the_path_not_from_the_artifact() {
        let (dir, root) = fixture_store();
        let hash = "0123456789abcdfghijklmnpqrsvwxyz";
        assert_eq!(hash.len(), STORE_HASH_LEN);
        let entry = dir.path().join(format!("{hash}-ah"));
        fs::create_dir_all(entry.join("bin")).expect("create entry");
        // Two artifacts with *different contents* at the same entry measure the
        // same, because the measurement is the externally assigned name.
        fs::write(entry.join("bin/ah"), b"one").expect("write");
        let first = measure_store_path(&root, entry.join("bin/ah")).expect("measure");
        fs::write(entry.join("bin/ah"), b"two, entirely different bytes").expect("write");
        let second = measure_store_path(&root, entry.join("bin/ah")).expect("measure");
        assert_eq!(first, second);
        assert_eq!(first.store_hash(), hash);
        assert_eq!(first.store_path(), entry);
        assert_eq!(first.kind(), MeasurementKind::NixStorePath);

        // The entry itself measures the same as a path inside it.
        assert_eq!(measure_store_path(&root, &entry).expect("measure"), first);

        // A path outside the root is refused, and names both sides.
        let outside = measure_store_path(&root, "/tmp/elsewhere/bin/ah")
            .expect_err("outside the root must refuse");
        assert!(matches!(
            outside,
            MeasurementRefusal::OutsideStoreRoot { .. }
        ));

        // A pin naming an entry that no longer exists is a refusal.
        let gone = dir.path().join(format!("{hash}-gone"));
        assert!(matches!(
            measure_store_path(&root, gone.join("bin/ah")),
            Err(MeasurementRefusal::Unreadable { .. })
        ));
    }

    /// The writability check is driven in **both** directions, which is what
    /// distinguishes it from a predicate that refuses everything.
    ///
    /// The negative case is a temporary directory, which this process owns and
    /// can write. The positive case is the host's real `/nix/store`, which it
    /// cannot — and the test records which answer it got rather than asserting
    /// a host configuration it does not control, because a machine with a
    /// writable store is a real (if weaker) deployment and the honest result
    /// there is the refusal.
    // Unix only: the writable case turns on POSIX ownership, and the crate
    // implements only the Linux Nix-store measurement (no Windows
    // Authenticode/WDAC arm; see the crate docs), so on Windows it has no
    // subject. Everything it reads now exists on macOS too -- the real store is
    // already guarded by `is_dir()`.
    #[cfg(unix)]
    #[test]
    fn a_writable_store_root_is_not_a_measurement_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let writable = StoreRoot::at(dir.path());
        match writable.require_external() {
            Err(MeasurementRefusal::StoreRootIsDeploymentWritable { root, .. }) => {
                assert_eq!(root, dir.path());
            }
            other => panic!("a temporary directory is deployment-writable; got {other:?}"),
        }
        // The same root as a fixture waives *only* that check...
        assert_eq!(
            StoreRoot::for_fixture(dir.path()).require_external(),
            Ok(())
        );
        // ...and stamps every measurement it produces, so the waiver is visible
        // downstream rather than silent.
        let hash = "a".repeat(STORE_HASH_LEN);
        let entry = dir.path().join(format!("{hash}-ah"));
        fs::create_dir_all(&entry).expect("create entry");
        let m = measure_store_path(&StoreRoot::for_fixture(dir.path()), &entry).expect("measure");
        assert!(m.is_fixture());
        assert!(m.client_root_payload().contains("nix-store-path-fixture"));

        // A root that does not exist is unreadable, not writable.
        assert!(matches!(
            StoreRoot::at(dir.path().join("absent")).require_external(),
            Err(MeasurementRefusal::Unreadable { .. })
        ));

        // A root that exists but is a regular FILE is also not a store root --
        // census row `M02` deleted that check and survived, because nothing fed
        // a non-directory. Any regular file this process can read is a subject:
        // `require_external` tests `is_dir` BEFORE writability, so a file in the
        // tempdir reaches the directory refusal rather than the writable-root
        // one. This read `/proc/version`, chosen to be unwritable even by root
        // back when the two checks ran in the other order; that path does not
        // exist off Linux, which is the whole reason this test failed there.
        let plain = dir.path().join("not-a-directory");
        fs::write(&plain, b"").expect("create a regular file");
        match StoreRoot::at(&plain).require_external() {
            Err(MeasurementRefusal::Unreadable { path, detail }) => {
                assert_eq!(path, plain);
                assert!(
                    detail.contains("must be a directory"),
                    "the refusal must say WHY, so a reader can tell it from a missing path; \
                     got: {detail}"
                );
            }
            other => panic!("a regular file is not a store root; got {other:?}"),
        }

        // The host's real store, recorded rather than assumed. On a NixOS host
        // this is `Ok(())`; on a host with a writable store it is the refusal,
        // and both are correct answers about that host.
        let nix = StoreRoot::nix();
        if nix.path().is_dir() {
            match nix.require_external() {
                Ok(()) => {}
                Err(MeasurementRefusal::StoreRootIsDeploymentWritable { .. }) => {}
                other => panic!("an existing /nix/store must answer one of the two; got {other:?}"),
            }
        }
    }

    /// A self-report is carried, never converted.
    ///
    /// The assertion a reader should take from this test is the *absence* of a
    /// conversion, which no runtime assertion can express — so what is asserted
    /// here is the part that can be: a claim that is byte-identical to a real
    /// measurement's hash is still only a claim, and `contradicts` is a
    /// diagnostic over both values rather than a decision about either.
    #[test]
    fn a_self_report_is_a_diagnostic_and_never_a_measurement() {
        let (dir, root) = fixture_store();
        let hash = "a".repeat(STORE_HASH_LEN);
        let entry = dir.path().join(format!("{hash}-ah"));
        fs::create_dir_all(&entry).expect("create entry");
        let measured = measure_store_path(&root, &entry).expect("measure");

        // A claim with the *correct* value does not contradict...
        let honest = SelfReportedHash::new(&hash);
        assert!(!measured.contradicts(&honest));
        // ...and is still only a claim: it has no accessor onto anything the
        // verifier takes, and its Display says so.
        assert!(honest.to_string().contains("carries no authority"));
        assert_eq!(honest.claimed(), hash);

        let lying = SelfReportedHash::new("b".repeat(STORE_HASH_LEN));
        assert!(measured.contradicts(&lying));

        // The four identity-comparison shapes, so `contradicts` cannot be a
        // prefix or case comparison: an extension, a proper prefix, the empty
        // string and a case variant all contradict a lowercase hash.
        for claim in [
            format!("{hash}x"),
            hash[..STORE_HASH_LEN - 1].to_string(),
            String::new(),
            hash.to_uppercase(),
        ] {
            assert!(
                measured.contradicts(&SelfReportedHash::new(&claim)),
                "`{claim}` must contradict `{hash}`"
            );
        }
    }
}
