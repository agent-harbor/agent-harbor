// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X4 — Services & Composition verification tests.
//!
//! These exercise the host-brokered service layer end to end at the protocol/data
//! layer (headless, fast), reusing the X2 [`CapabilityBroker`] + [`SecretStore`]
//! seam:
//!
//! - `test_consumer_bound_to_registered_providers` — a cardinality-`many` consumer
//!   receives a registry handle enumerating ALL registered providers; adding a
//!   second provider makes it appear with no consumer change.
//! - `test_cross_plugin_call_is_brokered_and_scoped` — a call routes through the
//!   host, is capability-checked + rate-limited, and never occurs peer-to-peer
//!   (proven via the host's audit log; a rate-limit breach is rejected).
//! - `test_consumer_cannot_access_provider_secret` — the consumer obtains
//!   normalized data via the broker but has NO access to the provider's credential.

use ah_plugin_protocol::capabilities::{CallContext, CapabilityBroker, CapabilityError, TenantId};
use ah_plugin_protocol::secrets::SecretStore;
use ah_plugin_protocol::services::{
    CallOutcome, Cardinality, ProvideDeclaration, ProviderContext, ProviderHandler, RateLimit,
    RepoRef, ServiceError, ServiceHost, ServiceInterface, SupportsRepo, parse_consumes,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// The shared normalized-data handler both forge providers use. It reads the
/// provider's OWN secret (proving the provider holds it) but returns only counts —
/// the token never appears in the result handed to the consumer.
fn forge_handler() -> ProviderHandler {
    Arc::new(|pctx: &ProviderContext<'_>, method: &str, _args: &Value| {
        // The provider legitimately reads its own credential via the X2 seam.
        let token = pctx
            .secrets
            .get(pctx.caps, pctx.provider, "forge_token")
            .map_err(|e| ServiceError::ProviderError {
                provider: pctx.provider.plugin.clone(),
                method: method.to_string(),
                message: e.to_string(),
            })?
            .unwrap_or_default();
        // Normalized data only; the secret is used internally, never returned.
        Ok(json!({
            "provider": pctx.provider.plugin,
            "openPrs": 3,
            "authenticated": !token.is_empty(),
        }))
    })
}

/// Install the capability broker with a consumer + one provider, all under one
/// tenant, and build a `ServiceHost` over clones so the test keeps the originals
/// for direct credential-isolation assertions.
fn tenant() -> TenantId {
    TenantId::new("t1")
}

#[test]
fn test_consumer_bound_to_registered_providers() {
    let t = tenant();
    let mut caps = CapabilityBroker::new();
    // The consumer declares `consumes`; providers own their own capabilities.
    caps.install_from_manifest(t.clone(), "repo-stats", &json!({ "data": ["read"] }));
    caps.install_from_manifest(
        t.clone(),
        "github",
        &json!({ "secrets": ["forge_token"], "network": ["api.github.com"] }),
    );
    caps.install_from_manifest(
        t.clone(),
        "gitlab",
        &json!({ "secrets": ["forge_token"], "network": ["gitlab.com"] }),
    );

    let secrets = SecretStore::new();
    let mut host = ServiceHost::new(caps, secrets);

    // The consumer's manifest `consumes` entry (cardinality "many").
    let consumes = parse_consumes(&json!({
        "consumes": [
            { "interface": "forge.provider", "version": "^1", "cardinality": "many" }
        ]
    }));
    assert_eq!(consumes.len(), 1);
    assert_eq!(consumes[0].cardinality, Cardinality::Many);
    host.bind_consumer(
        CallContext::new(t.clone(), "repo-stats"),
        consumes[0].clone(),
    );

    // Register ONE provider first.
    host.register_provider(
        CallContext::new(t.clone(), "github"),
        ProvideDeclaration {
            interface: ServiceInterface::parse("forge.provider@1.0").unwrap(),
            impl_name: "GithubForge".into(),
        },
        forge_handler(),
        None,
    );

    let consumer = CallContext::new(t.clone(), "repo-stats");
    let handle = host
        .resolve(&consumer, "forge.provider")
        .expect("consumer resolves to a handle");
    assert_eq!(handle.cardinality(), Cardinality::Many);

    let with_one = handle.providers();
    assert_eq!(
        with_one.len(),
        1,
        "one provider registered → one in the handle"
    );
    assert_eq!(with_one[0].plugin, "github");
    assert_eq!(with_one[0].impl_name, "GithubForge");

    // Add a SECOND provider — with NO change to the consumer or its binding.
    host.register_provider(
        CallContext::new(t.clone(), "gitlab"),
        ProvideDeclaration {
            interface: ServiceInterface::parse("forge.provider@1.2").unwrap(),
            impl_name: "GitlabForge".into(),
        },
        forge_handler(),
        Some(Arc::new(|repo: &RepoRef| repo.provider == "gitlab") as SupportsRepo),
    );

    // The registry handle (re-resolved to drop the borrow, but the SAME consumer
    // and SAME binding) now enumerates BOTH providers — the aggregator did not
    // change to gain the second forge.
    let handle = host.resolve(&consumer, "forge.provider").unwrap();
    let with_two = handle.providers();
    let ids: Vec<&str> = with_two.iter().map(|p| p.plugin.as_str()).collect();
    assert_eq!(
        ids,
        vec!["github", "gitlab"],
        "second provider appears with no consumer change"
    );

    // Negotiated versions are per-pair: `^1` accepts each provider's minor.
    let gitlab = with_two.iter().find(|p| p.plugin == "gitlab").unwrap();
    assert_eq!(gitlab.interface.as_string(), "forge.provider@1.2");

    // Runtime detection — `forges.detect(repo) → [provider…]`. gitlab declared a
    // supportsRepo predicate; github (None) supports every repo.
    let gitlab_repo = RepoRef::new("gitlab", "acme", "core");
    let detected: Vec<String> =
        handle.detect(&gitlab_repo).iter().map(|p| p.plugin.clone()).collect();
    // github matches (no predicate ⇒ supports all); gitlab matches its own repo.
    assert!(detected.contains(&"github".to_string()));
    assert!(detected.contains(&"gitlab".to_string()));
    let gh_repo = RepoRef::new("github", "acme", "core");
    let detected_gh: Vec<String> = host
        .resolve(&consumer, "forge.provider")
        .unwrap()
        .detect(&gh_repo)
        .iter()
        .map(|p| p.plugin.clone())
        .collect();
    // gitlab's predicate rejects a github repo; github still matches.
    assert!(detected_gh.contains(&"github".to_string()));
    assert!(!detected_gh.contains(&"gitlab".to_string()));
}

