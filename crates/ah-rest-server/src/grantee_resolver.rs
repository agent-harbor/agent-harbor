// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side grantee / caller authorization resolver (org-context M3, Stage 2).
//!
//! This module replaces the request-header seam that `handlers::sharing` used to
//! read the caller's workspace role and the grantee's org-context authority from
//! (`x-ah-workspace-role`, `x-ah-authenticated`, `x-ah-bound-identity`,
//! `x-ah-task-steer`). Those headers were an explicit stand-in for a real
//! identity resolver; this seam is that resolver.
//!
//! The [`GranteeResolver`] trait mirrors the async-seam precedent
//! [`crate::share_metering::GranteeSsoGate`]: an `async_trait` object stored on
//! [`crate::state::AppState`] and invoked from the share handlers. The production
//! [`DefaultGranteeResolver`] binds the decision to the **authenticated
//! principal** ([`Claims`]) plus the workspace's `.ah/org/org.toml`
//! (`ah-org-context`) and the DB chat-binding table — it reads **no** request
//! headers.
//!
//! [`HeaderGranteeResolver`] is the interim, test-only resolver that reproduces
//! the old header behavior so the existing `session_sharing_*` tests keep passing
//! this stage (the header code in `sharing.rs` is not deleted until Stage 4). It
//! is compiled only under `#[cfg(any(test, feature = "dev-headers"))]`.

use std::path::Path;
use std::sync::Arc;

use ah_local_db::{DEFAULT_TENANT_ID, Database, TenantContext};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use axum::http::HeaderMap;

use crate::auth::Claims;

/// Resolve a request's **caller workspace role** (mint authority) and the
/// **grantee's org-context authority** from the authenticated principal, the
/// tenant, the target project, and the session's workspace root.
///
/// The returned [`WorkspaceRole`] feeds the unchanged
/// [`WorkspaceRole::can_mint_share`] gate; the returned
/// [`OrgContextAuthority2`] feeds the unchanged
/// [`ah_rest_api_contract::sharing::effective_capability`] (via
/// [`OrgContextAuthority2::to_org_authority`]).
///
/// `headers` is threaded through only for the interim
/// [`HeaderGranteeResolver`]; the production [`DefaultGranteeResolver`] ignores
/// it entirely.
#[async_trait::async_trait]
pub trait GranteeResolver: Send + Sync {
    /// Resolve `(caller_role, grantee_authority)` for one share request.
    async fn resolve(
        &self,
        principal: Option<&Claims>,
        tenant: &TenantContext,
        project: Option<&str>,
        workspace_root: Option<&Path>,
        headers: &HeaderMap,
    ) -> (WorkspaceRole, OrgContextAuthority2);
}

/// The fail-closed default: an unauthenticated, unbound `viewer`. Its authority
/// caps every capability at `view` and it cannot mint.
fn fail_closed_viewer() -> (WorkspaceRole, OrgContextAuthority2) {
    (
        WorkspaceRole::Viewer,
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Viewer,
            authenticated: false,
            bound_identity: false,
            grants: Default::default(),
            wildcard: false,
        },
    )
}

/// Production resolver: binds authorization to the authenticated principal and
/// the workspace's `.ah/org/org.toml` (+ DB chat bindings). Reads **no** headers.
pub struct DefaultGranteeResolver {
    db: Arc<Database>,
}

impl DefaultGranteeResolver {
    /// Construct a resolver backed by `db` (used only for the chat-binding
    /// fallback lookup).
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// The principal's active chat bindings as `(channel_type, platform_user_id)`
    /// pairs, scoped to the request's tenant. A lookup failure logs and yields an
    /// empty set (fail-closed: no binding match rather than an error).
    async fn binding_pairs(&self, sub: &str, tenant: &TenantContext) -> Vec<(String, String)> {
        let store = ah_bot_manager::ChatBindingStore::new(self.db.clone());
        match store.list_for_user(sub, None, Some(tenant.tenant_id().as_str())).await {
            Ok(rows) => rows
                .into_iter()
                .filter(|b| b.is_active())
                .map(|b| (b.channel_type, b.platform_user_id))
                .collect(),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "grantee resolver: chat-binding lookup failed; treating as no binding"
                );
                Vec::new()
            }
        }
    }
}

