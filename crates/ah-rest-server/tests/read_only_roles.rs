// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! The organization roles `viewer` and `billing_admin` only read
//! (`specs/Organizations-and-Teams.md` § Roles that only read), one test for
//! each way into the server:
//!
//! - a route: any method but `GET` and `HEAD`;
//! - a WebSocket;
//! - a `GET` route that changes something;
//! - a platform route, served outside the tenant middleware;
//! - the ACP gateway; an open connection is judged again before each method,
//!   which `acp::transport` tests;
//!
//! and one for each of the two lists of what they change after all: the
//! person's own things and, for `billing_admin`, the billing.
//!
//! All but the platform routes and the billing run a real multi-tenant server on a loopback
//! port with signed tokens. The platform routes need the hosted deployment's
//! PostgreSQL, so their gate stands here in front of a router of its own, over
//! a database with the platform's two membership tables and tokens the
//! platform's own code signs and validates.

use std::sync::Arc;

use ah_auth::{AccessTokenClaims, JwtConfig, create_access_token};
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::read_only_roles::{
    BILLING_CHANGES, CHANGING_GET_ROUTES, PlatformRoleGate, READ_ONLY_ROLE_REFUSAL,
    refuse_read_only_role_on_platform_router,
};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use ah_rest_server::{Server, ServerConfig};
use axum::body::Body;
use axum::http::Request;
use reqwest::{Method, StatusCode};
use serde_json::json;
use tokio_tungstenite::tungstenite::Error as WsError;
use tower::ServiceExt;

mod common;

const SECRET: &str = "read-only-roles-made-up-signing-secret-for-tests";
const ORG: &str = "123e4567-e89b-12d3-a456-426614174000";
const OTHER_ORG: &str = "223e4567-e89b-12d3-a456-426614174000";
/// The made-up id of the owner's browser session.
const OWNER_SESSION: &str = "a-made-up-session-of-the-owner";
const READ_ONLY: [&str; 2] = ["viewer", "billing_admin"];

/// A token of a member of [`ORG`] with `role`.
fn token(role: &str) -> String {
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({
            "sub": format!("{role}@example.test"),
            "org_id": ORG,
            "roles": [role],
            "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
        }),
        &jsonwebtoken::EncodingKey::from_secret(SECRET.as_bytes()),
    )
    .expect("sign the token")
}

/// A running multi-tenant server.
struct Hub {
    url: String,
    client: reqwest::Client,
    /// What the server lives in.
    _server: Box<dyn std::any::Any>,
}

impl Hub {
    async fn start() -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("a loopback address"),
            jwt_secret: Some(SECRET.to_string()),
            deployment_mode: DeploymentMode::MultiTenant,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("a loopback address"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let controller = Arc::new(TestTaskController::new());
        let harness = Box::pin(RestHarness::start_with_config(controller, config)).await;
        Self {
            url: harness.rest_url.clone(),
            client: reqwest::Client::new(),
            _server: Box::new(harness),
        }
    }

    /// The server with the dependencies production gives it, the notification
    /// store among them, in a directory of its own.
    async fn start_with_notifications() -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("a loopback address"),
            database_path: dir.path().join("hub.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(dir.path().join("recordings")),
            jwt_secret: Some(SECRET.to_string()),
            deployment_mode: DeploymentMode::MultiTenant,
            ..ServerConfig::default()
        };
        let state = DefaultServerDependencies::new(config).await.expect("the state").into_state();
        let server = Server::with_state(state.config.clone(), state).await.expect("a server");
        let bound = server.bind().await.expect("bind");
        let url = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            url,
            client: reqwest::Client::new(),
            _server: Box::new((serving, dir)),
        }
    }

    fn request(&self, method: Method, path: &str, role: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(token(role))
    }

    /// The status, and the body of a refusal (a stream's body has no end).
    async fn send(&self, request: reqwest::RequestBuilder) -> (StatusCode, String) {
        let response = request.send().await.expect("the server answers");
        let status = response.status();
        let body = match status {
            StatusCode::FORBIDDEN => response.text().await.expect("the refusal's body"),
            _ => String::new(),
        };
        (status, body)
    }
}

