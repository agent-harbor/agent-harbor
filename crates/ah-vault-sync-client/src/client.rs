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
//! The last-acknowledged version is also a **floor** ([`crate::integrity`],
//! `specs/Credential-Threat-Model.md` control 8): a relay listing, fetch or
//! write acknowledgement that puts an acknowledged object below it, or no
//! longer holds the object, is refused for that object. Nothing from the
//! answer is installed, nothing is uploaded over it, the local copy and its
//! floor stay, and the alert is recorded in
//! [`SyncReport::relay_integrity`] (a caller that fails closed turns it into
//! [`SyncError::RelayIntegrity`] with [`SyncReport::ensure_relay_integrity`]).
//! No version the client records can lower a floor.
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

use std::sync::Arc;

use crate::conflict::{Candidate, Winner, resolve};
use crate::error::{Result, SyncError};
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
    /// the version it acknowledged earlier (a rollback), or no longer held it
    /// (a deletion). Each such object was refused: nothing from the
    /// contradicting answer was installed, nothing was uploaded over it, and
    /// its local copy and floor stayed. Each alert is also logged as a
    /// `tracing` error under [`crate::integrity::ALERT_TARGET`]. Ordered by
    /// object id, each distinct alert once.
    pub relay_integrity: Vec<RelayIntegrityViolation>,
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
}

impl VaultSyncClient {
    /// Build a client over a transport.
    pub fn new(transport: VaultSyncTransport) -> Self {
        Self {
            transport,
            merger: None,
        }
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

    /// The floor of `id` ([`crate::integrity`], control 8): the version the
    /// relay last acknowledged for it, from the ledger as it is now. It is
    /// read **before** the relay is asked, and the answer is judged against
    /// it: a floor that another pass of this vault records meanwhile is never
    /// mistaken for the relay's contradiction.
    fn floor(vault: &Vault, id: &str) -> Result<Option<u64>> {
        Ok(integrity::floor_of(&vault.read_sync_state()?, id))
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

    /// Record `version`, the version the relay says it stored a push of `id`
    /// at, unless it is below `floor` (read before the put): the relay
    /// acknowledging a write below a version it acknowledged earlier
    /// contradicts itself, so the alert is recorded and the ledger keeps its
    /// floor. Returns whether the version was recorded.
    fn stamp_stored(
        vault: &mut Vault,
        id: &str,
        floor: Option<u64>,
        version: i64,
        report: &mut SyncReport,
    ) -> Result<bool> {
        if integrity::record(
            report,
            integrity::presented_violation(id, floor, Some(version)),
        ) {
            return Ok(false);
        }
        vault.set_object_version(id, Self::relay_version(id, version)?)?;
        Ok(true)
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
        // The floors as they were before the relay was asked (control 8).
        let local = vault.read_sync_state()?;
        let remote = self.transport.list_objects().await?;
        // The pass this previews refuses every object the listing contradicts:
        // the preview reports the same alerts, and leaves those objects out of
        // what it would push or pull.
        let refused = integrity::record_listing(&mut report, &local, &remote.objects);
        let mut remote_versions: std::collections::BTreeMap<String, i64> =
            std::collections::BTreeMap::new();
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
    /// and those it does not hold at all (one listing per pass). A 409 is
    /// handled by fetching the remote copy and resolving
    /// (last-writer-wins). An object the listing shows below its acknowledged
    /// version, or no longer holds ([`crate::integrity`]), is not pushed: the
    /// relay's loss is an alert in [`SyncReport::relay_integrity`], not an
    /// upload.
    ///
    /// Pushing every object on every pass made each one a 409 and a re-PUT
    /// at the next version on every daemon pass, and every such bump made the
    /// other hosts pull it and bump it again: on the fleet hub on 2026-12-01,
    /// `PUT /api/v1/vault/objects/{id}` ran at 0.96/s, 51 % of it 409.
    pub async fn push(&self, vault: &mut Vault, report: &mut SyncReport) -> Result<()> {
        // The floors as they were before the relay was asked (control 8).
        let state = vault.read_sync_state()?;
        let remote = self.transport.list_objects().await?;
        let refused = integrity::record_listing(report, &state, &remote.objects);
        let mut on_platform = std::collections::BTreeSet::new();
        for object in remote.objects {
            Self::validate_object_id_for_sync(&object.object_id)?;
            on_platform.insert(object.object_id);
        }
        let ids: Vec<String> = state
            .objects
            .iter()
            .filter(|(id, _)| !refused.contains(*id))
            .filter(|(id, object)| object.changed_since_sync() || !on_platform.contains(*id))
            .map(|(id, _)| id.clone())
            .collect();
        self.push_objects(vault, &ids, report).await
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
    /// alert), and a conflict whose remote copy is below that version or gone
    /// is a rollback or a deletion, refused without an upload. Each alert is
    /// recorded in [`SyncReport::relay_integrity`].
    pub async fn push_objects(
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

            // First attempt: write at the version that advances the local copy.
            // For a never-pushed object local_version is 1 (first seal) and the
            // server expects version 1 with base 0; for replacements we present
            // local_version with base local_version-1.
            let target_version = local_version.max(1) as i64;
            let base = (target_version - 1).max(0);
            let floor = Self::floor(vault, &id)?;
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
                    if Self::stamp_stored(vault, &id, floor, resp.version, report)? {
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
                if Self::stamp_stored(vault, id, floor, resp.version, report)? {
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
                    if Self::stamp_stored(vault, id, floor, resp.version, report)? {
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
            Self::install(vault, &remote_object, floor, remote.version)?;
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
                    Self::install(vault, &remote_object, floor, remote.version)?;
                    report.pulled.push(id.to_string());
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
                            if Self::stamp_stored(vault, id, floor, resp.version, report)? {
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
                        if Self::stamp_stored(vault, id, floor, resp.version, report)? {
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
                // Remote is fresher: install it locally at the remote version.
                Self::install(vault, &remote_object, floor, remote.version)?;
                report.pulled.push(id.to_string());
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
    /// are pulled as usual.
    pub async fn pull(&self, vault: &mut Vault, report: &mut SyncReport) -> Result<()> {
        // The floors as they were before the relay was asked.
        let state = vault.read_sync_state()?;
        let list = self.transport.list_objects().await?;
        let refused = integrity::record_listing(report, &state, &list.objects);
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
            let floor = Self::floor(vault, &id)?;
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
            Self::install(vault, &object, floor, remote.version)?;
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
    /// pass with [`SyncError::RelayIntegrity`] instead).
    fn install(
        vault: &mut Vault,
        object: &WireObject,
        floor: Option<u64>,
        version: i64,
    ) -> Result<()> {
        Self::validate_object_id_for_sync(object.id())?;
        integrity::refuse(
            integrity::presented_violation(object.id(), floor, Some(version))
                .into_iter()
                .collect(),
        )?;
        let version = Self::relay_version(object.id(), version)?;
        match object {
            WireObject::Personal(o) => vault.write_sealed_object(o, version)?,
            WireObject::Shared(o) => vault.write_shared_object_with_version(o, version)?,
        }
        Ok(())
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
