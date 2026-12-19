// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of the WebUI password sign-in of the OSS single-user hub
//! (`specs/Self-Hosted-Fleet.md` §3.9, step 2a).
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite database in a temporary directory) is served on loopback TCP
//! with an API key configured, so REST authentication is on, as it is on a
//! hub that signs browsers in. The password file is a real file in that
//! directory, written by the real store (`WebuiPasswordStore::set`). The CLI
//! path that writes it, `ah server set-password`, is tested by
//! `crates/ah-cli/tests/server_set_password.rs`.
//!
//! No test double stands in for any part of the sign-in: the hasher, the
//! throttle's clock (the real one), the cookie, the tenant middleware and the
//! UI credential store are all the production code. The only fixtures are
//! invented passwords and an invented API key.

use std::{sync::Arc, time::Duration};

use ah_rest_server::{
    Server, ServerConfig,
    data_auth::{UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
    webui_password::{PASSWORD_FILE_NAME, WebuiPasswordStore},
};
use reqwest::{StatusCode, header};
use serde_json::Value;
use tokio::task::JoinHandle;

const PASSWORD: &str = "a-long-invented-password";
const API_KEY: &str = "invented-api-key-for-the-webui-tests";
/// A single-user route the tenant middleware guards: it needs an
/// `Authorization` header, or a password session's cookie.
const GUARDED_ROUTE: &str = "/api/v1/user/preferences";
const SIGN_IN_ROUTE: &str = "/api/v1/auth/password/session";

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    password_file: std::path::PathBuf,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Start a single-user server with an API key and a password file that does
/// not exist yet (so "no password set" is the starting state).
async fn start_server() -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let password_file = temp.path().join(PASSWORD_FILE_NAME);
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        api_key: Some(API_KEY.to_string()),
        webui_password_path: Some(password_file.clone()),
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
    let healthz = format!("{base}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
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
        password_file,
        handle,
        _temp: temp,
    }
}

impl RunningServer {
    fn set_password(&self, password: &str) {
        WebuiPasswordStore::new(Some(self.password_file.clone()))
            .set(password)
            .expect("store the password");
    }

    async fn sign_in(&self, password: &str, sec_fetch_site: Option<&str>) -> reqwest::Response {
        let mut request = reqwest::Client::new()
            .post(format!("{}{SIGN_IN_ROUTE}", self.base))
            .json(&serde_json::json!({ "password": password }));
        if let Some(site) = sec_fetch_site {
            request = request.header("sec-fetch-site", site);
        }
        request.send().await.expect("sign-in request")
    }
}

/// The `ah_ui_session` value a response sets, if any.
fn session_cookie(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| {
            value
                .strip_prefix("ah_ui_session=")
                .map(|rest| rest.split(';').next().unwrap_or_default().to_string())
        })
}

async fn body_json(response: reqwest::Response) -> Value {
    let text = response.text().await.expect("body");
    serde_json::from_str(&text).unwrap_or(Value::String(text))
}

#[tokio::test]
async fn a_correct_password_signs_the_browser_in_with_the_owner_session() {
    let server = start_server().await;
    server.set_password(PASSWORD);

    let response = server.sign_in(PASSWORD, Some("same-origin")).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let set_cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("a Set-Cookie header")
        .to_string();
    assert!(set_cookie.contains("HttpOnly"), "the cookie is HttpOnly");
    assert!(
        set_cookie.contains("SameSite=Strict"),
        "the cookie is SameSite=Strict"
    );
    assert!(
        set_cookie.contains("Path=/"),
        "the cookie covers the whole WebUI"
    );
    // WSIGN-AREQ4: without "Keep me signed in" the cookie ends with the
    // browser, so it has no lifetime of its own.
    assert!(
        !set_cookie.contains("Max-Age") && !set_cookie.contains("Expires"),
        "a browser-length cookie: {set_cookie}"
    );
    let cookie = session_cookie(&response).expect("the session value");
    assert!(!cookie.is_empty());

    // The cookie is the owner's session on a route that needs authentication:
    // without it the same request is refused.
    let http = reqwest::Client::new();
    let refused = http
        .get(format!("{}{GUARDED_ROUTE}", server.base))
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("request");
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

    let admitted = http
        .get(format!("{}{GUARDED_ROUTE}", server.base))
        .header(header::COOKIE, format!("ah_ui_session={cookie}"))
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("request");
    assert_eq!(
        admitted.status(),
        StatusCode::OK,
        "the password session is admitted"
    );

    // The password is held as a hash only.
    let stored = std::fs::read_to_string(&server.password_file).expect("the password file");
    assert!(stored.contains("$argon2id$"));
    assert!(!stored.contains(PASSWORD), "the plaintext is not on disk");
    assert!(server.ui_auth.authenticate_web_session(&cookie).is_some());
}

