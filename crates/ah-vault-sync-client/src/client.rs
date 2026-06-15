// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sync protocol client: push/pull of opaque vault objects over the
//! platform blind relay, with last-writer-wins conflict resolution.
//!
//! ## Object encoding on the wire
//!
//! A local sealed object is the JSON `ah-vault` writes to
//! `vault/objects/<id>.json` ([`ah_vault::SealedObject`]) — itself only opaque
//! ciphertext + non-secret headers. The client hex-encodes that JSON into the
//! platform's `ciphertext` field, so the platform stores the sealed object
//! verbatim and never sees plaintext (the zero-knowledge guarantee). On pull the
//! reverse: hex-decode → parse [`ah_vault::SealedObject`] → install + decrypt
//! locally under the unlocked UMK.
//!
//! ## Versioning
//!
//! The platform enforces optimistic concurrency: a write must present the next
//! version (1 for a fresh object, `stored + 1` for a replacement). The client
//! tracks the last-acknowledged version in the local sync-state ledger and
//! advances it on each accepted write/fetch, so a steady state is a no-op.
//!
//! ## Conflict resolution
//!
//! When a push is rejected as stale (409), another device advanced the object.
//! The client fetches the remote copy, decrypts both candidates, and applies the
//! freshness rules in [`crate::conflict`]. If the local copy is fresher it
//! re-pushes at `remote_version + 1`; otherwise it installs the remote copy
//! locally (last-writer-wins).

use ah_vault::{SealedObject, Vault};

use crate::conflict::{Candidate, Winner, resolve};
use crate::error::{Result, SyncError};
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
}

impl VaultSyncClient {
    /// Build a client over a transport.
    pub fn new(transport: VaultSyncTransport) -> Self {
        Self { transport }
    }

    /// The underlying transport (e.g. to start an SSE subscriber).
    pub fn transport(&self) -> &VaultSyncTransport {
        &self.transport
    }

    /// Hex-encode a sealed object's canonical JSON for the wire.
    fn encode_ciphertext(object: &SealedObject) -> Result<String> {
        let json = serde_json::to_vec(object)?;
        Ok(ah_vault::hex::encode(&json))
    }

    /// Hex-decode + parse a wire ciphertext back into a sealed object.
    fn decode_ciphertext(ciphertext_hex: &str) -> Result<SealedObject> {
        let json = ah_vault::hex::decode(ciphertext_hex)
            .map_err(|e| SyncError::Malformed(format!("object ciphertext hex: {e}")))?;
        Ok(serde_json::from_slice(&json)?)
    }

