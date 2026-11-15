// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M4** verification of the authenticated badge
//! settings routes on a multi-tenant deployment
//! (`specs/Public-Telemetry-Badges.md` § "Badge Scope Across
//! Organizations", HTTP Endpoints §3):
//!
//! - `GET` / `PUT /api/v1/user/telemetry-badge-config`: the signed-in user's
//!   settings, validated (handle form, a handle for an enabled badge, a taken
//!   handle), with the included-organizations list (included, hidden by the
//!   user, opted out by the organization); organization ids never reach the
//!   public JSON.
//! - `GET` / `PUT /api/v1/org/telemetry-badge-settings`: an organization's
//!   opt-out, which only an administrator of that organization may change.
//!
//! The real server bound in process over its in-memory SQLite database in
//! multi-tenant mode. Requests carry HS256 JWTs signed in the test with the
//! server's configured secret, exactly as the tenant middleware validates
//! them (`sub` the user, `org_id` the organization, `roles` the membership
//! role); no identity provider is involved because the no-outside-world rule
//! forbids a real one, and the JWT path is the deployment's own credential.
//! Nothing else is mocked.

use ah_local_db::{
    BadgeOrgSettingsStore, CreateTaskParams, TaskId, TaskStore, TenantContext, TenantId,
};
use ah_rest_api_contract::CreateTaskRequest;
use ah_rest_api_contract::telemetry_badge::{
    OrgTelemetryBadgeSettings, TelemetryBadgeConfigResponse,
};
use ah_rest_server::Server;
use ah_rest_server::config::{DeploymentMode, ServerConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::state::AppState;
use jsonwebtoken::{EncodingKey, Header, encode};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;

const JWT_SECRET: &str = "telemetry-badge-settings-test-secret";

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn token(user: &str, org: &str, role: &str) -> String {
    encode(
        &Header::default(),
        &Claims {
            sub: user.to_string(),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            org_id: Some(org.to_string()),
            project_id: None,
            roles: vec![role.to_string()],
        },
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

struct Harness {
    state: AppState,
    base: String,
    http: reqwest::Client,
    serve: tokio::task::JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

impl Harness {
    async fn start() -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: ":memory:".to_string(),
            deployment_mode: DeploymentMode::MultiTenant,
            jwt_secret: Some(JWT_SECRET.to_string()),
            ..ServerConfig::default()
        };
        let state = DefaultServerDependencies::new(config.clone())
            .await
            .expect("dependencies")
            .into_state();
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            state,
            base,
            http: reqwest::Client::new(),
            serve,
        }
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (u16, String) {
        let mut request = self.http.request(method, format!("{}{path}", self.base));
        if let Some(bearer) = bearer {
            request = request.bearer_auth(bearer);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("request");
        (
            response.status().as_u16(),
            response.text().await.expect("body"),
        )
    }

    /// A session of a task `user` created in `org`.
    async fn session_in(&self, org: &str, user: &str) {
        let tenant = TenantContext::new(TenantId::new(org).expect("tenant id"));
        let task_id = format!("task-{}", uuid::Uuid::new_v4());
        TaskStore::new(self.state.db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "badge settings".to_string(),
                workspace_path: None,
                created_by_user_id: Some(user.to_string()),
            })
            .await
            .expect("task");
        let request: CreateTaskRequest = serde_json::from_value(json!({
            "prompt": "badge settings",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "output": { "format": "text", "flavor": "native" },
            "agents": [{
                "agent": { "software": "claude", "version": "latest" },
                "model": "sonnet",
                "count": 1,
            }],
        }))
        .expect("request");
        let store = DatabaseSessionStore::new(Arc::clone(&self.state.db));
        let template = store.create_session(&request).await.expect("create").pop().expect("id");
        let mut session = store.get_session(&template).await.expect("get").expect("session");
        session.session.id = uuid::Uuid::new_v4().to_string();
        session.session.org_id = Some(org.to_string());
        store.insert_session(session, Some(task_id), None).await.expect("insert");
    }
}

fn new_org() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn org_badge_opt_out_is_set_by_administrators_only() {
    let harness = Harness::start().await;
    let (org_a, org_b) = (new_org(), new_org());
    let path = "/api/v1/org/telemetry-badge-settings";
    let member = token("user-member", &org_a, "member");
    let owner = token("user-owner", &org_a, "owner");
    let other_owner = token("user-other", &org_b, "owner");
    let opted_out = |org: String| {
        let pool = harness.state.badge_store_pool().clone();
        async move { BadgeOrgSettingsStore::new(&pool).opted_out(&org).await.expect("read") }
    };

    // No credential: refused before the handler.
    let (status, _) = harness
        .send(
            reqwest::Method::PUT,
            path,
            None,
            Some(json!({"badges_opt_out": true})),
        )
        .await;
    assert_eq!(status, 401);
    // A member may read but not change it.
    let (status, body) = harness.send(reqwest::Method::GET, path, Some(&member), None).await;
    assert_eq!(status, 200, "{body}");
    let read: OrgTelemetryBadgeSettings = serde_json::from_str(&body).expect("settings");
    assert!(!read.badges_opt_out);
    let (status, body) = harness
        .send(
            reqwest::Method::PUT,
            path,
            Some(&member),
            Some(json!({"badges_opt_out": true})),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(
        !opted_out(org_a.clone()).await,
        "a refused change writes nothing"
    );

    // The organization's owner sets it, for that organization alone.
    let (status, body) = harness
        .send(
            reqwest::Method::PUT,
            path,
            Some(&owner),
            Some(json!({"badges_opt_out": true})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(opted_out(org_a.clone()).await);
    assert!(!opted_out(org_b.clone()).await);
    let (_, body) = harness.send(reqwest::Method::GET, path, Some(&member), None).await;
    assert!(
        serde_json::from_str::<OrgTelemetryBadgeSettings>(&body)
            .expect("settings")
            .badges_opt_out
    );
    // Another organization's owner reaches only their own.
    let (status, _) = harness
        .send(
            reqwest::Method::PUT,
            path,
            Some(&other_owner),
            Some(json!({"badges_opt_out": false})),
        )
        .await;
    assert_eq!(status, 200);
    assert!(
        opted_out(org_a.clone()).await,
        "org B's owner cannot clear org A's opt-out"
    );
    let (status, _) = harness
        .send(
            reqwest::Method::PUT,
            path,
            Some(&owner),
            Some(json!({"badges_opt_out": false})),
        )
        .await;
    assert_eq!(status, 200);
    assert!(!opted_out(org_a).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn badge_config_round_trips_hidden_orgs_and_keeps_org_ids_private() {
    let harness = Harness::start().await;
    let (org_a, org_hidden, org_out) = (new_org(), new_org(), new_org());
    harness.session_in(&org_a, "user-alice").await;
    let alice = token("user-alice", &org_a, "member");
    let bob = token("user-bob", &org_a, "member");
    let path = "/api/v1/user/telemetry-badge-config";

    // Defaults: disabled, nothing hidden, alice's session organization
    // included.
    let (status, body) = harness.send(reqwest::Method::GET, path, Some(&alice), None).await;
    assert_eq!(status, 200, "{body}");
    let initial: TelemetryBadgeConfigResponse = serde_json::from_str(&body).expect("config");
    assert!(!initial.config.enabled);
    assert_eq!(initial.revision, 0);
    let listed = |response: &TelemetryBadgeConfigResponse| {
        response
            .organizations
            .iter()
            .map(|org| (org.org_id.clone(), org.included, org.hidden, org.opted_out))
            .collect::<Vec<_>>()
    };
    assert_eq!(listed(&initial), [(org_a.clone(), true, false, false)]);

    // Validation.
    for (bad, why) in [
        (json!({"enabled": true}), "an enabled badge needs a handle"),
        (json!({"handle": "a/b"}), "handle form"),
        (json!({"handle": "-x"}), "handle form"),
        (
            json!({"hidden_org_ids": (0..300).map(|index| format!("org-{index}")).collect::<Vec<_>>()}),
            "hidden list bound",
        ),
    ] {
        let (status, body) =
            harness.send(reqwest::Method::PUT, path, Some(&alice), Some(bad)).await;
        assert_eq!(status, 400, "{why}: {body}");
    }
    let (status, _) = harness
        .send(
            reqwest::Method::PUT,
            path,
            Some(&bob),
            Some(json!({"enabled": true, "handle": "shared"})),
        )
        .await;
    assert_eq!(status, 200);
    let (status, _) = harness
        .send(
            reqwest::Method::PUT,
            path,
            Some(&alice),
            Some(json!({"enabled": true, "handle": "SHARED"})),
        )
        .await;
    assert_eq!(status, 409, "a handle another user holds, in any case");

    // An organization that opted out, and two hidden ones.
    let opt_out = token("user-carol", &org_out, "owner");
    let (status, _) = harness
        .send(
            reqwest::Method::PUT,
            "/api/v1/org/telemetry-badge-settings",
            Some(&opt_out),
            Some(json!({"badges_opt_out": true})),
        )
        .await;
    assert_eq!(status, 200);
    let config = json!({
        "enabled": true,
        "handle": "alice",
        "visibility": { "expose_git_throughput": true, "expose_project_and_repo_counts": true },
        "hidden_org_ids": [org_out.clone(), org_hidden.clone(), org_hidden.clone()],
    });
    let (status, body) = harness.send(reqwest::Method::PUT, path, Some(&alice), Some(config)).await;
    assert_eq!(status, 200, "{body}");
    let saved: TelemetryBadgeConfigResponse = serde_json::from_str(&body).expect("config");
    assert_eq!(saved.revision, 1);
    let mut expected_hidden = vec![org_hidden.clone(), org_out.clone()];
    expected_hidden.sort();
    assert_eq!(
        saved.config.hidden_org_ids, expected_hidden,
        "sorted, deduplicated"
    );
    let mut expected = vec![
        (org_a.clone(), true, false, false),
        (org_hidden.clone(), false, true, false),
        (org_out.clone(), false, true, true),
    ];
    expected.sort();
    assert_eq!(listed(&saved), expected);
    // GET returns the same.
    let (_, body) = harness.send(reqwest::Method::GET, path, Some(&alice), None).await;
    assert_eq!(
        serde_json::from_str::<TelemetryBadgeConfigResponse>(&body).expect("config"),
        saved
    );

    // The public JSON (no credential) names none of the organizations.
    let (status, public) = harness
        .send(
            reqwest::Method::GET,
            "/api/v1/users/alice/telemetry-badge.json",
            None,
            None,
        )
        .await;
    assert_eq!(status, 200, "{public}");
    for org in [&org_a, &org_hidden, &org_out] {
        assert!(!public.contains(org.as_str()), "{org} in {public}");
    }
    let (status, svg) = harness
        .send(
            reqwest::Method::GET,
            "/badges/users/alice/telemetry.svg",
            None,
            None,
        )
        .await;
    assert_eq!(status, 200);
    for org in [&org_a, &org_hidden, &org_out] {
        assert!(!svg.contains(org.as_str()));
    }
}
