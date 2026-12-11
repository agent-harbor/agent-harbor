// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What [`RestClient`] calls put on the wire and how they read the answers,
//! observed against a stand-in server on loopback.
//!
//! Each test drives a public call against a server that records every
//! request as it arrived (method, request target still encoded, headers,
//! body) and answers with what the test scripts. The assertions are about
//! the documented contract of the call: the route, query and body it sends,
//! the credential and scoping headers it presents, and how it reads each
//! answer the server may give.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_api_contract::{
    AgentHarborFsManifestQuery, AutocompleteQuery, FilterQuery, InboxClaimOutcome,
    RecordingAppendRequest,
};
use ah_rest_client::sse::StreamRefusal;
use ah_rest_client::trust::test_tls::assert_trusts_catalog_ca;
use ah_rest_client::{AuthConfig, AuthMethod, RestClient, RestClientError};
use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;

/// One request the stand-in server received, as it arrived.
#[derive(Clone, Debug)]
struct Seen {
    method: Method,
    /// The request target as sent: path and query, still encoded.
    target: String,
    headers: HeaderMap,
    body: Bytes,
}

impl Seen {
    /// The path of the request target, still percent-encoded.
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or_default()
    }

    /// The raw query of the request target, if it has one.
    fn raw_query(&self) -> Option<&str> {
        self.target.split_once('?').map(|(_, query)| query)
    }

    /// The query's name-value pairs, form-decoded, in the order sent.
    fn query(&self) -> Vec<(String, String)> {
        url::form_urlencoded::parse(self.raw_query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("the request body is JSON")
    }
}

type Answer = dyn Fn(&Seen) -> Response + Send + Sync;

/// A loopback server that records each request and answers it with the
/// test's `answer`.
struct StandIn {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl StandIn {
    async fn start(answer: impl Fn(&Seen) -> Response + Send + Sync + 'static) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let answer: Arc<Answer> = Arc::new(answer);
        let log = Arc::clone(&seen);
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let log = Arc::clone(&log);
                let answer = Arc::clone(&answer);
                async move {
                    let request = Seen {
                        method,
                        target: uri.to_string(),
                        headers,
                        body,
                    };
                    let response = answer(&request);
                    log.lock().expect("request log").push(request);
                    response
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("stand-in server");
        });
        Self { base, seen }
    }

    /// A client of this server presenting `auth`.
    fn client(&self, auth: AuthConfig) -> RestClient {
        RestClient::from_url(&self.base, auth).expect("client")
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("request log").clone()
    }

    /// The one request the server received.
    fn only(&self) -> Seen {
        let seen = self.seen();
        assert_eq!(seen.len(), 1, "one request expected: {seen:#?}");
        seen.into_iter().next().expect("one request")
    }
}

fn json(status: StatusCode, body: serde_json::Value) -> Response {
    (status, axum::Json(body)).into_response()
}

/// A problem document (RFC 9457) answering `404`.
fn not_found() -> Response {
    json(
        StatusCode::NOT_FOUND,
        serde_json::json!({
            "type": "about:blank",
            "title": "Not Found",
            "status": 404,
            "detail": "nothing here",
        }),
    )
}

/// The cooperative OSS user attribution (`specs/Remote-Mode.md` §3.1) is
/// the `X-User-Id` header of every request, and only while it is set: the
/// config reports it, a client presents it, and stops presenting it once
/// cleared.
#[tokio::test]
async fn the_user_attribution_is_sent_as_x_user_id_only_while_set() {
    let config = AuthConfig::with_bearer("jwt").with_user_id("alice");
    assert_eq!(config.user_id(), Some("alice"));
    let headers = config.headers().expect("headers");
    assert_eq!(headers.get("authorization").unwrap(), "Bearer jwt");
    assert_eq!(headers.get("x-user-id").unwrap(), "alice");

    let unattributed = AuthConfig::with_bearer("jwt");
    assert_eq!(unattributed.user_id(), None);
    assert!(unattributed.headers().expect("headers").get("x-user-id").is_none());

    let server = StandIn::start(|_| json(StatusCode::OK, serde_json::json!({}))).await;
    let mut client = server.client(AuthConfig::with_api_key("k"));
    client.set_user_id(Some("bob".to_string()));
    let _: serde_json::Value = client.get_json("/api/v1/health").await.expect("attributed");
    client.set_user_id(None);
    let _: serde_json::Value = client.get_json("/api/v1/health").await.expect("unattributed");
    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].header("x-user-id"), Some("bob"));
    assert_eq!(seen[0].header("authorization"), Some("ApiKey k"));
    assert_eq!(seen[1].header("x-user-id"), None);
}

