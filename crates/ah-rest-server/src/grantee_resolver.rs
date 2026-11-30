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
//! principal** ([`Claims`]) plus the session's merged **org configuration**
//! (`ah-org-context` built from the `[org]` sections) and the DB chat-binding table — it reads **no** request
//! headers.
//!
//! [`StubGranteeResolver`] (test-support only) returns a caller-configured
//! `(WorkspaceRole, OrgContextAuthority2)` so the `session_sharing_*` handler
//! tests can assert authority-dependent behavior WITHOUT any request headers —
//! it is the clean successor to the interim header resolver retired in Stage 4.
//! It is compiled only under `#[cfg(any(test, feature = "test-support"))]`.

use std::path::Path;
use std::sync::Arc;

use ah_local_db::{DEFAULT_TENANT_ID, Database, TenantContext};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;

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
/// Authorization derives entirely from the authenticated principal + the
/// merged org configuration (+ DB chat bindings): **no** request header is
/// consulted, so a client cannot self-certify its authority.
#[async_trait::async_trait]
pub trait GranteeResolver: Send + Sync {
    /// Resolve `(caller_role, grantee_authority)` for one share request.
    async fn resolve(
        &self,
        principal: Option<&Claims>,
        tenant: &TenantContext,
        project: Option<&str>,
        workspace_root: Option<&Path>,
    ) -> (WorkspaceRole, OrgContextAuthority2);

    /// Resolve the caller's authority in catalog workspace `workspace_uid`
    /// (`ws_<ULID>`): the org configuration merged with that workspace's DB
    /// layer, so a grant made only for that workspace counts there and nowhere
    /// else (APR-AREQ11: `org.change` for a workspace's capability policy is
    /// checked against that workspace's org configuration). `None` is the
    /// tenant's own configuration, as [`Self::resolve`] reads it.
    async fn resolve_in_workspace(
        &self,
        principal: Option<&Claims>,
        tenant: &TenantContext,
        workspace_uid: Option<&str>,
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
            spend_envelope: None,
        },
    )
}

/// Compose the team-membership **AND-gate** (Org-Team OT3) over an
/// already-resolved org-context authority.
///
/// Access to a team-owned resource is `team_member ∧ org-context authority ∧
/// share/RBAC`. This function is the **team_member** conjunct, applied as a
/// SEPARATE gate AFTER [`GranteeResolver::resolve`] has produced the org-context
/// authority — it is deliberately NOT folded into [`OrgContextAuthority2`],
/// because folding it in could only ever WIDEN authority. As a conjunct it is
/// **restrict-only**: it never adds a grant the org-context authority did not
/// already hold; it can only cap access down to a fail-closed viewer.
///
/// - `owning_team_id == None` (the resource is org-level, `team_id IS NULL`):
///   no team restriction — the org-context `authority` passes through unchanged.
/// - team-owned + the principal is a **live member** of that team (in this org):
///   the org-context `authority` passes through UNCHANGED (membership never
///   widens it — a non-member-derived grant is impossible because the resource
///   is only reachable when both conjuncts hold).
/// - team-owned + NOT a member (or unauthenticated, or the membership read
///   fails): restrict to a fail-closed viewer (deny).
///
/// The owning team is resolved from the resource's OT1 `team_id` sub-scope column
/// (e.g. [`ah_local_db::models::SessionStore::team_id_for_session`]); membership
/// is re-checked LIVE against `team_members` via
/// [`ah_local_db::verify_team_membership`] (the same org-scoped, fail-closed read
/// OT2 uses), so a just-revoked member is denied immediately and a cross-org team
/// can never match.
pub async fn apply_team_membership_gate(
    db: &Database,
    principal: Option<&Claims>,
    tenant: &TenantContext,
    owning_team_id: Option<&str>,
    org_authority: OrgContextAuthority2,
) -> OrgContextAuthority2 {
    // Org-level resource (team_id NULL / absent): no team restriction — the
    // org-context authority governs alone.
    let Some(team_id) = owning_team_id.map(str::trim).filter(|t| !t.is_empty()) else {
        return org_authority;
    };

    // Team-owned resource: an unauthenticated caller can never be a member ⇒ deny.
    let Some(claims) = principal else {
        return fail_closed_viewer().1;
    };

    match ah_local_db::verify_team_membership(
        db.pool(),
        tenant.org_id().as_str(),
        team_id,
        &claims.sub,
    )
    .await
    {
        // Member: pass the org-context authority through UNCHANGED. The AND-gate
        // is a restrictor, never a widener — it adds nothing.
        Ok(true) => org_authority,
        // Not a member of the owning team: restrict to a fail-closed viewer.
        Ok(false) => fail_closed_viewer().1,
        // A membership read error must NOT open access — fail closed.
        Err(err) => {
            tracing::warn!(
                error = %err,
                team_id,
                "team-membership AND-gate: membership read failed; failing closed to viewer"
            );
            fail_closed_viewer().1
        }
    }
}

