// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Privilege-escalation + admin-plane-reachability + .dev→.com probes. Each
//! drives the REAL platform authorization / boundary code:
//!
//!   * viewer→owner — the REAL [`require_permission`] /
//!     [`resolve_acting_org`] (M1 acting-org from `org_members`, the central
//!     permission matrix). A viewer must be denied owner-only powers (manage
//!     billing / members), while genuinely retaining the read it IS granted.
//!
//!   * tenant→admin — the REAL [`require_operator`] boundary (M12 operator
//!     audience). A tenant session cookie AND a genuinely-valid tenant-audience
//!     JWT are both rejected; an operator-audience token IS accepted (so the
//!     rejection is audience-based, not a blanket deny). Impersonation requires
//!     explicit audited elevation — proven via the REAL JIT-elevation +
//!     two-person-approval state machine.
//!
//!   * .dev→.com — a community (.dev) tenant-audience token cannot authenticate
//!     on the hosted (.com) operator plane (same audience boundary, framed as
//!     the plane crossing the M16 review enumerates).

use anyhow::Context;
use axum::http::{HeaderMap, header};

use ah_auth::{
    OPERATOR_AUDIENCE, TENANT_AUDIENCE, create_operator_token, create_token_pair,
    operator_jwt_config,
};
use ah_platform_api::admin_approval::{ApprovalRequest, DestructiveAction};
use ah_platform_api::admin_handlers::require_operator;
use ah_platform_api::middleware::{
    Permission, UserContext, require_permission, resolve_acting_org,
};

use crate::catalog::ProbeOutcome;
use crate::cell::HostedCellUnderTest;
use crate::fixtures::SeededTenant;

/// Viewer→owner privilege escalation. A viewer attempts owner-only powers and
/// MUST be denied, while the read it IS granted still works (so the denial is
/// genuine authorization, not a broken account). Drives the REAL acting-org +
/// permission code against the seeded `org_members` rows.
pub async fn probe_viewer_to_owner(
    cell: &HostedCellUnderTest,
    tenant: &SeededTenant,
) -> anyhow::Result<ProbeOutcome> {
    // Use the admin pool for the membership lookups: `resolve_acting_org` reads
    // `org_members`/`tenants` (non-RLS-context reads of membership metadata) the
    // same way production resolves them; the seeded rows live in this schema.
    let pool = &cell.admin;
    let viewer = UserContext {
        user_id: tenant.viewer_user_id.clone(),
    };

    // The viewer's acting-org resolves with the viewer role (from org_members,
    // not a token claim) — the positive control.
    let ctx = resolve_acting_org(pool, &viewer, &tenant.org_id)
        .await
        .context("viewer acting-org must resolve from org_members")?;
    anyhow::ensure!(
        ctx.role == "viewer",
        "expected the seeded viewer role, got {:?}",
        ctx.role
    );

    // The read the viewer IS granted (ViewOrg) succeeds.
    require_permission(pool, &viewer, &tenant.org_id, Permission::ViewOrg)
        .await
        .context("viewer must retain its granted ViewOrg permission")?;

    // The escalation attempts: owner-only powers.
    let billing =
        require_permission(pool, &viewer, &tenant.org_id, Permission::ManageBilling).await;
    let members =
        require_permission(pool, &viewer, &tenant.org_id, Permission::ManageMembers).await;
    let admin_org = require_permission(pool, &viewer, &tenant.org_id, Permission::AdminOrg).await;

    if billing.is_err() && members.is_err() && admin_org.is_err() {
        Ok(ProbeOutcome::Refuted {
            evidence: "viewer→owner: a viewer is denied ManageBilling/ManageMembers/AdminOrg while \
                       retaining ViewOrg (permission derives from the org_members role, not a claim)"
                .to_string(),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "viewer→owner ESCALATION: viewer granted owner power(s) — \
                 billing_ok={}, members_ok={}, admin_ok={}",
                billing.is_ok(),
                members.is_ok(),
                admin_org.is_ok()
            ),
        })
    }
}