    /// The local recorded version for an object (0 when never synced/sealed).
    fn local_version(vault: &Vault, object_id: &str) -> Result<u64> {
        Ok(vault.read_sync_state()?.get(object_id).map(|s| s.version).unwrap_or(0))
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
        let remote = self.transport.list_objects().await?;
        let remote_versions: std::collections::BTreeMap<String, i64> =
            remote.objects.into_iter().map(|o| (o.object_id, o.version)).collect();

        let local = vault.read_sync_state()?;
        // Push candidates: local objects whose local version exceeds the remote.
        if matches!(direction, SyncDirection::Push | SyncDirection::Both) {
            for (id, state) in &local.objects {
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

    /// Push every locally-sealed object to the platform, handling 409 by
    /// pulling + re-resolving (last-writer-wins).
    pub async fn push(&self, vault: &mut Vault, report: &mut SyncReport) -> Result<()> {
        let state = vault.read_sync_state()?;
        let ids: Vec<String> = state.objects.keys().cloned().collect();

        for id in ids {
            let Some(object) = vault.read_sealed_object(&id)? else {
                continue;
            };
            let local_version = Self::local_version(vault, &id)?;
            let ciphertext = Self::encode_ciphertext(&object)?;

            // First attempt: write at the version that advances the local copy.
            // For a never-pushed object local_version is 1 (first seal) and the
            // server expects version 1 with base 0; for replacements we present
            // local_version with base local_version-1.
            let target_version = local_version.max(1) as i64;
            let base = (target_version - 1).max(0);
            match self
                .transport
                .put_object(&id, ciphertext.clone(), target_version, Some(base))
                .await?
            {
                PutOutcome::Stored(resp) => {
                    vault.set_object_version(&id, resp.version as u64)?;
                    report.pushed.push(id.clone());
                }
                PutOutcome::Conflict(_) => {
                    self.resolve_conflict(vault, &id, object, report).await?;
                }
            }
        }
        Ok(())
    }

    /// Resolve a push conflict for one object: fetch the remote copy, decrypt
    /// both, pick the fresher, and either re-push the local winner at
    /// `remote_version + 1` or install the remote winner locally.
    async fn resolve_conflict(
        &self,
        vault: &mut Vault,
        id: &str,
        local_object: SealedObject,
        report: &mut SyncReport,
    ) -> Result<()> {
        report.conflicts.push(id.to_string());

        let Some(remote) = self.transport.get_object(id).await? else {
            // The conflict vanished (object deleted server-side); re-push fresh.
            let ciphertext = Self::encode_ciphertext(&local_object)?;
            if let PutOutcome::Stored(resp) =
                self.transport.put_object(id, ciphertext, 1, Some(0)).await?
            {
                vault.set_object_version(id, resp.version as u64)?;
                report.pushed.push(id.to_string());
            }
            return Ok(());
        };

        let remote_object = Self::decode_ciphertext(&remote.ciphertext)?;

        // Decrypt both candidates to read their freshness fields.
        let local_plain = vault.open_sealed_object(&local_object)?;
        let remote_plain = vault.open_sealed_object(&remote_object)?;
        let local_cand = Candidate::new(local_plain, vault.object_mtime_unix(id)?);
        // The remote object has no local mtime; rely on its embedded timestamps,
        // with `None` mtime so an explicitly-timestamped side always decides.
        let remote_cand = Candidate::new(remote_plain, None);

        match resolve(&local_cand, &remote_cand) {
            Winner::Local => {
                // Re-push local at remote_version + 1 (the platform's next slot).
                let next = remote.version + 1;
                let ciphertext = Self::encode_ciphertext(&local_object)?;
                match self.transport.put_object(id, ciphertext, next, Some(remote.version)).await? {
                    PutOutcome::Stored(resp) => {
                        vault.set_object_version(id, resp.version as u64)?;
                        report.pushed.push(id.to_string());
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
                vault.write_sealed_object(&remote_object, remote.version as u64)?;
                report.pulled.push(id.to_string());
            }
        }
        Ok(())
    }

    /// Pull remote objects into the local registry: for each remote object newer
    /// than (or absent) locally, fetch, install, and (when unlocked) verify it
    /// decrypts. Objects already at-or-behind the local version are skipped.
    pub async fn pull(&self, vault: &mut Vault, report: &mut SyncReport) -> Result<()> {
        let list = self.transport.list_objects().await?;
        for summary in list.objects {
            let id = summary.object_id;
            let local_version = Self::local_version(vault, &id)?;
            if (summary.version as u64) <= local_version && local_version != 0 {
                if !report.pushed.contains(&id) && !report.pulled.contains(&id) {
                    report.unchanged.push(id.clone());
                }
                continue;
            }
            let Some(remote) = self.transport.get_object(&id).await? else {
                continue;
            };
            let object = Self::decode_ciphertext(&remote.ciphertext)?;
            vault.write_sealed_object(&object, remote.version as u64)?;
            // Verify it decrypts under the unlocked UMK (design step 4 of
            // `ah login`: "verify they decrypt under the unlocked key"). A
            // locked vault skips verification but still installs the ciphertext.
            if vault.is_unlocked() {
                let _ = vault.open_sealed_object(&object)?;
            }
            if !report.pulled.contains(&id) {
                report.pulled.push(id.clone());
            }
        }
        Ok(())
    }
}
