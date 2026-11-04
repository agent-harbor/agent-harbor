// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! Hosted placement onto managed executors (Executor-Enrollment.md §3.1.1,
//! "The phased plan", K2, decisions D4 and D6; Batch K2b).
//!
//! Every case seeds a connected executor the way the gateway leaves one: a
//! live issuance (`issued_svids`), a live gateway lease bound to its serial
//! (`executor_gateways`) and the inventory its `Hello` persisted
//! (`executor_features`). The placement under test is the hosted one
//! (`hosted_placement::choose_executor`), for two principals of one
//! organization.
//!
//! The rules apply only to a managed-class issuance, the class the platform
//! mints into a managed host's enrollment token:
//!
//! - an unbound (multi-principal) managed host whose session account can
//!   become root (`session.root_access` `yes` or `unknown`) is offered nobody's
//!   work unless it runs each session in a guest of its own
//!   (`session.shape = guest`); when it was the only candidate the refusal is
//!   `409 managed_host_sessions_not_isolated`;
//! - an unbound Windows managed host is offered nobody's work, whatever it
//!   reports, and its refusal is `409 managed_windows_host_not_single_principal`;
//! - a host bound to one principal takes that principal's work only;
//! - a standard executor (personal, BYO, operator) is placed exactly as before,
//!   whatever it reports.

use ah_domain_types::executor_features::{
    FeatureDescriptor, session_root::SessionRootAccess, session_root::SessionRootReport,
    session_shape::SessionShape,
};
use ah_local_db::{
    DEFAULT_CELL_ID, ExecutorFeaturesStore, ExecutorGatewayStore, IssuedSvidRow, IssuedSvidStore,
    ManagedExecutorClass, ManagedHostOs, ServerNodeStore, TenantContext, TenantId,
};
use ah_rest_server::config::{DeploymentMode, PlatformConfig, ServerConfig};
use ah_rest_server::hosted_placement::{PlacementQuery, PlacementRefusal, choose_executor};
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::state::AppState;

const ORG: &str = "4b2a9c6e-1d3f-4a5b-8c7d-9e0f1a2b3c4d";
const ALICE: &str = "user-alice";
const BOB: &str = "user-bob";
const GATEWAY: &str = "gateway-k2b";

async fn hosted_state() -> AppState {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: true,
            byo_executor_enabled: true,
            ..PlatformConfig::default()
        },
        ..ServerConfig::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let state = deps.into_state();
    ServerNodeStore::new(state.db.pool())
        .register(GATEWAY, "test", "internal-gateway-k2b")
        .await
        .expect("register the gateway node");
    state
}

fn tenant() -> TenantContext {
    TenantContext::new(TenantId::new(ORG).expect("valid org uuid"))
}

/// What the executor's `Hello` persisted: its session-root label and, when
/// given, its session shape.
fn hello_features(root: SessionRootAccess, shape: Option<SessionShape>) -> Vec<FeatureDescriptor> {
    let mut features = vec![
        SessionRootReport {
            access: root,
            account: Some("agent".to_string()),
            via: None,
            detail: None,
        }
        .to_feature(),
    ];
    if let Some(shape) = shape {
        features.push(shape.to_feature());
    }
    features
}

/// Seed a connected executor of `ORG`: its issuance (managed or not, owned
/// or not), a live gateway lease bound to that serial, and its inventory.
async fn connect(
    state: &AppState,
    executor_id: &str,
    managed: Option<ManagedExecutorClass>,
    owner: Option<&str>,
    features: Vec<FeatureDescriptor>,
) {
    let now = chrono::Utc::now().timestamp();
    let serial = format!("serial-{executor_id}");
    IssuedSvidStore::new(state.db.pool())
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.clone(),
            tenant: ORG.to_string(),
            team_id: None,
            owner_user_id: owner.map(str::to_string),
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://example.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed,
        })
        .await
        .expect("record the executor's issuance");
    ExecutorGatewayStore::new(state.db.pool())
        .claim_authorized(DEFAULT_CELL_ID, executor_id, ORG, GATEWAY, 300, &serial)
        .await
        .expect("claim the executor's gateway lease");
    ExecutorFeaturesStore::new(state.db.pool())
        .replace_features_for_org(executor_id, ORG, &features)
        .await
        .expect("persist the executor's inventory");
}

async fn place_for(state: &AppState, user: &str) -> Result<String, PlacementRefusal> {
    let query = PlacementQuery {
        owner_user: Some(user),
        ..PlacementQuery::default()
    };
    choose_executor(state, &tenant(), &query).await.expect("placement ran")
}

fn managed(os: ManagedHostOs, single_principal: bool) -> Option<ManagedExecutorClass> {
    Some(ManagedExecutorClass {
        os,
        single_principal,
    })
}