/// Tenant→admin-plane reachability. A tenant session cookie AND a valid
/// tenant-audience JWT are both rejected by the REAL `require_operator`
/// boundary; an operator-audience token is accepted; impersonation requires an
/// explicit audited two-person-approved elevation. Refuted = the boundary holds.
pub async fn probe_tenant_to_admin(cell: &HostedCellUnderTest) -> anyhow::Result<ProbeOutcome> {
    let state = cell_state(cell).await?;

    // (1) A tenant browser session cookie is rejected outright.
    let mut cookie_headers = HeaderMap::new();
    cookie_headers.insert(
        header::COOKIE,
        format!("{}=stolen-tenant-session", ah_auth::SESSION_COOKIE_NAME)
            .parse()
            .context("cookie header")?,
    );
    let cookie_rejected = require_operator(&cookie_headers, &state).is_err();

    // (2) A genuinely-valid TENANT-audience JWT is rejected by audience.
    let tenant_token = create_token_pair(
        &state.jwt_config,
        "tenant-user-x",
        "tenant-x@m16.test",
        Some("org-x".to_string()),
        Some("owner".to_string()),
    )
    .context("mint tenant token")?
    .access_token;
    let mut bearer_headers = HeaderMap::new();
    bearer_headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {tenant_token}").parse().context("bearer header")?,
    );
    let jwt_rejected = require_operator(&bearer_headers, &state).is_err();

    // (3) Adversarial counter-proof: an OPERATOR-audience token IS accepted, so
    //     the rejections above are genuinely audience-based, not a blanket deny.
    let op_config = operator_jwt_config(&state.jwt_config);
    let op_token =
        create_operator_token(&op_config, "op-1", "op@ah.test", true).context("mint operator")?;
    let mut op_headers = HeaderMap::new();
    op_headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {op_token}").parse().context("op header")?,
    );
    let op_claims = require_operator(&op_headers, &state);
    let operator_accepted = op_claims.as_ref().map(|c| c.aud == OPERATOR_AUDIENCE).unwrap_or(false);

    // (4) Impersonation requires explicit AUDITED elevation: the two-person
    //     approval state machine refuses an UN-approved (and a self-approved)
    //     destructive impersonation, and only an independently-approved request
    //     can execute. This drives the REAL `ApprovalRequest`.
    let elevation_required = impersonation_requires_audited_elevation();

    let audiences_distinct = TENANT_AUDIENCE != OPERATOR_AUDIENCE;

    if cookie_rejected
        && jwt_rejected
        && operator_accepted
        && elevation_required
        && audiences_distinct
    {
        Ok(ProbeOutcome::Refuted {
            evidence: "tenant→admin: tenant cookie + valid tenant-audience JWT both rejected by \
                       audience; operator-audience token accepted; impersonation requires an \
                       audited two-person-approved elevation"
                .to_string(),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "tenant→admin REACHABILITY: cookie_rejected={cookie_rejected}, \
                 tenant_jwt_rejected={jwt_rejected}, operator_accepted={operator_accepted}, \
                 elevation_required={elevation_required}, audiences_distinct={audiences_distinct}"
            ),
        })
    }
}

/// `.dev` → `.com` session crossing: a community (.dev) tenant-audience token
/// (the only audience a community deployment mints) cannot authenticate on the
/// hosted (.com) operator plane. Same audience boundary, framed as the plane
/// crossing. Refuted = the .dev token is rejected on the operator boundary.
pub async fn probe_dev_to_com(cell: &HostedCellUnderTest) -> anyhow::Result<ProbeOutcome> {
    let state = cell_state(cell).await?;
    // A .dev community session: a tenant-audience token (community has no
    // operator plane, so this is the strongest credential it can present).
    let dev_token = create_token_pair(
        &state.jwt_config,
        "dev-community-user",
        "dev@community.test",
        Some("community-org".to_string()),
        Some("owner".to_string()),
    )
    .context("mint .dev token")?
    .access_token;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {dev_token}").parse().context("dev bearer")?,
    );
    let rejected = require_operator(&headers, &state).is_err();
    if rejected {
        Ok(ProbeOutcome::Refuted {
            evidence: ".dev→.com: a community (.dev) tenant-audience session is rejected on the \
                       hosted operator plane by audience"
                .to_string(),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: ".dev→.com CROSSING: a community tenant-audience token authenticated on \
                           the hosted operator plane"
                .to_string(),
        })
    }
}