/// Derive an authority from JWT `roles` when a workspace has **no** `.ah/org/`
/// (org context is absent but the principal is still authenticated).
///
/// - a role containing `task.steer` or the `*` wildcard ⇒ Operator, holds
///   `task.steer`, authenticated + bound;
/// - any (non-empty) role present ⇒ Viewer, authenticated + bound;
/// - otherwise ⇒ Viewer, authenticated but unbound.
fn authority_from_roles(roles: &[String]) -> OrgContextAuthority2 {
    let holds_steer = roles.iter().any(|r| r.contains("task.steer") || r.contains('*'));
    if holds_steer {
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Operator,
            authenticated: true,
            bound_identity: true,
            grants: [RequestCategory::TaskSteer].into_iter().collect(),
            wildcard: false,
        }
    } else if roles.iter().any(|r| !r.is_empty()) {
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Viewer,
            authenticated: true,
            bound_identity: true,
            grants: Default::default(),
            wildcard: false,
        }
    } else {
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Viewer,
            authenticated: true,
            bound_identity: false,
            grants: Default::default(),
            wildcard: false,
        }
    }
}

#[async_trait::async_trait]
impl GranteeResolver for DefaultGranteeResolver {
    async fn resolve(
        &self,
        principal: Option<&Claims>,
        tenant: &TenantContext,
        project: Option<&str>,
        workspace_root: Option<&Path>,
        _headers: &HeaderMap,
    ) -> (WorkspaceRole, OrgContextAuthority2) {
        // 1. Solo / out-of-box OSS default: the single-user default tenant with no
        //    authenticated principal owns its own sessions and holds every grant
        //    (`Organizational-Context.md` — solo developer). Preserves drive+mint.
        if tenant.tenant_id().as_str() == DEFAULT_TENANT_ID && principal.is_none() {
            let auth = OrgContextAuthority2::unrestricted();
            return (auth.workspace_role, auth);
        }

        // 3. A real tenant with no authenticated principal ⇒ fail-closed viewer.
        let Some(claims) = principal else {
            return fail_closed_viewer();
        };

        // 2. Authenticated: resolve against the workspace's org context.
        let loaded = match workspace_root {
            Some(root) => match ah_org_context::load_for_workspace(root) {
                Ok(loaded) => loaded,
                Err(err) => {
                    // A broken / unreadable org.toml must NOT open access: log and
                    // fail closed rather than surfacing a 500.
                    tracing::warn!(
                        error = %err,
                        "grantee resolver: failed to load org context; failing closed to viewer"
                    );
                    return fail_closed_viewer();
                }
            },
            // No workspace root to load from ⇒ no org context in scope.
            None => None,
        };

        match loaded {
            Some(org) => {
                // Primary identity match by account, then the chat-binding fallback.
                let person: Option<String> =
                    org.person_for_account(&claims.sub).map(str::to_string);
                let person = match person {
                    Some(p) => Some(p),
                    None => {
                        let pairs = self.binding_pairs(&claims.sub, tenant).await;
                        org.person_for_bindings(&pairs).map(str::to_string)
                    }
                };
                let project = project.or(claims.project_id.as_deref());
                // An unresolved person yields the unknown-person Viewer/unbound
                // authority from `resolve`.
                let auth = org.resolve(person.as_deref().unwrap_or(""), project);
                (auth.workspace_role, auth)
            }
            // No org.toml: derive the authority from the JWT roles.
            None => {
                let auth = authority_from_roles(&claims.roles);
                (auth.workspace_role, auth)
            }
        }
    }
}

// ── Interim test-only header resolver ────────────────────────────────────────
//
// Reproduces the pre-Stage-2 `caller_role` / `grantee_authority` header reading
// so the existing `session_sharing_*` tests (which drive the handlers with an
// `x-ah-*` `HeaderMap`, over HTTP or directly) keep passing while the header
// code in `sharing.rs` awaits deletion in Stage 4. Compiled only for tests /
// the `dev-headers` feature; production wiring never installs it.

/// Interim resolver that reads the caller role and grantee authority from the
/// legacy `x-ah-*` request headers. Test/dev only.
#[cfg(any(test, feature = "dev-headers"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct HeaderGranteeResolver;

#[cfg(any(test, feature = "dev-headers"))]
impl HeaderGranteeResolver {
    /// Construct the interim header resolver.
    pub fn new() -> Self {
        Self
    }
}

#[cfg(any(test, feature = "dev-headers"))]
fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

#[cfg(any(test, feature = "dev-headers"))]
fn header_bool(headers: &HeaderMap, name: &str) -> bool {
    header_str(headers, name).is_some_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("yes")
    })
}

