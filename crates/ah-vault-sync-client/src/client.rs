// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sync protocol client: push/pull of opaque vault objects over the
//! platform blind relay, with last-writer-wins conflict resolution.
//!
//! ## Object encoding on the wire
//!
//! A local object is the JSON `ah-vault` writes to `vault/objects/<id>.json` —
//! either a personal [`ah_vault::SealedObject`] (DEK wrapped under the UMK, M4)
//! or a team-shared [`ah_vault::SharedObject`] (DEK wrapped under the Team Key
//! with M7 authorized-refresher provenance, M6/M7). Both are only opaque
//! ciphertext + non-secret headers. The client wraps the object's JSON in a
//! small **tagged envelope** ([`crate::objectkind`]) carrying an object-kind
//! discriminator, hex-encodes that into the platform's `ciphertext` field, and
//! the platform stores it verbatim — it never sees plaintext nor parses the
//! object internals (the zero-knowledge / blind-relay guarantee). On pull the
//! reverse: hex-decode → parse the envelope → reconstruct the correct type →
//! install + verify locally (UMK for personal; Team Key + provenance for
//! shared).
//!
//! ## Versioning
//!
//! The platform enforces optimistic concurrency: a write must present the next
//! version (1 for a fresh object, `stored + 1` for a replacement). The client
//! tracks the last-acknowledged version in the local sync-state ledger and
//! advances it on each accepted write/fetch, so a steady state is a no-op. This
//! is identical for personal and shared objects (the platform never
//! distinguishes them — they are both opaque rows keyed by object id).
//!
//! Each version a relay acknowledges is also a **floor** for that relay
//! ([`crate::integrity`], [`crate::floors`], `specs/Credential-Threat-Model.md`
//! control 8): a relay listing, fetch or write acknowledgement that puts an
//! acknowledged object below it, or no longer holds the object, is refused for
//! that object, and so is a write the relay acknowledges at another version
//! than the one it was asked to store. Nothing from the answer is installed,
//! nothing is uploaded over it, the local copy and its floor stay, and the
//! alert is recorded in [`SyncReport::relay_integrity`] (a caller that fails
//! closed turns it into [`SyncError::RelayIntegrity`] with
//! [`SyncReport::ensure_relay_integrity`]).
//!
//! Floors are kept per **configured** relay vault ([`crate::RelayIdentity`]:
//! the configured server origin and vault, never the token's claims or
//! anything else the relay sends). Only a configuration change starts fresh
//! floors, reported in [`SyncReport::fresh_relay`]; a token that names another
//! org or user than the one recorded for the configured relay vault refuses
//! the pass ([`SyncError::RelayIdentityChanged`]) with the floors kept. A push
//! presents, as its base, the version this relay last acknowledged to this
//! device, so a relay copy this device never saw (another device's, after the
//! vault synced with another relay meanwhile) is never overwritten: the relay
//! refuses the put as stale, and the conflict is resolved. An acknowledgement
//! is recorded, in
//! the vault and as the floor, under the floor store's lock and only when it
//! is not below the floor recorded meanwhile: a floor only rises, and an
//! answer that arrives after another pass of the same vault recorded a newer
//! one is dropped instead of installed. A floor is lowered only by the
//! explicit user action [`VaultSyncClient::accept_relay_loss`] (or forgotten
//! with the object, when the vault no longer holds it).
//!
//! ## Format 2: the relay's labels are authenticated
//!
//! A personal object in format 2 (`specs/Platform-Login-and-Credential-Sync.md`
//! § "Object binding") binds the vault's id, its object id, its version and
//! its tombstone flag into its AEAD associated data. A pulled copy is
//! installed only once it opened under the labels the reader holds: the id it
//! asked for, the version the listing named, and the vault's id
//! ([`ah_vault::Vault::open_pulled_object`]). A copy that does not open under
//! them (an older ciphertext relabelled with a current version, one moved
//! from another object or vault, a replayed tombstone) is refused as
//! [`RelayIntegrityViolation::Unauthenticated`], and a fetch that serves an
//! older version than the listing named as
//! [`RelayIntegrityViolation::ServedBelowListing`]: with the floors, a relay
//! can no longer present an older copy as a current one.
//!
//! The version a copy binds is the relay's, decided at the push (§ "Which
//! version is bound"): a push presents the version after the object's floor
//! (the client's `put_slot`) and re-binds the copy to it when its
//! file records another version ([`ah_vault::Vault::personal_copy_for_push`]:
//! the DEK wrap only, the payload unchanged). The re-bound file is written
//! once the relay acknowledged it, then the ledger and the floor record the
//! version ([`ah_vault::Vault::record_pushed_object`]).
//!
//! A device writes and accepts format 2 for a vault only once its user ran
//! the migration step there ([`ah_vault::Vault::migrate_to_format_2`]), or,
//! on a device that holds nothing of the vault yet, once its first pass found
//! a format-2 copy that opened ([`ah_vault::Vault::take_relay_format_2`], §
//! "A new device's first pass"). On a migrated vault a format-1 copy, which
//! binds nothing, is a **format downgrade** ([`SyncReport::format_downgrades`]):
//! refused, never installed or pushed. On a vault this device has not
//! migrated, a format-2 copy that opens shows that a device of the vault ran
//! the step: the pass installs and pushes nothing more, and the vault's sync
//! stays paused ([`SyncReport::migration_required`]) until its user runs the
//! step on this device. A locked vault opens nothing: it installs no pulled
//! personal copy and pushes only the copies already bound at the version the
//! push presents, and leaves the others to a pass of the unlocked vault
//! ([`SyncReport::deferred`]).
//!
//! Shared objects and handover objects are still format 1, which binds no
//! version: for them the floors are the only rollback check.
//!
//! ## Conflict resolution
//!
//! When a push is rejected as stale (409), another device advanced the object.
//! The client fetches the remote copy, decrypts both candidates, and applies the
//! freshness rules in [`crate::conflict`] (or the merger's decision, for a
//! merged object). If the local copy is fresher it re-pushes at
//! `remote_version + 1`; otherwise the remote copy wins (last-writer-wins). A
//! remote copy refused by the checks below, or one that does not open under
//! the relay's labels, never wins. A shared object decrypts via the team's
//! Team Key after its M7 provenance verifies; a personal object decrypts under
//! the UMK, only under the labels the relay presented. A locked vault resolves
//! nothing and defers the object ([`SyncReport::deferred`]).
//!
//! ## Shared-object provenance gate
//!
//! On pull (and during conflict resolution) a shared object is **only** accepted
//! when its authorized-refresher provenance verifies against the team's
//! designated refresher ([`ah_vault::SharedObject::open_verified`], reused
//! verbatim from M7). A tampered or unauthorized version, or one for an id its
//! team designated no refresher for, is rejected and never installed
//! ([`SyncReport::rejected`]). Verifying reads the team's public roster and
//! needs no unlock, so a locked vault gates a pulled shared copy too; a copy
//! whose team this device does not know (yet) is deferred, not installed
//! ([`SyncReport::deferred`]), and fetched again by a later pass.

use ah_vault::{
    HANDOVER_PREFIX, LocalObject, PulledObject, SealedObject, SharedObject, TeamKey, TeamState,
    Vault, VaultError, validate_object_id,
};
use ah_vault_crypto::vault_format::MarkerVerdict;

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::conflict::{Candidate, Winner, resolve};
use crate::error::{Result, SyncError};
use crate::floors::{self, IdentityChange, RelayIdentity, TokenIdentity};
use crate::integrity::{self, RelayIntegrityViolation};
use crate::merge::{ConflictDecision, ObjectMerger, PullDecision};
use crate::objectkind::{self, WireObject};
use crate::transport::{PutOutcome, VaultSyncTransport};
use crate::wire::GetObjectResponse;