#[test]
fn test_cross_plugin_call_is_brokered_and_scoped() {
    let t = tenant();
    let mut caps = CapabilityBroker::new();
    caps.install_from_manifest(t.clone(), "repo-stats", &json!({ "data": ["read"] }));
    caps.install_from_manifest(t.clone(), "not-a-consumer", &json!({ "data": ["read"] }));
    caps.install_from_manifest(t.clone(), "github", &json!({ "secrets": ["forge_token"] }));

    let mut secrets = SecretStore::new();
    secrets.set(t.clone(), "forge_token", "ghp_live_value");
    let mut host = ServiceHost::new(caps, secrets);

    host.bind_consumer(
        CallContext::new(t.clone(), "repo-stats"),
        parse_consumes(&json!({
            "consumes": [{ "interface": "forge.provider", "version": "^1", "cardinality": "many" }]
        }))[0]
            .clone(),
    );
    host.register_provider(
        CallContext::new(t.clone(), "github"),
        ProvideDeclaration {
            interface: ServiceInterface::parse("forge.provider@1.0").unwrap(),
            impl_name: "GithubForge".into(),
        },
        forge_handler(),
        None,
    );
    // Rate limit: at most 2 calls per 60s window for this consumer/interface.
    host.set_rate_limit(
        t.clone(),
        "repo-stats",
        "forge.provider",
        RateLimit {
            max_calls: 2,
            window_secs: 60,
        },
    );

    let consumer = CallContext::new(t.clone(), "repo-stats");
    let handle = host.resolve(&consumer, "forge.provider").unwrap();
    let args = json!({ "repo": "acme/core" });

    // Two calls in-window succeed and return normalized data via the broker.
    let r1 = handle.invoke("github", "listOpenPRs", &args, 100).expect("first brokered call");
    assert_eq!(r1["openPrs"], json!(3));
    let r2 = handle
        .invoke("github", "listOpenPRs", &args, 110)
        .expect("second brokered call");
    assert_eq!(r2["authenticated"], json!(true));

    // The third call in the SAME window breaches the rate limit and is REJECTED.
    let breach = handle.invoke("github", "listOpenPRs", &args, 120);
    assert!(
        matches!(breach, Err(ServiceError::RateLimited { .. })),
        "3rd call rate-limited: {breach:?}"
    );

    // After the window rolls over, calls flow again (the limit is a real window).
    let r4 = handle
        .invoke("github", "listOpenPRs", &args, 200)
        .expect("call after window reset");
    assert_eq!(r4["openPrs"], json!(3));

    // PROOF OF BROKERING: every call is recorded as a host-mediated hop
    // consumer → [host] → provider. There is no ProviderRef/handle API that
    // returns the provider's callable, so a delivered result can ONLY have come
    // through the broker's audit-logged path.
    let log = host.call_log();
    let delivered: Vec<&_> = log.iter().filter(|c| c.outcome == CallOutcome::Delivered).collect();
    assert_eq!(
        delivered.len(),
        3,
        "3 successful calls, each a logged brokered hop"
    );
    for c in &delivered {
        assert_eq!(c.consumer, "repo-stats");
        assert_eq!(c.provider, "github");
        assert_ne!(
            c.consumer, c.provider,
            "consumer and provider differ — not a self/peer call"
        );
        assert_eq!(c.interface, "forge.provider@1.0");
        assert_eq!(c.method, "listOpenPRs");
    }
    assert!(
        log.iter().any(|c| c.outcome == CallOutcome::RateLimited),
        "the rejected call is logged as a rate-limit denial at the boundary"
    );

    // SCOPING: a plugin that did NOT declare consuming the interface is refused at
    // the boundary (capability check), even though the provider exists.
    let intruder = CallContext::new(t.clone(), "not-a-consumer");
    let denied = host.invoke(&intruder, "github", "listOpenPRs", &args, 300);
    assert!(
        matches!(denied, Err(ServiceError::NotConsumed { .. })),
        "non-consumer refused: {denied:?}"
    );

    // SCOPING: a consumer of another tenant (structurally not installed) cannot
    // resolve a handle nor invoke — X2 tenant isolation carries over.
    let cross = CallContext::new(TenantId::new("t2"), "repo-stats");
    assert!(
        host.resolve(&cross, "forge.provider").is_none(),
        "cross-tenant consumer gets no handle"
    );
    let cross_call = host.invoke(&cross, "github", "listOpenPRs", &args, 300);
    assert!(
        matches!(cross_call, Err(ServiceError::ConsumerNotEnabled { .. })),
        "cross-tenant call denied: {cross_call:?}"
    );
}