/// Whether the answer is the refusal of a role that only reads, with its
/// sentence naming the role.
fn is_the_refusal(answer: &(StatusCode, String), role: &str) -> bool {
    let (status, body) = answer;
    *status == StatusCode::FORBIDDEN
        && body.contains(READ_ONLY_ROLE_REFUSAL)
        && body.contains(&role.replace('_', " "))
}

/// Whatever the route, a method other than `GET` and `HEAD` is
/// refused before it, with a sentence for the person; reads go on, and so does
/// every request of a role that may change things.
#[tokio::test]
async fn a_role_that_only_reads_is_refused_every_method_but_get_and_head() {
    let hub = Hub::start().await;
    let changes = [
        (Method::POST, "/api/v1/tasks"),
        (Method::POST, "/api/v1/sessions/none/stop"),
        (Method::PUT, "/api/v1/user/telemetry-badge-config"),
        (Method::PATCH, "/api/v1/sessions/none"),
        (Method::DELETE, "/api/v1/sessions/none"),
        (Method::POST, "/api/v1/notifications/none/respond"),
        (Method::POST, "/api/v1/manager/conversations/none/read"),
    ];
    for role in READ_ONLY {
        for (method, path) in &changes {
            let request = hub.request(method.clone(), path, role).json(&json!({}));
            let answer = hub.send(request).await;
            assert!(
                is_the_refusal(&answer, role),
                "{role} {method} {path} was not refused: {answer:?}"
            );
        }
        for method in [Method::GET, Method::HEAD] {
            let (status, _) = hub.send(hub.request(method.clone(), "/api/v1/sessions", role)).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{role} {method} /sessions is a read"
            );
        }
    }
    let request = hub.request(Method::DELETE, "/api/v1/sessions/none", "operator");
    let answer = hub.send(request).await;
    assert!(
        !is_the_refusal(&answer, "operator"),
        "an operator's request is the route's to answer: {answer:?}"
    );
}

/// A WebSocket is refused before it opens, on its own routes and
/// wherever else an upgrade is asked for.
#[tokio::test]
async fn a_role_that_only_reads_opens_no_websocket() {
    let hub = Hub::start().await;
    let upgrade = |path: &str, role: &str| {
        hub.request(Method::GET, path, role)
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
    };
    let sockets = [
        "/api/v1/sessions/none/terminal",
        "/api/v1/sessions/none/subprocesses/none/terminal",
        "/api/v1/voice/calls/none/media",
        "/api/v1/notifications/none/remote-view/ws",
        "/novnc/none/websockify",
        "/api/v1/sessions",
    ];
    for role in READ_ONLY {
        for path in sockets {
            let answer = hub.send(upgrade(path, role)).await;
            assert!(
                is_the_refusal(&answer, role),
                "{role} opened a WebSocket on {path}: {answer:?}"
            );
        }
        // Without the upgrade the listed routes are refused as well.
        let answer = hub.send(hub.request(Method::GET, sockets[0], role)).await;
        assert!(is_the_refusal(&answer, role), "{role}: {answer:?}");
    }
    let answer = hub.send(upgrade(sockets[0], "operator")).await;
    assert!(
        !is_the_refusal(&answer, "operator"),
        "an operator's terminal is the route's to answer: {answer:?}"
    );
}

