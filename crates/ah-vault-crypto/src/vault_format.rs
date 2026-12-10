// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-vault **format marker**: whether this device has migrated a vault
//! to format 2, authenticated under the vault's key.
//!
//! ## Why
//!
//! A device starts writing format 2 to a vault only once its user runs the
//! vault's migration step, which re-seals every format-1 object the device
//! holds at rest ([`crate::envelope::migrate_object`]) and then writes the
//! marker. From then on the device writes format 2 only and refuses every
//! format-1 object, at rest or from the relay, as a format downgrade, so
//! neither an older release on the same machine nor a relay that serves
//! format-1 copies can get a format-1 object certified by a later re-seal.
//! Before the step the device writes format 1, so that devices not yet
//! upgraded can still read what it writes.
//!
//! ## Encoding
//!
//! The marker is a generic-format AEAD blob ([`crate::aead::seal`]) sealed under
//! the UMK, whose plaintext is the single byte `0x02` and whose associated data
//! is, with `‖` for concatenation and `u64be` a big-endian unsigned 64-bit
//! integer:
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
//! says it may be: a marker that does not open (altered, copied from another
//! vault, or sealed under a key the vault no longer has), or no marker while
//! an object of the vault at rest is in format 2. Only a device with no marker
//! and no format-2 object of the vault at rest writes and accepts format 1, so
//! deleting the marker does not bring format 1 back.
//!
//! Spec: `specs/Platform-Login-and-Credential-Sync.md` § "Object binding",
//! "The migration step".

use crate::aead::{DEFAULT_ALG, open, seal};
use crate::binding::push_length_prefixed;
use crate::error::{CryptoError, Result};
use crate::key::SymmetricKey;

/// Prefix of the associated data of a format marker.
pub const FORMAT_MARKER_AD_PREFIX: &[u8] = b"AH/vault/format-marker/v1";

/// The plaintext of a format marker: the object format the vault was migrated
/// to.
const MARKER_PLAINTEXT: [u8; 1] = [0x02];

/// The format a device writes a vault's objects in, and the only one it
/// accepts once it is [`VaultFormat::Format2`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VaultFormat {
    /// The vault is not migrated on this device: it writes format 1, and opens
    /// both formats.
    Format1,
    /// The vault is migrated (or treated as migrated): the device writes
    /// format 2 only, and refuses every format-1 object as a format downgrade.
    Format2,
}

/// What a device's format marker says about one vault
/// ([`read_format_marker`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MarkerVerdict {
    /// No marker and no format-2 object of the vault at rest: the migration
    /// step has not run on this device.
    NotMigrated,
    /// The marker opened under the vault's key and vault id: the migration
    /// step completed on this device.
    Migrated,
    /// No marker, but an object of the vault at rest is in format 2: the step
    /// was interrupted, the marker was lost or deleted, or another device
    /// migrated the vault. Fails closed.
    Missing,
    /// A marker that does not open under the vault's key and vault id, or that
    /// names another format. Fails closed.
    Invalid,
}

impl MarkerVerdict {
    /// The format the device writes and accepts: [`VaultFormat::Format1`]
    /// only for [`MarkerVerdict::NotMigrated`], [`VaultFormat::Format2`] for
    /// every other verdict.
    pub const fn vault_format(self) -> VaultFormat {
        match self {
            Self::NotMigrated => VaultFormat::Format1,
            Self::Migrated | Self::Missing | Self::Invalid => VaultFormat::Format2,
        }
    }

    /// Whether the verdict is one the device fails closed on and reports to
    /// its user ([`MarkerVerdict::Missing`], [`MarkerVerdict::Invalid`]). The
    /// user runs the migration step again, which writes a fresh marker.
    pub const fn is_alert(self) -> bool {
        matches!(self, Self::Missing | Self::Invalid)
    }
}

/// Seal the format marker of the vault `vault_id` under `kek` (the UMK). The
/// migration step writes it last, after every format-1 object at rest has been
/// re-sealed.
///
/// Fails with [`CryptoError::InvalidParameter`] when `vault_id` is empty.
pub fn seal_format_marker(kek: &SymmetricKey, vault_id: &[u8]) -> Result<Vec<u8>> {
    seal(DEFAULT_ALG, kek, &MARKER_PLAINTEXT, &marker_ad(vault_id)?)
}

/// Read the format marker the device holds for the vault `vault_id`, if any,
/// under `kek` (the UMK). `holds_format_2_objects` says whether any object of
/// the vault the device holds at rest is in format 2
/// ([`crate::aead::wire_format`] of its blobs).
///
/// The verdict fails closed: only no marker and no format-2 object at rest is
/// [`MarkerVerdict::NotMigrated`]. A marker that does not open, or opens to
/// another plaintext, is [`MarkerVerdict::Invalid`], and so is any marker
/// asked for with an empty `vault_id`, which no vault has. There is no error to
/// mishandle: every verdict maps to a format through
/// [`MarkerVerdict::vault_format`].
pub fn read_format_marker(
    kek: &SymmetricKey,
    vault_id: &[u8],
    marker: Option<&[u8]>,
    holds_format_2_objects: bool,
) -> MarkerVerdict {
    let Ok(ad) = marker_ad(vault_id) else {
        return MarkerVerdict::Invalid;
    };
    match marker {
        Some(blob) => match open(kek, blob, &ad) {
            Ok(plaintext) if plaintext == MARKER_PLAINTEXT => MarkerVerdict::Migrated,
            _ => MarkerVerdict::Invalid,
        },
        None if holds_format_2_objects => MarkerVerdict::Missing,
        None => MarkerVerdict::NotMigrated,
    }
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
