// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! Fleet Connect M1 verification tests for `POST /api/v1/executors/self-enroll`
//! and the owner scoping it produces.
//!
//! Covers six of the seven `Fleet-Connect.milestones.org §M1.Verification`
//! entries:
//!
//! 1. `test_self_enroll_requires_only_self_enroll_permission`
//! 2. `test_self_enroll_executor_id_is_deterministic_per_device`
//! 3. `test_self_enroll_is_idempotent_while_svid_valid`
//! 4. `test_self_enrolled_executor_is_owner_scoped_for_placement`
//! 5. `test_self_enroll_cannot_claim_another_tenants_device`
//! 6. `test_self_enroll_decisions_are_logged_allow_and_deny`
//! 7. `test_unauthenticated_self_enroll_denial_is_logged` — the decision-record
//!    contract's remaining exit: a request with no authenticated principal.
//!
//! The seventh (`e2e_self_enroll_token_redeems_over_real_quic`) is the
//! higher-layer companion and lives in
//! `crates/ah-cli/tests/self_enroll_quic_e2e.rs`, because it needs a real `ah
//! server` process and a real enrollment daemon rather than an in-process
//! handler call.
//!
//! These tests drive the handler functions directly so they can inject an
//! arbitrary authenticated tenant + membership role — the exact inputs the
//! tenant middleware would resolve from a live hosted session. The e2e test
//! covers the route wiring those inputs arrive through.

use ah_local_db::placement::{ExecutorPlacementMatcher, PlacementScope};
use ah_local_db::{
    Database, IssuedSvidStore, OrgExecutorPolicyStore, PolicyDecisionLogStore,
    PolicyDecisionOutcome, TenantContext, hash_actor,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::handlers::executor_enrollment::{
    EnrollRequest, EnrollResponse, EnrollmentAlreadyActiveBody, MintBootstrapTokenRequest,
    MintBootstrapTokenResponse, SelfEnrollPlatform, SelfEnrollRequest, ShareExecutorRequest,
    enroll, mint_bootstrap_token, self_enroll, share_executor,
};
use ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal;
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use serde::de::DeserializeOwned;
use sqlx::AnyPool;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const GATEWAY_URL: &str = "https://exec.agent-harbor.test:443";

/// Two well-formed §2.4.3 device ids (32 lowercase hex characters).
const DEVICE_A: &str = "9f2c4b7e1a3d5c8f0b6e2a4d7c9f1b3e";
const DEVICE_B: &str = "1122334455667788990011223344aabb";

/// A server state with BYO executor enrollment enabled and a gateway URL, which
/// is the configuration both the operator mint and the self-enroll mint need.
async fn enrollment_state() -> AppState {
    let mut config = ServerConfig::default();
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some(GATEWAY_URL.to_string());
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    deps.into_state()
}

/// A distinct tenant context. Org ids are validated UUIDs, so each tenant gets
/// a fresh one.
fn tenant(org_uuid: &str) -> TenantContext {
    TenantContext::new(ah_local_db::TenantId::new(org_uuid).expect("valid org uuid"))
}

fn member(user_id: &str, role: &str) -> AuthenticatedTenantPrincipal {
    AuthenticatedTenantPrincipal {
        user_id: Some(user_id.to_string()),
        role: Some(role.to_string()),
    }
}

fn request(device_id: &str) -> SelfEnrollRequest {
    SelfEnrollRequest {
        device_id: device_id.to_string(),
        device_name: Some("alice-mbp".to_string()),
        platform: Some(SelfEnrollPlatform {
            os: Some("macos".to_string()),
            arch: Some("aarch64".to_string()),
            version: Some("15.4".to_string()),
        }),
    }
}

async fn body_of<T: DeserializeOwned>(response: axum::response::Response) -> T {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("decode body {}: {e}", String::from_utf8_lossy(&bytes)))
}

async fn error_detail(response: axum::response::Response) -> (String, String) {
    let body: serde_json::Value = body_of(response).await;
    (
        body["error"].as_str().unwrap_or_default().to_string(),
        body["detail"].as_str().unwrap_or_default().to_string(),
    )
}

/// Call `POST /executors/self-enroll` with the given principal.
async fn mint_self_enroll(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    device_id: &str,
) -> axum::response::Response {
    self_enroll(
        Extension(tenant_ctx.clone()),
        Extension(principal.clone()),
        State(state.clone()),
        HeaderMap::new(),
        Json(request(device_id)),
    )
    .await
}

/// Mint and redeem in one step, returning the `(executor_id, spiffe_id)` of the
/// resulting enrollment. Redemption goes through the real `POST
/// /executors/enroll` handler so the owner binding is written by production
/// code rather than by the test.
async fn mint_and_redeem(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    device_id: &str,
) -> (String, EnrollResponse) {
    let response = mint_self_enroll(state, tenant_ctx, principal, device_id).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "self-enroll mint should succeed"
    );
    let minted: MintBootstrapTokenResponse = body_of(response).await;

    let redeemed = enroll(
        State(state.clone()),
        Json(EnrollRequest {
            method: "jwt_token".to_string(),
            proof: serde_json::json!({ "token": minted.bootstrap_token }),
            vm_id_hint: Some(minted.executor_id.clone()),
        }),
    )
    .await;
    assert_eq!(
        redeemed.status(),
        StatusCode::OK,
        "redemption should issue an SVID"
    );
    (minted.executor_id, body_of(redeemed).await)
}

// =============================================================================
// 1. Permission
// =============================================================================

/// A principal holding `executor.self_enroll` but **not**
/// `executor.admin`/`ManageExecutors` succeeds; revoking `executor.self_enroll`
/// turns the same call into `403` naming the policy.
#[tokio::test]
async fn test_self_enroll_requires_only_self_enroll_permission() {
    let state = enrollment_state().await;
    let tenant_ctx = tenant("11111111-1111-4111-8111-111111111111");
    let org_id = tenant_ctx.org_id().as_ref().to_string();

    // `viewer` is the least-privileged canonical member role. It holds
    // `executor.self_enroll` and demonstrably does NOT hold `ManageExecutors`:
    // the operator mint refuses the very same principal.
    let viewer = member("user-alice", "viewer");
    let operator_route = mint_bootstrap_token(
        Extension(tenant_ctx.clone()),
        Extension(viewer.clone()),
        State(state.clone()),
        Json(MintBootstrapTokenRequest {
            executor_id: "alice-laptop".to_string(),
            project_id: None,
            expires_in_seconds: None,
            team_id: None,
        }),
    )
    .await;
    assert_eq!(
        operator_route.status(),
        StatusCode::FORBIDDEN,
        "the same principal must lack executor.admin, or this test proves nothing"
    );

    let granted = mint_self_enroll(&state, &tenant_ctx, &viewer, DEVICE_A).await;
    assert_eq!(
        granted.status(),
        StatusCode::OK,
        "executor.self_enroll alone must be sufficient"
    );
    let minted: MintBootstrapTokenResponse = body_of(granted).await;
    assert!(!minted.bootstrap_token.is_empty());
    assert_eq!(minted.fleet_url, GATEWAY_URL);

    // The capability is single-use and lives at most 15 minutes (§2.4.2).
    let ttl = minted.expires_at_unix - chrono::Utc::now().timestamp();
    assert!(
        (0..=900).contains(&ttl),
        "bootstrap capability TTL {ttl}s must be within the 15-minute budget"
    );

    // Now revoke the verb org-wide. The same call must become 403 and the body
    // must name the withholding policy so the daemon can say WHY.
    OrgExecutorPolicyStore::new(&state.db)
        .set_self_enroll_allowed(&org_id, false, "acme-no-personal-laptops", "v2", 0)
        .await
        .expect("revoke org-wide");

    let denied = mint_self_enroll(&state, &tenant_ctx, &viewer, DEVICE_B).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let (code, detail) = error_detail(denied).await;
    assert_eq!(code, "self_enroll_forbidden");
    assert!(
        detail.contains("acme-no-personal-laptops"),
        "the 403 body must name the withholding policy; got {detail:?}"
    );

    // A principal with no member role at all never held the verb to begin with.
    OrgExecutorPolicyStore::new(&state.db)
        .set_self_enroll_allowed(&org_id, true, "acme-personal-laptops-ok", "v3", 0)
        .await
        .expect("re-grant");
    let stranger = mint_self_enroll(
        &state,
        &tenant_ctx,
        &member("user-mallory", "guest"),
        DEVICE_B,
    )
    .await;
    assert_eq!(
        stranger.status(),
        StatusCode::FORBIDDEN,
        "a non-member role must not acquire executor.self_enroll"
    );
}

