// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Per-user preferences storage in multi-tenant mode
//! (`specs/REST-Service/API.md` § User Preferences; milestone M12e of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`): the
//! `/api/v1/user/preferences` document is keyed by the organization AND the
//! authenticated user, so one user's `PUT` is never seen by another user of the
//! organization and organizations stay isolated. (The deployment owner's
//! document, for a caller with no user identity, is covered by the unit tests
//! of `handlers/user.rs`: no credential this route accepts lacks an identity.)
//!
//! Nothing is mocked. The real server runs on a loopback port in multi-tenant
//! mode over a temporary recordings directory (the preferences root is
//! `<recordings>/user-preferences`), callers authenticate with HS256 JWTs
//! signed with the server's secret, and the assertions read the documents back
//! over HTTP and from the files on disk. The one injected piece is an SDK token
//! minted by the server's own issuer, to show that an agent credential is
//! refused on this route.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::{Server, ServerConfig};
use reqwest::StatusCode;
use serde_json::{Value, json};

#[derive(serde::Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

struct Running {
    base: String,
    secret: String,
    sdk_token_for: Box<dyn Fn(&str) -> String + Send + Sync>,
    server: tokio::task::JoinHandle<()>,
}

struct Fixture {
    recordings: tempfile::TempDir,
    secret: String,
    client: reqwest::Client,
    running: Running,
}

async fn start_server(recordings: &Path, secret: &str) -> Running {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = probe.local_addr().expect("addr");
    drop(probe);
    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings.to_path_buf()),
        jwt_secret: Some(secret.to_string()),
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
    let sdk_tokens = state.sdk_tokens.clone();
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
    Running {
        base,
        secret: secret.to_string(),
        sdk_token_for: Box::new(move |org: &str| {
            sdk_tokens
                .mint_manager_token_for_tenant("prefs-task", Some(org))
                .expect("mint an SDK token")
        }),
        server: handle,
    }
}

impl Fixture {
    async fn start() -> Self {
        let recordings = tempfile::tempdir().expect("recordings dir");
        let secret = format!("prefs-secret-{}", uuid::Uuid::new_v4().simple());
        let running = start_server(recordings.path(), &secret).await;
        Self {
            recordings,
            secret,
            client: reqwest::Client::new(),
            running,
        }
    }

    /// Stop the server and start another on the same directory.
    async fn restart(&mut self) {
        self.running.server.abort();
        let _ = (&mut self.running.server).await;
        self.running = start_server(self.recordings.path(), &self.secret).await;
    }

    fn jwt(&self, org: &str, sub: &str) -> String {
        let claims = Claims {
            sub: sub.to_string(),
            exp: usize::try_from((chrono::Utc::now() + chrono::Duration::hours(1)).timestamp())
                .expect("positive timestamp"),
            org_id: Some(org.to_string()),
            project_id: None,
            roles: vec!["owner".to_string()],
        };
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(self.running.secret.as_bytes()),
        )
        .expect("encode JWT");
        format!("Bearer {token}")
    }

    fn sdk(&self, org: &str) -> String {
        format!("AhSdkToken {}", (self.running.sdk_token_for)(org))
    }

    fn root(&self) -> PathBuf {
        self.recordings.path().join("user-preferences")
    }

    async fn get(&self, authorization: &str) -> Value {
        let response = self
            .client
            .get(format!("{}/api/v1/user/preferences", self.running.base))
            .header("authorization", authorization)
            .send()
            .await
            .expect("GET preferences");
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.expect("preferences JSON")
    }

    async fn put(&self, authorization: &str, body: Value) -> StatusCode {
        self.client
            .put(format!("{}/api/v1/user/preferences", self.running.base))
            .header("authorization", authorization)
            .json(&body)
            .send()
            .await
            .expect("PUT preferences")
            .status()
    }
}

/// Every regular file under `dir`, relative to it, sorted.
fn files_under(dir: &Path) -> BTreeSet<PathBuf> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                out.insert(path.strip_prefix(base).expect("under base").to_path_buf());
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(dir, dir, &mut out);
    out
}

