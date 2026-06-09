// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `snapshot_volume` and `snapshot_vm` (§3.6–3.7).

use crate::auth::Auth;
use crate::capabilities::ImageVisibility;
use crate::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------- snapshot_volume ----------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotVolumeRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volume_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub r#async: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotVolumeResponse {
    pub snapshots: Vec<VolumeSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VolumeSnapshot {
    pub snapshot_id: String,
    pub volume_id: String,
    pub size_gib: u64,
    pub created_at: String,
    pub incremental: bool,
}

impl SnapshotVolumeRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "snapvol-1".into(),
            auth: None,
            vm_id: Some("vm-1".into()),
            volume_ids: vec![],
            label: Some("nightly".into()),
            tags: BTreeMap::new(),
            r#async: false,
        }
    }
}

// ---------------- snapshot_vm ----------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotVmRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    pub vm_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// AZ-5: `Destructive` is the only mode that yields a reusable
    /// ACG image on Azure; the request makes the trade-off explicit.
    pub mode: SnapshotVmMode,
    /// OS-5: image visibility on platforms that support it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<ImageVisibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_with: Option<SharedWith>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub r#async: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotVmMode {
    Nondestructive,
    Destructive,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedWith {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotVmResponse {
    pub image_id: String,
    pub source_vm_id: String,
    pub source_vm_state_after: SourceVmStateAfter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief_downtime_seconds: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceVmStateAfter {
    Running,
    Destroyed,
}

impl SnapshotVmRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "snapvm-1".into(),
            auth: None,
            vm_id: "vm-1".into(),
            label: Some("v0.1.0".into()),
            mode: SnapshotVmMode::Nondestructive,
            visibility: Some(ImageVisibility::Private),
            shared_with: None,
            r#async: false,
        }
    }
}

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_volume_roundtrip() {
        let r = SnapshotVolumeRequest::sample();
        let s = serde_json::to_string(&r).unwrap();
        let back: SnapshotVolumeRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);

        let resp = SnapshotVolumeResponse {
            snapshots: vec![VolumeSnapshot {
                snapshot_id: "snap-1".into(),
                volume_id: "vol-1".into(),
                size_gib: 50,
                created_at: "2026-06-10T00:00:00Z".into(),
                incremental: true,
            }],
        };
        let s = serde_json::to_string(&resp).unwrap();
        let back: SnapshotVolumeResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(resp, back);
    }

    #[test]
    fn snapshot_vm_destructive_mode() {
        let mut r = SnapshotVmRequest::sample();
        r.mode = SnapshotVmMode::Destructive;
        let s = serde_json::to_string(&r).unwrap();
        assert!(s.contains("\"mode\":\"destructive\""));
        let back: SnapshotVmRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn snapshot_vm_response_az5_destroyed() {
        let r = SnapshotVmResponse {
            image_id: "img-1".into(),
            source_vm_id: "vm-1".into(),
            source_vm_state_after: SourceVmStateAfter::Destroyed,
            brief_downtime_seconds: None,
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: SnapshotVmResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn empty_snapshot_volume_request_is_rejected() {
        // `request_id` is required.
        let r: Result<SnapshotVolumeRequest, _> = serde_json::from_str("{}");
        assert!(r.is_err());
    }
}
