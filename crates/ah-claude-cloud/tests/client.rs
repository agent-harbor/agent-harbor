// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cloud-session client against the fixture server (spec § Request
//! shapes read from the 2.1.322 binary, § Access token, § Test fixtures;
//! milestone CLD-M2 tests `events_cursor_roundtrip`,
//! `client_refuses_expired_token_without_refresh` and
//! `send_posts_one_user_event`).
//!
//! # Mocks
//!
//! The server in `common` stands in for `api.anthropic.com`: the live account
//! may not be written to, its login must not be used or refreshed from a test
//! host, and live reads are not hermetic. It is a real HTTP server on
//! 127.0.0.1 with an ephemeral port, so the production client, reqwest and
//! the JSON decoding run unchanged; only the answers are scripted, from the
//! hand-made fixtures. Tokens are invented and credentials live in temp dirs;
//! no test reads this host's `~/.claude` or its environment.

mod common;

use ah_claude_cloud::api::SortOrder;
use ah_claude_cloud::client::{
    ANTHROPIC_VERSION, CLIENT_PLATFORM, DEFAULT_MAX_LIST_PAGES, LIST_PAGE_LIMIT,
};
use ah_claude_cloud::token::{AccessToken, LoadedToken};
use ah_claude_cloud::{CloudClient, CloudEnv, TokenSource};
use axum::http::Method;
use common::{
    FAR_FUTURE_MS, FixtureServer, REFRESH_TOKEN, Route, TOKEN, config_dir_with_credentials, fixture,
};
use serde_json::Value;

/// An invented ambient `CLAUDE_CODE_OAUTH_TOKEN` of another account.
const AMBIENT_TOKEN: &str = "sk-ant-oat01-CLDM2MARKER-ambient-other-account-5c21";

/// The error code of a call expected to fail.
fn code<T: std::fmt::Debug>(r: Result<T, ah_claude_cloud::CloudError>) -> &'static str {
    r.unwrap_err().code()
}

fn client_for(server: &FixtureServer) -> CloudClient {
    CloudClient::with_token(
        server.base.clone(),
        LoadedToken {
            token: AccessToken::new(TOKEN),
            expires_at_ms: Some(FAR_FUTURE_MS),
        },
    )
    .expect("client")
}

const EVENTS_PATH: &str = "/v1/code/sessions/session_events01/events";

fn events_routes() -> Vec<Route> {
    vec![
        Route::get(EVENTS_PATH, 200, fixture("events_page1.json")),
        Route::get(EVENTS_PATH, 200, fixture("events_page2.json")).with_cursor("events-cursor-2"),
        Route::get(EVENTS_PATH, 200, fixture("events_page3.json")).with_cursor("events-cursor-3"),
    ]
}

#[tokio::test]
async fn events_cursor_roundtrip() {
    let server = FixtureServer::start(events_routes()).await;
    let client = client_for(&server);

    // Page 2 repeats event 3 of page 1; the walk returns it once.
    let all = client.events_since("session_events01", None).await.expect("events");
    let seqs: Vec<u64> = all.iter().map(|e| e.sequence_num.unwrap()).collect();
    assert_eq!(
        seqs,
        (1..=8).collect::<Vec<_>>(),
        "every event once, in order"
    );
    let mut ids: Vec<&str> = all.iter().map(|e| e.event_id.as_deref().unwrap()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 8, "no event repeated");
    let kinds: Vec<&str> = all.iter().map(|e| e.kind().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "user",
            "system",
            "assistant",
            "user",
            "rate_limit_event",
            "system",
            "control_request",
            "env_manager_log"
        ]
    );
    // Payloads are kept raw: the tool_use input survives untouched.
    assert_eq!(
        all[2].payload.pointer("/message/content/1/input/command"),
        Some(&Value::from("cargo test -p example"))
    );

    // Three ascending page reads, following each next_cursor.
    let reads = server.requests();
    assert_eq!(reads.len(), 3);
    for r in &reads {
        assert_eq!(r.method, Method::GET);
        assert_eq!(r.path, EVENTS_PATH);
        assert_eq!(r.query_values("sort_order"), ["asc"]);
    }
    let cursors: Vec<Vec<&str>> = reads.iter().map(|r| r.query_values("cursor")).collect();
    assert_eq!(
        cursors,
        [vec![], vec!["events-cursor-2"], vec!["events-cursor-3"]]
    );

    // Resuming from a recorded last_event_seq skips everything at or below it.
    let after4 = client.events_since("session_events01", Some(4)).await.expect("events after 4");
    let seqs: Vec<u64> = after4.iter().map(|e| e.sequence_num.unwrap()).collect();
    assert_eq!(seqs, [5, 6, 7, 8]);
    let after8 = client.events_since("session_events01", Some(8)).await.expect("events after 8");
    assert!(after8.is_empty());

    // A single page in the other order carries the cursor and the query.
    let page = client
        .events_page(
            "session_events01",
            SortOrder::Desc,
            Some("events-cursor-2"),
            Some(3),
        )
        .await
        .expect("one page");
    // The raw page is returned as served, the repeated event 3 included.
    assert_eq!(page.data.len(), 4);
    assert_eq!(page.next_cursor.as_deref(), Some("events-cursor-3"));
    let last = server.requests().pop().unwrap();
    assert_eq!(last.query_values("sort_order"), ["desc"]);
    assert_eq!(last.query_values("limit"), ["3"]);
}

