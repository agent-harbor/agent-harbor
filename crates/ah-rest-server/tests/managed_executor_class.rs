// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! The managed executor class at enrollment (Executor-Enrollment.md §3.1.1,
//! "The phased plan", K2, decision D4; Batch K2b).
//!
//! "Managed" is a platform claim (D4). Only the enrollment authority the
//!   platform's orchestrator mints through
//!   (`ah_rest_server::enrollment::ManagedHostTokenMinter`) produces a
//!   managed-class token; its redemption records the class, and a renewal
//!   carries it unchanged. No REST mint produces one, whatever the request
//!   says, a renewal never adds one, and one executor id never holds live
//!   identities of both classes.
//!
//! The handlers are driven directly, as `executor_self_enroll.rs` does, so the
//! issuance rows are written by production code.

use ah_local_db::{
    IssuedSvidRow, IssuedSvidStore, ManagedExecutorClass, ManagedHostOs, TenantContext,
};
use ah_platform_api::executor_orchestrator::{
    HostBinding, ManagedHostEnrollment, ManagedHostEnrollmentRequest,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::enrollment::ManagedHostTokenMinter;
use ah_rest_server::enrollment::tokens::BootstrapTokenScope;
use ah_rest_server::handlers::executor_enrollment::{
    EnrollRequest, EnrollResponse, MintBootstrapTokenRequest, MintBootstrapTokenResponse, enroll,
    mint_bootstrap_token, rotate_svid_by_serial,
};
use ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal;
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::state::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::de::DeserializeOwned;

const ORG: &str = "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f";
const ALICE: &str = "user-alice";

async fn enrollment_state() -> AppState {
    let mut config = ServerConfig::default();
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some("https://exec.agent-harbor.test:443".to_string());
    MockServerDependencies::new(config).await.expect("mock deps").into_state()
}

async fn body_of<T: DeserializeOwned>(response: axum::response::Response) -> T {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("decode body {}: {e}", String::from_utf8_lossy(&bytes)))
}

/// Redeem `token` at `POST /api/v1/executors/enroll`.
async fn redeem(state: &AppState, token: &str) -> axum::response::Response {
    enroll(
        State(state.clone()),
        Json(EnrollRequest {
            method: "jwt_token".to_string(),
            proof: serde_json::json!({ "token": token }),
            vm_id_hint: None,
        }),
    )
    .await
}

async fn issuance(state: &AppState, serial: &str) -> IssuedSvidRow {
    IssuedSvidStore::new(state.db.pool())
        .get_by_serial(serial)
        .await
        .expect("read the issuance")
        .expect("the issuance exists")
}

fn managed_request(executor_id: &str, binding: HostBinding) -> ManagedHostEnrollmentRequest {
    ManagedHostEnrollmentRequest {
        executor_id: executor_id.to_string(),
        org_id: ORG.to_string(),
        os: "windows".to_string(),
        binding,
    }
}

/// D4: the platform's orchestrator mints a managed host's token through the
/// enrollment authority (the platform trait, as the orchestrator calls it);
/// its redemption records the class, the platform's OS and the binding, and a
/// renewal carries them unchanged.
#[tokio::test]
async fn a_platform_minted_managed_token_redeems_into_a_managed_issuance_that_renewal_keeps() {
    let state = enrollment_state().await;
    let service = state.enrollment_service.clone().expect("enrollment service");
    let minter: &dyn ManagedHostEnrollment =
        &ManagedHostTokenMinter::new(service.token_issuer.clone());

    for (executor_id, binding, expected) in [
        (
            "managed-bound",
            HostBinding::SinglePrincipal {
                user_id: ALICE.to_string(),
            },
            (true, Some(ALICE)),
        ),
        (
            "managed-unbound",
            HostBinding::MultiPrincipal,
            (false, None),
        ),
    ] {
        let token = minter.mint(&managed_request(executor_id, binding)).await.expect("mint");
        let response = redeem(&state, &token.token).await;
        assert_eq!(response.status(), StatusCode::OK, "{executor_id} redeems");
        let svid: EnrollResponse = body_of(response).await;
        let row = issuance(&state, &svid.serial_hex).await;
        assert_eq!(row.vm_id, executor_id);
        assert_eq!(
            row.managed,
            Some(ManagedExecutorClass {
                os: ManagedHostOs::Windows,
                single_principal: expected.0,
            }),
            "the issuance records the platform's claim"
        );
        assert_eq!(row.owner_user_id.as_deref(), expected.1);
        assert!(row.session.is_none(), "a managed host is executor-scoped");

        let renewed = rotate_svid_by_serial(&service, ORG, &svid.serial_hex).await.expect("renew");
        assert_eq!(
            issuance(&state, &renewed.serial_hex).await.managed,
            row.managed,
            "renewal carries the class unchanged"
        );
    }
}

