// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The HTTP agent the board reaches its hub with (`specs/Voice-Apps.md` §
//! "Pairing and signed requests", "The hub's certificate"): TLS exactly as the
//! hub link says ([`ah_voice_endpoint::hub_tls`]), with the ring provider, and
//! no redirects, so every request goes to the hub the link names.

use std::sync::Arc;
use std::time::Duration;

use ah_voice_endpoint::hub_link::HubTrust;

/// An agent for a hub recognised as `trust` says.
pub fn agent_builder(trust: &HubTrust) -> ureq::AgentBuilder {
    let builder = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).redirects(0);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    match ah_voice_endpoint::hub_tls::client_config(trust, provider) {
        Some(config) => builder.tls_config(config),
        None => builder,
    }
}
