// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cloud-session client's calls beyond list, get, events and send, and
//! the edges of those four that `tests/client.rs` leaves open, against the
//! fixture server (spec `specs/3rd-Party-Agents/Claude-Code-Web.md`):
//!
//! * the base URL's credential check and the redacted `Debug` (§ Access
//!   token, § Test fixtures);
//! * a `log --follow` poll whose first page is new, and an explicit
//!   `duplicate: false` (§ Request shapes read from the 2.1.322 binary);
//! * the GitHub app check and the cloud environments (§ Verified programmatic
//!   surface, Endpoints; § `ah cloud preflight`);
//! * the usage read and the reset claim (§ Design: banked resets);
//! * a request that never gets an answer (`transport`).
//!
//! # Mocks
//!
//! * The server in `common` stands in for `api.anthropic.com`, as in
//!   `tests/client.rs`: the live account may not be written to (a reset claim
//!   spends a banked reset), its login must not be used from a test host, and
//!   the GitHub, environment and usage calls were read from the binary, not
//!   captured live. The answers are hand-made in the shapes the client's doc
//!   comments and the spec give.
//! * [`EnvironmentsServer`] stands in for the same API's
//!   `GET /v1/environment_providers`, which pages by an `after_id` query value
//!   that the common server does not match on. It is the same kind of real
//!   HTTP server on 127.0.0.1, recording each request.
//! * [`closing_server`] stands in for a connection that fails: a loopback
//!   listener that closes every connection unanswered, so a transport error
//!   happens at once, hermetically, without a timeout.
//!
//! Tokens are invented; no test reads this host's `~/.claude` or its
//! environment.

mod common;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use ah_claude_cloud::client::{
    ANTHROPIC_VERSION, CloudEnvironment, RepoAccess, base_url_from_override, validate_base_url,
};
use ah_claude_cloud::resets::{
    ClaimAnswer, ClaimSend, OAUTH_BETA, PROFILE_SCOPE, ResetClaimRequest, UsageRead,
};
use ah_claude_cloud::token::{AccessToken, LoadedToken};
use ah_claude_cloud::{CloudClient, CloudError};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use common::{FAR_FUTURE_MS, FixtureServer, Recorded, Route, TOKEN, fixture};
use serde_json::Value;
use url::Url;

/// The organization of the GitHub and environment calls.
const ORG: &str = "org-11111111-2222";

fn client_for(base: &Url) -> CloudClient {
    CloudClient::with_token(
        base.clone(),
        LoadedToken {
            token: AccessToken::new(TOKEN),
            expires_at_ms: Some(FAR_FUTURE_MS),
        },
    )
    .expect("client")
}

fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

/// A base URL carries no credentials (`validate_base_url`): a user name
/// alone, or a password alone, is refused as the two together are, so the
/// override cannot send the bearer token to a URL that carries another login.
#[test]
fn base_url_with_only_a_user_or_only_a_password_is_refused() {
    for bad in [
        "https://user@api.anthropic.com",
        "https://:pw@api.anthropic.com",
        "http://user@127.0.0.1:8080",
    ] {
        let url = Url::parse(bad).expect("a URL");
        assert_eq!(
            validate_base_url(&url).map_err(|e| e.code()),
            Err("invalid_base_url"),
            "{bad}"
        );
        assert_eq!(
            base_url_from_override(Some(bad)).map_err(|e| e.code()),
            Err("invalid_base_url"),
            "{bad}"
        );
    }
}

/// `CloudClient`'s `Debug` names the base URL it sends to and never the
/// token (its doc comment; spec § Access token: the token never appears in
/// `Debug` output).
#[test]
fn client_debug_names_the_base_url_and_redacts_the_token() {
    let base = Url::parse("http://127.0.0.1:9/").expect("base URL");
    let shown = format!("{:?}", client_for(&base));
    assert!(shown.contains(base.as_str()), "{shown}");
    assert!(shown.contains("[redacted]"), "{shown}");
    assert!(!shown.contains(TOKEN), "{shown}");
}

/// The events of a session that `ah cloud log --follow` polls.
const FOLLOW_PATH: &str = "/v1/code/sessions/session_follow01/events";

