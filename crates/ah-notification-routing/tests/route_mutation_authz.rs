// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may create, change and delete a notification route
//! (`specs/Notification-Routing.md` § REST Surface, "Authorization").
//!
//! The spec: users may CRUD their own routes; tenant admins may CRUD
//! tenant-scope routes; delegated-agent routes belong to the delegated
//! agent's owner, and this crate cannot see that owner yet, so those writes
//! are an administrator's too. A tenant-wide route reaches every member's
//! notifications, so a member who could write one could send every 2FA
//! prompt and draft approval of the tenant to a sink of their choice
//! (`issues/2026-12-10-any-tenant-member-can-create-edit-or-delete-tenant-wide-and-delegated-agent-notification-routes.org`).
//!
//! These tests drive the real `/notification-routes` handlers over HTTP with
//! the request extensions the REST server's middleware inserts: the
//! [`TenantId`], the authenticated [`CallingUser`], and, for a caller whose
//! membership role administers the tenant, [`OperatorCredential`]. A refused
//! write must also leave the stored route exactly as it was.

#[path = "support/agent_queue_harness.rs"]
mod support;

use std::sync::Arc;

use ah_notification_routing::{
    CallingUser, FanoutMode, MatchFilter, NewNotificationRoute, NotificationRoute,
    NotificationRoutesState, NotificationStore, OperatorCredential, OwnerScope, SinkKind, TenantId,
    routes_router,
};
use axum::Extension;
use reqwest::StatusCode;
use serde_json::json;
use support::TestLog;

const ORG: &str = "org-route-authz";
/// A member of the tenant without an administrator's role.
const MEMBER: &str = "mallory@route-authz.test";
/// A member whose role administers the tenant.
const ADMIN: &str = "ada@route-authz.test";
/// The delegated agent whose routes are under test.
const AGENT: &str = "delegated-agent-route-authz";

/// How a request is authenticated, as the REST server's middleware marks it.
#[derive(Debug, Clone, Copy)]
enum Caller {
    /// An authenticated member without an administrator's role.
    Member,
    /// An authenticated member whose role administers the tenant: the server
    /// adds [`OperatorCredential`].
    Admin,
    /// A single-user daemon without REST authentication: no user, no
    /// credential (the spec's open tenant-zero path).
    SingleUserUnauthenticated,
}

/// The real route handlers, served on a loopback port with `caller`'s
/// request extensions, and an HTTP client bounded in time.
struct Served {
    base: String,
    client: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve(store: Arc<NotificationStore>, caller: Caller) -> Served {
    let user_id = match caller {
        Caller::Member => Some(MEMBER.to_string()),
        Caller::Admin => Some(ADMIN.to_string()),
        Caller::SingleUserUnauthenticated => None,
    };
    let mut app = routes_router(NotificationRoutesState::new(store))
        .layer(Extension(TenantId(ORG.to_string())))
        .layer(Extension(CallingUser { user_id }));
    if matches!(caller, Caller::Admin) {
        app = app.layer(Extension(OperatorCredential));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    // Bounded even if a test panics before the server is aborted.
    let server = tokio::spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(30), async move {
            axum::serve(listener, app).await
        })
        .await
        .ok();
    });
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("client");
    Served {
        base,
        client,
        server,
    }
}

async fn open_store(dir: &tempfile::TempDir) -> Arc<NotificationStore> {
    Arc::new(
        NotificationStore::open_at_url(&format!(
            "sqlite:{}",
            dir.path().join("notifications.sqlite").display()
        ))
        .await
        .expect("open + migrate the notification database"),
    )
}

/// The owner id a route of `scope` names in this tenant.
fn owner_of(scope: OwnerScope) -> &'static str {
    match scope {
        OwnerScope::Tenant => ORG,
        OwnerScope::DelegatedAgent => AGENT,
        OwnerScope::User => MEMBER,
        OwnerScope::BuiltInDefault => "builtin",
    }
}

/// A route of `scope` written straight into the store, so a test of PATCH
/// and DELETE starts from a route the caller under test did not create.
async fn seed_route(
    store: &NotificationStore,
    scope: OwnerScope,
    owner_id: &str,
) -> NotificationRoute {
    store
        .create_route(
            ORG,
            NewNotificationRoute {
                owner_scope: scope,
                owner_id: owner_id.to_string(),
                name: Some("seeded".to_string()),
                match_filter: MatchFilter::default(),
                sink_kind: SinkKind::WebUiInbox,
                sink_config: json!({}),
                priority: 10,
                fanout: FanoutMode::FirstAvailable,
                failover: None,
                enabled: true,
            },
        )
        .await
        .expect("seed a route")
}