fn org() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Two users of one organization keep separate documents; a user of another
/// organization with the same `sub` is a separate caller; an SDK token and an
/// API key are refused; the documents survive a restart.
#[tokio::test(flavor = "multi_thread")]
async fn users_of_one_organization_hold_documents_of_their_own() {
    let mut fixture = Fixture::start().await;
    let org_a = org();
    let org_b = org();
    let alice = fixture.jwt(&org_a, "alice");
    let bob = fixture.jwt(&org_a, "bob");
    let alice_elsewhere = fixture.jwt(&org_b, "alice");

    assert_eq!(
        fixture.put(&alice, json!({"theme": "dark", "show_real_cost": false})).await,
        StatusCode::OK
    );
    assert_eq!(
        fixture.put(&bob, json!({"theme": "light", "show_real_cost": true})).await,
        StatusCode::OK
    );

    // Each reads only their own document (read back with a fresh GET).
    let alice_doc = fixture.get(&alice).await;
    let bob_doc = fixture.get(&bob).await;
    assert_eq!(alice_doc["theme"], json!("dark"));
    assert_eq!(alice_doc["show_real_cost"], json!(false));
    assert_eq!(bob_doc["theme"], json!("light"));
    assert_eq!(bob_doc["show_real_cost"], json!(true));

    // Vacuity guard: both documents are non-empty, differ, and are two files.
    assert_ne!(alice_doc, bob_doc);
    let files = files_under(&fixture.root());
    assert_eq!(files.len(), 2, "two preferences files: {files:?}");
    let contents: Vec<String> = files
        .iter()
        .map(|file| std::fs::read_to_string(fixture.root().join(file)).expect("read file"))
        .collect();
    assert!(
        contents.iter().all(|text| text.contains("theme")),
        "{contents:?}"
    );
    assert_ne!(contents[0], contents[1]);

    // One user's later PUT leaves the other's document unchanged.
    let bob_before = std::fs::read(
        files
            .iter()
            .map(|file| fixture.root().join(file))
            .find(|path| std::fs::read_to_string(path).expect("read").contains("light"))
            .expect("bob's file"),
    )
    .expect("read bob's file");
    assert_eq!(
        fixture.put(&alice, json!({"theme": "solarized"})).await,
        StatusCode::OK
    );
    assert_eq!(fixture.get(&bob).await, bob_doc);
    let bob_after = std::fs::read(
        files
            .iter()
            .map(|file| fixture.root().join(file))
            .find(|path| std::fs::read_to_string(path).expect("read").contains("light"))
            .expect("bob's file"),
    )
    .expect("read bob's file");
    assert_eq!(bob_before, bob_after, "bob's file is byte-identical");
    assert_eq!(fixture.get(&alice).await["theme"], json!("solarized"));

    // The same `sub` in another organization reads none of them.
    assert_eq!(fixture.get(&alice_elsewhere).await, json!({}));
    assert_eq!(
        fixture.put(&alice_elsewhere, json!({"theme": "other-org"})).await,
        StatusCode::OK
    );
    assert_eq!(fixture.get(&alice).await["theme"], json!("solarized"));
    assert_eq!(fixture.get(&bob).await, bob_doc);
    assert_eq!(files_under(&fixture.root()).len(), 3);

    // An agent credential (SDK token) is refused on this route and stores
    // nothing.
    let status = fixture.put(&fixture.sdk(&org_a), json!({"theme": "sdk"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(files_under(&fixture.root()).len(), 3);

    // A per-user API key does not exist in multi-tenant mode: the scheme is
    // refused, so it cannot reach any document.
    let status = fixture.put("ApiKey some-key", json!({"theme": "x"})).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The documents survive a restart of the server on the same directory.
    fixture.restart().await;
    let alice = fixture.jwt(&org_a, "alice");
    let bob = fixture.jwt(&org_a, "bob");
    assert_eq!(fixture.get(&alice).await["theme"], json!("solarized"));
    assert_eq!(fixture.get(&bob).await, bob_doc);
}

/// User ids that would escape or collide under a naive path join each get a
/// document of their own inside the root, none reads or overwrites another's,
/// and nothing is created outside the root.
#[tokio::test(flavor = "multi_thread")]
async fn awkward_user_ids_get_their_own_documents_inside_the_root() {
    let fixture = Fixture::start().await;
    let org = org();
    let long_a = "L".repeat(300);
    let long_b = format!("{}M", "L".repeat(299));
    let ids: Vec<String> = [
        "../x",
        "a/b",
        "a_b",
        "A",
        "a",
        "..",
        "a\\b",
        "caf\u{e9}",
        "cafe\u{301}",
        "\u{65e5}\u{672c}",
        "deployment-owner",
        "x-61",
        &long_a,
        &long_b,
    ]
    .into_iter()
    .map(str::to_string)
    .collect();

    for (index, id) in ids.iter().enumerate() {
        let status = fixture
            .put(
                &fixture.jwt(&org, id),
                json!({"theme": format!("theme-{index}")}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "PUT for {id:?}");
    }
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(
            fixture.get(&fixture.jwt(&org, id)).await["theme"],
            json!(format!("theme-{index}")),
            "document of {id:?} was overwritten or shared"
        );
    }

    // Vacuity guard: one file per id, all of them under <root>/<org>/users.
    let files = files_under(&fixture.root());
    assert_eq!(files.len(), ids.len(), "one file per id: {files:?}");
    for file in &files {
        let mut parts = file.components();
        assert_eq!(parts.next().expect("org").as_os_str(), org.as_str());
        assert_eq!(parts.next().expect("users").as_os_str(), "users");
        assert!(parts.next().is_some() && parts.next().is_none(), "{file:?}");
    }
    // Nothing leaked beside the root: no `x` created by `../x`.
    let top: BTreeSet<String> = std::fs::read_dir(fixture.recordings.path())
        .expect("recordings dir")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert!(top.contains("user-preferences"));
    assert!(!top.contains("x"), "an id left the root: {top:?}");
    let in_root: BTreeSet<String> = std::fs::read_dir(fixture.root())
        .expect("root")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(in_root, BTreeSet::from([org.clone()]), "{in_root:?}");
}

/// A token with an empty `sub` is not a user identity: it is refused and
/// creates no document, rather than aliasing another document.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_user_id_stores_nothing() {
    let fixture = Fixture::start().await;
    let org = org();
    let alice = fixture.jwt(&org, "alice");
    assert_eq!(
        fixture.put(&alice, json!({"theme": "alice-theme"})).await,
        StatusCode::OK
    );
    let empty = fixture.jwt(&org, "");
    let status = fixture.put(&empty, json!({"theme": "empty"})).await;
    assert!(status.is_client_error(), "empty sub refused, got {status}");
    assert_eq!(fixture.get(&alice).await["theme"], json!("alice-theme"));
    assert_eq!(files_under(&fixture.root()).len(), 1);
}

/// Concurrent writes by two users land in their own documents, and concurrent
/// updates of different fields of one document all land (no lost update).
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_writes_by_two_users_and_by_one_user_all_land() {
    let fixture = Fixture::start().await;
    let org = org();
    let alice = fixture.jwt(&org, "alice");
    let bob = fixture.jwt(&org, "bob");

    let mut calls = Vec::new();
    for _ in 0..8 {
        calls.push(fixture.put(&alice, json!({"theme": "alice"})));
        calls.push(fixture.put(&bob, json!({"theme": "bob"})));
    }
    for status in futures::future::join_all(calls).await {
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(fixture.get(&alice).await["theme"], json!("alice"));
    assert_eq!(fixture.get(&bob).await["theme"], json!("bob"));

    // Same user, different fields at once: all must survive. Many users each
    // receive their eight updates at the same moment (hundreds of requests in
    // flight), so a PUT that merged onto a stale read would lose a field.
    let users: Vec<String> = (0..48).map(|n| format!("racer-{n}")).collect();
    let updates = [
        json!({"theme": "t"}),
        json!({"show_real_cost": false}),
        json!({"auto_show_inbox": true}),
        json!({"voice_preferences": {"leader_phrase": "Harbor"}}),
        json!({"voice_preferences": {"wake_phrase": "Ahoy"}}),
        json!({"voice_preferences": {"tts_voice_id": "voice"}}),
        json!({"voice_preferences": {"tts_engine_id": "engine"}}),
        json!({"voice_preferences": {"always_on_enabled": true}}),
    ];
    let tokens: Vec<String> = users.iter().map(|user| fixture.jwt(&org, user)).collect();
    let mut calls = Vec::new();
    for token in &tokens {
        for update in &updates {
            calls.push(fixture.put(token, update.clone()));
        }
    }
    for status in futures::future::join_all(calls).await {
        assert_eq!(status, StatusCode::OK);
    }
    for (user, token) in users.iter().zip(&tokens) {
        let doc = fixture.get(token).await;
        let voice = &doc["voice_preferences"];
        let complete = doc["theme"] == json!("t")
            && doc["show_real_cost"] == json!(false)
            && doc["auto_show_inbox"] == json!(true)
            && voice["leader_phrase"] == json!("Harbor")
            && voice["wake_phrase"] == json!("Ahoy")
            && voice["tts_voice_id"] == json!("voice")
            && voice["tts_engine_id"] == json!("engine")
            && voice["always_on_enabled"] == json!(true);
        assert!(complete, "{user} lost an update: {doc}");
    }
}

/// An organization-level file of the earlier layout is neither read, copied nor
/// deleted: a user without a document starts from an empty one.
#[tokio::test(flavor = "multi_thread")]
async fn an_organization_level_file_is_left_untouched_and_unread() {
    let fixture = Fixture::start().await;
    let org = org();
    let legacy = fixture.root().join(&org).join("preferences.json");
    std::fs::create_dir_all(legacy.parent().expect("parent")).expect("mkdir");
    let legacy_text = "{\n  \"theme\": \"org-legacy\"\n}";
    std::fs::write(&legacy, legacy_text).expect("write legacy file");

    let alice = fixture.jwt(&org, "alice");
    assert_eq!(fixture.get(&alice).await, json!({}), "unread");
    assert_eq!(
        fixture.put(&alice, json!({"show_real_cost": false})).await,
        StatusCode::OK
    );
    let doc = fixture.get(&alice).await;
    assert_eq!(doc, json!({"show_real_cost": false}), "not copied: {doc}");
    assert_eq!(
        std::fs::read_to_string(&legacy).expect("legacy"),
        legacy_text
    );
}
