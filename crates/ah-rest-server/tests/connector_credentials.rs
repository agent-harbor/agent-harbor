// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/extensions/{name}/credential-status` (Department SaaS
//! Connectors M6, operator decision R) over a real REST server, read through
//! the real `ah-rest-client` and as raw response bytes.
//!
//! No mocks of the unit under test: a real server (the
//! `MockServerDependencies` fixture only supplies the in-process database and
//! local-mode wiring, as in every sibling REST test) reading a REAL vault in a
//! temporary directory, created with a passphrase and holding service
//! credentials sealed with known secrets in the payload shape `ah credentials
//! add --service` writes, against the REAL embedded built-in connector
//! manifests. The multi-tenant case authenticates with a JWT minted locally
//! against the server's own test secret, as the sibling multi-tenant tests do.

use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{
    CredentialVaultState, DeclaredCredentialState, ExtensionCredentialStatusResponse,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::service_credential_status::{
    SharedServiceCredentialFacts, VaultServiceCredentialFacts,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use reqwest::{Client, StatusCode};

const PASS: &str = "correct horse battery staple";

/// Every secret value sealed below. None may appear in any response.
const SECRETS: [&str; 4] = [
    "ya29.ACCESS-TOKEN-7f3c",
    "1//REFRESH-TOKEN-91ab",
    "GOCSPX-CLIENT-SECRET-55d2",
    "rk_live_STATIC-KEY-0e4d",
];

async fn spawn_server(
    facts: Option<SharedServiceCredentialFacts>,
) -> (String, tokio::task::JoinHandle<()>) {
    spawn_server_with(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        service_credential_facts: facts,
        ..Default::default()
    })
    .await
}

async fn spawn_server_with(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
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

/// A vault created with [`PASS`] holding the Google Workspace OAuth bundle
/// (expired, with a refresh token and a confidential client) and the Stripe
/// restricted key, each carrying secrets from [`SECRETS`].
fn sealed_vault() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = ah_vault::Vault::open(dir.path());
    vault.create(PASS).expect("create the vault");
    let payloads = [
        serde_json::json!({
            "name": "google-workspace-oauth",
            "service": "google-workspace",
            "kind": "oauth_subscription",
            "secret": SECRETS[0],
            "oauth": {
                "schema": "ah.service_credential.oauth.v1",
                "refresh_token": SECRETS[1],
                "expires_at": 1_000,
                "allowed_egress_hosts": ["www.googleapis.com", "docs.googleapis.com", "oauth2.googleapis.com"],
                "token_url": "https://oauth2.googleapis.com/token",
                "client_id": "1234.apps.googleusercontent.com",
                "client_secret": SECRETS[2],
                "client_auth": "body",
                "scopes": ["https://www.googleapis.com/auth/drive.readonly"],
                "realm_id": null
            }
        }),
        serde_json::json!({
            "name": "stripe-restricted-key",
            "service": "stripe",
            "kind": "api_key",
            "secret": SECRETS[3],
            "allowed_egress_hosts": ["api.stripe.com"]
        }),
    ];
    for payload in payloads {
        vault
            .seal_service_credential(
                payload["name"].as_str().expect("name"),
                payload["service"].as_str().expect("service"),
                &serde_json::to_vec(&payload).expect("json"),
            )
            .expect("seal");
    }
    vault.lock();
    dir
}

fn reader(dir: &std::path::Path, passphrase: &str) -> SharedServiceCredentialFacts {
    Arc::new(VaultServiceCredentialFacts::new(
        dir.to_path_buf(),
        Some(passphrase.to_string()),
    ))
}

/// The raw body of a credential status, asserted free of every sealed secret.
async fn raw_status(base: &str, name: &str) -> (StatusCode, String) {
    let response = Client::new()
        .get(format!("{base}/api/v1/extensions/{name}/credential-status"))
        .send()
        .await
        .expect("request");
    let status = response.status();
    let body = response.text().await.expect("body");
    for secret in SECRETS {
        assert!(
            !body.contains(secret),
            "{name}: the response carries a sealed secret: {body}"
        );
    }
    (status, body)
}

/// Sealed credentials are reported with their OAuth expiry and intersected
/// hosts, and no sealed secret, token or client secret appears in any body.
#[tokio::test]
async fn test_credential_status_reports_sealed_credentials_without_any_secret() {
    let vault = sealed_vault();
    let (base, handle) = spawn_server(Some(reader(vault.path(), PASS))).await;

    for name in [
        "google-workspace-docs",
        "stripe-finance",
        "notion-knowledge",
        "legal-suite",
    ] {
        let (status, _) = raw_status(&base, name).await;
        assert_eq!(status, StatusCode::OK, "{name}");
    }

    let client = RestClient::from_url(&base, AuthConfig::default()).expect("client");
    let google: ExtensionCredentialStatusResponse = client
        .extension_credential_status("google-workspace-docs")
        .await
        .expect("status");
    assert_eq!(google.vault, CredentialVaultState::Readable);
    let oauth = &google.credentials[0];
    assert_eq!(oauth.name, "google-workspace-oauth");
    assert_eq!(oauth.kind, "oauth_subscription");
    assert_eq!(oauth.state, DeclaredCredentialState::Sealed);
    assert_eq!(oauth.service.as_deref(), Some("google-workspace"));
    let facts = oauth.oauth.as_ref().expect("oauth facts");
    assert_eq!(facts.expires_at, Some(1_000));
    assert!(facts.expired, "expired in 1970");
    assert!(facts.refresh_token_stored);
    assert_eq!(
        oauth.intersected_hosts.as_deref(),
        Some(
            &[
                "www.googleapis.com".to_string(),
                "docs.googleapis.com".to_string()
            ][..]
        ),
        "the token host is sealed but not in the manifest, and sheets is in the manifest but \
         not sealed: neither is released to"
    );

    let stripe = client.extension_credential_status("stripe-finance").await.expect("status");
    assert_eq!(stripe.credentials[0].state, DeclaredCredentialState::Sealed);
    assert!(stripe.credentials[0].oauth.is_none());
    assert_eq!(
        stripe.credentials[0].intersected_hosts.as_deref(),
        Some(&["api.stripe.com".to_string()][..])
    );

    let notion = client.extension_credential_status("notion-knowledge").await.expect("status");
    assert!(!notion.credentials.is_empty());
    assert!(
        notion.credentials.iter().all(|c| c.state == DeclaredCredentialState::Missing
            && c.service.is_none()
            && c.intersected_hosts.is_none()),
        "{notion:?}"
    );

    let preset = client.extension_credential_status("legal-suite").await.expect("status");
    assert!(
        preset.credentials.is_empty(),
        "a preset declares no credential"
    );
    handle.abort();
}

/// A vault the daemon cannot unlock leaves every credential unknown, with the
/// reason; an unknown Extension is 404, a malformed name 400, and a server
/// with no device vault 404.
#[tokio::test]
async fn test_credential_status_refusals_and_a_locked_vault() {
    let vault = sealed_vault();
    let (base, handle) = spawn_server(Some(reader(vault.path(), "not the passphrase"))).await;
    let (status, body) = raw_status(&base, "google-workspace-docs").await;
    assert_eq!(status, StatusCode::OK);
    let locked: ExtensionCredentialStatusResponse = serde_json::from_str(&body).expect("json");
    assert_eq!(locked.vault, CredentialVaultState::Locked);
    assert!(
        locked
            .vault_problem
            .as_deref()
            .is_some_and(|p| p.contains("could not be unlocked")),
        "{locked:?}"
    );
    assert!(locked.credentials.iter().all(|c| c.state == DeclaredCredentialState::Unknown));

    assert_eq!(
        raw_status(&base, "no-such-extension").await.0,
        StatusCode::NOT_FOUND
    );
    for malformed in [".hidden", "a%20b", "..%2Fetc"] {
        let status = raw_status(&base, malformed).await.0;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
            "{malformed}: {status}"
        );
    }
    assert_eq!(
        raw_status(&base, ".hidden").await.0,
        StatusCode::BAD_REQUEST
    );
    handle.abort();

    let (base, handle) = spawn_server(None).await;
    assert_eq!(
        raw_status(&base, "stripe-finance").await.0,
        StatusCode::NOT_FOUND,
        "a server with no device vault reports no credential status"
    );
    handle.abort();
}

