// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The owner of a vault relay request (`specs/Credential-Minting-and-Sync.md`
//! § "The owner of a relay request").
//!
//! Each test boots the REAL server (`Server::with_state`) and drives
//! `/api/v1/vault/objects` and `/api/v1/vault/enrollments` over HTTP. The
//! handlers, the router, the tenant middleware and the on-disk stores are the
//! production code. The only substitution is the two storage directories
//! (`AH_VAULT_OBJECTS_DIR`, `AH_VAULT_ENROLLMENTS_DIR`, the handlers'
//! documented overrides). Each test sets them to folders of its own and runs
//! serially, so no other test of this binary observes them.
//!
//! The multi-tenant tests have two organizations and two teams in the first:
//!
//! | Caller  | Organization | Role     | Team   |
//! | ------- | ------------ | -------- | ------ |
//! | alice   | first        | member   | first  |
//! | bob     | first        | member   | second |
//! | carol   | first        | owner    | first  |
//! | olga    | first        | operator | none   |
//! | alice'  | second       | member   | none   |
//!
//! alice' carries the same user id as alice, in the other organization. A
//! test server without a hosted pool keeps every caller at the organization
//! level, so the team claims are carried but grant nothing; they are there so
//! that a rule that let a team reach a store would show.
//!
//! The store of a multi-tenant caller is the account's: no other caller, of
//! any role, team or organization, lists, reads, replaces, grants or removes
//! what is in it, and another account's id answers exactly as an id that does
//! not exist. A single-user server has one owner whatever the request says.
//! All fixtures are invented.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use serial_test::serial;

const JWT_SECRET: &str = "vault-relay-owner-test-secret-0123456789abcdef";
const ORG_ONE: &str = "33333333-3333-3333-3333-333333333333";
const ORG_TWO: &str = "44444444-4444-4444-4444-444444444444";
const TEAM_ONE: &str = "55555555-5555-5555-5555-555555555555";
const TEAM_TWO: &str = "66666666-6666-6666-6666-666666666666";
/// The task of the agent whose SDK token the tests present, in the first
/// organization. It exists and is running, so the token is refused for the
/// route it calls and for nothing else.
const AGENT_TASK: &str = "vault-relay-agent-task";
/// The default organization of a single-user server.
const TENANT_ZERO: &str = "00000000-0000-0000-0000-000000000000";

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
    active_team_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ah_manager_session: Option<String>,
}

fn bearer(sub: &str, org_id: &str, role: &str, team: Option<&str>) -> String {
    signed(Claims {
        sub: sub.to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec![role.to_string()],
        active_team_id: team.map(str::to_string),
        ah_manager_session: None,
    })
}

/// A Manager's token: a person's claims plus the Manager session claim.
fn manager_bearer(sub: &str, org_id: &str) -> String {
    signed(Claims {
        sub: sub.to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["owner".to_string()],
        active_team_id: None,
        ah_manager_session: Some("manager-session-1".to_string()),
    })
}

fn signed(claims: Claims) -> String {
    let token = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode the test JWT");
    format!("Bearer {token}")
}

/// The callers of the multi-tenant tests (see the module table).
struct Callers {
    alice: String,
    bob: String,
    carol: String,
    olga: String,
    alice_elsewhere: String,
}

impl Callers {
    fn new() -> Self {
        Self {
            alice: bearer("idp|alice", ORG_ONE, "user", Some(TEAM_ONE)),
            bob: bearer("idp|bob", ORG_ONE, "user", Some(TEAM_TWO)),
            carol: bearer("idp|carol", ORG_ONE, "owner", Some(TEAM_ONE)),
            olga: bearer("idp|olga", ORG_ONE, "operator", None),
            alice_elsewhere: bearer("idp|alice", ORG_TWO, "user", None),
        }
    }

