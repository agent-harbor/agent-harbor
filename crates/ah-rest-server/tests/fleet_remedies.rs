// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remedies routes (`specs/Fleet-Balance/Remedies.md` § REST; FBAL-M4):
//! `GET /api/v1/fleet/remedies?status=&kind=`, `GET …/{id}`,
//! `POST …/{id}/dismiss`, and the `remedy` events of the fleet event stream,
//! over HTTP from a real server on a loopback port.
//!
//! No remedy kind generates records yet (each is a later plan), so every
//! test seeds records through the server's own store path
//! (`ah_rest_server::fleet_remedies::insert`, the database the routes read),
//! not through a stand-in.
//!
//! The rest of the server state comes from [`MockServerDependencies`], as in
//! `fleet_balance_skeleton.rs`: its mock task controller and session store
//! are never reached by these handlers, and it is the crate's cheapest
//! complete `AppState`. The fleet event stream needs a balance source
//! (without one it answers `501`), so the stream test installs the
//! production snapshot seam, `fleet_balance_channel`, with nothing
//! published. Multi-tenant servers authenticate with HS256 JWTs signed by a
//! test secret, as `fleet_balance_live.rs` does.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_local_db::{Database, FleetRemedies};
use ah_rest_api_contract::fleet_balance::FLEET_EVENTS_PATH;
use ah_rest_api_contract::fleet_remedies::{
    FLEET_REMEDIES_PATH, OfferedRemedy, REMEDY_EVENT, Remedy, RemedyAutonomy, RemedyCategory,
    RemedyId, RemedyItems, RemedyOption, RemedyPrice, RemedyStatus,
};
use ah_rest_server::Server;
use ah_rest_server::config::{AcpConfig, DeploymentMode, ServerConfig};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::fleet_balance::{FleetBalancePublisher, fleet_balance_channel};
use ah_rest_server::fleet_remedies::{self, RemedyEvents};
use ah_rest_server::mock_dependencies::MockServerDependencies;
use chrono::{DateTime, TimeZone, Utc};
use futures::StreamExt as _;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// The organization a single-user server keeps its one fleet under.
const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;

const TEST_JWT_SECRET: &str = "fbal-m4-test-secret-for-jwt-signing-not-for-production";
const ORG_A: &str = "123e4567-e89b-12d3-a456-426614174000";
const ORG_B: &str = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";

/// How long any one wait on the server may take before the test fails.
const WAIT: Duration = Duration::from_secs(20);

/// The prefix of every remedies problem type.
const PROBLEM_PREFIX: &str = "https://docs.agent-harbor.com/errors/fleet-remedies/";

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 9, 8, 0, 0).single().expect("valid time")
}

/// A `status` remedy `n` of `action` in `pool`; option 0 is priced at 4.25
/// USD so a price leak is visible, option 1 is free.
fn remedy(n: u8, action: &str, pool: &str, status: RemedyStatus) -> Remedy {
    Remedy {
        id: RemedyId::from_parts(t0().timestamp_millis(), [n; 10]),
        kind: RemedyCategory::of_action(action).expect("catalogue name"),
        action: action.to_string(),
        pool: pool.to_string(),
        condition: format!("balance:deficit:{pool}:test"),
        options: vec![
            RemedyOption {
                effect_sessions: 4.0,
                time_to_effect_seconds: 600,
                price: Some(RemedyPrice {
                    amount: Some(4.25),
                    currency: "USD".to_string(),
                    source: "price-book".to_string(),
                    fetched_at: Some(t0()),
                }),
                detail: json!({"machine_class": "16-core"}),
            },
            RemedyOption {
                effect_sessions: 2.0,
                time_to_effect_seconds: 60,
                price: None,
                detail: json!({}),
            },
        ],
        autonomy: RemedyAutonomy::Prepare,
        status,
        accepted_by: None,
        accepted_option: None,
        accepted_at: None,
        evidence: Vec::new(),
        created_at: t0(),
        updated_at: t0(),
        summary: format!("Get more throughput by testing {n}"),
        runs_inline: false,
        href: None,
    }
}