/// A `log --follow` poll resumed at a cursor whose first page brings events
/// beyond `after_seq` follows `next_cursor` to the end of the stream (spec
/// § Request shapes, Events: the first page of a resumed walk ends it only
/// when it holds nothing beyond the sequence the walk resumes after).
#[tokio::test]
async fn resumed_walk_whose_first_page_is_new_follows_the_stream() {
    let server = FixtureServer::start(vec![
        Route::get(
            FOLLOW_PATH,
            200,
            r#"{"data":[{"sequence_num":"5","payload":{"type":"user"}},{"sequence_num":"6","payload":{"type":"assistant"}},{"sequence_num":"7","payload":{"type":"user"}}],"next_cursor":"7"}"#,
        )
        .with_cursor("5"),
        Route::get(
            FOLLOW_PATH,
            200,
            r#"{"data":[{"sequence_num":"8","payload":{"type":"assistant"}}]}"#,
        )
        .with_cursor("7"),
    ])
    .await;
    let walk = client_for(&server.base)
        .events_walk("session_follow01", Some(5), Some("5"))
        .await
        .expect("a resumed poll");
    let seqs: Vec<u64> = walk.events.iter().filter_map(|e| e.sequence_num).collect();
    assert_eq!(seqs, [6, 7, 8], "every event after 5, from both pages");
    assert_eq!(walk.resume_cursor.as_deref(), Some("7"));
    let reads = server.requests();
    let cursors: Vec<Vec<&str>> = reads.iter().map(|r| r.query_values("cursor")).collect();
    assert_eq!(cursors, [["5"], ["7"]]);
}

/// A post answered `"duplicate": false` is not a duplicate: only `true`
/// means the server already held the uuid, so that a retry is safe (spec
/// § Request shapes, Sending a user message).
#[tokio::test]
async fn an_explicit_duplicate_false_is_not_a_duplicate() {
    let server = FixtureServer::start(vec![Route::post(
        "/v1/code/sessions/session_fresh01/events",
        201,
        r#"{"results":[{"sequence_num":"10","duplicate":false}]}"#,
    )])
    .await;
    let sent = client_for(&server.base)
        .post_user_message("session_fresh01", "hello")
        .await
        .expect("send");
    assert_eq!(sent.sequence_num, Some(10));
    assert!(!sent.duplicate);
}

fn repo_path(owner: &str, name: &str) -> String {
    format!("/api/oauth/organizations/{ORG}/code/repos/{owner}/{name}")
}

/// `repo_access` (the 2.1.322 binary's `checkGithubAppInstalled`; spec
/// § Endpoints): each documented answer is its `RepoAccess` value, a 401
/// that is not GitHub's `auth_required` is `login_expired`, any other answer
/// is `Refused` with the server's message, and an owner or name that is not
/// one plain path segment is refused before any request.
#[tokio::test]
async fn repo_access_maps_each_answer_and_refuses_unsafe_segments() {
    let server = FixtureServer::start(vec![
        Route::get(
            &repo_path("acme", "installed"),
            200,
            fixture("repo_access_installed.json"),
        ),
        Route::get(
            &repo_path("acme", "not-installed"),
            200,
            r#"{"repo":{"default_branch":"main"},"status":{"app_installed":false}}"#,
        ),
        Route::get(
            &repo_path("acme", "undetermined"),
            200,
            fixture("repo_access_undetermined.json"),
        ),
        Route::get(
            &repo_path("acme", "no-github"),
            401,
            fixture("repo_access_401_github_not_connected.json"),
        ),
        Route::get(
            &repo_path("acme", "expired"),
            401,
            r#"{"error":{"message":"invalid bearer token"}}"#,
        ),
        Route::get(
            &repo_path("acme", "oauth-401"),
            401,
            r#"{"error":{"message":"authentication required","details":{"error_code":"auth_required","type":"oauth"}}}"#,
        ),
        Route::get(
            &repo_path("acme", "unseen"),
            404,
            r#"{"error":{"message":"Not Found","details":{"error_code":"github_resource_not_found"}}}"#,
        ),
        Route::get(
            &repo_path("acme", "no-route"),
            404,
            r#"{"error":{"message":"no such route"}}"#,
        ),
        Route::get(
            &repo_path("acme", "blocked"),
            403,
            r#"{"error":{"message":"blocked by an organization policy"}}"#,
        ),
    ])
    .await;
    let client = client_for(&server.base);
    let refused = |status: u16, message: &str| RepoAccess::Refused {
        status,
        message: message.to_owned(),
    };
    for (name, want) in [
        ("installed", Ok(RepoAccess::AppInstalled)),
        ("not-installed", Ok(RepoAccess::AppNotInstalled)),
        ("undetermined", Ok(RepoAccess::Undetermined)),
        ("no-github", Ok(RepoAccess::GithubNotConnected)),
        ("expired", Err("login_expired")),
        ("oauth-401", Err("login_expired")),
        ("unseen", Ok(RepoAccess::RepoNotFound)),
        ("no-route", Ok(refused(404, "no such route"))),
        (
            "blocked",
            Ok(refused(403, "blocked by an organization policy")),
        ),
    ] {
        let got = client.repo_access(ORG, "acme", name).await.map_err(|e| e.code());
        assert_eq!(got, want, "{name}");
    }
    let reads = server.requests();
    assert_eq!(reads.len(), 9, "one request per call");
    for r in &reads {
        assert_eq!(r.method, Method::GET);
        assert_eq!(r.header("x-organization-uuid"), Some(ORG));
        assert_eq!(r.header("authorization"), Some(bearer().as_str()));
    }

    // An owner or name that is not one plain segment never reaches a path.
    for (owner, name) in [
        ("", "demo"),
        ("acme", ""),
        (".", "demo"),
        ("acme", ".."),
        ("acme/evil", "demo"),
        ("acme", "demo?x=1"),
        ("acme", "demo repo"),
        ("acme", "%2e%2e"),
    ] {
        let got = client.repo_access(ORG, owner, name).await;
        assert!(
            matches!(&got, Err(CloudError::Api { status: 0, .. })),
            "{owner:?}/{name:?}: {got:?}"
        );
    }
    assert_eq!(
        server.requests().len(),
        reads.len(),
        "nothing more was sent"
    );
}

