// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may read and decide conversation dispatches, and read and set binding
//! budgets, on a multi-tenant server (campaign milestone WA5;
//! `specs/REST-Service/API.md`: `GET /api/v1/conversation-dispatches`,
//! `POST /api/v1/conversation-dispatches/{id}/{approve,reject}`,
//! `GET|PUT|DELETE /api/v1/binding-budgets/{binding}` — "Organization owner
//! or operator").
//!
//! A draft reply is the organization's outbound speech, and a binding budget
//! decides how much the organization's schedules and channels may spend:
//!
//! - a member of the organization without owner or operator authority is
//!   refused (`403`) on every route, and decides nothing;
//! - another organization's owner sees none of the dispatches, cannot approve
//!   or reject one by its id (`404`, as if it did not exist), and sets and
//!   reads only its own organization's budget of the same binding name;
//! - the owning organization's owner and operator are admitted (vacuity
//!   guard: the same calls that are refused above succeed for them, on the
//!   same rows).
//!
//! Mocks: `MockServerDependencies` supplies the server's non-database
//! collaborators (task controller, agents) that these routes never reach;
//! the database, the tenant middleware, the JWT validation and the handlers
//! are the production ones. Roles come from the signed JWT, as on a
//! multi-tenant server without the hosted membership pool.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

use ah_local_db::{ConversationDispatches, NewDispatch};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, Method, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

const JWT_SECRET: &str = "test-secret-for-conversation-dispatch-authorization";
const ORG_A: &str = "11111111-1111-1111-1111-111111111111";
const ORG_B: &str = "22222222-2222-2222-2222-222222222222";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-conversation-dispatch-authz-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn token(org_id: &str, user: &str, role: &str) -> String {
    let claims = Claims {
        sub: format!("{user}@{org_id}"),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec![role.to_string()],
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode the JWT")
}

struct Caller<'a> {
    base: &'a str,
    token: String,
    label: &'static str,
}

impl Caller<'_> {
    async fn call(
        &self,
        log: &mut TestLog,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Client::new()
            .request(method.clone(), format!("{}/api/v1{path}", self.base))
            .header("Authorization", format!("Bearer {}", self.token));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("send");
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        log.record(format!("{} {method} {path} -> {status} {text}", self.label));
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

/// Seed a draft reply in `org_id`: a dispatch whose task finished under
/// draft approval. Its id.
async fn seed_draft(db: &ah_local_db::Database, org_id: &str) -> String {
    let mut tx = db.begin_tenant_tx(org_id).await.expect("tenant tx");
    let (dispatch, created) = ConversationDispatches::record(
        tx.as_mut(),
        org_id,
        &NewDispatch {
            channel_id: "chan-a",
            channel_type: "telegram",
            conversation_id: "42",
            message_key: "msg:1",
            inbound_message_id: None,
            prompt: "hello",
            approval: "draft",
        },
    )
    .await
    .expect("record");
    assert!(created);
    assert!(
        ConversationDispatches::set_running(tx.as_mut(), org_id, &dispatch.dispatch_id, "task-1")
            .await
            .expect("running")
    );
    let running = ConversationDispatches::get(tx.as_mut(), org_id, &dispatch.dispatch_id)
        .await
        .expect("get")
        .expect("the dispatch");
    assert!(
        ConversationDispatches::set_finished(tx.as_mut(), org_id, &running, "the answer")
            .await
            .expect("finished")
    );
    tx.commit().await.expect("commit");
    dispatch.dispatch_id
}

#[tokio::test(flavor = "multi_thread")]
async fn test_conversation_dispatches_and_binding_budgets_are_the_owning_orgs_authority() {
    let mut log = TestLog::new("authority");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.path().join("server.sqlite").display().to_string(),
        ..ServerConfig::default()
    };
    let state = MockServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let db = state.db.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let draft = seed_draft(&db, ORG_A).await;
    let owner_a = Caller {
        base: &base,
        token: token(ORG_A, "alice", "owner"),
        label: "owner-a",
    };
    let operator_a = Caller {
        base: &base,
        token: token(ORG_A, "oscar", "operator"),
        label: "operator-a",
    };
    let member_a = Caller {
        base: &base,
        token: token(ORG_A, "mallory", "user"),
        label: "member-a",
    };
    let owner_b = Caller {
        base: &base,
        token: token(ORG_B, "bob", "owner"),
        label: "owner-b",
    };
    let binding = "/binding-budgets/schedule:nightly";
    let budget = |total: f64| Some(json!({ "unit": "tokens", "total": total }));

    // A member without owner or operator authority: refused everywhere.
    for (method, path, body) in [
        (Method::GET, "/conversation-dispatches".to_string(), None),
        (
            Method::POST,
            format!("/conversation-dispatches/{draft}/approve"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/conversation-dispatches/{draft}/reject"),
            Some(json!({})),
        ),
        (Method::GET, binding.to_string(), None),
        (Method::PUT, binding.to_string(), budget(1.0)),
        (Method::DELETE, binding.to_string(), None),
    ] {
        let (status, _) = member_a.call(&mut log, method.clone(), &path, body).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "a member is refused {method} {path}"
        );
    }

    // Another organization's owner: sees nothing, decides nothing.
    let (status, listed) =
        owner_b.call(&mut log, Method::GET, "/conversation-dispatches", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        listed["items"],
        json!([]),
        "another organization lists none of the dispatches"
    );
    for decision in ["approve", "reject"] {
        let (status, _) = owner_b
            .call(
                &mut log,
                Method::POST,
                &format!("/conversation-dispatches/{draft}/{decision}"),
                Some(json!({})),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "another organization cannot {decision} the draft by its id"
        );
    }
    // The same binding name is a different budget in each organization.
    let (status, set_b) = owner_b.call(&mut log, Method::PUT, binding, budget(5.0)).await;
    assert_eq!(status, StatusCode::OK, "{set_b}");
    assert_eq!(set_b["total"], json!(5.0));
    let (status, seen_a) = owner_a.call(&mut log, Method::GET, binding, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        seen_a.get("total").is_none(),
        "organization b's budget is not organization a's: {seen_a}"
    );
    let (status, _) = operator_a.call(&mut log, Method::PUT, binding, budget(100.0)).await;
    assert_eq!(status, StatusCode::OK, "an operator sets the budget");
    let (_, seen_b) = owner_b.call(&mut log, Method::GET, binding, None).await;
    assert_eq!(
        seen_b["total"],
        json!(5.0),
        "and organization b's is unchanged"
    );
    let (status, _) = owner_b.call(&mut log, Method::DELETE, binding, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, seen_a) = owner_a.call(&mut log, Method::GET, binding, None).await;
    assert_eq!(
        seen_a["total"],
        json!(100.0),
        "removing organization b's budget leaves organization a's"
    );

    // Vacuity: the owning organization's owner sees and decides the draft.
    let (status, listed) =
        owner_a.call(&mut log, Method::GET, "/conversation-dispatches", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["items"][0]["id"], json!(draft), "{listed}");
    assert_eq!(
        listed["items"][0]["state"],
        json!("draft"),
        "nothing above decided it"
    );
    let (status, approved) = owner_a
        .call(
            &mut log,
            Method::POST,
            &format!("/conversation-dispatches/{draft}/approve"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["state"], json!("approved"));
    assert_eq!(approved["decidedBy"], json!(format!("alice@{ORG_A}")));

    serving.abort();
}