/// A summary of what a single `sync_once` pass did, for status/`--dry-run`
/// reporting and tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Object ids pushed (newly stored or replaced on the server).
    pub pushed: Vec<String>,
    /// Object ids pulled (installed/updated locally from the server).
    pub pulled: Vec<String>,
    /// Object ids where a conflict was detected and resolved.
    pub conflicts: Vec<String>,
    /// Object ids already in sync (no action needed).
    pub unchanged: Vec<String>,
    /// Object ids rejected on pull because their shared-object provenance failed
    /// to verify against the team's authorized refresher (M7). These are never
    /// installed; they are surfaced so a caller can audit a relay tampering.
    pub rejected: Vec<String>,
    /// Object ids whose two concurrent versions the installed
    /// [`ObjectMerger`] merged into a new version (pushed, or sealed locally
    /// for the next push).
    pub merged: Vec<String>,
    /// Object ids whose remote copy the installed [`ObjectMerger`] refused on
    /// pull (a sealed revision lower than the local one); the local copy
    /// stays.
    pub refused: Vec<String>,
    /// **Relay integrity alerts** (`specs/Credential-Threat-Model.md` control
    /// 8, [`crate::integrity`]): each time the relay presented an object below
    /// the version it acknowledged earlier (a rollback), no longer held it (a
    /// deletion), or acknowledged a write at another version than the one it
    /// was asked to store. Each such object was refused: nothing from the
    /// contradicting answer was installed or recorded, nothing was uploaded
    /// over it, and its local copy, ledger entry and floor stayed. Each alert
    /// is also logged as a `tracing` error under
    /// [`crate::integrity::ALERT_TARGET`]. Ordered by object id, each distinct
    /// alert once.
    pub relay_integrity: Vec<RelayIntegrityViolation>,
    /// Set on the first pass against a configured relay vault without floors
    /// while the floor store holds the floors of other relay vaults: a
    /// **configuration change** (another server, or another configured vault)
    /// started fresh floors for it ([`crate::floors`]). The floors of the
    /// relay vaults left behind are kept, and apply again when the
    /// configuration returns to them. Nothing a relay sends starts fresh
    /// floors.
    pub fresh_relay: Option<RelayIdentity>,
    /// **Format downgrades** (`specs/Platform-Login-and-Credential-Sync.md`
    /// § "Object binding"): personal objects the relay presented in format 1,
    /// which binds nothing, to a vault this device migrated (or treats as
    /// migrated, failing closed), and local format-1 copies such a vault does
    /// not push. Each was refused: nothing from the copy was installed or
    /// uploaded, and its floor and the local copy stayed. Each is also logged
    /// as a `tracing` error under [`crate::integrity::ALERT_TARGET`].
    pub format_downgrades: Vec<String>,
    /// Set when the vault's sync is **paused for the migration step**: the
    /// relay presented this personal object in format 2, and it opened, while
    /// this device has not migrated the vault, so a device of the vault ran
    /// the step. The pass installed and pushed nothing more, and every pass
    /// after it asks the relay nothing until the vault's user runs the step on
    /// this device ([`ah_vault::Vault::migrate_to_format_2`]).
    pub migration_required: Option<String>,
    /// Set when this was a **new device's first pass** and it took the vault's
    /// format from the relay: a format-2 copy opened under the relay's labels,
    /// so the device wrote the vault's completed marker before it installed
    /// anything, and refused the format-1 copies the relay presented
    /// ([`ah_vault::Vault::take_relay_format_2`]).
    pub took_relay_format_2: bool,
    /// Personal object ids the pass left to a pass of the unlocked vault: a
    /// pulled copy a locked vault cannot open (and so does not install), and a
    /// format-2 copy whose push needs a re-bind under the vault's key.
    pub deferred: Vec<String>,
    /// Puts this pass spent walking relay counters up to the versions the
    /// ledger acknowledged (`VaultSyncClient::walk_counter`). A pass stops
    /// walking at the client's budget ([`VaultSyncClient::with_walk_budget`]).
    pub walk_puts: u64,
    /// Objects whose relay counter this pass left below the version the
    /// ledger acknowledged because its walk budget ran out: nothing newer of
    /// them was pushed, and a later pass goes on from the floor this one
    /// raised. An object that stays here pass after pass sits far above its
    /// relay's counter; in format 1, which binds no version, a relay could
    /// have labelled a copy it served that high.
    pub walk_pending: Vec<String>,
}

impl SyncReport {
    /// The pass's relay integrity alerts ([`Self::relay_integrity`]) as
    /// [`SyncError::RelayIntegrity`], for a caller that fails closed on them;
    /// `Ok` when there are none. The pass already refused each contradicted
    /// object and kept its local copy: this only decides what the caller
    /// reports.
    pub fn ensure_relay_integrity(&self) -> Result<()> {
        if self.relay_integrity.is_empty() {
            return Ok(());
        }
        Err(SyncError::RelayIntegrity {
            violations: self.relay_integrity.clone(),
        })
    }
}

/// What a sync pass is allowed to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncDirection {
    /// Upload local objects only.
    Push,
    /// Download remote objects only.
    Pull,
    /// Both directions (the default for the background interval + `ah login`).
    Both,
}

/// The vault sync client: an unlocked [`Vault`] plus an authenticated
/// [`VaultSyncTransport`].
pub struct VaultSyncClient {
    transport: VaultSyncTransport,
    merger: Option<Arc<dyn ObjectMerger>>,
    /// The relay vault whose floors this client checks and raises
    /// ([`crate::floors`]).
    relay: RelayIdentity,
    /// The most puts one pass spends walking relay counters
    /// ([`Self::with_walk_budget`]).
    walk_budget: u64,
}

/// The most puts a pass spends walking relay counters up to the versions the
/// ledger acknowledged ([`VaultSyncClient::with_walk_budget`]): enough for an
/// object written a few hundred times to be uploaded again in one pass after
/// an accepted relay loss, and few enough that a pass ends in bounded time
/// whatever version the ledger holds.
pub const DEFAULT_WALK_PUTS_PER_PASS: u64 = 256;

impl VaultSyncClient {
    /// Build a client over a transport. Its floors belong to the relay vault
    /// the transport is configured for ([`RelayIdentity::configured`]).
    pub fn new(transport: VaultSyncTransport) -> Self {
        let relay = RelayIdentity::configured(&transport);
        Self {
            transport,
            merger: None,
            relay,
            walk_budget: DEFAULT_WALK_PUTS_PER_PASS,
        }
    }

    /// Spend at most `puts` puts per pass walking relay counters up to the
    /// versions the ledger acknowledged (default
    /// [`DEFAULT_WALK_PUTS_PER_PASS`]). A walk the budget cuts short keeps
    /// the floor it raised, reports its object in
    /// [`SyncReport::walk_pending`], and goes on in the next pass; the pass
    /// syncs its other objects meanwhile.
    pub fn with_walk_budget(mut self, puts: u64) -> Self {
        self.walk_budget = puts;
        self
    }

    /// Configure the vault this client syncs on its server, by the id the
    /// client's local configuration names it (the org it belongs to, for the
    /// platform). With the server origin it keys the floors
    /// ([`crate::floors`]), in place of the tenant the transport is
    /// configured to send: changing it is a configuration change, which
    /// starts fresh floors ([`SyncReport::fresh_relay`]). Never pass a value a
    /// relay sent (a token claim, a header): a relay able to choose the key
    /// could give itself fresh floors.
    pub fn with_configured_vault(mut self, vault: impl Into<String>) -> Self {
        self.relay = self.relay.with_vault(vault.into());
        self
    }

    /// The relay vault this client's floors belong to.
    pub fn relay_identity(&self) -> &RelayIdentity {
        &self.relay
    }

    /// The floors this relay vault acknowledged, by object id: for each object
    /// the vault holds, the version below which this relay's answers are
    /// refused ([`crate::integrity`]). The first use creates the floor store
    /// from the ledger ([`crate::floors`]).
    pub fn acknowledged_floors(&self, vault: &Vault) -> Result<BTreeMap<String, u64>> {
        self.floors(vault)
    }

    /// Accept, as an explicit user action, that this relay vault lost the
    /// acknowledged versions of `object_ids` (a relay restored from a backup,
    /// or reset): their floors at this relay are dropped, under the floor
    /// store's lock, and the next pass reconciles them with the relay (the
    /// local copy is uploaded again, or the relay's copy installed). Returns
    /// the ids that had a floor. See [`crate::integrity::accept_relay_loss`].
    pub fn accept_relay_loss(&self, vault: &Vault, object_ids: &[String]) -> Result<Vec<String>> {
        integrity::accept_relay_loss(vault, &self.relay, object_ids)
    }

    /// Accept, as an explicit user action, the identity this client's token
    /// names now (its org and user) as the identity of the configured relay
    /// vault, after a [`SyncError::RelayIdentityChanged`] the user confirmed
    /// (an account change on the same server and vault, for example). The
    /// floors are kept: an object the relay vault no longer holds at its
    /// acknowledged version is still refused, until its loss is accepted
    /// ([`Self::accept_relay_loss`]). Returns the claims that changed.
    pub fn accept_relay_identity(&self, vault: &Vault) -> Result<Vec<IdentityChange>> {
        let presented = TokenIdentity::of(self.transport.bearer());
        let mut store = floors::lock(vault, &self.relay)?;
        let changes = store.record_token(&presented);
        store.save()?;
        if !changes.is_empty() {
            tracing::warn!(
                target: integrity::ALERT_TARGET,
                relay = %self.relay,
                changes = %floors::describe_refusal(&changes, &[]),
                "vault relay identity change accepted by the user; the floors are kept"
            );
        }
        Ok(changes)
    }

    /// Install a plaintext-level merge policy for the objects it handles
    /// ([`crate::merge`]).
    pub fn with_merger(mut self, merger: Arc<dyn ObjectMerger>) -> Self {
        self.merger = Some(merger);
        self
    }

    /// The installed merger, when it handles the personal object `id`.
    fn merger_for(&self, id: &str) -> Option<&Arc<dyn ObjectMerger>> {
        self.merger.as_ref().filter(|merger| merger.handles(id))
    }

    /// The underlying transport (e.g. to start an SSE subscriber).
    pub fn transport(&self) -> &VaultSyncTransport {
        &self.transport
    }

    /// The local recorded version for an object (0 when never synced/sealed).
    fn local_version(vault: &Vault, object_id: &str) -> Result<u64> {
        Ok(vault.read_sync_state()?.get(object_id).map(|s| s.version).unwrap_or(0))
    }

    /// The version this device's ledger records as acknowledged by a relay
    /// for an object (0 when none ever was). A relay can still hold a genuine
    /// copy at any version up to it, so the device neither installs nor
    /// stores a copy below it ([`Self::walk_counter`]).
    fn acknowledged_version(vault: &Vault, object_id: &str) -> Result<u64> {
        Ok(vault
            .read_sync_state()?
            .get(object_id)
            .and_then(|s| s.synced_version)
            .unwrap_or(0))
    }

    /// Map a local object into a wire object (the tagged-envelope variant).
    fn to_wire(object: LocalObject) -> WireObject {
        match object {
            LocalObject::Personal(o) => WireObject::Personal(o),
            LocalObject::Shared(o) => WireObject::Shared(o),
        }
    }

    fn validate_object_id_for_sync(object_id: &str) -> Result<()> {
        validate_object_id(object_id)
            .map_err(|e| SyncError::Malformed(format!("object id {object_id:?} is invalid: {e}")))
    }

    fn ensure_object_id_matches(context: &str, expected: &str, actual: &str) -> Result<()> {
        Self::validate_object_id_for_sync(actual)?;
        if actual != expected {
            return Err(SyncError::Malformed(format!(
                "{context}: object id mismatch: expected {expected}, got {actual}"
            )));
        }
        Ok(())
    }

    fn ensure_wire_object_matches(
        context: &str,
        expected: &str,
        object: &WireObject,
    ) -> Result<()> {
        Self::ensure_object_id_matches(context, expected, object.id())
    }