/// One page of the environments server: the `after_id` it answers (`None`:
/// the first page) and its body.
type EnvironmentsPage = (Option<&'static str>, &'static str);

#[derive(Clone)]
struct EnvironmentsState {
    pages: Arc<Vec<EnvironmentsPage>>,
    log: Arc<Mutex<Vec<Recorded>>>,
}

/// `GET /v1/environment_providers` on 127.0.0.1, answered by the request's
/// `after_id` (see the module's `# Mocks`); a page it does not have is a 404.
/// Dropping it stops the server task.
struct EnvironmentsServer {
    base: Url,
    state: EnvironmentsState,
    task: tokio::task::JoinHandle<()>,
}

impl EnvironmentsServer {
    async fn start(pages: Vec<EnvironmentsPage>) -> Self {
        let state = EnvironmentsState {
            pages: Arc::new(pages),
            log: Arc::new(Mutex::new(Vec::new())),
        };
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind the environments server");
        let addr = listener.local_addr().expect("environments server address");
        let app = Router::new().fallback(answer_environments).with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve environments");
        });
        Self {
            base: Url::parse(&format!("http://{addr}")).expect("base URL"),
            state,
            task,
        }
    }

    /// Every request so far, in arrival order.
    fn requests(&self) -> Vec<Recorded> {
        self.state.log.lock().expect("request log").clone()
    }
}

impl Drop for EnvironmentsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn answer_environments(
    State(state): State<EnvironmentsState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let query: Vec<(String, String)> = uri
        .query()
        .map(|q| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default();
    let after = query.iter().find(|(k, _)| k == "after_id").map(|(_, v)| v.clone());
    state.log.lock().expect("request log").push(Recorded {
        method: method.clone(),
        path: uri.path().to_owned(),
        query,
        headers: headers
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_owned(),
                    v.to_str().unwrap_or("<binary>").to_owned(),
                )
            })
            .collect(),
        body: String::new(),
    });
    let listing = method == Method::GET && uri.path() == "/v1/environment_providers";
    match state.pages.iter().find(|(id, _)| listing && *id == after.as_deref()) {
        Some((_, body)) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            *body,
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            [("content-type", "application/json")],
            r#"{"error":{"message":"no such page"}}"#,
        )
            .into_response(),
    }
}

fn environment(id: &str, name: &str, kind: &str) -> CloudEnvironment {
    CloudEnvironment {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: kind.to_owned(),
    }
}

