// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Format 2 in the vault (`specs/Platform-Login-and-Credential-Sync.md` §
//! "Object binding"): the vault id personal objects bind, this device's
//! format markers (`vault/format-markers.json`) and the verdict they give,
//! opening an object at rest or from a relay under the binding its reader
//! expects, installing a pulled copy only once it opened, re-binding a copy
//! to the version a push presents, and the explicit migration step.
//!
//! A vault is written in format 1 until its user runs the migration step on
//! this device ([`Vault::migrate_to_format_2`]); every format-2 path below is
//! reached only on a vault this device migrated, treats as migrated (its
//! marker is missing or invalid: it fails closed), or, on a new device, took
//! the format of from the relay's objects that open
//! ([`Vault::take_relay_format_2`], "A new device's first pass").

use super::{Vault, write_private};
use crate::error::{Result, VaultError};
use crate::object::{
    HANDOVER_PREFIX, ObjectFormat, SEALED_OBJECT_FORMAT_2, SealedObject, SyncState,
    open_bound_blobs, payload_is_tombstone, rebind_blobs, validate_object_id,
};
use crate::team::SharedObject;
use ah_vault_crypto::binding::ObjectBinding;
use ah_vault_crypto::envelope::{Migration, migrate_object};
use ah_vault_crypto::vault_format::{
    MarkerRecord, MarkerVerdict, MigrationStep, ObjectAtRest, VaultFormat, read_format_marker,
    seal_format_marker,
};
use ah_vault_crypto::{CryptoError, SymmetricKey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use zeroize::Zeroizing;

/// The on-disk format version of `vault/format-markers.json`.
const MARKERS_FILE_VERSION: u8 = 1;

/// The prefix of a personal vault's id: `personal:` and the 64 lowercase hex
/// digits of the vault fingerprint ([`Vault::vault_fingerprint`]).
pub const PERSONAL_VAULT_ID_PREFIX: &str = "personal:";

/// The file that records that a relay presented a format-2 object of a vault
/// this device has not migrated: until its user runs the step, a sync pass
/// installs and pushes nothing for the vault (`vault/format-2-seen.json`).
const FORMAT_2_SEEN_FILE: &str = "format-2-seen.json";

/// Whether a joining device refuses an enrollment grant that carries no
/// format marker ([`crate::EnrollmentGrant::format_marker`]): one from an
/// approving device of an earlier release, or one a relay stripped. With the
/// marker, a device joining a migrated vault starts migrated whatever the
/// relay serves its first pass; a relay that strips it from a grant that
/// need not carry one keeps the joining device in format 1 until the relay
/// serves it a format-2 copy (`specs/Platform-Login-and-Credential-Sync.md`
/// § "Object binding", "A new device's first pass"). On by default, so that
/// a stripped marker fails closed. Whether it stays on is the owner's
/// decision, still pending: off, a device of an earlier release can approve
/// a new device again, and a relay that strips the marker leaves the joining
/// device to the objects that open on its first pass.
pub const ENROLLMENT_FORMAT_MARKER_REQUIRED: bool = true;

/// What [`Vault::format_2_seen`] names when the vault was learned to be
/// migrated from an enrollment grant's format marker, not from an object a
/// relay presented (a host that enrolls again over the objects it holds).
pub const ENROLLMENT_GRANT_SIGHTING: &str = "(the enrollment grant's format marker)";

/// The associated-data domain of an enrollment grant's format marker.
const GRANT_MARKER_DOMAIN: &[u8] = b"AH/vault/enrollment-format-marker/v1";
/// The plaintext of a grant's format marker for a vault in format 1.
const GRANT_MARKER_FORMAT_1: u8 = 1;
/// The plaintext of a grant's format marker for a vault in format 2.
const GRANT_MARKER_FORMAT_2: u8 = 2;

/// The associated data of the format marker sealed into the grant for
/// `device_id` of the vault `vault_id`: the domain, then each id length
/// prefixed (u64, big endian).
fn grant_marker_ad(vault_id: &str, device_id: &str) -> Vec<u8> {
    let mut ad =
        Vec::with_capacity(GRANT_MARKER_DOMAIN.len() + 16 + vault_id.len() + device_id.len());
    ad.extend_from_slice(GRANT_MARKER_DOMAIN);
    for part in [vault_id.as_bytes(), device_id.as_bytes()] {
        ad.extend_from_slice(&(part.len() as u64).to_be_bytes());
        ad.extend_from_slice(part);
    }
    ad
}

/// Open the format marker of a grant for `device_id` of the vault
/// `vault_id` under `umk`: whether the approving device had migrated the
/// vault. A marker that does not open (made for another device or vault,
/// or altered) or names no known format is
/// [`VaultError::Malformed`]: the grant is refused.
pub(super) fn open_grant_format_marker(
    umk: &SymmetricKey,
    vault_id: &str,
    device_id: &str,
    marker_hex: &str,
) -> Result<bool> {
    let blob = crate::hex::decode(marker_hex)
        .map_err(|_| VaultError::Malformed("the enrollment grant's format marker is not hex"))?;
    let plaintext = Zeroizing::new(
        ah_vault_crypto::aead::open(umk, &blob, &grant_marker_ad(vault_id, device_id)).map_err(
            |_| {
                VaultError::Malformed(
                    "the enrollment grant's format marker does not open for this device and vault",
                )
            },
        )?,
    );
    match plaintext.as_slice() {
        [GRANT_MARKER_FORMAT_1] => Ok(false),
        [GRANT_MARKER_FORMAT_2] => Ok(true),
        _ => Err(VaultError::Malformed(
            "the enrollment grant's format marker names no known format",
        )),
    }
}

/// The file, beside the ledger, that names the personal objects whose content
/// at rest a relay served ([`Vault::relay_content`]). Never synced.
const RELAY_CONTENT_FILE: &str = "relay-content.json";

/// The record in [`RELAY_CONTENT_FILE`].
#[derive(Serialize, Deserialize)]
struct RelayContent {
    objects: BTreeSet<String>,
}

/// Where the content a personal write seals came from
/// ([`Vault::relay_content`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContentOrigin {
    /// Content this device produced. An object recorded as holding relay
    /// content stays recorded when the content sealed is the content it holds
    /// (a re-seal of what a relay served, such as a snapshot written back
    /// unchanged), and leaves the record otherwise.
    Own,
    /// Content a relay served, or content merged with a relay's copy: the
    /// object is recorded as holding relay content.
    Relay,
}

/// `vault/format-markers.json`: this device's markers, by vault id, each a
/// hex [`seal_format_marker`] blob. Replaced whole, never synced.
#[derive(Serialize, Deserialize)]
struct MarkersFile {
    version: u8,
    #[serde(default)]
    markers: BTreeMap<String, serde_json::Value>,
}

/// What `vault/format-markers.json` yields.
enum Markers {
    /// No markers file.
    Absent,
    /// The file parsed: its entries by vault id.
    Parsed(BTreeMap<String, serde_json::Value>),
    /// The file exists and cannot be read or parsed: an invalid marker for
    /// every vault, never "no marker".
    Unreadable,
}

/// The record `vault/format-2-seen.json` keeps.
#[derive(Serialize, Deserialize)]
struct Format2Seen {
    /// The first object the relay presented in format 2.
    object_id: String,
    /// When it was seen (Unix seconds).
    seen_at: i64,
}

/// A copy a relay served, opened under the labels the relay listed it at
/// ([`Vault::open_pulled_object`]). Only the vault makes one, so a copy is
/// installed ([`Vault::install_pulled_object`]) only once it opened. Its
/// plaintext is wiped on drop and never printed.
pub struct PulledObject {
    object: SealedObject,
    object_id: String,
    version: u64,
    plaintext: Zeroizing<Vec<u8>>,
}

