// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `version` and `probe` ops — protocol negotiation.

use crate::PROTOCOL_VERSION;
use crate::auth::Auth;
use crate::capabilities::Capabilities;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

impl Default for VersionRequest {
    fn default() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionResponse {
    pub protocol_version: u32,
    pub adapter_name: String,
    pub adapter_version: String,
    pub supported_protocol_versions: Vec<u32>,
}

/// `probe` performs read-only cloud-side calls (or local inspection)
/// to populate runtime capabilities (KS-9, NM-1, OS-3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    /// OS-3: optionally pin a target microversion to widen
    /// compatibility against older deployments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_microversion: Option<String>,
}

impl Default for ProbeRequest {
    fn default() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: None,
            auth: None,
            target_microversion: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeResponse {
    pub protocol_version: u32,
    pub capabilities: Capabilities,
    /// What auth shapes the adapter knows how to consume (§6).
    pub accepted_auth_kinds: Vec<String>,
}

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_request_roundtrip() {
        let r = VersionRequest::default();
        let s = serde_json::to_string(&r).unwrap();
        let back: VersionRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn version_response_roundtrip() {
        let r = VersionResponse {
            protocol_version: 1,
            adapter_name: "ah-cloud-noop".into(),
            adapter_version: "0.1.0".into(),
            supported_protocol_versions: vec![1],
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: VersionResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn probe_request_with_target_microversion() {
        let r = ProbeRequest {
            target_microversion: Some("2.96".into()),
            ..ProbeRequest::default()
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: ProbeRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }
}