/// A server on a loopback port, stopped when dropped, with the store
/// handles the tests seed through.
struct TestServer {
    base_url: String,
    /// A GUI token of a single-user server (the routes are data endpoints).
    ui: String,
    db: std::sync::Arc<Database>,
    events: RemedyEvents,
    /// Kept so the balance source stays open; nothing is published.
    _publisher: FleetBalancePublisher,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn config(mode: DeploymentMode) -> ServerConfig {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        enable_cors: true,
        deployment_mode: mode,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    if mode == DeploymentMode::MultiTenant {
        config.jwt_secret = Some(TEST_JWT_SECRET.to_string());
    }
    config
}

impl TestServer {
    /// Boxed for the stack, as `fleet_balance_skeleton.rs` explains.
    async fn start(mode: DeploymentMode) -> Self {
        Box::pin(Self::start_unboxed(mode)).await
    }

    async fn start_unboxed(mode: DeploymentMode) -> Self {
        let config = config(mode);
        let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
        let mut state = deps.into_state();
        // The stream needs a balance source; nothing is published on it.
        let (publisher, source) = fleet_balance_channel();
        state.fleet_balance = Some(source);
        let ui = format!(
            "AhUiToken {}",
            state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint a GUI token")
        );
        let db = state.db.clone();
        let events = state.fleet_remedy_events.clone();
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let server = Self {
            base_url,
            ui,
            db,
            events,
            _publisher: publisher,
            handle,
        };
        let client = Client::new();
        let url = server.url("/api/v1/healthz");
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Ok(response) = client.get(&url).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server not healthy at {url}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        server
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    async fn seed(&self, org: &str, remedy: &Remedy, rank: Option<i64>) {
        fleet_remedies::insert(&self.db, &self.events, org, remedy, rank)
            .await
            .expect("seed a remedy");
    }
}

#[derive(serde::Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn bearer(org: &str, roles: &[&str]) -> String {
    let claims = Claims {
        sub: "fbal-m4-user".to_string(),
        exp: (Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org.to_string()),
        project_id: None,
        roles: roles.iter().map(|r| r.to_string()).collect(),
    };
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT");
    format!("Bearer {token}")
}

/// One response: status, content type and body (JSON, or `Null`).
struct Answer {
    status: StatusCode,
    content_type: String,
    text: String,
    json: Value,
}

async fn send(request: reqwest::RequestBuilder, authorization: &str) -> Answer {
    let request = if authorization.is_empty() {
        request
    } else {
        request.header(reqwest::header::AUTHORIZATION, authorization)
    };
    let response = request.send().await.expect("send the request");
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let text = tokio::time::timeout(Duration::from_secs(5), response.text())
        .await
        .expect("the body ends")
        .expect("read the body");
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    Answer {
        status,
        content_type,
        text,
        json,
    }
}

async fn get(server: &TestServer, path: &str, authorization: &str) -> Answer {
    send(Client::new().get(server.url(path)), authorization).await
}

async fn dismiss(server: &TestServer, id: &RemedyId, body: &str, authorization: &str) -> Answer {
    let path = format!("{FLEET_REMEDIES_PATH}/{id}/dismiss");
    let request = Client::new()
        .post(server.url(&path))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    send(request, authorization).await
}

/// Every key anywhere in `value`.
fn keys_of(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                out.push(key.clone());
                keys_of(inner, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| keys_of(item, out)),
        _ => {}
    }
}