/// Each `GET` route that changes something is refused, and so is
/// its `HEAD`, which runs the same handler. A route that changes something
/// only when a parameter asks for it stays a read without the parameter.
#[tokio::test]
async fn a_role_that_only_reads_is_refused_each_get_that_changes_something() {
    let hub = Hub::start().await;
    let changing = [
        "/api/v1/chat/slack/install",
        "/api/v1/chat/slack/oauth-callback?code=c&state=s",
        "/api/v1/chat/github/install-callback?installation_id=1&state=s",
        "/api/v1/chat/linear/user-oauth-callback?code=c&state=s",
        "/api/v1/notifications/none/remote-view",
        "/novnc/none/vnc.html",
        "/api/v1/daemon-channel",
        "/api/v1/sessions/none/delivery-operations/none?retrieved_by=none",
        "/api/v1/areqs?refresh=true",
        "/api/v1/voice/rings/events?surface=phone",
        "/api/v1/plugin/tui-frames?viewer=v1",
        "/api/v1/tasks/none/graph",
        "/api/v1/tasks/none/operations",
        "/api/v1/tasks/none/operations/none",
        "/api/v1/tasks/none/operations/none/wait",
        "/api/v1/tasks/none/workflow-runs",
        "/api/v1/tasks/none/workflow-runs/none",
        "/api/v1/tasks/none/workflow-runs/none/wait",
    ];
    assert_eq!(
        changing.len(),
        CHANGING_GET_ROUTES.len(),
        "each listed route has its request here"
    );
    for role in READ_ONLY {
        for path in changing {
            let answer = hub.send(hub.request(Method::GET, path, role)).await;
            assert!(
                is_the_refusal(&answer, role),
                "{role} GET {path} was not refused: {answer:?}"
            );
            // A `HEAD` has no body to say why.
            let (status, _) = hub.send(hub.request(Method::HEAD, path, role)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} HEAD {path}");
        }
        for path in ["/api/v1/areqs", "/api/v1/voice/rings/events"] {
            let answer = hub.send(hub.request(Method::GET, path, role)).await;
            assert!(
                !is_the_refusal(&answer, role),
                "{role} {path} is a read: {answer:?}"
            );
        }
    }
    let answer = hub.send(hub.request(Method::GET, changing[0], "operator")).await;
    assert!(
        !is_the_refusal(&answer, "operator"),
        "an operator's request is the route's to answer: {answer:?}"
    );
}

/// The configuration the platform signs and validates its tokens with.
fn platform_tokens() -> JwtConfig {
    JwtConfig {
        secret: SECRET.to_string(),
        ..JwtConfig::default()
    }
}

/// A platform token of `user`, naming `org` where the vault relay looks for it.
fn platform_bearer(user: &str, org: Option<&str>) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = AccessTokenClaims {
        sub: user.to_string(),
        email: format!("{user}@example.test"),
        org_id: org.map(str::to_string),
        tenant_id: None,
        role: None,
        iss: None,
        aud: None,
        exp: now + 900,
        iat: now,
    };
    let token = create_access_token(&platform_tokens(), &claims).expect("sign the token");
    format!("Bearer {token}")
}

/// The platform router's gate in front of a route that answers everything,
/// over a database where each user is named after their role in [`ORG`], and
/// `viewer` is an owner of [`OTHER_ORG`].
async fn gated_platform_router() -> axum::Router {
    sqlx::any::install_default_drivers();
    let pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("open the membership database");
    for statement in [
        "CREATE TABLE orgs (id TEXT PRIMARY KEY, status TEXT NOT NULL)",
        "CREATE TABLE org_members (org_id TEXT, user_id TEXT, role TEXT, status TEXT)",
        "CREATE TABLE auth_sessions (id_hash TEXT PRIMARY KEY, user_id TEXT, auth_level TEXT, \
         csrf_token TEXT NOT NULL, expires_at TEXT NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.expect("create a membership table");
    }
    for org in [ORG, OTHER_ORG] {
        sqlx::query("INSERT INTO orgs (id, status) VALUES ($1, 'active')")
            .bind(org)
            .execute(&pool)
            .await
            .expect("add an organization");
    }
    for (org, user, role) in [
        (ORG, "viewer", "viewer"),
        (ORG, "billing_admin", "billing_admin"),
        (ORG, "owner", "owner"),
        (OTHER_ORG, "viewer", "owner"),
    ] {
        sqlx::query(
            "INSERT INTO org_members (org_id, user_id, role, status) \
             VALUES ($1, $2, $3, 'active')",
        )
        .bind(org)
        .bind(user)
        .bind(role)
        .execute(&pool)
        .await
        .expect("add a member");
    }
    sqlx::query(
        "INSERT INTO auth_sessions (id_hash, user_id, auth_level, csrf_token, expires_at) \
         VALUES ($1, 'owner', 'authenticated', 'made-up-csrf', '2999-01-01T00:00:00.000Z')",
    )
    .bind(ah_auth::hash_session_id(OWNER_SESSION))
    .execute(&pool)
    .await
    .expect("add the owner's browser session");
    axum::Router::new().fallback(|| async { "the route answered" }).layer(
        axum::middleware::from_fn_with_state(
            PlatformRoleGate {
                pool,
                jwt_config: platform_tokens(),
            },
            refuse_read_only_role_on_platform_router,
        ),
    )
}