impl PulledObject {
    /// The object id it opened under (the one asked for).
    pub fn object_id(&self) -> &str {
        &self.object_id
    }

    /// The version it opened under (the relay's label, checked).
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The format of its blobs, authenticated by the open.
    pub fn format(&self) -> ObjectFormat {
        self.object.format()
    }

    /// The plaintext it opened to.
    pub fn plaintext(&self) -> &[u8] {
        &self.plaintext
    }

    /// The copy as it would be installed (format 2: the version it opened
    /// under recorded as its bound version).
    pub fn object(&self) -> &SealedObject {
        &self.object
    }
}

impl std::fmt::Debug for PulledObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PulledObject")
            .field("object_id", &self.object_id)
            .field("version", &self.version)
            .field("format", &self.format())
            .field("plaintext", &"<redacted>")
            .finish()
    }
}

/// What the migration step did ([`Vault::migrate_to_format_2`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FormatMigration {
    /// The format-1 objects it re-sealed in format 2.
    pub resealed: Vec<String>,
    /// The objects already in format 2, left byte-for-byte as they were.
    pub current: Vec<String>,
    /// The handover objects it left as they are: their outer layer is sealed
    /// to one device's key, and the device that sent them writes them again.
    pub left: Vec<String>,
    /// The objects it refused and left in format 1, with the reason (a payload
    /// that names another object, or one that does not open).
    pub refused: Vec<(String, String)>,
    /// The format-1 objects it left for the relay's format-2 copies, on a
    /// device that had seen the vault migrated by another device
    /// ([`Vault::format_2_seen`]). Each was in sync with a relay, or holds
    /// content a relay served that this device only re-wrapped, re-sealed or
    /// merged since ([`Vault::relay_content`]), so its content may be what a
    /// relay served this device (format 1 binds nothing), and the step
    /// certifies none of it. A pull replaces each with
    /// the relay's format-2 copy once one opens
    /// ([`Vault::objects_awaiting_relay_format_2`]); until then the device
    /// refuses it.
    pub left_for_relay: Vec<String>,
}

impl Vault {
    /// The vault id this vault's personal objects bind: `personal:` and the
    /// 64 lowercase hex digits of the vault fingerprint
    /// ([`Self::vault_fingerprint`]). Every device of the vault computes the
    /// same value, and no other vault has it. It needs no unlocked session.
    pub fn object_vault_id(&self) -> Result<String> {
        Ok(format!(
            "{PERSONAL_VAULT_ID_PREFIX}{}",
            self.vault_fingerprint()?.digest_hex
        ))
    }

    /// What this device's format marker says about this vault
    /// ([`read_format_marker`]): the markers file's entry for the vault, and,
    /// without one, the personal objects at rest that open in format 2 under
    /// the version their file records as evidence. Requires an unlocked
    /// session. [`MarkerVerdict::vault_format`] gives the format the device
    /// writes and accepts; [`MarkerVerdict::is_alert`] the verdicts it fails
    /// closed on and reports.
    pub fn object_format_verdict(&mut self) -> Result<MarkerVerdict> {
        let umk = self.unlocked()?.umk.clone();
        let vault_id = self.object_vault_id()?;
        self.verdict_under(&umk, &vault_id)
    }

    /// The verdict of `vault_id` under `umk`, as [`Self::object_format_verdict`].
    pub(super) fn verdict_under(
        &self,
        umk: &SymmetricKey,
        vault_id: &str,
    ) -> Result<MarkerVerdict> {
        let markers = self.read_markers();
        let entry: Option<Vec<u8>>;
        let record = match &markers {
            Markers::Absent => MarkerRecord::Absent,
            Markers::Unreadable => MarkerRecord::Unreadable,
            Markers::Parsed(map) => match map.get(vault_id) {
                None => MarkerRecord::Absent,
                Some(value) => {
                    entry = value.as_str().and_then(|hex| crate::hex::decode(hex).ok());
                    match &entry {
                        Some(blob) => MarkerRecord::Present(blob),
                        None => MarkerRecord::Unreadable,
                    }
                }
            },
        };
        let at_rest = self.personal_objects_at_rest()?;
        let evidence = at_rest.iter().filter_map(|(id, object)| {
            let version = object.bound_version?;
            (object.format() == ObjectFormat::Format2).then_some(ObjectAtRest {
                object_id: id.as_bytes(),
                version,
                wrapped_dek: &object.wrapped_dek,
                sealed_secret: &object.sealed_secret,
            })
        });
        Ok(read_format_marker(
            umk,
            vault_id.as_bytes(),
            record,
            umk,
            evidence,
        ))
    }

    /// The format this device writes this vault's objects in and accepts,
    /// from [`Self::verdict_under`].
    fn format_under(&self, umk: &SymmetricKey, vault_id: &str) -> Result<VaultFormat> {
        Ok(self.verdict_under(umk, vault_id)?.vault_format())
    }

    /// Seal `plaintext` as the personal object `id` in the format this device
    /// writes the vault in: format 1 on a vault it has not migrated, and
    /// otherwise format 2, bound at `version` (for an object the ledger holds,
    /// its version + 1; 1 for a new one; 0 for one that is never synced).
    pub(super) fn seal_personal_in_format(
        &self,
        umk: &SymmetricKey,
        id: String,
        plaintext: &[u8],
        version: u64,
    ) -> Result<SealedObject> {
        let vault_id = self.object_vault_id()?;
        match self.format_under(umk, &vault_id)? {
            VaultFormat::Format1 => SealedObject::seal(id, umk, plaintext),
            _ => SealedObject::seal_bound(id, umk, plaintext, &vault_id, version),
        }
    }

    /// The version a new write of the ledger object `id` binds: the ledger's
    /// version + 1, or 1 for an object the ledger has never held. A file left
    /// ahead of the ledger by an interrupted write gives its version instead,
    /// so a version is never bound twice to two contents.
    pub(super) fn next_write_version(&self, state: &SyncState, id: &str) -> Result<u64> {
        let ledger = state.get(id).map_or(0, |object| object.version);
        let file = self
            .read_sealed_object(id)
            .ok()
            .flatten()
            .and_then(|object| object.bound_version)
            .unwrap_or(0);
        Ok(ledger.max(file).saturating_add(1))
    }

    /// Open the personal object `object_id`, held at rest, under the binding
    /// its file records: in format 2 the version the file records, refused
    /// when it is below the version the ledger acknowledged (an older copy);
    /// in format 1 only on a vault this device has not migrated (anything else
    /// is a [`VaultError::FormatDowngrade`]).
    pub(super) fn open_personal_at_rest(
        &mut self,
        object_id: &str,
        object: &SealedObject,
    ) -> Result<Vec<u8>> {
        let umk = self.unlocked()?.umk.clone();
        let vault_id = self.object_vault_id()?;
        match object.format() {
            ObjectFormat::Format2 => {
                if object.id != object_id {
                    return Err(VaultError::ObjectBinding(format!(
                        "the object file of {object_id} names {}",
                        object.id
                    )));
                }
                let version = object.bound_version.ok_or(VaultError::Malformed(
                    "a format-2 object file records no bound version",
                ))?;
                self.ensure_not_older_than_acknowledged(object_id, version)?;
                open_bound_blobs(
                    &umk,
                    &object.wrapped_dek,
                    &object.sealed_secret,
                    &vault_id,
                    object_id,
                    version,
                )
            }
            ObjectFormat::Format1 => {
                if self.format_under(&umk, &vault_id)? != VaultFormat::Format1 {
                    return Err(VaultError::FormatDowngrade(object_id.to_string()));
                }
                object.open(&umk)
            }
            ObjectFormat::Mixed => Err(CryptoError::Decryption.into()),
        }
    }