    /// Everyone but alice, with a name for the assertion messages.
    fn others(&self) -> [(&'static str, &str); 4] {
        [
            ("a member of another team", self.bob.as_str()),
            ("an owner of the organization", self.carol.as_str()),
            ("an operator of the organization", self.olga.as_str()),
            (
                "the same user id in another organization",
                self.alice_elsewhere.as_str(),
            ),
        ]
    }
}

/// A served test server and its stores.
struct Relay {
    base: String,
    http: Client,
    objects_dir: PathBuf,
    enrollments_dir: PathBuf,
    /// Mints an agent SDK token of the server's own issuer for an organization.
    sdk_token_for: Box<dyn Fn(&str) -> String + Send + Sync>,
    _store: tempfile::TempDir,
    serving: tokio::task::JoinHandle<()>,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.serving.abort();
        for handle in self.abort_handles.drain(..) {
            handle.abort();
        }
    }
}

impl Relay {
    async fn start(deployment_mode: DeploymentMode) -> Self {
        let store = tempfile::tempdir().expect("relay store dir");
        let objects_dir = store.path().join("objects");
        let enrollments_dir = store.path().join("enrollments");
        // Read by the handlers on every request; the tests of this binary run
        // one at a time (`#[serial]`), each with its own folders.
        std::env::set_var("AH_VAULT_OBJECTS_DIR", &objects_dir);
        std::env::set_var("AH_VAULT_ENROLLMENTS_DIR", &enrollments_dir);

        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind address"),
            deployment_mode,
            jwt_secret: match deployment_mode {
                DeploymentMode::MultiTenant => Some(JWT_SECRET.to_string()),
                _ => None,
            },
            ..Default::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("server dependencies");
        let (state, abort_handles) = deps.into_state_with_abort_handles();
        if deployment_mode == DeploymentMode::MultiTenant {
            let org = ah_local_db::TenantContext::new(
                ah_local_db::TenantId::new(ORG_ONE).expect("organization id"),
            );
            ah_local_db::TaskStore::for_database(state.db.as_ref(), &org)
                .create(&ah_local_db::CreateTaskParams {
                    id: Some(ah_local_db::TaskId(AGENT_TASK.to_string())),
                    prompt: "an agent of the first organization".to_string(),
                    workspace_path: None,
                    created_by_user_id: Some("idp|alice".to_string()),
                })
                .await
                .expect("seed the agent's task");
        }
        let sdk_tokens = state.sdk_tokens.clone();
        let sdk_token_for = Box::new(move |org: &str| {
            let token = sdk_tokens
                .mint_manager_token_for_tenant(AGENT_TASK, Some(org))
                .expect("mint an SDK token");
            format!("AhSdkToken {token}")
        });
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind the server");
        let base = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let http = Client::builder().timeout(Duration::from_secs(10)).build().expect("client");
        let healthz = format!("{base}/api/v1/healthz");
        let mut healthy = false;
        for _ in 0..200 {
            if http.get(&healthz).send().await.is_ok_and(|r| r.status().is_success()) {
                healthy = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(healthy, "the server never became healthy at {healthz}");
        Self {
            base,
            http,
            objects_dir,
            enrollments_dir,
            sdk_token_for,
            _store: store,
            serving,
            abort_handles,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/vault/{path}", self.base)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: Option<&str>,
        user_hint: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = self.http.request(method, self.url(path));
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }
        if let Some(user) = user_hint {
            request = request.header("X-User-Id", user);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        let text = response.text().await.expect("response body");
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, value)
    }

    async fn get(&self, path: &str, auth: &str) -> (StatusCode, Value) {
        self.send(reqwest::Method::GET, path, Some(auth), None, None).await
    }

    async fn put(&self, path: &str, auth: &str, body: Value) -> (StatusCode, Value) {
        self.send(reqwest::Method::PUT, path, Some(auth), None, Some(body)).await
    }

    async fn post(&self, path: &str, auth: &str, body: Value) -> (StatusCode, Value) {
        self.send(reqwest::Method::POST, path, Some(auth), None, Some(body)).await
    }

    async fn delete(&self, path: &str, auth: &str) -> (StatusCode, Value) {
        self.send(reqwest::Method::DELETE, path, Some(auth), None, None).await
    }
}

fn object_body(ciphertext: &str, version: i64) -> Value {
    json!({"ciphertext": ciphertext, "version": version, "baseVersion": version - 1})
}

fn request_body(id: &str, name: &str) -> Value {
    json!({"request": {"id": id, "name": name, "x25519": "00ff", "fingerprint": "AB12"}})
}

fn listed_object_ids(list: &Value) -> Vec<String> {
    list["objects"]
        .as_array()
        .expect("objects array")
        .iter()
        .map(|row| row["objectId"].as_str().expect("objectId").to_string())
        .collect()
}

fn listed_request_ids(list: &Value) -> Vec<String> {
    list["requests"]
        .as_array()
        .expect("requests array")
        .iter()
        .map(|row| row["requestId"].as_str().expect("requestId").to_string())
        .collect()
}

/// `answer` with every occurrence of `id` replaced, so that the answers for
/// two ids can be compared.
fn without_id(answer: &(StatusCode, Value), id: &str) -> (StatusCode, String) {
    (answer.0, answer.1.to_string().replace(id, "<id>"))
}

/// Every file under `dir`, relative to it, with `/` between its parts.
fn files_under(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(
                    path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/"),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn each_account_lists_reads_and_writes_only_its_own_vault_objects() {
    let relay = Relay::start(DeploymentMode::MultiTenant).await;
    let callers = Callers::new();
    let id = "acct_work_example.test_claude";
    let unknown = "acct_nobody_example.test_codex";
    let alices = "a1a1a1a1a1a1a1a1";

    assert_eq!(
        relay
            .put(
                &format!("objects/{id}"),
                &callers.alice,
                object_body(alices, 1)
            )
            .await
            .0,
        StatusCode::OK,
        "alice stores her object"
    );

    for (who, auth) in callers.others() {
        let (status, list) = relay.get("objects", auth).await;
        assert_eq!(status, StatusCode::OK, "{who} lists");
        assert!(
            listed_object_ids(&list).is_empty(),
            "{who} must list none of alice's objects: {list}"
        );

        let held = relay.get(&format!("objects/{id}"), auth).await;
        let absent = relay.get(&format!("objects/{unknown}"), auth).await;
        assert_eq!(
            held.0,
            StatusCode::NOT_FOUND,
            "{who} cannot read alice's object: {held:?}"
        );
        assert_eq!(
            without_id(&held, id),
            without_id(&absent, unknown),
            "{who} gets for alice's id exactly the answer for an id that does not exist"
        );

        // The next version of alice's object is not alice's to someone else:
        // for them the id starts again at version 1.
        let (status, _) =
            relay.put(&format!("objects/{id}"), auth, object_body("0bad0bad", 2)).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{who} cannot write the next version of alice's object"
        );
    }

    // Each of the others writes the same id: a separate object in a separate store.
    for (n, (who, auth)) in callers.others().into_iter().enumerate() {
        let theirs = format!("0{n}0{n}0{n}0{n}");
        let (status, stored) =
            relay.put(&format!("objects/{id}"), auth, object_body(&theirs, 1)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{who} has a store of their own: {stored}"
        );
        let (_, read) = relay.get(&format!("objects/{id}"), auth).await;
        assert_eq!(
            read["ciphertext"],
            theirs.as_str(),
            "{who} reads back their own object"
        );
    }

    let (status, mine) = relay.get(&format!("objects/{id}"), &callers.alice).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        mine["ciphertext"], alices,
        "alice's object is untouched by the others"
    );
    assert_eq!(mine["version"], 1, "alice's object is still at version 1");
    let (_, list) = relay.get("objects", &callers.alice).await;
    assert_eq!(
        listed_object_ids(&list),
        vec![id.to_string()],
        "alice lists her one object"
    );

    // Five owners, five stored files; and none of them under the organization alone.
    let on_disk = files_under(&relay.objects_dir);
    let objects: Vec<&String> =
        on_disk.iter().filter(|path| path.ends_with(&format!("{id}.json"))).collect();
    assert_eq!(objects.len(), 5, "one stored object per owner: {on_disk:?}");
    for org in [ORG_ONE, ORG_TWO] {
        assert!(
            !on_disk.contains(&format!("{org}/{id}.json")),
            "no object is stored for an organization as a whole: {on_disk:?}"
        );
    }

    // On a multi-tenant server the account is the credential's: a header that
    // names alice gives bob his own object, never hers.
    let (status, read) = relay
        .send(
            reqwest::Method::GET,
            &format!("objects/{id}"),
            Some(&callers.bob),
            Some("idp|alice"),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bob reads with a header naming alice"
    );
    assert_eq!(
        read["ciphertext"], "00000000",
        "a header naming alice reads bob's own object: {read}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn each_account_sees_grants_and_removes_only_its_own_enrollment_requests() {
    let relay = Relay::start(DeploymentMode::MultiTenant).await;
    let callers = Callers::new();
    let id = "req0alice0laptop";
    let unknown = "req0nobody0at0all";

    let (status, _) = relay
        .post(
            "enrollments",
            &callers.alice,
            request_body(id, "alice-laptop"),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "alice's new device posts its request"
    );

    for (who, auth) in callers.others() {
        let (status, list) = relay.get("enrollments", auth).await;
        assert_eq!(status, StatusCode::OK, "{who} lists");
        assert!(
            listed_request_ids(&list).is_empty(),
            "{who} must not see alice's pending request: {list}"
        );

        let held = relay.get(&format!("enrollments/{id}"), auth).await;
        let absent = relay.get(&format!("enrollments/{unknown}"), auth).await;
        assert_eq!(
            held.0,
            StatusCode::NOT_FOUND,
            "{who} cannot read alice's request: {held:?}"
        );
        assert_eq!(
            without_id(&held, id),
            without_id(&absent, unknown),
            "{who} gets for alice's request exactly the answer for one that does not exist"
        );

        let granted = relay
            .put(
                &format!("enrollments/{id}/grant"),
                auth,
                json!({"grant": {"from": who}}),
            )
            .await;
        let granted_absent = relay
            .put(
                &format!("enrollments/{unknown}/grant"),
                auth,
                json!({"grant": {"from": who}}),
            )
            .await;
        assert_eq!(
            granted.0,
            StatusCode::NOT_FOUND,
            "{who} cannot grant alice's request"
        );
        assert_eq!(
            without_id(&granted, id),
            without_id(&granted_absent, unknown)
        );

        // alice's request id is free in everyone else's store: a request of
        // their own under it is created, not refused as one that exists.
        let (status, body) =
            relay.post("enrollments", auth, request_body(id, "someone-else")).await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{who} posts a request of their own under alice's id: {body}"
        );

        let (status, _) = relay.delete(&format!("enrollments/{id}"), auth).await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "a delete stays idempotent for {who}"
        );
    }

