// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cloud-metadata default deny of the sandbox network policy, through its
//! decision function (`sandbox_net::policy`). With the default policy, a
//! connect to `169.254.169.254:80`, to `[fd00:ec2::254]:80`, and to
//! `metadata.google.internal` once it resolved is refused. An ordinary host is
//! allowed (the control). Only the host's own policy file lifts the refusal.
//!
//! `cloud_metadata_sandbox_e2e.rs` proves the same refusals through a real
//! sandbox launch.

#![cfg(target_os = "linux")]

use std::net::IpAddr;

use sandbox_net::policy::{
    CLOUD_METADATA_NETWORKS, CloudMetadataAccess, DenyReason, EgressDecision, HOST_POLICY_PATH,
    NetworkPolicy,
};

fn ip(text: &str) -> IpAddr {
    text.parse().expect("test address")
}

/// A sandboxed connect to the IPv4 instance-metadata service is refused, as an
/// address of the IPv4 link-local block.
#[test]
fn default_policy_refuses_the_ipv4_metadata_address() {
    let policy = NetworkPolicy::default();
    assert_eq!(policy, NetworkPolicy::new());
    let link_local = CLOUD_METADATA_NETWORKS[0];
    assert_eq!(link_local.to_string(), "169.254.0.0/16");
    assert_eq!(
        policy.decide("169.254.169.254:80".parse().unwrap()),
        EgressDecision::Deny(DenyReason::CloudMetadataAddress(link_local))
    );
}

/// A sandboxed connect to AWS's IPv6 instance-metadata address is refused.
#[test]
fn default_policy_refuses_the_ipv6_metadata_address() {
    match NetworkPolicy::default().decide("[fd00:ec2::254]:80".parse().unwrap()) {
        EgressDecision::Deny(DenyReason::CloudMetadataAddress(network)) => {
            assert_eq!(network.to_string(), "fd00:ec2::254/128");
        }
        other => panic!("[fd00:ec2::254]:80 must be refused as a metadata address: {other:?}"),
    }
}

/// `metadata.google.internal` is refused once resolved: by its name, whatever
/// the resolver answered.
#[test]
fn default_policy_refuses_metadata_google_internal_once_resolved() {
    let policy = NetworkPolicy::default();
    // GCP's resolver answers the name with the link-local metadata address.
    assert_eq!(
        policy.decide_resolved("metadata.google.internal", &[ip("169.254.169.254")]),
        EgressDecision::Deny(DenyReason::CloudMetadataHostname)
    );
    // An answer outside the refused blocks does not lift the refusal.
    assert_eq!(
        policy.decide_resolved("metadata.google.internal.", &[ip("192.0.2.10")]),
        EgressDecision::Deny(DenyReason::CloudMetadataHostname)
    );
}

/// The control: an ordinary host stays reachable, by address and by name.
#[test]
fn default_policy_allows_an_ordinary_host() {
    let policy = NetworkPolicy::default();
    assert_eq!(
        policy.decide("203.0.113.10:443".parse().unwrap()),
        EgressDecision::Allow
    );
    assert_eq!(
        policy.decide("[2001:db8::10]:443".parse().unwrap()),
        EgressDecision::Allow
    );
    assert_eq!(
        policy.decide_resolved("example.com", &[ip("203.0.113.10"), ip("2001:db8::10")]),
        EgressDecision::Allow
    );
}

/// The refusal is the default, and only `allow-cloud-metadata = true` in the
/// host's own policy file (`HOST_POLICY_PATH`) lifts it.
#[test]
fn only_the_host_policy_opt_out_lifts_the_refusal() {
    assert_eq!(HOST_POLICY_PATH, "/etc/agent-harbor/sandbox-network.toml");
    let opted_out = NetworkPolicy::from_host_policy("allow-cloud-metadata = true\n").unwrap();
    assert_eq!(opted_out.cloud_metadata(), CloudMetadataAccess::Allow);
    assert_eq!(
        opted_out.decide("169.254.169.254:80".parse().unwrap()),
        EgressDecision::Allow
    );

    for text in ["", "allow-cloud-metadata = false\n"] {
        let policy = NetworkPolicy::from_host_policy(text).unwrap();
        assert_eq!(policy, NetworkPolicy::default(), "{text:?}");
        assert!(
            policy.decide("169.254.169.254:80".parse().unwrap()).is_denied(),
            "{text:?}"
        );
    }
}