/// The popup's remedies fixtures (`specs/Fleet-Balance/fixtures/*/
/// fleet-remedies.*.json`), which `crates/ah-background/src/fleet_popup/
/// reads.rs` reads.
fn popup_fixtures() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/Fleet-Balance/fixtures");
    let mut found = Vec::new();
    for scenario in std::fs::read_dir(&root).expect("fixtures directory") {
        let dir = scenario.expect("fixture entry").path();
        if !dir.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(&dir).expect("scenario directory") {
            let path = file.expect("scenario entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if name.starts_with("fleet-remedies.") && name.ends_with(".json") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// `GET ?status=offered` serves the popup's projection: in rank order, the
/// exact item shape of the popup's fixtures (which still read as the
/// contract's projection, readable ids included), `href` null, and no price
/// or option anywhere although every seeded remedy has a priced option.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_offered_remedies_are_the_popup_projection_in_rank_order() {
    let server = TestServer::start(DeploymentMode::SingleUser).await;
    let second = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    let first = remedy(2, "operator.delegate", "any", RemedyStatus::Offered);
    let third = remedy(3, "backlog.plan", "macos", RemedyStatus::Offered);
    let proposed = remedy(4, "inference.sign_in", "any", RemedyStatus::Proposed);
    server.seed(ORG, &second, Some(1)).await;
    server.seed(ORG, &first, Some(0)).await;
    server.seed(ORG, &third, Some(2)).await;
    server.seed(ORG, &proposed, Some(3)).await;

    let answer = get(
        &server,
        &format!("{FLEET_REMEDIES_PATH}?status=offered"),
        &server.ui,
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
    let ids: Vec<&str> = answer.json["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec![first.id.as_str(), second.id.as_str(), third.id.as_str()],
        "rank order, offered only"
    );

    // The fixtures' item keys, and every fixture reads as the projection.
    let mut fixture_keys = std::collections::BTreeSet::new();
    let fixtures = popup_fixtures();
    assert!(!fixtures.is_empty(), "the popup fixtures exist");
    for path in &fixtures {
        let text = std::fs::read_to_string(path).expect("read fixture");
        let parsed: RemedyItems<OfferedRemedy> = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("{} reads as the projection: {error}", path.display()));
        let value: Value = serde_json::from_str(&text).expect("fixture JSON");
        for item in value["items"].as_array().expect("items") {
            fixture_keys.extend(item.as_object().expect("item").keys().cloned());
        }
        drop(parsed);
    }
    for item in answer.json["items"].as_array().expect("items") {
        let keys: std::collections::BTreeSet<String> =
            item.as_object().expect("item").keys().cloned().collect();
        assert_eq!(keys, fixture_keys, "the popup's item shape");
        assert_eq!(item["href"], Value::Null, "no remedy page yet");
    }
    let mut keys = Vec::new();
    keys_of(&answer.json, &mut keys);
    for forbidden in ["price", "options", "amount", "currency"] {
        assert!(
            !keys.iter().any(|key| key == forbidden),
            "{forbidden}: {}",
            answer.text
        );
    }
    assert!(!answer.text.contains("4.25"), "no amount: {}", answer.text);
}

/// Without `status=offered` the items are full records, filtered by
/// `status` and `kind`; `GET {id}` serves one with its prices; unknown or
/// malformed ids are `404`; a malformed query is `400`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_full_records_filters_and_one_record() {
    let server = TestServer::start(DeploymentMode::SingleUser).await;
    let rent = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    let done = remedy(2, "compute.reclaim", "any", RemedyStatus::Done);
    let plan = remedy(3, "backlog.plan", "any", RemedyStatus::Proposed);
    for (record, rank) in [(&rent, Some(0)), (&done, None), (&plan, Some(1))] {
        server.seed(ORG, record, rank).await;
    }

    let all = get(&server, FLEET_REMEDIES_PATH, &server.ui).await;
    assert_eq!(all.status, StatusCode::OK, "{}", all.text);
    let items: RemedyItems<Remedy> = serde_json::from_value(all.json.clone()).expect("records");
    assert_eq!(
        items.items.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
        vec![rent.id.clone(), plan.id.clone(), done.id.clone()],
        "ranked first, then the unranked"
    );
    assert_eq!(items.items[0], rent, "the whole record round-trips");

    let compute = get(
        &server,
        &format!("{FLEET_REMEDIES_PATH}?kind=compute"),
        &server.ui,
    )
    .await;
    let ids: Vec<&str> = compute.json["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert_eq!(ids, vec![rent.id.as_str(), done.id.as_str()]);
    let done_only = get(
        &server,
        &format!("{FLEET_REMEDIES_PATH}?status=done&kind=compute"),
        &server.ui,
    )
    .await;
    assert_eq!(done_only.json["items"].as_array().map(Vec::len), Some(1));

    let one = get(
        &server,
        &format!("{FLEET_REMEDIES_PATH}/{}", rent.id),
        &server.ui,
    )
    .await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.text);
    assert_eq!(
        serde_json::from_value::<Remedy>(one.json).expect("record"),
        rent
    );

    for path in [
        format!("{FLEET_REMEDIES_PATH}/{}", RemedyId::from_parts(1, [9; 10])),
        format!("{FLEET_REMEDIES_PATH}/rem_delegate"),
    ] {
        let missing = get(&server, &path, &server.ui).await;
        assert_eq!(
            missing.status,
            StatusCode::NOT_FOUND,
            "{path}: {}",
            missing.text
        );
        assert_eq!(missing.content_type, "application/problem+json");
        assert_eq!(missing.json["type"], format!("{PROBLEM_PREFIX}not-found"));
    }
    for query in [
        "status=snoozed",
        "kind=disk",
        "status=offered&status=done",
        "status=",
    ] {
        let bad = get(
            &server,
            &format!("{FLEET_REMEDIES_PATH}?{query}"),
            &server.ui,
        )
        .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{query}: {}", bad.text);
        assert_eq!(bad.json["type"], format!("{PROBLEM_PREFIX}invalid-request"));
    }
}

/// `POST …/dismiss`: an offered remedy is dismissed and its action snoozed
/// for its pool for the default 24 hours or the asked snooze; `{"rule":
/// true}` also records the standing rule; a remedy in progress is declined
/// (it too ends `dismissed`); a final one is `409`, a bad body `400`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_dismiss_applies_the_dismissal_and_its_snooze() {
    let server = TestServer::start(DeploymentMode::SingleUser).await;
    let offered = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    let ruled = remedy(2, "backlog.hunt", "macos", RemedyStatus::Offered);
    let working = remedy(3, "inference.upgrade_plan", "any", RemedyStatus::InProgress);
    for record in [&offered, &ruled, &working] {
        server.seed(ORG, record, Some(0)).await;
    }

    let before = Utc::now();
    let answer = dismiss(&server, &offered.id, "{}", &server.ui).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
    let dismissed: Remedy = serde_json::from_value(answer.json).expect("the record");
    assert_eq!(dismissed.status, RemedyStatus::Dismissed);
    assert_eq!(dismissed.id, offered.id);
    let mut tx = server.db.begin_tenant_tx(ORG).await.expect("tenant tx");
    let until = FleetRemedies::snoozed_until(tx.as_mut(), ORG, "any", "compute.rent_managed")
        .await
        .expect("read the snooze")
        .expect("a snooze");
    let until = DateTime::parse_from_rfc3339(&until).expect("RFC 3339").with_timezone(&Utc);
    assert!(
        until >= before + chrono::Duration::hours(24)
            && until <= Utc::now() + chrono::Duration::hours(24),
        "the default 24-hour snooze: {until}"
    );
    drop(tx);

    let again = dismiss(&server, &offered.id, "{}", &server.ui).await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.text);
    assert_eq!(again.json["type"], format!("{PROBLEM_PREFIX}conflict"));

    let answer = dismiss(
        &server,
        &ruled.id,
        r#"{"rule": true, "snooze": "7d"}"#,
        &server.ui,
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
    let mut tx = server.db.begin_tenant_tx(ORG).await.expect("tenant tx");
    assert!(
        FleetRemedies::has_rule(tx.as_mut(), ORG, "macos", "backlog.hunt")
            .await
            .expect("rule")
    );
    let until = FleetRemedies::snoozed_until(tx.as_mut(), ORG, "macos", "backlog.hunt")
        .await
        .expect("read the snooze")
        .expect("a snooze");
    let until = DateTime::parse_from_rfc3339(&until).expect("RFC 3339").with_timezone(&Utc);
    assert!(
        until >= before + chrono::Duration::days(7),
        "the asked snooze: {until}"
    );
    drop(tx);

    let declined = dismiss(&server, &working.id, "", &server.ui).await;
    assert_eq!(declined.status, StatusCode::OK, "{}", declined.text);
    assert_eq!(declined.json["status"], "dismissed");
    // Remedies.md § Lifecycle, "Waiting on a person": a person who declines
    // the decision dismisses the remedy. Only the `Declined` step leaves
    // `waiting_on_person`, so a dismissal that sent `Dismissed` is a 409.
    let waiting = remedy(4, "inference.sign_in", "any", RemedyStatus::WaitingOnPerson);
    server.seed(ORG, &waiting, None).await;
    let declined = dismiss(&server, &waiting.id, "{}", &server.ui).await;
    assert_eq!(declined.status, StatusCode::OK, "{}", declined.text);
    assert_eq!(declined.json["status"], "dismissed");
    // Each dismissal names who dismissed it.
    let mut tx = server.db.begin_tenant_tx(ORG).await.expect("tenant tx");
    let snooze = FleetRemedies::snooze_of(tx.as_mut(), ORG, "any", "inference.sign_in")
        .await
        .expect("read the snooze")
        .expect("a snooze");
    assert_eq!(snooze.remedy_id, waiting.id.to_string());
    assert!(!snooze.dismissed_by.is_empty(), "{snooze:?}");
    drop(tx);

    for body in [
        r#"{"snooze": "tomorrow"}"#,
        r#"{"snooze": "0h"}"#,
        r#"{"later": true}"#,
        "[]",
    ] {
        let fresh = remedy(9, "compute.rent_spot", "any", RemedyStatus::Offered);
        let bad = dismiss(&server, &fresh.id, body, &server.ui).await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{body}: {}", bad.text);
        assert_eq!(bad.json["type"], format!("{PROBLEM_PREFIX}invalid-request"));
    }
}

