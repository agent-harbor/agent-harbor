// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability bits returned by `probe` (§4).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    /// CV1 / GCP-1 / AZ-1 / OCI-1 / KS-3 / NM-3 / OS-2: every TTL
    /// enforcement value the adapter knows how to deliver.
    pub ttl_enforcement: Vec<TtlEnforcement>,
    /// HC-2 / OVH-2: precise billing-pause-on-stop semantics.
    pub stop_pauses_billing: StopPausesBilling,
    /// HC-3 / OVH-3: whether the adapter's cost figures are
    /// authoritative or estimated. `PerResource` for OVH where
    /// monthly is authoritative and hourly is not.
    pub is_authoritative_cost: IsAuthoritativeCost,
    /// KS-5: whether the adapter has any cost API at all.
    pub cost_api_available: bool,
    /// DO-1: per-snapshot-kind uptime impact.
    pub snapshot_disrupts_uptime: SnapshotDisruption,
    /// AZ-5: Azure ACG capture is the only `snapshot_vm` path and is
    /// destructive.
    pub snapshot_vm_destructive_only: bool,
    /// AZ-2 / Hetzner rebuild / Nova rebuild: in-place restore.
    pub in_place_restore: bool,
    /// DO-3: `build_image` from URL.
    pub from_url: bool,
    /// DO-4: cross-region image replication required.
    pub images_are_region_scoped: bool,
    /// OS-5: image visibility states this cloud honours.
    pub image_visibility_states: Vec<ImageVisibility>,
    /// DO-5: server-side tag-filter predicate cap. `i32::MAX` for
    /// effectively unbounded (Hetzner).
    pub tag_query_max_predicates: u32,
    /// DO-6: in-VM agent can read its own tags from metadata.
    pub metadata_exposes_tags: bool,
    /// KS-8 / NM-5: cold-plug vs hot-plug `attach_disk`.
    pub hot_plug_disk: bool,
    /// In-VM identity shapes the adapter understands.
    pub in_vm_identity: Vec<InVmIdentityKind>,
    /// OVH-4: bootstrap requires browser-based consent.
    pub bootstrap_requires_human_consent: bool,
    /// OVH-5: dual-surface authentication.
    pub auth_surfaces: Vec<String>,
    /// KS-7: supported network kinds.
    pub network_kinds: Vec<NetworkKind>,
    /// AZ-3 / OCI-5: group-level cascade delete.
    pub session_group_destroy: bool,
    /// GCP-2 / OCI-2: which ops support `async: true`.
    pub async_supported_ops: Vec<String>,
    /// CV1 item 1 / KS-6 / NM-6: which event kinds `watch_events` can
    /// emit.
    pub watch_events_kinds: Vec<String>,
    /// KS-9 / NM-1: whether capabilities were probed at runtime.
    pub runtime_probed: bool,
    /// NM-1: per-driver capability map (Nomad qemu vs firecracker).
    /// `null` for adapters without per-driver variance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_driver_capabilities: Option<BTreeMap<String, DriverCaps>>,
    /// OS-3: microversion negotiation for multi-version REST clouds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microversion: Option<MicroversionInfo>,
    /// Forward-compat: adapters MAY surface vendor-specific bits;
    /// daemons MUST ignore unknown keys.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub ext: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TtlEnforcement {
    /// Adapter cannot enforce a TTL at all.
    None,
    /// In-VM agent self-terminates.
    InVm,
    /// AH host daemon reaps based on its own timer.
    DaemonReaper,
    /// KS-3: KubeVirt namespace CronJob.
    ClusterCronjob,
    /// NM-3: Nomad periodic sysbatch job.
    NomadPeriodic,
    /// OS-2: OpenStack Heat stack with wall-clock alarm.
    HeatStack,
    /// Azure: deallocate (no compute charge but disk charges continue).
    CloudDeallocate,
    /// GCE `maxRunDuration` + `instanceTerminationAction=DELETE`.
    CloudDelete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "value", rename_all = "snake_case")]