/// The JWT secret of the multi-tenant server below.
const TEST_JWT_SECRET: &str = "test-secret-for-connector-credential-status";

/// A tenant user's JWT for the multi-tenant server.
fn mint_tenant_jwt() -> String {
    #[derive(serde::Serialize)]
    struct Claims {
        sub: String,
        exp: usize,
        org_id: Option<String>,
        project_id: Option<String>,
        roles: Vec<String>,
    }
    let org_id = "11111111-1111-1111-1111-111111111111";
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &Claims {
            sub: format!("user-{org_id}"),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            org_id: Some(org_id.to_string()),
            project_id: None,
            roles: vec!["user".to_string()],
        },
        &jsonwebtoken::EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

/// A multi-tenant server answers `404` even with a readable device vault
/// configured: the vault is the daemon operator's own, never a tenant's. The
/// same request without a credential is `401`, so the `404` is the
/// endpoint's refusal of an authenticated tenant, not a missing route.
#[tokio::test]
async fn test_credential_status_is_not_served_by_a_multi_tenant_server() {
    let vault = sealed_vault();
    let (base, handle) = spawn_server_with(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        service_credential_facts: Some(reader(vault.path(), PASS)),
        ..Default::default()
    })
    .await;
    let url = format!("{base}/api/v1/extensions/stripe-finance/credential-status");

    let anonymous = Client::new().get(&url).send().await.expect("request");
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let response = Client::new()
        .get(&url)
        .bearer_auth(mint_tenant_jwt())
        .send()
        .await
        .expect("request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body.contains("multi-tenant"),
        "the endpoint's own refusal: {body}"
    );
    for secret in SECRETS {
        assert!(
            !body.contains(secret),
            "a sealed secret reached a tenant: {body}"
        );
    }
    handle.abort();
}
