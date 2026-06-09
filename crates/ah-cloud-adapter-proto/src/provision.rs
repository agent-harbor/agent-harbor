// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `provision` op (§3.2) and the supporting types it pulls in.

use crate::auth::Auth;
use crate::capabilities::TtlEnforcement;
use crate::locality::Locality;
use crate::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProvisionRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub r#async: bool,

    pub image_ref: ImageRef,
    pub size_class: String,
    pub locality: Locality,
    pub ssh_pubkey: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_data: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<TtlRequest>,
    /// AZ-3 / OCI-5: optional session-group lifecycle unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_group_id: Option<String>,
    /// KS-7: network kind selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_budget_hint: Option<CostBudgetHint>,
    /// Forward-compat.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub reserved: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageRef {
    pub kind: ImageRefKind,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<Architecture>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageRefKind {
    Concrete,
    Family,
    Marketplace,
    ContainerDisk,
    Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Architecture {
    X86_64,
    Arm64,
    Riscv64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TtlRequest {
    pub seconds: u64,
    pub requested_enforcement: RequestedEnforcement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestedEnforcement {
    /// Caller does not care which mechanism the adapter uses.
    Any,
    InVm,
    DaemonReaper,
    ClusterCronjob,
    NomadPeriodic,
    HeatStack,
    CloudDeallocate,
    CloudDelete,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AchievedTtl {
    pub seconds: u64,
    pub achieved_enforcement: TtlEnforcement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NetworkSpec {
    Default,
    Vpc {
        vpc_uri: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subnet_uri: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        assign_public_ip: bool,
    },
    PodIp,
    NodePort {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
    },
    LoadBalancer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scheme: Option<LoadBalancerScheme>,
    },
    Multus {
        networks: Vec<MultusNetwork>,
    },
    ServiceClusterIp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadBalancerScheme {
    Internet,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultusNetwork {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostBudgetHint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hourly_cents: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SshHostKey {
    pub algo: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostReport {
    pub currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_hourly_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_billed_cents: Option<u64>,
    pub is_authoritative: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_end: Option<String>,
}

/// Synchronous response (`async: false`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProvisionResponseSync {
    pub vm_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_resource_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_host_keys: Vec<SshHostKey>,
    pub achieved_image_ref: ConcreteImageRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub achieved_ttl: Option<AchievedTtl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub state: ProvisionedState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvisionedState {
    Provisioning,
    Running,
}

/// GCP-5: the resolved concrete id returned alongside any
/// non-concrete `image_ref.kind`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConcreteImageRef {
    pub kind: ImageRefKind, // always `Concrete` in practice
    pub id: String,
}

/// Async response (`async: true`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProvisionResponseAsync {
    pub operation_handle: String,
    pub expected_terminal_state: ProvisionedState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent_complete: Option<f32>,
}

impl ProvisionRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "req-1".into(),
            auth: None,
            r#async: false,
            image_ref: ImageRef {
                kind: ImageRefKind::Concrete,
                id: "ami-noop".into(),
                architecture: Some(Architecture::X86_64),
            },
            size_class: "small".into(),
            locality: Locality {
                region: Some("us-noop-1".into()),
                ..Default::default()
            },
            ssh_pubkey: "ssh-ed25519 AAAA…".into(),
            user_data: None,
            tags: BTreeMap::new(),
            ttl: Some(TtlRequest {
                seconds: 3_600,
                requested_enforcement: RequestedEnforcement::Any,
            }),
            session_group_id: Some("ah-session-42".into()),
            network: Some(NetworkSpec::Default),
            cost_budget_hint: None,
            reserved: Default::default(),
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
    fn provision_request_roundtrip() {
        let r = ProvisionRequest::sample();
        let s = serde_json::to_string(&r).unwrap();
        let back: ProvisionRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn provision_response_sync_roundtrip() {
        let r = ProvisionResponseSync {
            vm_id: "vm-1".into(),
            cloud_resource_uri: Some("noop://vms/1".into()),
            public_ip: Some("203.0.113.10".into()),
            internal_ip: Some("10.0.0.10".into()),
            ssh_host_keys: vec![SshHostKey {
                algo: "ssh-ed25519".into(),
                fingerprint: "SHA256:AAAA".into(),
            }],
            achieved_image_ref: ConcreteImageRef {
                kind: ImageRefKind::Concrete,
                id: "ami-noop-resolved".into(),
            },
            achieved_ttl: Some(AchievedTtl {
                seconds: 3_600,
                achieved_enforcement: TtlEnforcement::DaemonReaper,
                reason: None,
                expires_at: None,
            }),
            cost: None,
            expires_at: None,
            state: ProvisionedState::Running,
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: ProvisionResponseSync = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn provision_response_async_roundtrip() {
        let r = ProvisionResponseAsync {
            operation_handle: "op-42".into(),
            expected_terminal_state: ProvisionedState::Running,
            percent_complete: Some(12.5),
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: ProvisionResponseAsync = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn network_spec_variants_roundtrip() {
        let variants = [
            NetworkSpec::Default,
            NetworkSpec::Vpc {
                vpc_uri: "vpc-1".into(),
                subnet_uri: Some("subnet-1".into()),
                assign_public_ip: true,
            },
            NetworkSpec::PodIp,
            NetworkSpec::NodePort { port: Some(30022) },
            NetworkSpec::LoadBalancer {
                scheme: Some(LoadBalancerScheme::Internet),
            },
            NetworkSpec::Multus {
                networks: vec![MultusNetwork {
                    name: "macvlan-1".into(),
                    namespace: Some("kube-system".into()),
                }],
            },
            NetworkSpec::ServiceClusterIp,
        ];
        for v in variants {
            let s = serde_json::to_string(&v).unwrap();
            let back: NetworkSpec = serde_json::from_str(&s).unwrap();
            assert_eq!(v, back);
        }
    }

    #[test]
    fn image_ref_kind_roundtrip() {
        let all = [
            ImageRefKind::Concrete,
            ImageRefKind::Family,
            ImageRefKind::Marketplace,
            ImageRefKind::ContainerDisk,
            ImageRefKind::Url,
        ];
        for v in all {
            let s = serde_json::to_string(&v).unwrap();
            let back: ImageRefKind = serde_json::from_str(&s).unwrap();
            assert_eq!(v, back);
        }
    }

    #[test]
    fn empty_provision_request_is_rejected() {
        let s = "{}";
        let r: Result<ProvisionRequest, _> = serde_json::from_str(s);
        assert!(r.is_err(), "missing mandatory fields must fail");
    }
}