/// Production resolver: binds authorization to the authenticated principal and
/// the session's merged org configuration (+ DB chat bindings). Reads **no** headers.
pub struct DefaultGranteeResolver {
    db: Arc<Database>,
}

impl DefaultGranteeResolver {
    /// Construct a resolver backed by `db` (used only for the chat-binding
    /// fallback lookup).
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }
}

/// The org person an authenticated principal is, by the identity chain of
/// `specs/Organizational-Context.md` § Identity-resolution chain: the person
/// whose `ah_user_ids` lists `sub` first; failing that, the person whose
/// `[[people]].chat` entry equals one of the principal's **active** chat
/// bindings recorded in `tenant` ([`OrgContext::person_for_bindings`], an exact
/// string match, so the spec's Telegram-handle caveat applies). `None` when
/// neither matches.
///
/// This is the one implementation of the chain. [`DefaultGranteeResolver`]
/// (session-sharing authority) and the connector proposal decision path
/// (`handlers::proposals`, who may approve or reject a write-gated call) both
/// call it, so the two cannot disagree about who a principal is
/// (`specs/Department-SaaS-Connectors.md` § Approval Proposals, "Which person a
/// signed-in principal is"). The account match is tried first and wins even
/// when a binding names someone else: it does not depend on chat resolution,
/// and the binding table is only consulted when it misses.
///
/// The proposal path's use is not reachable by any server today: a
/// multi-tenant server answers `404` to every proposal route, and a single-user
/// server's decisions carry no JWT principal. It goes through this function
/// anyway (operator decision J, 2026-11-27) so that the day a proposal-serving
/// server authenticates principals, it resolves them exactly as the grantee
/// resolver does.
///
/// [`OrgContext::person_for_bindings`]: ah_org_context::OrgContext::person_for_bindings
pub async fn person_for_principal(
    db: &Arc<Database>,
    org: &ah_org_context::OrgContext,
    sub: &str,
    tenant: &TenantContext,
) -> Option<String> {
    if let Some(person) = org.person_for_account(sub) {
        return Some(person.to_string());
    }
    let pairs = active_chat_binding_pairs(db, sub, tenant).await;
    org.person_for_bindings(&pairs).map(str::to_string)
}

/// The principal's active chat bindings as `(channel_type, platform_user_id)`
/// pairs, scoped to the request's tenant: a revoked binding, or one recorded for
/// another tenant, is not returned. A lookup failure logs and yields an empty
/// set (fail-closed: no binding match rather than an error).
async fn active_chat_binding_pairs(
    db: &Arc<Database>,
    sub: &str,
    tenant: &TenantContext,
) -> Vec<(String, String)> {
    // This runs in the authenticated request path. In hosted PostgreSQL, using
    // the background/raw constructor here would bypass the only hook that
    // establishes the signed transaction-local org context and would make every
    // legitimate binding lookup fail closed.
    let store = ah_bot_manager::ChatBindingStore::for_database(Arc::clone(db));
    match store.list_for_user(sub, None, Some(tenant.org_id().as_str())).await {
        Ok(rows) => rows
            .into_iter()
            .filter(|b| b.is_active())
            .map(|b| (b.channel_type, b.platform_user_id))
            .collect(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "identity chain: chat-binding lookup failed; treating as no binding"
            );
            Vec::new()
        }
    }
}