/// On the platform routes the role is the caller's in the
/// organization the path names (on the vault relay, the one the token names),
/// so a viewer of one organization still acts in another they own; and a
/// request that acts in no organization goes on.
#[tokio::test]
async fn a_role_that_only_reads_is_refused_on_the_platform_routes() {
    let router = gated_platform_router().await;
    let send = |method: Method, path: String, bearer: Option<String>| {
        let router = router.clone();
        async move {
            let mut request = Request::builder().method(method.as_str()).uri(path);
            if let Some(bearer) = bearer {
                request = request.header("authorization", bearer);
            }
            let response = router
                .oneshot(request.body(Body::empty()).expect("a request"))
                .await
                .expect("the router answers");
            let status = StatusCode::from_u16(response.status().as_u16()).expect("a status");
            let body =
                axum::body::to_bytes(response.into_body(), 64 * 1024).await.expect("the body");
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };

    for role in READ_ONLY {
        let bearer = || Some(platform_bearer(role, Some(ORG)));
        for (method, path) in [
            (Method::POST, format!("/api/v1/orgs/{ORG}/invitations")),
            (Method::PATCH, format!("/api/v1/orgs/{ORG}")),
            (Method::DELETE, format!("/api/v1/orgs/{ORG}/sso")),
            (
                Method::POST,
                format!("/api/v1/orgs/{}/teams", ORG.to_uppercase()),
            ),
            (Method::PUT, "/api/v1/vault/objects/a".to_string()),
        ] {
            let answer = send(method.clone(), path.clone(), bearer()).await;
            assert!(
                is_the_refusal(&answer, role),
                "{role} {method} {path} reached the platform: {answer:?}"
            );
        }
        let escaped = format!("/api/v1/orgs/%31{}/teams", &ORG[1..]);
        let (status, _) = send(Method::POST, escaped, bearer()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "an escaped organization");
        for (method, path) in [
            (Method::GET, format!("/api/v1/orgs/{ORG}/members")),
            (Method::POST, "/api/v1/auth/logout".to_string()),
            (Method::POST, "/api/v1/orgs".to_string()),
        ] {
            let (status, _) = send(method.clone(), path.clone(), bearer()).await;
            assert_eq!(status, StatusCode::OK, "{role} {method} {path}");
        }
    }
    let teams = |org: &str| format!("/api/v1/orgs/{org}/teams");
    for (who, path, bearer) in [
        ("an owner", teams(ORG), Some(platform_bearer("owner", None))),
        (
            "a viewer elsewhere, an owner here",
            teams(OTHER_ORG),
            Some(platform_bearer("viewer", Some(ORG))),
        ),
        ("nobody", teams(ORG), None),
        (
            "a stranger",
            teams(ORG),
            Some(platform_bearer("stranger", None)),
        ),
        (
            "a personal vault",
            "/api/v1/vault/devices".to_string(),
            Some(platform_bearer("viewer", None)),
        ),
    ] {
        let (status, body) = send(Method::POST, path, bearer).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{who} is the platform's to answer: {body}"
        );
    }
    // Two credentials in one request: each caller is judged, and a cookie
    // that names no session hides nobody.
    for (session, role, status) in [
        (OWNER_SESSION, "owner", StatusCode::OK),
        (OWNER_SESSION, "viewer", StatusCode::FORBIDDEN),
        ("no-such-session", "viewer", StatusCode::FORBIDDEN),
    ] {
        let request = Request::builder()
            .method("POST")
            .uri(teams(ORG))
            .header(
                "cookie",
                format!("{}={session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("authorization", platform_bearer(role, None))
            .body(Body::empty())
            .expect("a request");
        let response = router.clone().oneshot(request).await.expect("the router answers");
        assert_eq!(
            response.status().as_u16(),
            status.as_u16(),
            "a cookie ({session}) beside the token of a member with the role {role}"
        );
    }
}

/// The billing is `billing_admin`'s to change, one listed request after the
/// other, and nothing beside it is; a `viewer` changes none of it.
#[tokio::test]
async fn a_billing_admin_changes_the_billing_and_a_viewer_does_not() {
    let router = gated_platform_router().await;
    let send = |method: Method, path: String, role: &str| {
        let request = Request::builder()
            .method(method.as_str())
            .uri(path)
            .header("authorization", platform_bearer(role, Some(ORG)))
            .body(Body::empty())
            .expect("a request");
        let router = router.clone();
        async move { router.oneshot(request).await.expect("the router answers").status().as_u16() }
    };
    for (method, pattern) in BILLING_CHANGES {
        let path = pattern
            .replace(":org_id", ORG)
            .replace(":pm_id", "pm_made_up")
            .replace(":sku", "sku");
        let status = send(method.clone(), path.clone(), "billing_admin").await;
        assert_eq!(status, 200, "a billing admin's {method} {pattern}");
        let status = send(method.clone(), path, "viewer").await;
        assert_eq!(status, 403, "a viewer's {method} {pattern}");
    }
    for (method, rest) in [
        (Method::PATCH, ""),
        (Method::DELETE, ""),
        (Method::PUT, "/subscription"),
        (Method::DELETE, "/payment-methods"),
        (Method::POST, "/invitations"),
        (Method::PATCH, "/members/owner"),
        (Method::POST, "/executors"),
        (Method::PUT, "/sso"),
    ] {
        let path = format!("/api/v1/orgs/{ORG}{rest}");
        let status = send(method.clone(), path, "billing_admin").await;
        assert_eq!(status, 403, "{method} {rest} is no billing");
    }
}

/// What is the person's own stays theirs to change: their preferences, the
/// notifications addressed to them, their push subscriptions. Another's are
/// not, and an `operator` acknowledges as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_role_that_only_reads_changes_only_what_is_its_own() {
    // The base point of P-256: a key of the right form that belongs to nobody.
    const POINT: &str = "BGsX0fLhLEJH-Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT-NC4v4af5uO5-tKfA-\
                         eFivOM1drMV7Oy7ZAaDe_UfU";
    let hub = Box::pin(Hub::start_with_notifications()).await;
    let notify = |recipient: serde_json::Value| {
        let request = hub.request(Method::POST, "/api/v1/notifications", "operator").json(&json!({
            "recipient": recipient,
            "kind": "TaskCompletion",
            "urgency": "Medium",
            "source": { "kind": "infrastructure", "component": "tests" },
            "payload": {
                "title": "a title",
                "body": "a body",
                "body_format": "markdown",
                "attachments": [],
                "extras": {},
            },
            "expect_response": false,
        }));
        async move {
            let response = request.send().await.expect("the server answers");
            assert_eq!(response.status(), StatusCode::CREATED, "publish");
            let body: serde_json::Value = response.json().await.expect("a notification");
            let id = body["id"].as_str().expect("an id");
            format!("/api/v1/notifications/{id}")
        }
    };
    let state_of = |path: String| {
        let request = hub.request(Method::GET, &path, "operator");
        async move {
            let response = request.send().await.expect("the server answers");
            let body: serde_json::Value = response.json().await.expect("a notification");
            // Of the delivery: the notification itself is complete once delivered.
            body["deliveries"][0]["state"].as_str().expect("a state").to_string()
        }
    };
    let status = |method: Method, path: String, role: &str, body: serde_json::Value| {
        let request = hub.request(method, &path, role).json(&body);
        async move { request.send().await.expect("the server answers").status().as_u16() }
    };

    for role in READ_ONLY {
        let own = notify(json!({ "kind": "user", "id": format!("{role}@example.test") })).await;
        let answer = status(Method::POST, format!("{own}/acknowledge"), role, json!({})).await;
        assert_eq!(answer, 204, "{role} acknowledges their own notification");
        assert_eq!(state_of(own).await, "acknowledged");

        let other = notify(json!({ "kind": "user", "id": "owner@example.test" })).await;
        let answer = status(
            Method::POST,
            format!("{other}/acknowledge"),
            role,
            json!({}),
        )
        .await;
        assert_eq!(answer, 403, "{role} acknowledged another's notification");
        assert_eq!(state_of(other.clone()).await, "delivered", "{role}");
        let answer = status(
            Method::POST,
            format!("{other}/acknowledge"),
            "operator",
            json!({}),
        )
        .await;
        assert_eq!(answer, 204, "an operator acknowledges as before");

        let path = "/api/v1/user/preferences".to_string();
        let answer = status(Method::PUT, path, role, json!({ "theme": "dark" })).await;
        assert_eq!(answer, 200, "{role} sets their preferences");

        let path = "/api/v1/notification-preferences";
        let response = hub.request(Method::GET, path, role).send().await.expect("an answer");
        let order: serde_json::Value = response.json().await.expect("the reach order");
        let order = json!({ "reach_order": order["reach_order"] });
        let answer = status(Method::PUT, path.to_string(), role, order.clone()).await;
        assert_eq!(answer, 200, "{role} sets their reach order");
        let named = format!("{path}?user_id=owner@example.test");
        let answer = status(Method::PUT, named, role, order).await;
        assert_eq!(answer, 403, "{role} sets another's reach order");

        let path = "/api/v1/push/subscriptions";
        let subscription = json!({
            "endpoint": format!("http://127.0.0.1:9/{role}"),
            "keys": { "p256dh": POINT, "auth": "AAAAAAAAAAAAAAAAAAAAAA" },
            "device_id": "a-device",
            "device_label": null,
            "platform": "web",
        });
        let request = hub.request(Method::POST, path, role).json(&subscription);
        let response = request.send().await.expect("the server answers");
        assert_eq!(response.status(), StatusCode::CREATED, "{role} subscribes");
        let body: serde_json::Value = response.json().await.expect("the subscription");
        let own = format!("{path}/{}", body["id"].as_str().expect("an id"));
        let other = if role == "viewer" {
            "billing_admin"
        } else {
            "viewer"
        };
        let answer = status(Method::DELETE, own.clone(), other, json!({})).await;
        assert_eq!(answer, 404, "{other} removes the subscription of {role}");
        let answer = status(Method::POST, format!("{own}/test"), role, json!({})).await;
        assert_eq!(answer, 403, "{role} makes the server call an address");
        let answer = status(Method::DELETE, own, role, json!({})).await;
        assert_eq!(answer, 204, "{role} removes their subscription");
    }
}

/// Start a multi-tenant server with its ACP gateway.
async fn acp_gateway() -> (String, tokio::task::JoinHandle<()>) {
    Box::pin(common::acp::spawn_acp_server(
        |config| {
            config.deployment_mode = DeploymentMode::MultiTenant;
            config.api_key = None;
            config.jwt_secret = Some(SECRET.to_string());
        },
        None,
    ))
    .await
}

/// The connection to the ACP gateway is refused.
#[tokio::test]
async fn a_role_that_only_reads_does_not_connect_to_the_acp_gateway() {
    let (url, server) = acp_gateway().await;
    for role in READ_ONLY {
        let request = common::acp::acp_request_with_bearer(&url, &token(role));
        let answer = match tokio_tungstenite::connect_async(request).await {
            Err(WsError::Http(response)) => response.status().as_u16(),
            Err(error) => panic!("{role}: the gateway did not answer: {error}"),
            Ok(_) => 101,
        };
        assert_eq!(answer, 403, "{role} on the ACP gateway");
    }
    let request = common::acp::acp_request_with_bearer(&url, &token("operator"));
    let connected = tokio_tungstenite::connect_async(request).await;
    assert!(
        connected.is_ok(),
        "an operator connects: {:?}",
        connected.err()
    );
    server.abort();
}