    /// Open a personal object a relay served under the binding its reader
    /// expects, built from values the reader holds
    /// (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding",
    /// "Opening"): `object_id`, the id it asked for (the request path, or the
    /// listing entry), and `version`, the version the listing names (or, for a
    /// fetch without a listing, the version of the answer). The served copy is
    /// never installed here.
    ///
    /// Refused: an `id` field that names another object, a version 0 (no relay
    /// object has one), a format-2 copy that does not open under this vault's
    /// id, `object_id` and `version` live or as a tombstone
    /// ([`VaultError::Crypto`], `Decryption`: a relabelled version, a moved
    /// ciphertext, a replayed tombstone), and a format-1 copy on a vault this
    /// device migrated or treats as migrated ([`VaultError::FormatDowngrade`]).
    /// On a vault this device has not migrated a format-1 copy opens as before,
    /// and a format-2 copy that opens is [`VaultError::FormatMigrationRequired`]:
    /// a device of the vault ran the step.
    ///
    /// The version is a relay's own label, so whether it is older than what
    /// that relay acknowledged is for its caller to check, against the
    /// object's floor at that relay (`ah-vault-sync-client`, control 8): the
    /// ledger's version may come from another relay, whose counter it
    /// followed.
    pub fn open_bound_object(
        &mut self,
        object: &SealedObject,
        object_id: &str,
        version: u64,
    ) -> Result<Vec<u8>> {
        Ok(self.open_pulled_object(object, object_id, version)?.plaintext.to_vec())
    }

    /// [`Self::open_bound_object`] for a copy a sync pass pulls: the
    /// [`PulledObject`] it returns is what [`Self::install_pulled_object`]
    /// installs, so a copy is installed only once it opened under the labels
    /// the relay listed it at. A locked vault opens (and so installs) nothing
    /// ([`VaultError::Locked`]).
    pub fn open_pulled_object(
        &mut self,
        object: &SealedObject,
        object_id: &str,
        version: u64,
    ) -> Result<PulledObject> {
        validate_object_id(object_id)?;
        if object.id != object_id {
            return Err(VaultError::ObjectBinding(format!(
                "the relay served object {} for {object_id}",
                object.id
            )));
        }
        if version == 0 {
            return Err(VaultError::ObjectBinding(format!(
                "{object_id}: version 0, which no relay object has"
            )));
        }
        let umk = self.unlocked()?.umk.clone();
        let vault_id = self.object_vault_id()?;
        let format = self.format_under(&umk, &vault_id)?;
        let (installed, plaintext) = match object.format() {
            ObjectFormat::Format2 => {
                let plaintext = Zeroizing::new(open_bound_blobs(
                    &umk,
                    &object.wrapped_dek,
                    &object.sealed_secret,
                    &vault_id,
                    object_id,
                    version,
                )?);
                if format == VaultFormat::Format1 {
                    return Err(VaultError::FormatMigrationRequired(object_id.to_string()));
                }
                let mut installed = object.clone();
                installed.version = SEALED_OBJECT_FORMAT_2;
                installed.bound_version = Some(version);
                (installed, plaintext)
            }
            ObjectFormat::Format1 => {
                if format != VaultFormat::Format1 {
                    return Err(VaultError::FormatDowngrade(object_id.to_string()));
                }
                let plaintext = Zeroizing::new(object.open(&umk)?);
                let mut installed = object.clone();
                installed.bound_version = None;
                (installed, plaintext)
            }
            ObjectFormat::Mixed => return Err(CryptoError::Decryption.into()),
        };
        Ok(PulledObject {
            object: installed,
            object_id: object_id.to_string(),
            version,
            plaintext,
        })
    }

    /// Install a copy that opened under the relay's labels
    /// ([`Self::open_pulled_object`]): its file (in format 2 recording the
    /// version it opened under) is written whole first, then the ledger records
    /// the version as acknowledged (`synced_version`). The object is recorded
    /// as relay content ([`Self::relay_content`]) before its file is written,
    /// so an install that stops part way never leaves relay content at rest
    /// that the record does not count.
    pub fn install_pulled_object(&mut self, pulled: &PulledObject) -> Result<()> {
        self.ensure_objects_dir()?;
        let _ledger = self.lock_ledger()?;
        self.record_relay_content(&pulled.object_id, true)?;
        self.write_object(&pulled.object)?;
        let mut state = self.read_sync_state()?;
        state.mark_synced(&pulled.object_id, pulled.version);
        self.write_sync_state(&state)
    }

    /// The copy of the personal object `object_id` a push presents at
    /// `version` (`specs/Platform-Login-and-Credential-Sync.md` § "Object
    /// binding", "Which version is bound"): the version after the object's
    /// floor at the relay vault it pushes to, or the stored version + 1 after
    /// a `409`. A format-2 copy whose file records another version is
    /// re-bound to `version` (KEK only, the payload unchanged), which needs
    /// an unlocked session ([`VaultError::Locked`]); one already bound at
    /// `version` is returned as it is. A format-1 copy binds no version and is
    /// returned as it is, except on a vault this device migrated, which never
    /// pushes one ([`VaultError::FormatDowngrade`]). `Ok(None)` when the vault
    /// holds no such object.
    pub fn personal_copy_for_push(
        &mut self,
        object_id: &str,
        version: u64,
    ) -> Result<Option<SealedObject>> {
        let Some(object) = self.read_sealed_object(object_id)? else {
            return Ok(None);
        };
        match object.format() {
            ObjectFormat::Format2 => {
                if object.bound_version == Some(version) && object.id == object_id {
                    return Ok(Some(object));
                }
                let umk = self.unlocked()?.umk.clone();
                let vault_id = self.object_vault_id()?;
                Ok(Some(object.rebound(&umk, &umk, &vault_id, version)?))
            }
            ObjectFormat::Format1 => {
                if object_id.starts_with(HANDOVER_PREFIX) || !self.refuses_format_1()? {
                    Ok(Some(object))
                } else {
                    Err(VaultError::FormatDowngrade(object_id.to_string()))
                }
            }
            ObjectFormat::Mixed => Err(CryptoError::Decryption.into()),
        }
    }

    /// Record that a relay stored `pushed` (a copy
    /// [`Self::personal_copy_for_push`] returned) at `version`: a format-2
    /// copy re-bound for the push is written to its file first, and then the
    /// ledger records the version as acknowledged. When the file holds another
    /// payload than the one pushed (a local write since the push read it), the
    /// file and its ledger version stay, and the newer write is pushed by the
    /// next pass. A format-1 copy is recorded as before
    /// ([`Self::set_object_version`]). Returns whether the ledger recorded
    /// `version` for the copy.
    pub fn record_pushed_object(&mut self, pushed: &SealedObject, version: u64) -> Result<bool> {
        validate_object_id(&pushed.id)?;
        if pushed.format() != ObjectFormat::Format2 {
            self.set_object_version(&pushed.id, version)?;
            return Ok(true);
        }
        let _ledger = self.lock_ledger()?;
        let Some(current) = self.read_sealed_object(&pushed.id)? else {
            return Ok(false);
        };
        if current.sealed_secret != pushed.sealed_secret {
            return Ok(false);
        }
        if current.bound_version != pushed.bound_version
            || current.wrapped_dek != pushed.wrapped_dek
        {
            self.write_object(pushed)?;
        }
        let mut state = self.read_sync_state()?;
        state.mark_synced(&pushed.id, version);
        self.write_sync_state(&state)?;
        Ok(true)
    }

