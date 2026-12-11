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
//! Relay versions are **not authenticated** yet: the sealed objects do not
//! bind their id and version, so a relay can still present an older
//! ciphertext relabelled with a current version, which no floor can see,
//! until the AEAD binding task (`1-ahsec-vault-aead-bind-id-version`) lands.
//!
//! ## Conflict resolution
//!
//! When a push is rejected as stale (409), another device advanced the object.
//! The client fetches the remote copy, decrypts both candidates, and applies the
//! freshness rules in [`crate::conflict`]. If the local copy is fresher it
//! re-pushes at `remote_version + 1`; otherwise it installs the remote copy
//! locally (last-writer-wins). A shared object decrypts via the team's Team Key
//! after its M7 provenance verifies; a personal object decrypts under the UMK.
//!
//! ## Shared-object provenance gate
//!
//! On pull (and during conflict resolution) a shared object is **only** accepted
//! when its authorized-refresher provenance verifies against the team's
//! designated refresher ([`ah_vault::SharedObject::open_verified`], reused
//! verbatim from M7). A tampered or unauthorized version is rejected and never
//! installed. When the vault is locked or the team is unknown, the opaque
//! ciphertext is still installed (it cannot be verified without the Team Key),
//! mirroring the personal path which installs locked-vault ciphertext unopened.

use ah_vault::{
    LocalObject, SharedObject, TeamKey, TeamState, Vault, VaultError, validate_object_id,
};

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::conflict::{Candidate, Winner, resolve};
use crate::error::{Result, SyncError};
use crate::floors::{self, IdentityChange, RelayIdentity, TokenIdentity};
use crate::integrity::{self, RelayIntegrityViolation};
use crate::merge::{ConflictDecision, ObjectMerger, PullDecision};
use crate::objectkind::{self, WireObject};
use crate::transport::{PutOutcome, VaultSyncTransport};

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
}

impl VaultSyncClient {
    /// Build a client over a transport. Its floors belong to the relay vault
    /// the transport is configured for ([`RelayIdentity::configured`]).
    pub fn new(transport: VaultSyncTransport) -> Self {
        let relay = RelayIdentity::configured(&transport);
        Self {
            transport,
            merger: None,
            relay,
        }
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
    fn stamp_stored(
        &self,
        vault: &mut Vault,
        id: &str,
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
            Ok(vault.set_object_version(id, version)?)
        })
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
        let local = vault.read_sync_state()?;
        // The floors as they were before the relay was asked (control 8),
        // read without writing the floor store; the pass it previews is
        // refused the same way when the token names another identity.
        let presented = TokenIdentity::of(self.transport.bearer());
        let peeked = floors::peek(vault, &self.relay, &presented)?;
        let floors = self.opened(peeked.floors, peeked.fresh, peeked.changes, &mut report).await?;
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
            let id = id.clone();
            Self::validate_object_id_for_sync(&id)?;
            let Some(local) = vault.read_object(&id)? else {
                continue;
            };
            let wire = Self::to_wire(local);
            Self::ensure_wire_object_matches("local object", &id, &wire)?;
            let local_version = Self::local_version(vault, &id)?;
            let ciphertext = objectkind::encode(&wire)?;