/// SETPW-AREQ3 (operator, 2026-11-05) superseded "the same 401 whether or not
/// a password is set": a hub with no usable password says so, with the
/// exact command that sets it, and only a wrong password counts against the
/// throttle.
#[tokio::test]
async fn password_sign_in_tells_unset_from_wrong() {
    let server = start_server().await;

    // No password is set yet: the file does not exist.
    let unset = server.sign_in("any-guess-at-a-password", Some("same-origin")).await;
    assert_eq!(unset.status(), StatusCode::UNAUTHORIZED);
    let unset_body = body_json(unset).await;
    assert_eq!(unset_body["error"], "password_not_set", "{unset_body}");
    let command = unset_body["command"].as_str().expect("the command");
    let database = server.password_file.with_file_name("daemon.sqlite");
    assert_eq!(
        command,
        format!("ah server set-password --db-path {}", database.display()),
        "the exact command for this hub"
    );
    assert!(unset_body["user"].as_str().is_some_and(|user| !user.is_empty()));
    assert!(
        unset_body["message"].as_str().is_some_and(|message| message.contains(command)),
        "{unset_body}"
    );

    // Not counted: an immediate attempt from the same address is not made to wait.
    server.set_password(PASSWORD);
    let wrong = server.sign_in("another-guess-at-a-password", Some("same-origin")).await;
    assert_eq!(
        wrong.status(),
        StatusCode::UNAUTHORIZED,
        "no wait after password_not_set"
    );
    let wrong_body = body_json(wrong).await;
    assert_eq!(wrong_body["error"], "invalid_password");
    assert!(
        wrong_body.get("command").is_none(),
        "a wrong password reveals nothing more"
    );
}