/// Derive an authority from JWT `roles` when the merged configuration carries
/// **no** `[org]` sections (org context is absent but the principal is still
/// authenticated).
///
/// - the exact `task.steer` / `workspace.task.steer` role or exact `*` wildcard
///   => Operator, holds
///   `task.steer`, authenticated + bound;
/// - any (non-empty) role present ⇒ Viewer, authenticated + bound;
/// - otherwise ⇒ Viewer, authenticated but unbound.
fn authority_from_roles(roles: &[String]) -> OrgContextAuthority2 {
    // JWT role strings are authorization inputs, not free-text labels. Prefix,
    // suffix, and embedded-wildcard matches would let an unrelated claim such
    // as `workspace.task.steer.readonly` or `not-task.steer` acquire steering
    // authority. Preserve the two established exact spellings only.
    let holds_steer = roles
        .iter()
        .any(|role| matches!(role.as_str(), "task.steer" | "workspace.task.steer" | "*"));
    if holds_steer {
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Operator,
            authenticated: true,
            bound_identity: true,
            grants: [RequestCategory::TaskSteer].into_iter().collect(),
            wildcard: false,
            // No `[org]` sections ⇒ no `[spend]` envelope config in scope.
            spend_envelope: None,
        }
    } else if roles.iter().any(|r| !r.is_empty()) {
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Viewer,
            authenticated: true,
            bound_identity: true,
            grants: Default::default(),
            wildcard: false,
            spend_envelope: None,
        }
    } else {
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Viewer,
            authenticated: true,
            bound_identity: false,
            grants: Default::default(),
            wildcard: false,
            spend_envelope: None,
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
    ) -> (WorkspaceRole, OrgContextAuthority2) {
        self.resolve_with(principal, tenant, project, workspace_root, None).await
    }

    async fn resolve_in_workspace(
        &self,
        principal: Option<&Claims>,
        tenant: &TenantContext,
        workspace_uid: Option<&str>,
    ) -> (WorkspaceRole, OrgContextAuthority2) {
        self.resolve_with(principal, tenant, None, None, workspace_uid).await
    }
}

impl DefaultGranteeResolver {
    /// The resolution both trait methods share: the org configuration merged
    /// from the tenant's DB layers, the workspace's DB layer when
    /// `workspace_uid` names one, and the in-tree files under `workspace_root`.
    async fn resolve_with(
        &self,
        principal: Option<&Claims>,
        tenant: &TenantContext,
        project: Option<&str>,
        workspace_root: Option<&Path>,
        workspace_uid: Option<&str>,
    ) -> (WorkspaceRole, OrgContextAuthority2) {
        // 1. Solo / out-of-box OSS default: the single-user default tenant with no
        //    authenticated principal owns its own sessions and holds every grant
        //    (`Organizational-Context.md` — solo developer). Preserves drive+mint.
        if tenant.org_id().as_str() == DEFAULT_TENANT_ID && principal.is_none() {
            let auth = OrgContextAuthority2::unrestricted();
            return (auth.workspace_role, auth);
        }

        // 3. A real tenant with no authenticated principal ⇒ fail-closed viewer.
        let Some(claims) = principal else {
            return fail_closed_viewer();
        };

        // 2. Authenticated: resolve against the session's effective **merged org
        //    configuration** (CFG4). The org/team database fragment is
        //    authoritative (pinned in hosted mode); any in-tree `[org]` sections
        //    in the workspace merge under it. This replaces the former standalone
        //    `.ah/org/org.toml` load.
        let loaded = match crate::config::resolve_org_context_in_workspace(
            &self.db,
            tenant.org_id().as_str(),
            workspace_root,
            workspace_uid,
        )
        .await
        {
            Ok(loaded) => loaded,
            Err(err) => {
                // Malformed / structurally-invalid org configuration must NOT open
                // access: log and fail closed rather than surfacing a 500.
                tracing::warn!(
                    error = %err,
                    "grantee resolver: failed to resolve org context from configuration; \
                     failing closed to viewer"
                );
                return fail_closed_viewer();
            }
        };

        match loaded {
            Some(org) => {
                // The identity chain (account match, then the chat-binding
                // fallback), shared with the proposal decision path.
                let person = person_for_principal(&self.db, &org, &claims.sub, tenant).await;
                let project = project.or(claims.project_id.as_deref());
                // An unresolved person yields the unknown-person Viewer/unbound
                // authority from `resolve`.
                let auth = org.resolve(person.as_deref().unwrap_or(""), project);
                (auth.workspace_role, auth)
            }
            // No `[org]` sections in the merged configuration: derive the
            // authority from the JWT roles (mirrors the former "no `.ah/org/`").
            None => {
                let auth = authority_from_roles(&claims.roles);
                (auth.workspace_role, auth)
            }
        }
    }
}

// ── Test-support stub resolver ───────────────────────────────────────────────
//
// The clean successor to the retired interim header resolver: a resolver that
// returns a caller-configured `(WorkspaceRole, OrgContextAuthority2)`, so the
// `session_sharing_*` handler tests can assert authority-dependent behavior
// WITHOUT any request header. Compiled only for tests / the `test-support`
// feature; production wiring never installs it. Interior mutability lets a test
// vary the resolved authority between successive (serialized) requests to one
// server — e.g. minting as an owner, then attempting drive as a capped grantee.

/// Test-support resolver that returns a caller-configured caller role + grantee
/// authority, independent of any request header. Test/`test-support` only.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct StubGranteeResolver {
    inner: std::sync::Mutex<(WorkspaceRole, OrgContextAuthority2)>,
    /// Authorities that apply only in one catalog workspace, by `ws_<ULID>`.
    per_workspace:
        std::sync::Mutex<std::collections::BTreeMap<String, (WorkspaceRole, OrgContextAuthority2)>>,
}

