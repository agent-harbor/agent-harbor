// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-vault **format marker**: how far this device has migrated a vault to
//! format 2, authenticated under the vault's key.
//!
//! ## Why
//!
//! A device starts writing format 2 to a vault only once its user runs the
//! vault's migration step. The step writes the marker in its running state,
//! re-seals every format-1 object the device holds at rest
//! ([`crate::envelope::migrate_object`], which re-seals only while the marker
//! is running), and then writes the completed marker. From then on the device
//! writes format 2 only and refuses every format-1 object, at rest or from the
//! relay, as a format downgrade, so neither an older release on the same
//! machine nor a relay that serves format-1 copies can get a format-1 object
//! certified by a later re-seal. Before the step the device writes format 1,
//! so that devices not yet upgraded can still read what it writes.
//!
//! ## Encoding
//!
//! The marker is a generic-format AEAD blob ([`crate::aead::seal`]) sealed under
//! the UMK, whose plaintext is two bytes, `0x02` (the format the vault is
//! migrated to) and then `0x00` while the step runs or `0x01` once it has
//! completed, and whose associated data is, with `‖` for concatenation and
//! `u64be` a big-endian unsigned 64-bit integer:
//!
//! ```text
//! marker_ad = "AH/vault/format-marker/v1" ‖ u64be(len(vault_id)) ‖ vault_id
//! ```
//!
//! The vault id is the one objects bind ([`crate::binding::ObjectBinding`]), so a
//! marker copied from another vault does not open. Each device keeps its own
//! markers and never syncs them: the relay never holds one.
//!
//! ## Failing closed
//!
//! [`read_format_marker`] treats the vault as migrated whenever the evidence
//! says it may be: a markers file that cannot be read, a marker that does not
//! open (altered, copied from another vault, or sealed under a key the vault no
//! longer has), or no marker while an object of the vault at rest opens in
//! format 2 under the version its file records. A `FORMAT` byte alone is no
//! evidence: a blob that says format 2 and does not open is not counted. Only
//! a device with no marker and no such object writes and accepts format 1, and
//! once a device fails closed, nothing re-seals a format-1 object at rest
//! except an explicit adoption ([`crate::envelope::adopt_object`]): the step
//! does not start again there ([`seal_format_marker`] refuses its running
//! marker), and its re-seal refuses every format-1 object.
//!
//! Spec: `specs/Platform-Login-and-Credential-Sync.md` § "Object binding",
//! "The migration step".

use crate::aead::{DEFAULT_ALG, WireFormat, open, seal, wire_format};
use crate::binding::{ObjectBinding, push_length_prefixed};
use crate::envelope::open_object;
use crate::error::{CryptoError, Result};
use crate::key::SymmetricKey;
use zeroize::Zeroizing;

/// Prefix of the associated data of a format marker.
pub const FORMAT_MARKER_AD_PREFIX: &[u8] = b"AH/vault/format-marker/v1";

/// The plaintext of the running marker: format 2, step running.
const STEP_RUNNING: [u8; 2] = [0x02, 0x00];
/// The plaintext of the completed marker: format 2, step completed.
const STEP_COMPLETE: [u8; 2] = [0x02, 0x01];

/// The format a device writes a vault's objects in, and the only one it
/// accepts once it is [`VaultFormat::Format2`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VaultFormat {
    /// The vault is not migrated on this device: it writes format 1, and opens
    /// both formats.
    Format1,
    /// The vault is migrated, being migrated, or treated as migrated: the
    /// device writes format 2 only, and refuses every format-1 object as a
    /// format downgrade (except the running step's re-seals).
    Format2,
}

/// The point of the migration step a marker records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MigrationStep {
    /// The step has started: written durably before it re-seals its first
    /// object.
    Running,
    /// The step has completed: written, replacing the running marker, once
    /// every object file it re-sealed and their ledger records are durable.
    Complete,
}

/// What the device's markers file (`vault/format-markers.json`) yields for
/// one vault.
#[derive(Clone, Copy, Debug)]
pub enum MarkerRecord<'a> {
    /// There is no markers file, or it parses and holds no entry for the vault.
    Absent,
    /// The entry the markers file holds for the vault.
    Present(&'a [u8]),
    /// The markers file exists but cannot be read or parsed, or the vault's
    /// entry is not a blob. This is an invalid marker for every vault, never
    /// "no marker".
    Unreadable,
}