    /// Whether this device refuses format-1 objects of this vault: with the
    /// vault unlocked, its verdict; locked, a markers file that holds an entry
    /// for the vault, or that cannot be read, counts as migrated (fail closed),
    /// since the marker cannot be opened to tell.
    fn refuses_format_1(&mut self) -> Result<bool> {
        if self.is_unlocked() {
            return Ok(self.object_format_verdict()?.vault_format() != VaultFormat::Format1);
        }
        let vault_id = self.object_vault_id()?;
        Ok(match self.read_markers() {
            Markers::Absent => false,
            Markers::Unreadable => true,
            Markers::Parsed(map) => map.contains_key(&vault_id),
        })
    }

    /// Whether this device holds nothing of the vault yet: no object at rest
    /// and no ledger entry. A pull on such a device whose verdict is
    /// [`MarkerVerdict::NotMigrated`] takes the vault's format from the relay's
    /// objects that open (`specs/Platform-Login-and-Credential-Sync.md` §
    /// "Object binding", "A new device's first pass").
    pub fn holds_no_object(&self) -> Result<bool> {
        Ok(self.read_sync_state()?.objects.is_empty() && self.object_files()?.is_empty())
    }

    /// A new device's first pass found a format-2 object that opened under
    /// the relay's labels: a device of the vault ran the migration step.
    /// Holding nothing a step could certify, this device writes the vault's
    /// completed marker at once, and from then on writes and accepts format 2
    /// only. Refused unless the verdict is [`MarkerVerdict::NotMigrated`] and
    /// the device [holds no object](Self::holds_no_object): a device with
    /// objects at rest runs the step, which names them first.
    pub fn take_relay_format_2(&mut self) -> Result<()> {
        let umk = self.unlocked()?.umk.clone();
        let vault_id = self.object_vault_id()?;
        let _ledger = self.lock_ledger()?;
        let verdict = self.verdict_under(&umk, &vault_id)?;
        if verdict != MarkerVerdict::NotMigrated || !self.holds_no_object()? {
            return Err(VaultError::Malformed(
                "only a device that holds no object of a vault it has not migrated takes the \
                 vault's format from the relay",
            ));
        }
        self.write_format_marker(&umk, &vault_id, MigrationStep::Complete, verdict)?;
        self.clear_format_2_seen();
        Ok(())
    }

    /// Record that a relay presented `object_id` in format 2, and it opened,
    /// while this device has not migrated the vault: a sync pass installs and
    /// pushes nothing more for the vault until its user runs the step.
    pub fn record_format_2_seen(&self, object_id: &str) -> Result<()> {
        if self.format_2_seen()?.is_some() {
            return Ok(());
        }
        let record = Format2Seen {
            object_id: object_id.to_string(),
            seen_at: super::now_unix(),
        };
        let path = self.paths.vault_dir().join(FORMAT_2_SEEN_FILE);
        write_private(&path, &serde_json::to_vec_pretty(&record)?)
    }

    /// The objects this device awaits the relay's format-2 copies of: those it
    /// holds as personal objects in format 1 at rest, on a vault it migrated,
    /// with the vault unlocked (the step left them for the relay,
    /// [`FormatMigration::left_for_relay`]). A pull fetches each of them at
    /// any version from the one the relay acknowledged, also the version the
    /// ledger holds, so that a format-2 copy that opens under the relay's
    /// labels replaces it. A handover object, which stays
    /// in format 1, is never among them; neither is any object of a locked
    /// vault, whose marker cannot be opened.
    ///
    /// A pull asks once per pass, before it walks the listing: the verdict
    /// reads every object at rest, so asking per listed object would read the
    /// whole vault once for each of its objects.
    pub fn objects_awaiting_relay_format_2(&mut self) -> Result<BTreeSet<String>> {
        if !self.is_unlocked() || self.object_format_verdict()? != MarkerVerdict::Migrated {
            return Ok(BTreeSet::new());
        }
        Ok(self
            .personal_objects_at_rest()?
            .into_iter()
            .filter(|(id, object)| {
                !id.starts_with(HANDOVER_PREFIX) && object.format() == ObjectFormat::Format1
            })
            .map(|(id, _)| id)
            .collect())
    }

    /// The format marker this approving device seals into the enrollment
    /// grant for `device_id` ([`crate::EnrollmentGrant::format_marker`]), hex:
    /// format 1 on a vault this device has not migrated and has not seen
    /// migrated elsewhere, and format 2 otherwise. The step running, a marker
    /// missing beside a format-2 object at rest, or a markers file that cannot
    /// be read count as migrated (the grant fails closed), and so does a
    /// sighting ([`Self::format_2_seen`]): a format-2 copy that opened under
    /// the vault's key, which a relay cannot make. Requires an unlocked
    /// session.
    pub(super) fn seal_grant_format_marker(&mut self, device_id: &str) -> Result<String> {
        let umk = self.unlocked()?.umk.clone();
        let vault_id = self.object_vault_id()?;
        let format = if self.verdict_under(&umk, &vault_id)? == MarkerVerdict::NotMigrated
            && self.format_2_seen()?.is_none()
        {
            GRANT_MARKER_FORMAT_1
        } else {
            GRANT_MARKER_FORMAT_2
        };
        let blob = ah_vault_crypto::aead::seal(
            ah_vault_crypto::aead::AeadAlg::XChaCha20Poly1305,
            &umk,
            &[format],
            &grant_marker_ad(&vault_id, device_id),
        )?;
        Ok(crate::hex::encode(&blob))
    }

    /// Start a device that joined a migrated vault (its grant's marker names
    /// format 2). Called by the join once the vault's files are written.
    ///
    /// - A device that holds nothing of the vault (a new host) writes the
    ///   vault's completed marker under `umk`, so its first pass refuses
    ///   every format-1 copy, whatever the relay serves.
    /// - A host that enrolls again and keeps the objects it held, unmigrated
    ///   ([`Vault::join_with_grant_moving_aside`]), is not marked migrated:
    ///   its own unacknowledged writes are format 1, which only its step
    ///   certifies, and would otherwise become unreadable. It records the
    ///   vault as migrated elsewhere instead, as a format-2 copy that opened
    ///   would ([`Self::record_format_2_seen`], naming
    ///   [`ENROLLMENT_GRANT_SIGHTING`]): its sync pauses until its user runs
    ///   the step, which certifies only the device's own content and leaves
    ///   what a relay fed it for the relay's format-2 copies. Held objects
    ///   that came without their ledger (`ledger_held` false: a copied vault
    ///   whose sync state stayed behind) cannot be told from what a relay fed
    ///   the copy's source, so every one is recorded as relay content
    ///   ([`Self::relay_content`]) and the step certifies none of them.
    /// - A device that already writes and accepts format 2 only (the step
    ///   running, or a marker missing beside a format-2 object) is left as it
    ///   is; a migrated one forgets a sighting left from before, which would
    ///   otherwise pause every pass of a vault whose step does not run again.
    pub(super) fn start_migrated_from_grant(
        &self,
        umk: &SymmetricKey,
        ledger_held: bool,
    ) -> Result<()> {
        let vault_id = self.object_vault_id()?;
        let verdict = self.verdict_under(umk, &vault_id)?;
        match verdict {
            MarkerVerdict::NotMigrated => {}
            MarkerVerdict::Migrated => {
                self.clear_format_2_seen();
                return Ok(());
            }
            MarkerVerdict::Migrating | MarkerVerdict::Missing => return Ok(()),
            // `Invalid`, and any verdict a later release adds: fail closed.
            _ => {
                return Err(VaultError::Malformed(
                    "the format markers file cannot be read, and is not overwritten",
                ));
            }
        }
        if !self.holds_no_object()? {
            if !ledger_held {
                let _ledger = self.lock_ledger()?;
                let mut objects = self.relay_content()?;
                objects.extend(self.personal_objects_at_rest()?.into_iter().map(|(id, _)| id));
                write_private(
                    &self.paths.vault_dir().join(RELAY_CONTENT_FILE),
                    &serde_json::to_vec_pretty(&RelayContent { objects })?,
                )?;
            }
            return self.record_format_2_seen(ENROLLMENT_GRANT_SIGHTING);
        }
        self.write_format_marker(umk, &vault_id, MigrationStep::Complete, verdict)?;
        self.clear_format_2_seen();
        Ok(())
    }