/// `auth` is the configuration the client was built with, and
/// `with_base_url` aims the client at another address of the server with the
/// same credential (`Self-Hosted-Fleet.md` §3.10): the new address receives
/// the request, the old one nothing.
#[tokio::test]
async fn a_client_moved_to_another_base_url_sends_there_with_its_credential() {
    let first = StandIn::start(|_| json(StatusCode::OK, serde_json::json!({}))).await;
    let second = StandIn::start(|_| json(StatusCode::OK, serde_json::json!({"at": 2}))).await;
    let client = first.client(AuthConfig::with_api_key("k").with_tenant_id("acme"));
    assert_eq!(client.auth().org_id.as_deref(), Some("acme"));
    assert!(matches!(&client.auth().method, AuthMethod::ApiKey(key) if key == "k"));

    let moved = client.with_base_url(&second.base).expect("another address");
    assert_eq!(moved.base_url().as_str(), format!("{}/", second.base));
    let answer: serde_json::Value = moved.get_json("/api/v1/health").await.expect("answer");
    assert_eq!(answer, serde_json::json!({"at": 2}));
    assert!(
        first.seen().is_empty(),
        "the old address received a request"
    );
    let request = second.only();
    assert_eq!(request.header("authorization"), Some("ApiKey k"));
    assert_eq!(request.header("x-tenant-id"), Some("acme"));
}

/// A `RestClient` trusts the CA the catalog registered for its server
/// (`trust::sync_catalog_entry`), and only for that server: the check every
/// client of a configured server must pass.
#[tokio::test]
async fn a_client_trusts_the_ca_the_catalog_registered_for_its_server_only() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let client = RestClient::from_url(&url, AuthConfig::default()).expect("client");
        // How the exchange ends does not matter: the check counts the TLS
        // handshakes each server completed.
        let _ = client.get_json::<serde_json::Value>("/api/v1/health").await;
    })
    .await;
}

/// A session's priority and its name are changed with
/// `PATCH /api/v1/sessions/{id}`, whose body names the one field the call
/// changes.
#[tokio::test]
async fn session_updates_patch_the_one_field_they_change() {
    let server = StandIn::start(|_| not_found()).await;
    let client = server.client(AuthConfig::default());
    let priority = ah_domain_types::SessionPriority::High;
    let _ = client
        .update_session_priority("s-1", priority)
        .await
        .expect_err("the stand-in has no session");
    let _ = client.rename_session("s-1", "nightly-build").await.expect_err("no session");

    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    for request in &seen {
        assert_eq!(request.method, Method::PATCH);
        assert_eq!(request.path(), "/api/v1/sessions/s-1");
    }
    let priority = serde_json::to_value(priority).expect("a priority serializes");
    assert_eq!(seen[0].json(), serde_json::json!({ "priority": priority }));
    assert_eq!(seen[1].json(), serde_json::json!({"name": "nightly-build"}));
}

/// `POST /api/v1/inbox/items/{itemId}/claim`: a `200` is the claim taken,
/// a `409` naming the holder is the claim another Manager holds; both are
/// answers, and they are told apart.
#[tokio::test]
async fn an_inbox_claim_tells_a_claim_taken_from_one_held_elsewhere() {
    let server = StandIn::start(|request| {
        let holder = serde_json::json!({
            "claimant": "manager-a",
            "expiresAt": "2026-12-11T10:00:00Z",
        });
        if request.json()["claimant"] == "manager-a" {
            json(StatusCode::OK, holder)
        } else {
            json(StatusCode::CONFLICT, holder)
        }
    })
    .await;
    let client = server.client(AuthConfig::default());

    let taken = client.claim_inbox_item("item-1", "manager-a").await.expect("claimed");
    assert!(
        matches!(&taken, InboxClaimOutcome::Claimed(claim) if claim.claimant == "manager-a"),
        "{taken:?}"
    );
    let held = client.claim_inbox_item("item-1", "manager-b").await.expect("held");
    assert!(
        matches!(&held, InboxClaimOutcome::Held(claim) if claim.claimant == "manager-a"),
        "{held:?}"
    );
    for request in server.seen() {
        assert_eq!(request.method, Method::POST);
        assert_eq!(request.path(), "/api/v1/inbox/items/item-1/claim");
    }
}

