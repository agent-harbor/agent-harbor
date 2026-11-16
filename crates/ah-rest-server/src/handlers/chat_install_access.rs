// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authorization shared by the chat / forge integration handlers.
//!
//! Two checks live here because the install lifecycle has two distinct
//! authorization questions:
//!
//! - [`require_install`] answers "may this caller act on an existing
//!   installation?" (revocation, metrics, admin mutations).
//! - [`require_org_access`] answers "may this caller start an install
//!   *for this tenant*?" — the check an install-redirect needs before
//!   it mints a `state` that binds a future credential write to a
//!   tenant.

use crate::{error::ServerError, state::AppState};
use ah_bot_manager::ChatOrgInstall;
use ah_local_db::{TenantContext, TenantId};

/// Resolve an installation only within the authenticated tenant and the route's
/// network. Check before using stored credentials or stopping a worker, not just
/// before the database mutation. Missing and inaccessible IDs look identical.
/// Installation tenant and network are immutable in the store.
pub(super) async fn require_install(
    state: &AppState,
    tenant: &TenantContext,
    network: &str,
    id: i64,
) -> Result<ChatOrgInstall, ServerError> {
    // The lookup runs in the tenant's own signed transaction on the hosted
    // plane (`ChatOrgInstallStore::get_in_org`), so another organization's
    // install is never read, and is `None` exactly like a missing one.
    state
        .chat_org_installs
        .get_in_org(tenant.org_id().as_str(), id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.get_in_org: {e}")))?
        .filter(|install| {
            install.org_id == tenant.org_id().as_str() && install.channel_type == network
        })
        .ok_or_else(|| ServerError::NotFound("chat installation not found".to_string()))
}

/// Authorize the request's principal to act for `requested_org_id`, and
/// return the validated tenant id.
///
/// The install-redirect handlers accept the target tenant as a request
/// parameter so a single OAuth app can serve every tenant. That
/// parameter is attacker-controlled, and whatever it names ends up
/// owning — and holding the DEK for — the credential the install
/// callback stores. It must therefore be checked against the tenant the
/// tenant middleware resolved from the caller's credential, never
/// trusted on its own.
///
/// Returns `Forbidden` on mismatch (the caller is authenticated but not
/// for this tenant) and `BadRequest` when the parameter is not a valid
/// tenant id.
pub(super) fn require_org_access(
    tenant: &TenantContext,
    requested_org_id: &str,
) -> Result<TenantId, ServerError> {
    let requested = TenantId::new(requested_org_id.trim())
        .map_err(|e| ServerError::BadRequest(format!("invalid org_id: {e}")))?;
    if requested.as_str() != tenant.org_id().as_str() {
        return Err(ServerError::Forbidden(format!(
            "org_id '{}' does not match the authenticated tenant '{}'",
            requested.as_str(),
            tenant.org_id().as_str()
        )));
    }
    Ok(requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
    const ORG_B: &str = "22222222-2222-4222-8222-222222222222";

    fn ctx(org: &str) -> TenantContext {
        TenantContext::new(TenantId::new(org).expect("tenant id"))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn own_tenant_is_authorized() {
        let tenant = ctx(ORG_A);
        assert_eq!(
            require_org_access(&tenant, ORG_A).expect("own tenant").as_str(),
            ORG_A
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn surrounding_whitespace_does_not_smuggle_a_tenant() {
        let tenant = ctx(ORG_A);
        assert_eq!(
            require_org_access(&tenant, &format!("  {ORG_A}  ")).expect("trimmed").as_str(),
            ORG_A
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn foreign_tenant_is_forbidden() {
        let tenant = ctx(ORG_A);
        assert!(matches!(
            require_org_access(&tenant, ORG_B),
            Err(ServerError::Forbidden(_))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn malformed_tenant_is_a_bad_request() {
        let tenant = ctx(ORG_A);
        assert!(matches!(
            require_org_access(&tenant, "not-a-uuid"),
            Err(ServerError::BadRequest(_))
        ));
        assert!(matches!(
            require_org_access(&tenant, ""),
            Err(ServerError::BadRequest(_))
        ));
    }
}