/// The routes are data endpoints of the `account-limits` source: a
/// single-user server without a REST credential refuses a request with no
/// credential, on every route and method, with `401 data-auth-required`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_remedies_need_a_data_credential() {
    let server = TestServer::start(DeploymentMode::SingleUser).await;
    let offered = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    server.seed(ORG, &offered, Some(0)).await;
    for answer in [
        get(&server, FLEET_REMEDIES_PATH, "").await,
        get(
            &server,
            &format!("{FLEET_REMEDIES_PATH}?status=offered"),
            "",
        )
        .await,
        get(
            &server,
            &format!("{FLEET_REMEDIES_PATH}/{}", offered.id),
            "",
        )
        .await,
        dismiss(&server, &offered.id, "{}", "").await,
    ] {
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{}", answer.text);
        assert!(
            !answer.text.contains(offered.id.as_str()),
            "{}",
            answer.text
        );
    }
    // Nothing was dismissed.
    let record = get(
        &server,
        &format!("{FLEET_REMEDIES_PATH}/{}", offered.id),
        &server.ui,
    )
    .await;
    assert_eq!(record.json["status"], "offered");
}

/// Visibility follows the fleet balance: a caller of organization A with
/// no organization role gets the balance's `403` problem document on every
/// route, and the remedy is not dismissed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_caller_without_fleet_visibility_is_refused() {
    let server = TestServer::start(DeploymentMode::MultiTenant).await;
    let offered = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    server.seed(ORG_A, &offered, Some(0)).await;
    let unentitled = bearer(ORG_A, &[]);
    for answer in [
        get(&server, FLEET_REMEDIES_PATH, &unentitled).await,
        get(
            &server,
            &format!("{FLEET_REMEDIES_PATH}?status=offered"),
            &unentitled,
        )
        .await,
        get(
            &server,
            &format!("{FLEET_REMEDIES_PATH}/{}", offered.id),
            &unentitled,
        )
        .await,
        dismiss(&server, &offered.id, "{}", &unentitled).await,
    ] {
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.text);
        assert_eq!(answer.content_type, "application/problem+json");
        assert_eq!(
            answer.json["type"],
            "https://docs.agent-harbor.com/errors/fleet-balance/forbidden"
        );
        assert!(
            !answer.text.contains(offered.id.as_str()),
            "{}",
            answer.text
        );
    }
    let admin = get(
        &server,
        &format!("{FLEET_REMEDIES_PATH}/{}", offered.id),
        &bearer(ORG_A, &["admin"]),
    )
    .await;
    assert_eq!(admin.json["status"], "offered", "{}", admin.text);
}

