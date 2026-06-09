// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `destroy`, `list`, `attach_disk`, `wait_operation` (§3.3–3.5, §3.12).

use crate::auth::Auth;
use crate::provision::{AchievedTtl, CostReport};
use crate::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------- destroy ----------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DestroyRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_group_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub force: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub r#async: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DestroyResponse {
    pub destroyed_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostReport>,
}

impl DestroyRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "destroy-1".into(),
            auth: None,
            vm_id: Some("vm-1".into()),
            session_group_id: None,
            force: false,
            r#async: false,
        }
    }
}

// ---------------- list ----------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ListRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<ListFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ListFilter {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<VmState>,
    /// ISO-8601 cutoff for sweeper jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_than: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmState {
    Provisioning,
    Running,
    Stopped,
    Destroying,
    Destroyed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListResponse {
    pub vms: Vec<VmRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VmRow {
    pub vm_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_resource_uri: Option<String>,
    pub state: VmState,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_group_id: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<AchievedTtl>,
}

// ---------------- attach_disk ----------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachDiskRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    pub vm_id: String,
    pub disk: DiskSpec,
    /// CV1 item 5: hint for the kernel device name. NOT a mount path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DiskSpec {
    ExistingVolume {
        id: String,
    },
    FromSnapshot {
        snapshot_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size_gib: Option<u64>,
    },
    Create {
        size_gib: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        iops: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        r#type: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachDiskResponse {
    pub disk_handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_path: Option<String>,
    /// KS-8: true when the cloud did not need a restart.
    pub hot_plug: bool,
}

impl AttachDiskRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "attach-1".into(),
            auth: None,
            vm_id: "vm-1".into(),
            disk: DiskSpec::Create {
                size_gib: 50,
                iops: None,
                r#type: Some("gp3".into()),
            },
            device_hint: Some("/dev/sdb".into()),
        }
    }
}

// ---------------- wait_operation ----------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitOperationRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    pub operation_handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitOperationResponse {
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent_complete: Option<f32>,
    pub state: WaitOperationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<crate::error::Error>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitOperationState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl WaitOperationRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "wait-1".into(),
            operation_handle: "op-42".into(),
            timeout_seconds: Some(30),
            auth: None,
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
    fn destroy_request_roundtrip() {
        let r = DestroyRequest::sample();
        let s = serde_json::to_string(&r).unwrap();
        let back: DestroyRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn destroy_by_group_roundtrip() {
        let mut r = DestroyRequest::sample();
        r.vm_id = None;
        r.session_group_id = Some("ah-session-42".into());
        let s = serde_json::to_string(&r).unwrap();
        let back: DestroyRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn list_request_default_roundtrip() {
        let r = ListRequest::default();
        let s = serde_json::to_string(&r).unwrap();
        let back: ListRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn list_response_roundtrip() {
        let r = ListResponse {
            vms: vec![VmRow {
                vm_id: "vm-1".into(),
                cloud_resource_uri: Some("noop://vms/1".into()),
                state: VmState::Running,
                tags: {
                    let mut m = BTreeMap::new();
                    m.insert("ah".into(), "true".into());
                    m
                },
                session_group_id: Some("g-1".into()),
                created_at: "2026-06-10T00:00:00Z".into(),
                public_ip: Some("203.0.113.1".into()),
                internal_ip: None,
                ttl: None,
            }],
            next_page_token: None,
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: ListResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn attach_disk_variants_roundtrip() {
        let variants = [
            DiskSpec::ExistingVolume {
                id: "vol-1".into(),
            },
            DiskSpec::FromSnapshot {
                snapshot_id: "snap-1".into(),
                size_gib: Some(100),
            },
            DiskSpec::Create {
                size_gib: 50,
                iops: Some(3000),
                r#type: Some("gp3".into()),
            },
        ];
        for v in variants {
            let s = serde_json::to_string(&v).unwrap();
            let back: DiskSpec = serde_json::from_str(&s).unwrap();
            assert_eq!(v, back);
        }
    }

    #[test]
    fn wait_operation_roundtrip() {
        let r = WaitOperationResponse {
            done: true,
            percent_complete: Some(100.0),
            state: WaitOperationState::Succeeded,
            result: Some(serde_json::json!({"vm_id":"vm-1"})),
            error: None,
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: WaitOperationResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }
}