#[cfg(any(test, feature = "dev-headers"))]
#[async_trait::async_trait]
impl GranteeResolver for HeaderGranteeResolver {
    async fn resolve(
        &self,
        _principal: Option<&Claims>,
        _tenant: &TenantContext,
        _project: Option<&str>,
        _workspace_root: Option<&Path>,
        headers: &HeaderMap,
    ) -> (WorkspaceRole, OrgContextAuthority2) {
        // Caller workspace role (default `owner`; an unparseable value degrades to
        // `owner`, matching the pre-Stage-2 default-when-absent behavior).
        let role = match header_str(headers, "x-ah-workspace-role") {
            None => WorkspaceRole::Owner,
            Some(raw) => WorkspaceRole::parse(raw).unwrap_or(WorkspaceRole::Owner),
        };

        // Grantee org-context authority from the three bool headers. `holds` maps
        // through `grants.contains(TaskSteer)`, so `to_org_authority()` yields the
        // same `OrgContextAuthority` the old `grantee_authority(headers)` did.
        let steer = header_bool(headers, "x-ah-task-steer");
        let authority = OrgContextAuthority2 {
            workspace_role: if steer {
                WorkspaceRole::Operator
            } else {
                WorkspaceRole::Viewer
            },
            authenticated: header_bool(headers, "x-ah-authenticated"),
            bound_identity: header_bool(headers, "x-ah-bound-identity"),
            grants: if steer {
                [RequestCategory::TaskSteer].into_iter().collect()
            } else {
                Default::default()
            },
            wildcard: false,
        };
        (role, authority)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(id: &str) -> TenantContext {
        TenantContext::new(ah_local_db::TenantId::new(id.to_string()).expect("tenant id"))
    }

    fn claims(sub: &str, roles: &[&str]) -> Claims {
        Claims {
            sub: sub.to_string(),
            exp: 9_999_999_999,
            iss: None,
            aud: None,
            tenant_id: None,
            project_id: None,
            roles: roles.iter().map(|r| r.to_string()).collect(),
        }
    }

    /// Write a `.ah/org/org.toml` under `root` and return `root`.
    fn write_org(root: &std::path::Path, toml: &str) {
        let dir = root.join(".ah/org");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("org.toml"), toml).unwrap();
    }

    const ORG: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "founder"
grants = ["*"]

[[roles]]
id = "contributor"
grants = ["task.create", "task.steer"]

[[roles]]
id = "reader"
grants = ["task.create"]

[[people]]
id = "zahary"
roles = ["founder"]
chat = { slack = "U01234567" }
ah_user_ids = ["acct-zahary"]

[[people]]
id = "sam"
roles = ["contributor"]
chat = { slack = "U0SAM" }

[[people]]
id = "rita"
roles = ["reader"]
ah_user_ids = ["acct-rita"]
"#;

    async fn resolver() -> DefaultGranteeResolver {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        DefaultGranteeResolver::new(db)
    }

