// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/extensions?category=saas-connector` and
//! `?category=department-preset` (Department SaaS Connectors M6) over a real
//! REST server, read through the real `ah-rest-client`.
//!
//! No mocks of the unit under test: a real server (the `MockServerDependencies`
//! fixture only supplies the in-process database and local-mode wiring, as in
//! every sibling REST test) answering from the REAL embedded `ah-lib`
//! Extensions, compared with the manifests `--with` resolves.

use std::time::Duration;

use ah_extensions::builtin::BuiltinCatalog;
use ah_rest_api_contract::org::ExtensionCatalogSource;
use ah_rest_api_contract::{ConnectorCatalogResponse, ConnectorDeclaredCredentialNode};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::{Client, StatusCode};

async fn spawn_server() -> (String, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while client.get(format!("{base}/api/v1/healthz")).send().await.is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base, handle)
}

fn names(catalog: &ConnectorCatalogResponse) -> Vec<&str> {
    catalog.extensions.iter().map(|e| e.name.as_str()).collect()
}

/// Every built-in connector is listed with its manifest's policy, department,
/// egress hosts and tiers; the access mode is the `--mode` argument, fixed or
/// selectable through `access_mode`; nothing from another category appears.
#[tokio::test]
async fn test_list_extensions_by_saas_connector_category_serves_the_builtin_connectors() {
    let (base, handle) = spawn_server().await;
    let client = RestClient::from_url(&base, AuthConfig::default()).expect("client");
    let catalog = client.list_saas_connectors().await.expect("connector catalog");
    assert!(
        catalog.problems.is_empty(),
        "problems: {:?}",
        catalog.problems
    );

    let listed = names(&catalog);
    let embedded = BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
    for expected in [
        "cms-social-publisher",
        "docusign-pandadoc-legal",
        "google-analytics-search-console",
        "google-workspace-docs",
        "hubspot-crm",
        "mercury-brex-treasury",
        "notion-knowledge",
        "quickbooks-accounting",
        "salesforce-crm",
        "stripe-finance",
        "xero-accounting",
    ] {
        assert!(
            listed.contains(&expected),
            "{expected} missing from {listed:?}"
        );
    }
    let mut sorted = listed.clone();
    sorted.sort_unstable();
    assert_eq!(listed, sorted, "connectors are sorted by name");

    for entry in &catalog.extensions {
        assert!(
            entry.categories.iter().any(|c| c == "saas-connector"),
            "{}: {:?}",
            entry.name,
            entry.categories
        );
        assert!(
            entry.connector_policy.is_some(),
            "{} has no policy",
            entry.name
        );
        // The wire policy is the built-in manifest's own.
        if entry.source == ExtensionCatalogSource::BuiltIn {
            let manifest = &embedded.get(&entry.name).expect("built-in").manifest;
            let policy = manifest.connector_policy.as_ref().expect("policy");
            let wire = entry.connector_policy.as_ref().expect("policy");
            assert_eq!(wire.department, policy.department, "{}", entry.name);
            assert_eq!(
                wire.allowed_egress_hosts, policy.allowed_egress_hosts,
                "{}",
                entry.name
            );
            assert_eq!(
                wire.read_only_tools,
                policy.read_only_tool_names().collect::<Vec<_>>(),
                "{}",
                entry.name
            );
            assert_eq!(
                wire.forbidden_tools, policy.forbidden_tools,
                "{}",
                entry.name
            );
            assert_eq!(
                wire.shield_patterns, policy.shield_patterns,
                "{}",
                entry.name
            );
            let gated: Vec<(&str, &str)> = wire
                .write_gated_tools
                .iter()
                .map(|t| (t.tool.as_str(), t.approval_category.as_str()))
                .collect();
            let expected: Vec<(&str, &str)> = policy
                .write_gated_tools
                .iter()
                .map(|t| (t.tool.as_str(), t.approval_category().expect("registered")))
                .collect();
            assert_eq!(gated, expected, "{}", entry.name);
            assert_eq!(entry.version, manifest.version);
            // The declared credentials, session and executor, as written,
            // each with the command the `ah workspace init --with` hint
            // prints (the same `Credential::add_command`).
            for (wire, declared) in [
                (&entry.credentials, &manifest.credentials),
                (&entry.executor_credentials, &manifest.executor_credentials),
            ] {
                let expected: Vec<ConnectorDeclaredCredentialNode> = declared
                    .iter()
                    .map(|c| ConnectorDeclaredCredentialNode {
                        name: c.name.clone(),
                        service: c.service.clone(),
                        kind: c.kind.as_str().to_string(),
                        scopes: c.scopes.clone(),
                        add_command: c.add_command(),
                    })
                    .collect();
                assert_eq!(wire, &expected, "{}", entry.name);
            }
        }
    }

    let stripe = catalog
        .extensions
        .iter()
        .find(|e| e.name == "stripe-finance")
        .expect("stripe-finance");
    let stripe_policy = stripe.connector_policy.as_ref().expect("policy");
    assert_eq!(stripe_policy.department, "finance");
    let refund = stripe_policy
        .write_gated_tools
        .iter()
        .find(|t| t.tool == "stripe.refunds.create")
        .expect("refund rule");
    assert_eq!(refund.approval_category, "spend.approve");
    assert_eq!(refund.amount_field.as_deref(), Some("$.amount_usd"));
    let stripe_mode = stripe.access_mode.as_ref().expect("stripe mode");
    assert_eq!(stripe_mode.option.as_deref(), Some("access_mode"));
    assert_eq!(stripe_mode.default.as_deref(), Some("write-gated"));
    assert_eq!(stripe_mode.values, ["read-only", "write-gated"]);

    assert_eq!(stripe.credentials[0].name, "stripe-restricted-key");
    assert_eq!(
        stripe.executor_credentials[0].add_command,
        "ah credentials add --service stripe --credential stripe-write-key --kind api_key"
    );

    // QuickBooks (operator option 4) declares no session credential: its one
    // sign-in is the executor's, which the catalog still lists, so the
    // Configure Credentials wizard has something to set up.
    let quickbooks = catalog
        .extensions
        .iter()
        .find(|e| e.name == "quickbooks-accounting")
        .expect("quickbooks-accounting");
    assert!(quickbooks.credentials.is_empty());
    assert_eq!(quickbooks.executor_credentials.len(), 1);
    let qbo = &quickbooks.executor_credentials[0];
    assert_eq!(qbo.name, "qbo-write-oauth");
    assert_eq!(qbo.service.as_deref(), Some("quickbooks"));
    assert_eq!(qbo.kind, "oauth_subscription");
    assert_eq!(
        qbo.add_command,
        "ah credentials add --service quickbooks --credential qbo-write-oauth --kind \
         oauth_subscription --client-id <ID>"
    );

    let legal = catalog
        .extensions
        .iter()
        .find(|e| e.name == "docusign-pandadoc-legal")
        .expect("docusign-pandadoc-legal");
    let legal_policy = legal.connector_policy.as_ref().expect("policy");
    assert_eq!(legal_policy.department, "legal");
    // The PandaDoc writes (M6 S2) and the DocuSign writes (M6 S3a) route to
    // `legal.approve`.
    let legal_writes: Vec<(&str, &str)> = legal_policy
        .write_gated_tools
        .iter()
        .map(|t| (t.tool.as_str(), t.approval_category.as_str()))
        .collect();
    assert_eq!(
        legal_writes,
        [
            ("pandadoc.documents.create_from_template", "legal.approve"),
            ("pandadoc.documents.send", "legal.approve"),
            ("docusign.envelopes.create_draft", "legal.approve"),
            ("docusign.envelopes.send", "legal.approve"),
        ]
    );
    assert_eq!(
        legal_policy.allowed_egress_hosts,
        ["api.pandadoc.com", "account.docusign.com"]
    );
    let legal_mode = legal.access_mode.as_ref().expect("legal mode");
    assert_eq!(legal_mode.option.as_deref(), Some("access_mode"));
    assert_eq!(legal_mode.default.as_deref(), Some("write-gated"));
    assert_eq!(legal_mode.values, ["read-only", "write-gated"]);
    let legal_executor: Vec<&str> =
        legal.executor_credentials.iter().map(|c| c.name.as_str()).collect();
    // `docusign-write-oauth` arrives with M6 S3b, not with the DocuSign
    // writes of S3a.
    assert_eq!(legal_executor, ["pandadoc-write-oauth"]);

    // A connector with no write tier yet has a fixed mode.
    let docs = catalog
        .extensions
        .iter()
        .find(|e| e.name == "google-workspace-docs")
        .expect("google-workspace-docs");
    assert!(docs.connector_policy.as_ref().expect("policy").write_gated_tools.is_empty());
    let docs_mode = docs.access_mode.as_ref().expect("docs mode");
    assert_eq!(docs_mode.option, None, "its mode is fixed");
    assert_eq!(docs_mode.default.as_deref(), Some("read-only"));
    assert_eq!(docs_mode.values, ["read-only"]);

    // Templates and presets are other categories.
    for other in ["solo-full-company", "legal-suite"] {
        assert!(!listed.contains(&other), "{other} is not a connector");
    }
    handle.abort();
}