    let (status, entry) = relay.get(&format!("enrollments/{id}"), &callers.alice).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "alice's request survived every other caller: {entry}"
    );
    assert!(
        entry.get("grant").is_none(),
        "nobody else granted alice's request: {entry}"
    );
    assert_eq!(entry["request"]["name"], "alice-laptop");
    let (_, list) = relay.get("enrollments", &callers.alice).await;
    assert_eq!(listed_request_ids(&list), vec![id.to_string()]);

    // alice's own device grants it, and alice's joiner reads that grant.
    let (status, _) = relay
        .put(
            &format!("enrollments/{id}/grant"),
            &callers.alice,
            json!({"grant": {"from": "alice"}}),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "alice's own device grants her request"
    );
    let (_, entry) = relay.get(&format!("enrollments/{id}"), &callers.alice).await;
    assert_eq!(entry["grant"]["from"], "alice");
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn the_cap_of_pending_enrollment_requests_counts_each_account_apart() {
    let relay = Relay::start(DeploymentMode::MultiTenant).await;
    let callers = Callers::new();
    for n in 0..32 {
        let (status, _) = relay
            .post(
                "enrollments",
                &callers.bob,
                request_body(&format!("bob{n}"), "bob"),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "bob's request {n} is within his cap"
        );
    }
    let (status, _) = relay.post("enrollments", &callers.bob, request_body("bob32", "bob")).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "bob's 33rd request is over his cap"
    );

    for (who, auth) in [
        ("alice", callers.alice.as_str()),
        ("carol", callers.carol.as_str()),
    ] {
        let (status, body) =
            relay.post("enrollments", auth, request_body(&format!("{who}0"), who)).await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{who} still posts while another member is at the cap: {body}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn an_account_id_of_any_form_has_a_store_of_its_own_and_an_empty_one_has_none() {
    let relay = Relay::start(DeploymentMode::MultiTenant).await;
    let id = "acct_shared_example.test_claude";
    // User ids an identity provider may issue that are not one path segment.
    let uri_user = bearer("https://idp.example.test/users/7", ORG_ONE, "user", None);
    let dotted_user = bearer("..", ORG_ONE, "user", None);
    let plain_user = bearer("7", ORG_ONE, "user", None);
    for (n, (who, auth)) in [
        ("uri", &uri_user),
        ("dotted", &dotted_user),
        ("plain", &plain_user),
    ]
    .into_iter()
    .enumerate()
    {
        let mine = format!("c{n}c{n}");
        let (status, body) = relay.put(&format!("objects/{id}"), auth, object_body(&mine, 1)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the {who} user id has a store: {body}"
        );
        let (_, read) = relay.get(&format!("objects/{id}"), auth).await;
        assert_eq!(
            read["ciphertext"],
            mine.as_str(),
            "the {who} user reads its own object"
        );
        let (status, body) =
            relay.post("enrollments", auth, request_body(&format!("r{n}"), who)).await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "the {who} user posts a request: {body}"
        );
        let (_, list) = relay.get("enrollments", auth).await;
        assert_eq!(
            listed_request_ids(&list),
            vec![format!("r{n}")],
            "the {who} user's own list"
        );
    }
    for path in files_under(&relay.objects_dir) {
        assert!(
            !path.contains("..") && !path.contains("idp.example.test"),
            "a user id is never a path: {path}"
        );
    }

    // A token whose user id is empty names no account.
    let nobody = bearer("", ORG_ONE, "owner", None);
    for (method, path, body) in [
        (reqwest::Method::GET, "objects".to_string(), None),
        (reqwest::Method::GET, format!("objects/{id}"), None),
        (
            reqwest::Method::PUT,
            format!("objects/{id}"),
            Some(object_body("dd", 1)),
        ),
        (reqwest::Method::GET, "enrollments".to_string(), None),
        (
            reqwest::Method::POST,
            "enrollments".to_string(),
            Some(request_body("e0", "e")),
        ),
        (reqwest::Method::GET, "enrollments/r0".to_string(), None),
        (
            reqwest::Method::PUT,
            "enrollments/r0/grant".to_string(),
            Some(json!({"grant": {}})),
        ),
        (reqwest::Method::DELETE, "enrollments/r0".to_string(), None),
    ] {
        let (status, answer) = relay.send(method.clone(), &path, Some(&nobody), None, body).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} with no user id is refused: {answer}"
        );
        assert!(
            answer.to_string().contains("the vault relay needs an authenticated account"),
            "{method} {path} with no user id is refused by the relay itself: {answer}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_single_user_server_keeps_one_vault_whatever_the_request_names() {
    let relay = Relay::start(DeploymentMode::SingleUser).await;
    let id = "acct_home_example.test_claude";
    let (status, _) = relay
        .send(
            reqwest::Method::PUT,
            &format!("objects/{id}"),
            None,
            Some("laptop-user"),
            Some(object_body("5151", 1)),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the single user stores an object");
    for hint in [None, Some("laptop-user"), Some("someone-else")] {
        let (status, read) = relay
            .send(
                reqwest::Method::GET,
                &format!("objects/{id}"),
                None,
                hint,
                None,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "X-User-Id {hint:?} reads the one vault"
        );
        assert_eq!(read["ciphertext"], "5151");
        let (_, list) = relay.send(reqwest::Method::GET, "objects", None, hint, None).await;
        assert_eq!(listed_object_ids(&list), vec![id.to_string()]);
    }
    assert_eq!(
        files_under(&relay.objects_dir),
        vec![
            format!("{TENANT_ZERO}/.lock"),
            format!("{TENANT_ZERO}/{id}.json")
        ],
        "a single-user server stores its objects where it always has"
    );

    let (status, _) = relay
        .send(
            reqwest::Method::POST,
            "enrollments",
            None,
            Some("laptop-user"),
            Some(request_body("homereq", "desktop")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = relay
        .send(
            reqwest::Method::PUT,
            "enrollments/homereq/grant",
            None,
            Some("someone-else"),
            Some(json!({"grant": {"from": "laptop"}})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "any device of the single user grants the request"
    );
    let (_, entry) = relay
        .send(
            reqwest::Method::GET,
            "enrollments/homereq",
            None,
            None,
            None,
        )
        .await;
    assert_eq!(entry["grant"]["from"], "laptop");
    assert_eq!(
        files_under(&relay.enrollments_dir),
        vec![format!("{TENANT_ZERO}/homereq.json")],
        "a single-user server stores its enrollment requests where it always has"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn agent_manager_and_session_credentials_reach_no_vault_route() {
    let relay = Relay::start(DeploymentMode::MultiTenant).await;
    let callers = Callers::new();
    let id = "acct_agent_example.test_claude";
    let request = "req0alice0phone";
    let (status, _) = relay
        .put(
            &format!("objects/{id}"),
            &callers.alice,
            object_body("abab", 1),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = relay.post("enrollments", &callers.alice, request_body(request, "p")).await;
    assert_eq!(status, StatusCode::CREATED);
    let objects_before = files_under(&relay.objects_dir);
    let enrollments_before = files_under(&relay.enrollments_dir);

    // Each credential with the refusal of its own layer: the SDK allowlist (the
    // agent's task exists and runs, so the token is live), the Manager token's
    // deny-by-default list, and the data gate.
    let credentials = [
        (
            "an agent SDK token",
            (relay.sdk_token_for)(ORG_ONE),
            "SDK token is not authorized for this REST endpoint",
        ),
        (
            "a Manager token with alice's own user id",
            manager_bearer("idp|alice", ORG_ONE),
            "a Manager token may not call this route",
        ),
        (
            "a session capability token",
            "AhSessionToken not-a-real-token".to_string(),
            "a session capability token is accepted only on data endpoints",
        ),
    ];
    for (who, auth, refusal) in &credentials {
        for (method, path, body) in [
            (reqwest::Method::GET, "objects".to_string(), None),
            (reqwest::Method::GET, format!("objects/{id}"), None),
            (
                reqwest::Method::PUT,
                format!("objects/{id}"),
                Some(object_body("cdcd", 2)),
            ),
            (reqwest::Method::GET, "enrollments".to_string(), None),
            (
                reqwest::Method::POST,
                "enrollments".to_string(),
                Some(request_body("agent0", "agent")),
            ),
            (reqwest::Method::GET, format!("enrollments/{request}"), None),
            (
                reqwest::Method::PUT,
                format!("enrollments/{request}/grant"),
                Some(json!({"grant": {"from": "agent"}})),
            ),
            (
                reqwest::Method::DELETE,
                format!("enrollments/{request}"),
                None,
            ),
        ] {
            let (status, answer) = relay.send(method.clone(), &path, Some(auth), None, body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{who} is refused on {method} {path}: {answer}"
            );
            assert!(
                answer.to_string().contains(*refusal),
                "{who} is refused by its own layer on {method} {path}: {answer}"
            );
        }
    }

    assert_eq!(
        files_under(&relay.objects_dir),
        objects_before,
        "no object changed"
    );
    assert_eq!(
        files_under(&relay.enrollments_dir),
        enrollments_before,
        "no enrollment entry changed"
    );
    let (_, entry) = relay.get(&format!("enrollments/{request}"), &callers.alice).await;
    assert!(
        entry.get("grant").is_none(),
        "nobody granted alice's request: {entry}"
    );
}