/// `list_environments` (`GET /v1/environment_providers?limit=100
/// [&after_id=<last_id>]` with `x-organization-uuid`; Claude Code 2.1.322's
/// `fetchEnvironments`): it reads page by page while `has_more`, asking for
/// each next page by the previous page's `last_id`, and skips an entry
/// without an id; a page that has no more, or names no `last_id` to go on
/// from, ends the listing; any answer but 200 is an API error with the
/// server's message.
#[tokio::test]
async fn list_environments_pages_by_last_id_while_has_more() {
    let server = EnvironmentsServer::start(vec![
        (
            None,
            r#"{"environments":[{"environment_id":"env_01Default","name":"Default","kind":"anthropic_cloud"},{"name":"an entry without an id","kind":"byoc"},{"environment_id":"env_02Runners","name":"Runners","kind":"byoc"}],"has_more":true,"last_id":"env_02Runners"}"#,
        ),
        (
            Some("env_02Runners"),
            r#"{"environments":[{"environment_id":"pool_03Bridge","name":"Bridge","kind":"bridge"}],"has_more":false,"last_id":"pool_03Bridge"}"#,
        ),
    ])
    .await;
    let environments = client_for(&server.base).list_environments(ORG).await.expect("environments");
    assert_eq!(
        environments,
        [
            environment("env_01Default", "Default", "anthropic_cloud"),
            environment("env_02Runners", "Runners", "byoc"),
            environment("pool_03Bridge", "Bridge", "bridge"),
        ]
    );
    let reads = server.requests();
    assert_eq!(reads.len(), 2, "two pages, then has_more is false");
    for r in &reads {
        assert_eq!(r.method, Method::GET);
        assert_eq!(r.path, "/v1/environment_providers");
        assert_eq!(r.query_values("limit"), ["100"]);
        assert_eq!(r.header("x-organization-uuid"), Some(ORG));
        assert_eq!(r.header("authorization"), Some(bearer().as_str()));
        assert_eq!(r.header("anthropic-version"), Some(ANTHROPIC_VERSION));
    }
    assert!(reads[0].query_values("after_id").is_empty());
    assert_eq!(reads[1].query_values("after_id"), ["env_02Runners"]);

    // `has_more` without a `last_id` to go on from ends the listing.
    let no_last_id = EnvironmentsServer::start(vec![(
        None,
        r#"{"environments":[{"environment_id":"env_01Default","name":"Default","kind":"anthropic_cloud"}],"has_more":true}"#,
    )])
    .await;
    let environments =
        client_for(&no_last_id.base).list_environments(ORG).await.expect("environments");
    assert_eq!(
        environments,
        [environment("env_01Default", "Default", "anthropic_cloud")]
    );
    assert_eq!(no_last_id.requests().len(), 1);

    // Any other answer is the API's error, with its message.
    let empty = EnvironmentsServer::start(vec![]).await;
    let client = client_for(&empty.base);
    assert_eq!(
        client.list_environments(ORG).await,
        Err(CloudError::Api {
            status: 404,
            message: "no such page".to_owned(),
        })
    );
    // An organization that is not one plain segment is refused unsent.
    let refused = client.list_environments("../org").await.unwrap_err();
    assert_eq!(refused.code(), "api");
    assert_eq!(empty.requests().len(), 1);
}

/// A usage body as `/api/oauth/usage` answers it (hand-made: the windows the
/// bearer route returns, spec § Design: banked resets).
const USAGE_BODY: &str = r#"{"five_hour":{"utilization":12.0,"resets_at":"2026-12-10T16:00:00Z"},"seven_day":{"utilization":40.0,"resets_at":"2026-12-11T18:00:00Z"}}"#;

/// `oauth_usage` (spec § Design: banked resets, the bearer route; CLD-M10):
/// a login with `user:profile` reads `GET /api/oauth/usage?<read>` with
/// `anthropic-beta: oauth-2025-04-20` and answers the body; a login without
/// that scope is refused before any request (`no_profile_scope`, as Claude
/// Code refuses it).
#[tokio::test]
async fn oauth_usage_needs_the_profile_scope_and_sends_the_beta_header() {
    let server = FixtureServer::start(vec![Route::get("/api/oauth/usage", 200, USAGE_BODY)]).await;
    let client = client_for(&server.base);
    let scopes = ["user:inference".to_owned(), PROFILE_SCOPE.to_owned()];
    let body = client.oauth_usage(UsageRead::CedarEmber, &scopes).await.expect("usage");
    assert_eq!(body, USAGE_BODY);
    let reads = server.requests();
    assert_eq!(reads.len(), 1);
    let read = &reads[0];
    assert_eq!(read.method, Method::GET);
    assert_eq!(read.path, "/api/oauth/usage");
    assert_eq!(read.query_values("cedar_ember"), ["1"]);
    assert_eq!(read.query_values("skip_spend"), ["1"]);
    assert_eq!(read.header("anthropic-beta"), Some(OAUTH_BETA));
    assert_eq!(read.header("authorization"), Some(bearer().as_str()));

    let refused = client.oauth_usage(UsageRead::Plain, &scopes[..1]).await.unwrap_err();
    assert!(
        matches!(&refused, CloudError::Api { status: 0, message } if message.contains("no_profile_scope")),
        "{refused:?}"
    );
    assert_eq!(
        server.requests().len(),
        1,
        "nothing is sent without user:profile"
    );
}