/// Organization B's entitled caller never sees or changes organization A's
/// remedies: an empty list, `404` for A's id on read and dismissal, and A's
/// record unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_remedies_are_isolated_per_organization() {
    let server = TestServer::start(DeploymentMode::MultiTenant).await;
    let of_a = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    server.seed(ORG_A, &of_a, Some(0)).await;
    let a = bearer(ORG_A, &["admin"]);
    let b = bearer(ORG_B, &["admin"]);

    let listed_a = get(&server, FLEET_REMEDIES_PATH, &a).await;
    assert_eq!(
        listed_a.json["items"].as_array().map(Vec::len),
        Some(1),
        "{}",
        listed_a.text
    );
    for path in [
        FLEET_REMEDIES_PATH.to_string(),
        format!("{FLEET_REMEDIES_PATH}?status=offered"),
    ] {
        let listed_b = get(&server, &path, &b).await;
        assert_eq!(listed_b.status, StatusCode::OK, "{}", listed_b.text);
        assert_eq!(
            listed_b.json["items"],
            json!([]),
            "{path}: {}",
            listed_b.text
        );
    }
    let read_b = get(&server, &format!("{FLEET_REMEDIES_PATH}/{}", of_a.id), &b).await;
    assert_eq!(read_b.status, StatusCode::NOT_FOUND, "{}", read_b.text);
    let dismissed_b = dismiss(&server, &of_a.id, "{}", &b).await;
    assert_eq!(
        dismissed_b.status,
        StatusCode::NOT_FOUND,
        "{}",
        dismissed_b.text
    );
    let still = get(&server, &format!("{FLEET_REMEDIES_PATH}/{}", of_a.id), &a).await;
    assert_eq!(still.json["status"], "offered", "{}", still.text);
}