#[cfg(any(test, feature = "test-support"))]
impl StubGranteeResolver {
    /// A resolver fixed to a caller role and grantee authority.
    pub fn with(role: WorkspaceRole, authority: OrgContextAuthority2) -> Self {
        Self {
            inner: std::sync::Mutex::new((role, authority)),
            per_workspace: Default::default(),
        }
    }

    /// The owner/solo default: caller is `Owner` (may mint) and the grantee
    /// authority is unrestricted (holds every grant, so a drive token drives).
    pub fn owner() -> Self {
        let authority = OrgContextAuthority2::unrestricted();
        Self::with(authority.workspace_role, authority)
    }

    /// Replace both the caller role and grantee authority.
    pub fn set(&self, role: WorkspaceRole, authority: OrgContextAuthority2) {
        *self.inner.lock().unwrap() = (role, authority);
    }

    /// Replace only the grantee authority, leaving the caller role unchanged (so
    /// a prior owner mint stays valid while a later drive/suggest is capped).
    pub fn set_authority(&self, authority: OrgContextAuthority2) {
        self.inner.lock().unwrap().1 = authority;
    }

    /// The authority a caller resolves to in catalog workspace
    /// `workspace_uid` only ([`GranteeResolver::resolve_in_workspace`]); every
    /// other resolution keeps the one [`Self::set`] gave.
    pub fn set_workspace_authority(&self, workspace_uid: &str, authority: OrgContextAuthority2) {
        self.per_workspace.lock().unwrap().insert(
            workspace_uid.to_string(),
            (authority.workspace_role, authority),
        );
    }

    /// Replace only the caller role, leaving the grantee authority unchanged.
    pub fn set_role(&self, role: WorkspaceRole) {
        self.inner.lock().unwrap().0 = role;
    }