/// An object of the vault that the device holds at rest, as its object file
/// records it, offered to [`read_format_marker`] as evidence that the device
/// migrated the vault.
#[derive(Clone, Copy, Debug)]
pub struct ObjectAtRest<'a> {
    /// The object id the file is stored under.
    pub object_id: &'a [u8],
    /// The version the file records its blobs are bound to.
    pub version: u64,
    /// The DEK wrap the file holds.
    pub wrapped_dek: &'a [u8],
    /// The payload the file holds.
    pub sealed_secret: &'a [u8],
}

/// What a device's format marker says about one vault
/// ([`read_format_marker`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MarkerVerdict {
    /// No marker, and no object of the vault at rest that opens in format 2:
    /// the migration step has not started on this device.
    NotMigrated,
    /// The running marker: the step started and did not complete. It resumes,
    /// and is the only thing that re-seals the format-1 objects at rest.
    Migrating,
    /// The completed marker: the step completed on this device.
    Migrated,
    /// No marker, but an object of the vault at rest opens in format 2 under
    /// the version its file records. Fails closed.
    Missing,
    /// A markers file that cannot be read, or a marker that does not open
    /// under the vault's key and vault id or holds another plaintext. Fails
    /// closed.
    Invalid,
}

impl MarkerVerdict {
    /// The format the device writes and accepts: [`VaultFormat::Format1`]
    /// only for [`MarkerVerdict::NotMigrated`], [`VaultFormat::Format2`] for
    /// every other verdict.
    pub const fn vault_format(self) -> VaultFormat {
        match self {
            Self::NotMigrated => VaultFormat::Format1,
            Self::Migrating | Self::Migrated | Self::Missing | Self::Invalid => {
                VaultFormat::Format2
            }
        }
    }

    /// Whether the verdict is one the device fails closed on and reports to
    /// its user ([`MarkerVerdict::Missing`], [`MarkerVerdict::Invalid`]).
    /// Format-1 objects stay refused; the user adopts or deletes each one, and
    /// the client then writes the completed marker again.
    pub const fn is_alert(self) -> bool {
        matches!(self, Self::Missing | Self::Invalid)
    }
}

/// Seal the format marker of the vault `vault_id` under `umk`, recording
/// `step`, given `current`, the verdict the device read for the vault
/// ([`read_format_marker`]). The migration step writes the
/// [`MigrationStep::Running`] marker before it re-seals its first object and
/// the [`MigrationStep::Complete`] one last.
///
/// - [`MigrationStep::Running`] starts the step on a vault that is not
///   migrated ([`MarkerVerdict::NotMigrated`]), or re-seals the marker of an
///   interrupted step ([`MarkerVerdict::Migrating`], under a new UMK). On every
///   other verdict it fails with [`CryptoError::InvalidParameter`]: the step
///   runs once per vault on a device, and a device that fails closed does not
///   start it again. A running marker is what lets
///   [`crate::envelope::migrate_object`] re-seal a format-1 object at rest, so
///   writing one there would certify the format-1 objects that the verdict
///   refuses.
/// - [`MigrationStep::Complete`] on every verdict. It completes the step
///   ([`MarkerVerdict::Migrating`]), starts the new vault id of a revoked
///   vault in format 2 ([`MarkerVerdict::NotMigrated`]), re-seals the marker
///   under a new UMK ([`MarkerVerdict::Migrated`]), or writes the marker again
///   once the user of a device that fails closed has seen the alert and
///   adopted or deleted each format-1 object ([`MarkerVerdict::Missing`],
///   [`MarkerVerdict::Invalid`]). A completed marker never lets a format-1
///   object be re-sealed.
///
/// Fails with [`CryptoError::InvalidParameter`] when `vault_id` is empty.
pub fn seal_format_marker(
    umk: &SymmetricKey,
    vault_id: &[u8],
    step: MigrationStep,
    current: MarkerVerdict,
) -> Result<Vec<u8>> {
    let plaintext = match step {
        MigrationStep::Running => match current {
            MarkerVerdict::NotMigrated | MarkerVerdict::Migrating => STEP_RUNNING,
            MarkerVerdict::Migrated | MarkerVerdict::Missing | MarkerVerdict::Invalid => {
                return Err(CryptoError::InvalidParameter(
                    "format marker: the migration step starts only on a vault that is not migrated",
                ));
            }
        },
        MigrationStep::Complete => STEP_COMPLETE,
    };
    seal(DEFAULT_ALG, umk, &plaintext, &marker_ad(vault_id)?)
}

