// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of setting the WebUI password over the hub's admin API
//! (`specs/CLI/server.md` SETPW-AREQ2) and of the one-time link's session
//! (SETPW-AREQ4).
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies`, real
//! SQLite in a temporary directory) is served on loopback TCP. With an API key
//! it is a hub with REST authentication; without one it is a workstation
//! daemon. The login code is minted in-process with `UiAuth::mint`, the
//! function the control socket calls for `ah webui --login-url`, because no
//! control socket runs here; it is redeemed over HTTP like a browser would.
//! No other fixture: the passwords and the API key are invented.

use std::{sync::Arc, time::Duration};

use ah_rest_server::{
    Server, ServerConfig,
    data_auth::{UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
    webui_password::{PASSWORD_FILE_NAME, WebuiPasswordStore},
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

const OLD_PASSWORD: &str = "an-old-invented-password";
const NEW_PASSWORD: &str = "a-new-invented-password";
const API_KEY: &str = "invented-api-key-for-the-admin-tests";
const ADMIN_ROUTE: &str = "/api/v1/auth/webui-password";
const GUARDED_ROUTE: &str = "/api/v1/user/preferences";

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_server(api_key: Option<&str>) -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let password_file = temp.path().join(PASSWORD_FILE_NAME);
    WebuiPasswordStore::new(Some(password_file.clone()))
        .set(OLD_PASSWORD)
        .expect("set the old password");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        api_key: api_key.map(str::to_string),
        webui_password_path: Some(password_file),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let ui_auth = Arc::clone(&state.ui_auth);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(format!("{base}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    RunningServer {
        base,
        ui_auth,
        handle,
        _temp: temp,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

fn cookie_of(response: &reqwest::Response) -> String {
    let value = response
        .headers()
        .get(header::SET_COOKIE)
        .expect("a Set-Cookie")
        .to_str()
        .expect("ascii");
    value.split(';').next().expect("pair").to_string()
}

async fn sign_in(server: &RunningServer, password: &str) -> reqwest::Response {
    client()
        .post(format!("{}/api/v1/auth/password/session", server.base))
        .header("sec-fetch-site", "same-origin")
        .json(&json!({"password": password}))
        .send()
        .await
        .expect("sign-in")
}

async fn guarded(server: &RunningServer, cookie: &str) -> StatusCode {
    client()
        .get(format!("{}{GUARDED_ROUTE}", server.base))
        .header(header::COOKIE, cookie)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("guarded")
        .status()
}

async fn put_password(
    server: &RunningServer,
    password: &str,
    authorization: Option<String>,
    cookie: Option<&str>,
) -> reqwest::Response {
    let mut request = client()
        .put(format!("{}{ADMIN_ROUTE}", server.base))
        .header("sec-fetch-site", "same-origin")
        .json(&json!({"password": password}));
    if let Some(authorization) = authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    request.send().await.expect("put")
}

#[tokio::test]
async fn webui_password_set_over_the_admin_api() {
    let server = start_server(Some(API_KEY)).await;
    let signed_in = sign_in(&server, OLD_PASSWORD).await;
    assert_eq!(signed_in.status(), StatusCode::NO_CONTENT);
    let cookie = cookie_of(&signed_in);
    assert_eq!(guarded(&server, &cookie).await, StatusCode::OK);

    // Nobody, and a browser's own session, cannot set it.
    let anonymous = put_password(&server, NEW_PASSWORD, None, None).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let by_cookie = put_password(&server, NEW_PASSWORD, None, Some(&cookie)).await;
    assert_eq!(by_cookie.status(), StatusCode::FORBIDDEN);
    // The length rules hold.
    let short = put_password(&server, "short", Some(format!("ApiKey {API_KEY}")), None).await;
    assert_eq!(short.status(), StatusCode::BAD_REQUEST);

    let set = put_password(
        &server,
        NEW_PASSWORD,
        Some(format!("ApiKey {API_KEY}")),
        None,
    )
    .await;
    assert_eq!(set.status(), StatusCode::OK);
    let body: Value = set.json().await.expect("json");
    assert_eq!(body["status"], "set");
    assert_eq!(body["sessionsEnded"], 1);
    let text = body.to_string();
    assert!(
        !text.contains(NEW_PASSWORD) && !text.contains("argon2"),
        "{text}"
    );

    assert_eq!(
        guarded(&server, &cookie).await,
        StatusCode::UNAUTHORIZED,
        "the session signed in with the old password is ended"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        sign_in(&server, NEW_PASSWORD).await.status(),
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn webui_password_admin_api_is_not_offered_without_rest_authentication() {
    let server = start_server(None).await;
    let response = put_password(&server, NEW_PASSWORD, None, None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let methods: Value = client()
        .get(format!("{}/api/v1/auth/webui/sign-in", server.base))
        .send()
        .await
        .expect("methods")
        .json()
        .await
        .expect("json");
    assert_eq!(
        methods["required"], false,
        "a workstation daemon asks for no sign-in"
    );

    // WSIGN-AREQ6: without REST authentication no header is validated, so the
    // counters need a live web session; anyone else gets 401.
    let stats = client()
        .get(format!("{}/api/v1/auth/webui/sign-in/stats", server.base))
        .header(header::AUTHORIZATION, "ApiKey anything-at-all")
        .send()
        .await
        .expect("stats");
    assert_eq!(stats.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn ui_login_session_reaches_the_dashboard() {
    let server = start_server(Some(API_KEY)).await;
    let methods: Value = client()
        .get(format!("{}/api/v1/auth/webui/sign-in", server.base))
        .send()
        .await
        .expect("methods")
        .json()
        .await
        .expect("json");
    assert_eq!(
        methods["required"], true,
        "a hub with REST authentication requires sign-in"
    );

    let code = server.ui_auth.mint(UiCredentialKind::LoginCode).expect("login code");
    let redeemed = client()
        .get(format!("{}/api/v1/auth/ui-login?code={code}", server.base))
        .send()
        .await
        .expect("ui-login");
    assert_eq!(redeemed.status(), StatusCode::SEE_OTHER);
    let cookie = cookie_of(&redeemed);
    assert_eq!(
        guarded(&server, &cookie).await,
        StatusCode::OK,
        "a redeemed link signs the whole WebUI in, not only the data endpoints"
    );
    let session: Value = client()
        .get(format!("{}/api/v1/auth/webui/session", server.base))
        .header(header::COOKIE, &cookie)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("session")
        .json()
        .await
        .expect("json");
    assert_eq!(session["method"], "login-link");
    assert_eq!(session["keepSignedIn"], false);

    // The code is single use.
    let again = client()
        .get(format!("{}/api/v1/auth/ui-login?code={code}", server.base))
        .send()
        .await
        .expect("ui-login");
    assert_eq!(again.status(), StatusCode::UNAUTHORIZED);
}
