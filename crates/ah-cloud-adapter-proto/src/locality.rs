// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `Locality` — the cross-cloud locality bundle (§7).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Locality {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// GCP-4: zonal scoping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// OS-4 / AWS: availability zone (distinct from `zone` because
    /// GCE zones and OpenStack AZs do not map 1:1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability_zone: Option<String>,
    /// GCP-4: network self-link / ARN / VPC id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_uri: Option<String>,
    /// GCP-4: subnet self-link / subnet id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnet_uri: Option<String>,
    /// OCI-5: compartment OCID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compartment_id: Option<String>,
    /// AZ-3: Azure resource group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_group: Option<String>,
    /// GCP / OpenStack project id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// KubeVirt / Nomad namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// KubeVirt / Nomad cluster name (for multi-cluster adapters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locality_roundtrip_full() {
        let l = Locality {
            region: Some("eu-west-1".into()),
            zone: Some("eu-west-1a".into()),
            availability_zone: Some("eu-west-1a".into()),
            network_uri: Some("projects/p/global/networks/default".into()),
            subnet_uri: Some("projects/p/regions/eu-west-1/subnetworks/s".into()),
            compartment_id: Some("ocid1.compartment.oc1..…".into()),
            resource_group: Some("ah-session-42".into()),
            project_id: Some("project-42".into()),
            namespace: Some("ah".into()),
            cluster: Some("prod-eu-1".into()),
        };
        let s = serde_json::to_string(&l).unwrap();
        let back: Locality = serde_json::from_str(&s).unwrap();
        assert_eq!(l, back);
    }

    #[test]
    fn locality_roundtrip_empty() {
        let l = Locality::default();
        let s = serde_json::to_string(&l).unwrap();
        assert_eq!(s, "{}");
        let back: Locality = serde_json::from_str(&s).unwrap();
        assert_eq!(l, back);
    }
}