/// The JSON body that creates a catch-all route of `scope`, at a priority
/// above the seeded ones: the shape of the audit's exploit, minus the
/// external webhook.
fn create_body(scope: &str, owner_id: &str) -> serde_json::Value {
    json!({
        "owner_scope": scope,
        "owner_id": owner_id,
        "name": "catch-all",
        "match_filter": {},
        "sink_kind": {"kind": "webui_inbox"},
        "sink_config": {},
        "priority": 2000,
        "fanout": "first_available",
        "enabled": true
    })
}

fn scope_wire(scope: OwnerScope) -> &'static str {
    match scope {
        OwnerScope::Tenant => "tenant",
        OwnerScope::DelegatedAgent => "delegated_agent",
        OwnerScope::User => "user",
        OwnerScope::BuiltInDefault => "builtin",
    }
}

/// Send `request`, log the exchange, and return the status and body.
async fn exchange(
    log: &mut TestLog,
    what: &str,
    request: reqwest::RequestBuilder,
) -> (StatusCode, String) {
    let response = request.send().await.unwrap_or_else(|e| panic!("{what}: {e}"));
    let status = response.status();
    let body = response.text().await.expect("body");
    log.record(format!("{what}: {status} {body}"));
    (status, body)
}

/// A write to a route.
#[derive(Debug, Clone, Copy)]
enum Write {
    Create,
    Update,
    Delete,
}

/// A member without an administrator's role is refused `403` on `write` to
/// a route of `scope`, with the handlers' authorization refusal, and the
/// stored routes are left exactly as they were: nothing created, the seeded
/// route unchanged and still present.
async fn assert_member_refused(scope: OwnerScope, write: Write) {
    let wire = scope_wire(scope);
    let mut log = TestLog::new(&format!("member-refused-{wire}-{write:?}"));
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let owner = owner_of(scope);
    let seeded = seed_route(&store, scope, owner).await;
    let served = serve(store.clone(), Caller::Member).await;
    let routes = format!("{}/notification-routes", served.base);

    let request = match write {
        Write::Create => served.client.post(&routes).json(&create_body(wire, owner)),
        Write::Update => served
            .client
            .patch(format!("{routes}/{}", seeded.id))
            .json(&json!({"priority": 2000, "enabled": false})),
        Write::Delete => served.client.delete(format!("{routes}/{}", seeded.id)),
    };
    let (status, body) =
        exchange(&mut log, &format!("member {write:?} {wire} route"), request).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a member's {write:?} of a {wire} route: {body}"
    );
    assert!(
        body.contains("\"forbidden\""),
        "the handlers' authorization refusal: {body}"
    );

    // Nothing the refused request asked for happened.
    let after = store.get_route(ORG, seeded.id).await.expect("the seeded route survives");
    assert_eq!(after, seeded, "a refused write must not change the route");
    let all = store.list_routes(ORG, &Default::default()).await.expect("list routes");
    assert_eq!(all.len(), 1, "a refused write must create nothing: {all:?}");
}

// The defect of the audit: a member who is not a tenant admin writes a
// tenant-wide route, or a delegated agent's route (which would reroute that
// agent's approvals). One test per write, so each is shown red on its own.

/// @tag notification-routing
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_member_is_refused_creating_a_tenant_route() {
    assert_member_refused(OwnerScope::Tenant, Write::Create).await;
}

/// @tag notification-routing
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_member_is_refused_updating_a_tenant_route() {
    assert_member_refused(OwnerScope::Tenant, Write::Update).await;
}

/// @tag notification-routing
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_member_is_refused_deleting_a_tenant_route() {
    assert_member_refused(OwnerScope::Tenant, Write::Delete).await;
}

/// @tag notification-routing
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_member_is_refused_creating_a_delegated_agent_route() {
    assert_member_refused(OwnerScope::DelegatedAgent, Write::Create).await;
}

/// @tag notification-routing
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_member_is_refused_updating_a_delegated_agent_route() {
    assert_member_refused(OwnerScope::DelegatedAgent, Write::Update).await;
}

/// @tag notification-routing
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_member_is_refused_deleting_a_delegated_agent_route() {
    assert_member_refused(OwnerScope::DelegatedAgent, Write::Delete).await;
}