#[tokio::test]
async fn events_listing_that_repeats_a_cursor_is_an_error() {
    let looping = r#"{"data":[{"sequence_num":1,"payload":{"type":"user"}}],"next_cursor":"same"}"#;
    let server = FixtureServer::start(vec![
        Route::get(EVENTS_PATH, 200, looping),
        Route::get(EVENTS_PATH, 200, looping).with_cursor("same"),
    ])
    .await;
    let err = client_for(&server).events_since("session_events01", None).await.unwrap_err();
    assert_eq!(err.code(), "api");
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn list_all_sessions_follows_cursor_and_drops_duplicates() {
    let server = FixtureServer::start(vec![
        Route::get("/v1/code/sessions", 200, fixture("sessions_page1.json")),
        Route::get("/v1/code/sessions", 200, fixture("sessions_page2.json"))
            .with_cursor("cursor-page-2"),
    ])
    .await;
    let client = client_for(&server);

    let list = client
        .list_all_sessions(&["active", "archived"], DEFAULT_MAX_LIST_PAGES)
        .await
        .expect("list");
    let ids: Vec<&str> = list.sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["session_list01", "session_list02", "cse_list03"]);
    assert!(list.complete);
    let reads = server.requests();
    assert_eq!(reads.len(), 2);
    for r in &reads {
        assert_eq!(r.path, "/v1/code/sessions");
        assert_eq!(
            r.query_values("limit"),
            [LIST_PAGE_LIMIT.to_string().as_str()]
        );
        assert_eq!(r.query_values("statuses"), ["active", "archived"]);
    }
    assert_eq!(reads[1].query_values("cursor"), ["cursor-page-2"]);

    // The page limit stops the walk and says so.
    let one = client.list_all_sessions(&[], 1).await.expect("one page");
    assert_eq!(one.sessions.len(), 2);
    assert!(!one.complete);

    // The raw page keeps the resume token.
    let page = client.list_sessions_page(None, &[]).await.expect("page");
    assert_eq!(page.resume_token.as_deref(), Some("resume-token-1"));
}

#[tokio::test]
async fn get_session_accepts_three_shapes_and_maps_statuses() {
    let server = FixtureServer::start(vec![
        Route::get(
            "/v1/code/sessions/session_get01",
            200,
            fixture("session_get_bare.json"),
        ),
        Route::get(
            "/v1/code/sessions/session_get02",
            200,
            fixture("session_get_session_wrapped.json"),
        ),
        Route::get(
            "/v1/code/sessions/session_get03",
            200,
            fixture("session_get_response_shape.json"),
        ),
        Route::get(
            "/v1/code/sessions/session_gone",
            404,
            r#"{"error":{"message":"not found"}}"#,
        ),
        Route::get(
            "/v1/code/sessions/session_bad",
            400,
            r#"{"error":{"message":"bad id"}}"#,
        ),
        Route::get(
            "/v1/code/sessions/session_boom",
            503,
            r#"{"error":{"message":"overloaded"}}"#,
        ),
    ])
    .await;
    let client = client_for(&server);
    for id in ["session_get01", "session_get02", "session_get03"] {
        let s = client.get_session(id).await.expect("session");
        assert_eq!(s.id, "session_get01");
        assert_eq!(s.worker_status.as_deref(), Some("running"));
        assert_eq!(
            s.session_url.as_deref(),
            Some("https://claude.ai/code/session_get01")
        );
    }
    assert_eq!(code(client.get_session("session_gone").await), "not_found");
    assert_eq!(
        code(client.get_session("session_bad").await),
        "invalid_session_id"
    );
    let boom = client.get_session("session_boom").await.unwrap_err();
    assert_eq!(boom.code(), "api");
    assert!(boom.to_string().contains("503") && boom.to_string().contains("overloaded"));

    // An invalid id is refused before any request.
    let before = server.requests().len();
    assert_eq!(
        code(client.get_session("../etc/passwd").await),
        "invalid_session_id"
    );
    assert_eq!(
        code(client.events_since("session_a/b", None).await),
        "invalid_session_id"
    );
    assert_eq!(
        code(client.post_user_message("sess_x", "hi").await),
        "invalid_session_id"
    );
    assert_eq!(server.requests().len(), before);
}