    /// The personal objects whose content at rest came from a relay: a copy a
    /// pull installed, or content sealed from or merged with one
    /// ([`Vault::seal_relay_content_with_id`]), that this device has not
    /// replaced with content of its own since. A re-wrap (a UMK rotation) or
    /// a re-bind leaves an object's content as it was, and so its record; so
    /// does a re-seal of the same content.
    ///
    /// The migration step on a device that saw the vault migrated elsewhere
    /// certifies none of them ([`FormatMigration::left_for_relay`]): a write
    /// the relay never acknowledged is not this device's own content when it
    /// re-wrapped, re-sealed or merged what a relay served. Without a record
    /// (a vault written before it existed), or with one that does not parse,
    /// every object a relay ever confirmed counts: the record fails closed.
    pub fn relay_content(&self) -> Result<BTreeSet<String>> {
        let path = self.paths.vault_dir().join(RELAY_CONTENT_FILE);
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<RelayContent>(&bytes) {
                Ok(record) => Ok(record.objects),
                Err(_) => self.relay_content_by_ledger(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.relay_content_by_ledger(),
            Err(e) => Err(VaultError::io(&path, e)),
        }
    }

    /// Every object a relay ever confirmed: [`Self::relay_content`] for a
    /// vault without a readable record.
    fn relay_content_by_ledger(&self) -> Result<BTreeSet<String>> {
        Ok(self
            .read_sync_state()?
            .objects
            .iter()
            .filter(|(_, entry)| entry.synced_version.is_some())
            .map(|(id, _)| id.clone())
            .collect())
    }

    /// Record whether the content of `object_id` at rest came from a relay
    /// ([`Self::relay_content`]). The caller holds the ledger lock.
    pub(super) fn record_relay_content(&self, object_id: &str, from_relay: bool) -> Result<()> {
        let path = self.paths.vault_dir().join(RELAY_CONTENT_FILE);
        let mut objects = self.relay_content()?;
        let changed = if from_relay {
            objects.insert(object_id.to_string())
        } else {
            objects.remove(object_id)
        };
        if !changed && path.is_file() {
            return Ok(());
        }
        write_private(
            &path,
            &serde_json::to_vec_pretty(&RelayContent { objects })?,
        )
    }

    /// Whether a personal write of `plaintext` as `id` from `origin` leaves
    /// the object holding relay content ([`ContentOrigin`]). Asked before the
    /// write, while the content it replaces is at rest. A copy at rest that
    /// does not open keeps the record (it fails closed); a missing one is
    /// replaced by new content.
    pub(super) fn holds_relay_content_after(
        &mut self,
        id: &str,
        plaintext: &[u8],
        origin: ContentOrigin,
    ) -> Result<bool> {
        if origin == ContentOrigin::Relay {
            return Ok(true);
        }
        if !self.relay_content()?.contains(id) {
            return Ok(false);
        }
        Ok(match self.open_object(id) {
            Ok(current) => Zeroizing::new(current).as_slice() == plaintext,
            Err(VaultError::ObjectNotFound(_)) => false,
            Err(_) => true,
        })
    }

    /// The object a relay presented in format 2 on this vault, which this
    /// device has not migrated, if one was recorded
    /// ([`Self::record_format_2_seen`]): the vault's sync is paused until its
    /// user runs the migration step.
    pub fn format_2_seen(&self) -> Result<Option<String>> {
        let path = self.paths.vault_dir().join(FORMAT_2_SEEN_FILE);
        match fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice::<Format2Seen>(&bytes)
                .map(|record| record.object_id)
                .ok()
                .or_else(|| Some(String::new()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(VaultError::io(&path, e)),
        }
    }

    /// Forget the format-2 sighting once the vault is migrated on this device.
    fn clear_format_2_seen(&self) {
        let _ = fs::remove_file(self.paths.vault_dir().join(FORMAT_2_SEEN_FILE));
    }

    /// **The migration step** of this vault on this device
    /// (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding", "The
    /// migration step"), which only its user runs, once every device of the
    /// vault runs a release with format 2; never on unlock or on sight of an
    /// object. It writes the running marker durably, re-seals each format-1
    /// personal object at rest in format 2 ([`migrate_object`]), makes the
    /// re-sealed files and their ledger records durable, and then writes the
    /// completed marker:
    ///
    /// - an object the ledger holds is bound at the ledger's version + 1 and
    ///   recorded as a write of that version, so the next pass pushes it over
    ///   the relay's format-1 copy;
    /// - an object the ledger does not hold (a session credential, a payment
    ///   method) is bound at version 0 and stays out of the ledger;
    /// - a handover object is left as it is (its outer layer is sealed to one
    ///   device's key; the device that sent it writes it again);
    /// - an `ah-registry-credential/v1` payload must name this object (its
    ///   account and agent), or the object is refused and left in format 1;
    /// - on a device that has seen the vault migrated by another device (a
    ///   relay presented a format-2 copy that opened, [`Self::format_2_seen`]),
    ///   a format-1 object in sync with a relay (no local write since its last
    ///   pass) is left for the relay's format-2 copy
    ///   ([`FormatMigration::left_for_relay`]): only this device's own writes
    ///   that no relay has acknowledged, and the objects that never sync, are
    ///   certified there.
    ///
    /// It starts only on a vault not migrated ([`MarkerVerdict::NotMigrated`])
    /// and resumes only on its own running marker ([`MarkerVerdict::Migrating`]);
    /// on every other verdict it fails before writing anything. Idempotent: an
    /// object already in format 2 is left byte-for-byte as it is.
    pub fn migrate_to_format_2(&mut self) -> Result<FormatMigration> {
        let umk = self.unlocked()?.umk.clone();
        let vault_id = self.object_vault_id()?;
        let _ledger = self.lock_ledger()?;
        let verdict = self.verdict_under(&umk, &vault_id)?;
        if !matches!(
            verdict,
            MarkerVerdict::NotMigrated | MarkerVerdict::Migrating
        ) {
            return Err(VaultError::Crypto(CryptoError::InvalidParameter(
                "the migration step runs only on a vault this device has not migrated, or \
                 resumes its own interrupted run",
            )));
        }
        // A relay presented a format-2 copy of this vault that opened: another
        // device migrated it. This device's format-1 objects in sync with a
        // relay can be what a relay fed it (format 1 binds nothing: an older
        // copy relabelled as the current one), so they are not certified here.
        // Neither are those whose unacknowledged write only re-wrapped,
        // re-sealed or merged content a relay served ([`Self::relay_content`]).
        let migrated_elsewhere = self.format_2_seen()?.is_some();
        let relay_content = if migrated_elsewhere {
            self.relay_content()?
        } else {
            BTreeSet::new()
        };
        self.write_format_marker(&umk, &vault_id, MigrationStep::Running, verdict)?;
        let mut state = self.read_sync_state()?;
        let mut report = FormatMigration::default();
        for (id, object) in self.personal_objects_at_rest()? {
            if id.starts_with(HANDOVER_PREFIX) && object.format() == ObjectFormat::Format1 {
                report.left.push(id);
                continue;
            }
            // Recorded relay content is left whether or not the ledger holds
            // it: a held copy that came without its ledger is recorded whole
            // ([`Self::start_migrated_from_grant`]).
            if migrated_elsewhere
                && object.format() == ObjectFormat::Format1
                && (relay_content.contains(&id)
                    || state.get(&id).is_some_and(|entry| !entry.changed_since_sync()))
            {
                report.left_for_relay.push(id);
                continue;
            }
            let in_ledger = state.get(&id).is_some();
            let version = if in_ledger {
                self.next_write_version(&state, &id)?
            } else {
                0
            };
            let migrated = migrate_object(
                &umk,
                &object.wrapped_dek,
                &object.sealed_secret,
                MarkerVerdict::Migrating,
                |plaintext| {
                    if !payload_names_object(&id, plaintext) {
                        return Err(CryptoError::InvalidParameter(
                            "the payload names another object than the one it is stored as",
                        ));
                    }
                    Ok(
                        ObjectBinding::live(vault_id.as_bytes(), id.as_bytes(), version)
                            .with_tombstone(payload_is_tombstone(plaintext)),
                    )
                },
            );
            match migrated {
                // An object a run interrupted after its re-seal and before its
                // ledger write: the file is bound above the ledger's version.
                // Record that write now, as the run would have, so the next
                // pass pushes it; the file stays as it is.
                Ok(Migration::Current)
                    if in_ledger
                        && object.bound_version.is_some_and(|bound| {
                            state.get(&id).is_some_and(|entry| bound > entry.version)
                        }) =>
                {
                    let bound = object.bound_version.unwrap_or(version);
                    state.record_write(&id);
                    if let Some(entry) = state.objects.get_mut(&id) {
                        entry.version = bound;
                    }
                    report.resealed.push(id);
                }
                Ok(Migration::Current) => report.current.push(id),
                Ok(Migration::Resealed(envelope)) => {
                    let resealed = SealedObject {
                        version: SEALED_OBJECT_FORMAT_2,
                        id: id.clone(),
                        bound_version: Some(version),
                        wrapped_dek: envelope.wrapped_dek,
                        sealed_secret: envelope.sealed_secret,
                    };
                    self.write_object(&resealed)?;
                    if in_ledger {
                        state.record_write(&id);
                        if let Some(entry) = state.objects.get_mut(&id) {
                            entry.version = version;
                        }
                    }
                    report.resealed.push(id);
                }
                Err(error) => report.refused.push((id, error.to_string())),
            }
        }
        self.write_sync_state(&state)?;
        sync_dir(&self.paths.objects_dir())?;
        sync_dir(&self.paths.vault_dir())?;
        self.write_format_marker(
            &umk,
            &vault_id,
            MigrationStep::Complete,
            MarkerVerdict::Migrating,
        )?;
        self.clear_format_2_seen();
        Ok(report)
    }

    /// Re-seal this vault's format marker, and re-bind every format-2
    /// personal object at rest, from `old_umk` to `new_umk` (a UMK rotation).
    /// A format-2 object moves to the version its ledger entry moves to (the
    /// rotation bumps it); an object outside the ledger keeps its version. The
    /// marker keeps its step; a verdict that fails closed is left to fail
    /// closed under the new UMK too.
    pub(super) fn rotate_format_2(
        &self,
        old_umk: &SymmetricKey,
        new_umk: &SymmetricKey,
        object: &SealedObject,
        to_version: Option<u64>,
    ) -> Result<SealedObject> {
        let vault_id = self.object_vault_id()?;
        let from = object.bound_version.ok_or(VaultError::Malformed(
            "a format-2 object file records no bound version",
        ))?;
        let wrapped_dek = rebind_blobs(
            old_umk,
            new_umk,
            &object.wrapped_dek,
            &object.sealed_secret,
            &vault_id,
            &object.id,
            from,
            to_version.unwrap_or(from),
        )?;
        Ok(SealedObject {
            version: SEALED_OBJECT_FORMAT_2,
            id: object.id.clone(),
            bound_version: Some(to_version.unwrap_or(from)),
            wrapped_dek,
            sealed_secret: object.sealed_secret.clone(),
        })
    }

    /// The verdict under `old_umk` before a UMK rotation, to re-seal the
    /// marker under the new one afterwards ([`Self::reseal_marker`]).
    pub(super) fn marker_before_rotation(&self, old_umk: &SymmetricKey) -> Result<MarkerVerdict> {
        let vault_id = self.object_vault_id()?;
        self.verdict_under(old_umk, &vault_id)
    }

    /// Re-seal the marker the verdict `before` recorded under `new_umk`: a
    /// completed or running marker keeps its step; no marker stays none; a
    /// verdict that fails closed is not repaired by a rotation.
    pub(super) fn reseal_marker(
        &self,
        before: MarkerVerdict,
        new_umk: &SymmetricKey,
    ) -> Result<()> {
        let vault_id = self.object_vault_id()?;
        match before {
            MarkerVerdict::Migrated => {
                self.write_format_marker(new_umk, &vault_id, MigrationStep::Complete, before)
            }
            MarkerVerdict::Migrating => {
                self.write_format_marker(new_umk, &vault_id, MigrationStep::Running, before)
            }
            _ => Ok(()),
        }
    }

    /// Seal and write the marker of `vault_id` recording `step`, given
    /// `current`, replacing the markers file whole (a temporary file, flushed,
    /// renamed over it, and the directory flushed). A markers file that cannot
    /// be read is never overwritten: it is an invalid marker for every vault,
    /// and replacing it would turn the other vaults' markers into none.
    fn write_format_marker(
        &self,
        umk: &SymmetricKey,
        vault_id: &str,
        step: MigrationStep,
        current: MarkerVerdict,
    ) -> Result<()> {
        let blob = seal_format_marker(umk, vault_id.as_bytes(), step, current)?;
        let mut markers = match self.read_markers() {
            Markers::Absent => BTreeMap::new(),
            Markers::Parsed(map) => map,
            Markers::Unreadable => {
                return Err(VaultError::Malformed(
                    "the format markers file cannot be read, and is not overwritten",
                ));
            }
        };
        markers.insert(
            vault_id.to_string(),
            serde_json::Value::String(crate::hex::encode(&blob)),
        );
        let file = MarkersFile {
            version: MARKERS_FILE_VERSION,
            markers,
        };
        let path = self.paths.format_markers_file();
        write_private(&path, &serde_json::to_vec_pretty(&file)?)?;
        sync_dir(&self.paths.vault_dir())
    }

    /// Read `vault/format-markers.json`.
    fn read_markers(&self) -> Markers {
        let path = self.paths.format_markers_file();
        match fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Markers::Absent,
            Err(_) => Markers::Unreadable,
            Ok(bytes) => match serde_json::from_slice::<MarkersFile>(&bytes) {
                Ok(file) if file.version == MARKERS_FILE_VERSION => Markers::Parsed(file.markers),
                _ => Markers::Unreadable,
            },
        }
    }

    /// The ids of the object files under `vault/objects/`.
    fn object_files(&self) -> Result<Vec<String>> {
        let dir = self.paths.objects_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut ids = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| VaultError::io(&dir, e))? {
            let path = entry.map_err(|e| VaultError::io(&dir, e))?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                if validate_object_id(stem).is_ok() {
                    ids.push(stem.to_string());
                }
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// The personal objects at rest, by the id their file is stored under. A
    /// shared object's file, or one that does not parse, is skipped.
    fn personal_objects_at_rest(&self) -> Result<Vec<(String, SealedObject)>> {
        let mut objects = Vec::new();
        for id in self.object_files()? {
            let path = self.paths.object_file(&id);
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if serde_json::from_slice::<SharedObject>(&bytes).is_ok() {
                continue;
            }
            if let Ok(object) = serde_json::from_slice::<SealedObject>(&bytes) {
                objects.push((id, object));
            }
        }
        Ok(objects)
    }

    /// Refuse a format-2 copy of `object_id` bound below the version the
    /// ledger acknowledged for it: an older copy.
    fn ensure_not_older_than_acknowledged(&self, object_id: &str, version: u64) -> Result<()> {
        let acknowledged =
            self.read_sync_state()?.get(object_id).and_then(|state| state.synced_version);
        match acknowledged {
            Some(acknowledged) if version < acknowledged => Err(VaultError::StaleObject {
                object_id: object_id.to_string(),
                version,
                acknowledged,
            }),
            _ => Ok(()),
        }
    }
}

/// Flush a directory, so a rename into it is durable. Best effort off Unix.
fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        if dir.is_dir() {
            let handle = fs::File::open(dir).map_err(|e| VaultError::io(dir, e))?;
            handle.sync_all().map_err(|e| VaultError::io(dir, e))?;
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Whether the plaintext of the object stored as `id` names that object, as
/// the migration step checks before it certifies a format-1 object
/// (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding", "The
/// migration step"). An `ah-registry-credential/v1` payload names its account
/// and agent, and the object is `acct/{account}/{agent}` (sanitized). Any
/// other payload carries no name to check, and passes.
fn payload_names_object(id: &str, plaintext: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Account {
        name: String,
        agent: String,
    }
    #[derive(Deserialize)]
    struct Envelope {
        format: String,
        account: Account,
    }
    let Ok(envelope) = serde_json::from_slice::<Envelope>(plaintext) else {
        return true;
    };
    if envelope.format != "ah-registry-credential/v1" {
        return true;
    }
    let name = &envelope.account.name;
    match agent_object_segment(&envelope.account.agent) {
        Some(agent) => crate::object::object_id(name, agent) == id,
        // An agent this table does not know (added after it): the account name
        // must still be the object's.
        None => id.starts_with(&crate::object::object_id(name, "")),
    }
}

/// The object-id segment of an agent, by the name an
/// `ah-registry-credential/v1` payload serializes it under: the
/// `AgentSoftware` variant name, mapped as `AgentSoftware::cli_arg` maps it
/// (`crates/ah-domain-types/src/agent.rs`), which `ah-vault` does not depend
/// on. `None` for a name this table does not know.
fn agent_object_segment(serialized: &str) -> Option<&'static str> {
    Some(match serialized {
        "Codex" => "codex",
        "Claude" => "claude",
        "Copilot" => "copilot",
        "Gemini" => "gemini",
        "Opencode" => "opencode",
        "Qwen" => "qwen",
        "CursorCli" => "cursor-cli",
        "Cursor" => "cursor-gui",
        "Goose" => "goose",
        "Grok" => "grok",
        "Amp" => "amp",
        "Muse" => "muse",
        "Zcode" => "zcode",
        "MinimaxCode" => "minimax-code",
        "AntiGravity" => "agy",
        "Antigravity" => "antigravity",
        "Acp" => "acp",
        "CloudCodex" => "cloud-codex",
        "CloudCopilot" => "cloud-copilot",
        "CloudCursor" => "cloud-cursor",
        "CloudJules" => "cloud-jules",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A payload names the object it is stored as by its account and agent;
    /// one moved to another account's or agent's id does not.
    #[test]
    fn a_registry_payload_names_its_own_object_only() {
        let payload =
            br#"{"format":"ah-registry-credential/v1","account":{"name":"work","agent":"Claude"}}"#;
        assert!(payload_names_object("acct_work_claude", payload));
        assert!(!payload_names_object("acct_home_claude", payload));
        assert!(!payload_names_object("acct_work_codex", payload));
        let cursor =
            br#"{"format":"ah-registry-credential/v1","account":{"name":"w","agent":"Cursor"}}"#;
        assert!(payload_names_object("acct_w_cursor-gui", cursor));
        let unknown =
            br#"{"format":"ah-registry-credential/v1","account":{"name":"w","agent":"Next"}}"#;
        assert!(payload_names_object("acct_w_next", unknown));
        assert!(!payload_names_object("acct_x_next", unknown));
        assert!(payload_names_object("svc_figma_figma", b"not json"));
    }

    /// **An interrupted step resumes its ledger writes.** A run that re-sealed
    /// an object and stopped before the ledger recorded the write leaves the
    /// running marker, the file in format 2 bound at the ledger's version + 1,
    /// and the ledger as it was. Resumed, the step records that write (the
    /// file stays), so the next pass pushes the object as the run would have;
    /// before, the object counted as current and was never pushed.
    #[test]
    fn a_resumed_step_records_the_writes_an_interrupted_run_left() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = Vault::open(dir.path().join("credentials"));
        vault.create("passphrase").expect("create the vault");
        vault.unlock("passphrase").expect("unlock the vault");
        let id = crate::object::object_id("work", "claude");
        vault.seal_personal_with_id(&id, br#"{"token":"work-1"}"#).expect("seal");
        vault.set_object_version(&id, 4).expect("acknowledged at 4");
        let ledger_before = fs::read(vault.paths.sync_state_file()).expect("the ledger");

        let first = vault.migrate_to_format_2().expect("the step");
        assert_eq!(first.resealed, vec![id.clone()]);
        let resealed = vault.read_sealed_object(&id).expect("read").expect("held");
        assert_eq!(resealed.bound_version, Some(5));

        // The interruption: the ledger as it was, and the running marker.
        write_private(&vault.paths.sync_state_file(), &ledger_before).expect("the old ledger");
        let umk = vault.unlocked().expect("unlocked").umk.clone();
        let vault_id = vault.object_vault_id().expect("vault id");
        vault
            .write_format_marker(
                &umk,
                &vault_id,
                MigrationStep::Running,
                MarkerVerdict::Migrating,
            )
            .expect("the running marker");
        assert_eq!(
            vault.object_format_verdict().expect("verdict"),
            MarkerVerdict::Migrating
        );
        let entry = vault.read_sync_state().expect("ledger").get(&id).cloned().expect("entry");
        assert_eq!((entry.version, entry.synced_version), (4, Some(4)));

        let resumed = vault.migrate_to_format_2().expect("the resumed step");
        assert_eq!(resumed.resealed, vec![id.clone()], "{resumed:?}");
        assert!(resumed.current.is_empty(), "{resumed:?}");
        let entry = vault.read_sync_state().expect("ledger").get(&id).cloned().expect("entry");
        assert_eq!((entry.version, entry.synced_version), (5, Some(4)));
        assert!(entry.changed_since_sync(), "the next pass pushes it");
        let at_rest = vault.read_sealed_object(&id).expect("read").expect("held");
        assert_eq!(
            (
                at_rest.bound_version,
                &at_rest.wrapped_dek,
                &at_rest.sealed_secret
            ),
            (
                resealed.bound_version,
                &resealed.wrapped_dek,
                &resealed.sealed_secret
            ),
            "the file stays as the interrupted run left it"
        );
        assert_eq!(
            vault.object_format_verdict().expect("verdict"),
            MarkerVerdict::Migrated
        );

        // Resumed once more on a completed vault, it refuses to run.
        assert!(vault.migrate_to_format_2().is_err());
    }

    /// **The objects a pull re-fetches for format 2 are known once per pass.**
    /// On a vault this device has not migrated, none; after a step that left
    /// an object in sync with the relay in format 1, that object, and neither
    /// the object the step re-sealed nor a handover object (which stays in
    /// format 1); on a locked vault, none, as its marker cannot be opened.
    #[test]
    fn the_objects_awaiting_the_relays_format_2_copies_are_listed_at_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = Vault::open(dir.path().join("credentials"));
        vault.create("passphrase").expect("create the vault");
        vault.unlock("passphrase").expect("unlock the vault");
        let synced = crate::object::object_id("work", "claude");
        let written = crate::object::object_id("home", "claude");
        let handover = format!("{HANDOVER_PREFIX}device-b_{synced}");
        vault.seal_personal_with_id(&synced, br#"{"token":"work-1"}"#).expect("seal");
        vault.set_object_version(&synced, 3).expect("acknowledged at 3");
        vault.seal_personal_with_id(&written, br#"{"token":"home-1"}"#).expect("seal");
        vault.seal_personal_with_id(&handover, br#"{"token":"work-1"}"#).expect("seal");
        assert!(
            vault.objects_awaiting_relay_format_2().expect("awaiting").is_empty(),
            "an unmigrated vault awaits nothing"
        );

        vault.record_format_2_seen(&synced).expect("seen migrated elsewhere");
        let step = vault.migrate_to_format_2().expect("the step");
        assert_eq!(step.left_for_relay, vec![synced.clone()], "{step:?}");
        assert_eq!(step.resealed, vec![written.clone()], "{step:?}");
        assert_eq!(
            vault.objects_awaiting_relay_format_2().expect("awaiting"),
            BTreeSet::from([synced.clone()])
        );

        vault.lock();
        assert!(vault.objects_awaiting_relay_format_2().expect("awaiting").is_empty());
    }

    /// **A write that only re-wrapped, re-sealed or merged relay content is
    /// not this device's own.** Four objects are installed as a relay's
    /// copies. A UMK re-wrap then bumps every version (as a revocation does);
    /// one object gets new content of the device's own, one is sealed again
    /// with the content it holds (a snapshot written back unchanged), one is
    /// sealed with content merged with the relay's copy. Each write is
    /// unacknowledged, yet on a device that saw the vault migrated elsewhere
    /// the step certifies only the object with the device's own content, and
    /// one the device sealed itself and never synced.
    #[test]
    fn relay_content_is_not_certified_as_the_devices_own_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = Vault::open(dir.path().join("credentials"));
        vault.create("passphrase").expect("create the vault");
        vault.unlock("passphrase").expect("unlock the vault");
        let [rewrapped, own, resealed, merged, never_synced] =
            ["a", "b", "c", "d", "e"].map(|name| crate::object::object_id(name, "claude"));
        for id in [&rewrapped, &own, &resealed, &merged, &never_synced] {
            vault.seal_personal_with_id(id, br#"{"token":"1"}"#).expect("seal");
        }
        assert!(vault.relay_content().expect("record").is_empty());
        for id in [&rewrapped, &own, &resealed, &merged] {
            let copy = vault.read_sealed_object(id).expect("read").expect("held");
            vault.write_sealed_object(&copy, 3).expect("installed as a relay's copy");
        }
        let umk = vault.unlocked().expect("unlocked").umk.clone();
        vault.rewrap_all_objects(&umk, &umk).expect("re-wrap");
        vault.seal_personal_with_id(&own, br#"{"token":"2"}"#).expect("own content");
        vault
            .seal_personal_with_id(&resealed, br#"{"token":"1"}"#)
            .expect("the same content");
        vault
            .seal_relay_content_with_id(&merged, br#"{"token":"1","merged":true}"#)
            .expect("merged content");
        let state = vault.read_sync_state().expect("ledger");
        for id in [&rewrapped, &own, &resealed, &merged, &never_synced] {
            assert!(state.get(id).expect("entry").changed_since_sync(), "{id}");
        }
        assert_eq!(
            vault.relay_content().expect("record"),
            BTreeSet::from([rewrapped.clone(), resealed.clone(), merged.clone()])
        );

        vault.record_format_2_seen(&own).expect("seen migrated elsewhere");
        let step = vault.migrate_to_format_2().expect("the step");
        let left: BTreeSet<_> = step.left_for_relay.iter().cloned().collect();
        let certified: BTreeSet<_> = step.resealed.iter().cloned().collect();
        assert_eq!(
            left,
            BTreeSet::from([rewrapped.clone(), resealed.clone(), merged.clone()]),
            "{step:?}"
        );
        assert_eq!(certified, BTreeSet::from([own, never_synced]), "{step:?}");
        let at_rest = vault.read_sealed_object(&merged).expect("read").expect("held");
        assert_eq!(at_rest.format(), ObjectFormat::Format1, "not certified");
    }

    /// **The record fails closed.** Without a record, or with one that does
    /// not parse, every object a relay ever confirmed counts as relay content.
    #[test]
    fn a_missing_or_unreadable_relay_content_record_counts_every_synced_object() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = Vault::open(dir.path().join("credentials"));
        vault.create("passphrase").expect("create the vault");
        vault.unlock("passphrase").expect("unlock the vault");
        let synced = crate::object::object_id("work", "claude");
        let local = crate::object::object_id("home", "claude");
        vault.seal_personal_with_id(&synced, br#"{"token":"1"}"#).expect("seal");
        vault.seal_personal_with_id(&local, br#"{"token":"1"}"#).expect("seal");
        vault.set_object_version(&synced, 2).expect("acknowledged at 2");
        let path = vault.paths.vault_dir().join(RELAY_CONTENT_FILE);
        assert!(path.is_file(), "a seal writes the record");
        assert!(vault.relay_content().expect("record").is_empty());

        fs::remove_file(&path).expect("remove the record");
        assert_eq!(
            vault.relay_content().expect("record"),
            BTreeSet::from([synced.clone()])
        );
        fs::write(&path, b"not json").expect("an unreadable record");
        assert_eq!(
            vault.relay_content().expect("record"),
            BTreeSet::from([synced])
        );
    }

    /// **Relay content is recorded before it is written.** On each path that
    /// writes content a relay served (a seal of merged content, a snapshot's
    /// install, a pull's install), a write whose record cannot be written
    /// (here the record's path is a directory) leaves the device's own
    /// content at rest: the content at rest never runs ahead of the record,
    /// so a write that stops between the two leaves the object counted as
    /// relay content, which fails closed.
    #[test]
    fn relay_content_that_cannot_be_recorded_is_not_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = Vault::open(dir.path().join("credentials"));
        vault.create("passphrase").expect("create the vault");
        vault.unlock("passphrase").expect("unlock the vault");
        let id = crate::object::object_id("work", "claude");
        vault.seal_personal_with_id(&id, br#"{"token":"relay"}"#).expect("seal");
        let relay_copy = vault.read_sealed_object(&id).expect("read").expect("held");
        vault.seal_personal_with_id(&id, br#"{"token":"own"}"#).expect("own content");
        let path = vault.paths.vault_dir().join(RELAY_CONTENT_FILE);
        fs::remove_file(&path).expect("remove the record");
        fs::create_dir(&path).expect("a record that cannot be written");
        let at_rest = |vault: &mut Vault| vault.open_object(&id).expect("open");

        let merged = vault.seal_relay_content_with_id(&id, br#"{"token":"merged"}"#);
        assert!(merged.is_err(), "{merged:?}");
        assert_eq!(at_rest(&mut vault), br#"{"token":"own"}"#, "a merge");

        let installed = vault.write_sealed_object(&relay_copy, 3);
        assert!(installed.is_err(), "{installed:?}");
        assert_eq!(at_rest(&mut vault), br#"{"token":"own"}"#, "a snapshot");

        let pulled = vault.open_pulled_object(&relay_copy, &id, 3).expect("opens");
        let installed = vault.install_pulled_object(&pulled);
        assert!(installed.is_err(), "{installed:?}");
        assert_eq!(at_rest(&mut vault), br#"{"token":"own"}"#, "a pull");
    }
}