// =============================================================================
// 2. Deterministic executor id
// =============================================================================

/// Two mints for the same `(tenant, device_id)` **after a revocation** resolve
/// to the same `executor_id`; a different `device_id` in the same tenant
/// resolves to a different one.
#[tokio::test]
async fn test_self_enroll_executor_id_is_deterministic_per_device() {
    let state = enrollment_state().await;
    let tenant_ctx = tenant("22222222-2222-4222-8222-222222222222");
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let alice = member("user-alice", "viewer");

    let (first_id, _) = mint_and_redeem(&state, &tenant_ctx, &alice, DEVICE_A).await;

    // The laptop sleeps, is reaped, and its SVID is revoked (§2.4.1's "long
    // absence"). Only then may a second mint happen at all.
    let revoked = IssuedSvidStore::new(state.db.pool())
        .revoke_by_tenant_and_vm(&org_id, &first_id, chrono::Utc::now().timestamp())
        .await
        .expect("revoke");
    assert_eq!(
        revoked, 1,
        "the first enrollment should have exactly one live SVID"
    );

    let second = mint_self_enroll(&state, &tenant_ctx, &alice, DEVICE_A).await;
    assert_eq!(second.status(), StatusCode::OK);
    let second: MintBootstrapTokenResponse = body_of(second).await;
    assert_eq!(
        second.executor_id, first_id,
        "a reaped machine coming back must bind to the SAME executor row"
    );

    // A different device in the same tenant is a different machine.
    let other_device = mint_self_enroll(&state, &tenant_ctx, &alice, DEVICE_B).await;
    assert_eq!(other_device.status(), StatusCode::OK);
    let other_device: MintBootstrapTokenResponse = body_of(other_device).await;
    assert_ne!(
        other_device.executor_id, first_id,
        "two devices in one tenant must not collapse into one fleet entry"
    );

    // The human-facing device name is display metadata, never an identity
    // (§2.4.3): renaming the machine must not fork its fleet entry.
    let renamed = self_enroll(
        Extension(tenant_ctx.clone()),
        Extension(alice.clone()),
        State(state.clone()),
        HeaderMap::new(),
        Json(SelfEnrollRequest {
            device_id: DEVICE_A.to_string(),
            device_name: Some("alice-mbp-renamed".to_string()),
            platform: None,
        }),
    )
    .await;
    assert_eq!(renamed.status(), StatusCode::OK);
    let renamed: MintBootstrapTokenResponse = body_of(renamed).await;
    assert_eq!(
        renamed.executor_id, first_id,
        "`ah login --device-name` must not be a way to fork your own fleet entry"
    );
}

// =============================================================================
// 3. Idempotency
// =============================================================================

/// A second mint while a valid SVID is outstanding returns
/// `409 enrollment_already_active` with the existing `executor_id` rather than
/// a second capability.
#[tokio::test]
async fn test_self_enroll_is_idempotent_while_svid_valid() {
    let state = enrollment_state().await;
    let tenant_ctx = tenant("33333333-3333-4333-8333-333333333333");
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let alice = member("user-alice", "operator");

    let (executor_id, _) = mint_and_redeem(&state, &tenant_ctx, &alice, DEVICE_A).await;

    let conflict = mint_self_enroll(&state, &tenant_ctx, &alice, DEVICE_A).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let body: EnrollmentAlreadyActiveBody = body_of(conflict).await;
    assert_eq!(body.error, "enrollment_already_active");
    assert_eq!(
        body.executor_id, executor_id,
        "the 409 must carry the existing executor_id so a restarting daemon can rebind"
    );

    // No second capability was issued: the tenant still has exactly one live
    // SVID for this device.
    let live: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM issued_svids WHERE tenant = ? AND vm_id = ? AND revoked_at IS NULL",
    )
    .bind(&org_id)
    .bind(&executor_id)
    .fetch_one(state.db.pool())
    .await
    .expect("count live svids");
    assert_eq!(
        live, 1,
        "the conflicting mint must not have produced a second identity"
    );

    // Once the SVID is revoked, the same call succeeds again — the 409 is about
    // an outstanding identity, not a permanent lock.
    IssuedSvidStore::new(state.db.pool())
        .revoke_by_tenant_and_vm(&org_id, &executor_id, chrono::Utc::now().timestamp())
        .await
        .expect("revoke");
    let after_revocation = mint_self_enroll(&state, &tenant_ctx, &alice, DEVICE_A).await;
    assert_eq!(after_revocation.status(), StatusCode::OK);
}

// =============================================================================
// 4. Owner-scoped placement
// =============================================================================

async fn insert_org(pool: &AnyPool, id: &str) {
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)")
        .bind(id)
        .bind("test org")
        .bind(id)
        .execute(pool)
        .await
        .expect("insert org");
}

async fn insert_user(pool: &AnyPool, id: &str) {
    sqlx::query("INSERT INTO users (id, email) VALUES (?, ?)")
        .bind(id)
        .bind(format!("{id}@example.test"))
        .execute(pool)
        .await
        .expect("insert user");
}

async fn insert_team(pool: &AnyPool, id: &str, org_id: &str) {
    sqlx::query("INSERT INTO teams (id, org_id, name, slug) VALUES (?, ?, ?, ?)")
        .bind(id)
        .bind(org_id)
        .bind(id)
        .bind(id)
        .execute(pool)
        .await
        .expect("insert team");
}

async fn insert_team_member(pool: &AnyPool, team_id: &str, org_id: &str, user_id: &str) {
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status)
         VALUES (?, ?, ?, ?, 'member', 'active')",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(team_id)
    .bind(org_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("insert team member");
}

/// Make `executor_id` visible to the placement matcher's enumeration source.
async fn advertise(pool: &AnyPool, executor_id: &str) {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    ah_local_db::executor_features::ExecutorFeaturesStore::new(pool)
        .replace_features(
            executor_id,
            &[FeatureDescriptor {
                name: FeatureName::new("browser.automation").expect("feature name"),
                version: "1.0.0".to_string(),
                attributes: Default::default(),
                scope: FeatureScope::SystemWide,
                health: FeatureHealth::Available,
            }],
        )
        .await
        .expect("advertise");
}

async fn candidates_for(
    pool: &AnyPool,
    org_id: &str,
    team_id: Option<&str>,
    user_id: &str,
) -> Vec<String> {
    let scope = match team_id {
        None => PlacementScope::org(org_id),
        Some(team) => PlacementScope::team(org_id, team),
    }
    .for_user(user_id);
    let mut ids: Vec<String> = ExecutorPlacementMatcher::new(pool)
        .with_scope(scope)
        .find_candidates(&[])
        .await
        .expect("placement")
        .into_iter()
        .map(|candidate| candidate.executor_id)
        .collect();
    ids.sort();
    ids
}