#[test]
fn test_consumer_cannot_access_provider_secret() {
    let t = tenant();
    let mut caps = CapabilityBroker::new();
    // The consumer has NO secrets grant; the provider owns `forge_token`.
    caps.install_from_manifest(t.clone(), "repo-stats", &json!({ "data": ["read"] }));
    caps.install_from_manifest(t.clone(), "github", &json!({ "secrets": ["forge_token"] }));

    let mut secrets = SecretStore::new();
    secrets.set(t.clone(), "forge_token", "ghp_super_secret_value");

    // Build the host over CLONES so the test keeps the originals to prove the
    // consumer cannot reach the credential directly.
    let mut host = ServiceHost::new(caps.clone(), secrets.clone());
    host.bind_consumer(
        CallContext::new(t.clone(), "repo-stats"),
        parse_consumes(&json!({
            "consumes": [{ "interface": "forge.provider", "version": "^1", "cardinality": "many" }]
        }))[0]
            .clone(),
    );
    host.register_provider(
        CallContext::new(t.clone(), "github"),
        ProvideDeclaration {
            interface: ServiceInterface::parse("forge.provider@1.0").unwrap(),
            impl_name: "GithubForge".into(),
        },
        forge_handler(),
        None,
    );

    let consumer_ctx = CallContext::new(t.clone(), "repo-stats");
    let handle = host.resolve(&consumer_ctx, "forge.provider").unwrap();

    // The consumer obtains normalized data through the broker...
    let value = handle.invoke("github", "listOpenPRs", &json!({}), 1).expect("brokered call");
    assert_eq!(value["openPrs"], json!(3));
    // ...and the provider proves it DID hold the secret (authenticated the call)...
    assert_eq!(value["authenticated"], json!(true));
    // ...yet the secret VALUE never appears anywhere in the data handed back.
    let serialized = serde_json::to_string(&value).unwrap();
    assert!(
        !serialized.contains("ghp_super_secret_value"),
        "the provider's credential must never leak into the consumer's result: {serialized}"
    );

    // The credential-ownership property, proven directly against the X2 seam: the
    // consumer, lacking the grant, cannot read the provider's secret even by its
    // exact name — the broker denies it at the capability boundary.
    let denied = secrets.get(&caps, &consumer_ctx, "forge_token");
    assert!(
        matches!(denied, Err(CapabilityError::NotGranted { .. })),
        "consumer must not reach the provider's secret: {denied:?}"
    );

    // Sanity: the provider itself CAN read it (it owns it).
    let provider_ctx = CallContext::new(t.clone(), "github");
    assert_eq!(
        secrets.get(&caps, &provider_ctx, "forge_token").unwrap(),
        Some("ghp_super_secret_value")
    );
}
