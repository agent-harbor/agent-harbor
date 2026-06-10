// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `restore` (§3.8, §10).

use crate::PROTOCOL_VERSION;
use crate::auth::Auth;
use crate::locality::Locality;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestoreRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    pub source: RestoreSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locality: Option<Locality>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_class: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub r#async: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RestoreSource {
    VolumeSnapshot {
        snapshot_id: String,
        /// In-place restore of a volume into an existing VM.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_vm_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_hint: Option<String>,
    },
    VmImage {
        image_id: String,
        /// AZ-2: in-place restore via disk-swap / Nova rebuild /
        /// Hetzner rebuild.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_vm_id: Option<String>,
    },
    MachineImage {
        image_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RestoreResponse {
    /// Fresh or in-place VM restore.
    Vm {
        vm_id: String,
        /// NM-7: `true` is a normal outcome (Nomad always restores to
        /// a new VM); `false` indicates AZ-2-style in-place restore.
        new_vm_id_differs_from_target: bool,
    },
    /// Volume-only restore.
    Disk {
        disk_handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attached_to_vm_id: Option<String>,
    },
}

impl RestoreRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "restore-1".into(),
            auth: None,
            source: RestoreSource::VmImage {
                image_id: "img-1".into(),
                target_vm_id: None,
            },
            locality: None,
            size_class: None,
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
    fn restore_request_roundtrip() {
        let r = RestoreRequest::sample();
        let s = serde_json::to_string(&r).unwrap();
        let back: RestoreRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn restore_in_place_az2() {
        let r = RestoreRequest {
            protocol_version: PROTOCOL_VERSION,
            request_id: "restore-2".into(),
            auth: None,
            source: RestoreSource::VmImage {
                image_id: "img-1".into(),
                target_vm_id: Some("vm-existing".into()),
            },
            locality: None,
            size_class: None,
            r#async: false,
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: RestoreRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn restore_response_vm_roundtrip() {
        let r = RestoreResponse::Vm {
            vm_id: "vm-2".into(),
            new_vm_id_differs_from_target: true,
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: RestoreResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn restore_response_disk_roundtrip() {
        let r = RestoreResponse::Disk {
            disk_handle: "dh-1".into(),
            attached_to_vm_id: Some("vm-1".into()),
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: RestoreResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn restore_source_volume_snapshot_roundtrip() {
        let r = RestoreSource::VolumeSnapshot {
            snapshot_id: "snap-1".into(),
            target_vm_id: Some("vm-1".into()),
            device_hint: Some("/dev/sdb".into()),
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: RestoreSource = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }
}