            // First attempt: the version after the one this relay last
            // acknowledged, over that one as the base (`put_slot`), so a copy
            // the relay holds that this device never saw is a conflict to
            // resolve, never overwritten.
            let floor = self.floor(vault, &id)?;
            let (target_version, base) = Self::put_slot(&id, local_version, floor)?;
            match self
                .transport
                .put_object(&id, ciphertext.clone(), target_version, Some(base))
                .await?
            {
                PutOutcome::Stored(resp) => {
                    Self::ensure_stored_response_matches("put response", &id, &resp.object_id)?;
                    // An unchanged object is put over a base below the version
                    // the relay acknowledged, which a relay still holding that
                    // version refuses (409). Stored, it shows the relay had
                    // dropped or rolled the object back: the put restored this
                    // copy, and the loss is still an alert (control 8), never
                    // passed over in silence.
                    integrity::record(report, integrity::stored_over_violation(&id, floor, base));
                    if self.stamp_stored(vault, &id, floor, target_version, resp.version, report)? {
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

    /// Resolve a push conflict for one object: fetch the remote copy, decrypt
    /// both, pick the fresher, and either re-push the local winner at
    /// `remote_version + 1` or install the remote winner locally. Works for both
    /// personal and shared objects; a shared object decrypts via the Team Key
    /// after its M7 provenance verifies.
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
            let ciphertext = objectkind::encode(&local_object)?;
            if let PutOutcome::Stored(resp) =
                self.transport.put_object(id, ciphertext, 1, Some(0)).await?
            {
                Self::ensure_stored_response_matches("put response", id, &resp.object_id)?;
                if self.stamp_stored(vault, id, floor, 1, resp.version, report)? {
                    report.pushed.push(id.to_string());
                }
            }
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
        let remote_object = objectkind::decode(&remote.ciphertext)?;
        Self::ensure_wire_object_matches("remote object body", id, &remote_object)?;

        // Decrypt both candidates to read their freshness fields, dispatching on
        // kind. A shared object is gated by M7 provenance before it can win.
        let local_plain = self.open_for_conflict(vault, &local_object)?;
        let remote_plain = match self.open_for_conflict(vault, &remote_object) {
            Ok(p) => p,
            Err(SyncError::Vault(VaultError::ProvenanceVerification(_)))
            | Err(SyncError::Vault(VaultError::MissingProvenance(_))) => {
                // A tampered/unauthorized remote shared version cannot win a
                // conflict: keep the local copy authoritative by re-pushing it.
                report.rejected.push(id.to_string());
                let next = remote.version + 1;
                let ciphertext = objectkind::encode(&local_object)?;
                if let PutOutcome::Stored(resp) =
                    self.transport.put_object(id, ciphertext, next, Some(remote.version)).await?
                {
                    Self::ensure_stored_response_matches("put response", id, &resp.object_id)?;
                    if self.stamp_stored(vault, id, floor, next, resp.version, report)? {
                        report.pushed.push(id.to_string());
                    }
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        // The platform already holds this content (another host pushed the
        // same plaintext, or this ledger predates `synced_version` and its
        // copy was never marked): take the platform's copy and version, and
        // push nothing. Re-pushing it at the next version would only make
        // every other host pull it and bump it again.
        if local_plain == remote_plain {
            // Dropped when another pass recorded a newer acknowledgement
            // meanwhile: unchanged either way.
            self.install(vault, &remote_object, floor, remote.version)?;
            if !report.unchanged.iter().any(|known| known == id) {
                report.unchanged.push(id.to_string());
            }
            return Ok(());
        }
        // A merged object: the merger decides, on the plaintexts.
        if let (Some(merger), WireObject::Personal(_)) = (self.merger_for(id), &remote_object) {
            match merger.on_conflict(id, &local_plain, &remote_plain) {
                ConflictDecision::Default => {}
                ConflictDecision::TakeRemote => {
                    if self.install(vault, &remote_object, floor, remote.version)? {
                        report.pulled.push(id.to_string());
                    }
                    return Ok(());
                }
                ConflictDecision::Push(merged) => {
                    vault.seal_personal_with_id(id, &merged)?;
                    let Some(sealed) = vault.read_object(id)? else {
                        return Err(SyncError::Malformed(format!(
                            "{id}: the merged object was not stored"
                        )));
                    };
                    let ciphertext = objectkind::encode(&Self::to_wire(sealed))?;
                    let next = remote.version + 1;
                    match self
                        .transport
                        .put_object(id, ciphertext, next, Some(remote.version))
                        .await?
                    {
                        PutOutcome::Stored(resp) => {
                            Self::ensure_stored_response_matches(
                                "put response",
                                id,
                                &resp.object_id,
                            )?;
                            if self.stamp_stored(vault, id, floor, next, resp.version, report)? {
                                report.pushed.push(id.to_string());
                            }
                            report.merged.push(id.to_string());
                        }
                        PutOutcome::Conflict(detail) => {
                            return Err(SyncError::Conflict {
                                object_id: id.to_string(),
                                detail,
                            });
                        }
                    }
                    return Ok(());
                }
            }
        }
        let local_cand = Candidate::new(local_plain, vault.object_mtime_unix(id)?);
        // The remote object has no local mtime; rely on its embedded timestamps,
        // with `None` mtime so an explicitly-timestamped side always decides.
        let remote_cand = Candidate::new(remote_plain, None);

        match resolve(&local_cand, &remote_cand) {
            Winner::Local => {
                // Re-push local at remote_version + 1 (the platform's next slot).
                let next = remote.version + 1;
                let ciphertext = objectkind::encode(&local_object)?;
                match self.transport.put_object(id, ciphertext, next, Some(remote.version)).await? {
                    PutOutcome::Stored(resp) => {
                        Self::ensure_stored_response_matches("put response", id, &resp.object_id)?;
                        if self.stamp_stored(vault, id, floor, next, resp.version, report)? {
                            report.pushed.push(id.to_string());
                        }
                    }
                    PutOutcome::Conflict(detail) => {
                        // Another writer raced us again; surface it rather than
                        // looping unboundedly. A subsequent sync pass retries.
                        return Err(SyncError::Conflict {
                            object_id: id.to_string(),
                            detail,
                        });
                    }
                }
            }
            Winner::Remote => {
                // Remote is fresher: install it locally at the remote version
                // (unless another pass recorded a newer one meanwhile).
                if self.install(vault, &remote_object, floor, remote.version)? {
                    report.pulled.push(id.to_string());
                }
            }
        }
        Ok(())
    }

    /// Pull remote objects into the local registry: for each remote object newer
    /// than (or absent) locally, fetch, verify, and install. Personal objects are
    /// verified to decrypt under the unlocked UMK; shared objects must pass the
    /// M7 authorized-refresher provenance gate before being accepted — a
    /// tampered/unauthorized shared version is rejected and not installed.
    /// Objects already at-or-behind the local version are skipped.
    ///
    /// The relay's answers are checked against the versions it acknowledged
    /// ([`crate::integrity`], control 8) before they are applied. An object
    /// the listing puts below its acknowledged version or leaves out, or that
    /// a fetch serves below it or no longer finds, is refused: nothing from
    /// the relay is installed for it, its local copy stays as it is, and the
    /// alert is recorded in [`SyncReport::relay_integrity`]. The other objects
    /// are pulled as usual. A copy another pass of this vault already replaced
    /// with a newer acknowledged one while it was fetched is dropped
    /// ([`Self::acknowledge`]), and reported unchanged.
    pub async fn pull(&self, vault: &mut Vault, report: &mut SyncReport) -> Result<()> {
        // The floors as they were before the relay was asked.
        let floors = self.begin(vault, report).await?;
        let list = self.transport.list_objects().await?;
        let refused = integrity::record_listing(report, &floors, &list.objects);
        for summary in list.objects {
            let id = summary.object_id;
            Self::validate_object_id_for_sync(&id)?;
            if refused.contains(&id) {
                continue;
            }
            let local_version = Self::local_version(vault, &id)?;
            if (summary.version as u64) <= local_version && local_version != 0 {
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
            Self::ensure_stored_response_matches("get response", &id, &remote.object_id)?;
            // The served copy, not only the listed version, must be at or above
            // the floor: a relay can list one version and serve an older one.
            if integrity::record(
                report,
                integrity::presented_violation(&id, floor, Some(remote.version)),
            ) {
                continue;
            }
            let object = objectkind::decode(&remote.ciphertext)?;
            Self::ensure_wire_object_matches("remote object body", &id, &object)?;

            // Shared objects: gate on M7 provenance before installing, when we
            // can (vault unlocked + team known). A failed gate rejects the object.
            if let WireObject::Shared(shared) = &object {
                if vault.is_unlocked() {
                    match Self::verify_shared(vault, shared) {
                        Ok(()) => {}
                        Err(SyncError::Vault(VaultError::ProvenanceVerification(_)))
                        | Err(SyncError::Vault(VaultError::MissingProvenance(_))) => {
                            // Reject: do NOT install an unverifiable shared version.
                            if !report.rejected.contains(&id) {
                                report.rejected.push(id.clone());
                            }
                            continue;
                        }
                        // Team unknown locally (cannot verify yet) or another
                        // vault error: install the opaque ciphertext but do not
                        // claim it verified — the member verifies on first open.
                        Err(SyncError::Vault(VaultError::TeamNotFound(_))) => {}
                        Err(e) => return Err(e),
                    }
                }
            }

            let decision = self.pull_decision(vault, &id, &object);
            if decision == PullDecision::Refuse {
                if !report.refused.contains(&id) {
                    report.refused.push(id.clone());
                }
                continue;
            }
            if !self.install(vault, &object, floor, remote.version)? {
                // Another pass of this vault recorded a newer acknowledgement
                // of the object while this copy was fetched: the local copy is
                // already newer than it.
                if !report.unchanged.contains(&id) {
                    report.unchanged.push(id.clone());
                }
                continue;
            }
            if let PullDecision::InstallThenSeal(merged) = decision {
                vault.seal_personal_with_id(&id, &merged)?;
                if !report.merged.contains(&id) {
                    report.merged.push(id.clone());
                }
            }
            if !report.pulled.contains(&id) {
                report.pulled.push(id.clone());
            }
        }
        Ok(())
    }

    /// The installed merger's decision about a pulled personal object, or
    /// [`PullDecision::Install`] when no merger handles it, the vault is
    /// locked (nothing can be opened: the ciphertext is installed as it is),
    /// or the remote copy does not open (it is installed, as without a
    /// merger, and its reader reports it).
    fn pull_decision(&self, vault: &mut Vault, id: &str, object: &WireObject) -> PullDecision {
        let (Some(merger), WireObject::Personal(remote)) = (self.merger_for(id), object) else {
            return PullDecision::Install;
        };
        if !vault.is_unlocked() {
            return PullDecision::Install;
        }
        let Ok(remote_plain) = vault.open_sealed_object(remote) else {
            return PullDecision::Install;
        };
        let local_plain = match vault.read_object(id) {
            Ok(Some(LocalObject::Personal(local))) => vault.open_sealed_object(&local).ok(),
            _ => None,
        };
        merger.on_pull(id, local_plain.as_deref(), &remote_plain)
    }

    /// Install a wire object locally at the server-acknowledged version,
    /// dispatching on kind so the right on-disk encoding + ledger epoch are used.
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