/// One SSE frame: its event name and its JSON data.
#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

/// Opens the fleet event stream and forwards each frame with JSON data.
async fn subscribe(
    server: &TestServer,
    authorization: &str,
) -> tokio::sync::mpsc::UnboundedReceiver<Frame> {
    subscribe_as(server, authorization, None).await
}

/// [`subscribe`], with the client tag `tag` (`tray`) when given.
async fn subscribe_as(
    server: &TestServer,
    authorization: &str,
    tag: Option<&str>,
) -> tokio::sync::mpsc::UnboundedReceiver<Frame> {
    let mut request = Client::new()
        .get(server.url(FLEET_EVENTS_PATH))
        .header(reqwest::header::AUTHORIZATION, authorization);
    if let Some(tag) = tag {
        request = request.header(ah_rest_api_contract::tray_traffic::TRAY_CLIENT_HEADER, tag);
    }
    let response = request.send().await.expect("open the stream");
    assert_eq!(response.status(), StatusCode::OK, "the event stream opens");
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(Ok(chunk)) = stream.next().await {
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<u8> = buffer.drain(..end + 2).collect();
                let mut event = "message".to_string();
                let mut data = String::new();
                for line in String::from_utf8_lossy(&frame).lines() {
                    if let Some(name) = line.strip_prefix("event:") {
                        event = name.trim().to_string();
                    } else if let Some(payload) = line.strip_prefix("data:") {
                        data.push_str(payload.trim_start());
                    }
                }
                if let Ok(data) = serde_json::from_str::<Value>(&data) {
                    if tx.send(Frame { event, data }).is_err() {
                        return;
                    }
                }
            }
        }
    });
    rx
}