#[tokio::test]
async fn repeated_failures_are_throttled_and_the_right_password_waits_too() {
    let server = start_server().await;
    server.set_password(PASSWORD);

    let first = server.sign_in("wrong-password-one", Some("same-origin")).await;
    assert_eq!(first.status(), StatusCode::UNAUTHORIZED);

    let throttled = server.sign_in("wrong-password-two", Some("same-origin")).await;
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_after: u64 = throttled
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .expect("a Retry-After in whole seconds");
    assert!(retry_after >= 1, "the wait is at least one second");
    let body = body_json(throttled).await;
    assert_eq!(body["error"], "too_many_attempts");
    let message = body["message"].as_str().expect("a message");
    assert!(
        message.contains(&format!("try again in {retry_after} s"))
            && message.contains("not changed"),
        "the wait is stated and a lockout does not read as a lost password: {message}"
    );

    // The right password does not get past the wait either.
    let during_backoff = server.sign_in(PASSWORD, Some("same-origin")).await;
    assert_eq!(during_backoff.status(), StatusCode::TOO_MANY_REQUESTS);

    // After the wait it is admitted.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let after_wait = server.sign_in(PASSWORD, Some("same-origin")).await;
    assert_eq!(after_wait.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_request_from_another_site_is_refused_before_the_password_is_checked() {
    let server = start_server().await;
    server.set_password(PASSWORD);

    let cross = server.sign_in(PASSWORD, Some("cross-site")).await;
    assert_eq!(cross.status(), StatusCode::FORBIDDEN);
    let same_site = server.sign_in(PASSWORD, Some("same-site")).await;
    assert_eq!(same_site.status(), StatusCode::FORBIDDEN);

    // Those refusals counted nothing: the WebUI's own sign-in succeeds at once.
    let own = server.sign_in(PASSWORD, Some("same-origin")).await;
    assert_eq!(own.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn the_password_session_cookie_is_refused_from_another_site_and_for_changes_across_sites() {
    let server = start_server().await;
    server.set_password(PASSWORD);
    let cookie =
        session_cookie(&server.sign_in(PASSWORD, Some("same-origin")).await).expect("a session");
    let http = reqwest::Client::new();
    let with_cookie = |site: &'static str, method: reqwest::Method| {
        http.request(method, format!("{}{GUARDED_ROUTE}", server.base))
            .header(header::COOKIE, format!("ah_ui_session={cookie}"))
            .header("sec-fetch-site", site)
    };

    let read_cross_site =
        with_cookie("cross-site", reqwest::Method::GET).send().await.expect("request");
    assert_eq!(read_cross_site.status(), StatusCode::UNAUTHORIZED);

    let change_same_site =
        with_cookie("same-site", reqwest::Method::PUT).send().await.expect("request");
    // Refused before the route by the server's Origin check: the browser
    // marked it same-site (specs/REST-Service/API.md § Security and Tenancy).
    assert_eq!(
        change_same_site.status(),
        StatusCode::FORBIDDEN,
        "a state-changing request must prove it is the WebUI's own"
    );

    let change_no_metadata = http
        .put(format!("{}{GUARDED_ROUTE}", server.base))
        .header(header::COOKIE, format!("ah_ui_session={cookie}"))
        .send()
        .await
        .expect("request");
    assert_eq!(change_no_metadata.status(), StatusCode::UNAUTHORIZED);
}

/// The plain-HTTP fallback of `specs/Self-Hosted-Fleet.md` § 3.9 (the
/// operator's decision of 2026-11-14, "Both: Origin now, HTTPS next"). The
/// hub's WebUI is served on plain HTTP, where a browser sends no Fetch
/// Metadata, so a change the WebUI makes there carries no `Sec-Fetch-Site`
/// but does carry `Origin`. Such a change is admitted only when `Origin` is
/// exactly the hub's own origin; a missing, `null` or different one (another
/// host, port or scheme) is refused, and a request that does carry
/// `Sec-Fetch-Site` is judged by that header alone. The server is reached on
/// loopback over plain HTTP, as the hub is on the LAN, and the test sends the
/// headers a browser would (reqwest sends no Fetch Metadata of its own).
#[tokio::test]
async fn a_change_without_fetch_metadata_is_admitted_only_from_the_hubs_own_origin() {
    let server = start_server().await;
    server.set_password(PASSWORD);
    let cookie =
        session_cookie(&server.sign_in(PASSWORD, Some("same-origin")).await).expect("a session");
    let http = reqwest::Client::new();
    let own_origin = server.base.clone();
    let port: u16 = own_origin.rsplit(':').next().and_then(|p| p.parse().ok()).expect("a port");
    let change = |origin: Option<String>, sec_fetch_site: Option<&'static str>| {
        let mut request = http
            .put(format!("{}{GUARDED_ROUTE}", server.base))
            .header(header::COOKIE, format!("ah_ui_session={cookie}"))
            .json(&serde_json::json!({ "preferences": {} }));
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(site) = sec_fetch_site {
            request = request.header("sec-fetch-site", site);
        }
        request.send()
    };

    // The WebUI's own change over plain HTTP: its own origin, no Fetch Metadata.
    let own = change(Some(own_origin.clone()), None).await.expect("request");
    assert_eq!(
        own.status(),
        StatusCode::OK,
        "a change from the hub's own origin over plain HTTP is admitted"
    );

    // Everything else is refused: by the server's Origin check (`403`) when
    // the origin is another than the request host's own, else by the route
    // (`401`; specs/REST-Service/API.md § Security and Tenancy). The own
    // origin counts over either scheme there.
    let refused: Vec<(&str, Option<String>, Option<&'static str>, StatusCode)> = vec![
        ("no Origin", None, None, StatusCode::UNAUTHORIZED),
        (
            "Origin: null",
            Some("null".to_string()),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "another host",
            Some("http://evil.example".to_string()),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "another port",
            Some(format!("http://127.0.0.1:{}", port.wrapping_add(1).max(1))),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "another scheme",
            Some(format!("https://127.0.0.1:{port}")),
            None,
            StatusCode::UNAUTHORIZED,
        ),
        (
            "a longer origin",
            Some(format!("{own_origin}.evil.example")),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "Fetch Metadata says same-site",
            Some(own_origin.clone()),
            Some("same-site"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "Fetch Metadata says none",
            Some(own_origin.clone()),
            Some("none"),
            StatusCode::UNAUTHORIZED,
        ),
    ];
    for (what, origin, site, expected) in refused {
        let response = change(origin, site).await.expect("request");
        assert_eq!(response.status(), expected, "{what}: a change is refused");
    }

    // The fallback covers the routes beyond the data endpoints only: a data
    // endpoint's change (a step-up) still needs `Sec-Fetch-Site: same-origin`.
    let step_up = http
        .post(format!("{}/api/v1/auth/step-up", server.base))
        .header(header::COOKIE, format!("ah_ui_session={cookie}"))
        .header(header::ORIGIN, own_origin.clone())
        .json(&serde_json::json!({ "method": "history-passphrase", "passphrase": "x" }))
        .send()
        .await
        .expect("request");
    assert_eq!(
        step_up.status(),
        StatusCode::UNAUTHORIZED,
        "a data endpoint's change keeps requiring Fetch Metadata"
    );
}

#[tokio::test]
async fn the_api_key_and_the_ui_login_code_still_work_and_the_login_session_reaches_the_webui() {
    let server = start_server().await;
    let http = reqwest::Client::new();

    let with_key = http
        .get(format!("{}{GUARDED_ROUTE}", server.base))
        .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
        .send()
        .await
        .expect("request");
    assert_eq!(
        with_key.status(),
        StatusCode::OK,
        "the API key still authenticates"
    );

    // A one-time login code, minted as `ah webui --open` mints it, is redeemed
    // and yields a `ui-login` session.
    let code = server.ui_auth.mint(UiCredentialKind::LoginCode).expect("mint a code");
    let no_redirect = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let redeemed = no_redirect
        .get(format!("{}/api/v1/auth/ui-login?code={code}", server.base))
        .send()
        .await
        .expect("request");
    assert_eq!(redeemed.status(), StatusCode::SEE_OTHER);
    let login_cookie = session_cookie(&redeemed).expect("the ui-login session");

    let guarded = http
        .get(format!("{}{GUARDED_ROUTE}", server.base))
        .header(header::COOKIE, format!("ah_ui_session={login_cookie}"))
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("request");
    // SETPW-AREQ4 (2026-11-05): the link is minted only through the owner's
    // control socket, so its session reaches the whole WebUI, as a password
    // session does.
    assert_eq!(
        guarded.status(),
        StatusCode::OK,
        "a ui-login session reaches the routes beyond the data endpoints"
    );

    let data = http
        .get(format!("{}/api/v1/search/sessions?q=invented", server.base))
        .header(header::COOKIE, format!("ah_ui_session={login_cookie}"))
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("request");
    assert_ne!(
        data.status(),
        StatusCode::UNAUTHORIZED,
        "the ui-login session still authenticates the data endpoints"
    );
}
