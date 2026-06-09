// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `build_image` (§3.11). DO-3 / OS-5 / CV1 gap.

use crate::auth::Auth;
use crate::capabilities::ImageVisibility;
use crate::provision::Architecture;
use crate::snapshot::SharedWith;
use crate::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildImageRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,

    pub source: BuildImageSource,
    pub name: String,
    pub architecture: Architecture,

    /// OS-5 visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<ImageVisibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_with: Option<SharedWith>,

    /// DO-4: explicit cross-region replication.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replicate_to_regions: Vec<String>,

    #[serde(default, skip_serializing_if = "is_false")]
    pub r#async: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BuildImageSource {
    /// DO-3: ingest from a public HTTPS URL (with sha256 verification).
    Url {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
    },
    /// AWS `CreateImage` from running instance; Azure `Generalize` +
    /// `CaptureImage`; etc.
    Vm {
        vm_id: String,
        mode: VmCaptureMode,
    },
    /// Promote an existing volume snapshot to a bootable image.
    VolumeSnapshot {
        snapshot_id: String,
    },
    /// KubeVirt: register an OCI container-disk image without booting.
    ContainerDisk {
        pull_spec: String,
    },
}

/// Mirror of [`crate::snapshot::SnapshotVmMode`] — duplicated so
/// `build_image` source is self-contained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmCaptureMode {
    Nondestructive,
    Destructive,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildImageResponse {
    pub image_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replicated_to: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_gib: Option<u64>,
}

impl BuildImageRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "build-1".into(),
            auth: None,
            source: BuildImageSource::Url {
                url: "https://example/img.qcow2".into(),
                sha256: Some("0".repeat(64)),
            },
            name: "agent-harbor-base".into(),
            architecture: Architecture::X86_64,
            visibility: Some(ImageVisibility::Private),
            shared_with: None,
            replicate_to_regions: vec![],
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
    fn build_image_url_roundtrip() {
        let r = BuildImageRequest::sample();
        let s = serde_json::to_string(&r).unwrap();
        let back: BuildImageRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn build_image_vm_destructive_roundtrip() {
        let r = BuildImageRequest {
            protocol_version: PROTOCOL_VERSION,
            request_id: "build-2".into(),
            auth: None,
            source: BuildImageSource::Vm {
                vm_id: "vm-1".into(),
                mode: VmCaptureMode::Destructive,
            },
            name: "ah-base-v0.2".into(),
            architecture: Architecture::Arm64,
            visibility: Some(ImageVisibility::Shared),
            shared_with: Some(SharedWith {
                accounts: vec!["acct-1".into()],
                regions: vec![],
            }),
            replicate_to_regions: vec!["nbg1".into(), "fsn1".into()],
            r#async: true,
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: BuildImageRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn build_image_response_roundtrip() {
        let r = BuildImageResponse {
            image_id: "img-1".into(),
            family_id: Some("ah-base".into()),
            replicated_to: vec!["fsn1".into()],
            size_gib: Some(8),
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: BuildImageResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn container_disk_source_roundtrip() {
        let s = BuildImageSource::ContainerDisk {
            pull_spec: "ghcr.io/agent-harbor/k8s-vm-base:0.1".into(),
        };
        let json = serde_json::to_string(&s).unwrap();
        let back: BuildImageSource = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn build_image_request_missing_required_fields() {
        let r: Result<BuildImageRequest, _> = serde_json::from_str("{}");
        assert!(r.is_err());
    }
}