    /// An authenticated + bound grantee authority, holding `task.steer` (and thus
    /// `Operator`) when `task_steer` is set — otherwise a bound `Viewer` with no
    /// grants (capped at suggest). Mirrors the authority a resolved principal
    /// carries; the test names the outcome without building the struct directly.
    pub fn authenticated_authority(task_steer: bool) -> OrgContextAuthority2 {
        OrgContextAuthority2 {
            workspace_role: if task_steer {
                WorkspaceRole::Operator
            } else {
                WorkspaceRole::Viewer
            },
            authenticated: true,
            bound_identity: true,
            grants: if task_steer {
                [RequestCategory::TaskSteer].into_iter().collect()
            } else {
                Default::default()
            },
            wildcard: false,
            spend_envelope: None,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait::async_trait]
impl GranteeResolver for StubGranteeResolver {
    async fn resolve(
        &self,
        _principal: Option<&Claims>,
        _tenant: &TenantContext,
        _project: Option<&str>,
        _workspace_root: Option<&Path>,
    ) -> (WorkspaceRole, OrgContextAuthority2) {
        self.inner.lock().unwrap().clone()
    }

    async fn resolve_in_workspace(
        &self,
        _principal: Option<&Claims>,
        _tenant: &TenantContext,
        workspace_uid: Option<&str>,
    ) -> (WorkspaceRole, OrgContextAuthority2) {
        if let Some(found) =
            workspace_uid.and_then(|uid| self.per_workspace.lock().unwrap().get(uid).cloned())
        {
            return found;
        }
        self.inner.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{File, metadata},
        io::Write,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use uuid::Uuid;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!("ah-rest-server-{name}-{}.log", Uuid::new_v4()));
            let file = File::create(&path).expect("create test log");
            Self { path, file }
        }

        fn record(&mut self, message: &str) {
            writeln!(self.file, "{message}").expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Ok(meta) = metadata(&self.path) {
                    tracing::info!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    );
                } else {
                    tracing::info!("test log available at {}", self.path.display());
                }
            }
        }
    }

    #[derive(Debug)]
    struct CountingTenantTransactionContext {
        established: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl ah_local_db::TenantTransactionContext for CountingTenantTransactionContext {
        async fn establish(
            &self,
            _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
            _org_id: &str,
        ) -> Result<(), sqlx::Error> {
            self.established.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn tenant(id: &str) -> TenantContext {
        TenantContext::new(ah_local_db::TenantId::new(id.to_string()).expect("tenant id"))
    }

    fn claims(sub: &str, roles: &[&str]) -> Claims {
        Claims {
            sub: sub.to_string(),
            exp: 9_999_999_999,
            iss: None,
            aud: None,
            org_id: None,
            project_id: None,
            roles: roles.iter().map(|r| r.to_string()).collect(),
            active_team_id: None,
        }
    }

    /// The CFG4 test roster as the `[org]` **configuration document** (the org
    /// fragment's JSON, `{"org": {...}}`, using the config kebab-case keys). This
    /// replaces the former standalone `.ah/org/org.toml` fixture — the resolver
    /// now reads the merged configuration, with the org/team database fragment
    /// authoritative.
    fn org_document() -> serde_json::Value {
        serde_json::json!({
            "org": {
                "roles": [
                    { "id": "founder", "grants": ["*"] },
                    { "id": "contributor", "grants": ["task.create", "task.steer"] },
                    { "id": "reader", "grants": ["task.create"] }
                ],
                "people": [
                    { "id": "zahary", "roles": ["founder"],
                      "chat": { "slack": "U01234567" }, "ah-user-ids": ["acct-zahary"] },
                    { "id": "sam", "roles": ["contributor"], "chat": { "slack": "U0SAM" } },
                    { "id": "rita", "roles": ["reader"], "ah-user-ids": ["acct-rita"] }
                ]
            }
        })
    }

    /// Write the org fragment (`config_fragments`, scope `org`, fragment `org`)
    /// for `org_id` into `db`, optionally declaring `pins` (non-overridable keys)
    /// so the fragment is authoritative against higher-precedence layers.
    async fn seed_org_fragment(
        db: &ah_local_db::Database,
        org_id: &str,
        document: serde_json::Value,
        pins: Vec<String>,
    ) {
        ah_local_db::ConfigFragmentsStore::new(db.pool())
            .upsert_fragment(
                org_id,
                &ah_local_db::NewConfigFragment {
                    scope: ah_local_db::FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "org".to_string(),
                    document,
                    enforced: pins,
                    updated_by: None,
                },
            )
            .await
            .expect("seed org fragment");
    }

    /// A resolver over a fresh in-memory DB seeded with the standard org roster
    /// fragment for `org_id`, returned alongside the shared DB handle.
    async fn resolver_with_org(
        org_id: &str,
    ) -> (DefaultGranteeResolver, Arc<ah_local_db::Database>) {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        // Pin `org` so the fragment is authoritative — hermetic against any stray
        // machine-level `[org]` config a higher-precedence layer might carry.
        seed_org_fragment(&db, org_id, org_document(), vec!["org".to_string()]).await;
        (DefaultGranteeResolver::new(db.clone()), db)
    }

    async fn resolver() -> DefaultGranteeResolver {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        DefaultGranteeResolver::new(db)
    }

    // (a) solo default: default tenant + no principal ⇒ Owner + unrestricted, so
    //     drive+mint are authorized.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn solo_default_is_owner_and_unrestricted() {
        let r = resolver().await;
        let (role, auth) = r.resolve(None, &TenantContext::default(), None, None).await;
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
    #[serial_test::parallel(env)]
    async fn real_tenant_anonymous_is_fail_closed_viewer() {
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                None,
                &tenant("11111111-1111-1111-1111-111111111111"),
                None,
                None,
            )
            .await;
        assert_eq!(role, WorkspaceRole::Viewer);
        assert!(!role.can_mint_share());
        let org_auth = auth.to_org_authority();
        assert!(!org_auth.authenticated && !org_auth.bound_identity && !org_auth.holds_task_steer);
    }

    // (c) principal whose `sub ∈ person.ah-user-ids` with a task.steer role ⇒
    //     Operator + holds(TaskSteer). Authority comes from the org fragment, not
    //     any workspace file (workspace_root is None).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn account_match_with_wildcard_is_operator() {
        let org_id = "11111111-1111-1111-1111-111111111111";
        let (r, _db) = resolver_with_org(org_id).await;
        let (role, auth) = r
            .resolve(
                Some(&claims("acct-zahary", &["ignored"])),
                &tenant(org_id),
                None,
                None,
            )
            .await;
        assert_eq!(role, WorkspaceRole::Operator);
        assert!(auth.holds(RequestCategory::TaskSteer));
        assert!(role.can_mint_share());
    }

    // (d) principal resolved via a seeded `chat_user_bindings` row (Slack) ⇒ that
    //     person's grants. `sam` is not in any `ah-user-ids`, so the account match
    //     misses and the binding fallback resolves the Slack id to `sam`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn binding_fallback_resolves_person_grants() {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        let org_id = "22222222-2222-2222-2222-222222222222";
        seed_org_fragment(&db, org_id, org_document(), vec!["org".to_string()]).await;
        ah_bot_manager::ChatBindingStore::new(db.clone())
            .upsert("slack", "U0SAM", "C0SAM", org_id, "acct-sam")
            .await
            .expect("seed slack binding");
        let r = DefaultGranteeResolver::new(db);

        // `acct-sam` is not in any `ah-user-ids`; the binding maps it to Slack
        // `U0SAM`, which the org config binds to `sam` (contributor ⇒ task.steer).
        let (role, auth) =
            r.resolve(Some(&claims("acct-sam", &[])), &tenant(org_id), None, None).await;
        assert_eq!(role, WorkspaceRole::Operator);
        assert!(auth.bound_identity, "the binding resolved a bound person");
        assert!(auth.holds(RequestCategory::TaskSteer));
    }

    /// Regression: the production resolver's chat-binding fallback is a
    /// request operation and therefore must establish the typed tenant context.
    /// A raw/background store can return the same row on SQLite, so the provider
    /// count is the assertion that distinguishes the secure constructor path.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn binding_fallback_establishes_typed_tenant_context() {
        let mut log = TestLog::new("binding_fallback_establishes_typed_tenant_context");
        let established = Arc::new(AtomicUsize::new(0));
        let db = Arc::new(
            ah_local_db::Database::open_in_memory()
                .await
                .expect("db")
                .with_tenant_transaction_context(Arc::new(CountingTenantTransactionContext {
                    established: Arc::clone(&established),
                })),
        );
        let org_id = "22222222-2222-2222-2222-222222222223";
        ah_bot_manager::ChatBindingStore::new(Arc::clone(&db))
            .upsert("slack", "U0SAM", "C0SAM", org_id, "acct-sam")
            .await
            .expect("seed binding outside the request path");

        let pairs = active_chat_binding_pairs(&db, "acct-sam", &tenant(org_id)).await;
        log.record(&format!(
            "pairs={} tenant_context_establishments={}",
            pairs.len(),
            established.load(Ordering::SeqCst)
        ));

        assert_eq!(pairs, vec![("slack".to_string(), "U0SAM".to_string())]);
        assert_eq!(
            established.load(Ordering::SeqCst),
            1,
            "binding resolution must use exactly one tenant-scoped transaction"
        );
    }

    // (e) authenticated non-owner (a bound person WITHOUT task.steer) ⇒ Viewer,
    //     cannot mint, capped at view.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bound_person_without_task_steer_is_viewer() {
        let org_id = "33333333-3333-3333-3333-333333333333";
        let (r, _db) = resolver_with_org(org_id).await;
        let (role, auth) =
            r.resolve(Some(&claims("acct-rita", &[])), &tenant(org_id), None, None).await;
        assert_eq!(role, WorkspaceRole::Viewer);
        assert!(!role.can_mint_share());
        assert!(auth.bound_identity);
        assert!(!auth.holds(RequestCategory::TaskSteer));
    }

    // A signed-in principal who resolves to NO person is authenticated but unbound
    // (unknown-person Viewer from `OrgContext::resolve`).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unknown_principal_is_authenticated_but_unbound() {
        let org_id = "44444444-4444-4444-4444-444444444444";
        let (r, _db) = resolver_with_org(org_id).await;
        let (role, auth) =
            r.resolve(Some(&claims("nobody", &[])), &tenant(org_id), None, None).await;
        assert_eq!(role, WorkspaceRole::Viewer);
        let org_auth = auth.to_org_authority();
        assert!(org_auth.authenticated && !org_auth.bound_identity);
    }

    // No `[org]` sections but an authenticated principal carrying a task.steer
    // role ⇒ Operator via the role-derivation branch.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn no_org_config_derives_from_roles() {
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                Some(&claims("acct-anyone", &["workspace.task.steer"])),
                &tenant("55555555-5555-5555-5555-555555555555"),
                None,
                None,
            )
            .await;
        assert_eq!(role, WorkspaceRole::Operator);
        assert!(auth.holds(RequestCategory::TaskSteer));
        assert!(auth.bound_identity);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn no_org_config_requires_an_exact_task_steer_role() {
        let mut log = TestLog::new("grantee-exact-task-steer-role");
        let r = resolver().await;
        for lookalike in [
            "workspace.task.steer.readonly",
            "workspace.not-task.steer",
            "workspace.task.steering",
            "workspace.*.viewer",
        ] {
            let (role, auth) = r
                .resolve(
                    Some(&claims("acct-anyone", &[lookalike])),
                    &tenant("55555555-5555-5555-5555-555555555555"),
                    None,
                    None,
                )
                .await;
            assert_eq!(role, WorkspaceRole::Viewer, "lookalike role: {lookalike}");
            assert!(auth.bound_identity, "lookalike role: {lookalike}");
            assert!(
                !auth.holds(RequestCategory::TaskSteer),
                "lookalike role must not grant task.steer: {lookalike}"
            );
            log.record(&format!(
                "lookalike={lookalike} role={role:?} holds_steer=false"
            ));
        }

        for exact in ["task.steer", "workspace.task.steer", "*"] {
            let (role, auth) = r
                .resolve(
                    Some(&claims("acct-anyone", &[exact])),
                    &tenant("55555555-5555-5555-5555-555555555555"),
                    None,
                    None,
                )
                .await;
            assert_eq!(role, WorkspaceRole::Operator, "exact role: {exact}");
            assert!(
                auth.holds(RequestCategory::TaskSteer),
                "exact role: {exact}"
            );
            log.record(&format!("exact={exact} role={role:?} holds_steer=true"));
        }
    }

    // CFG4 verification: the grantee resolver derives authority from the merged
    // org configuration, with the org/team fragment authoritative — a pinned org
    // fragment wins over a conflicting in-tree `[org]` section in the workspace.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_resolver_reads_org_from_merged_config() {
        let org_id = "66666666-6666-6666-6666-666666666666";
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        // The org/team fragment pins the whole `org` subtree, so it is
        // authoritative and cannot be overridden by higher-precedence layers.
        seed_org_fragment(&db, org_id, org_document(), vec!["org".to_string()]).await;
        let r = DefaultGranteeResolver::new(db.clone());

        // A workspace whose in-tree `.agents/config.toml` tries to *downgrade*
        // zahary to a suggest-capped `reader` (no task.steer). The pinned org/team
        // fragment must win, so zahary still resolves to founder ⇒ Operator.
        let ws = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws.path().join(".agents")).unwrap();
        std::fs::write(
            ws.path().join(".agents/config.toml"),
            r#"
[[org.roles]]
id = "reader"
grants = ["task.create"]

[[org.people]]
id = "zahary"
roles = ["reader"]
ah-user-ids = ["acct-zahary"]
"#,
        )
        .unwrap();

        let (role, auth) = r
            .resolve(
                Some(&claims("acct-zahary", &[])),
                &tenant(org_id),
                None,
                Some(ws.path()),
            )
            .await;
        assert_eq!(
            role,
            WorkspaceRole::Operator,
            "the pinned org/team fragment is authoritative over the in-tree override"
        );
        assert!(auth.holds(RequestCategory::TaskSteer));
        assert!(role.can_mint_share());
    }

    // CFG4 verification: real-tenant + no-principal, and broken/absent org
    // configuration, still fail closed to a viewer (never a 500, never widened).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_resolver_fail_closed_preserved_without_org_config() {
        // (1) Real tenant + no authenticated principal ⇒ fail-closed viewer.
        let r = resolver().await;
        let (role, auth) = r
            .resolve(
                None,
                &tenant("77777777-7777-7777-7777-777777777777"),
                None,
                None,
            )
            .await;
        assert_eq!(role, WorkspaceRole::Viewer);
        assert!(!role.can_mint_share());
        let org_auth = auth.to_org_authority();
        assert!(!org_auth.authenticated && !org_auth.bound_identity && !org_auth.holds_task_steer);

        // (2) A structurally BROKEN org fragment (a person references an undefined
        //     role) must fail closed to a viewer even for a principal whose JWT
        //     carries a wildcard role — the broken config is not silently ignored
        //     in favor of role-derivation, and it is not a 500.
        let org_id = "88888888-8888-8888-8888-888888888888";
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        seed_org_fragment(
            &db,
            org_id,
            serde_json::json!({
                "org": { "people": [ { "id": "p", "roles": ["ghost"] } ] }
            }),
            vec!["org".to_string()],
        )
        .await;
        let r = DefaultGranteeResolver::new(db);
        let (role, auth) = r
            .resolve(
                Some(&claims("acct-any", &["*"])),
                &tenant(org_id),
                None,
                None,
            )
            .await;
        assert_eq!(
            role,
            WorkspaceRole::Viewer,
            "broken org config fails closed, not open, despite the wildcard JWT role"
        );
        assert!(!role.can_mint_share());
        assert!(!auth.holds(RequestCategory::TaskSteer));
    }

    // ── OT3: team-membership AND-gate composition ────────────────────────────

    /// An org-context authority that holds `task.steer` (an "org grant holder"):
    /// the input the AND-gate must preserve for a member and cap for a non-member.
    fn org_grant_authority() -> OrgContextAuthority2 {
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Operator,
            authenticated: true,
            bound_identity: true,
            grants: [RequestCategory::TaskSteer].into_iter().collect(),
            wildcard: false,
            spend_envelope: None,
        }
    }

    async fn seed_org(pool: &ah_local_db::AnyPool, id: &str) {
        sqlx::query("INSERT INTO orgs (id, name, slug, status) VALUES (?, ?, ?, 'active')")
            .bind(id)
            .bind(id)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn seed_user(pool: &ah_local_db::AnyPool, id: &str) {
        sqlx::query("INSERT INTO users (id, email) VALUES (?, ?)")
            .bind(id)
            .bind(format!("{id}@example.test"))
            .execute(pool)
            .await
            .unwrap();
    }

    async fn seed_team(pool: &ah_local_db::AnyPool, id: &str, org_id: &str) {
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')",
        )
        .bind(id)
        .bind(org_id)
        .bind(id)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }

    /// The AND-gate composes team membership with the org-context authority:
    /// access to a team-owned resource requires membership IN ADDITION to the
    /// org-context grant, and membership NEVER widens that grant. Asserts both
    /// directions.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_team_membership_and_gate_composes_with_authority() {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        let org = "11111111-1111-1111-1111-111111111111";
        let team = "aaaa1111-1111-1111-1111-111111111111";
        let member = "member-user";
        let stranger = "stranger-user";
        seed_org(db.pool(), org).await;
        seed_user(db.pool(), member).await;
        seed_user(db.pool(), stranger).await;
        seed_team(db.pool(), team, org).await;
        // `member` is a live team member; `stranger` is not.
        ah_local_db::TeamMemberStore::new(db.pool())
            .add_member(
                "mem-1",
                team,
                org,
                member,
                ah_local_db::TeamRole::Member,
                None,
            )
            .await
            .expect("add member");

        let tenant = tenant(org);

        // (1) ORG-LEVEL resource (owning_team = None): the AND-gate is a no-op —
        //     the org-context authority passes through unchanged for anyone.
        let out = apply_team_membership_gate(
            &db,
            Some(&claims(stranger, &[])),
            &tenant,
            None,
            org_grant_authority(),
        )
        .await;
        assert!(
            out.holds(RequestCategory::TaskSteer),
            "org-level (team_id NULL) resource: org authority is unrestricted by the team gate"
        );

        // (2) TEAM-OWNED + MEMBER + org grant ⇒ BOTH conjuncts hold ⇒ authority
        //     passes through unchanged (access granted).
        let out = apply_team_membership_gate(
            &db,
            Some(&claims(member, &[])),
            &tenant,
            Some(team),
            org_grant_authority(),
        )
        .await;
        assert!(
            out.holds(RequestCategory::TaskSteer),
            "team member WITH an org grant reaches the team-owned resource"
        );

        // (3) TEAM-OWNED + org grant holder who is NOT a member ⇒ DENIED. Membership
        //     is a required AND-conjunct; the org grant alone is not enough.
        let out = apply_team_membership_gate(
            &db,
            Some(&claims(stranger, &[])),
            &tenant,
            Some(team),
            org_grant_authority(),
        )
        .await;
        assert!(
            !out.holds(RequestCategory::TaskSteer),
            "an org-grant holder who is NOT a team member is denied a team-owned resource"
        );
        assert!(
            !out.authenticated && !out.bound_identity,
            "restricted to fail-closed viewer"
        );

        // (4) TEAM-OWNED + MEMBER but NO org grant ⇒ still DENIED. Team membership
        //     NEVER widens authority: it cannot supply a grant the org-context
        //     authority lacked.
        let out = apply_team_membership_gate(
            &db,
            Some(&claims(member, &[])),
            &tenant,
            Some(team),
            fail_closed_viewer().1,
        )
        .await;
        assert!(
            !out.holds(RequestCategory::TaskSteer),
            "a team member WITHOUT an org grant is still denied — membership never widens authority"
        );

        // (5) TEAM-OWNED + UNAUTHENTICATED ⇒ DENIED (a null principal is no member).
        let out =
            apply_team_membership_gate(&db, None, &tenant, Some(team), org_grant_authority()).await;
        assert!(
            !out.holds(RequestCategory::TaskSteer),
            "an unauthenticated caller can never be a team member"
        );

        // (6) After revoking membership, the previously-allowed member is denied on
        //     the very next gate evaluation (live membership read).
        ah_local_db::TeamMemberStore::new(db.pool())
            .remove_member(team, member)
            .await
            .expect("revoke");
        let out = apply_team_membership_gate(
            &db,
            Some(&claims(member, &[])),
            &tenant,
            Some(team),
            org_grant_authority(),
        )
        .await;
        assert!(
            !out.holds(RequestCategory::TaskSteer),
            "a revoked member is denied immediately (live team_members read)"
        );
    }
}
