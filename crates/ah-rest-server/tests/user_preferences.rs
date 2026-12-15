// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! `GET`/`PUT /api/v1/user/preferences` (`specs/REST-Service/API.md` § User
//! Preferences): `show_real_cost` (milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`), the
//! WebUI's **Show real cost** choice, absent until set, merged like the other
//! fields, a non-boolean value refused; and the WebUI's motion settings,
//! `motion` and `motion_speed`, stored as opaque tokens checked for shape.
//!
//! Nothing is mocked. The real server runs on a loopback port in multi-tenant
//! mode, whose preferences document lives under the configured recordings
//! directory (a temporary directory here), so the test never touches the
//! user's own `~/.config/agent-harbor/preferences.json`. The caller
//! authenticates with an HS256 JWT signed with the server's secret.

use std::time::Duration;

use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::{Server, ServerConfig};
use reqwest::StatusCode;
use serde_json::{Value, json};

struct Fixture {
    base: String,
    client: reqwest::Client,
    bearer: String,
    _recordings: tempfile::TempDir,
    _server: tokio::task::JoinHandle<()>,
}

#[derive(serde::Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

impl Fixture {
    async fn start() -> Self {
        let recordings = tempfile::tempdir().expect("recordings dir");
        let secret = format!("prefs-secret-{}", uuid::Uuid::new_v4().simple());
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = probe.local_addr().expect("addr");
        drop(probe);
        let config = ServerConfig {
            bind_addr: addr,
            recordings_dir: Some(recordings.path().to_path_buf()),
            jwt_secret: Some(secret.clone()),
            deployment_mode: DeploymentMode::MultiTenant,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("server dependencies");
        let (state, mut aborts) = deps.into_state_with_abort_handles();
        let server = Server::with_state(config, state).await.expect("server");
        let base = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            server.run().await.expect("server run");
            for abort in aborts.drain(..) {
                abort.abort();
            }
        });
        let client = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(response) = client.get(format!("{base}/api/v1/healthz")).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the server did not start"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let claims = Claims {
            sub: "pref-user".to_string(),
            exp: usize::try_from((chrono::Utc::now() + chrono::Duration::hours(1)).timestamp())
                .expect("positive timestamp"),
            org_id: Some(uuid::Uuid::new_v4().to_string()),
            project_id: None,
            roles: vec!["owner".to_string()],
        };
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
        )
        .expect("encode JWT");
        Self {
            base,
            client,
            bearer: format!("Bearer {token}"),
            _recordings: recordings,
            _server: handle,
        }
    }

    async fn get(&self) -> Value {
        let response = self
            .client
            .get(format!("{}/api/v1/user/preferences", self.base))
            .header("authorization", &self.bearer)
            .send()
            .await
            .expect("GET preferences");
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.expect("preferences JSON")
    }

    async fn put(&self, body: &Value) -> (StatusCode, Value) {
        let response = self
            .client
            .put(format!("{}/api/v1/user/preferences", self.base))
            .header("authorization", &self.bearer)
            .json(body)
            .send()
            .await
            .expect("PUT preferences");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }
}