    fn ensure_stored_response_matches(context: &str, expected: &str, actual: &str) -> Result<()> {
        Self::ensure_object_id_matches(context, expected, actual)
    }

    /// This relay vault's floors ([`crate::integrity`], control 8), as the
    /// store holds them now (created from the ledger on first use). They are
    /// read **before** the relay is asked, and its answer is judged against
    /// them: a floor that another pass of this vault records meanwhile is
    /// never mistaken for the relay's contradiction.
    fn floors(&self, vault: &Vault) -> Result<BTreeMap<String, u64>> {
        let store = floors::lock(vault, &self.relay)?;
        let floors = store.floors();
        store.save()?;
        Ok(floors)
    }

    /// Open a pass against the configured relay vault: its floors as they
    /// are before the relay is asked ([`Self::floors`]). The token's identity
    /// is recorded on the first pass and compared on every pass after it: a
    /// token that names another identity refuses the pass
    /// ([`Self::identity_refusal`]) with the floors kept. The first pass after
    /// a configuration change is reported in [`SyncReport::fresh_relay`].
    async fn begin(&self, vault: &Vault, report: &mut SyncReport) -> Result<BTreeMap<String, u64>> {
        let presented = TokenIdentity::of(self.transport.bearer());
        let (floors, fresh, changes) = {
            let mut store = floors::lock(vault, &self.relay)?;
            let changes = store.check_token(&presented);
            let floors = store.floors();
            let fresh = store.fresh();
            store.save()?;
            (floors, fresh, changes)
        };
        self.opened(floors, fresh, changes, report).await
    }

    /// The rest of [`Self::begin`], shared with the read-only preview.
    async fn opened(
        &self,
        floors: BTreeMap<String, u64>,
        fresh: bool,
        changes: Vec<IdentityChange>,
        report: &mut SyncReport,
    ) -> Result<BTreeMap<String, u64>> {
        if !changes.is_empty() {
            return Err(self.identity_refusal(&floors, changes).await);
        }
        if fresh {
            tracing::warn!(
                target: integrity::ALERT_TARGET,
                relay = %self.relay,
                "vault sync: the configuration names a relay vault this device never synced \
                 with; its floors start empty"
            );
            report.fresh_relay = Some(self.relay.clone());
        }
        Ok(floors)
    }

    /// The refusal of a pass whose token names another identity than the one
    /// recorded for the configured relay vault (`changes`). The relay is
    /// listed (read only: nothing is pushed or pulled) so that the refusal
    /// also names the objects its listing contradicts; a listing that fails
    /// leaves the identity alert on its own.
    async fn identity_refusal(
        &self,
        floors: &BTreeMap<String, u64>,
        changes: Vec<IdentityChange>,
    ) -> SyncError {
        tracing::error!(
            target: integrity::ALERT_TARGET,
            relay = %self.relay,
            changes = %floors::describe_refusal(&changes, &[]),
            "vault relay identity alert: the token names another identity than the one \
             recorded for the configured relay vault; the pass is refused, the floors are kept"
        );
        let mut alerts = SyncReport::default();
        if let Ok(listing) = self.transport.list_objects().await {
            integrity::record_listing(&mut alerts, floors, &listing.objects);
        }
        SyncError::RelayIdentityChanged {
            relay: self.relay.clone(),
            changes,
            violations: alerts.relay_integrity,
        }
    }

    /// The version and base a push of an object presents to this relay:
    /// the version after its `floor` (the version this relay last acknowledged
    /// to this device), over that floor as the base. A relay copy this device
    /// never saw (another device's, written while this vault synced with
    /// another relay, whose counter the ledger version followed) is therefore
    /// never overwritten: the relay refuses the put as stale and the conflict
    /// is resolved. An object whose local version is the acknowledged one
    /// (nothing new to upload: `ah credentials sync` puts every object)
    /// presents that version again over the one below it, which a relay still
    /// holding it refuses: resolved as unchanged, without a version bump.
    fn put_slot(id: &str, local_version: u64, floor: Option<u64>) -> Result<(i64, i64)> {
        let floor = floor.unwrap_or(0);
        let (version, base) = if local_version >= 1 && local_version == floor {
            (local_version, local_version - 1)
        } else {
            (floor.saturating_add(1), floor)
        };
        match (i64::try_from(version), i64::try_from(base)) {
            (Ok(version), Ok(base)) => Ok((version, base)),
            _ => Err(SyncError::Malformed(format!(
                "{id}: version {version} is beyond the relay's version range"
            ))),
        }
    }

    /// The floor of `id` at this relay vault, read as [`Self::floors`] is.
    fn floor(&self, vault: &Vault, id: &str) -> Result<Option<u64>> {
        Ok(self.floors(vault)?.remove(id))
    }

    /// Record that this relay vault acknowledged `version` of `id`: `write`
    /// stores the object or its version in the vault, and the floor rises to
    /// `version`, both under the floor store's lock. When another pass of this
    /// vault already recorded a newer acknowledgement of `id` (this answer
    /// arrived late), nothing is written and the floor stays: a floor never
    /// goes back ([`floors::never_lower`]), and neither does the local copy.
    /// Returns whether `version` was recorded.
    fn acknowledge(
        &self,
        vault: &mut Vault,
        id: &str,
        version: u64,
        write: impl FnOnce(&mut Vault) -> Result<()>,
    ) -> Result<bool> {
        let mut store = floors::lock(vault, &self.relay)?;
        let floor = store.floor(id);
        if floors::never_lower(floor, version).is_none() {
            tracing::debug!(
                target: integrity::ALERT_TARGET,
                object = id,
                version,
                floor = ?floor,
                relay = %self.relay,
                "vault sync: a relay answer older than a newer acknowledgement was dropped"
            );
            store.save()?;
            return Ok(false);
        }
        write(vault)?;
        store.raise(id, version);
        store.save()?;
        Ok(true)
    }

    /// A relay version the client is about to record for `id`: a version a
    /// relay can hold at all (from 1; a negative one would wrap into a huge
    /// floor).
    fn relay_version(id: &str, version: i64) -> Result<u64> {
        u64::try_from(version).ok().filter(|version| *version >= 1).ok_or_else(|| {
            SyncError::Malformed(format!(
                "{id}: the relay answered version {version}; relay versions start at 1"
            ))
        })
    }

    /// Record `answered`, the version the relay says it stored a push of `id`
    /// at, which must be the version `requested` of it: a relay that
    /// acknowledges a write at another version contradicts the write (a
    /// version it did not store would become the floor, or a lower one would
    /// hide a rollback), so the alert is recorded and nothing is (the local
    /// copy stays unsynced, and is pushed again). An acknowledgement below
    /// `floor` (read before the put) is refused the same way, and one older
    /// than an acknowledgement another pass recorded meanwhile is dropped
    /// ([`Self::acknowledge`]). Returns whether the version was recorded.
    ///
    /// `pushed` is the copy the put carried: a personal copy is recorded with
    /// [`Vault::record_pushed_object`] (a format-2 copy re-bound for the push
    /// is written to its file first, unless a local write replaced the file
    /// meanwhile, which the next pass pushes), a shared one by its version.
    #[allow(clippy::too_many_arguments)]
    fn stamp_stored(
        &self,
        vault: &mut Vault,
        id: &str,
        pushed: &WireObject,
        floor: Option<u64>,
        requested: i64,
        answered: i64,
        report: &mut SyncReport,
    ) -> Result<bool> {
        if integrity::record(
            report,
            integrity::misacknowledged_check(id, requested, answered),
        ) {
            return Ok(false);
        }
        if integrity::record(
            report,
            integrity::presented_violation(id, floor, Some(answered)),
        ) {
            return Ok(false);
        }
        let version = Self::relay_version(id, answered)?;
        self.acknowledge(vault, id, version, |vault| {
            match pushed {
                WireObject::Personal(copy) => {
                    vault.record_pushed_object(copy, version)?;
                }
                WireObject::Shared(_) => vault.set_object_version(id, version)?,
            }
            Ok(())
        })
    }

    /// Whether the vault's sync is paused for the migration step
    /// ([`SyncReport::migration_required`]): a relay presented a format-2
    /// object, and it opened, on a vault this device has not migrated
    /// ([`Vault::format_2_seen`]). A paused pass asks the relay nothing, and
    /// installs and pushes nothing.
    fn paused(vault: &Vault, report: &mut SyncReport) -> Result<bool> {
        let Some(object_id) = vault.format_2_seen()? else {
            return Ok(false);
        };
        tracing::warn!(
            target: integrity::ALERT_TARGET,
            object = %object_id,
            "vault sync is paused: a device of the vault migrated it to format 2; run the \
             migration step on this device to resume"
        );
        report.migration_required = Some(object_id);
        Ok(true)
    }

    /// Record `id` as a format downgrade ([`SyncReport::format_downgrades`]),
    /// logged as an alert once per pass.
    fn downgrade(report: &mut SyncReport, id: &str, what: &str) {
        if !report.format_downgrades.iter().any(|known| known == id) {
            tracing::error!(
                target: integrity::ALERT_TARGET,
                object = id,
                "vault format downgrade refused: {what}"
            );
            report.format_downgrades.push(id.to_string());
        }
    }