#[tokio::test]
async fn client_refuses_expired_token_without_refresh() {
    let server = FixtureServer::start(vec![
        Route::get(
            "/v1/code/sessions",
            401,
            r#"{"error":{"message":"token expired"}}"#,
        ),
        Route::get("/v1/code/sessions/session_any", 401, "{}"),
        Route::get(
            "/v1/code/sessions/session_echo",
            500,
            format!(r#"{{"error":{{"message":"bad bearer {TOKEN}"}}}}"#),
        ),
    ])
    .await;

    // 1. An expired credentials file fails with login_expired before any
    //    request, through both constructors, and the file is left as it was.
    let (dir, creds) = config_dir_with_credentials(1_000);
    let before = std::fs::read(&creds).unwrap();
    let source = TokenSource::CredentialsFile(creds.clone());
    let err = CloudClient::new(server.base.clone(), &source).unwrap_err();
    assert_eq!(err.code(), "login_expired");
    // The env also holds an ambient token of another account: with an
    // explicit config dir it must not be used (spec § Access token), so the
    // expired file still refuses.
    let env = CloudEnv {
        oauth_token: Some(AMBIENT_TOKEN.to_owned()),
        base_url: Some(server.base.to_string()),
        ..CloudEnv::default()
    };
    let err_env = CloudClient::from_env(Some(dir.path()), &env).unwrap_err();
    assert_eq!(err_env.code(), "login_expired");
    assert!(
        server.requests().is_empty(),
        "no request reached the server"
    );
    assert_eq!(
        std::fs::read(&creds).unwrap(),
        before,
        "no refresh was written"
    );

    // 2. A 401 maps to login_expired, once, with no retry and no refresh call.
    let (fresh_dir, _) = config_dir_with_credentials(FAR_FUTURE_MS);
    let client = CloudClient::from_env(Some(fresh_dir.path()), &env).expect("fresh client");
    let e401 = client.list_sessions_page(None, &[]).await.unwrap_err();
    assert_eq!(e401.code(), "login_expired");
    let e401_get = client.get_session("session_any").await.unwrap_err();
    assert_eq!(e401_get.code(), "login_expired");
    let reads = server.requests();
    assert_eq!(reads.len(), 2, "one request per call, no retry");
    assert!(reads.iter().all(|r| r.path.starts_with("/v1/code/sessions")));
    // The explicit dir's token, not the ambient env token, is sent.
    for r in &reads {
        assert_eq!(
            r.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
    assert!(
        reads.iter().all(|r| !r.body.contains(REFRESH_TOKEN)
            && r.headers.iter().all(|(_, v)| !v.contains(REFRESH_TOKEN))),
        "the refresh token is never sent"
    );

    // An env token's expiry is unknown; its 401 is login_expired too.
    let env_token = CloudEnv {
        oauth_token: Some(TOKEN.to_owned()),
        base_url: Some(server.base.to_string()),
        ..CloudEnv::default()
    };
    let env_client = CloudClient::from_env(None, &env_token).expect("env client");
    assert_eq!(
        env_client.list_sessions_page(None, &[]).await.unwrap_err().code(),
        "login_expired"
    );

    // 3. The token never appears in errors or Debug output, even when the
    //    server echoes it back.
    let echoed = client.get_session("session_echo").await.unwrap_err();
    assert_eq!(echoed.code(), "api");
    assert!(echoed.to_string().contains("[redacted]"));
    let loaded = source.load_at(0).expect("loads before expiry");
    let texts = [
        format!("{err} {err:?}"),
        format!("{err_env} {err_env:?}"),
        format!("{e401} {e401:?} {e401_get} {e401_get:?}"),
        format!("{echoed} {echoed:?}"),
        format!("{client:?} {env_client:?}"),
        format!("{source:?} {loaded:?} {} {:?}", loaded.token, loaded.token),
        format!("{env_token:?} {env:?}"),
    ];
    for text in texts {
        assert!(!text.contains(TOKEN), "token leaked into: {text}");
        assert!(
            !text.contains(AMBIENT_TOKEN),
            "ambient token leaked into: {text}"
        );
        assert!(
            !text.contains(REFRESH_TOKEN),
            "refresh token leaked into: {text}"
        );
    }
}

#[tokio::test]
async fn send_posts_one_user_event() {
    let server = FixtureServer::start(vec![
        Route::get(
            "/v1/code/sessions/session_send01",
            200,
            fixture("session_get_bare.json"),
        ),
        Route::post(
            "/v1/code/sessions/session_send01/events",
            201,
            fixture("post_answer_201.json"),
        ),
        Route::post(
            "/v1/code/sessions/session_dup01/events",
            200,
            fixture("post_answer_duplicate.json"),
        ),
        Route::post(
            "/v1/code/sessions/cse_device01/events",
            403,
            fixture("post_error_403.json"),
        ),
        Route::get(
            "/v1/code/sessions/session_arch01",
            200,
            fixture("session_archived.json"),
        ),
    ])
    .await;
    let client = client_for(&server);

    // One POST with the binary-verified payload and a fresh v4 uuid.
    let text = "Please rerun the failing test";
    let sent = client.post_user_message("session_send01", text).await.expect("send");
    assert_eq!(sent.sequence_num, Some(9));
    assert!(!sent.duplicate);
    let reads = server.requests();
    assert_eq!(reads.len(), 1);
    let post = &reads[0];
    assert_eq!(post.method, Method::POST);
    assert_eq!(post.path, "/v1/code/sessions/session_send01/events");
    assert!(post.query.is_empty());
    let body: Value = serde_json::from_str(&post.body).expect("JSON body");
    let events = body["events"].as_array().expect("events array");
    assert_eq!(
        body.as_object().unwrap().len(),
        1,
        "only `events` at the top"
    );
    assert_eq!(events.len(), 1, "exactly one event");
    assert_eq!(
        events[0].as_object().unwrap().len(),
        1,
        "the event is {{payload}}"
    );
    let payload = &events[0]["payload"];
    let uuid = uuid::Uuid::parse_str(payload["uuid"].as_str().unwrap()).expect("uuid");
    assert_eq!(uuid.get_version_num(), 4);
    assert_eq!(uuid, sent.uuid);
    assert_eq!(
        payload,
        &serde_json::json!({
            "uuid": uuid.to_string(),
            "session_id": "session_send01",
            "type": "user",
            "parent_tool_use_id": null,
            "message": {"role": "user", "content": text},
        })
    );
    // The headers, exactly as the binary sends them.
    assert_eq!(
        post.header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    assert_eq!(post.header("content-type"), Some("application/json"));
    assert_eq!(post.header("anthropic-version"), Some(ANTHROPIC_VERSION));
    assert_eq!(
        post.header("anthropic-client-platform"),
        Some(CLIENT_PLATFORM)
    );
    assert!(post.header("user-agent").is_some_and(|ua| !ua.is_empty()));
    assert_eq!(post.header("anthropic-beta"), None);

    // A second send gets a new uuid; a duplicate answer is reported.
    let dup = client.post_user_message("session_dup01", text).await.expect("duplicate send");
    assert!(dup.duplicate);
    assert_eq!(dup.sequence_num, Some(9));
    assert_ne!(dup.uuid, sent.uuid);

    // A device-bound session's 403 is device_bound_session.
    let e403 = client.post_user_message("cse_device01", text).await.unwrap_err();
    assert_eq!(e403.code(), "device_bound_session");

    // `send` refuses an archived session without posting, and posts once to
    // an active one after reading it.
    let before = server.requests().len();
    let archived = client.send_user_message("session_arch01", text).await.unwrap_err();
    assert_eq!(archived.code(), "session_archived");
    let after = server.requests();
    assert_eq!(after.len(), before + 1);
    assert_eq!(after[before].method, Method::GET);
    assert!(after.iter().all(|r| r.path != "/v1/code/sessions/session_arch01/events"));

    let ok = client.send_user_message("session_send01", text).await.expect("send after get");
    assert_eq!(ok.sequence_num, Some(9));
    let tail: Vec<(Method, String)> = server.requests()[before + 1..]
        .iter()
        .map(|r| (r.method.clone(), r.path.clone()))
        .collect();
    assert_eq!(
        tail,
        [
            (Method::GET, "/v1/code/sessions/session_send01".to_owned()),
            (
                Method::POST,
                "/v1/code/sessions/session_send01/events".to_owned()
            ),
        ]
    );
}