pub enum StopPausesBilling {
    /// HC-2: stop does NOT pause billing.
    NeverMonthly,
    /// OVH-2: monthly instances do not pause; hourly pauses at next
    /// hour boundary; this value indicates hourly behaviour.
    NextHourBoundaryHourly,
    /// Hourly that genuinely never pauses (e.g. boot-volume billing).
    NeverHourly,
    /// AWS / GCE / Azure (deallocate): pause is immediate.
    YesImmediately,
    /// Adapter does not know.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IsAuthoritativeCost {
    True,
    False,
    /// OVH-3: per-resource determination — monthly authoritative,
    /// hourly not.
    PerResource,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotDisruption {
    pub snapshot_vm: bool,
    pub snapshot_volume: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageVisibility {
    Private,
    Shared,
    Community,
    Public,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InVmIdentityKind {
    /// GCP-3 / AWS-STS / Azure WIF.
    Oidc,
    /// OCI-4.
    X509Chain,
    /// HC-1 / OVH-1 / OS-1 / DO.
    SharedSecret,
    /// KS-4.
    K8sProjectedToken,
    /// NM-4.
    NomadWorkloadIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkKind {
    Default,
    Vpc,
    PodIp,
    NodePort,
    LoadBalancer,
    Multus,
    ServiceClusterIp,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DriverCaps {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_on_nodes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_plug: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MicroversionInfo {
    pub service: String,
    pub pinned: String,
    /// `(min, max)` of supported microversions.
    pub supported: (String, String),
}

impl Capabilities {
    /// A neutral set of capabilities suitable for a stub / noop adapter.
    pub fn noop() -> Self {
        Self {
            ttl_enforcement: vec![TtlEnforcement::DaemonReaper],
            stop_pauses_billing: StopPausesBilling::Unknown,
            is_authoritative_cost: IsAuthoritativeCost::False,
            cost_api_available: false,
            snapshot_disrupts_uptime: SnapshotDisruption {
                snapshot_vm: false,
                snapshot_volume: false,
            },
            snapshot_vm_destructive_only: false,
            in_place_restore: false,
            from_url: false,
            images_are_region_scoped: false,
            image_visibility_states: vec![ImageVisibility::Private],
            tag_query_max_predicates: u32::MAX,
            metadata_exposes_tags: false,
            hot_plug_disk: false,
            in_vm_identity: vec![InVmIdentityKind::SharedSecret],
            bootstrap_requires_human_consent: false,
            auth_surfaces: vec!["noop".to_string()],
            network_kinds: vec![NetworkKind::Default],
            session_group_destroy: false,
            async_supported_ops: vec![],
            watch_events_kinds: vec![],
            runtime_probed: false,
            per_driver_capabilities: None,
            microversion: None,
            ext: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_noop_roundtrip() {
        let c = Capabilities::noop();
        let s = serde_json::to_string(&c).unwrap();
        let back: Capabilities = serde_json::from_str(&s).unwrap();
        assert_eq!(c, back);
    }

    #[test]
    fn all_ttl_enforcement_values_roundtrip() {
        let all = [
            TtlEnforcement::None,
            TtlEnforcement::InVm,
            TtlEnforcement::DaemonReaper,
            TtlEnforcement::ClusterCronjob,
            TtlEnforcement::NomadPeriodic,
            TtlEnforcement::HeatStack,
            TtlEnforcement::CloudDeallocate,
            TtlEnforcement::CloudDelete,
        ];
        for v in all {
            let s = serde_json::to_string(&v).unwrap();
            let back: TtlEnforcement = serde_json::from_str(&s).unwrap();
            assert_eq!(v, back);
        }
    }

    #[test]
    fn stop_pauses_billing_tagged() {
        let v = StopPausesBilling::YesImmediately;
        let s = serde_json::to_string(&v).unwrap();
        assert_eq!(s, r#"{"value":"yes_immediately"}"#);
    }

    #[test]
    fn capabilities_with_per_driver() {
        let mut driver = BTreeMap::new();
        driver.insert(
            "qemu".into(),
            DriverCaps {
                available_on_nodes: Some(3),
                version: Some("8.2".into()),
                snapshot: Some(false),
                hot_plug: Some(false),
            },
        );
        driver.insert(
            "firecracker".into(),
            DriverCaps {
                available_on_nodes: Some(2),
                version: Some("1.7".into()),
                snapshot: Some(true),
                hot_plug: Some(false),
            },
        );
        let mut c = Capabilities::noop();
        c.per_driver_capabilities = Some(driver);
        let s = serde_json::to_string(&c).unwrap();
        let back: Capabilities = serde_json::from_str(&s).unwrap();
        assert_eq!(c, back);
    }
}