    /// The copy of `id` a push presents at `version`: a personal object as
    /// [`Vault::personal_copy_for_push`] gives it (a format-2 copy bound to
    /// `version`, re-bound when its file records another version; a format-1
    /// copy as it is), and a shared object as it is (format 1). `None`, with
    /// the object reported, when nothing is pushed: a re-bind a locked vault
    /// cannot do ([`SyncReport::deferred`]), a format-1 copy of a vault this
    /// device migrated ([`SyncReport::format_downgrades`]), or an object the
    /// vault no longer holds.
    fn copy_for_push(
        vault: &mut Vault,
        id: &str,
        object: WireObject,
        version: i64,
        report: &mut SyncReport,
    ) -> Result<Option<WireObject>> {
        if let WireObject::Shared(_) = object {
            return Ok(Some(object));
        }
        let version = Self::relay_version(id, version)?;
        match vault.personal_copy_for_push(id, version) {
            Ok(copy) => Ok(copy.map(WireObject::Personal)),
            Err(VaultError::Locked) => {
                note(&mut report.deferred, id);
                Ok(None)
            }
            Err(VaultError::FormatDowngrade(_)) => {
                Self::downgrade(
                    report,
                    id,
                    "a vault this device migrated does not push a format-1 copy",
                );
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Open the personal copy of `id` the relay presented at `version` under
    /// the labels the reader holds ([`Vault::open_pulled_object`]): the id it
    /// asked for, that version, and the vault's id. `None` when the copy is
    /// refused, with the refusal recorded in `report`, and nothing installed:
    ///
    /// - a copy that does not open under those labels, or whose `id` field
    ///   names another object, or a version no relay object has:
    ///   [`RelayIntegrityViolation::Unauthenticated`];
    /// - a format-1 copy of a vault this device migrated:
    ///   [`SyncReport::format_downgrades`];
    /// - a format-2 copy that opens on a vault this device has not migrated:
    ///   the vault's sync pauses ([`SyncReport::migration_required`]);
    /// - a locked vault, which opens nothing: [`SyncReport::deferred`].
    fn open_remote_personal(
        vault: &mut Vault,
        id: &str,
        version: i64,
        object: &SealedObject,
        report: &mut SyncReport,
    ) -> Result<Option<PulledObject>> {
        let Ok(bound) = u64::try_from(version) else {
            integrity::record(report, Some(integrity::unauthenticated(id, version)));
            return Ok(None);
        };
        match vault.open_pulled_object(object, id, bound) {
            Ok(pulled) => Ok(Some(pulled)),
            Err(VaultError::Locked) => {
                note(&mut report.deferred, id);
                Ok(None)
            }
            Err(VaultError::FormatMigrationRequired(_)) => {
                vault.record_format_2_seen(id)?;
                tracing::warn!(
                    target: integrity::ALERT_TARGET,
                    object = id,
                    "vault sync paused: the relay presented a format-2 copy that opened, on a \
                     vault this device has not migrated; run the migration step to resume"
                );
                report.migration_required.get_or_insert_with(|| id.to_string());
                Ok(None)
            }
            Err(VaultError::FormatDowngrade(_)) => {
                Self::downgrade(
                    report,
                    id,
                    "the relay presented a format-1 copy of a vault this device migrated",
                );
                Ok(None)
            }
            Err(VaultError::Crypto(_)) | Err(VaultError::ObjectBinding(_)) => {
                integrity::record(report, Some(integrity::unauthenticated(id, version)));
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Run one full sync pass in the requested direction, returning a report.
    /// Pull/conflict resolution require an unlocked `vault`; a pure `Push` of
    /// already-sealed objects does not decrypt and so does not strictly need an
    /// unlocked session, but the typical caller is unlocked.
    pub async fn sync_once(
        &self,
        vault: &mut Vault,
        direction: SyncDirection,
    ) -> Result<SyncReport> {
        let mut report = SyncReport::default();

        if matches!(direction, SyncDirection::Push | SyncDirection::Both) {
            self.push(vault, &mut report).await?;
        }
        if matches!(direction, SyncDirection::Pull | SyncDirection::Both) {
            self.pull(vault, &mut report).await?;
        }
        Ok(report)
    }

    /// A read-only preview of what a pass would do (`--dry-run`): it lists local
    /// vs remote versions without writing anything on either side.
    pub async fn dry_run(&self, vault: &Vault, direction: SyncDirection) -> Result<SyncReport> {
        let mut report = SyncReport::default();
        if Self::paused(vault, &mut report)? {
            return Ok(report);
        }
        let local = vault.read_sync_state()?;
        // The floors as they were before the relay was asked (control 8),
        // read without writing the floor store; the pass it previews is
        // refused the same way when the token names another identity.
        let floors = self.peeked_floors(vault, &mut report).await?;
        let remote = self.transport.list_objects().await?;
        // The pass this previews refuses every object the listing contradicts:
        // the preview reports the same alerts, and leaves those objects out of
        // what it would push or pull.
        let refused = integrity::record_listing(&mut report, &floors, &remote.objects);
        let mut remote_versions: BTreeMap<String, i64> = BTreeMap::new();
        for object in remote.objects {
            Self::validate_object_id_for_sync(&object.object_id)?;
            if !refused.contains(&object.object_id) {
                remote_versions.insert(object.object_id, object.version);
            }
        }

        // Push candidates: local objects whose local version exceeds the remote.
        if matches!(direction, SyncDirection::Push | SyncDirection::Both) {
            for (id, state) in &local.objects {
                if refused.contains(id) {
                    continue;
                }
                let rv = remote_versions.get(id).copied().unwrap_or(0);
                if (state.version as i64) > rv {
                    report.pushed.push(id.clone());
                } else if (state.version as i64) == rv {
                    report.unchanged.push(id.clone());
                } else {
                    report.conflicts.push(id.clone());
                }
            }
        }
        // Pull candidates: remote objects newer than (or absent) locally.
        if matches!(direction, SyncDirection::Pull | SyncDirection::Both) {
            for (id, rv) in &remote_versions {
                let lv = local.objects.get(id).map(|s| s.version as i64).unwrap_or(0);
                if *rv > lv && !report.pushed.contains(id) {
                    report.pulled.push(id.clone());
                }
            }
        }
        report.pushed.sort();
        report.pushed.dedup();
        report.pulled.sort();
        report.pulled.dedup();
        report.conflicts.sort();
        report.conflicts.dedup();
        Ok(report)
    }

    /// Push the locally-sealed objects (personal or shared) the platform does
    /// not have as they are here: those changed locally since the platform
    /// last confirmed them ([`ah_vault::ObjectState::changed_since_sync`]),
    /// those it does not hold at all, and those it lists below the local
    /// version (one listing per pass). A 409 is handled by fetching the remote
    /// copy and resolving (last-writer-wins). An object the listing shows
    /// below its floor, or no longer holds ([`crate::integrity`]), is not
    /// pushed: the relay's loss is an alert in [`SyncReport::relay_integrity`],
    /// not an upload. Once the user accepted that loss
    /// ([`Self::accept_relay_loss`]) the object has no floor at this relay,
    /// and the local copy is pushed again.
    ///
    /// Pushing every object on every pass made each one a 409 and a re-PUT
    /// at the next version on every daemon pass, and every such bump made the
    /// other hosts pull it and bump it again: on the fleet hub on 2026-12-01,
    /// `PUT /api/v1/vault/objects/{id}` ran at 0.96/s, 51 % of it 409.
    pub async fn push(&self, vault: &mut Vault, report: &mut SyncReport) -> Result<()> {
        if Self::paused(vault, report)? {
            return Ok(());
        }
        let state = vault.read_sync_state()?;
        // The floors as they were before the relay was asked (control 8).
        let floors = self.begin(vault, report).await?;
        let remote = self.transport.list_objects().await?;
        let refused = integrity::record_listing(report, &floors, &remote.objects);
        let mut listed: BTreeMap<String, i64> = BTreeMap::new();
        for object in remote.objects {
            Self::validate_object_id_for_sync(&object.object_id)?;
            listed.insert(object.object_id, object.version);
        }
        let ids: Vec<String> = state
            .objects
            .iter()
            .filter(|(id, _)| !refused.contains(*id))
            .filter(|(id, object)| {
                object.changed_since_sync()
                    || listed.get(*id).is_none_or(|listed| {
                        i64::try_from(object.version).map_or(true, |local| *listed < local)
                    })
            })
            .map(|(id, _)| id.clone())
            .collect();
        self.push_ids(vault, &ids, report).await
    }

    /// Push only the local objects `ids` (as [`push`](Self::push) does for
    /// all of them). A `pull` that took custody of a handed-over login uses
    /// it to upload the tombstones it wrote at once, without uploading
    /// anything else (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the
    /// proxy host).
    ///
    /// No listing is read here, so the relay's integrity
    /// ([`crate::integrity`]) is checked on what each put meets: a relay that
    /// stores an unchanged object over a base below its acknowledged version
    /// had lost it (the put restored the copy, and the loss is still an
    /// alert), a put acknowledged at another version than the one it asked
    /// for is not recorded, and a conflict whose remote copy is below that
    /// version or gone is a rollback or a deletion, refused without an upload.
    /// Each alert is recorded in [`SyncReport::relay_integrity`].
    pub async fn push_objects(
        &self,
        vault: &mut Vault,
        ids: &[String],
        report: &mut SyncReport,
    ) -> Result<()> {
        if Self::paused(vault, report)? {
            return Ok(());
        }
        self.begin(vault, report).await?;
        self.push_ids(vault, ids, report).await
    }

    /// [`Self::push_objects`] in a pass already opened ([`Self::begin`]).
    async fn push_ids(
        &self,
        vault: &mut Vault,
        ids: &[String],
        report: &mut SyncReport,
    ) -> Result<()> {
        for id in ids {
            // A conflict that found the vault migrated by another device
            // paused its sync: nothing more is pushed.
            if report.migration_required.is_some() {
                break;
            }
            let id = id.clone();
            Self::validate_object_id_for_sync(&id)?;
            let Some(local) = vault.read_object(&id)? else {
                continue;
            };
            let local_version = Self::local_version(vault, &id)?;
            let local = Self::to_wire(local);

            // A relay vault whose counter for the object is behind the version
            // the ledger acknowledged (a relay vault new to this device, or one
            // whose loss its user accepted) is walked up to that version first,
            // so that the ledger never goes back and the older copies a relay
            // can still hold stay below the floor (`walk_counter`).
            let mut floor = self.floor(vault, &id)?;
            let acknowledged = Self::acknowledged_version(vault, &id)?;
            if floor.unwrap_or(0) < acknowledged {
                let from = floor.unwrap_or(0) + 1;
                match self.walk_counter(vault, &id, &local, from, acknowledged, report).await? {
                    Walk::Reached if local_version <= acknowledged => {
                        // Nothing written since: the walk stored it at the
                        // acknowledged version, as the relay held it before.
                        note(&mut report.pushed, &id);
                        continue;
                    }
                    Walk::Reached => floor = self.floor(vault, &id)?,
                    Walk::Conflict => {
                        let floor = self.floor(vault, &id)?;
                        self.resolve_conflict(vault, &id, floor, local, report).await?;
                        continue;
                    }
                    Walk::Stopped => continue,
                }
            }

            // First attempt: the version after the one this relay last
            // acknowledged, over that one as the base (`put_slot`), so a copy
            // the relay holds that this device never saw is a conflict to
            // resolve, never overwritten. A format-2 copy is bound to that
            // version first (`copy_for_push`).
            let (target_version, base) = Self::put_slot(&id, local_version, floor)?;
            let Some(wire) = Self::copy_for_push(vault, &id, local, target_version, report)? else {
                continue;
            };
            Self::ensure_wire_object_matches("local object", &id, &wire)?;
            let ciphertext = objectkind::encode(&wire)?;
            match self.transport.put_object(&id, ciphertext, target_version, Some(base)).await? {
                PutOutcome::Stored(resp) => {
                    Self::ensure_stored_response_matches("put response", &id, &resp.object_id)?;
                    // An unchanged object is put over a base below the version
                    // the relay acknowledged, which a relay still holding that
                    // version refuses (409). Stored, it shows the relay had
                    // dropped or rolled the object back: the put restored this
                    // copy, and the loss is still an alert (control 8), never
                    // passed over in silence.
                    integrity::record(report, integrity::stored_over_violation(&id, floor, base));
                    if self.stamp_stored(
                        vault,
                        &id,
                        &wire,
                        floor,
                        target_version,
                        resp.version,
                        report,
                    )? {
                        report.pushed.push(id.clone());
                    }
                }
                PutOutcome::Conflict(_) => {
                    self.resolve_conflict(vault, &id, floor, wire, report).await?;
                }
            }
        }
        Ok(())
    }

    /// Walk this relay vault's counter for `id` from `from` up to `to`: store
    /// the device's current copy `local` at each version over the one below
    /// it, re-bound to that version ([`Self::copy_for_push`]), and raise this
    /// relay vault's floor of `id` to it, and nothing else: the ledger is
    /// recorded by the push that follows. `to` is the version the ledger
    /// acknowledged (`specs/Platform-Login-and-Credential-Sync.md` § "Object
    /// binding", "What the binding does not stop"): a relay vault new to this
    /// device, or one whose loss its user accepted, starts the object again
    /// at version 1, and a push recorded there would lower the ledger and
    /// leave the older genuine copies, bound at the versions above it,
    /// installable. Every copy the walk stores carries the device's current
    /// content.
    ///
    /// [`Walk::Conflict`] when the relay refused a step (it holds another
    /// copy); [`Walk::Stopped`] when the relay acknowledged another version
    /// (recorded), another pass of this vault acknowledged a newer one
    /// meanwhile, the copy is not pushed ([`Self::copy_for_push`] reported
    /// why), or the pass's walk budget ran out ([`SyncReport::walk_pending`]:
    /// the floor keeps the progress, and a later pass goes on from it).
    async fn walk_counter(
        &self,
        vault: &mut Vault,
        id: &str,
        local: &WireObject,
        from: u64,
        to: u64,
        report: &mut SyncReport,
    ) -> Result<Walk> {
        if from > to {
            return Ok(Walk::Reached);
        }
        tracing::info!(
            target: integrity::ALERT_TARGET,
            object = id,
            from,
            to,
            relay = %self.relay,
            "vault sync: storing the object at each version up to the one the ledger acknowledged, \
             so the relay's counter does not start again below it"
        );
        for version in from..=to {
            if report.walk_puts >= self.walk_budget {
                tracing::warn!(
                    target: integrity::ALERT_TARGET,
                    object = id,
                    floor = version - 1,
                    acknowledged = to,
                    relay = %self.relay,
                    "vault sync: the pass's walk budget ran out below the version the ledger \
                     acknowledged; a later pass goes on from the floor"
                );
                note(&mut report.walk_pending, id);
                return Ok(Walk::Stopped);
            }
            let requested = i64::try_from(version).map_err(|_| {
                SyncError::Malformed(format!(
                    "{id}: version {version} is beyond the relay's version range"
                ))
            })?;
            let Some(copy) = Self::copy_for_push(vault, id, local.clone(), requested, report)?
            else {
                return Ok(Walk::Stopped);
            };
            let ciphertext = objectkind::encode(&copy)?;
            report.walk_puts += 1;
            match self
                .transport
                .put_object(id, ciphertext, requested, Some(requested - 1))
                .await?
            {
                PutOutcome::Stored(resp) => {
                    Self::ensure_stored_response_matches("put response", id, &resp.object_id)?;
                    if integrity::record(
                        report,
                        integrity::misacknowledged_check(id, requested, resp.version),
                    ) || !self.acknowledge(vault, id, version, |_| Ok(()))?
                    {
                        return Ok(Walk::Stopped);
                    }
                }
                PutOutcome::Conflict(_) => return Ok(Walk::Conflict),
            }
        }
        Ok(Walk::Reached)
    }

    /// Store the local copy of `id` at `from` or above the version the ledger
    /// acknowledged, whichever is higher, while resolving a conflict: the
    /// relay's counter is walked up to the acknowledged version first
    /// ([`Self::walk_counter`]), and the copy is put above it, unless nothing
    /// was written since (the walk stored it at the acknowledged version). A
    /// step the relay refused, or a copy that is not pushed, leaves the object
    /// to the next pass.
    async fn store_above(
        &self,
        vault: &mut Vault,
        id: &str,
        local: &WireObject,
        from: u64,
        report: &mut SyncReport,
    ) -> Result<()> {
        let acknowledged = Self::acknowledged_version(vault, id)?;
        if from <= acknowledged {
            if self.walk_counter(vault, id, local, from, acknowledged, report).await?
                != Walk::Reached
            {
                return Ok(());
            }
            if Self::local_version(vault, id)? <= acknowledged {
                note(&mut report.pushed, id);
                return Ok(());
            }
        }
        let at = from.max(acknowledged + 1);
        let (Ok(version), Ok(base)) = (i64::try_from(at), i64::try_from(at - 1)) else {
            return Err(SyncError::Malformed(format!(
                "{id}: version {at} is beyond the relay's version range"
            )));
        };
        let floor = self.floor(vault, id)?;
        self.put_resolved(vault, id, floor, local, version, base, report).await?;
        Ok(())
    }

    /// Take `plaintext`, the content of a personal remote copy that won a
    /// conflict below the version the ledger acknowledged, as a local write
    /// of `id` (sealed afresh, bound at the ledger's next version), and store
    /// it above the acknowledged version ([`Self::store_above`]): the content
    /// wins, and the remote copy's version never becomes the device's.
    async fn take_content_above(
        &self,
        vault: &mut Vault,
        id: &str,
        plaintext: &[u8],
        from: u64,
        report: &mut SyncReport,
    ) -> Result<()> {
        vault.seal_relay_content_with_id(id, plaintext)?;
        let Some(sealed) = vault.read_object(id)? else {
            return Err(SyncError::Malformed(format!(
                "{id}: the content taken from the relay was not stored"
            )));
        };
        self.store_above(vault, id, &Self::to_wire(sealed), from, report).await?;
        note(&mut report.pulled, id);
        Ok(())
    }

    /// Put the local copy of `id` at `version` over `base` while resolving a
    /// conflict, bound to `version` first ([`Self::copy_for_push`]), and
    /// record the acknowledgement ([`Self::stamp_stored`]). Returns the
    /// relay's detail when it refused the put as stale again; nothing is put
    /// when the copy is not pushed (reported by [`Self::copy_for_push`]).
    #[allow(clippy::too_many_arguments)]
    async fn put_resolved(
        &self,
        vault: &mut Vault,
        id: &str,
        floor: Option<u64>,
        local_object: &WireObject,
        version: i64,
        base: i64,
        report: &mut SyncReport,
    ) -> Result<Option<String>> {
        let Some(copy) = Self::copy_for_push(vault, id, local_object.clone(), version, report)?
        else {
            return Ok(None);
        };
        let ciphertext = objectkind::encode(&copy)?;
        match self.transport.put_object(id, ciphertext, version, Some(base)).await? {
            PutOutcome::Stored(resp) => {
                Self::ensure_stored_response_matches("put response", id, &resp.object_id)?;
                if self.stamp_stored(vault, id, &copy, floor, version, resp.version, report)? {
                    report.pushed.push(id.to_string());
                }
                Ok(None)
            }
            PutOutcome::Conflict(detail) => Ok(Some(detail)),
        }
    }

    /// Resolve a push conflict for one object: fetch the remote copy, decrypt
    /// both, pick the fresher (or let the merger decide, for a merged object),
    /// and either re-push the local winner at `remote_version + 1` or install
    /// the remote winner locally. Works for both personal and shared objects;
    /// a shared object decrypts via the Team Key after its M7 provenance
    /// verifies, and a personal one only under the labels the relay presented
    /// ([`Self::open_remote_personal`]: the id asked for and the version of
    /// the answer). A re-push binds the local copy to the version it presents
    /// ([`Self::copy_for_push`]). A remote copy below the version the ledger
    /// acknowledged is resolved on the content: a local winner is stored above
    /// the acknowledged version ([`Self::store_above`]), and a personal remote
    /// winner is taken as a local write of relay content and stored above it
    /// ([`Self::take_content_above`]); a shared remote winner is installed at
    /// the relay's version (format 1).
    ///
    /// `floor` is the object's floor read before the conflicting put: a remote
    /// copy below it, or none at all, is refused as a relay rollback or
    /// deletion ([`crate::integrity`]) before it can win or set the version of
    /// a re-push.
    async fn resolve_conflict(
        &self,
        vault: &mut Vault,
        id: &str,
        floor: Option<u64>,
        local_object: WireObject,
        report: &mut SyncReport,
    ) -> Result<()> {
        Self::validate_object_id_for_sync(id)?;
        Self::ensure_wire_object_matches("local conflict object", id, &local_object)?;
        report.conflicts.push(id.to_string());

        let Some(remote) = self.transport.get_object(id).await? else {
            // The object vanished from the relay. Nothing in the protocol
            // removes an object the relay acknowledged (a deletion is a sealed
            // tombstone at the next version), so for such an object this is a
            // relay deletion: refused, never papered over by an upload at
            // version 1 that would also lower its floor (control 8). Only an
            // object the relay never acknowledged is re-pushed fresh.
            if integrity::record(report, integrity::presented_violation(id, floor, None)) {
                return Ok(());
            }
            // Never below the version the ledger acknowledged.
            self.store_above(vault, id, &local_object, 1, report).await?;
            return Ok(());
        };

        Self::ensure_stored_response_matches("get response", id, &remote.object_id)?;
        // A remote copy below the acknowledged version is a rollback: it must
        // neither win the conflict nor set the version of the next push.
        if integrity::record(
            report,
            integrity::presented_violation(id, floor, Some(remote.version)),
        ) {
            return Ok(());
        }
        // A remote copy below the version the ledger acknowledged for the
        // object, on a relay vault without that floor: a relay vault new to
        // this device, one whose loss its user accepted, or one whose counter
        // the ledger left behind while the vault synced with another relay.
        // Its version never becomes the device's, since the ledger never goes
        // back (a relay can still hold genuine copies up to it): the conflict
        // is resolved on the content, a remote copy that wins it is taken as a
        // local write, and the result is stored above the acknowledged
        // version ([`Self::store_above`]).
        let acknowledged = Self::acknowledged_version(vault, id)?;
        let below = u64::try_from(remote.version).map_or(true, |version| version < acknowledged);
        let above_remote = u64::try_from(remote.version).map_or(1, |version| version + 1);
        let remote_object = objectkind::decode(&remote.ciphertext)?;
        Self::ensure_wire_object_matches("remote object body", id, &remote_object)?;
        // The relay's tag never changes the kind of the object this device
        // holds: a remote copy of the other kind neither wins nor is pushed
        // over.
        if !Self::same_kind(&local_object, &remote_object) {
            integrity::record(report, Some(integrity::unauthenticated(id, remote.version)));
            return Ok(());
        }

        // Decrypt both candidates to read their freshness fields, dispatching on
        // kind. A shared object is gated by M7 provenance before it can win; a
        // personal one must open under the relay's labels, or it is refused
        // (and the local copy is not pushed over it).
        let local_plain = match self.open_for_conflict(vault, &local_object) {
            Err(SyncError::Vault(VaultError::Locked)) => {
                note(&mut report.deferred, id);
                return Ok(());
            }
            other => other?,
        };
        let (remote_plain, served) = match remote_object {
            WireObject::Personal(sealed) if !sealed.id.starts_with(HANDOVER_PREFIX) => {
                let Some(pulled) =
                    Self::open_remote_personal(vault, id, remote.version, &sealed, report)?
                else {
                    return Ok(());
                };
                (pulled.plaintext().to_vec(), Served::Opened(pulled))
            }
            remote_object => match self.open_for_conflict(vault, &remote_object) {
                Ok(plain) => (plain, Served::AsItCame(remote_object)),
                Err(SyncError::Vault(VaultError::ProvenanceVerification(_)))
                | Err(SyncError::Vault(VaultError::MissingProvenance(_)))
                | Err(SyncError::Vault(VaultError::NoRefresher(_))) => {
                    // A tampered/unauthorized remote shared version, or one no
                    // designated refresher can vouch for, cannot win a
                    // conflict: keep the local copy authoritative by re-pushing it.
                    report.rejected.push(id.to_string());
                    if below {
                        self.store_above(vault, id, &local_object, above_remote, report).await?;
                        return Ok(());
                    }
                    let next = remote.version + 1;
                    self.put_resolved(
                        vault,
                        id,
                        floor,
                        &local_object,
                        next,
                        remote.version,
                        report,
                    )
                    .await?;
                    return Ok(());
                }
                Err(e) => return Err(e),
            },
        };
        // The platform already holds this content (another host pushed the
        // same plaintext, or this ledger predates `synced_version` and its
        // copy was never marked): take the platform's copy and version, and
        // push nothing. Re-pushing it at the next version would only make
        // every other host pull it and bump it again.
        if local_plain == remote_plain {
            if below {
                self.store_above(vault, id, &local_object, above_remote, report).await?;
                return Ok(());
            }
            // Dropped when another pass recorded a newer acknowledgement
            // meanwhile: unchanged either way.
            self.install_served(vault, &served, floor, remote.version)?;
            note(&mut report.unchanged, id);
            return Ok(());
        }
        // A merged object: the merger decides, on the plaintexts.
        if let (Some(merger), Served::Opened(_)) = (self.merger_for(id), &served) {
            match merger.on_conflict(id, &local_plain, &remote_plain) {
                ConflictDecision::Default => {}
                ConflictDecision::TakeRemote => {
                    if below {
                        return self
                            .take_content_above(vault, id, &remote_plain, above_remote, report)
                            .await;
                    }
                    if self.install_served(vault, &served, floor, remote.version)? {
                        report.pulled.push(id.to_string());
                    }
                    return Ok(());
                }
                ConflictDecision::Push(merged) => {
                    vault.seal_relay_content_with_id(id, &merged)?;
                    let Some(sealed) = vault.read_object(id)? else {
                        return Err(SyncError::Malformed(format!(
                            "{id}: the merged object was not stored"
                        )));
                    };
                    let merged_object = Self::to_wire(sealed);
                    if below {
                        self.store_above(vault, id, &merged_object, above_remote, report).await?;
                        report.merged.push(id.to_string());
                        return Ok(());
                    }
                    let next = remote.version + 1;
                    if let Some(detail) = self
                        .put_resolved(
                            vault,
                            id,
                            floor,
                            &merged_object,
                            next,
                            remote.version,
                            report,
                        )
                        .await?
                    {
                        return Err(SyncError::Conflict {
                            object_id: id.to_string(),
                            detail,
                        });
                    }
                    report.merged.push(id.to_string());
                    return Ok(());
                }
            }
        }
        let local_cand = Candidate::new(local_plain, vault.object_mtime_unix(id)?);
        // The remote object has no local mtime; rely on its embedded timestamps,
        // with `None` mtime so an explicitly-timestamped side always decides.
        let remote_cand = Candidate::new(remote_plain, None);

        match resolve(&local_cand, &remote_cand) {
            Winner::Local if below => {
                self.store_above(vault, id, &local_object, above_remote, report).await?;
            }
            Winner::Remote if below && matches!(served, Served::Opened(_)) => {
                let remote_plain = remote_cand.plaintext.clone();
                self.take_content_above(vault, id, &remote_plain, above_remote, report).await?;
            }
            Winner::Local => {
                // Re-push local at remote_version + 1 (the platform's next slot).
                let next = remote.version + 1;
                if let Some(detail) = self
                    .put_resolved(
                        vault,
                        id,
                        floor,
                        &local_object,
                        next,
                        remote.version,
                        report,
                    )
                    .await?
                {
                    // Another writer raced us again; surface it rather than
                    // looping unboundedly. A subsequent sync pass retries.
                    return Err(SyncError::Conflict {
                        object_id: id.to_string(),
                        detail,
                    });
                }
            }
            Winner::Remote => {
                // Remote is fresher: install it locally at the remote version
                // (unless another pass recorded a newer one meanwhile).
                if self.install_served(vault, &served, floor, remote.version)? {
                    report.pulled.push(id.to_string());
                }
            }
        }
        Ok(())
    }

    /// Pull remote objects into the local registry: for each remote object newer
    /// than (or absent) locally, fetch, verify, and install. A personal object
    /// is installed only once it opened under the labels the relay presented
    /// (`open_remote_personal`: the id asked for, the version the
    /// listing named, the vault's id); shared objects must pass the M7
    /// authorized-refresher provenance gate before being accepted — a
    /// tampered/unauthorized shared version is rejected and not installed.
    /// Objects already at-or-behind the local version are skipped.
    ///
    /// The relay's answers are checked against the versions it acknowledged
    /// ([`crate::integrity`], control 8) before they are applied. An object
    /// the listing puts below its acknowledged version or leaves out, or that
    /// a fetch serves below it, below the version the listing named, or no
    /// longer finds, is refused: nothing from the relay is installed for it,
    /// its local copy stays as it is, and the alert is recorded in
    /// [`SyncReport::relay_integrity`]. A fetch that serves a newer version
    /// than the listing named (a write that landed in between) is left to the
    /// next pass. The other objects are pulled as usual. A copy another pass
    /// of this vault already replaced with a newer acknowledged one while it
    /// was fetched is dropped (`acknowledge`), and reported unchanged.
    ///
    /// Every copy is fetched before any is installed, so that a new device's
    /// first pass takes the vault's format from the copies that open before it
    /// installs one (`take_relay_format`).
    pub async fn pull(&self, vault: &mut Vault, report: &mut SyncReport) -> Result<()> {
        if Self::paused(vault, report)? {
            return Ok(());
        }
        // The floors as they were before the relay was asked.
        let floors = self.begin(vault, report).await?;
        let list = self.transport.list_objects().await?;
        let refused = integrity::record_listing(report, &floors, &list.objects);
        // The objects the migration step left in format 1 for the relay's
        // format-2 copies: each is fetched at any version from the one the
        // relay acknowledged, also below a local write that only re-wrapped,
        // re-sealed or merged relay content (`Vault::relay_content`). Asked
        // once per pass, as the answer reads every object at rest.
        let awaiting = vault.objects_awaiting_relay_format_2()?;
        let mut fetched = Vec::new();
        for summary in list.objects {
            let id = summary.object_id;
            Self::validate_object_id_for_sync(&id)?;
            if refused.contains(&id) {
                continue;
            }
            let local_version = Self::local_version(vault, &id)?;
            let awaited = awaiting.contains(&id)
                && summary.version as u64 >= Self::acknowledged_version(vault, &id)?;
            if (summary.version as u64) <= local_version && local_version != 0 && !awaited {
                if !report.pushed.contains(&id) && !report.pulled.contains(&id) {
                    report.unchanged.push(id.clone());
                }
                continue;
            }
            let floor = self.floor(vault, &id)?;
            let Some(remote) = self.transport.get_object(&id).await? else {
                // Listed, then not found: a relay deletion when the relay
                // acknowledged the object; otherwise nothing to install.
                integrity::record(report, integrity::presented_violation(&id, floor, None));
                continue;
            };
            if let Some(object) =
                Self::checked_served(&id, floor, Some(summary.version), &remote, report)?
            {
                fetched.push(Fetched {
                    id,
                    floor,
                    version: remote.version,
                    object,
                });
            }
        }
        self.take_relay_format(vault, &fetched, report)?;
        for copy in fetched {
            // A copy that showed the vault migrated by another device paused
            // its sync: nothing more is installed.
            if report.migration_required.is_some() {
                break;
            }
            self.pull_fetched(vault, copy, report)?;
        }
        Ok(())
    }

    /// The checks every copy the relay served of `id` passes before it is
    /// opened: the answer names `id`, it is not below the object's `floor`
    /// (the served copy, not only the listed version: a relay can list one
    /// version and serve an older one), and, with the version the listing
    /// named (`listed`), it is that version. The copy decoded, or `None` when
    /// it is refused (recorded in `report`) or left to the next pass.
    fn checked_served(
        id: &str,
        floor: Option<u64>,
        listed: Option<i64>,
        remote: &GetObjectResponse,
        report: &mut SyncReport,
    ) -> Result<Option<WireObject>> {
        Self::ensure_stored_response_matches("get response", id, &remote.object_id)?;
        if integrity::record(
            report,
            integrity::presented_violation(id, floor, Some(remote.version)),
        ) {
            return Ok(None);
        }
        if let Some(listed) = listed {
            if integrity::record(
                report,
                integrity::served_below_listing(id, listed, remote.version),
            ) || integrity::served_newer_than_listed(listed, remote.version)
            {
                return Ok(None);
            }
        }
        let object = objectkind::decode(&remote.ciphertext)?;
        Self::ensure_wire_object_matches("remote object body", id, &object)?;
        Ok(Some(object))
    }

    /// **A new device's first pass** (`specs/Platform-Login-and-Credential-Sync.md`
    /// § "Object binding", "A new device's first pass"). On an unlocked vault
    /// that holds no object yet ([`Vault::holds_no_object`]) and that this
    /// device has not migrated, the vault's format is taken from the fetched
    /// personal copies that open: when one opens in format 2 under the labels
    /// the relay presented, the device writes the vault's completed marker
    /// before it installs anything ([`Vault::take_relay_format_2`]), and then
    /// refuses the format-1 copies (format downgrades). Otherwise it installs
    /// them as a vault not migrated. Only a copy that opened counts, so a
    /// relay cannot make one up; it can withhold every format-2 copy, and the
    /// device then starts in format 1 and pauses at the first format-2 copy
    /// it is served later ([`SyncReport::migration_required`]).
    fn take_relay_format(
        &self,
        vault: &mut Vault,
        fetched: &[Fetched],
        report: &mut SyncReport,
    ) -> Result<()> {
        if !vault.is_unlocked()
            || !vault.holds_no_object()?
            || vault.object_format_verdict()? != MarkerVerdict::NotMigrated
        {
            return Ok(());
        }
        for copy in fetched {
            let WireObject::Personal(object) = &copy.object else {
                continue;
            };
            let Ok(version) = u64::try_from(copy.version) else {
                continue;
            };
            if copy.id.starts_with(HANDOVER_PREFIX) {
                continue;
            }
            if let Err(VaultError::FormatMigrationRequired(_)) =
                vault.open_pulled_object(object, &copy.id, version)
            {
                vault.take_relay_format_2()?;
                report.took_relay_format_2 = true;
                tracing::info!(
                    target: integrity::ALERT_TARGET,
                    object = %copy.id,
                    "vault sync: a new device took the vault's format 2 from a relay copy that \
                     opened; it refuses format-1 copies from now on"
                );
                return Ok(());
            }
        }
        Ok(())
    }

    /// Open and install one copy a pull fetched ([`Self::pull`]).
    fn pull_fetched(
        &self,
        vault: &mut Vault,
        fetched: Fetched,
        report: &mut SyncReport,
    ) -> Result<()> {
        let Fetched {
            id,
            floor,
            version,
            object,
        } = fetched;
        if Self::refuse_kind_change(vault, &id, version, &object, report)? {
            return Ok(());
        }
        let served = match object {
            WireObject::Personal(sealed) if !id.starts_with(HANDOVER_PREFIX) => {
                let Some(pulled) =
                    Self::open_remote_personal(vault, &id, version, &sealed, report)?
                else {
                    return Ok(());
                };
                Served::Opened(pulled)
            }
            WireObject::Shared(shared) => {
                // A shared copy is installed only once its M7 provenance
                // verifies against a team this device knows. Verifying reads
                // the team's public roster and needs no unlock, so a locked
                // vault gates it too. A failed gate rejects the copy; a team
                // this device does not know (yet) defers it, as a personal copy
                // a locked vault cannot open is deferred: nothing is installed,
                // no floor is recorded, and a later pass fetches it again.
                match Self::verify_shared(vault, &shared) {
                    Ok(()) => {}
                    // A team that designated no refresher for the id has
                    // nobody to vouch for any copy of it: rejected like an
                    // unsigned copy, not an error that ends the pass.
                    Err(SyncError::Vault(VaultError::ProvenanceVerification(_)))
                    | Err(SyncError::Vault(VaultError::MissingProvenance(_)))
                    | Err(SyncError::Vault(VaultError::NoRefresher(_))) => {
                        note(&mut report.rejected, &id);
                        return Ok(());
                    }
                    Err(SyncError::Vault(VaultError::TeamNotFound(_))) => {
                        note(&mut report.deferred, &id);
                        return Ok(());
                    }
                    Err(e) => return Err(e),
                }
                Served::AsItCame(WireObject::Shared(shared))
            }
            // A handover object: its outer layer is sealed to one device's
            // key, not the vault's, and is installed as it came.
            handover => Served::AsItCame(handover),
        };

        let decision = match &served {
            Served::Opened(pulled) => self.pull_decision(vault, &id, pulled.plaintext()),
            Served::AsItCame(_) => PullDecision::Install,
        };
        if decision == PullDecision::Refuse {
            note(&mut report.refused, &id);
            return Ok(());
        }
        if !self.install_served(vault, &served, floor, version)? {
            // Another pass of this vault recorded a newer acknowledgement of
            // the object while this copy was fetched: the local copy is
            // already newer than it.
            note(&mut report.unchanged, &id);
            return Ok(());
        }
        if let PullDecision::InstallThenSeal(merged) = decision {
            vault.seal_relay_content_with_id(&id, &merged)?;
            note(&mut report.merged, &id);
        }
        note(&mut report.pulled, &id);
        Ok(())
    }

    /// The installed merger's decision about a pulled personal object that
    /// opened under the relay's labels (`remote_plain`), or
    /// [`PullDecision::Install`] when no merger handles it.
    fn pull_decision(&self, vault: &mut Vault, id: &str, remote_plain: &[u8]) -> PullDecision {
        let Some(merger) = self.merger_for(id) else {
            return PullDecision::Install;
        };
        let local_plain = match vault.read_object(id) {
            Ok(Some(LocalObject::Personal(local))) => vault.open_sealed_object(&local).ok(),
            _ => None,
        };
        merger.on_pull(id, local_plain.as_deref(), remote_plain)
    }

    /// Install a copy the relay served at `version`, by how it was checked:
    /// a personal copy that opened under the relay's labels with
    /// [`Vault::install_pulled_object`] at the version it opened under, and
    /// any other as it came ([`Self::install`]). In both, the version becomes
    /// the floor under the floor store's lock, and nothing below the floor is
    /// installed ([`Self::acknowledge`]). Returns whether it was installed.
    fn install_served(
        &self,
        vault: &mut Vault,
        served: &Served,
        floor: Option<u64>,
        version: i64,
    ) -> Result<bool> {
        let pulled = match served {
            Served::AsItCame(object) => return self.install(vault, object, floor, version),
            Served::Opened(pulled) => pulled,
        };
        let id = pulled.object_id();
        Self::validate_object_id_for_sync(id)?;
        let opened_at = i64::try_from(pulled.version()).map_err(|_| {
            SyncError::Malformed(format!(
                "{id}: version {} is out of range",
                pulled.version()
            ))
        })?;
        integrity::refuse(
            integrity::presented_violation(id, floor, Some(opened_at)).into_iter().collect(),
        )?;
        self.acknowledge(vault, id, pulled.version(), |vault| {
            Ok(vault.install_pulled_object(pulled)?)
        })
    }

    /// Install a wire object as it came at the server-acknowledged version
    /// (a shared object, a handover object), dispatching on kind so the
    /// right on-disk encoding + ledger epoch are used.
    ///
    /// `floor` is the object's floor read before the relay served it. Every
    /// caller has already refused a copy below it, as an alert; this is the
    /// last guard, so nothing below a floor is ever installed (it fails the
    /// pass with [`SyncError::RelayIntegrity`] instead). The copy is installed
    /// and its version becomes the floor under the floor store's lock, and
    /// only when no other pass recorded a newer acknowledgement meanwhile
    /// ([`Self::acknowledge`]). Returns whether it was installed.
    fn install(
        &self,
        vault: &mut Vault,
        object: &WireObject,
        floor: Option<u64>,
        version: i64,
    ) -> Result<bool> {
        let id = object.id();
        Self::validate_object_id_for_sync(id)?;
        integrity::refuse(
            integrity::presented_violation(id, floor, Some(version)).into_iter().collect(),
        )?;
        let version = Self::relay_version(id, version)?;
        self.acknowledge(vault, id, version, |vault| {
            match object {
                WireObject::Personal(o) => vault.write_sealed_object(o, version)?,
                WireObject::Shared(o) => vault.write_shared_object_with_version(o, version)?,
            }
            Ok(())
        })
    }

    /// This relay vault's floors read without writing the floor store, for a
    /// preview or a reader ([`Self::dry_run`], [`Self::read_object`]); a token
    /// that names another identity refuses it as it refuses a pass.
    async fn peeked_floors(
        &self,
        vault: &Vault,
        report: &mut SyncReport,
    ) -> Result<BTreeMap<String, u64>> {
        let presented = TokenIdentity::of(self.transport.bearer());
        let peeked = floors::peek(vault, &self.relay, &presented)?;
        self.opened(peeked.floors, peeked.fresh, peeked.changes, report).await
    }

    /// Read the personal object `object_id` from the relay for a reader that
    /// shows or compares it and does not install it (an account list that
    /// overlays the relay's copies, a staleness check), with the checks a
    /// pull makes: a copy below this relay vault's floor of the object, or
    /// none for an object the relay acknowledged, is refused
    /// ([`crate::integrity`]), and the copy must open under the id asked for
    /// and the version the relay answered ([`Vault::open_pulled_object`]).
    /// Each refusal is recorded in `report` as a pull records it, and gives
    /// `Ok(None)`, as do an object the relay does not hold, a shared object
    /// (opened with its team's key, not here), a handover object, and a
    /// locked vault ([`SyncReport::deferred`]).
    ///
    /// Nothing is installed and no floor is written: the floors are read as
    /// [`Self::dry_run`] reads them, and a token that names another identity
    /// refuses the read ([`SyncError::RelayIdentityChanged`]).
    pub async fn read_object(
        &self,
        vault: &mut Vault,
        object_id: &str,
        report: &mut SyncReport,
    ) -> Result<Option<PulledObject>> {
        Self::validate_object_id_for_sync(object_id)?;
        let floors = self.peeked_floors(vault, report).await?;
        let floor = floors.get(object_id).copied();
        let Some(remote) = self.transport.get_object(object_id).await? else {
            integrity::record(
                report,
                integrity::presented_violation(object_id, floor, None),
            );
            return Ok(None);
        };
        let Some(object) = Self::checked_served(object_id, floor, None, &remote, report)? else {
            return Ok(None);
        };
        Self::open_read_copy(vault, object_id, remote.version, object, report)
    }

    /// Read every personal object the relay lists that `wanted` selects (by
    /// object id and listed version), as [`Self::read_object`] reads one, for
    /// a reader that does not install them. The listing is checked against
    /// this relay vault's floors as a pull checks it (an object listed below
    /// its floor, or left out, is refused and recorded), and each fetch must
    /// serve the version the listing named, under which the copy must open.
    /// The copies that opened, in listing order.
    pub async fn read_listed_objects(
        &self,
        vault: &mut Vault,
        wanted: impl Fn(&str, u64) -> bool,
        report: &mut SyncReport,
    ) -> Result<Vec<PulledObject>> {
        let floors = self.peeked_floors(vault, report).await?;
        let listing = self.transport.list_objects().await?;
        let refused = integrity::record_listing(report, &floors, &listing.objects);
        let mut copies = Vec::new();
        for summary in &listing.objects {
            let id = summary.object_id.as_str();
            Self::validate_object_id_for_sync(id)?;
            let Some(listed) = u64::try_from(summary.version).ok().filter(|v| *v >= 1) else {
                continue;
            };
            if refused.contains(id) || !wanted(id, listed) {
                continue;
            }
            let floor = floors.get(id).copied();
            let Some(remote) = self.transport.get_object(id).await? else {
                integrity::record(report, integrity::presented_violation(id, floor, None));
                continue;
            };
            let Some(object) =
                Self::checked_served(id, floor, Some(summary.version), &remote, report)?
            else {
                continue;
            };
            if let Some(copy) = Self::open_read_copy(vault, id, remote.version, object, report)? {
                copies.push(copy);
            }
        }
        Ok(copies)
    }

    /// Open a copy a reader fetched ([`Self::read_object`]): only a personal
    /// object other than a handover object opens here, and only for an object
    /// this device does not hold as shared ([`Self::refuse_kind_change`]).
    fn open_read_copy(
        vault: &mut Vault,
        id: &str,
        version: i64,
        object: WireObject,
        report: &mut SyncReport,
    ) -> Result<Option<PulledObject>> {
        if Self::refuse_kind_change(vault, id, version, &object, report)? {
            return Ok(None);
        }
        match object {
            WireObject::Personal(sealed) if !id.starts_with(HANDOVER_PREFIX) => {
                Self::open_remote_personal(vault, id, version, &sealed, report)
            }
            _ => Ok(None),
        }
    }

    /// Whether two copies of an object are of one kind (both personal, or both
    /// shared).
    fn same_kind(a: &WireObject, b: &WireObject) -> bool {
        matches!(
            (a, b),
            (WireObject::Personal(_), WireObject::Personal(_))
                | (WireObject::Shared(_), WireObject::Shared(_))
        )
    }

    /// Refuse a copy of `id` the relay served at `version` whose kind is not
    /// the kind this device holds the object as: a shared copy (`{"kind":
    /// "shared"}`) of an object held as personal, or a personal copy of one
    /// held as shared. The kind is the relay's tag, which no key covers, so it
    /// never decides how an object the device holds is opened or replaced:
    /// such a copy is a copy that does not open under the labels the reader
    /// holds ([`RelayIntegrityViolation::Unauthenticated`], recorded in
    /// `report`), and nothing from it is installed or shown. A copy of an
    /// object the device does not hold passes, to be opened (personal) or
    /// verified (shared) by kind. Returns whether the copy was refused.
    fn refuse_kind_change(
        vault: &Vault,
        id: &str,
        version: i64,
        served: &WireObject,
        report: &mut SyncReport,
    ) -> Result<bool> {
        let Some(held) = vault.read_object(id)? else {
            return Ok(false);
        };
        if Self::same_kind(&Self::to_wire(held), served) {
            return Ok(false);
        }
        integrity::record(report, Some(integrity::unauthenticated(id, version)));
        Ok(true)
    }

    /// Decrypt a wire object for conflict resolution. Personal objects open under
    /// the UMK; shared objects open under the team's Team Key only after their M7
    /// provenance verifies (so an unauthorized version cannot influence freshness
    /// resolution). Propagates the provenance error so the caller can reject.
    fn open_for_conflict(&self, vault: &mut Vault, object: &WireObject) -> Result<Vec<u8>> {
        match object {
            WireObject::Personal(o) => Ok(vault.open_sealed_object(o)?),
            WireObject::Shared(o) => Ok(Self::open_shared_verified(vault, o)?),
        }
    }

    /// Verify a shared object's provenance against its team's authorized
    /// refresher (M7), without decrypting. Reuses [`SharedObject::verify_provenance`].
    fn verify_shared(vault: &mut Vault, object: &SharedObject) -> Result<()> {
        let team = vault.read_team(&object.team_id)?;
        Ok(object.verify_provenance(&team)?)
    }

    /// Verify + open a shared object under the team's Team Key (M7
    /// [`SharedObject::open_verified`]). The team is read from disk and the Team
    /// Key is unwrapped via this vault's identity (the member must be on the
    /// roster). Surfaces a provenance error before ever unwrapping the DEK.
    fn open_shared_verified(vault: &mut Vault, object: &SharedObject) -> Result<Vec<u8>> {
        let team: TeamState = vault.read_team(&object.team_id)?;
        let team_key: TeamKey = vault.unwrap_team_key_as_identity(&object.team_id)?;
        Ok(object.open_verified(&team, &team_key)?)
    }
}

/// A copy the relay served, ready to install: a personal object that opened
/// under the relay's labels, or an object installed as it came (a shared
/// object, whose provenance gate is separate, or a handover object, whose
/// outer layer is sealed to one device's key).
enum Served {
    /// A personal object that opened ([`VaultSyncClient::open_remote_personal`]).
    Opened(PulledObject),
    /// An object installed as it came ([`VaultSyncClient::install`]).
    AsItCame(WireObject),
}

/// How far [`VaultSyncClient::walk_counter`] took a relay vault's counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Walk {
    /// The relay stored the copy at every version of the walk.
    Reached,
    /// The relay refused a step: it holds another copy of the object.
    Conflict,
    /// The walk stopped, with the reason recorded or left to the next pass.
    Stopped,
}

/// A copy a pull fetched and checked against the floors and the listing
/// ([`VaultSyncClient::checked_served`]), not yet opened or installed.
struct Fetched {
    /// The object id the listing named.
    id: String,
    /// The object's floor, read before the fetch.
    floor: Option<u64>,
    /// The version the relay served (the one the listing named).
    version: i64,
    /// The copy, decoded.
    object: WireObject,
}

/// Add `id` to one of a report's lists, once.
fn note(list: &mut Vec<String>, id: &str) {
    if !list.iter().any(|known| known == id) {
        list.push(id.to_string());
    }
}
