// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end fail-closed construction check for the REAL-HOSTED `ah-rest-server`
//! surface that needs NO PostgreSQL.
//!
//! A multi-tenant, platform-enabled, non-fixtures deployment on SQLite must be
//! REFUSED at `Server::new` (the hosted plane never binds / serves): forced-RLS
//! tenant isolation is a PostgreSQL-only mechanism, so the real-hosted surface
//! must not serve over SQLite. This drives the production `Server::new` →
//! `validate_security_config` path with a real (in-memory SQLite) pool, so it is a
//! genuine end-to-end refusal — no live PostgreSQL required.
//!
//! The remaining fail-closed invariants (missing JWT issuer/audience/secret, a
//! missing / non-32-byte SSO KEK) are unit-tested directly against
//! `validate_security_config` in `server.rs`'s test module — those run BEFORE any
//! pool is opened, so they need neither SQLite nor PostgreSQL. The
//! `local_identity_fixtures_enabled` readiness path (the OSS/SQLite harness) is
//! intentionally exempt and is covered by `hosted_readiness.rs`.

use ah_rest_server::config::PlatformConfig;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};

#[tokio::test]
async fn sqlite_multitenant_hosted_plane_is_refused() {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        // SQLite — the real-hosted plane must refuse it.
        database_path: "sqlite::memory:".to_string(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some("fail-closed-test-secret-long-enough-for-hmac-256-bits".to_string()),
        jwt_issuers: Some(vec!["https://issuer.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            serving_database_url: Some("sqlite::memory:".to_string()),
            worker_database_url: Some("sqlite::memory:".to_string()),
            maintenance_database_url: Some("sqlite::memory:".to_string()),
            org_context_signer: Some(ah_platform_api::test_support::org_context_signer_for_tests()),
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            sso_secrets_kek: Some((vec![0x42u8; 32], "fail-closed-test-kek-v1".to_string())),
            ..Default::default()
        },
        ..Default::default()
    };

    let err = Server::new(config)
        .await
        .err()
        .expect("a SQLite-backed real-hosted multi-tenant deployment must be refused");
    let msg = err.to_string().to_lowercase();
    assert!(
        msg.contains("postgresql") || msg.contains("postgres") || msg.contains("sqlite"),
        "the refusal must cite the PostgreSQL requirement; got: {err}"
    );
}
