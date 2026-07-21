// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `secrets`: a plugin without a secrets grant cannot read a named secret; a
//! grant is required and is tenant-scoped (Plugin-Framework.md §"Host
//! Capabilities" / §"Credential isolation").

mod common;

use ah_plugin_protocol::capabilities::{CallContext, CapabilityBroker, CapabilityError, TenantId};
use ah_plugin_protocol::secrets::SecretStore;
use serde_json::json;

#[test]
fn test_secret_access_denied_without_capability() {
    let tenant = TenantId::new("t1");
    let mut broker = CapabilityBroker::new();
    // github: granted the named secret. consumer: no secrets grant at all.
    broker.install_from_manifest(
        tenant.clone(),
        "github",
        &json!({ "secrets": ["github_token"] }),
    );
    broker.install_from_manifest(tenant.clone(), "consumer", &json!({ "data": ["read"] }));

    let mut store = SecretStore::new();
    store.set(tenant.clone(), "github_token", "ghp_live_value");

    // The provider that declared the secret can read it.
    let github_ctx = CallContext::new(tenant.clone(), "github");
    assert_eq!(
        store.get(&broker, &github_ctx, "github_token").unwrap(),
        Some("ghp_live_value")
    );

    // A plugin without the grant is denied — even knowing the exact name.
    let consumer_ctx = CallContext::new(tenant.clone(), "consumer");
    assert!(matches!(
        store.get(&broker, &consumer_ctx, "github_token"),
        Err(CapabilityError::NotGranted { .. })
    ));

    // A different named secret the plugin did NOT declare is also denied.
    assert!(matches!(
        store.get(&broker, &github_ctx, "gitlab_token"),
        Err(CapabilityError::NotGranted { .. })
    ));

    // Cross-tenant: the same plugin id under another tenant has no install, so the
    // secret is unreachable (structurally denied).
    let other_tenant_ctx = CallContext::new(TenantId::new("t2"), "github");
    assert!(matches!(
        store.get(&broker, &other_tenant_ctx, "github_token"),
        Err(CapabilityError::NotEnabledForTenant { .. })
    ));
}