/// Each stored change of a remedy is a `remedy` event on its
/// organization's fleet event stream, carrying the record after the change;
/// another organization's stream gets nothing of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_remedy_change_is_a_remedy_event_on_the_fleet_stream() {
    let server = TestServer::start(DeploymentMode::MultiTenant).await;
    let a = bearer(ORG_A, &["admin"]);
    let mut stream_a = subscribe(&server, &a).await;
    let mut stream_b = subscribe(&server, &bearer(ORG_B, &["admin"])).await;
    // The streams are open before the change; give the subscriptions a
    // moment to be registered with the server.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let offered = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    server.seed(ORG_A, &offered, Some(0)).await;
    let answer = dismiss(&server, &offered.id, "{}", &a).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);

    let mut statuses = Vec::new();
    while statuses.len() < 2 {
        let frame = tokio::time::timeout(WAIT, stream_a.recv())
            .await
            .expect("a remedy event in time")
            .expect("the stream stays open");
        if frame.event == REMEDY_EVENT {
            let record: Remedy = serde_json::from_value(frame.data).expect("a whole record");
            assert_eq!(record.id, offered.id);
            statuses.push(record.status);
        }
    }
    assert_eq!(
        statuses,
        vec![RemedyStatus::Offered, RemedyStatus::Dismissed]
    );

    let leaked = tokio::time::timeout(Duration::from_millis(500), async {
        while let Some(frame) = stream_b.recv().await {
            if frame.event == REMEDY_EVENT {
                return Some(frame);
            }
        }
        None
    })
    .await;
    assert!(
        !matches!(leaked, Ok(Some(_))),
        "organization B's stream got A's remedy: {leaked:?}"
    );
}

/// Remedies.md § REST (choice of 2026-12-10): a stream tagged as the tray's
/// receives each `remedy` event as the popup's projection, with no options,
/// prices or evidence; an untagged stream receives the full record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_tray_stream_gets_the_projection_others_the_record() {
    let server = TestServer::start(DeploymentMode::MultiTenant).await;
    let a = bearer(ORG_A, &["admin"]);
    let mut tray = subscribe_as(
        &server,
        &a,
        Some(ah_rest_api_contract::tray_traffic::TRAY_CLIENT_VALUE),
    )
    .await;
    let mut full = subscribe(&server, &a).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let offered = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    server.seed(ORG_A, &offered, Some(0)).await;

    let projected = next_remedy_event(&mut tray).await;
    let record = next_remedy_event(&mut full).await;

    let keys: std::collections::BTreeSet<String> =
        projected.as_object().expect("object").keys().cloned().collect();
    let expected: std::collections::BTreeSet<String> = [
        "action",
        "href",
        "id",
        "kind",
        "pool",
        "runs_inline",
        "summary",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(keys, expected, "the tray gets the projection: {projected}");
    let mut all = Vec::new();
    keys_of(&projected, &mut all);
    for forbidden in ["options", "price", "amount", "evidence"] {
        assert!(
            !all.iter().any(|key| key == forbidden),
            "{forbidden}: {projected}"
        );
    }
    assert!(
        !projected.to_string().contains("4.25"),
        "no amount: {projected}"
    );
    let record: Remedy = serde_json::from_value(record).expect("the full record");
    assert_eq!(
        record, offered,
        "others get the whole record, prices included"
    );
}

/// The data of the next `remedy` event on `stream`.
async fn next_remedy_event(stream: &mut tokio::sync::mpsc::UnboundedReceiver<Frame>) -> Value {
    loop {
        let frame = tokio::time::timeout(WAIT, stream.recv())
            .await
            .expect("a remedy event in time")
            .expect("the stream stays open");
        if frame.event == REMEDY_EVENT {
            return frame.data;
        }
    }
}