/// A Markdown export is read from the legacy JSON envelope and handed back as
/// the Markdown bytes with a `.md` file name; any other format (`html`) is
/// the server's raw download.
#[tokio::test]
async fn a_markdown_export_comes_from_the_json_envelope_and_html_is_raw() {
    let server = StandIn::start(|request| {
        let format = request.query().into_iter().find(|(name, _)| name == "format");
        match format.map(|(_, value)| value).as_deref() {
            Some("markdown") => json(
                StatusCode::OK,
                serde_json::json!({"format": "markdown", "content": "# Hello", "session_id": "s-1"}),
            ),
            Some("html") => (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "text/html"),
                    (
                        header::CONTENT_DISPOSITION,
                        "attachment; filename=\"session-s-1.html\"",
                    ),
                ],
                "<h1>Hello</h1>",
            )
                .into_response(),
            _ => not_found(),
        }
    })
    .await;
    let client = server.client(AuthConfig::default());

    let markdown = client.export_conversation_document("s-1", "markdown").await.expect("markdown");
    assert_eq!(markdown.bytes, b"# Hello");
    assert_eq!(
        markdown.content_type.as_deref(),
        Some("text/markdown; charset=utf-8")
    );
    assert_eq!(markdown.filename.as_deref(), Some("session-s-1.md"));
    assert_eq!(markdown.format.as_deref(), Some("markdown"));

    let html = client.export_conversation_document("s-1", "html").await.expect("html");
    assert_eq!(html.bytes, b"<h1>Hello</h1>");
    assert_eq!(html.content_type.as_deref(), Some("text/html"));
    assert_eq!(html.filename.as_deref(), Some("session-s-1.html"));
}

/// The repository listing scopes itself with `tenantId` and `projectId`
/// query parameters when given, and sends no query without them.
#[tokio::test]
async fn the_repository_listing_sends_its_scope_as_query_parameters() {
    let server = StandIn::start(|_| json(StatusCode::OK, serde_json::json!([]))).await;
    let client = server.client(AuthConfig::default());
    let scoped = client.list_repositories(Some("acme"), Some("p-1")).await.expect("scoped");
    assert!(scoped.is_empty());
    client.list_repositories(None, None).await.expect("unscoped");

    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].path(), "/api/v1/repositories");
    assert_eq!(
        seen[0].query(),
        [
            ("tenantId".to_string(), "acme".to_string()),
            ("projectId".to_string(), "p-1".to_string()),
        ]
    );
    assert_eq!(seen[1].path(), "/api/v1/repositories");
    assert_eq!(seen[1].raw_query(), None, "{}", seen[1].target);
}

/// Autocomplete sends its query (`q`, `types`, `limit`, ...) as query
/// parameters of `GET /api/v1/repositories/{id}/autocomplete`.
#[tokio::test]
async fn autocomplete_sends_its_query_parameters() {
    let server = StandIn::start(|_| {
        json(
            StatusCode::OK,
            serde_json::json!({"repositoryId": "r-1", "query": "src/ma"}),
        )
    })
    .await;
    let client = server.client(AuthConfig::default());
    let query = AutocompleteQuery {
        q: Some("src/ma".to_string()),
        types: Some("files".to_string()),
        limit: Some(5),
        ..AutocompleteQuery::default()
    };
    let answer = client.autocomplete("r-1", &query).await.expect("autocomplete");
    assert_eq!(answer.repository_id, "r-1");

    let request = server.only();
    assert_eq!(request.path(), "/api/v1/repositories/r-1/autocomplete");
    let mut sent = request.query();
    sent.sort();
    assert_eq!(
        sent,
        [
            ("limit".to_string(), "5".to_string()),
            ("q".to_string(), "src/ma".to_string()),
            ("types".to_string(), "files".to_string()),
        ]
    );
}

/// A branch manifest read sends its paging query (`prefix`, `limit`,
/// `cursor`) and returns the manifest with its `ETag`.
#[tokio::test]
async fn a_branch_manifest_read_sends_its_query() {
    let server = StandIn::start(|_| {
        let manifest = serde_json::json!({
            "version": 1,
            "sourceKind": "branch",
            "sourceId": "b-1",
            "snapshotId": "snap-1",
            "algorithm": "blake3",
            "manifestHash": "h-1",
            "totalEntries": 0,
        });
        (
            StatusCode::OK,
            [(header::ETAG, "\"m-1\"")],
            axum::Json(manifest),
        )
            .into_response()
    })
    .await;
    let client = server.client(AuthConfig::default());
    let query = AgentHarborFsManifestQuery {
        prefix: Some("src/".to_string()),
        limit: Some(10),
        ..AgentHarborFsManifestQuery::default()
    };
    let document = client
        .get_agentharborfs_branch_manifest("b-1", Some(&query))
        .await
        .expect("manifest");
    assert_eq!(document.manifest.source_id, "b-1");
    assert_eq!(document.etag.as_deref(), Some("\"m-1\""));

    let request = server.only();
    assert_eq!(
        request.path(),
        "/api/v1/agentharborfs/branches/b-1/manifest"
    );
    let mut sent = request.query();
    sent.sort();
    assert_eq!(
        sent,
        [
            ("limit".to_string(), "10".to_string()),
            ("prefix".to_string(), "src/".to_string()),
        ]
    );
}