/// The organizations of the reset claims, one per scripted answer.
const CLAIM_ORG: &str = "org-claim-answered";
const BUSY_ORG: &str = "org-claim-busy";
const REFUSING_ORG: &str = "org-claim-refused";

/// A claim's answer (hand-made in the bundle's shape).
const CLAIM_ANSWER: &str = r#"{"result":"reset","resets_left":0,"cleared":["seven_day"]}"#;

fn claim_path(org: &str) -> String {
    format!("/api/organizations/{org}/reset_rate_limits")
}

fn claim(org: &str) -> ResetClaimRequest {
    ResetClaimRequest::new(org, "full-reset-1", "0b6c4e3a-1f2d-4c5b-9a8e")
        .expect("ids of the bundle's shapes")
}

/// `reset_rate_limits` (spec § Design: banked resets, Claims): one `POST` of
/// the claim's body with `anthropic-beta`; a 2xx that reads is the answer, a
/// 5xx an unknown outcome (the reset may have been spent), and another 4xx
/// a refusal with the server's message.
#[tokio::test]
async fn reset_claim_reads_a_2xx_as_the_answer() {
    let server = FixtureServer::start(vec![
        Route::post(&claim_path(CLAIM_ORG), 200, CLAIM_ANSWER),
        Route::post(
            &claim_path(BUSY_ORG),
            503,
            r#"{"error":{"message":"overloaded"}}"#,
        ),
        Route::post(
            &claim_path(REFUSING_ORG),
            403,
            r#"{"error":{"message":"not allowed"}}"#,
        ),
    ])
    .await;
    let client = client_for(&server.base);

    let request = claim(CLAIM_ORG);
    assert_eq!(
        client.reset_rate_limits(&request).await,
        ClaimSend::Answered(ClaimAnswer::parse(CLAIM_ANSWER).expect("the answer reads"))
    );
    let reads = server.requests();
    assert_eq!(reads.len(), 1, "one send, no retry");
    let sent = &reads[0];
    assert_eq!(sent.method, Method::POST);
    assert_eq!(sent.path, claim_path(CLAIM_ORG));
    assert_eq!(
        serde_json::from_str::<Value>(&sent.body).expect("JSON body"),
        request.body()
    );
    assert_eq!(sent.header("anthropic-beta"), Some(OAUTH_BETA));
    assert_eq!(sent.header("authorization"), Some(bearer().as_str()));

    assert!(matches!(
        client.reset_rate_limits(&claim(BUSY_ORG)).await,
        ClaimSend::Unknown { .. }
    ));
    assert_eq!(
        client.reset_rate_limits(&claim(REFUSING_ORG)).await,
        ClaimSend::Refused {
            status: 403,
            message: "not allowed".to_owned(),
        }
    );
}

/// A loopback listener that accepts each connection and closes it at once,
/// unanswered (see the module's `# Mocks`).
async fn closing_server() -> (Url, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind the closing server");
    let addr = listener.local_addr().expect("closing server address");
    let task = tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            drop(connection);
        }
    });
    (
        Url::parse(&format!("http://{addr}")).expect("base URL"),
        task,
    )
}

/// A request that gets no answer is `transport`, which a later attempt may
/// cure (`CloudError::is_retryable`), and names no token; a reset claim
/// whose send got no answer is an unknown outcome whose detail says what
/// failed (spec § Design: banked resets, Claims: a transport error is
/// unknown, since the reset may have been spent).
#[tokio::test]
async fn an_unanswered_request_is_a_retryable_transport_error() {
    let (base, task) = closing_server().await;
    let client = client_for(&base);

    let error = client.list_sessions_page(None, &[]).await.unwrap_err();
    assert_eq!(error.code(), "transport", "{error:?}");
    assert!(error.is_retryable(), "{error:?}");
    assert!(!format!("{error} {error:?}").contains(TOKEN));

    match client.reset_rate_limits(&claim(CLAIM_ORG)).await {
        ClaimSend::Unknown { detail } => {
            assert!(detail.contains("request failed"), "{detail}");
            assert!(!detail.contains(TOKEN), "{detail}");
        }
        other => panic!("an unknown outcome, got {other:?}"),
    }
    task.abort();
}
