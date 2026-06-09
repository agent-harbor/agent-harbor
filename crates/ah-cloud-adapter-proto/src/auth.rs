// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `Auth` — the three canonical credential shapes (§6).
//!
//! - `oidc`         — GCP-3 / AWS-STS / Azure WIF / k8s OIDC
//! - `x509_chain`   — OCI-4 instance principal
//! - `shared_secret`— Hetzner / OVH / OpenStack / DO / KubeVirt / Nomad

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Auth {
    Oidc {
        provider: OidcProvider,
        token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audience: Option<String>,
    },
    X509Chain {
        chain_pem: String,
        key_pem: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_pem: Option<String>,
    },
    SharedSecret {
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OidcProvider {
    AwsSts,
    GcpWif,
    AzureWif,
    K8sOidc,
    Generic,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oidc_roundtrip() {
        let a = Auth::Oidc {
            provider: OidcProvider::GcpWif,
            token: "eyJ…".into(),
            audience: Some("https://daemon.example".into()),
        };
        let s = serde_json::to_string(&a).unwrap();
        assert!(s.contains("\"kind\":\"oidc\""));
        assert!(s.contains("\"provider\":\"gcp-wif\""));
        let back: Auth = serde_json::from_str(&s).unwrap();
        assert_eq!(a, back);
    }

    #[test]
    fn x509_roundtrip() {
        let a = Auth::X509Chain {
            chain_pem: "-----BEGIN CERTIFICATE-----\n…".into(),
            key_pem: "-----BEGIN PRIVATE KEY-----\n…".into(),
            ca_pem: None,
        };
        let s = serde_json::to_string(&a).unwrap();
        let back: Auth = serde_json::from_str(&s).unwrap();
        assert_eq!(a, back);
    }

    #[test]
    fn shared_secret_roundtrip() {
        let a = Auth::SharedSecret {
            value: "hcloud_pat_…".into(),
            account: Some("project-42".into()),
            region: Some("nbg1".into()),
        };
        let s = serde_json::to_string(&a).unwrap();
        let back: Auth = serde_json::from_str(&s).unwrap();
        assert_eq!(a, back);
    }

    #[test]
    fn unknown_kind_is_rejected() {
        let s = r#"{"kind":"magic","value":"x"}"#;
        let r: Result<Auth, _> = serde_json::from_str(s);
        assert!(r.is_err());
    }
}