/// Read what the device's markers file yields for the vault `vault_id`,
/// under `umk`.
///
/// Without a marker ([`MarkerRecord::Absent`]), `at_rest` is searched for
/// evidence that the device migrated the vault: an object whose two blobs are
/// in format 2 and that opens under `object_kek` (the UMK, or the Team Key for
/// a team vault) and its binding at the version its file records, live or as
/// a tombstone. The `FORMAT` byte is unauthenticated until the object opens,
/// so a blob that says format 2 and does not open is not evidence. `at_rest`
/// is not consulted when there is a marker.
///
/// The verdict fails closed: only no marker and no such object is
/// [`MarkerVerdict::NotMigrated`]. A markers file that cannot be read, a
/// marker that does not open or opens to another plaintext, and an empty
/// `vault_id`, which no vault has, are [`MarkerVerdict::Invalid`]. There is no
/// error to mishandle: every verdict maps to a format through
/// [`MarkerVerdict::vault_format`].
pub fn read_format_marker<'a>(
    umk: &SymmetricKey,
    vault_id: &[u8],
    record: MarkerRecord<'_>,
    object_kek: &SymmetricKey,
    at_rest: impl IntoIterator<Item = ObjectAtRest<'a>>,
) -> MarkerVerdict {
    let Ok(ad) = marker_ad(vault_id) else {
        return MarkerVerdict::Invalid;
    };
    match record {
        MarkerRecord::Unreadable => MarkerVerdict::Invalid,
        MarkerRecord::Present(blob) => match open(umk, blob, &ad) {
            Ok(plaintext) if plaintext == STEP_COMPLETE => MarkerVerdict::Migrated,
            Ok(plaintext) if plaintext == STEP_RUNNING => MarkerVerdict::Migrating,
            _ => MarkerVerdict::Invalid,
        },
        MarkerRecord::Absent => {
            if at_rest
                .into_iter()
                .any(|object| opens_in_format_2(object_kek, vault_id, &object))
            {
                MarkerVerdict::Missing
            } else {
                MarkerVerdict::NotMigrated
            }
        }
    }
}

/// Whether `object` is evidence of a migration: both blobs in format 2, and it
/// opens under `kek` and its binding at the version its file records, live or
/// as a tombstone. The plaintext is wiped as soon as it has opened.
fn opens_in_format_2(kek: &SymmetricKey, vault_id: &[u8], object: &ObjectAtRest<'_>) -> bool {
    let both_format_2 = matches!(
        (
            wire_format(object.wrapped_dek),
            wire_format(object.sealed_secret)
        ),
        (Ok(WireFormat::ObjectBound), Ok(WireFormat::ObjectBound))
    );
    if !both_format_2 {
        return false;
    }
    let live = ObjectBinding::live(vault_id, object.object_id, object.version);
    [live, live.with_tombstone(true)].iter().any(|binding| {
        open_object(kek, object.wrapped_dek, object.sealed_secret, binding)
            .map(Zeroizing::new)
            .is_ok()
    })
}

/// `"AH/vault/format-marker/v1" ‖ u64be(len(vault_id)) ‖ vault_id`.
fn marker_ad(vault_id: &[u8]) -> Result<Vec<u8>> {
    if vault_id.is_empty() {
        return Err(CryptoError::InvalidParameter(
            "format marker: the vault id must not be empty",
        ));
    }
    let mut ad = Vec::with_capacity(FORMAT_MARKER_AD_PREFIX.len() + 8 + vault_id.len());
    ad.extend_from_slice(FORMAT_MARKER_AD_PREFIX);
    push_length_prefixed(&mut ad, vault_id);
    Ok(ad)
}