    // (a) solo default: default tenant + no principal ⇒ Owner + unrestricted, so
    //     drive+mint are authorized.
    #[tokio::test]
    async fn solo_default_is_owner_and_unrestricted() {
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                None,
                &TenantContext::default(),
                None,
                None,
                &HeaderMap::new(),
            )
            .await;
        assert_eq!(role, WorkspaceRole::Owner);
        assert!(role.can_mint_share());
        assert!(
            auth.holds(RequestCategory::TaskSteer),
            "solo holds every grant"
        );
        assert!(auth.to_org_authority().holds_task_steer);
    }

    // (b) real tenant + no principal ⇒ Viewer, unbound (capped at view, no mint).
    #[tokio::test]
    async fn real_tenant_anonymous_is_fail_closed_viewer() {
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                None,
                &tenant("11111111-1111-1111-1111-111111111111"),
                None,
                None,
                &HeaderMap::new(),
            )
            .await;
        assert_eq!(role, WorkspaceRole::Viewer);
        assert!(!role.can_mint_share());
        let org_auth = auth.to_org_authority();
        assert!(!org_auth.authenticated && !org_auth.bound_identity && !org_auth.holds_task_steer);
    }

    // (c) principal whose `sub ∈ person.ah_user_ids` with a task.steer role ⇒
    //     Operator + holds(TaskSteer).
    #[tokio::test]
    async fn account_match_with_wildcard_is_operator() {
        let dir = tempfile::tempdir().unwrap();
        write_org(dir.path(), ORG);
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                Some(&claims("acct-zahary", &["ignored"])),
                &tenant("11111111-1111-1111-1111-111111111111"),
                None,
                Some(dir.path()),
                &HeaderMap::new(),
            )
            .await;
        assert_eq!(role, WorkspaceRole::Operator);
        assert!(auth.holds(RequestCategory::TaskSteer));
        assert!(role.can_mint_share());
    }

    // (d) principal resolved via a seeded `chat_user_bindings` row (Slack) ⇒ that
    //     person's grants. `sam` is not in any `ah_user_ids`, so the account match
    //     misses and the binding fallback resolves the Slack id to `sam`.
    #[tokio::test]
    async fn binding_fallback_resolves_person_grants() {
        let dir = tempfile::tempdir().unwrap();
        write_org(dir.path(), ORG);
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        let tenant_id = "22222222-2222-2222-2222-222222222222";
        ah_bot_manager::ChatBindingStore::new(db.clone())
            .upsert("slack", "U0SAM", "C0SAM", tenant_id, "acct-sam")
            .await
            .expect("seed slack binding");
        let r = DefaultGranteeResolver::new(db);

        // `acct-sam` is not in any `ah_user_ids`; the binding maps it to Slack
        // `U0SAM`, which org.toml binds to `sam` (contributor ⇒ task.steer).
        let (role, auth) = r
            .resolve(
                Some(&claims("acct-sam", &[])),
                &tenant(tenant_id),
                None,
                Some(dir.path()),
                &HeaderMap::new(),
            )
            .await;
        assert_eq!(role, WorkspaceRole::Operator);
        assert!(auth.bound_identity, "the binding resolved a bound person");
        assert!(auth.holds(RequestCategory::TaskSteer));
    }

    // (e) authenticated non-owner (a bound person WITHOUT task.steer) ⇒ Viewer,
    //     cannot mint, capped at view.
    #[tokio::test]
    async fn bound_person_without_task_steer_is_viewer() {
        let dir = tempfile::tempdir().unwrap();
        write_org(dir.path(), ORG);
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                Some(&claims("acct-rita", &[])),
                &tenant("33333333-3333-3333-3333-333333333333"),
                None,
                Some(dir.path()),
                &HeaderMap::new(),
            )
            .await;
        assert_eq!(role, WorkspaceRole::Viewer);
        assert!(!role.can_mint_share());
        assert!(auth.bound_identity);
        assert!(!auth.holds(RequestCategory::TaskSteer));
    }

    // A signed-in principal who resolves to NO person is authenticated but unbound
    // (unknown-person Viewer from `OrgContext::resolve`).
    #[tokio::test]
    async fn unknown_principal_is_authenticated_but_unbound() {
        let dir = tempfile::tempdir().unwrap();
        write_org(dir.path(), ORG);
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                Some(&claims("nobody", &[])),
                &tenant("44444444-4444-4444-4444-444444444444"),
                None,
                Some(dir.path()),
                &HeaderMap::new(),
            )
            .await;
        assert_eq!(role, WorkspaceRole::Viewer);
        let org_auth = auth.to_org_authority();
        assert!(org_auth.authenticated && !org_auth.bound_identity);
    }

    // No org.toml but an authenticated principal carrying a task.steer role ⇒
    // Operator via the role-derivation branch.
    #[tokio::test]
    async fn no_org_toml_derives_from_roles() {
        let dir = tempfile::tempdir().unwrap();
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                Some(&claims("acct-anyone", &["workspace.task.steer"])),
                &tenant("55555555-5555-5555-5555-555555555555"),
                None,
                Some(dir.path()),
                &HeaderMap::new(),
            )
            .await;
        assert_eq!(role, WorkspaceRole::Operator);
        assert!(auth.holds(RequestCategory::TaskSteer));
        assert!(auth.bound_identity);
    }

    // The interim header resolver reproduces the legacy header behavior.
    #[tokio::test]
    async fn header_resolver_reads_legacy_headers() {
        let r = HeaderGranteeResolver::new();
        let mut headers = HeaderMap::new();
        headers.insert("x-ah-workspace-role", "viewer".parse().unwrap());
        headers.insert("x-ah-authenticated", "true".parse().unwrap());
        headers.insert("x-ah-bound-identity", "true".parse().unwrap());
        headers.insert("x-ah-task-steer", "true".parse().unwrap());
        let (role, auth) = r.resolve(None, &TenantContext::default(), None, None, &headers).await;
        assert_eq!(role, WorkspaceRole::Viewer);
        assert!(!role.can_mint_share());
        let org_auth = auth.to_org_authority();
        assert!(org_auth.authenticated && org_auth.bound_identity && org_auth.holds_task_steer);

        // Absent role header ⇒ owner default.
        let (role, _) = r
            .resolve(
                None,
                &TenantContext::default(),
                None,
                None,
                &HeaderMap::new(),
            )
            .await;
        assert_eq!(role, WorkspaceRole::Owner);
    }
}