/// `show_real_cost` is absent until it is set (a client reads absent as
/// `true`), `false` set by `PUT` is read back by a second `GET`, a later `PUT`
/// that names other fields merges without changing it, and a `PUT` that names
/// it changes it without changing the other fields.
#[tokio::test(flavor = "multi_thread")]
async fn show_real_cost_is_absent_until_set_and_merged_like_the_other_fields() {
    let fixture = Fixture::start().await;
    assert_eq!(fixture.get().await, json!({}), "nothing saved yet");

    // Absent until set, even once other preferences exist.
    let (status, _) = fixture.put(&json!({"theme": "dark", "auto_show_inbox": true})).await;
    assert_eq!(status, StatusCode::OK);
    let preferences = fixture.get().await;
    assert_eq!(
        preferences["theme"],
        json!("dark"),
        "vacuity guard: the document exists"
    );
    assert!(
        preferences.get("show_real_cost").is_none(),
        "absent until set: {preferences}"
    );

    // Set to false; the value is read back from a second GET, not the answer.
    let (status, answer) = fixture.put(&json!({"show_real_cost": false})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let preferences = fixture.get().await;
    assert_eq!(preferences["show_real_cost"], json!(false), "{preferences}");
    assert_eq!(
        preferences["theme"],
        json!("dark"),
        "the other fields are unchanged"
    );
    assert_eq!(preferences["auto_show_inbox"], json!(true));

    // Negative control: a PUT without the field leaves the stored value
    // unchanged.
    let (status, _) = fixture.put(&json!({"theme": "light"})).await;
    assert_eq!(status, StatusCode::OK);
    let preferences = fixture.get().await;
    assert_eq!(preferences["show_real_cost"], json!(false), "{preferences}");
    assert_eq!(preferences["theme"], json!("light"));

    // Set back to true: merged, the others unchanged.
    let (status, _) = fixture.put(&json!({"show_real_cost": true})).await;
    assert_eq!(status, StatusCode::OK);
    let preferences = fixture.get().await;
    assert_eq!(preferences["show_real_cost"], json!(true), "{preferences}");
    assert_eq!(preferences["theme"], json!("light"));
    assert_eq!(preferences["auto_show_inbox"], json!(true));
}

/// A value that is not a boolean is refused, and the stored value is not
/// changed by the refused request.
#[tokio::test(flavor = "multi_thread")]
async fn a_non_boolean_show_real_cost_is_refused() {
    let fixture = Fixture::start().await;
    let (status, _) = fixture.put(&json!({"show_real_cost": false})).await;
    assert_eq!(status, StatusCode::OK);
    for bad in [
        json!("yes"),
        json!("false"),
        json!(0),
        json!(1),
        json!([]),
        json!({}),
    ] {
        let (status, body) = fixture.put(&json!({"show_real_cost": bad, "theme": "x"})).await;
        assert!(
            status.is_client_error(),
            "{bad} is refused with a 4xx, got {status}: {body}"
        );
    }
    let preferences = fixture.get().await;
    assert_eq!(
        preferences["show_real_cost"],
        json!(false),
        "unchanged: {preferences}"
    );
    assert!(
        preferences.get("theme").is_none(),
        "a refused request changed nothing: {preferences}"
    );
}

/// The WebUI's motion settings (`ui.motion`, `ui.motionSpeed`) are stored and
/// merged like the other fields; before they were in the contract, the server
/// dropped them and the account preference never persisted
/// (issues/2026-12-12-the-motion-account-preferences-are-dropped-by-the-server.org).
#[tokio::test(flavor = "multi_thread")]
async fn motion_preferences_are_stored_merged_and_validated() {
    let fixture = Fixture::start().await;
    let (status, body) = fixture.put(&json!({"motion": "off", "motion_speed": "slow"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preferences = fixture.get().await;
    assert_eq!(preferences["motion"], json!("off"), "{preferences}");
    assert_eq!(preferences["motion_speed"], json!("slow"), "{preferences}");

    // Merged: a PUT of another field leaves them; a PUT of one changes only it.
    let (status, _) = fixture.put(&json!({"theme": "dark"})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = fixture.put(&json!({"motion_speed": "fast"})).await;
    assert_eq!(status, StatusCode::OK);
    let preferences = fixture.get().await;
    assert_eq!(preferences["motion"], json!("off"), "{preferences}");
    assert_eq!(preferences["motion_speed"], json!("fast"), "{preferences}");

    // A value a newer client adds is stored as it is (opaque, like theme).
    let (status, body) = fixture.put(&json!({"motion": "reduced"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(fixture.get().await["motion"], json!("reduced"));
    let (status, _) = fixture.put(&json!({"motion": "off"})).await;
    assert_eq!(status, StatusCode::OK);

    // A value that is not 1-64 characters of [a-z0-9-] is refused and changes
    // nothing, the other fields of the same PUT included.
    let too_long = "a".repeat(65);
    for bad in [
        json!({"motion": ""}),
        json!({"motion": "Off"}),
        json!({"motion": "on off"}),
        json!({"motion": too_long}),
        json!({"motion_speed": "schnell-ü"}),
        json!({"theme": "light", "motion": "BAD"}),
    ] {
        let (status, body) = fixture.put(&bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let preferences = fixture.get().await;
    assert_eq!(
        preferences["motion"],
        json!("off"),
        "unchanged: {preferences}"
    );
    assert_eq!(
        preferences["motion_speed"],
        json!("fast"),
        "unchanged: {preferences}"
    );
    assert_eq!(
        preferences["theme"],
        json!("dark"),
        "the mixed PUT changed nothing: {preferences}"
    );
}

/// The interface language (`locale`, L10N.T6): a BCP 47 tag or "auto",
/// stored and merged like the other fields; anything else is refused and
/// changes nothing (specs/REST-Service/API.md § User Preferences).
#[tokio::test(flavor = "multi_thread")]
async fn locale_preference_is_stored_merged_and_validated() {
    let fixture = Fixture::start().await;
    let (status, body) = fixture.put(&json!({"locale": "pt-BR"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(fixture.get().await["locale"], json!("pt-BR"));
    // The longest tag accepted: 35 characters, every part well formed.
    let longest = format!("en{}-abcde", "-abcdefgh".repeat(3));
    assert_eq!(longest.len(), 35);
    for good in [
        "auto",
        "de",
        "zh-Hans",
        "sr-Latn-RS",
        "en-US-x-test",
        &longest,
    ] {
        let (status, body) = fixture.put(&json!({"locale": good})).await;
        assert_eq!(status, StatusCode::OK, "{good}: {body}");
    }
    let (status, _) = fixture.put(&json!({"locale": "de", "theme": "dark"})).await;
    assert_eq!(status, StatusCode::OK);

    // Refused only for its length (38): every part is well formed.
    let long = format!("en{}", "-abcdefgh".repeat(4));
    assert_eq!(long.len(), 38);
    for bad in [
        json!({"locale": ""}),
        json!({"locale": "e"}),
        json!({"locale": "en_US"}),
        json!({"locale": "en--US"}),
        json!({"locale": "de;"}),
        json!({"locale": "über"}),
        json!({"locale": long}),
        json!({"theme": "light", "locale": "<script>"}),
    ] {
        let (status, body) = fixture.put(&bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let preferences = fixture.get().await;
    assert_eq!(
        preferences["locale"],
        json!("de"),
        "unchanged: {preferences}"
    );
    assert_eq!(
        preferences["theme"],
        json!("dark"),
        "unchanged: {preferences}"
    );

    // A PUT without a locale keeps the stored one.
    let (status, _) = fixture.put(&json!({"theme": "light"})).await;
    assert_eq!(status, StatusCode::OK);
    let preferences = fixture.get().await;
    assert_eq!(preferences["locale"], json!("de"), "kept: {preferences}");
    assert_eq!(preferences["theme"], json!("light"), "{preferences}");
}