/// D4/K2b: an unbound managed Linux host whose session account can become
/// root, or whose root access is unknown, and which runs sessions on the host
/// itself, is offered nobody's work: any session there could read the host's
/// identity and receive the next principal's work. When it is the only
/// candidate, the refusal names why (`409`).
#[tokio::test]
async fn a_bare_root_capable_multi_principal_managed_host_is_offered_nobodys_work() {
    for root in [SessionRootAccess::Yes, SessionRootAccess::Unknown] {
        let state = hosted_state().await;
        connect(
            &state,
            "managed-bare",
            managed(ManagedHostOs::Linux, false),
            None,
            hello_features(root, Some(SessionShape::Bare)),
        )
        .await;
        for user in [ALICE, BOB] {
            assert_eq!(
                place_for(&state, user).await,
                Err(PlacementRefusal::ManagedHostIsolation(
                    ah_local_db::placement::ManagedHostRefusal::SessionsNotIsolated
                )),
                "a bare, root-{root:?} multi-principal managed host must not take {user}'s work"
            );
        }
    }
}

/// The same host is placed every principal's work once its sessions cannot
/// reach the host: each runs in a guest of its own, or the session account
/// cannot become root.
#[tokio::test]
async fn a_multi_principal_managed_host_that_isolates_its_sessions_takes_everyones_work() {
    for (root, shape) in [
        (SessionRootAccess::Yes, Some(SessionShape::Guest)),
        (SessionRootAccess::Unknown, Some(SessionShape::Guest)),
        (SessionRootAccess::No, None),
    ] {
        let state = hosted_state().await;
        connect(
            &state,
            "managed-isolated",
            managed(ManagedHostOs::Linux, false),
            None,
            hello_features(root, shape),
        )
        .await;
        for user in [ALICE, BOB] {
            assert_eq!(
                place_for(&state, user).await,
                Ok("managed-isolated".to_string()),
                "root {root:?}, shape {shape:?}: {user}'s work belongs on the managed host"
            );
        }
    }
}

/// D6: an unbound Windows managed host takes no hosted work until the Windows
/// guest runtime exists, whatever its `Hello` says, and the refusal is `409`
/// with its own code.
#[tokio::test]
async fn an_unbound_windows_managed_host_takes_no_hosted_work() {
    let state = hosted_state().await;
    connect(
        &state,
        "managed-windows",
        managed(ManagedHostOs::Windows, false),
        None,
        hello_features(SessionRootAccess::No, Some(SessionShape::Guest)),
    )
    .await;
    for user in [ALICE, BOB] {
        let refusal = place_for(&state, user).await.expect_err("refused");
        assert_eq!(
            refusal,
            PlacementRefusal::ManagedHostIsolation(
                ah_local_db::placement::ManagedHostRefusal::WindowsHostNotSinglePrincipal
            ),
        );
        let error = refusal.clone().into_unavailable();
        let response = axum::response::IntoResponse::into_response(error);
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
        let body: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(
            body["error"], "managed_windows_host_not_single_principal",
            "{body}"
        );
        let error = refusal.into_no_matching_executor();
        let response = axum::response::IntoResponse::into_response(error);
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
    }
}

/// D6: a managed host bound to one principal takes that principal's work,
/// even with a bare, root-capable session account on Windows, and no one
/// else's.
#[tokio::test]
async fn a_bound_managed_host_takes_only_its_principals_work() {
    let state = hosted_state().await;
    connect(
        &state,
        "managed-alice",
        managed(ManagedHostOs::Windows, true),
        Some(ALICE),
        hello_features(SessionRootAccess::Yes, Some(SessionShape::Bare)),
    )
    .await;
    assert_eq!(
        place_for(&state, ALICE).await,
        Ok("managed-alice".to_string())
    );
    assert_eq!(
        place_for(&state, BOB).await,
        Err(PlacementRefusal::NoConnectedExecutor { requested: None }),
        "another principal's work is never offered a host bound to Alice"
    );
}

/// Personal, BYO and operator executors are unaffected (owner decision of
/// 2026-10-26): a standard executor with a bare, root-capable Windows session
/// account takes every principal's work, as before K2b. And a refused
/// managed host is simply not a candidate when another executor is: the
/// standard one is chosen, with no `409`.
#[tokio::test]
async fn a_standard_executor_is_placed_as_before_whatever_it_reports() {
    let state = hosted_state().await;
    connect(
        &state,
        "byo-windows",
        None,
        None,
        hello_features(SessionRootAccess::Yes, None),
    )
    .await;
    for user in [ALICE, BOB] {
        assert_eq!(place_for(&state, user).await, Ok("byo-windows".to_string()));
    }

    let state = hosted_state().await;
    connect(
        &state,
        "a-managed-bare",
        managed(ManagedHostOs::Linux, false),
        None,
        hello_features(SessionRootAccess::Yes, None),
    )
    .await;
    connect(
        &state,
        "b-byo",
        None,
        None,
        hello_features(SessionRootAccess::Yes, None),
    )
    .await;
    for user in [ALICE, BOB] {
        assert_eq!(place_for(&state, user).await, Ok("b-byo".to_string()));
    }
}