/// A filter value reaches the server as the one value it is, whatever it
/// holds: quotes and backslashes included, not JSON-escaped.
#[tokio::test]
async fn session_filter_values_reach_the_server_verbatim() {
    let server =
        StandIn::start(|_| json(StatusCode::OK, serde_json::json!({"items": [], "total": 0})))
            .await;
    let client = server.client(AuthConfig::default());
    let manager = r#"say "hi" \ & bye"#;
    let filters = FilterQuery {
        manager: Some(manager.to_string()),
        per_page: Some(10),
        ..FilterQuery::default()
    };
    client.list_sessions(Some(&filters)).await.expect("listing");

    let request = server.only();
    assert_eq!(request.path(), "/api/v1/sessions");
    let sent = request.query();
    assert!(
        sent.contains(&("manager".to_string(), manager.to_string())),
        "{sent:?}"
    );
    assert!(
        sent.contains(&("perPage".to_string(), "10".to_string())),
        "{sent:?}"
    );
}

/// The longest error page, not a problem document, kept whole as the
/// error's detail (`MAX_SYNTHESIZED_DETAIL_BYTES`).
const KEPT_ERROR_PAGE_BYTES: usize = 2048;

/// The detail of the error a `502` with `page` as its body becomes.
async fn bad_gateway_detail(page: String) -> String {
    let server =
        StandIn::start(move |_| (StatusCode::BAD_GATEWAY, page.clone()).into_response()).await;
    let error = server
        .client(AuthConfig::default())
        .get_session("s-1")
        .await
        .expect_err("a 502");
    let RestClientError::ServerError { status, details } = error else {
        panic!("a plain-text 502 keeps its status, got {error:?}");
    };
    assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
    details.detail
}

/// An error page that is not a problem document is kept as the error's
/// detail: whole up to the bound, and beyond it cut at a character boundary
/// (no more than the bound, then an ellipsis), a prefix of what the server
/// sent.
#[tokio::test]
async fn a_large_multibyte_error_page_is_bounded_at_a_character_boundary() {
    let at_the_bound = "x".repeat(KEPT_ERROR_PAGE_BYTES);
    assert_eq!(bad_gateway_detail(at_the_bound.clone()).await, at_the_bound);

    // `€` is three bytes, so the bound falls inside a character.
    let page: String = "€".repeat(5_000);
    let detail = bad_gateway_detail(page.clone()).await;
    let kept = detail.strip_suffix('…').expect("a cut detail ends with an ellipsis");
    assert!(
        kept.len() <= KEPT_ERROR_PAGE_BYTES,
        "{} bytes kept",
        kept.len()
    );
    assert!(
        kept.len() > KEPT_ERROR_PAGE_BYTES - '€'.len_utf8(),
        "{} bytes kept",
        kept.len()
    );
    assert!(page.starts_with(kept));
}

/// A recording append sends its frames as they are, with the last event
/// sequence it covers, and names how many length-prefixed frames the body
/// holds (`X-AH-Frame-Count`), frames of any length counted; it names no
/// count for a body that does not split into whole frames.
#[tokio::test]
async fn a_recording_append_counts_whole_frames_only() {
    let server = StandIn::start(|request| {
        let seq: u64 = request
            .header("x-ah-last-event-seq")
            .and_then(|value| value.parse().ok())
            .expect("the last event sequence");
        json(
            StatusCode::OK,
            serde_json::json!({ "acknowledged_seq": seq }),
        )
    })
    .await;
    let client = server.client(AuthConfig::default());
    // Two frames: four bytes, then one byte.
    let whole = vec![4, 0, 0, 0, b'a', b'b', b'c', b'd', 1, 0, 0, 0, b'e'];
    let request = RecordingAppendRequest {
        frames: whole.clone(),
        last_event_seq: 2,
    };
    let answer = client.recording_append("s-1", &request).await.expect("whole frames");
    assert_eq!(answer.acknowledged_seq, 2);
    // A frame that announces more bytes than follow.
    let cut = vec![1, 0, 0, 0, b'a', 5, 0, 0, 0, b'b'];
    let request = RecordingAppendRequest {
        frames: cut,
        last_event_seq: 3,
    };
    client.recording_append("s-1", &request).await.expect("a cut batch");

    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].path(), "/api/v1/sessions/s-1/recording/append");
    assert_eq!(seen[0].body, whole);
    assert_eq!(seen[0].header("x-ah-frame-count"), Some("2"));
    assert_eq!(seen[1].header("x-ah-frame-count"), None);
}

