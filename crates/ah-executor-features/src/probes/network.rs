// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Network capability detection.

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::time::Duration;
use std::time::Instant;

// ---------------------------------------------------------------------
// network.egress_public
// ---------------------------------------------------------------------

#[derive(Debug)]
pub struct NetworkEgressPublicProbe {
    /// URL to HEAD-request. Tests may override this with a local mock.
    url: String,
    /// Per-request timeout (separate from the outer Probe::timeout).
    request_timeout: Duration,
}

impl Default for NetworkEgressPublicProbe {
    fn default() -> Self {
        Self {
            url: "https://cloudflare.com".to_string(),
            request_timeout: Duration::from_secs(3),
        }
    }
}

impl NetworkEgressPublicProbe {
    pub fn with_url(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            request_timeout: Duration::from_secs(3),
        }
    }
}

fn tier_for_latency(latency_ms: u128) -> &'static str {
    if latency_ms <= 100 {
        "high"
    } else if latency_ms <= 500 {
        "medium"
    } else {
        "low"
    }
}

#[async_trait]
impl Probe for NetworkEgressPublicProbe {
    fn id(&self) -> &str {
        "network-egress-public"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        let client = match reqwest::Client::builder().timeout(self.request_timeout).build() {
            Ok(c) => c,
            Err(e) => return Err(anyhow::anyhow!("failed to build HTTP client: {e}")),
        };

        let start = Instant::now();
        let resp = client.head(&self.url).send().await;
        let elapsed = start.elapsed();

        match resp {
            Ok(r) if r.status().is_success() || r.status().is_redirection() => {
                let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
                attributes.insert(
                    "tier".to_string(),
                    serde_json::Value::String(tier_for_latency(elapsed.as_millis()).to_string()),
                );
                Ok(Some(FeatureDescriptor {
                    name: (*canonical::NETWORK_EGRESS_PUBLIC).clone(),
                    version: "1.0.0".to_string(),
                    attributes,
                    scope: FeatureScope::SystemWide,
                    health: FeatureHealth::Available,
                }))
            }
            // Egress failed / blocked / DNS missing: feature simply not advertised.
            _ => Ok(None),
        }
    }

    fn timeout(&self) -> Duration {
        // Give the network call a little headroom above the inner request timeout.
        self.request_timeout + Duration::from_secs(2)
    }
}

// ---------------------------------------------------------------------
// network.port_forward
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct NetworkPortForwardProbe;

#[async_trait]
impl Probe for NetworkPortForwardProbe {
    fn id(&self) -> &str {
        "network-port-forward"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        // Bind to an ephemeral port on loopback. If we can bind and
        // listen, the host can accept inbound connections (modulo
        // external firewalls — which the probe does not assess).
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
            Ok(l) => l,
            Err(_) => return Ok(None),
        };
        let _ = listener.local_addr();
        drop(listener);

        Ok(Some(FeatureDescriptor {
            name: (*canonical::NETWORK_PORT_FORWARD).clone(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_non_empty() {
        assert!(!NetworkEgressPublicProbe::default().id().is_empty());
        assert!(!NetworkPortForwardProbe::default().id().is_empty());
    }

    #[test]
    fn tier_classification() {
        assert_eq!(tier_for_latency(10), "high");
        assert_eq!(tier_for_latency(200), "medium");
        assert_eq!(tier_for_latency(1000), "low");
    }

    #[tokio::test]
    async fn port_forward_probe_succeeds_on_loopback() {
        // Binding to 127.0.0.1:0 should always succeed in test environments.
        let probe = NetworkPortForwardProbe::default();
        let result = probe.run().await.expect("port-forward probe must not error");
        assert!(result.is_some(), "loopback bind should always succeed");
    }

    #[tokio::test]
    async fn egress_probe_with_invalid_url_does_not_advertise() {
        // Pointing the probe at a non-existent host must NOT advertise the
        // feature (no host to reach). The probe must complete quickly.
        let probe = NetworkEgressPublicProbe::with_url("http://127.0.0.1:1");
        let result = probe.run().await.expect("egress probe must not error");
        assert!(
            result.is_none(),
            "egress to closed loopback port must not be advertised"
        );
    }
}
