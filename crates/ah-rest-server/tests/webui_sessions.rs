// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of the WebUI's web sessions (`specs/WebUI-PRD.md`,
//! WSIGN-AREQ3 to WSIGN-AREQ6): they outlive a restart, can be revoked, last
//! as long as "Keep me signed in" chose, are `Secure` behind a trusted TLS
//! proxy, and every sign-in outcome is logged and counted.
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies`, real
//! SQLite in a temporary directory) is served on loopback TCP with an API key,
//! so REST authentication is on, as on a hub. A restart is a second server
//! built on the same directory after the first is stopped. The password file is
//! written by the production `WebuiPasswordStore`.
//!
//! Mocks and fixtures, and why each is needed:
//! - None for the server, the database or the browser's requests: reqwest sends
//!   what a browser would, including `Sec-Fetch-Site`.
//! - The trusted proxy is the test itself: the server is told to trust
//!   `127.0.0.1`, the address reqwest connects from, and the test sets the
//!   `X-Forwarded-*` headers nginx would set. No proxy process is needed to
//!   exercise how the server reads them.
//! - Expiry across a restart is produced by rewriting the row's `expires_at`
//!   in the database between the two servers, because a real session cannot be
//!   left idle for hours in a test. Sliding itself is a unit test of
//!   `ah_rest_server::webui_session` with an injected clock.
//! - A failing database write is produced by dropping the table under the
//!   running server: a real failure of the real write, not a stub.
//! - The `ah_audit` log is captured by a `tracing` layer installed for this
//!   test binary, which records each event's fields.

use std::{
    collections::BTreeMap,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    webui_password::{PASSWORD_FILE_NAME, WebuiPasswordStore},
    webui_session::{SessionLifetimes, WebuiSessionConfig},
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

const PASSWORD: &str = "a-long-invented-password";
const API_KEY: &str = "invented-api-key-for-the-session-tests";
const GUARDED_ROUTE: &str = "/api/v1/user/preferences";
const PASSWORD_ROUTE: &str = "/api/v1/auth/password/session";
const SESSION_ROUTE: &str = "/api/v1/auth/webui/session";
const SIGN_OUT_ROUTE: &str = "/api/v1/auth/webui/sign-out";
const STATS_ROUTE: &str = "/api/v1/auth/webui/sign-in/stats";
const DATABASE: &str = "rest.sqlite";

struct RunningServer {
    base: String,
    handle: JoinHandle<()>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Start a single-user hub on the database in `dir`, with `session` as its web
/// session settings. The password is set when it is not yet.
async fn start_server(dir: &Path, session: WebuiSessionConfig) -> RunningServer {
    let password_file = dir.join(PASSWORD_FILE_NAME);
    let store = WebuiPasswordStore::new(Some(password_file.clone()));
    if !store.is_set() {
        store.set(PASSWORD).expect("set the password");
    }
    start_server_with_password_file(dir, session, Some(password_file)).await
}

async fn start_server_with_password_file(
    dir: &Path,
    session: WebuiSessionConfig,
    password_file: Option<PathBuf>,
) -> RunningServer {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: dir.join(DATABASE).to_string_lossy().to_string(),
        api_key: Some(API_KEY.to_string()),
        webui_password_path: password_file,
        webui_session: session,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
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
    RunningServer { base, handle }
}

/// Stop `server` and wait until its listener is gone, so the next server on
/// the same database is a real restart.
async fn stop(server: RunningServer) {
    server.handle.abort();
    let handle = &server.handle;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !handle.is_finished() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not stop"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

/// What one sign-in answered: its status, its `Set-Cookie` and its body.
struct SignIn {
    status: StatusCode,
    set_cookie: Option<String>,
    body: Value,
}

impl SignIn {
    /// The session secret the cookie carries.
    fn secret(&self) -> String {
        let cookie = self.set_cookie.as_deref().expect("a Set-Cookie");
        let first = cookie.split(';').next().expect("a cookie pair");
        let (name, value) = first.split_once('=').expect("name=value");
        assert_eq!(name.trim(), "ah_ui_session");
        value.to_string()
    }

    fn cookie_header(&self) -> String {
        format!("ah_ui_session={}", self.secret())
    }
}

async fn sign_in(server: &RunningServer, body: Value, extra: &[(&str, &str)]) -> SignIn {
    let mut request = client().post(format!("{}{PASSWORD_ROUTE}", server.base)).json(&body);
    // The WebUI's own page, unless the case names another site.
    if !extra.iter().any(|(name, _)| name.eq_ignore_ascii_case("sec-fetch-site")) {
        request = request.header("sec-fetch-site", "same-origin");
    }
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let response = request.send().await.expect("sign-in request");
    let status = response.status();
    let set_cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .map(|value| value.to_str().expect("ascii cookie").to_string());
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    SignIn {
        status,
        set_cookie,
        body,
    }
}

async fn sign_in_ok(server: &RunningServer, keep: bool) -> SignIn {
    let body = if keep {
        json!({"password": PASSWORD, "keepSignedIn": true})
    } else {
        json!({"password": PASSWORD})
    };
    let signed_in = sign_in(server, body, &[]).await;
    assert_eq!(
        signed_in.status,
        StatusCode::NO_CONTENT,
        "{}",
        signed_in.body
    );
    signed_in
}

/// The status of a guarded route for a browser holding `cookie`.
async fn guarded_status(server: &RunningServer, cookie: &str) -> StatusCode {
    client()
        .get(format!("{}{GUARDED_ROUTE}", server.base))
        .header(header::COOKIE, cookie)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("guarded request")
        .status()
}

fn attribute<'a>(cookie: &'a str, name: &str) -> Option<&'a str> {
    cookie.split(';').skip(1).map(str::trim).find_map(|part| {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        key.eq_ignore_ascii_case(name).then_some(value)
    })
}

async fn database(dir: &Path) -> sqlx::SqlitePool {
    sqlx::SqlitePool::connect(&format!("sqlite:{}", dir.join(DATABASE).display()))
        .await
        .expect("open the server's database")
}

#[tokio::test]
async fn webui_session_survives_a_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let signed_in = sign_in_ok(&first, false).await;
    let cookie = signed_in.cookie_header();
    assert_eq!(guarded_status(&first, &cookie).await, StatusCode::OK);
    stop(first).await;

    let second = start_server(dir.path(), WebuiSessionConfig::default()).await;
    assert_eq!(
        guarded_status(&second, &cookie).await,
        StatusCode::OK,
        "the session signed in before the restart is still valid after it"
    );
    let session = client()
        .get(format!("{}{SESSION_ROUTE}", second.base))
        .header(header::COOKIE, &cookie)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("session request");
    assert_eq!(session.status(), StatusCode::OK);
    let body: Value = session.json().await.expect("json");
    assert_eq!(body["method"], "password");
    assert_eq!(body["keepSignedIn"], false);
    assert!(body["expiresAt"].as_i64().is_some(), "{body}");
}

#[tokio::test]
async fn webui_sign_out_revokes_across_a_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let cookie = sign_in_ok(&first, true).await.cookie_header();

    let response = client()
        .post(format!("{}{SIGN_OUT_ROUTE}", first.base))
        .header(header::COOKIE, &cookie)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("sign-out");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let cleared = response
        .headers()
        .get(header::SET_COOKIE)
        .expect("sign-out clears the cookie")
        .to_str()
        .expect("ascii")
        .to_string();
    assert_eq!(attribute(&cleared, "Max-Age"), Some("0"), "{cleared}");
    assert_eq!(
        guarded_status(&first, &cookie).await,
        StatusCode::UNAUTHORIZED
    );
    stop(first).await;

    let second = start_server(dir.path(), WebuiSessionConfig::default()).await;
    assert_eq!(
        guarded_status(&second, &cookie).await,
        StatusCode::UNAUTHORIZED,
        "a revoked session stays revoked after a restart"
    );
}

#[tokio::test]
async fn webui_sign_out_needs_the_webui_origin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let cookie = sign_in_ok(&server, false).await.cookie_header();
    for site in [None, Some("cross-site"), Some("same-site"), Some("none")] {
        let mut request = client()
            .post(format!("{}{SIGN_OUT_ROUTE}", server.base))
            .header(header::COOKIE, &cookie);
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        let status = request.send().await.expect("sign-out").status();
        assert_ne!(
            status,
            StatusCode::NO_CONTENT,
            "Sec-Fetch-Site {site:?} must not sign out"
        );
    }
    assert_eq!(guarded_status(&server, &cookie).await, StatusCode::OK);
}

#[tokio::test]
async fn webui_session_expired_before_a_restart_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let cookie = sign_in_ok(&first, true).await.cookie_header();
    stop(first).await;

    let pool = database(dir.path()).await;
    let changed = sqlx::query("UPDATE webui_sessions SET expires_at = 1")
        .execute(&pool)
        .await
        .expect("expire the row");
    assert_eq!(changed.rows_affected(), 1, "the sign-in left one row");
    pool.close().await;

    let second = start_server(dir.path(), WebuiSessionConfig::default()).await;
    assert_eq!(
        guarded_status(&second, &cookie).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn webui_session_database_holds_no_secret() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let secret = sign_in_ok(&server, true).await.secret();
    stop(server).await;

    let pool = database(dir.path()).await;
    let digests: Vec<String> = sqlx::query_scalar("SELECT secret_digest FROM webui_sessions")
        .fetch_all(&pool)
        .await
        .expect("read the rows");
    pool.close().await;
    assert_eq!(digests.len(), 1);
    let expected = {
        use sha2::{Digest as _, Sha256};
        hex::encode(Sha256::digest(secret.as_bytes()))
    };
    assert_eq!(
        digests[0], expected,
        "the row is keyed by the secret's SHA-256"
    );

    // Neither the main file nor its write-ahead log holds the secret.
    for entry in std::fs::read_dir(dir.path()).expect("list the directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            continue;
        }
        if !path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(DATABASE))
        {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read the database file");
        assert!(
            !bytes.windows(secret.len()).any(|window| window == secret.as_bytes()),
            "{} holds the session secret",
            path.display()
        );
    }
}

#[tokio::test]
async fn webui_session_mint_fails_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let pool = database(dir.path()).await;
    sqlx::query("DROP TABLE webui_sessions")
        .execute(&pool)
        .await
        .expect("drop the table");
    pool.close().await;

    let refused = sign_in(&server, json!({"password": PASSWORD}), &[]).await;
    assert_eq!(
        refused.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        refused.body
    );
    assert!(
        refused.set_cookie.is_none(),
        "no cookie when the session was not recorded"
    );
}

#[tokio::test]
async fn webui_browser_session_cookie_has_no_max_age() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let signed_in = sign_in_ok(&server, false).await;
    let cookie = signed_in.set_cookie.as_deref().expect("cookie");
    assert_eq!(attribute(cookie, "Max-Age"), None, "{cookie}");
    assert_eq!(attribute(cookie, "Expires"), None, "{cookie}");
    assert!(attribute(cookie, "HttpOnly").is_some(), "{cookie}");
    assert_eq!(attribute(cookie, "SameSite"), Some("Strict"), "{cookie}");
    assert_eq!(
        attribute(cookie, "Secure"),
        None,
        "plain HTTP gets no Secure: {cookie}"
    );
}

#[tokio::test]
async fn webui_kept_session_cookie_has_max_age() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lifetimes = SessionLifetimes {
        browser_idle: Duration::from_secs(3 * 3600),
        kept: Duration::from_secs(9 * 86_400),
    };
    let config = WebuiSessionConfig {
        lifetimes,
        ..WebuiSessionConfig::default()
    };
    let server = start_server(dir.path(), config).await;
    let signed_in = sign_in_ok(&server, true).await;
    let cookie = signed_in.set_cookie.clone().expect("cookie");
    assert_eq!(attribute(&cookie, "Max-Age"), Some("777600"), "{cookie}");

    // Reading the session re-sends the cookie with the full lifetime.
    let response = client()
        .get(format!("{}{SESSION_ROUTE}", server.base))
        .header(header::COOKIE, signed_in.cookie_header())
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("session request");
    assert_eq!(response.status(), StatusCode::OK);
    let refreshed = response
        .headers()
        .get(header::SET_COOKIE)
        .expect("a kept session's cookie is re-sent")
        .to_str()
        .expect("ascii")
        .to_string();
    assert_eq!(attribute(&refreshed, "Max-Age"), Some("777600"));
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["keepSignedIn"], true);
}

#[tokio::test]
async fn webui_cookie_is_secure_only_through_a_trusted_proxy() {
    let proxied = [
        ("x-forwarded-proto", "https"),
        ("x-forwarded-for", "192.0.2.7"),
    ];

    let dir = tempfile::tempdir().expect("tempdir");
    let untrusted = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let forged = sign_in(&untrusted, json!({"password": PASSWORD}), &proxied).await;
    assert_eq!(forged.status, StatusCode::NO_CONTENT);
    let cookie = forged.set_cookie.expect("cookie");
    assert_eq!(
        attribute(&cookie, "Secure"),
        None,
        "an untrusted peer cannot claim https"
    );
    stop(untrusted).await;

    let trusting = WebuiSessionConfig {
        trusted_proxies: vec![IpAddr::from([127, 0, 0, 1])],
        ..WebuiSessionConfig::default()
    };
    let trusted = start_server(dir.path(), trusting).await;
    let secure = sign_in(&trusted, json!({"password": PASSWORD}), &proxied).await;
    assert_eq!(secure.status, StatusCode::NO_CONTENT);
    let cookie = secure.set_cookie.expect("cookie");
    assert!(attribute(&cookie, "Secure").is_some(), "{cookie}");

    // The proxy's own entry wins over one the client sent before it.
    let mixed = sign_in(
        &trusted,
        json!({"password": PASSWORD}),
        &[("x-forwarded-proto", "https, http")],
    )
    .await;
    let cookie = mixed.set_cookie.expect("cookie");
    assert_eq!(
        attribute(&cookie, "Secure"),
        None,
        "the last entry is the proxy's: {cookie}"
    );
}

#[tokio::test]
async fn webui_throttle_keys_on_the_forwarded_client() {
    let dir = tempfile::tempdir().expect("tempdir");
    let trusting = WebuiSessionConfig {
        trusted_proxies: vec![IpAddr::from([127, 0, 0, 1])],
        ..WebuiSessionConfig::default()
    };
    let server = start_server(dir.path(), trusting).await;
    let wrong = json!({"password": "not-the-password-at-all"});
    let from = |client: &'static str| [("x-forwarded-for", client)];

    assert_eq!(
        sign_in(&server, wrong.clone(), &from("192.0.2.1")).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        sign_in(&server, wrong.clone(), &from("192.0.2.1")).await.status,
        StatusCode::TOO_MANY_REQUESTS,
        "the same client waits"
    );
    assert_eq!(
        sign_in(&server, wrong.clone(), &from("192.0.2.2")).await.status,
        StatusCode::UNAUTHORIZED,
        "another client behind the same proxy does not"
    );
    // A client cannot choose its bucket: the proxy's appended entry is the one used.
    assert_eq!(
        sign_in(&server, wrong.clone(), &from("192.0.2.9, 192.0.2.1")).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    stop(server).await;

    // Without a trusted proxy the header is ignored: every request is the peer.
    let untrusting = start_server(dir.path(), WebuiSessionConfig::default()).await;
    assert_eq!(
        sign_in(&untrusting, wrong.clone(), &from("192.0.2.1")).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        sign_in(&untrusting, wrong, &from("192.0.2.2")).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// The `ah_audit` events this test binary has seen, each as its fields.
fn audit_events() -> &'static Mutex<Vec<BTreeMap<String, String>>> {
    static EVENTS: OnceLock<Mutex<Vec<BTreeMap<String, String>>>> = OnceLock::new();
    EVENTS.get_or_init(|| {
        use tracing_subscriber::layer::SubscriberExt as _;
        let subscriber = tracing_subscriber::registry().with(AuditCapture);
        tracing::subscriber::set_global_default(subscriber).expect("install the capture");
        Mutex::new(Vec::new())
    })
}

struct AuditCapture;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for AuditCapture {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() != "ah_audit" {
            return;
        }
        struct Fields(BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_string(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_string(), value.to_string());
            }
        }
        let mut fields = Fields(BTreeMap::new());
        event.record(&mut fields);
        fields.0.insert("level".to_string(), event.metadata().level().to_string());
        if let Ok(mut events) = audit_events().lock() {
            events.push(fields.0);
        }
    }
}

fn sign_in_events() -> Vec<BTreeMap<String, String>> {
    audit_events()
        .lock()
        .expect("events")
        .iter()
        .filter(|event| event.get("event").map(String::as_str) == Some("webui_sign_in"))
        .cloned()
        .collect()
}

#[tokio::test]
async fn every_sign_in_outcome_is_logged_once() {
    audit_events();
    let dir = tempfile::tempdir().expect("tempdir");
    // No password file yet: the first attempt is `password_not_set`.
    let unset = start_server_with_password_file(
        dir.path(),
        WebuiSessionConfig::default(),
        Some(dir.path().join(PASSWORD_FILE_NAME)),
    )
    .await;
    let not_set = sign_in(&unset, json!({"password": PASSWORD}), &[]).await;
    assert_eq!(not_set.status, StatusCode::UNAUTHORIZED);
    assert_eq!(not_set.body["error"], "password_not_set");
    stop(unset).await;

    let server = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let wrong = json!({"password": "not-the-password-at-all"});
    assert_eq!(
        sign_in(&server, wrong.clone(), &[]).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        sign_in(&server, wrong, &[]).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        sign_in(
            &server,
            json!({"password": PASSWORD}),
            &[("sec-fetch-site", "cross-site")]
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let link = client()
        .get(format!(
            "{}/api/v1/auth/ui-login?code=not-a-code",
            server.base
        ))
        .send()
        .await
        .expect("ui-login");
    assert_eq!(link.status(), StatusCode::UNAUTHORIZED);
    // The throttle needs its wait to pass before the right password is tried.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let cookie = sign_in_ok(&server, false).await.cookie_header();
    let out = client()
        .post(format!("{}{SIGN_OUT_ROUTE}", server.base))
        .header(header::COOKIE, &cookie)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("sign-out");
    assert_eq!(out.status(), StatusCode::NO_CONTENT);

    let events = sign_in_events();
    let outcomes: Vec<(String, String)> = events
        .iter()
        .map(|event| (event["method"].clone(), event["outcome"].clone()))
        .collect();
    let expected = [
        ("password", "password_not_set"),
        ("password", "wrong_password"),
        ("password", "throttled"),
        ("password", "cross_site"),
        ("login-link", "invalid_link"),
        ("password", "signed_in"),
        ("sign-out", "signed_out"),
    ];
    let expected: Vec<(String, String)> =
        expected.iter().map(|(m, o)| (m.to_string(), o.to_string())).collect();
    assert_eq!(
        outcomes, expected,
        "one line per outcome, in order: {events:#?}"
    );
    for event in &events {
        assert_eq!(event["level"], "INFO", "{event:?}");
        assert_eq!(event["client"], "127.0.0.1", "{event:?}");
        let text = format!("{event:?}");
        assert!(
            !text.contains(PASSWORD),
            "a log line holds the password: {text}"
        );
        assert!(
            !text.contains("not-the-password-at-all"),
            "a log line holds a guess: {text}"
        );
    }
    let throttled = &events[2];
    assert!(throttled.get("retry_after_s").is_some(), "{throttled:?}");
}

#[tokio::test]
async fn sign_in_stats_count_each_outcome() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = start_server(dir.path(), WebuiSessionConfig::default()).await;
    let wrong = json!({"password": "not-the-password-at-all"});
    assert_eq!(
        sign_in(&server, wrong.clone(), &[]).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        sign_in(&server, wrong, &[]).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );

    let anonymous = client()
        .get(format!("{}{STATS_ROUTE}", server.base))
        .send()
        .await
        .expect("stats");
    assert_eq!(
        anonymous.status(),
        StatusCode::UNAUTHORIZED,
        "the counts are the owner's"
    );

    let response = client()
        .get(format!("{}{STATS_ROUTE}", server.base))
        .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
        .send()
        .await
        .expect("stats");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["counts"]["password.wrong_password"], 1, "{body}");
    assert_eq!(body["counts"]["password.throttled"], 1, "{body}");
    assert!(body["counts"].get("password.signed_in").is_none(), "{body}");
    assert!(
        body["since"].as_i64().is_some_and(|since| since > 1_700_000_000),
        "{body}"
    );
}