/// An id or a filter put into a proposal route is percent-encoded byte by
/// byte outside the RFC 3986 unreserved set, so a slash, `?`, `#`, `&` or a
/// space cannot add a path segment or a query parameter, and the unreserved
/// characters are sent as they are
/// (<https://www.rfc-editor.org/rfc/rfc3986#section-2.3>).
#[tokio::test]
async fn proposal_ids_and_filters_are_sent_as_one_encoded_component() {
    let server = StandIn::start(|_| not_found()).await;
    let client = server.client(AuthConfig::default());
    let _ = client.get_proposal("p-1.x_y~z/../admin?x#y").await.expect_err("no proposal");
    let _ = client
        .list_proposals(Some("eng & ops"), Some("pending"))
        .await
        .expect_err("no listing");

    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[0].target,
        "/api/v1/proposals/p-1.x_y~z%2F..%2Fadmin%3Fx%23y"
    );
    assert_eq!(
        seen[1].target,
        "/api/v1/proposals?department=eng%20%26%20ops&status=pending"
    );
}

/// One `session` frame: a running status whose SSE id and timestamp are `id`.
fn session_frame(id: u64) -> String {
    let data = format!(r#"{{"type":"status","status":"running","timestamp":{id}}}"#);
    format!("event: session\nid: {id}\ndata: {data}\n\n")
}

/// A `text/event-stream` answer with `body`, ended by the server.
fn event_stream(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

/// The next item of `stream`, which must come within a generous bound.
async fn next_item<S: futures::Stream + Unpin>(stream: &mut S) -> S::Item {
    tokio::time::timeout(Duration::from_secs(20), stream.next())
        .await
        .expect("the stream yields within the bound")
        .expect("the stream yields an item")
}

/// A resuming stream asks for the events after its cursor (`from`) and of
/// the kinds it names (`kinds`), each on its own, and with neither asks for
/// the whole stream; it hands back each event with its SSE id.
#[tokio::test]
async fn a_resuming_stream_asks_for_its_cursor_and_kinds() {
    let server = StandIn::start(|_| event_stream(session_frame(8))).await;
    let client = server.client(AuthConfig::default());
    let asks: [(Option<&str>, &[&str]); 3] = [
        (Some("7"), &[]),
        (None, &["status", "llm_usage"]),
        (None, &[]),
    ];
    for (from, kinds) in asks {
        let mut stream = client
            .stream_session_events_resuming("s-1", from, kinds)
            .await
            .expect("connect");
        let event = next_item(&mut stream).await.expect("the session event");
        assert_eq!(event.id.as_deref(), Some("8"));
    }

    let seen = server.seen();
    assert_eq!(seen.len(), 3);
    for request in &seen {
        assert_eq!(request.path(), "/api/v1/sessions/s-1/events");
    }
    assert_eq!(seen[0].query(), [("from".to_string(), "7".to_string())]);
    assert_eq!(
        seen[1].query(),
        [("kinds".to_string(), "status,llm_usage".to_string())]
    );
    assert_eq!(seen[2].raw_query(), None, "{}", seen[2].target);
}

/// A stream says whether the server accepted it (answered `2xx`): it did
/// once an event arrived, and did not when the server refused it, in which
/// case the stream reports the status and the `Retry-After` of the refusal
/// for the owner's pacing.
#[tokio::test]
async fn a_stream_says_whether_the_server_accepted_or_refused_it() {
    let accepting = StandIn::start(|_| event_stream(session_frame(1))).await;
    let mut stream = accepting
        .client(AuthConfig::default())
        .stream_session_events("s-1")
        .await
        .expect("connect");
    let first = next_item(&mut stream).await;
    assert!(first.is_ok(), "{first:?}");
    assert!(stream.connected());
    assert_eq!(stream.refusal(), None);

    let refusing = StandIn::start(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "120")],
            "",
        )
            .into_response()
    })
    .await;
    let mut stream = refusing
        .client(AuthConfig::default())
        .stream_session_events("s-1")
        .await
        .expect("connect");
    let first = next_item(&mut stream).await;
    assert!(first.is_err(), "{first:?}");
    assert!(!stream.connected());
    assert_eq!(
        stream.refusal(),
        Some(StreamRefusal {
            status: 503,
            retry_after: Some(Duration::from_secs(120)),
        })
    );
}