/// D4: no REST mint produces a managed-class identity. An operator's
/// bootstrap-token request that names a class gets a standard token (the
/// fields are not part of the request), its redemption is standard, and its
/// renewal stays standard: a renewal never adds the class.
#[tokio::test]
async fn no_rest_mint_or_renewal_yields_a_managed_identity() {
    let state = enrollment_state().await;
    let service = state.enrollment_service.clone().expect("enrollment service");
    let request: MintBootstrapTokenRequest = serde_json::from_value(serde_json::json!({
        "executor_id": "byo-claims-managed",
        "executor_class": "managed",
        "managed_os": "linux",
        "single_principal": false,
        "managed": { "os": "linux", "single_principal": false },
    }))
    .expect("an operator mint request");
    let response = mint_bootstrap_token(
        Extension(TenantContext::new(
            ah_local_db::TenantId::new(ORG).expect("valid org"),
        )),
        Extension(AuthenticatedTenantPrincipal {
            user_id: Some(ALICE.to_string()),
            role: Some("owner".to_string()),
        }),
        State(state.clone()),
        Json(request),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::CREATED,
        "the operator mint succeeds"
    );
    let minted: MintBootstrapTokenResponse = body_of(response).await;
    let claims = service.token_issuer.validate(&minted.bootstrap_token).expect("valid token");
    assert_eq!(claims.executor_class, None, "{claims:?}");
    assert_eq!(claims.managed_os, None, "{claims:?}");

    let response = redeem(&state, &minted.bootstrap_token).await;
    assert_eq!(response.status(), StatusCode::OK);
    let svid: EnrollResponse = body_of(response).await;
    assert_eq!(issuance(&state, &svid.serial_hex).await.managed, None);
    let renewed = rotate_svid_by_serial(&service, ORG, &svid.serial_hex).await.expect("renew");
    assert_eq!(
        issuance(&state, &renewed.serial_hex).await.managed,
        None,
        "a renewal never makes a standard identity managed"
    );
}

/// D4: one executor id is one class of identity. While a managed host's id
/// holds a live managed issuance, a standard token for the same id is refused
/// (`409 executor_id_in_use`), so the managed placement rules cannot be
/// sidestepped through a second identity under the host's id.
#[tokio::test]
async fn an_executor_id_never_holds_live_identities_of_both_classes() {
    let state = enrollment_state().await;
    let service = state.enrollment_service.clone().expect("enrollment service");
    let minter = ManagedHostTokenMinter::new(service.token_issuer.clone());
    let token = minter
        .mint(&managed_request(
            "managed-host",
            HostBinding::MultiPrincipal,
        ))
        .await
        .expect("mint");
    assert_eq!(redeem(&state, &token.token).await.status(), StatusCode::OK);

    let standard = service
        .token_issuer
        .mint(BootstrapTokenScope {
            vm_id: "managed-host".to_string(),
            org_id: ORG.to_string(),
            team_id: None,
            owner_user_id: None,
            project_id: None,
            session: None,
            managed: None,
            feature_set_hint: Vec::new(),
            expires_at: None,
        })
        .expect("mint");
    let response = redeem(&state, &standard.token).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body: serde_json::Value = body_of(response).await;
    assert_eq!(body["error"], "executor_id_in_use", "{body}");
}
