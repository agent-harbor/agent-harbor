// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST contract types for session-leadership migration
//! (`specs/Session-Leadership-Migration.md`, the `ah agent command switch-os`
//! surface).
//!
//! Endpoint (Session-Leadership-Migration M1/M2/M3):
//!
//! - `POST /api/v1/sessions/{id}/switch-os`
//!   ← [`SwitchOsRequest`] → [`SwitchOsResponse`]
//!
//! The in-session agent invokes `ah agent command switch-os <os>`, which first
//! force-drains its recorded history to the server and blocks until
//! `acknowledged_seq` covers every frame (the **migration fence**), and only then
//! POSTs this request. `flushed_seq` is that acknowledged high-water-mark: the
//! server refuses to confirm the handoff unless the history it holds reaches it,
//! so a partial flush leaves the session on its current executor.
//!
//! `fence` carries the leader's fenced, **version-controlled** working-tree state
//! so the server can materialize it on the target through the existing
//! content-addressed import + `ah-workspace-delta` apply path. It is optional:
//! without it the server performs the handoff (provision target, retire source,
//! emit the migration event) and reports `materialization: null`.

use serde::{Deserialize, Serialize};

pub use ah_domain_types::OperatingSystem;

/// A switch-os handoff request: migrate this session's leader execution to an
/// executor running `target_os`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsRequest {
    /// Target operating system for the session's new leader executor.
    pub target_os: OperatingSystem,

    /// Pin the migration to a specific target executor machine
    /// (`--executor <id>`) instead of letting the server select/provision one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,

    /// The executor the leader currently runs on, when the launcher exported it.
    /// The server retires this executor's durable lease after the handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_executor: Option<String>,

    /// The AHR sequence high-water-mark the client flushed and blocked on before
    /// issuing this request. The server confirms the switch only once the
    /// recorded history it holds reaches this sequence.
    pub flushed_seq: u64,

    /// The content-addressed identity (`ah1s:b3:<root>`) of the leader's final
    /// fenced snapshot, when known. Used for the fleet-placement preference
    /// (prefer a host that already holds it) and the teardown snapshot-publish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fenced_snapshot_id: Option<String>,

    /// The leader's fenced version-controlled working-tree state, so the server
    /// can materialize it on the target and continue the session there. When
    /// absent the server performs the handoff only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<SwitchOsFence>,
}

/// The leader's fenced, version-controlled working-tree state, captured at the
/// migration fence. Files outside version control are never carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsFence {
    /// The base commit the target's clean clone is checked out at.
    pub base_commit: String,

    /// The VCS-tracked files present at the fence.
    pub files: Vec<SwitchOsFencedFile>,

    /// The layered `ah-workspace-delta` `WorkspaceDelta`
    /// (committed/staged/unstaged/untracked/binary) relative to `base_commit`,
    /// carried verbatim in the same JSON shape `POST /api/v1/delta/apply`
    /// accepts. `null` means the clean clone already equals the fenced tree.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<serde_json::Value>,
}

/// One VCS-tracked file captured at the migration fence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsFencedFile {
    /// Repo-relative path of the tracked file (POSIX separators).
    pub path: String,

    /// The file's content at the fence, base64 (standard alphabet, padded).
    pub content_base64: String,

    /// Whether the executable bit is set (preserved across the OS boundary).
    #[serde(default)]
    pub executable: bool,
}

/// The outcome of a completed switch-os handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsResponse {
    /// The session whose leader migrated.
    pub session_id: String,

    /// The source executor id, when it was known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_executor: Option<String>,

    /// The target OS the new leader runs on.
    pub target_os: OperatingSystem,

    /// The enrolled target executor the new leader runs on.
    pub target_executor: String,

    /// The flushed sequence high-water-mark the server held when it confirmed.
    pub flushed_seq: u64,

    /// The durable lease id minted for the target executor.
    pub target_lease_id: String,

    /// The source lease id that was retired, when the source was lease-backed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_source_lease_id: Option<String>,

    /// The fleet host the server preferred because it already held the fenced
    /// snapshot (a synced follower's host), when one was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_host: Option<String>,

    /// Blobs the previous leader's final fenced snapshot published into the
    /// content-addressed store during teardown.
    pub published_blobs: usize,

    /// Evidence of the content-addressed working-tree materialization on the
    /// target. `null` when the request carried no `fence`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub materialization: Option<SwitchOsMaterialization>,

    /// Whether the session was resumed on the target executor (a new leader
    /// process was launched under the same session id with the agent's resume
    /// flag).
    pub continued: bool,
}

/// Evidence that the target's working tree was materialized content-addressed,
/// so a caller can see the presence-skip actually happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsMaterialization {
    /// The content-addressed snapshot identity that was materialized.
    pub snapshot_id: String,

    /// Absolute path of the materialized working tree on the target.
    pub workspace_path: String,

    /// Tracked-file blobs already present locally (`has_blob` hit), not fetched.
    pub local_hit_blobs: usize,

    /// Blobs fetched across the cross-host transport because they were missing.
    pub fetched_blobs: usize,

    /// Fetched blobs whose bytes were verified against their BLAKE3 hash.
    pub verified_blobs: usize,

    /// Tracked files materialized into the target working tree.
    pub files_materialized: usize,

    /// `ah-workspace-delta` layers applied on top of the clean clone.
    pub delta_layers_applied: usize,

    /// Untracked files written by the delta apply.
    pub delta_untracked_written: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_with_only_the_required_fields() {
        let json = serde_json::json!({ "target_os": "windows", "flushed_seq": 17 });
        let request: SwitchOsRequest = serde_json::from_value(json).expect("minimal request");
        assert_eq!(request.target_os, OperatingSystem::Windows);
        assert_eq!(request.flushed_seq, 17);
        assert!(request.executor.is_none());
        assert!(request.fence.is_none());

        // Optional fields are omitted on the wire, not serialized as null.
        let encoded = serde_json::to_value(&request).expect("serialize");
        assert_eq!(
            encoded,
            serde_json::json!({ "target_os": "windows", "flushed_seq": 17 })
        );
    }

    #[test]
    fn fence_round_trips_with_base64_content_and_an_opaque_delta() {
        let fence = SwitchOsFence {
            base_commit: "abc123".into(),
            files: vec![SwitchOsFencedFile {
                path: "src/lib.rs".into(),
                content_base64: "aGk=".into(),
                executable: true,
            }],
            delta: Some(serde_json::json!({ "ancestor_commit": "abc123" })),
        };
        let encoded = serde_json::to_value(&fence).expect("serialize fence");
        let decoded: SwitchOsFence = serde_json::from_value(encoded).expect("deserialize fence");
        assert_eq!(decoded, fence);
    }
}