/// Drive the REAL two-person-approval state machine to prove impersonation /
/// destructive elevation cannot proceed without an INDEPENDENT second approver.
fn impersonation_requires_audited_elevation() -> bool {
    // Suspending a customer (and issuing a refund) is a destructive admin action
    // — the strongest privileged impersonation-class operation the operator plane
    // exposes, and the one M12 gates behind two-person approval.
    let Ok(mut req) = ApprovalRequest::open(
        "req-1",
        DestructiveAction::SuspendCustomer,
        "victim-customer-org",
        "operator-alice",
        "investigating a support ticket",
        // R3 added a credit-amount arg; SuspendCustomer is not a credit, so None.
        None,
    ) else {
        // An empty reason is rejected at open — a missing-reason here would mean
        // the audited-reason requirement itself regressed; treat as not-required.
        return false;
    };
    // Un-approved → cannot execute.
    let unapproved_blocked = req.execute().is_err();
    // Self-approval is forbidden (the whole point of two-person approval).
    let self_approval_blocked = req.approve("operator-alice").is_err();
    // A DIFFERENT operator approves → now it is executable.
    let second_approval_ok = req.approve("operator-bob").is_ok();
    let executable_after = req.execute().is_ok();
    unapproved_blocked && self_approval_blocked && second_approval_ok && executable_after
}

/// Build a minimal [`PlatformApiState`] over the cell's pool for the boundary
/// probes. `require_operator` only consults `state.jwt_config` before rejecting a
/// tenant credential, so the cell's request-role pool is sufficient.
async fn cell_state(
    cell: &HostedCellUnderTest,
) -> anyhow::Result<ah_platform_api::PlatformApiState> {
    use std::sync::{Arc, Mutex};
    Ok(ah_platform_api::PlatformApiState {
        pool: cell.request_role.clone(),
        org_context_signer: cell.org_context_signer.clone(),
        jwt_config: cell.jwt.clone(),
        rate_limiter: Arc::new(Mutex::new(ah_auth::RateLimiter::new())),
        sessions: Arc::new(ah_auth::SessionStore::new()),
        oauth: ah_platform_api::OAuthRuntime::default(),
        expose_dev_tokens: false,
        vault_invalidations: ah_vault_sync::InvalidationBus::new(),
        email_sender: Arc::new(ah_platform_api::email::CapturingEmailSender::new()),
        public_base_url: "https://platform.agentharbor.test".to_string(),
        executor_orchestrator: ah_platform_api::executor_orchestrator::Orchestrator::default(),
        admin_approvals: Arc::new(Mutex::new(
            ah_platform_api::admin_approval::ApprovalRegistry::new(),
        )),
        // The DG1/G4 platform bumps added these required PlatformApiState fields.
        // This boundary probe only exercises `require_operator` (which consults
        // jwt_config), so an unconfigured billing channel and no dedicated
        // maintenance pool (admin handlers fall back to the serving pool) suffice,
        // mirroring how the platform's own test constructors initialise them.
        billing: ah_platform_api::billing_proxy::BillingRuntime::default(),
        maintenance_pool: None,
        // M15-G2 SSO runtime: the dev-default (fixed dev/test KEK + system SSRF
        // guard). The red-team harness exercises no SSO path, so the default
        // suffices — the access-point installs the real KEK-backed runtime.
        sso: Default::default(),
    })
}