/// The control: a tenant admin creates, changes and deletes tenant and
/// delegated-agent routes, so the refusal above is about the role and not
/// about the request.
///
/// @tag notification-routing
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_tenant_admin_may_write_tenant_and_delegated_agent_routes() {
    let mut log = TestLog::new("admin-writes-tenant-routes");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let served = serve(store.clone(), Caller::Admin).await;

    for scope in [OwnerScope::Tenant, OwnerScope::DelegatedAgent] {
        let wire = scope_wire(scope);
        let (status, body) = exchange(
            &mut log,
            &format!("admin POST {wire} route"),
            served
                .client
                .post(format!("{}/notification-routes", served.base))
                .json(&create_body(wire, owner_of(scope))),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "admin creates a {wire} route: {body}"
        );
        let created: NotificationRoute = serde_json::from_str(&body).expect("a route");

        let (status, body) = exchange(
            &mut log,
            &format!("admin PATCH {wire} route"),
            served
                .client
                .patch(format!(
                    "{}/notification-routes/{}",
                    served.base, created.id
                ))
                .json(&json!({"enabled": false})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "admin changes a {wire} route: {body}"
        );
        let updated: NotificationRoute = serde_json::from_str(&body).expect("a route");
        assert!(!updated.enabled, "the change was applied: {body}");

        let (status, body) = exchange(
            &mut log,
            &format!("admin DELETE {wire} route"),
            served.client.delete(format!(
                "{}/notification-routes/{}",
                served.base, created.id
            )),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "admin deletes a {wire} route: {body}"
        );
        assert!(
            store.get_route(ORG, created.id).await.is_err(),
            "the {wire} route is gone"
        );
    }
}

/// A member's own personal routes behave as the spec says: the member
/// creates, changes and deletes their own, and is refused another user's.
///
/// @tag notification-routing
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_member_writes_own_user_routes_and_not_another_users() {
    let mut log = TestLog::new("member-own-user-routes");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let someone_elses = seed_route(&store, OwnerScope::User, ADMIN).await;
    let served = serve(store.clone(), Caller::Member).await;

    let (status, body) = exchange(
        &mut log,
        "member POST own user route",
        served
            .client
            .post(format!("{}/notification-routes", served.base))
            .json(&create_body("user", MEMBER)),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "member creates their own route: {body}"
    );
    let own: NotificationRoute = serde_json::from_str(&body).expect("a route");

    let (status, body) = exchange(
        &mut log,
        "member PATCH own user route",
        served
            .client
            .patch(format!("{}/notification-routes/{}", served.base, own.id))
            .json(&json!({"priority": 5})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "member changes their own route: {body}"
    );

    let (status, body) = exchange(
        &mut log,
        "member DELETE own user route",
        served.client.delete(format!("{}/notification-routes/{}", served.base, own.id)),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "member deletes their own route: {body}"
    );

    let (status, body) = exchange(
        &mut log,
        "member POST another user's route",
        served
            .client
            .post(format!("{}/notification-routes", served.base))
            .json(&create_body("user", ADMIN)),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "member creates another's route: {body}"
    );

    let (status, body) = exchange(
        &mut log,
        "member PATCH another user's route",
        served
            .client
            .patch(format!(
                "{}/notification-routes/{}",
                served.base, someone_elses.id
            ))
            .json(&json!({"enabled": false})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "member changes another's route: {body}"
    );

    let (status, body) = exchange(
        &mut log,
        "member DELETE another user's route",
        served.client.delete(format!(
            "{}/notification-routes/{}",
            served.base, someone_elses.id
        )),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "member deletes another's route: {body}"
    );
    assert_eq!(
        store.get_route(ORG, someone_elses.id).await.expect("still there"),
        someone_elses,
        "another user's route is untouched"
    );
}

/// A single-user daemon without REST authentication keeps the open
/// tenant-zero path the spec gives it ("a local caller may write a route"):
/// nothing there authenticates a user or a role, and the daemon's only user
/// owns its tenant.
///
/// @tag notification-routing
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_single_user_daemon_without_auth_may_write_tenant_routes() {
    let mut log = TestLog::new("single-user-writes-tenant-routes");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let served = serve(store.clone(), Caller::SingleUserUnauthenticated).await;

    let (status, body) = exchange(
        &mut log,
        "single-user POST tenant route",
        served
            .client
            .post(format!("{}/notification-routes", served.base))
            .json(&create_body("tenant", ORG)),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "single-user creates a tenant route: {body}"
    );
    let created: NotificationRoute = serde_json::from_str(&body).expect("a route");

    let (status, body) = exchange(
        &mut log,
        "single-user DELETE tenant route",
        served.client.delete(format!(
            "{}/notification-routes/{}",
            served.base, created.id
        )),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "single-user deletes a tenant route: {body}"
    );
}