/// The presets are listed with their members and no policy or access mode.
#[tokio::test]
async fn test_list_extensions_by_department_preset_category_serves_the_legal_suite() {
    let (base, handle) = spawn_server().await;
    let client = RestClient::from_url(&base, AuthConfig::default()).expect("client");
    let catalog = client.list_department_presets().await.expect("preset catalog");
    assert!(
        catalog.problems.is_empty(),
        "problems: {:?}",
        catalog.problems
    );
    let suite = catalog
        .extensions
        .iter()
        .find(|e| e.name == "legal-suite")
        .expect("legal-suite");
    assert_eq!(
        suite.depends_on,
        [
            "docusign-pandadoc-legal",
            "google-workspace-docs",
            "notion-knowledge"
        ]
    );
    assert_eq!(suite.categories, ["department-preset"]);
    for entry in &catalog.extensions {
        assert!(entry.connector_policy.is_none(), "{}", entry.name);
        assert!(entry.access_mode.is_none(), "{}", entry.name);
        assert!(
            entry.credentials.is_empty() && entry.executor_credentials.is_empty(),
            "{}: a preset's credentials are its members'",
            entry.name
        );
    }
    assert!(
        !names(&catalog).contains(&"stripe-finance"),
        "a connector is not a preset"
    );
    handle.abort();
}

/// The template category still answers its own document, and an unserved
/// category is still `400` (an empty list would read as "none").
#[tokio::test]
async fn test_list_extensions_keeps_the_template_shape_and_refuses_other_categories() {
    let (base, handle) = spawn_server().await;
    let client = Client::new();
    let templates: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/extensions?category=workspace-template"
        ))
        .send()
        .await
        .expect("request")
        .json()
        .await
        .expect("json");
    let first = &templates["extensions"][0];
    assert!(
        first.get("autonomyMode").is_some() && first.get("connectorPolicy").is_none(),
        "{first}"
    );
    for url in [
        format!("{base}/api/v1/extensions?category=practice"),
        format!("{base}/api/v1/extensions?category=SAAS-CONNECTOR"),
    ] {
        let response = client.get(&url).send().await.expect("request");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{url}");
    }
    handle.abort();
}