/// A session requested by a **different** user in the same tenant is not placed
/// on another user's self-enrolled executor until `enroll share --team` widens
/// it.
#[tokio::test]
async fn test_self_enrolled_executor_is_owner_scoped_for_placement() {
    const ORG: &str = "44444444-4444-4444-8444-444444444444";
    const TEAM: &str = "team-platform";

    let state = enrollment_state().await;
    let tenant_ctx = tenant(ORG);
    let pool = state.db.pool();
    insert_org(pool, ORG).await;
    insert_user(pool, "user-alice").await;
    insert_user(pool, "user-bob").await;
    insert_user(pool, "user-carol").await;
    insert_team(pool, TEAM, ORG).await;
    insert_team_member(pool, TEAM, ORG, "user-alice").await;
    insert_team_member(pool, TEAM, ORG, "user-bob").await;
    // Carol is in the org but NOT in the team the laptop gets shared with.

    let alice = member("user-alice", "viewer");
    let (alice_laptop, _) = mint_and_redeem(&state, &tenant_ctx, &alice, DEVICE_A).await;
    advertise(pool, &alice_laptop).await;

    // A shared, operator-enrolled executor in the same org, as the control: it
    // must stay visible to everyone throughout, so a failure below is about
    // owner scoping rather than about the scope filter being broken.
    let shared_pool_executor = {
        let operator = member("user-operator", "operator");
        let response = mint_bootstrap_token(
            Extension(tenant_ctx.clone()),
            Extension(operator),
            State(state.clone()),
            Json(MintBootstrapTokenRequest {
                executor_id: "shared-build-box".to_string(),
                project_id: None,
                expires_in_seconds: None,
                team_id: None,
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let minted: MintBootstrapTokenResponse = body_of(response).await;
        let redeemed = enroll(
            State(state.clone()),
            Json(EnrollRequest {
                method: "jwt_token".to_string(),
                proof: serde_json::json!({ "token": minted.bootstrap_token }),
                vm_id_hint: None,
            }),
        )
        .await;
        assert_eq!(redeemed.status(), StatusCode::OK);
        minted.executor_id
    };
    advertise(pool, &shared_pool_executor).await;

    // Before widening: Alice sees her own laptop, Bob and Carol do not.
    assert_eq!(
        candidates_for(pool, ORG, Some(TEAM), "user-alice").await,
        sorted(vec![alice_laptop.clone(), shared_pool_executor.clone()]),
        "the owner must be able to place onto her own machine"
    );
    assert_eq!(
        candidates_for(pool, ORG, Some(TEAM), "user-bob").await,
        vec![shared_pool_executor.clone()],
        "a teammate must NOT be placed onto Alice's personal laptop before it is widened"
    );
    assert_eq!(
        candidates_for(pool, ORG, None, "user-bob").await,
        vec![shared_pool_executor.clone()],
        "org-level placement must not bypass owner scoping either"
    );

    // Widen it through the real handler, authorized against live membership.
    let shared = share_executor(
        Extension(tenant_ctx.clone()),
        Extension(alice.clone()),
        State(state.clone()),
        Path(alice_laptop.clone()),
        HeaderMap::new(),
        Json(ShareExecutorRequest {
            team_id: TEAM.to_string(),
        }),
    )
    .await;
    assert_eq!(
        shared.status(),
        StatusCode::OK,
        "the owner may widen her own enrollment"
    );

    // After widening: Bob (a live member of the team) can be placed on it;
    // Carol, who is not in the team, still cannot.
    assert_eq!(
        candidates_for(pool, ORG, Some(TEAM), "user-bob").await,
        sorted(vec![alice_laptop.clone(), shared_pool_executor.clone()]),
        "widening to a team must admit that team's live members"
    );
    assert_eq!(
        candidates_for(pool, ORG, Some(TEAM), "user-carol").await,
        vec![shared_pool_executor.clone()],
        "widening to a team must NOT admit an org member outside that team"
    );

    // Removing Bob from the team withdraws the grant immediately, without
    // anyone revisiting the authorization row.
    sqlx::query("UPDATE team_members SET status = 'removed' WHERE user_id = ? AND team_id = ?")
        .bind("user-bob")
        .bind(TEAM)
        .execute(pool)
        .await
        .expect("remove bob from team");
    assert_eq!(
        candidates_for(pool, ORG, Some(TEAM), "user-bob").await,
        vec![shared_pool_executor.clone()],
        "a removed team member must lose access to the widened executor immediately"
    );

    // Bob cannot widen Alice's laptop to a team of his own choosing.
    insert_team(pool, "team-bobs", ORG).await;
    insert_team_member(pool, "team-bobs", ORG, "user-bob").await;
    let bob_attempt = share_executor(
        Extension(tenant_ctx.clone()),
        Extension(member("user-bob", "viewer")),
        State(state.clone()),
        Path(alice_laptop.clone()),
        HeaderMap::new(),
        Json(ShareExecutorRequest {
            team_id: "team-bobs".to_string(),
        }),
    )
    .await;
    assert_eq!(
        bob_attempt.status(),
        StatusCode::FORBIDDEN,
        "a non-owner must not be able to lend out somebody else's laptop"
    );

    // Nor can Alice share into a team she does not belong to.
    insert_team(pool, "team-strangers", ORG).await;
    let cross_team = share_executor(
        Extension(tenant_ctx.clone()),
        Extension(alice.clone()),
        State(state.clone()),
        Path(alice_laptop.clone()),
        HeaderMap::new(),
        Json(ShareExecutorRequest {
            team_id: "team-strangers".to_string(),
        }),
    )
    .await;
    assert_eq!(
        cross_team.status(),
        StatusCode::FORBIDDEN,
        "widening requires the caller's LIVE membership in the target team"
    );
    let (code, _) = error_detail(cross_team).await;
    assert_eq!(code, "team_membership_required");
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

// =============================================================================
// 5. Cross-tenant device claims
// =============================================================================

/// A `device_id` already bound in tenant A cannot be claimed from tenant B; the
/// executor rows stay disjoint and neither tenant can observe the other's.
#[tokio::test]
async fn test_self_enroll_cannot_claim_another_tenants_device() {
    const ORG_A: &str = "55555555-5555-4555-8555-555555555555";
    const ORG_B: &str = "66666666-6666-4666-8666-666666666666";

    let state = enrollment_state().await;
    let tenant_a = tenant(ORG_A);
    let tenant_b = tenant(ORG_B);
    let alice = member("user-alice", "viewer");
    let mallory = member("user-mallory", "owner");

    let (executor_a, svid_a) = mint_and_redeem(&state, &tenant_a, &alice, DEVICE_A).await;
    assert_eq!(svid_a.org_id, ORG_A);

    // Tenant B presents the SAME device id. It must not resolve to tenant A's
    // executor row — not even for an `owner`, the most privileged role there is.
    let response = mint_self_enroll(&state, &tenant_b, &mallory, DEVICE_A).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "tenant B may enroll a device of its own; it simply is not tenant A's"
    );
    let minted_b: MintBootstrapTokenResponse = body_of(response).await;
    assert_ne!(
        minted_b.executor_id, executor_a,
        "the same device id in two tenants must derive two disjoint executor ids"
    );

    // The minted capability is bound to tenant B and cannot be redeemed into
    // tenant A's namespace.
    let redeemed = enroll(
        State(state.clone()),
        Json(EnrollRequest {
            method: "jwt_token".to_string(),
            proof: serde_json::json!({ "token": minted_b.bootstrap_token }),
            // The hint is attacker-controlled; the claim is authoritative.
            vm_id_hint: Some(executor_a.clone()),
        }),
    )
    .await;
    assert_eq!(redeemed.status(), StatusCode::OK);
    let svid_b: EnrollResponse = body_of(redeemed).await;
    assert_eq!(
        svid_b.org_id, ORG_B,
        "redemption must land in the minting tenant"
    );
    assert_eq!(
        svid_b.vm_id, minted_b.executor_id,
        "the vm_id hint must not be able to redirect the issued identity"
    );

    // Tenant A's row is untouched: still exactly one live SVID, still owned by
    // Alice, still bound to tenant A.
    let store = IssuedSvidStore::new(state.db.pool());
    let row_a = store
        .latest_valid_for_tenant_and_vm(ORG_A, &executor_a, chrono::Utc::now().timestamp())
        .await
        .expect("read tenant A row")
        .expect("tenant A must still hold its enrollment");
    assert_eq!(row_a.tenant, ORG_A);
    assert_eq!(row_a.owner_user_id.as_deref(), Some("user-alice"));

    // And neither tenant can observe the other's row through the tenant-qualified
    // lookup the mint and share paths use.
    assert!(
        store
            .latest_valid_for_tenant_and_vm(ORG_B, &executor_a, chrono::Utc::now().timestamp())
            .await
            .expect("cross-tenant lookup")
            .is_none(),
        "tenant B must not be able to observe tenant A's executor row"
    );
    assert!(
        store
            .latest_valid_for_tenant_and_vm(
                ORG_A,
                &minted_b.executor_id,
                chrono::Utc::now().timestamp()
            )
            .await
            .expect("cross-tenant lookup")
            .is_none(),
        "tenant A must not be able to observe tenant B's executor row"
    );

    // Placement is disjoint too: tenant B's scope never enumerates tenant A's
    // machine, even for the same user id string.
    advertise(state.db.pool(), &executor_a).await;
    advertise(state.db.pool(), &minted_b.executor_id).await;
    assert_eq!(
        candidates_for(state.db.pool(), ORG_B, None, "user-alice").await,
        Vec::<String>::new(),
        "tenant B must not be able to place onto tenant A's self-enrolled machine"
    );
    assert_eq!(
        candidates_for(state.db.pool(), ORG_A, None, "user-alice").await,
        vec![executor_a.clone()]
    );

    // A principal in tenant A who is not the owner cannot take the device over
    // by re-presenting its device id: the mint fails closed rather than
    // rebinding somebody else's row.
    let takeover = mint_self_enroll(
        &state,
        &tenant_a,
        &member("user-mallory", "owner"),
        DEVICE_A,
    )
    .await;
    assert_eq!(
        takeover.status(),
        StatusCode::FORBIDDEN,
        "a same-tenant takeover of another principal's device must fail closed"
    );
    let still_alices = store
        .latest_valid_for_tenant_and_vm(ORG_A, &executor_a, chrono::Utc::now().timestamp())
        .await
        .expect("read")
        .expect("row");
    assert_eq!(still_alices.owner_user_id.as_deref(), Some("user-alice"));
}

// =============================================================================
// 6. Decision logging
// =============================================================================

/// Both an allowed and a denied self-enroll append tamper-chained
/// `policy_decision_log` rows with hashed actors and no raw principal ids.
#[tokio::test]
async fn test_self_enroll_decisions_are_logged_allow_and_deny() {
    const ORG: &str = "77777777-7777-4777-8777-777777777777";
    const ALICE: &str = "user-alice";
    const MALLORY: &str = "user-mallory";

    let state = enrollment_state().await;
    let tenant_ctx = tenant(ORG);
    let log = PolicyDecisionLogStore::new(&state.db);

    // Pin a non-default policy version and epoch so the assertions below prove
    // the handler reads them rather than hardcoding "v1"/0.
    OrgExecutorPolicyStore::new(&state.db)
        .set_self_enroll_allowed(ORG, true, "acme-fleet-policy", "v7", 0)
        .await
        .expect("set policy");
    let policy = OrgExecutorPolicyStore::new(&state.db)
        .get_or_default(ORG)
        .await
        .expect("read policy");
    assert_eq!(policy.access_epoch, 1);

    // (a) An ALLOW.
    let allowed = mint_self_enroll(&state, &tenant_ctx, &member(ALICE, "viewer"), DEVICE_A).await;
    assert_eq!(allowed.status(), StatusCode::OK);

    // (b) A DENY: a non-member role.
    let denied = mint_self_enroll(&state, &tenant_ctx, &member(MALLORY, "guest"), DEVICE_B).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let rows = log.list_for_tenant(ORG).await.expect("read decision log");
    assert_eq!(rows.len(), 2, "exactly one row per decision; got {rows:?}");

    let allow_row = rows
        .iter()
        .find(|row| row.decision == PolicyDecisionOutcome::Allow)
        .expect("the allowed mint must be recorded");
    let deny_row = rows
        .iter()
        .find(|row| row.decision == PolicyDecisionOutcome::Deny)
        .expect("the denied mint must be recorded");

    for row in [allow_row, deny_row] {
        assert_eq!(row.verb, "executor.self_enroll");
        assert_eq!(
            row.policy_version, "v7",
            "the row must pin the tenant's policy version"
        );
        assert_eq!(
            row.access_epoch, 1,
            "the row must pin the tenant's access epoch"
        );
        assert!(!row.trace_id.is_empty(), "every row carries a trace id");
        assert!(!row.request_id.is_empty(), "every row carries a request id");
        assert!(
            row.executor_id.is_some(),
            "the row names the executor the verb targeted"
        );
    }
    assert_eq!(allow_row.reason_code, "self_enroll_granted");
    assert_eq!(deny_row.reason_code, "self_enroll_forbidden");

    // The actor is a tenant-scoped pseudonym, and the raw principal id appears
    // nowhere in the row — not in the actor column, not anywhere else.
    assert_eq!(allow_row.actor_id_hash, hash_actor(ORG, ALICE));
    assert_eq!(deny_row.actor_id_hash, hash_actor(ORG, MALLORY));
    assert_ne!(allow_row.actor_id_hash, deny_row.actor_id_hash);
    for row in [allow_row, deny_row] {
        let serialized = format!("{row:?}");
        for raw in [ALICE, MALLORY] {
            assert!(
                !serialized.contains(raw),
                "a raw principal id leaked into a decision row: {serialized}"
            );
        }
    }
    // The same principal in a different tenant pseudonymizes differently, so a
    // leaked log cannot be joined across organizations.
    assert_ne!(
        allow_row.actor_id_hash,
        hash_actor("some-other-org", ALICE),
        "the actor pseudonym must be tenant-scoped"
    );

    // The chain verifies, and it is genuinely load-bearing: tampering with a
    // recorded row breaks it. The table refuses UPDATE outright, so the tamper
    // is staged by dropping the trigger first — an attacker with direct
    // database access is exactly the threat the hash chain exists to catch.
    assert_eq!(log.verify_chain(ORG).await.expect("verify"), Ok(()));
    assert_eq!(allow_row.seq, 1);
    assert_eq!(deny_row.seq, 2);
    assert_eq!(
        deny_row.prev_hash, allow_row.event_hash,
        "row 2 must link to row 1"
    );

    sqlx::query("DROP TRIGGER IF EXISTS policy_decision_log_no_update")
        .execute(state.db.pool())
        .await
        .expect("drop append-only trigger for the tamper simulation");
    sqlx::query("UPDATE policy_decision_log SET decision = 'allow' WHERE org_id = ? AND seq = 2")
        .bind(ORG)
        .execute(state.db.pool())
        .await
        .expect("tamper");
    assert_eq!(
        log.verify_chain(ORG).await.expect("verify"),
        Err(ah_local_db::ChainBreak::ContentTampered { seq: 2 }),
        "rewriting a denial into an approval must be detectable"
    );
}

/// §3.4.1 says **every** decision on a privileged verb appends a row, and the
/// one exit M1 reached without writing one was the `403` for a request carrying
/// no authenticated principal at all — there was no actor to pseudonymize.
///
/// That path is reachable in production: in multi-tenant mode an `AhSdkToken`
/// resolves a real `TenantContext` alongside
/// `AuthenticatedTenantPrincipal::default()` (see
/// `middleware/tenant.rs::resolve_tenant_from_request_credentials`), and so does
/// any upstream-injected tenant context. An unauthenticated attempt on
/// somebody's fleet is precisely the event an evidence trail exists for.
///
/// What the row may say about the actor is the delicate part, and this test
/// pins all three halves of the answer: the column holds a digest (never a raw
/// value), that digest is **not** the pseudonym of any principal — including
/// the sentinel names an implementation might reach for — and the row still
/// links into the tenant's own chain rather than a chain of its own.
#[tokio::test]
async fn test_unauthenticated_self_enroll_denial_is_logged() {
    const ORG: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    /// Display metadata the caller controls. None of it may reach the record.
    const DEVICE_NAME: &str = "alice-mbp";

    // Multi-tenant: the single-user deployment is the one mode in which a
    // missing user id is not ambiguity (there is exactly one principal), and it
    // therefore mints instead of refusing. The hole being closed is the hosted
    // one.
    let mut config = ServerConfig::default();
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some(GATEWAY_URL.to_string());
    config.deployment_mode = ah_rest_server::DeploymentMode::MultiTenant;
    let state = MockServerDependencies::new(config).await.expect("mock deps").into_state();
    let tenant_ctx = tenant(ORG);
    let log = PolicyDecisionLogStore::new(&state.db);

    // Pin a non-default policy version so the assertions below prove the row is
    // stamped from the tenant's policy rather than from a constant.
    OrgExecutorPolicyStore::new(&state.db)
        .set_self_enroll_allowed(ORG, true, "acme-fleet-policy", "v9", 0)
        .await
        .expect("set policy");

    // No principal at all — user_id AND role absent, which is exactly what the
    // SDK-token and upstream-context paths insert.
    let anonymous = AuthenticatedTenantPrincipal::default();
    assert_eq!(anonymous.user_id, None, "this test's premise");

    let denied = self_enroll(
        Extension(tenant_ctx.clone()),
        Extension(anonymous),
        State(state.clone()),
        HeaderMap::new(),
        Json(SelfEnrollRequest {
            device_id: DEVICE_A.to_string(),
            device_name: Some(DEVICE_NAME.to_string()),
            platform: None,
        }),
    )
    .await;

    // The wire contract is unchanged: API.md documents `self_enroll_forbidden`,
    // and this 403 must not distinguish itself from the authorization denials.
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let (code, _) = error_detail(denied).await;
    assert_eq!(code, "self_enroll_forbidden");

    // (1) The decision is on the record.
    let rows = log.list_for_tenant(ORG).await.expect("read decision log");
    assert_eq!(
        rows.len(),
        1,
        "a refusal with no principal must still append exactly one row; got {rows:?}"
    );
    let row = &rows[0];

    // (2) It records a DENY on the self-enroll verb, and says precisely why.
    assert_eq!(row.decision, PolicyDecisionOutcome::Deny);
    assert_eq!(row.verb, "executor.self_enroll");
    assert_eq!(
        row.reason_code, "self_enroll_unauthenticated",
        "the record is evidence and may be more precise than the wire code"
    );
    assert_eq!(
        row.policy_version, "v9",
        "the row must pin the tenant's policy version"
    );
    assert!(!row.request_id.is_empty());
    assert!(!row.trace_id.is_empty());
    let logged_executor = row.executor_id.as_deref().expect("the row names the target executor");
    assert!(
        logged_executor.starts_with("byo-"),
        "the row must name the derived executor id, got {logged_executor:?}"
    );

    // (3) No raw principal identifier — and no raw anything else the caller
    // supplied. The actor column holds a digest, so there is no room for one.
    assert_eq!(row.actor_id_hash.len(), 64);
    assert!(
        row.actor_id_hash.chars().all(|c| c.is_ascii_hexdigit()),
        "actor_id_hash must be a digest, not a literal: {}",
        row.actor_id_hash
    );
    let serialized = format!("{row:?}");
    for raw in [DEVICE_A, DEVICE_NAME] {
        assert!(
            !serialized.contains(raw),
            "a raw caller-supplied value leaked into the decision row: {serialized}"
        );
    }

    // (4) The digest is the tenant's "no principal" marker, and it is nobody's
    // pseudonym. A fabricated actor — `hash_actor(org, "anonymous")` and
    // friends — would put a fictional person in the evidence, so the marker
    // must be distinguishable from every one of them.
    assert_eq!(
        row.actor_id_hash,
        ah_local_db::hash_unauthenticated_actor(ORG),
        "an unauthenticated denial must carry the tenant's anonymous marker"
    );
    for fabricated in [
        "",
        "anonymous",
        "unauthenticated",
        "none",
        "null",
        "nobody",
        "-",
        "single-user",
        ORG,
    ] {
        assert_ne!(
            row.actor_id_hash,
            hash_actor(ORG, fabricated),
            "the marker must not be the pseudonym of a principal named {fabricated:?}"
        );
    }
    // It is tenant-scoped like every other actor value, so two organizations'
    // logs still cannot be joined on "the anonymous one".
    assert_ne!(
        row.actor_id_hash,
        ah_local_db::hash_unauthenticated_actor("some-other-org")
    );

    // (5) The row lives in THIS tenant's chain — the organization whose fleet
    // the caller tried to join — and a subsequent authenticated decision links
    // onto it rather than starting a chain beside it.
    assert_eq!(row.seq, 1);
    assert_eq!(
        row.prev_hash,
        ah_local_db::policy_decision_log::GENESIS_PREV_HASH.to_vec()
    );
    assert_eq!(log.verify_chain(ORG).await.expect("verify"), Ok(()));

    let allowed = mint_self_enroll(
        &state,
        &tenant_ctx,
        &member("user-alice", "viewer"),
        DEVICE_B,
    )
    .await;
    assert_eq!(
        allowed.status(),
        StatusCode::OK,
        "the anonymous denial must not have poisoned the tenant"
    );
    let rows = log.list_for_tenant(ORG).await.expect("read decision log");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].seq, 2);
    assert_eq!(
        rows[1].prev_hash, rows[0].event_hash,
        "the authenticated decision must link onto the anonymous one"
    );
    assert_ne!(
        rows[1].actor_id_hash, rows[0].actor_id_hash,
        "a real principal must never share the anonymous marker"
    );
    assert_eq!(log.verify_chain(ORG).await.expect("verify"), Ok(()));

    // (6) The marker is shared by every anonymous caller of this tenant, which
    // is safe only because it can never buy anything: the rate-limit counter
    // reads ALLOW rows, and an unauthenticated decision is always a deny.
    assert_eq!(
        log.count_allows_since(ORG, &row.actor_id_hash, "executor.self_enroll", 0)
            .await
            .expect("count"),
        0,
        "an unauthenticated denial must never count toward anyone's mint budget"
    );
}

// =============================================================================
// Rate limiting (the `403 self_enroll_forbidden` deliverable's companion)
// =============================================================================

/// The standard per-user mint rate limit refuses a burst with `429` and records
/// the refusal, while a different user in the same tenant is unaffected.
#[tokio::test]
async fn self_enroll_applies_the_per_user_mint_rate_limit() {
    const ORG: &str = "88888888-8888-4888-8888-888888888888";

    let mut config = ServerConfig::default();
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some(GATEWAY_URL.to_string());
    config.platform.self_enroll_mints_per_minute = Some(2);
    let state = MockServerDependencies::new(config).await.expect("mock deps").into_state();
    let tenant_ctx = tenant(ORG);
    let alice = member("user-alice", "viewer");

    // Two distinct devices so neither mint trips the idempotency conflict.
    assert_eq!(
        mint_self_enroll(&state, &tenant_ctx, &alice, DEVICE_A).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        mint_self_enroll(&state, &tenant_ctx, &alice, DEVICE_B).await.status(),
        StatusCode::OK
    );

    let limited = mint_self_enroll(
        &state,
        &tenant_ctx,
        &alice,
        "aaaaaaaabbbbbbbbccccccccdddddddd",
    )
    .await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    let (code, _) = error_detail(limited).await;
    assert_eq!(code, "self_enroll_rate_limited");

    // The limit is per user, not per tenant: a colleague is unaffected.
    assert_eq!(
        mint_self_enroll(
            &state,
            &tenant_ctx,
            &member("user-bob", "viewer"),
            "eeeeeeeeffffffff0000000011111111"
        )
        .await
        .status(),
        StatusCode::OK
    );

    // The refusal is on the record.
    let rows = PolicyDecisionLogStore::new(&state.db)
        .list_for_tenant(ORG)
        .await
        .expect("decision log");
    assert!(
        rows.iter().any(|row| row.reason_code == "self_enroll_rate_limited"),
        "a rate-limited mint must still produce a decision record"
    );
}

/// The endpoint refuses a device id that is not the §2.4.3 rendering, so a
/// caller cannot smuggle an arbitrary string into the derived executor id.
#[tokio::test]
async fn self_enroll_rejects_a_malformed_device_id() {
    let state = enrollment_state().await;
    let tenant_ctx = tenant("99999999-9999-4999-8999-999999999999");
    let alice = member("user-alice", "viewer");

    for malformed in [
        "",
        "not-hex",
        "9F2C4B7E1A3D5C8F0B6E2A4D7C9F1B3E", // uppercase
        "9f2c4b7e1a3d5c8f0b6e2a4d7c9f1b",   // too short
        "9f2c4b7e1a3d5c8f0b6e2a4d7c9f1b3e00",
        "../../etc/passwd",
    ] {
        let response = self_enroll(
            Extension(tenant_ctx.clone()),
            Extension(alice.clone()),
            State(state.clone()),
            HeaderMap::new(),
            Json(SelfEnrollRequest {
                device_id: malformed.to_string(),
                device_name: None,
                platform: None,
            }),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "device_id {malformed:?} must be rejected"
        );
    }
}

/// The owner binding survives SVID rotation: a rotated identity must not
/// silently promote a personal laptop into the org-wide pool.
#[tokio::test]
async fn self_enrolled_owner_binding_survives_svid_rotation() {
    const ORG: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let state = enrollment_state().await;
    let tenant_ctx = tenant(ORG);
    let alice = member("user-alice", "viewer");

    let (executor_id, svid) = mint_and_redeem(&state, &tenant_ctx, &alice, DEVICE_A).await;
    let service = state.enrollment_service.clone().expect("enrollment service");
    let rotated = ah_rest_server::handlers::executor_enrollment::rotate_svid_by_serial(
        &service,
        ORG,
        &svid.serial_hex,
    )
    .await
    .expect("rotate");
    // Rotation is tenant-qualified: another organization cannot rotate this
    // serial, which reads as unknown there.
    assert!(
        matches!(
            ah_rest_server::handlers::executor_enrollment::rotate_svid_by_serial(
                &service,
                "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
                &svid.serial_hex,
            )
            .await,
            Err(ah_rest_server::handlers::executor_enrollment::RotationError::UnknownSerial)
        ),
        "a foreign organization must not rotate this SVID"
    );

    let row = IssuedSvidStore::new(state.db.pool())
        .get_by_serial(&rotated.serial_hex)
        .await
        .expect("read rotated row")
        .expect("rotated row exists");
    assert_eq!(row.vm_id, executor_id);
    assert_eq!(
        row.owner_user_id.as_deref(),
        Some("user-alice"),
        "rotation must preserve the owner binding"
    );
}

/// A fresh database has the append-only decision log, which is what every
/// deployment gets: the migration, not a test fixture, creates it.
#[tokio::test]
async fn a_fresh_database_has_the_policy_decision_log() {
    let db = Database::open_in_memory().await.expect("open db");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM policy_decision_log")
        .fetch_one(db.pool())
        .await
        .expect("the migration must have created policy_decision_log");
    assert_eq!(count, 0);
}

/// An anonymous refusal on `executor.share` is a decision, and §3.4.1 says every
/// decision for a privileged verb — allow *and* deny — is on the record.
///
/// `share_executor` had the same hole `self_enroll` did: the "no authenticated
/// user" branch refused before a `DecisionContext` existed, so the one class of
/// caller most worth having evidence about was the one class that left none.
/// Sharing is the verb that widens who may be placed onto a machine, which makes
/// an unattributable attempt at it exactly the thing an operator would later go
/// looking for.
#[tokio::test]
async fn test_unauthenticated_share_denial_is_logged() {
    const ORG: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    const TARGET_EXECUTOR: &str = "byo-deadbeefdeadbeef-alice-mbp";
    const TEAM: &str = "team-platform";

    let mut config = ServerConfig::default();
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some(GATEWAY_URL.to_string());
    config.deployment_mode = ah_rest_server::DeploymentMode::MultiTenant;
    let state = MockServerDependencies::new(config).await.expect("mock deps").into_state();
    let tenant_ctx = tenant(ORG);
    let log = PolicyDecisionLogStore::new(&state.db);

    // A non-default policy version, so an assertion on it cannot be satisfied by
    // a hardcoded constant.
    OrgExecutorPolicyStore::new(&state.db)
        .set_self_enroll_allowed(ORG, true, "acme-fleet-policy", "v11", 0)
        .await
        .expect("set policy");

    let anonymous = AuthenticatedTenantPrincipal::default();
    assert_eq!(anonymous.user_id, None, "this test's premise");

    let denied = share_executor(
        Extension(tenant_ctx.clone()),
        Extension(anonymous),
        State(state.clone()),
        Path(TARGET_EXECUTOR.to_string()),
        HeaderMap::new(),
        Json(ShareExecutorRequest {
            team_id: TEAM.to_string(),
        }),
    )
    .await;

    // The wire contract is unchanged: an anonymous caller must not be able to
    // tell itself apart from an unauthorized one.
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let (code, _) = error_detail(denied).await;
    assert_eq!(code, "share_forbidden");

    let rows = log.list_for_tenant(ORG).await.expect("read decision log");
    assert_eq!(
        rows.len(),
        1,
        "an anonymous share refusal must still append exactly one row; got {rows:?}"
    );
    let row = &rows[0];

    assert_eq!(row.decision, PolicyDecisionOutcome::Deny);
    assert_eq!(row.verb, "executor.share");
    assert_eq!(
        row.reason_code, "share_unauthenticated",
        "the record may be more precise than the wire code, and here it must be"
    );
    assert_eq!(
        row.policy_version, "v11",
        "the row must pin the tenant's policy version, not a constant"
    );
    assert_eq!(
        row.executor_id.as_deref(),
        Some(TARGET_EXECUTOR),
        "the row must name the executor the caller tried to widen"
    );

    // The actor is a digest and is the tenant's "no principal" marker — not a
    // fabricated person, and not a raw value.
    assert_eq!(row.actor_id_hash.len(), 64);
    assert!(
        row.actor_id_hash.chars().all(|c| c.is_ascii_hexdigit()),
        "actor_id_hash must be a digest: {}",
        row.actor_id_hash
    );
    assert_eq!(
        row.actor_id_hash,
        ah_local_db::hash_unauthenticated_actor(ORG),
        "an unauthenticated denial must carry the tenant's anonymous marker"
    );
    for fabricated in ["", "anonymous", "unauthenticated", "none", "nobody"] {
        assert_ne!(
            row.actor_id_hash,
            ah_local_db::hash_actor(ORG, fabricated),
            "the marker must not collide with the pseudonym of a principal named {fabricated:?}"
        );
    }

    // Nothing the caller supplied appears in the clear.
    let serialized = format!("{row:?}");
    assert!(
        !serialized.contains(TEAM),
        "a raw caller-supplied value leaked into the decision row: {serialized}"
    );
}

/// An SVID renewal waits for a concurrent SQLite writer instead of failing
/// with `database is locked` (State-Persistence.md "Concurrency and Locking":
/// a transaction that will write must write first; Identity-Lifetimes.md §2).
///
/// On a SQLite file in WAL mode, a second connection holds the writer
/// (`BEGIN IMMEDIATE` and an uncommitted write) when the rotation starts, and
/// commits 200 ms later. A rotation whose transaction first reads the
/// issuance and only then takes the identity lock (a write on SQLite) cannot
/// be promoted to a writer: SQLite answers at once with `SQLITE_BUSY` (5),
/// without waiting on `busy_timeout`, or with `SQLITE_BUSY_SNAPSHOT` (517)
/// once the other writer has committed. The fleet hub answered such renewals
/// `500 store_error` after 8 ms to 3.7 s
/// (issues/2026-11-14-live-session-index-appends-and-svid-renewals-fail-with-database-is-locked.org).
#[tokio::test]
async fn an_svid_rotation_waits_for_a_concurrent_sqlite_writer() {
    const ORG: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    let dir = tempfile::tempdir().expect("dir");
    let url = ah_local_db::connection::sqlite_url_from_path(&dir.path().join("daemon.sqlite"))
        .expect("url");
    let db = std::sync::Arc::new(
        Database::open(&url, &ah_local_db::PoolConfig::default()).await.expect("db"),
    );
    let service = ah_rest_server::enrollment::EnrollmentService::new_for_tests(db.clone());
    let now = chrono::Utc::now().timestamp();
    let issued = ah_local_db::IssuedSvidRow {
        serial_hex: "0a0b0c0d".to_string(),
        tenant: ORG.to_string(),
        team_id: None,
        owner_user_id: None,
        project: None,
        vm_id: "vm-renewing".to_string(),
        spiffe_id: format!("spiffe://ah.local/ah/executor/{ORG}/vm-renewing"),
        issued_at: now - 60,
        expires_at: now + 3_600,
        revoked_at: None,
        session: None,
        managed: None,
    };
    IssuedSvidStore::new(db.pool())
        .record_issued(&issued)
        .await
        .expect("seed issuance");

    let mut writer = db.pool().acquire().await.expect("writer connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *writer)
        .await
        .expect("take the writer");
    sqlx::query("UPDATE issued_svids SET expires_at = expires_at WHERE serial_hex = '0a0b0c0d'")
        .execute(&mut *writer)
        .await
        .expect("uncommitted write");

    let started = std::time::Instant::now();
    let release_writer = async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        sqlx::query("COMMIT").execute(&mut *writer).await.expect("commit the writer");
    };
    let rotate_and_time = async {
        let rotated = ah_rest_server::handlers::executor_enrollment::rotate_svid_by_serial(
            &service,
            ORG,
            &issued.serial_hex,
        )
        .await;
        (rotated, started.elapsed())
    };
    let ((rotated, elapsed), ()) = tokio::join!(rotate_and_time, release_writer);
    let rotated = rotated.unwrap_or_else(|error| {
        panic!("the rotation must wait for the writer, not fail after {elapsed:?}: {error}")
    });
    assert!(
        elapsed >= std::time::Duration::from_millis(190),
        "the rotation finished after {elapsed:?}, before the writer committed"
    );
    drop(writer);
    let row = IssuedSvidStore::new(db.pool())
        .get_by_serial(&rotated.serial_hex)
        .await
        .expect("read the new issuance")
        .expect("the new issuance is recorded");
    assert_eq!(row.vm_id, issued.vm_id);
    assert_eq!(row.spiffe_id, issued.spiffe_id);
}

// =============================================================================
// Single-user fleet listing
// =============================================================================

/// The single-user owner is told its own self-enrolled machine is usable.
///
/// On a single-user hub the owner key and every named per-host key
/// authenticate as the deployment owner, with no user id, and the self-enroll
/// mint anchors the machine to the deployment's one principal. The fleet
/// listing must read that as the owner's own machine, as placement does
/// (Executor-Enrollment.md §2.4.5). The executor is known only from its
/// gateway lease here, never from the in-memory host registry, because that
/// is the arm that compared the bound owner against the raw caller and
/// answered `owned-by-another-principal`
/// (`issues/2026-11-17-a-single-user-hub-lists-the-owners-own-self-enrolled-executor-as-owned-by-another-principal.org`).
///
/// The control, a machine bound to an explicit other principal on the same
/// hub, shows the owner rule is still applied rather than switched off.
///
/// Both verdicts are then asked again with the two machines also in the host
/// registry, as a connected executor is: the verdict must be the gateway
/// owner's wherever the listing found the machine, or it moves between
/// machines as they drop out of the registry and come back.
#[tokio::test]
async fn test_single_user_owner_may_use_its_self_enrolled_executor_in_the_fleet_listing() {
    use ah_local_db::{
        DEFAULT_CELL_ID, ExecutorGatewayStore, IssuedSvidRow, ServerNodeStore, TeamContext,
    };
    use ah_rest_server::fleet_assignment::AvailableHost;
    use ah_rest_server::handlers::capabilities::{ExecutorsListQuery, list_executors};
    use axum::extract::Query;

    let mut config = ServerConfig::default();
    config.deployment_mode = ah_rest_server::config::DeploymentMode::SingleUser;
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some(GATEWAY_URL.to_string());
    let state = MockServerDependencies::new(config).await.expect("mock deps").into_state();
    let tenant_ctx = TenantContext::default();
    let org = tenant_ctx.org_id().as_str().to_string();
    // What the tenant middleware resolves for the owner key and for a named
    // key on a single-user deployment: the owner role, and no user id.
    let owner = AuthenticatedTenantPrincipal {
        user_id: None,
        role: Some("owner".to_string()),
    };

    // The owner's own machine, enrolled through the real mint and redemption
    // so the owner binding is the one production writes.
    let (own_machine, issued) = mint_and_redeem(&state, &tenant_ctx, &owner, DEVICE_A).await;
    // The premise: the mint bound the machine to the deployment's principal,
    // not to "nobody".
    let minted = IssuedSvidStore::new(state.db.pool())
        .get_by_serial(&issued.serial_hex)
        .await
        .expect("read the owner's machine's issuance")
        .expect("the owner's machine's issuance is recorded");
    assert_eq!(minted.owner_user_id.as_deref(), Some("single-user"));

    // The gateway node holding both leases.
    ServerNodeStore::new(state.db.pool())
        .register("gateway-test", "test", "internal-gateway-test")
        .await
        .expect("register the gateway node");
    let gateways = ExecutorGatewayStore::new(state.db.pool());
    gateways
        .claim_authorized(
            DEFAULT_CELL_ID,
            &own_machine,
            &org,
            "gateway-test",
            300,
            &issued.serial_hex,
        )
        .await
        .expect("claim the owner's machine's gateway lease");

    // The control: a machine on the same hub bound to somebody else.
    let foreign_machine = "byo-foreign-machine";
    let now = chrono::Utc::now().timestamp();
    IssuedSvidStore::new(state.db.pool())
        .record_issued(&IssuedSvidRow {
            serial_hex: "serial-foreign-machine".to_string(),
            tenant: org.clone(),
            team_id: None,
            owner_user_id: Some("user-someone-else".to_string()),
            project: None,
            vm_id: foreign_machine.to_string(),
            spiffe_id: format!("spiffe://example.test/ah/executor/{foreign_machine}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the foreign machine's issuance");
    gateways
        .claim_authorized(
            DEFAULT_CELL_ID,
            foreign_machine,
            &org,
            "gateway-test",
            300,
            "serial-foreign-machine",
        )
        .await
        .expect("claim the foreign machine's gateway lease");

    // The premise: neither machine is in the host registry, so the verdict
    // below is the gateway arm's.
    for id in [own_machine.as_str(), foreign_machine] {
        assert!(
            state.host_registry.get_all_hosts().iter().all(|host| host.name != id),
            "{id} must be known only from its gateway lease"
        );
    }

    // Asks the listing as the owner and checks both verdicts.
    let check = |stage: &'static str| {
        let state = state.clone();
        let tenant_ctx = tenant_ctx.clone();
        let owner = owner.clone();
        let own_machine = own_machine.clone();
        async move {
            let response = list_executors(
                Extension(tenant_ctx.clone()),
                Extension(TeamContext::new(tenant_ctx, None)),
                Extension(owner),
                State(state),
                Query(ExecutorsListQuery::default()),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK, "{stage}");
            let body: serde_json::Value = body_of(response).await;
            let entry = |id: &str| {
                let matching: Vec<serde_json::Value> = body["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .filter(|item| item["id"] == id)
                    .cloned()
                    .collect();
                assert_eq!(matching.len(), 1, "{stage}: {id} listed once: {body}");
                matching.into_iter().next().expect("one entry")
            };

            let own = entry(&own_machine);
            assert_eq!(
                own["source"], "auto",
                "{stage}: the premise: it is a self-enrolled machine: {own}"
            );
            assert_eq!(
                own["capabilities"]["entitled"], true,
                "{stage}: the single-user owner must be able to use the machine it enrolled: {own}"
            );
            assert!(
                own["capabilities"].get("entitlementReason").is_none(),
                "{stage}: a usable machine carries no refusal: {own}"
            );

            let foreign = entry(foreign_machine);
            assert_eq!(
                foreign["capabilities"]["entitled"], false,
                "{stage}: {foreign}"
            );
            assert_eq!(
                foreign["capabilities"]["entitlementReason"], "owned-by-another-principal",
                "{stage}: {foreign}"
            );
        }
    };
    check("known only from the gateway leases").await;

    // Connected: the fleet listener registers each machine in the host
    // registry when its `Hello` arrives.
    for id in [own_machine.as_str(), foreign_machine] {
        let mut host = AvailableHost::new(id.to_string(), ah_domain_types::OperatingSystem::Linux);
        host.org_id = Some(org.clone());
        state.host_registry.register(host);
    }
    check("also in the host registry").await;
}

// =============================================================================
// Issue 2026-11-18: superseded SVIDs and the unrecoverable 409
// =============================================================================

/// The issue both tests below reproduce.
const SUPERSEDED_SVIDS_ISSUE: &str = "issues/2026-11-18-superseded-executor-svids-are-never-retired-and-a-device-that-loses-its-identity-files-is-refused-409-enrollment-already-active-forever.org";

/// How far beyond "now" an unrevoked serial must stay valid to count as a
/// live, long-lived identity. A fix may keep a superseded serial alive for a
/// bounded grace period instead of revoking it at once; a serial cut to
/// expire within this window is not counted. With the hub's default
/// lifetime every serial is valid until year 9999, far beyond it.
const RETIREMENT_GRACE_SECS: i64 = 3600;

/// The serials of `executor_id` in `org_id` that are unrevoked and still valid
/// past the retirement grace window, in issuance order.
async fn long_lived_serials(state: &AppState, org_id: &str, executor_id: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT serial_hex FROM issued_svids
         WHERE tenant = ? AND vm_id = ? AND revoked_at IS NULL AND expires_at > ?
         ORDER BY issued_at, serial_hex",
    )
    .bind(org_id)
    .bind(executor_id)
    .bind(chrono::Utc::now().timestamp() + RETIREMENT_GRACE_SECS)
    .fetch_all(state.db.pool())
    .await
    .expect("list live serials")
}

/// Renew `svid` through the real `POST /executors/enroll` handler with
/// `method = "svid_renewal"`, signing the renewal statement with the SVID's own
/// key exactly as the enrollment daemon does
/// (`ah_cli::server::svid_renewal::RenewableIdentity::renew`).
async fn renew_through_hub(state: &AppState, svid: &EnrollResponse) -> EnrollResponse {
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    let key = rustls_pemfile::private_key(&mut svid.key_pem.as_bytes())
        .expect("decode the SVID key")
        .expect("the enrollment response carries a private key");
    let signed_at = chrono::Utc::now().timestamp();
    let signature = ah_executor_control_proto::svid_renewal::sign(
        key.secret_der(),
        &svid.serial_hex,
        &svid.org_id,
        signed_at,
    )
    .expect("sign the renewal statement");
    let response = enroll(
        State(state.clone()),
        Json(EnrollRequest {
            method: ah_executor_control_proto::svid_renewal::SVID_RENEWAL_METHOD.to_string(),
            proof: serde_json::json!({
                "cert_pem": svid.cert_pem,
                "org_id": svid.org_id,
                "signed_at": signed_at,
                "signature": B64.encode(signature),
            }),
            vm_id_hint: None,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "renewing serial {} must succeed",
        svid.serial_hex
    );
    body_of(response).await
}

/// Issue 2026-11-18 (Expected 2), see [`SUPERSEDED_SVIDS_ISSUE`]: a device that
/// lost its identity files can be enrolled again by its own owner.
///
/// The device self-enrolls and redeems, then loses its certificate and key (the
/// test discards the issued material) and asks again as the same device,
/// stating `replace_existing` (the issue's proposed field; serde ignores it
/// today, so the request is what a fixed daemon would send). Expected: a fresh
/// capability whose redemption keeps the same `executor_id` and retires the
/// lost serial. Fails today for the stated reason: the hub answers `409
/// enrollment_already_active` because the lost serial is still valid (it never
/// expires), and nothing short of an operator's revoke clears it.
#[tokio::test]
#[ignore = "fails until issues/2026-11-18-superseded-executor-svids-are-never-retired-and-a-device-that-loses-its-identity-files-is-refused-409-enrollment-already-active-forever.org is fixed"]
async fn test_owner_recovers_a_device_that_lost_its_identity() {
    let mut log = FailureLog::new("executor_self_enroll", "owner-recovers-lost-identity");
    log.record(format_args!("issue: {SUPERSEDED_SVIDS_ISSUE}"));
    let state = enrollment_state().await;
    let tenant_ctx = tenant("a1a1a1a1-1111-4111-8111-111111111111");
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    // A member role: it holds `executor.self_enroll` but not
    // `ManageExecutors`, so it cannot revoke its own executor either.
    let alice = member("user-alice", "viewer");

    let (executor_id, lost) = mint_and_redeem(&state, &tenant_ctx, &alice, DEVICE_A).await;
    log.record(format_args!(
        "enrolled {executor_id} with serial {} (notAfter {})",
        lost.serial_hex, lost.not_after_unix
    ));
    // The device loses its identity directory. Nothing of `lost` is used again
    // except its serial, to check the hub's view of it.
    let lost_serial = lost.serial_hex.clone();
    drop(lost);

    let reclaim = |principal: AuthenticatedTenantPrincipal| {
        let state = state.clone();
        let tenant_ctx = tenant_ctx.clone();
        async move {
            let request: SelfEnrollRequest = serde_json::from_value(serde_json::json!({
                "device_id": DEVICE_A,
                "device_name": "alice-mbp",
                "replace_existing": true,
            }))
            .expect("self-enroll request");
            self_enroll(
                Extension(tenant_ctx),
                Extension(principal),
                State(state),
                HeaderMap::new(),
                Json(request),
            )
            .await
        }
    };

    // Guard that must keep holding after the fix: replacement is the owner's
    // alone. Another member of the same organization cannot take the device.
    let takeover = reclaim(member("user-mallory", "viewer")).await;
    log.record(format_args!("other principal: {}", takeover.status()));
    assert_eq!(
        takeover.status(),
        StatusCode::FORBIDDEN,
        "another principal must never replace this device's identity"
    );

    let recovered = reclaim(alice.clone()).await;
    let status = recovered.status();
    let bytes = axum::body::to_bytes(recovered.into_body(), usize::MAX).await.expect("body");
    log.record(format_args!(
        "owner reclaim: {status} {}",
        String::from_utf8_lossy(&bytes)
    ));
    assert_eq!(
        status,
        StatusCode::OK,
        "the owner of a device that lost its identity must get a fresh capability, not a \
         permanent refusal; got {status} {} ({SUPERSEDED_SVIDS_ISSUE})",
        String::from_utf8_lossy(&bytes)
    );
    let minted: MintBootstrapTokenResponse =
        serde_json::from_slice(&bytes).expect("decode the reclaim capability");
    assert_eq!(
        minted.executor_id, executor_id,
        "a reclaimed device keeps its executor row"
    );

    let redeemed = enroll(
        State(state.clone()),
        Json(EnrollRequest {
            method: "jwt_token".to_string(),
            proof: serde_json::json!({ "token": minted.bootstrap_token }),
            vm_id_hint: Some(minted.executor_id.clone()),
        }),
    )
    .await;
    assert_eq!(
        redeemed.status(),
        StatusCode::OK,
        "the reclaim capability redeems"
    );
    let fresh: EnrollResponse = body_of(redeemed).await;
    assert_eq!(fresh.vm_id, executor_id);

    let lost_row = IssuedSvidStore::new(state.db.pool())
        .get_by_serial(&lost_serial)
        .await
        .expect("read the lost serial")
        .expect("the lost serial is recorded");
    log.record(format_args!("lost serial row after reclaim: {lost_row:?}"));
    assert!(
        lost_row.revoked_at.is_some(),
        "the serial whose key the device lost must be retired by the replacement"
    );
    let live = long_lived_serials(&state, &org_id, &executor_id).await;
    log.record(format_args!("live serials after reclaim: {live:?}"));
    assert_eq!(
        live,
        vec![fresh.serial_hex.clone()],
        "only the replacement serial stays live"
    );
}

/// Issue 2026-11-18 (Expected 1), see [`SUPERSEDED_SVIDS_ISSUE`]: a serial is
/// retired once the serial that superseded it has been used.
///
/// A self-enrolled executor renews A → B, then renews again from B → C through
/// the real `svid_renewal` handler. The renewal signed with B proves the holder
/// received B, so A has no further use. Expected: A is retired, and at most the
/// newest serial and the one it replaced stay live. Fails today for the stated
/// reason: no issuance path revokes earlier rows and the hub's default lifetime
/// never expires them, so all three serials stay live and the set keeps
/// growing with every issuance.
#[tokio::test]
#[ignore = "fails until issues/2026-11-18-superseded-executor-svids-are-never-retired-and-a-device-that-loses-its-identity-files-is-refused-409-enrollment-already-active-forever.org is fixed"]
async fn test_renewal_retires_the_serial_its_successor_superseded() {
    let mut log = FailureLog::new("executor_self_enroll", "renewal-retires-superseded");
    log.record(format_args!("issue: {SUPERSEDED_SVIDS_ISSUE}"));
    let state = enrollment_state().await;
    let tenant_ctx = tenant("b2b2b2b2-2222-4222-8222-222222222222");
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let alice = member("user-alice", "viewer");

    let (executor_id, a) = mint_and_redeem(&state, &tenant_ctx, &alice, DEVICE_A).await;
    let b = renew_through_hub(&state, &a).await;
    let c = renew_through_hub(&state, &b).await;
    log.record(format_args!(
        "{executor_id}: A={} (notAfter {}), B={}, C={}",
        a.serial_hex, a.not_after_unix, b.serial_hex, c.serial_hex
    ));
    assert_eq!(c.vm_id, executor_id, "a renewal keeps the executor id");

    let live = long_lived_serials(&state, &org_id, &executor_id).await;
    log.record(format_args!("live serials: {live:?}"));
    assert!(
        !live.contains(&a.serial_hex),
        "serial A was superseded by B, and B has been used (it signed the renewal to C), \
         so A must be retired; live serials: {live:?} ({SUPERSEDED_SVIDS_ISSUE})"
    );
    assert!(
        live.len() <= 2,
        "at most the newest serial and the one it replaced may stay live; got {} ({live:?})",
        live.len()
    );
    assert!(live.contains(&c.serial_hex), "the newest serial stays live");
}
